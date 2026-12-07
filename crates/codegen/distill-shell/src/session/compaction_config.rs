// Modified for Distill by Samuel Fajreldines, 2026.
//! Compaction configuration and runtime state for the session actor.

use std::cell::Cell;
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicU8;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;

/// Auto-compaction is gated whenever `auto_compact_suppressed` is not [`SUPPRESS_NONE`].
pub(crate) const SUPPRESS_NONE: u8 = 0;
/// Resolvable failure (`other`): suppressed for the current turn, then cleared at the next turn start so compaction self-heals once the cause clears.
pub(crate) const SUPPRESS_TURN: u8 = 1;
/// Fatal failure (size/schema) retrying can never fix: survives turn boundaries.
/// Cleared only when the context budget changes: a successful compaction, a rewind (context shrank), or a model switch (a larger window may now fit).
pub(crate) const SUPPRESS_STICKY: u8 = 2;
/// Credit block: suppress until a model `200` (credits aren't client-observable).
/// Survives turns; context changes can't fix it.
/// Token refresh must not clear this.
pub(crate) const SUPPRESS_UNTIL_SUCCESS: u8 = 3;
/// Auth-expired auto-compact: suppress until login/token refresh, not until 200.
/// Waiting for a sample deadlocks when context is already over the window.
pub(crate) const SUPPRESS_AUTH: u8 = 4;
/// A route-boundary overflow has already compacted once; the rebuilt request
/// must not immediately compact and resend the same impossible payload again.
pub(crate) const SUPPRESS_ROUTE_OVERFLOW: u8 = 5;

#[derive(Clone, Debug)]
pub(crate) struct PreviousModelInfo {
    pub model_slug: String,
    pub context_window: u64,
}

/// Cached result of an **async** (background / prefire) pass-1 sample for two-pass compaction.
/// Held on the session actor between the background pass-1 and the synchronous pass-2 apply at compaction time.
#[derive(Clone, Debug)]
pub(crate) struct AsyncCompactionCache {
    /// The NOTE₁ text a successor assistant can use (extracted `<summary>` or full pass-1 output).
    pub note1: String,
    /// Number of leading conversation items pass-1 summarized (the prefix boundary in the LIVE conversation as of pass-1 time).
    /// The pass-2 tail is `conversation[prefix_len..]`.
    pub prefix_len: usize,
    /// Fingerprint of `conversation[..prefix_len]` at pass-1 time.
    /// Pass-2 only applies NOTE₁ when the current conversation still has this exact prefix.
    pub fingerprint: u64,
    /// Model slug pass-1 ran under; invalidated on model switch.
    pub model_slug: String,
    /// Wall time pass-1 took (ms): latency that ran off the critical path when prefire finished before compact.
    /// Not counted in telemetry TTFT unless the user waited on an in-flight pass-1.
    pub pass1_latency_ms: u64,
}

/// Holder count (not a bool): prefire and compact can overlap.
/// The first `enter` installs a token; nested enters reuse it; `in_flight` stays true until the last scope drops.
/// A normal turn stop is a no-op when idle.
#[derive(Default)]
pub(crate) struct CompactCancelGate {
    token: RefCell<tokio_util::sync::CancellationToken>,
    holders: AtomicUsize,
}

/// Decrements the holder count when a compact/prefire scope ends.
pub(crate) struct CompactCancelScope<'a>(&'a CompactCancelGate);

impl Drop for CompactCancelScope<'_> {
    fn drop(&mut self) {
        self.0.end();
    }
}

impl CompactCancelGate {
    /// Start or join a compact/prefire scope.
    /// Nested callers share one token, including a token already cancelled by stop, so overlapping prefire and compact both observe the same abort.
    /// A later independent enter after holders drain installs a fresh token.
    pub(crate) fn enter(&self) -> (tokio_util::sync::CancellationToken, CompactCancelScope<'_>) {
        let prev = self.holders.fetch_add(1, Ordering::AcqRel);
        let token = if prev == 0 {
            let token = tokio_util::sync::CancellationToken::new();
            self.token.replace(token.clone());
            token
        } else {
            self.token.borrow().clone()
        };
        (token, CompactCancelScope(self))
    }

    fn end(&self) {
        self.holders.fetch_sub(1, Ordering::AcqRel);
    }

    pub(crate) fn request_cancel(&self) {
        if self.holders.load(Ordering::Acquire) > 0 {
            self.token.borrow().cancel();
        }
    }

    pub(crate) fn is_cancelled(&self) -> bool {
        self.holders.load(Ordering::Acquire) > 0 && self.token.borrow().is_cancelled()
    }
}

/// `SessionActor` is `!Send` and single-threaded; the `AtomicBool` is only used for its ergonomic `compare_exchange` (no cross-thread sharing).
/// The `RefCell`s need no locking (the `JoinHandle` is from `spawn_local`, so it is local to this LocalSet and never crosses threads).
#[derive(Default)]
pub(crate) struct PrefireState {
    /// Set while a background pass-1 sample is running, so the per-turn trigger never spawns a second concurrent job.
    in_flight: AtomicBool,
    cache: RefCell<Option<AsyncCompactionCache>>,
    /// Pass-2 awaits this when compaction fires before prefire finished, so a still-running pass-1 is used rather than discarded for a single-pass.
    handle: RefCell<Option<tokio::task::JoinHandle<()>>>,
    /// Failed pass-1 samples since the last compaction or model switch. The
    /// trigger fires every round, and a deterministic failure (an overflow)
    /// fails the same way each time, so after [`PREFIRE_MAX_FAILURES`] pass-1
    /// waits; one transient failure (a 429, a timeout) is retried next round.
    /// Compaction itself still runs single-pass.
    failures: Cell<u8>,
}

/// Failed pass-1 samples in a row that stop the per-round retry.
const PREFIRE_MAX_FAILURES: u8 = 2;

impl PrefireState {
    /// Try to claim the single in-flight slot.
    /// Returns `true` iff this caller won the race and should spawn pass-1 (the caller must later call [`Self::finish`]).
    pub(crate) fn try_begin(&self) -> bool {
        self.failures.get() < PREFIRE_MAX_FAILURES
            && self
                .in_flight
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed)
                .is_ok()
    }

    /// Counts a failed pass-1 sample; the second in a row stops re-firing
    /// until [`Self::unblock`].
    pub(crate) fn record_failure(&self) {
        self.failures.set(self.failures.get().saturating_add(1));
    }

    /// Allow pass-1 again: a compaction ran, the model changed, or a pass-1
    /// succeeded.
    pub(crate) fn unblock(&self) {
        self.failures.set(0);
    }

    /// Release the in-flight slot (call exactly once after a `try_begin` win).
    pub(crate) fn finish(&self) {
        self.in_flight.store(false, Ordering::Release);
    }

    pub(crate) fn is_in_flight(&self) -> bool {
        self.in_flight.load(Ordering::Acquire)
    }

    /// Stash the spawned pass-1 task handle so pass-2 can await it if it is still running when compaction fires.
    pub(crate) fn set_handle(&self, handle: tokio::task::JoinHandle<()>) {
        self.handle.replace(Some(handle));
    }

    /// Take the pass-1 task handle, if any, so the caller can await completion before reading the cache.
    pub(crate) fn take_handle(&self) -> Option<tokio::task::JoinHandle<()>> {
        self.handle.borrow_mut().take()
    }

    pub(crate) fn store(&self, cache: AsyncCompactionCache) {
        self.cache.replace(Some(cache));
    }

    pub(crate) fn take(&self) -> Option<AsyncCompactionCache> {
        self.cache.borrow_mut().take()
    }

    /// Drop any cached async pass-1 result (invalidation: model switch, rewind, apply, edits).
    pub(crate) fn clear(&self) {
        self.cache.replace(None);
        self.unblock();
    }

    pub(crate) fn has_cache(&self) -> bool {
        self.cache.borrow().is_some()
    }
}

pub(crate) struct CompactionConfig {
    /// Context window usage percentage (0-100) at which auto-compact triggers.
    /// `Cell` so the value can be re-resolved at model-switch time without holding `&mut self` on the actor.
    pub threshold_percent: Cell<u8>,
    /// Debug: when set, next auto-compact check triggers unconditionally.
    pub checks_since_timing_ask: std::sync::atomic::AtomicU32,
    pub force_compact: Arc<AtomicBool>,
    /// Auto-compaction suppression state (`SUPPRESS_*`) after a deterministic failure; the gates early-return unless `SUPPRESS_NONE`.
    /// Manual `/compact` ignores it.
    pub auto_compact_suppressed: AtomicU8,
    /// Locks the context window when `GROK_DEBUG_CONTEXT_WINDOW` is set.
    pub context_window_override: Option<std::num::NonZeroU64>,
    pub count: AtomicU64,
    /// Set at turn end; consumed at next turn start for model-switch compaction.
    /// `Cell` because `SessionActor` is `!Send`.
    pub previous_model: Cell<Option<PreviousModelInfo>>,
    /// The resolved mode; `Segments` carries its detail level inline.
    pub compaction_mode: distill_chat_state::CompactionMode,
    /// When `true`, feed the summarizer the verbatim conversation instead of the lossy rewrite (the retry loop may still fall back).
    pub verbatim_input: bool,
    pub tool_choice: crate::util::config::CompactionToolChoice,
    /// Session-local serving ceilings learned from authoritative provider overflow
    /// evidence. The key is the actual backend, wire endpoint, and model, so a
    /// route's smaller cap never changes another route's preflight.
    pub route_context_caps: RefCell<HashMap<(String, String, String), u64>>,
    /// Session-local output ceilings learned from context-overflow rejections of
    /// unpinned output reservations, keyed like `route_context_caps`.
    pub route_output_caps: RefCell<HashMap<(String, String, String), u32>>,
    pub prefire: PrefireState,
    /// Sticky once a forked session releases its inherited prefix under compaction pressure (see `run_compact_inner`), so it stops re-pinning it.
    pub prefix_released: AtomicBool,
    /// User/stop cancel for the current compact generation.
    pub cancel: CompactCancelGate,
}

impl CompactionConfig {
    pub(crate) fn remember_route_context_cap(
        &self,
        backend: &str,
        endpoint: &str,
        model: &str,
        cap: u64,
    ) {
        if cap == 0 {
            return;
        }
        let key = (backend.to_owned(), endpoint.to_owned(), model.to_owned());
        let mut caps = self.route_context_caps.borrow_mut();
        caps.entry(key)
            .and_modify(|known| *known = (*known).min(cap))
            .or_insert(cap);
    }

    pub(crate) fn route_context_cap(
        &self,
        backend: &str,
        endpoint: &str,
        model: &str,
    ) -> Option<u64> {
        self.route_context_caps
            .borrow()
            .get(&(backend.to_owned(), endpoint.to_owned(), model.to_owned()))
            .copied()
    }

    pub(crate) fn remember_route_output_cap(
        &self,
        backend: &str,
        endpoint: &str,
        model: &str,
        cap: u32,
    ) {
        let key = (backend.to_owned(), endpoint.to_owned(), model.to_owned());
        self.route_output_caps
            .borrow_mut()
            .entry(key)
            .and_modify(|known| *known = (*known).min(cap))
            .or_insert(cap);
    }

    pub(crate) fn route_output_cap(
        &self,
        backend: &str,
        endpoint: &str,
        model: &str,
    ) -> Option<u32> {
        self.route_output_caps
            .borrow()
            .get(&(backend.to_owned(), endpoint.to_owned(), model.to_owned()))
            .copied()
    }

    /// Whether AUTO compaction is suppressed. The single gate shared by every
    /// automatic trigger so a doomed compact request can't re-fire on a
    /// sibling path; manual `/compact` stays exempt.
    pub(crate) fn is_suppressed(&self) -> bool {
        self.auto_compact_suppressed.load(Ordering::Relaxed) != SUPPRESS_NONE
    }
}

#[cfg(test)]
mod prefire_state_tests {
    use super::*;

    fn dummy_cache() -> AsyncCompactionCache {
        AsyncCompactionCache {
            note1: "NOTE1".to_string(),
            prefix_len: 3,
            fingerprint: 42,
            model_slug: "grok".to_string(),
            pass1_latency_ms: 5,
        }
    }

    /// Pass-2 must be able to await a still-running pass-1 and then read its cache.
    /// An in-flight prefire is waited for, not discarded for a full single-pass.
    #[tokio::test]
    async fn take_handle_awaits_in_flight_pass1_then_cache_is_available() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let state = std::rc::Rc::new(PrefireState::default());
                let worker = std::rc::Rc::clone(&state);
                // Background pass-1 that stores its cache only after yielding, so the cache is absent at the moment pass-2 starts
                let handle = tokio::task::spawn_local(async move {
                    tokio::task::yield_now().await;
                    worker.store(dummy_cache());
                    worker.finish();
                });
                state.set_handle(handle);

                assert!(!state.has_cache(), "cache absent before pass-1 completes");

                if let Some(h) = state.take_handle() {
                    let _ = h.await;
                }

                assert!(state.has_cache(), "cache present after awaiting pass-1");
                assert_eq!(state.take().unwrap().note1, "NOTE1");
                assert!(state.take_handle().is_none(), "handle consumed once taken");
            })
            .await;
    }

    /// Pass-2 falls straight through to the single-pass path via the `take()?` that follows in the caller.
    #[tokio::test]
    async fn take_handle_is_none_without_a_spawned_pass1() {
        let state = PrefireState::default();
        assert!(state.take_handle().is_none());
        assert!(state.take().is_none());
    }

    /// A failed pass-1 must not be re-sent every round: 129 identical failed
    /// requests in one session. One transient failure is retried; a second
    /// waits for the next compaction or a model switch.
    #[test]
    fn a_failed_pass1_blocks_refire_until_unblocked() {
        let state = PrefireState::default();
        state.record_failure();
        assert!(
            state.try_begin(),
            "one failure (a 429, a timeout) is retried"
        );
        state.finish();
        state.record_failure();
        assert!(!state.try_begin(), "blocked after a second failure");
        assert!(!state.is_in_flight(), "a refused begin claims nothing");
        state.unblock();
        assert!(state.try_begin(), "a compaction re-enables pass-1");
        state.finish();
        state.record_failure();
        state.record_failure();
        state.clear();
        assert!(state.try_begin(), "a model switch clears the block too");
    }
}

#[cfg(test)]
mod compact_cancel_gate_tests {
    use super::*;

    #[test]
    fn request_cancel_trips_shared_token() {
        let gate = CompactCancelGate::default();
        let (token, _scope) = gate.enter();
        assert!(!token.is_cancelled());
        gate.request_cancel();
        assert!(token.is_cancelled());
        assert!(gate.is_cancelled());
    }

    #[test]
    fn request_cancel_is_noop_when_idle() {
        let gate = CompactCancelGate::default();
        gate.request_cancel();
        let (token, _scope) = gate.enter();
        assert!(!token.is_cancelled());
        assert!(!gate.is_cancelled());
    }

    #[test]
    fn nested_enter_keeps_in_flight_after_inner_drop() {
        let gate = CompactCancelGate::default();
        let (outer_tok, outer) = gate.enter();
        let (inner_tok, inner) = gate.enter();
        gate.request_cancel();
        assert!(outer_tok.is_cancelled());
        assert!(inner_tok.is_cancelled());
        drop(inner);
        assert!(gate.is_cancelled());
        drop(outer);
        assert!(!gate.is_cancelled());
        let (next, _scope) = gate.enter();
        assert!(!next.is_cancelled());
    }

    #[test]
    fn join_while_cancelled_reuses_cancelled_token() {
        let gate = CompactCancelGate::default();
        let (_outer, outer) = gate.enter();
        gate.request_cancel();
        let (joined, joined_scope) = gate.enter();
        assert!(
            joined.is_cancelled(),
            "nested enter during stop must keep sharing the cancelled token"
        );
        drop(joined_scope);
        drop(outer);
        let (next, _scope) = gate.enter();
        assert!(
            !next.is_cancelled(),
            "fresh enter after scopes drain must not inherit the prior stop"
        );
    }
}
