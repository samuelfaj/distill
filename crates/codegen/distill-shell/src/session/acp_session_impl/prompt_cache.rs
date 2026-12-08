// Modified for Distill by Samuel Fajreldines, 2026.
//! Main-request prompt-cache signals: when a round should ask for the one-hour
//! cache lifetime, and a light trace that names where a cache read broke.

use std::hash::Hasher;
use std::sync::OnceLock;
use std::time::Instant;

use distill_sampling_types::{ConversationItem, SyntheticReason, TokenUsage, ToolCall};

/// `[cache] extended_ttl`: whether a main request may ask for the one-hour lifetime.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ExtendedTtl {
    /// Every request keeps the five-minute lifetime. Moving a warm five-minute prefix to the hour
    /// re-writes everything after the last one-hour entry at the 2x rate (a five-minute hit does
    /// not count when a later one-hour breakpoint misses), which costs more than the long waits
    /// the hour protects.
    Off,
    /// The hour before a likely long wait ([`long_wait_likely`]).
    Auto,
}

impl ExtendedTtl {
    /// Unset or unrecognised is the default, `Off`.
    pub(crate) fn from_setting(value: Option<&str>) -> Self {
        match value.map(str::trim) {
            Some("auto") => Self::Auto,
            None | Some("off") => Self::Off,
            Some(other) => {
                tracing::warn!(value = other, "unknown [cache] extended_ttl; using off");
                Self::Off
            }
        }
    }

    /// The setting in the effective config, read once per process (config does not change
    /// mid-run); a config that fails to load is the default.
    pub(crate) fn configured() -> Self {
        static SETTING: OnceLock<ExtendedTtl> = OnceLock::new();
        *SETTING.get_or_init(|| {
            let root = crate::config::load_effective_config().ok();
            Self::from_setting(
                root.as_ref()
                    .and_then(|root| root.get("cache")?.get("extended_ttl")?.as_str()),
            )
        })
    }
}

/// Whether this request asks for the one-hour cache lifetime.
pub(super) fn long_cache_ttl(setting: ExtendedTtl, items: &[ConversationItem]) -> bool {
    setting == ExtendedTtl::Auto && long_wait_likely(items)
}

/// Whether a wait longer than the default five-minute cache lifetime likely
/// follows this request: the round it answers blocked on a task or subagent,
/// or started work in the background (the model usually waits on it next).
/// Measured: most main-call cache misses on Messages came right after such a
/// wait. Only the last round counts: an older background start would keep
/// every later round on the 2x one-hour write for the rest of the turn.
pub(super) fn long_wait_likely(items: &[ConversationItem]) -> bool {
    let turn_start = items
        .iter()
        .rposition(|item| {
            matches!(item, ConversationItem::User(user) if user.synthetic_reason.starts_prompt_turn())
        })
        .map_or(0, |at| at + 1);
    let Some(last_round) = items
        .get(turn_start..)
        .unwrap_or_default()
        .iter()
        .rev()
        .find_map(|item| match item {
            ConversationItem::Assistant(assistant) => Some(&assistant.tool_calls),
            _ => None,
        })
    else {
        return false;
    };
    last_round
        .iter()
        .any(|call| awaits_long_work(call) || starts_background_work(call))
}

fn arguments(call: &ToolCall) -> serde_json::Value {
    serde_json::from_str(&call.arguments).unwrap_or_default()
}

fn is_spawn(name: &str) -> bool {
    distill_tools::is_task_tool_id(name) || name == "Agent"
}

/// A lenient flag: tools accept `true` and `"true"` alike.
fn flag(args: &serde_json::Value, key: &str) -> Option<bool> {
    match args.get(key)? {
        serde_json::Value::Bool(value) => Some(*value),
        serde_json::Value::String(value) => value.parse().ok(),
        _ => None,
    }
}

/// A blocking wait on background work (the task/subagent output tools take a
/// renameable `get_*_output` name and wait when given a positive timeout), or
/// a foreground subagent spawn, which blocks until the child finishes.
fn awaits_long_work(call: &ToolCall) -> bool {
    let name = call.name.as_str();
    if name.starts_with("wait_") || matches!(name, "Await" | "AwaitShell") {
        return true;
    }
    if name.starts_with("get_") && name.ends_with("_output") {
        return distill_tool_types::task_output_waits_from_json(&arguments(call));
    }
    is_spawn(name) && flag(&arguments(call), "run_in_background") == Some(false)
}

/// A subagent spawned in the background (the default) or a command started
/// in the background.
fn starts_background_work(call: &ToolCall) -> bool {
    let args = arguments(call);
    if is_spawn(&call.name) {
        return flag(&args, "run_in_background") != Some(false);
    }
    flag(&args, "is_background") == Some(true)
}

/// A cache read below this share of the previous call's prompt is a break,
/// not the usual tip growth.
const BREAK_READ_SHARE: f64 = 0.5;
/// Prompts smaller than this are under every model's minimum cacheable length.
const MIN_TRACED_PROMPT_TOKENS: u32 = 4_096;

/// What goes out beside the items, in the order a break report names it: a change in any of
/// these breaks the cache with every item intact.
const SETTING_FIELDS: [&str; 5] = [
    "tools",
    "deferred_tools",
    "model",
    "reasoning_effort",
    "max_output_tokens",
];

/// Per-item hashes of the last main Messages request, to name the first item
/// that changed when a later call reads far less from cache than it sent.
/// Hashes and kinds only, never content.
#[derive(Debug, Default)]
pub(crate) struct PrefixTrace {
    last: Option<SentPrefix>,
}

#[derive(Debug)]
pub(crate) struct SentPrefix {
    hashes: Vec<u64>,
    kinds: Vec<&'static str>,
    /// One hash per [`SETTING_FIELDS`] entry: a change there breaks the cache with every item
    /// intact, so the break names the setting that moved.
    setting_hashes: [u64; 5],
    /// The cache lifetime this request got; under it, an intact prefix that missed did not expire.
    pub(super) cache_lifetime: Option<std::time::Duration>,
    prompt_tokens: u32,
    sent_at: Instant,
    /// The request answers a round that ended with an appended reminder.
    after_reminder: bool,
    /// The request answers a round in which the model called no tool.
    after_no_tool_round: bool,
}

impl SentPrefix {
    pub(super) fn of(items: &[ConversationItem]) -> Self {
        let (after_reminder, after_no_tool_round) = round_context(items);
        Self {
            hashes: items.iter().map(item_hash).collect(),
            kinds: items.iter().map(item_kind).collect(),
            setting_hashes: [0; 5],
            cache_lifetime: None,
            prompt_tokens: 0,
            sent_at: Instant::now(),
            after_reminder,
            after_no_tool_round,
        }
    }

    pub(super) fn of_request(request: &distill_sampling_types::ConversationRequest) -> Self {
        let mut sent = Self::of(&request.items);
        sent.setting_hashes = [
            json_hash(&request.tools),
            json_hash(&request.deferred_tools),
            json_hash(&request.model),
            json_hash(&request.reasoning_effort),
            json_hash(&request.max_output_tokens),
        ];
        sent
    }
}

/// Whether the request answers, inside the same prompt turn, a round that ended with an appended
/// reminder, and one whose assistant reply called no tool (a reminder or continue message follows).
fn round_context(items: &[ConversationItem]) -> (bool, bool) {
    let Some((last_reply, reply)) =
        items
            .iter()
            .enumerate()
            .rev()
            .find_map(|(at, item)| match item {
                ConversationItem::Assistant(reply) => Some((at, reply)),
                _ => None,
            })
    else {
        return (false, false);
    };
    let after = items.get(last_reply + 1..).unwrap_or_default();
    let user = |item: &ConversationItem, pick: fn(&SyntheticReason) -> bool| {
        matches!(item, ConversationItem::User(user) if pick(&user.synthetic_reason))
    };
    if after
        .iter()
        .any(|item| user(item, SyntheticReason::starts_prompt_turn))
    {
        return (false, false);
    }
    let after_reminder = after
        .iter()
        .any(|item| user(item, |reason| *reason == SyntheticReason::SystemReminder));
    (after_reminder, reply.tool_calls.is_empty())
}

fn item_hash(item: &ConversationItem) -> u64 {
    json_hash(item)
}

fn json_hash(value: &impl serde::Serialize) -> u64 {
    struct HashWriter(std::collections::hash_map::DefaultHasher);
    impl std::io::Write for HashWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.write(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut writer = HashWriter(Default::default());
    let _ = serde_json::to_writer(&mut writer, value);
    writer.0.finish()
}

fn item_kind(item: &ConversationItem) -> &'static str {
    match item {
        ConversationItem::System(_) => "system",
        ConversationItem::User(_) => "user",
        ConversationItem::Assistant(_) => "assistant",
        ConversationItem::ToolResult(_) => "tool_result",
        ConversationItem::BackendToolCall(_) => "backend_tool_call",
        ConversationItem::Reasoning(_) => "reasoning",
    }
}

impl PrefixTrace {
    /// Records a main Messages call and its usage. Returns what to log when its
    /// cache read fell far below the previous call's prompt: the first item
    /// that differs from the previous request (none: the prefix was intact, so
    /// the entry expired or was evicted) and the gap since that request.
    pub(crate) fn observe(
        &mut self,
        mut sent: SentPrefix,
        usage: &TokenUsage,
    ) -> Option<serde_json::Value> {
        sent.prompt_tokens = usage.prompt_tokens;
        let previous = self.last.replace(sent);
        let previous = previous?;
        let current = self.last.as_ref()?;
        if previous.prompt_tokens < MIN_TRACED_PROMPT_TOKENS
            || f64::from(usage.cached_prompt_tokens)
                >= f64::from(previous.prompt_tokens) * BREAK_READ_SHARE
        {
            return None;
        }
        let first_changed = previous
            .hashes
            .iter()
            .zip(&current.hashes)
            .position(|(before, after)| before != after)
            .or_else(|| {
                (current.hashes.len() < previous.hashes.len()).then_some(current.hashes.len())
            });
        let changed_settings: Vec<&str> = SETTING_FIELDS
            .iter()
            .zip(previous.setting_hashes.iter().zip(&current.setting_hashes))
            .filter_map(|(name, (before, after))| (before != after).then_some(*name))
            .collect();
        let settings_changed = !changed_settings.is_empty();
        let tools_changed = changed_settings
            .iter()
            .any(|name| matches!(*name, "tools" | "deferred_tools"));
        Some(serde_json::json!({
            "first_changed_index": first_changed,
            "kind_before": first_changed.and_then(|at| previous.kinds.get(at).copied()),
            "kind_after": first_changed.and_then(|at| current.kinds.get(at).copied()),
            "items_before": previous.hashes.len(),
            "items_after": current.hashes.len(),
            "previous_prompt_tokens": previous.prompt_tokens,
            "prompt_tokens": usage.prompt_tokens,
            "cache_read_tokens": usage.cached_prompt_tokens,
            "cache_write_tokens": usage.cache_creation_prompt_tokens,
            "secs_since_previous": current.sent_at.duration_since(previous.sent_at).as_secs(),
            "changed_settings": changed_settings,
            "settings_changed": settings_changed,
            "tools_changed": tools_changed,
            "previous_cache_lifetime_secs": previous.cache_lifetime.map(|lifetime| lifetime.as_secs()),
            "cache_lifetime_secs": current.cache_lifetime.map(|lifetime| lifetime.as_secs()),
            "lifetime_changed": previous.cache_lifetime != current.cache_lifetime,
            "after_reminder": current.after_reminder,
            "after_no_tool_round": current.after_no_tool_round,
        }))
    }
}

/// The part of an [`PrefixTrace::observe`] report `/usage` shows as the last cache break.
pub(crate) fn cache_break(report: &serde_json::Value) -> distill_chat_state::CacheBreak {
    let kind = |key: &str| report[key].as_str().map(str::to_owned);
    let switch = |key: &str| report[key].as_bool().unwrap_or(false);
    let names = |key: &str| -> Vec<String> {
        report[key]
            .as_array()
            .map(|names| {
                names
                    .iter()
                    .filter_map(|name| name.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default()
    };
    distill_chat_state::CacheBreak {
        first_changed_index: report["first_changed_index"].as_u64(),
        changed_kind: kind("kind_before").or_else(|| kind("kind_after")),
        prompt_tokens: report["prompt_tokens"].as_u64().unwrap_or(0),
        cache_read_tokens: report["cache_read_tokens"].as_u64().unwrap_or(0),
        secs_since_previous: report["secs_since_previous"].as_u64().unwrap_or(0),
        settings_changed: switch("settings_changed"),
        changed_settings: names("changed_settings"),
        cache_lifetime_secs: report["previous_cache_lifetime_secs"].as_u64(),
        request_cache_lifetime_secs: report["cache_lifetime_secs"].as_u64(),
        lifetime_changed: switch("lifetime_changed"),
        tools_changed: switch("tools_changed"),
        after_reminder: switch("after_reminder"),
        after_no_tool_round: switch("after_no_tool_round"),
    }
}

#[cfg(test)]
mod tests {
    use distill_sampling_types::SyntheticReason;

    use super::*;

    fn call(name: &str, arguments: serde_json::Value) -> ToolCall {
        ToolCall {
            id: format!("call-{name}").into(),
            name: name.to_owned(),
            arguments: arguments.to_string().into(),
        }
    }

    fn round(calls: Vec<ToolCall>) -> Vec<ConversationItem> {
        let results = calls
            .iter()
            .map(|c| ConversationItem::tool_result(c.id.to_string(), "ok"))
            .collect::<Vec<_>>();
        let mut items = vec![ConversationItem::assistant_tool_calls(calls)];
        items.extend(results);
        items
    }

    fn turn(rounds: Vec<Vec<ToolCall>>) -> Vec<ConversationItem> {
        let mut items = vec![
            ConversationItem::system("sys"),
            ConversationItem::user("go"),
        ];
        for calls in rounds {
            items.extend(round(calls));
        }
        items
    }

    fn read() -> ToolCall {
        call("read_file", serde_json::json!({"target_file": "a.rs"}))
    }

    /// The round after a blocking wait or a foreground spawn usually waits
    /// again (a poll loop, the next child), and that wait can outlast five
    /// minutes: the request before it must carry the hour.
    #[test]
    fn a_round_that_blocked_on_work_asks_for_the_hour() {
        for blocking in [
            call(
                "get_command_or_task_output",
                serde_json::json!({"task_ids": ["t"], "timeout_ms": 600_000}),
            ),
            call("wait_tasks", serde_json::json!({"task_ids": ["t"]})),
            call(
                "spawn_subagent",
                serde_json::json!({"prompt": "p", "run_in_background": false}),
            ),
        ] {
            let name = blocking.name.clone();
            assert!(
                long_wait_likely(&turn(vec![vec![read()], vec![blocking]])),
                "{name}"
            );
        }
        // A status poll does not block.
        let poll = call(
            "get_command_or_task_output",
            serde_json::json!({"task_ids": ["t"]}),
        );
        assert!(!long_wait_likely(&turn(vec![vec![poll]])));
    }

    /// A round that starts background work is usually followed by a wait on
    /// it; later ordinary rounds go back to the cheaper five-minute write.
    #[test]
    fn background_work_asks_for_the_hour_only_in_the_round_that_started_it() {
        let spawn = call("spawn_subagent", serde_json::json!({"prompt": "p"}));
        let server = call(
            "run_terminal_command",
            serde_json::json!({"command": "make", "is_background": "true"}),
        );
        for started in [spawn, server] {
            assert!(long_wait_likely(&turn(vec![vec![read()], vec![started.clone()]])));
            assert!(
                !long_wait_likely(&turn(vec![vec![started], vec![read()], vec![read()]])),
                "an older start must not keep the rest of the turn on the 2x one-hour write"
            );
        }
        assert!(!long_wait_likely(&turn(vec![vec![read()], vec![read()]])));
    }

    /// A finished wait from an earlier round, or anything from an earlier
    /// prompt turn, says nothing about the wait ahead.
    #[test]
    fn earlier_waits_and_earlier_turns_do_not_count() {
        let wait = call("wait_tasks", serde_json::json!({}));
        assert!(!long_wait_likely(&turn(vec![
            vec![wait.clone()],
            vec![read()]
        ])));

        let mut items = turn(vec![vec![call(
            "spawn_subagent",
            serde_json::json!({"prompt": "p"}),
        )]]);
        items.push(ConversationItem::user("next question"));
        assert!(!long_wait_likely(&items));
        items.extend(round(vec![read()]));
        assert!(!long_wait_likely(&items));

        // A mid-turn reminder is not a new turn.
        let mut items = turn(vec![vec![call(
            "spawn_subagent",
            serde_json::json!({"prompt": "p"}),
        )]]);
        let mut reminder = ConversationItem::user("reminder");
        if let ConversationItem::User(user) = &mut reminder {
            user.synthetic_reason = SyntheticReason::SystemReminder;
        }
        items.push(reminder);
        assert!(long_wait_likely(&items));
    }

    fn usage(prompt: u32, cached: u32) -> TokenUsage {
        TokenUsage {
            prompt_tokens: prompt,
            cached_prompt_tokens: cached,
            ..Default::default()
        }
    }

    /// The trace exists to find the remaining cache breaks: when a call reads
    /// far less than the previous call sent, it names the first item that
    /// differs (an old item rewritten), or none when the prefix was intact
    /// (the entry expired). Normal tip growth logs nothing.
    #[test]
    fn a_broken_read_names_the_first_changed_item() {
        let mut trace = PrefixTrace::default();
        let history = turn(vec![vec![read()], vec![read()], vec![read()]]);
        assert!(
            trace
                .observe(SentPrefix::of(&history), &usage(50_000, 0))
                .is_none(),
            "first call"
        );

        let mut grown = history.clone();
        grown.extend(round(vec![read()]));
        assert!(
            trace
                .observe(SentPrefix::of(&grown), &usage(52_000, 49_000))
                .is_none(),
            "warm"
        );

        let mut edited = grown.clone();
        edited[3] =
            ConversationItem::tool_result("call-read_file", "[Tool result omitted — too old]");
        let report = trace
            .observe(SentPrefix::of(&edited), &usage(52_000, 1_000))
            .expect("a break is reported");
        assert_eq!(report["first_changed_index"], 3);
        assert_eq!(report["kind_before"], "tool_result");
        assert!(
            !report.to_string().contains("too old"),
            "no content in the report"
        );

        let report = trace
            .observe(SentPrefix::of(&edited), &usage(52_000, 0))
            .expect("an intact prefix that missed is reported");
        assert!(report["first_changed_index"].is_null(), "{report}");
    }

    /// `/usage` shows the last break: where the prefix changed (index and kind), or no index when
    /// the prefix was intact and the entry had expired.
    #[test]
    fn a_break_report_becomes_the_usage_line() {
        let mut trace = PrefixTrace::default();
        let history = turn(vec![vec![read()], vec![read()]]);
        trace.observe(SentPrefix::of(&history), &usage(50_000, 0));
        let mut edited = history.clone();
        edited[3] = ConversationItem::tool_result("call-read_file", "rewritten");
        let report = trace
            .observe(SentPrefix::of(&edited), &usage(50_000, 2_000))
            .expect("a break is reported");
        let changed = cache_break(&report);
        assert_eq!(changed.first_changed_index, Some(3));
        assert_eq!(changed.changed_kind.as_deref(), Some("tool_result"));
        assert_eq!(changed.cache_read_tokens, 2_000);
        assert!(changed.changed_settings.is_empty());

        let report = trace
            .observe(SentPrefix::of(&edited), &usage(50_000, 0))
            .expect("an intact prefix that missed is reported");
        let expired = cache_break(&report);
        assert_eq!(expired.first_changed_index, None);
        assert_eq!(expired.changed_kind, None);
    }

    /// A tool family joining (or an effort change) breaks the cache with every item intact; it must
    /// not read as an expiry, and the previous lifetime lets `/usage` tell a 3s gap from a real one.
    #[test]
    fn an_intact_prefix_names_a_settings_change_and_the_previous_lifetime() {
        let history = turn(vec![vec![read()], vec![read()]]);
        let request = |tools: Vec<&str>| distill_sampling_types::ConversationRequest {
            items: history.clone(),
            tools: tools
                .into_iter()
                .map(|name| distill_sampling_types::ToolSpec {
                    name: name.to_owned(),
                    description: None,
                    parameters: serde_json::json!({}),
                })
                .collect(),
            ..Default::default()
        };
        let mut trace = PrefixTrace::default();
        let mut first = SentPrefix::of_request(&request(vec!["read_file"]));
        first.cache_lifetime = Some(std::time::Duration::from_secs(300));
        trace.observe(first, &usage(50_000, 0));
        let report = trace
            .observe(
                SentPrefix::of_request(&request(vec!["read_file", "mcp__extra"])),
                &usage(50_000, 0),
            )
            .expect("a break is reported");
        let changed = cache_break(&report);
        assert_eq!(changed.first_changed_index, None);
        assert!(changed.settings_changed);
        assert_eq!(changed.changed_settings, ["tools"]);
        assert_eq!(changed.cache_lifetime_secs, Some(300));

        let report = trace
            .observe(
                SentPrefix::of_request(&request(vec!["read_file", "mcp__extra"])),
                &usage(50_000, 0),
            )
            .expect("an intact prefix that missed is reported");
        assert!(!cache_break(&report).settings_changed);
    }

    /// "tools or settings changed" says nothing about what to undo: a break names the settings
    /// whose hash moved, in a fixed order, so `/usage` can say "model changed".
    #[test]
    fn a_break_names_the_settings_that_changed() {
        let history = turn(vec![vec![read()], vec![read()]]);
        let request =
            |tools: Vec<&str>,
             model: &str,
             effort: Option<distill_sampling_types::ReasoningEffort>| {
                distill_sampling_types::ConversationRequest {
                    items: history.clone(),
                    tools: tools
                        .into_iter()
                        .map(|name| distill_sampling_types::ToolSpec {
                            name: name.to_owned(),
                            description: None,
                            parameters: serde_json::json!({}),
                        })
                        .collect(),
                    model: Some(model.to_owned()),
                    reasoning_effort: effort,
                    ..Default::default()
                }
            };
        let mut trace = PrefixTrace::default();
        trace.observe(
            SentPrefix::of_request(&request(vec!["read_file"], "claude-a", None)),
            &usage(50_000, 0),
        );
        let report = trace
            .observe(
                SentPrefix::of_request(&request(vec!["read_file"], "claude-b", None)),
                &usage(50_000, 0),
            )
            .expect("a break is reported");
        let changed = cache_break(&report);
        assert!(changed.settings_changed && !changed.tools_changed);
        assert_eq!(changed.changed_settings, ["model"]);

        // Two settings move at once: the fixed order, not the order of comparison.
        let report = trace
            .observe(
                SentPrefix::of_request(&request(
                    vec!["read_file", "mcp__extra"],
                    "claude-b",
                    Some(distill_sampling_types::ReasoningEffort::High),
                )),
                &usage(50_000, 0),
            )
            .expect("a break is reported");
        let changed = cache_break(&report);
        assert!(changed.settings_changed && changed.tools_changed);
        assert_eq!(changed.changed_settings, ["tools", "reasoning_effort"]);
    }

    /// By default no request asks for the hour, even right after a blocking wait: the upgrade
    /// itself re-writes the warm prefix at 2x. `auto` keeps the per-request choice as it was.
    #[test]
    fn the_hour_is_asked_for_only_with_extended_ttl_auto() {
        let after_wait = turn(vec![
            vec![read()],
            vec![call("wait_tasks", serde_json::json!({"task_ids": ["t"]}))],
        ]);
        assert_eq!(ExtendedTtl::from_setting(None), ExtendedTtl::Off);
        assert_eq!(ExtendedTtl::from_setting(Some("off")), ExtendedTtl::Off);
        assert_eq!(ExtendedTtl::from_setting(Some(" auto ")), ExtendedTtl::Auto);
        assert_eq!(ExtendedTtl::from_setting(Some("sticky")), ExtendedTtl::Off);

        assert!(!long_cache_ttl(ExtendedTtl::Off, &after_wait));
        assert!(long_cache_ttl(ExtendedTtl::Auto, &after_wait));
        assert!(!long_cache_ttl(
            ExtendedTtl::Auto,
            &turn(vec![vec![read()], vec![read()]])
        ));
        // A request that does not ask gets the five minutes on Anthropic's own endpoint.
        let lifetime = |asked| {
            distill_sampler::prompt_cache_lifetime(
                "https://api.anthropic.com",
                &distill_sampling_types::ApiBackend::Messages,
                "claude-model",
                asked,
            )
        };
        assert_eq!(
            lifetime(long_cache_ttl(ExtendedTtl::Off, &after_wait)),
            Some(std::time::Duration::from_secs(300))
        );
    }

    /// The settings hash does not cover the lifetime, so a request that moved a warm five-minute
    /// prefix to the hour read as "prefix intact, settings unchanged, a few seconds" with no cause.
    /// The report carries this request's lifetime and the change, and tells tools from the rest.
    #[test]
    fn a_break_names_this_requests_lifetime_and_whether_it_changed() {
        let history = turn(vec![vec![read()], vec![read()]]);
        let lived = |lifetime_secs: u64| {
            let mut sent = SentPrefix::of(&history);
            sent.cache_lifetime = Some(std::time::Duration::from_secs(lifetime_secs));
            sent
        };
        let mut trace = PrefixTrace::default();
        trace.observe(lived(300), &usage(50_000, 0));
        let report = trace
            .observe(lived(3_600), &usage(50_000, 0))
            .expect("a break is reported");
        let switched = cache_break(&report);
        assert_eq!(switched.first_changed_index, None);
        assert!(!switched.settings_changed && !switched.tools_changed);
        assert_eq!(switched.cache_lifetime_secs, Some(300));
        assert_eq!(switched.request_cache_lifetime_secs, Some(3_600));
        assert!(switched.lifetime_changed);
        assert_eq!(
            switched.cause(),
            distill_chat_state::CacheBreakCause::LifetimeChanged
        );

        let report = trace
            .observe(lived(3_600), &usage(50_000, 0))
            .expect("an intact prefix that missed is reported");
        assert!(!cache_break(&report).lifetime_changed);

        let with_effort = |effort| distill_sampling_types::ConversationRequest {
            items: history.clone(),
            reasoning_effort: effort,
            ..Default::default()
        };
        let mut trace = PrefixTrace::default();
        trace.observe(
            SentPrefix::of_request(&with_effort(None)),
            &usage(50_000, 0),
        );
        let report = trace
            .observe(
                SentPrefix::of_request(&with_effort(Some(
                    distill_sampling_types::ReasoningEffort::High,
                ))),
                &usage(50_000, 0),
            )
            .expect("a break is reported");
        let effort = cache_break(&report);
        assert!(effort.settings_changed && !effort.tools_changed);
    }

    /// Requests after a round that ended in a reminder or without a tool call miss often; the trace
    /// marks them, but only inside the prompt turn: a human message starts a new turn instead.
    #[test]
    fn a_request_after_a_reminder_or_a_toolless_round_is_marked() {
        let mut reminder = ConversationItem::user("<system-reminder>check</system-reminder>");
        if let ConversationItem::User(user) = &mut reminder {
            user.synthetic_reason = SyntheticReason::SystemReminder;
        }
        let mut toolless = turn(vec![vec![read()]]);
        toolless.push(ConversationItem::assistant("done"));
        toolless.push(reminder.clone());
        assert_eq!(round_context(&toolless), (true, true));

        let mut after_tools = turn(vec![vec![read()]]);
        after_tools.push(reminder);
        assert_eq!(round_context(&after_tools), (true, false));

        assert_eq!(round_context(&turn(vec![vec![read()]])), (false, false));

        let mut next_turn = turn(vec![vec![read()]]);
        next_turn.push(ConversationItem::assistant("done"));
        next_turn.push(ConversationItem::user("next question"));
        assert_eq!(round_context(&next_turn), (false, false));
    }
}
