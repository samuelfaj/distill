// Modified for Distill by Samuel Fajreldines, 2026.
//! Cleanup that must run when a command is interrupted (Ctrl-C, SIGTERM,
//! SIGHUP) or panics, as the upstream tool's `process.on('SIGINT')` handlers
//! do: kill the children a command started and remove its temporary folders.
//! The workspace builds with `panic = "abort"`, so `Drop` alone never runs
//! on a panic; under abort the panic hook runs the same cleanups first. Under
//! unwind (test builds) a panic ends only its own thread and `Drop` runs, so
//! no hook is installed: it would kill the children of every other thread.
//!
//! Handlers are installed only by the standalone `100x` command, in
//! `cli::main`. Library code that runs inside the Distill TUI or a session
//! (extraction, the harness) registers cleanups and never turns the host's
//! signals into an exit.

use std::collections::BTreeMap;
use std::sync::Once;
use std::sync::atomic::{AtomicU64, Ordering};

type Cleanup = Box<dyn Fn() + Send>;

#[cfg(not(test))]
static CLEANUPS: std::sync::Mutex<BTreeMap<u64, Cleanup>> = std::sync::Mutex::new(BTreeMap::new());

// A signal or panic ends one command, so the standalone binary keeps one
// process-wide registry. Tests share the process and run in parallel, and a
// test of `run_all` must not run the cleanups of a live browser in another
// test; each test thread gets its own copy of the registry instead.
#[cfg(test)]
thread_local! {
    static CLEANUPS: std::cell::RefCell<BTreeMap<u64, Cleanup>> =
        const { std::cell::RefCell::new(BTreeMap::new()) };
}

static NEXT: AtomicU64 = AtomicU64::new(1);
static INSTALL: Once = Once::new();
/// Set by `run_all` before it takes the registry, so a cleanup registered just
/// after (a child spawned while the signal arrived) still runs.
#[cfg(not(test))]
static CLOSING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
#[cfg(test)]
thread_local! {
    static CLOSING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}
/// No command asked for an exit code, so the shell convention (128 plus the
/// signal number) applies. A command can ask for 0, as `morning --serve` does.
const NO_EXIT_CODE: i32 = i32::MIN;
static INTERRUPT_EXIT: std::sync::atomic::AtomicI32 =
    std::sync::atomic::AtomicI32::new(NO_EXIT_CODE);

fn register(id: u64, cleanup: Cleanup) {
    #[cfg(not(test))]
    if let Ok(mut cleanups) = CLEANUPS.lock() {
        cleanups.insert(id, cleanup);
    }
    #[cfg(test)]
    CLEANUPS.with(|cleanups| {
        cleanups.borrow_mut().insert(id, cleanup);
    });
}

fn remove(id: u64) {
    #[cfg(not(test))]
    if let Ok(mut cleanups) = CLEANUPS.lock() {
        cleanups.remove(&id);
    }
    #[cfg(test)]
    CLEANUPS.with(|cleanups| {
        cleanups.borrow_mut().remove(&id);
    });
}

fn take(id: u64) -> Option<Cleanup> {
    #[cfg(not(test))]
    {
        CLEANUPS.lock().ok()?.remove(&id)
    }
    #[cfg(test)]
    {
        CLEANUPS.with(|cleanups| cleanups.borrow_mut().remove(&id))
    }
}

fn mark_closing() {
    #[cfg(not(test))]
    CLOSING.store(true, Ordering::SeqCst);
    #[cfg(test)]
    CLOSING.with(|closing| closing.set(true));
}

fn closing() -> bool {
    #[cfg(not(test))]
    {
        CLOSING.load(Ordering::SeqCst)
    }
    #[cfg(test)]
    {
        CLOSING.with(std::cell::Cell::get)
    }
}

/// Removes its cleanup when dropped, after the work finished normally.
#[must_use = "the cleanup is removed as soon as the guard is dropped"]
pub struct Guard(u64);

impl Drop for Guard {
    fn drop(&mut self) {
        remove(self.0);
    }
}

/// Installs the signal thread and the panic hook. Only the standalone `100x`
/// command calls this: a library that runs inside a long-lived host process
/// must never turn its signals into an exit.
pub fn install_handlers() {
    install();
}

/// Registers `cleanup` to run if the process is interrupted or panics before
/// the returned guard is dropped. It installs no handler: `install_handlers`
/// does, once, at the top of the standalone command.
pub fn on_interrupt(cleanup: impl Fn() + Send + 'static) -> Guard {
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    register(id, Box::new(cleanup));
    // `run_all` may have taken the registry between the child's spawn and this
    // call; the signal thread then exits without another run, so this cleanup
    // must run now. `take` decides which side runs it, so it runs once.
    if closing()
        && let Some(cleanup) = take(id)
    {
        cleanup();
    }
    Guard(id)
}

/// Makes a SIGINT or SIGTERM end the process with `code` instead of 128 plus
/// the signal number, as upstream's mutate handler exits 130 for both. The
/// guard restores the shell convention when dropped.
#[must_use = "the exit code is cleared as soon as the guard is dropped"]
pub struct ExitGuard;

impl Drop for ExitGuard {
    fn drop(&mut self) {
        INTERRUPT_EXIT.store(NO_EXIT_CODE, Ordering::Relaxed);
    }
}

pub fn interrupt_exits_with(code: i32) -> ExitGuard {
    INTERRUPT_EXIT.store(code, Ordering::Relaxed);
    ExitGuard
}

fn interrupt_code() -> Option<i32> {
    match INTERRUPT_EXIT.load(Ordering::Relaxed) {
        NO_EXIT_CODE => None,
        code => Some(code),
    }
}

/// Runs every registered cleanup once, newest first, so a command's children
/// die before the folders they work in are removed. The signal thread waits
/// for a cleanup registration in progress; a panic hook must not, so it uses
/// `run_all_before_panic`. A test thread has no other thread's cleanups.
#[cfg(any(unix, test))]
fn run_all() {
    mark_closing();
    #[cfg(not(test))]
    let Some(taken) = take_cleanups(true) else {
        return;
    };
    #[cfg(test)]
    let taken = CLEANUPS.with(|cleanups| std::mem::take(&mut *cleanups.borrow_mut()));
    run_cleanups(taken);
}

/// The panic hook's copy: a cleanup still running in another thread is skipped
/// rather than waited on, because the process is ending now.
#[cfg(panic = "abort")]
fn run_all_before_panic() {
    mark_closing();
    #[cfg(not(test))]
    let Some(taken) = take_cleanups(false) else {
        return;
    };
    #[cfg(test)]
    let taken = CLEANUPS.with(|cleanups| std::mem::take(&mut *cleanups.borrow_mut()));
    run_cleanups(taken);
}

#[cfg(not(test))]
fn take_cleanups(wait: bool) -> Option<BTreeMap<u64, Cleanup>> {
    if wait {
        let mut cleanups = CLEANUPS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Some(std::mem::take(&mut *cleanups))
    } else {
        CLEANUPS
            .try_lock()
            .ok()
            .map(|mut cleanups| std::mem::take(&mut *cleanups))
    }
}

fn run_cleanups(taken: BTreeMap<u64, Cleanup>) {
    for cleanup in taken.values().rev() {
        cleanup();
    }
}

fn install() {
    INSTALL.call_once(|| {
        #[cfg(panic = "abort")]
        {
            let previous = std::panic::take_hook();
            std::panic::set_hook(Box::new(move |info| {
                run_all_before_panic();
                previous(info);
            }));
        }
        #[cfg(unix)]
        {
            use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
            if let Ok(mut signals) = signal_hook::iterator::Signals::new([SIGINT, SIGTERM, SIGHUP])
            {
                std::thread::spawn(move || {
                    if let Some(signal) = signals.forever().next() {
                        run_all();
                        let code = match signal {
                            SIGINT | SIGTERM => interrupt_code().unwrap_or(128 + signal),
                            _ => 128 + signal,
                        };
                        std::process::exit(code);
                    }
                });
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;
    use std::sync::{Mutex, MutexGuard, PoisonError};

    /// The registry is per test thread, but these tests share `NEXT` and the
    /// install flag, so they still run one at a time.
    static SERIAL: Mutex<()> = Mutex::new(());

    fn serial() -> MutexGuard<'static, ()> {
        SERIAL.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn handlers_installed() -> bool {
        INSTALL.is_completed()
    }

    #[test]
    fn a_command_can_choose_the_exit_code_an_interrupt_uses() {
        let _serial = serial();
        assert_eq!(interrupt_code(), None);
        let guard = interrupt_exits_with(130);
        assert_eq!(interrupt_code(), Some(130));
        drop(guard);
        assert_eq!(interrupt_code(), None);
    }

    #[test]
    fn a_command_can_ask_for_exit_zero() {
        let _serial = serial();
        assert_eq!(interrupt_code(), None);
        let guard = interrupt_exits_with(0);
        assert_eq!(interrupt_code(), Some(0));
        drop(guard);
        assert_eq!(interrupt_code(), None);
    }

    #[test]
    fn a_dropped_guard_removes_its_cleanup_and_run_all_runs_the_rest_once() {
        let _serial = serial();
        let count = Arc::new(AtomicUsize::new(0));
        let kept = {
            let count = Arc::clone(&count);
            on_interrupt(move || {
                count.fetch_add(1, Ordering::SeqCst);
            })
        };
        let dropped = {
            let count = Arc::clone(&count);
            on_interrupt(move || {
                count.fetch_add(10, Ordering::SeqCst);
            })
        };
        drop(dropped);
        run_all();
        run_all();
        assert_eq!(count.load(Ordering::SeqCst), 1);
        drop(kept);
    }

    #[test]
    fn a_cleanup_registered_after_run_all_runs_at_once() {
        let _serial = serial();
        run_all();
        let ran = Arc::new(AtomicUsize::new(0));
        let guard = {
            let ran = Arc::clone(&ran);
            on_interrupt(move || {
                ran.fetch_add(1, Ordering::SeqCst);
            })
        };
        assert_eq!(ran.load(Ordering::SeqCst), 1);
        drop(guard);
    }

    #[test]
    fn registering_a_cleanup_installs_no_handlers_and_install_handlers_does() {
        let _serial = serial();
        assert!(!handlers_installed());
        let guard = on_interrupt(|| {});
        assert!(
            !handlers_installed(),
            "registering a cleanup must not install signal handlers"
        );
        drop(guard);
        install_handlers();
        assert!(handlers_installed());
    }

    #[test]
    fn cleanups_run_in_reverse_registration_order() {
        let _serial = serial();
        let order = Arc::new(std::sync::Mutex::new(Vec::new()));
        let first = {
            let order = Arc::clone(&order);
            on_interrupt(move || order.lock().expect("order").push("first"))
        };
        let second = {
            let order = Arc::clone(&order);
            on_interrupt(move || order.lock().expect("order").push("second"))
        };
        run_all();
        assert_eq!(*order.lock().expect("order"), vec!["second", "first"]);
        drop((first, second));
    }
}
