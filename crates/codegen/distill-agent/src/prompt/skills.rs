// Modified for Distill by Samuel Fajreldines, 2026.
//! Skill and command discovery for system prompt injection.
//!
//! Discovers skills in priority order across local, repo, optional workspace-user, user, bundled, config-path, and plugin sources.
//! Parsing primitives live in `distill_tools::implementations::skills::discovery`.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::plugins::discovery::PluginScope;
use crate::prompt::paths::expand_tilde;
use distill_tools::implementations::skills::types::skill_name_from_path;
pub use distill_tools::implementations::skills::types::{SkillInfo, SkillScope};
/// Re-export so agent-side discovery (and the shell) can name the resolved vendor-compat config without reaching into `distill_tools` directly.
pub use distill_tools::types::compat::CompatConfig;

use distill_tools::implementations::skills::discovery::{
    COMMAND_SUBDIR, SKILL_SUBDIRS, find_command_paths, find_skill_md_paths, find_skill_paths,
    is_valid_skill_name, normalize_skill_name, parse_skill_files, scan_md_files, walk_for_skill_md,
};

/// Maximum number of compact skill descriptors sent to the model for one task.
/// The full `SkillInfo` catalog remains owned by discovery and the skill tool.
pub const MODEL_SKILL_DESCRIPTOR_LIMIT: usize = 8;
const MODEL_SKILL_DESCRIPTION_CHARS: usize = 180;

const SKILL_STOP_WORDS: &[&str] = &[
    "a", "an", "and", "are", "as", "at", "code", "do", "file", "files", "for", "from", "in", "is",
    "it", "make", "my", "of", "on", "please", "skill", "skills", "the", "this", "to", "use",
    "with",
];

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct SkillsConfig {
    /// Additional skill locations to load.
    /// Each entry is a `SKILL.md` file or a directory walked recursively.
    /// Supports `~` expansion.
    #[serde(default)]
    pub paths: Vec<String>,

    /// Path prefixes to exclude.
    /// Any skill whose resolved path starts with one of these entries is filtered out.
    /// Supports `~` expansion.
    #[serde(default)]
    pub ignore: Vec<String>,

    /// Skill names that are disabled.
    /// Disabled skills remain in the list (unlike `ignore` which hides them entirely).
    /// They are excluded from the system prompt and skill tool invocation.
    #[serde(default)]
    pub disabled: Vec<String>,

    /// Skill dirs the launcher injects after syncing from the server (tagged `Server` scope).
    #[serde(default)]
    pub server_skill_dirs: Vec<String>,

    /// Skill dirs the launcher injects for skills bundled with the platform (tagged `Bundled` scope).
    #[serde(default)]
    pub bundled_skill_dirs: Vec<String>,
}

/// Empty discovery roots still require trust; only the supplied project roots are checked.
pub fn has_project_skill_dirs_in<'a>(chain_dirs: impl IntoIterator<Item = &'a Path>) -> bool {
    // All vendors must gate regardless of the runtime compatibility settings.
    let config_dirs = CompatConfig::default().skill_config_dirs();
    chain_dirs.into_iter().any(|dir| {
        config_dirs.iter().any(|config_dir| {
            let config_dir = dir.join(config_dir);
            SKILL_SUBDIRS
                .iter()
                .copied()
                .chain(std::iter::once(COMMAND_SUBDIR))
                .any(|subdir| config_dir.join(subdir).is_dir())
        })
    })
}

/// List discovered skills. Priority: local, intermediate, repo, user, extra paths, server, then bundled.
/// Same-name skills from higher-priority sources override. `working_directory: None` returns only User-scoped skills.
/// `compat` gates vendor dirs; `CompatConfig::default()` preserves all-vendors behavior.
/// `project_trusted` omits the project chain when false.
pub async fn list_skills(
    working_directory: Option<&str>,
    config: &SkillsConfig,
    compat: CompatConfig,
    project_trusted: bool,
) -> Vec<SkillInfo> {
    list_skills_with_plugins(working_directory, config, None, compat, project_trusted).await
}

/// List discovered skills including plugin-provided skills.
/// Native skills always win bare-name resolution; qualified plugin entries (`my-plugin:hello`) are preserved on collision.
/// Untrusted projects skip project roots and the workspace-user overlay.
pub async fn list_skills_with_plugins(
    working_directory: Option<&str>,
    config: &SkillsConfig,
    plugins: Option<&crate::plugins::PluginRegistry>,
    compat: CompatConfig,
    project_trusted: bool,
) -> Vec<SkillInfo> {
    let _skill_discovery_timer = crate::timing::timer("skill_discovery");
    let workspace_user_dir = crate::prompt::workspace_user::optional_workspace_user_dir();
    let distill_home = distill_tools::util::distill_home::distill_home();

    let (discovery_cwd, discovery_user_dir) = if project_trusted {
        (working_directory, workspace_user_dir.as_deref())
    } else {
        (None, None)
    };
    let mut skills =
        list_skills_with_options(discovery_cwd, discovery_user_dir, &distill_home, compat).await;

    let git_root = working_directory
        .map(Path::new)
        .and_then(|cwd| crate::repo::RepoDirChain::resolve(cwd).git_root);
    skills.extend(collect_config_skills(&config.paths, git_root.as_deref()));

    skills.extend(collect_injected_skills(
        &config.server_skill_dirs,
        SkillScope::Server,
    ));
    skills.extend(collect_injected_skills(
        &config.bundled_skill_dirs,
        SkillScope::Bundled,
    ));
    // The 100x skills, extracted from the binary at start-up (`distill_x100`).
    let x100_skills = distill_home.join("x100").join("skills");
    if x100_skills.is_dir() {
        skills.extend(collect_injected_skills(
            &[x100_skills.to_string_lossy().into_owned()],
            SkillScope::Bundled,
        ));
    }

    let mut skills = filter_skills(skills, &config.ignore);
    skills.sort_by_key(|s| s.scope);

    let mut merged = merge_skills_with_plugins(skills, collect_plugin_skills(plugins));

    // Mark disabled skills
    // Disabled skills remain in the list (unlike `ignore` which hides them) but are excluded from the system prompt and skill tool invocation
    if !config.disabled.is_empty() {
        let disabled_set: HashSet<&str> = config.disabled.iter().map(|s| s.as_str()).collect();
        for skill in &mut merged {
            if disabled_set.contains(skill.name.as_str()) {
                skill.enabled = false;
            }
        }
    }

    merged
}

/// Return signal-bearing words in a request or skill description.
///
/// Hyphenated and namespaced skill names contribute both their complete token
/// and their components, so `browser-screenshot` can match a request that says
/// "browser screenshot". This is deliberately a small deterministic matcher,
/// not a second discovery index.
fn signal_terms(text: &str) -> HashSet<String> {
    let mut terms = HashSet::new();
    for raw in text.split(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_' && c != ':')
    {
        let raw = raw.trim().to_ascii_lowercase();
        if raw.len() < 2 {
            continue;
        }
        if !SKILL_STOP_WORDS.contains(&raw.as_str()) {
            terms.insert(raw.clone());
        }
        for part in raw.split(['-', '_', ':']) {
            if part.len() >= 2 && !SKILL_STOP_WORDS.contains(&part) {
                terms.insert(part.to_owned());
            }
        }
    }
    terms
}

/// How a request spelled a token that may name a skill.
#[derive(Clone, Copy, PartialEq, Eq)]
enum NameMark {
    /// A plain word: "review", "implement".
    Bare,
    /// `$name` or a backticked name.
    Marked,
    /// `/name`, the slash-command form.
    Slash,
}

fn request_name_tokens(request: &str) -> impl Iterator<Item = (String, NameMark)> + '_ {
    request.split_whitespace().filter_map(|raw| {
        let outer = raw.trim_matches(|c: char| {
            matches!(
                c,
                '"' | '\'' | '(' | ')' | '[' | ']' | '{' | '}' | ',' | '.' | ';'
            )
        });
        let backticked = outer.len() > 1 && outer.starts_with('`') && outer.ends_with('`');
        let token = raw.trim_matches(|c: char| {
            matches!(
                c,
                '`' | '"' | '\'' | '(' | ')' | '[' | ']' | '{' | '}' | ',' | '.' | ';'
            )
        });
        let (token, mark) = if let Some(name) = token.strip_prefix('/') {
            (name, NameMark::Slash)
        } else if let Some(name) = token.strip_prefix('$') {
            (name, NameMark::Marked)
        } else if backticked {
            (token, NameMark::Marked)
        } else {
            (token, NameMark::Bare)
        };
        (!token.is_empty()).then(|| (token.to_ascii_lowercase(), mark))
    })
}

fn skill_name_matches(skill: &SkillInfo, name: &str) -> bool {
    skill.name.eq_ignore_ascii_case(name)
        || skill.label().eq_ignore_ascii_case(name)
        || skill.dedup_key().eq_ignore_ascii_case(name)
}

/// Explicit skill names in a user request, returned as stable dedup keys.
/// Only `/name`, `$name` and backticked names are pins: a bare word such as
/// "review" or "implement" is ordinary prose and is left to the ranking. A
/// manual-only (`disable_model_invocation`) skill is pinned only by its slash
/// form. A description match is never treated as an explicit pin.
pub fn explicit_skill_pins(request: &str, catalog: &[SkillInfo]) -> Vec<String> {
    let mut pins = Vec::new();
    for (token, mark) in request_name_tokens(request) {
        if mark == NameMark::Bare {
            continue;
        }
        for skill in catalog
            .iter()
            .filter(|skill| skill.enabled)
            .filter(|skill| !skill.disable_model_invocation || mark == NameMark::Slash)
        {
            if skill_name_matches(skill, &token) && !pins.contains(&skill.dedup_key()) {
                pins.push(skill.dedup_key());
            }
        }
    }
    pins
}

fn skill_match_score(request_terms: &HashSet<String>, skill: &SkillInfo) -> usize {
    let name_terms = signal_terms(&format!(
        "{} {} {}",
        skill.name,
        skill.label(),
        skill.dedup_key()
    ));
    let content_terms = signal_terms(&format!(
        "{} {} {}",
        skill.description,
        skill.when_to_use.as_deref().unwrap_or_default(),
        skill.path
    ));
    request_terms.iter().fold(0, |score, term| {
        score
            + if name_terms.contains(term) {
                5
            } else if content_terms.contains(term) {
                1
            } else {
                0
            }
    })
}

/// Select compact model-facing descriptors from the entire catalog.
///
/// Ordering is independent of discovery order: pinned/active skills win, then
/// request overlap, then the stable skill key and path. A zero score means no
/// candidate is emitted, while explicit and active pins are retained even when
/// they exceed the ordinary bound. The returned `SkillInfo` values are clones
/// so callers can shorten only descriptor text without changing discovery,
/// slash commands, or lossless skill bodies.
pub fn select_model_skills(
    request: &str,
    catalog: &[SkillInfo],
    pinned_names: &[String],
    active_names: &[String],
    limit: usize,
) -> Vec<SkillInfo> {
    let request_terms = signal_terms(request);
    let mut ranked: Vec<(bool, bool, usize, &SkillInfo)> = catalog
        .iter()
        .filter(|skill| skill.enabled)
        .filter_map(|skill| {
            let pinned = pinned_names
                .iter()
                .any(|name| skill_name_matches(skill, name));
            let active = active_names
                .iter()
                .any(|name| skill_name_matches(skill, name));
            if skill.disable_model_invocation && !pinned && !active {
                return None;
            }
            let score = skill_match_score(&request_terms, skill);
            (pinned || active || score > 0).then_some((pinned, active, score, skill))
        })
        .collect();
    ranked.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| b.1.cmp(&a.1))
            .then_with(|| b.2.cmp(&a.2))
            .then_with(|| a.3.dedup_key().cmp(&b.3.dedup_key()))
            .then_with(|| a.3.path.cmp(&b.3.path))
    });

    let pin_count = ranked
        .iter()
        .filter(|(pinned, active, _, _)| *pinned || *active)
        .count();
    let take = limit.max(pin_count);
    let mut seen = HashSet::new();
    ranked
        .into_iter()
        .filter_map(|(_, _, _, skill)| seen.insert(skill.dedup_key()).then(|| skill.clone()))
        .take(take)
        .collect()
}

/// Skill names present in a loaded `<skill name="...">` block. This lets a
/// later prompt refresh retain a skill already in active use without treating
/// every name in the catalog announcement as active.
pub fn skill_names_in_use(text: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find("<skill name=\"") {
        let value = &rest[start + "<skill name=\"".len()..];
        let Some(end) = value.find('"') else {
            break;
        };
        let name = &value[..end];
        if !name.is_empty() && !names.iter().any(|existing| existing == name) {
            names.push(name.to_owned());
        }
        rest = &value[end + 1..];
    }
    names
}

fn truncate_chars(text: &str, limit: usize) -> String {
    let mut result: String = text.chars().take(limit).collect();
    if text.chars().count() > limit {
        result.push('…');
    }
    result
}

fn xml_attribute(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn compact_model_skill_descriptors(skills: &[SkillInfo]) -> Vec<SkillInfo> {
    let mut compact: Vec<SkillInfo> = skills
        .iter()
        .cloned()
        .map(|mut skill| {
            skill.description = truncate_chars(&skill.description, MODEL_SKILL_DESCRIPTION_CHARS);
            skill.when_to_use = skill
                .when_to_use
                .as_deref()
                .map(|text| truncate_chars(text, MODEL_SKILL_DESCRIPTION_CHARS));
            skill
        })
        .collect();
    // Selection has already authorized these explicit/active pins for this
    // model-facing projection. The ordinary announcement formatter filters
    // manual-only skills, so render a projection-only clone without changing
    // the authoritative catalog or invocation policy.
    for skill in &mut compact {
        skill.disable_model_invocation = false;
    }
    compact
}

/// Render only the model-facing rows used by a custom first-user-message
/// template. The caller owns the surrounding template/envelope, so this is
/// intentionally the same row renderer used by [`render_model_skill_descriptors`].
/// When skills were omitted, the recovery node keeps the existing full-catalog
/// handle reachable from templates that receive rows instead of the envelope.
pub fn render_model_skill_descriptor_rows(
    skills: &[SkillInfo],
    read_tool_name: &str,
    recovery_path: Option<&str>,
) -> String {
    let rows = render_model_skill_descriptor_rows_base(skills);
    let Some(recovery_path) = recovery_path else {
        return rows;
    };
    let recovery = xml_attribute(recovery_path);
    let read_tool = xml_attribute(read_tool_name);
    let recovery_node = format!(
        "<skill_recovery fullPath=\"{recovery}\" description=\"Omitted skills remain available through normal discovery and are not disabled. Use the {read_tool} tool on this path to recover the full catalog.\" />"
    );
    if rows.is_empty() {
        recovery_node
    } else {
        format!("{rows}\n\n{recovery_node}")
    }
}

fn render_model_skill_descriptor_rows_base(skills: &[SkillInfo]) -> String {
    let compact = compact_model_skill_descriptors(skills);
    let mut announced = HashSet::new();
    distill_tools::types::skill_discovery_tracker::format_announcement_xml(
        &compact,
        &mut announced,
        None,
        None,
        distill_tools::types::skill_discovery_tracker::XmlRenderMode::Verbatim,
    )
    .unwrap_or_default()
}

/// Render the selected descriptors in the same envelope used by existing
/// discovery announcements. It never serializes `SkillInfo::body`; loaded
/// instructions therefore remain lossless in the full catalog and on skill
/// invocation while the request carries only metadata and a recovery path.
///
/// `other_names` lists the omitted skills by name only, so the model still sees
/// the whole catalog at a fraction of its size; it renders only next to a
/// recovery path, which is where their descriptions and paths live.
pub fn render_model_skill_descriptors(
    skills: &[SkillInfo],
    other_names: &[String],
    read_tool_name: &str,
    recovery_path: Option<&str>,
) -> String {
    let rows = render_model_skill_descriptor_rows_base(skills);
    let read_tool = xml_attribute(read_tool_name);
    let recovery = recovery_path.map(xml_attribute);
    let availability = if recovery.is_some() {
        "Omitted skills remain available through normal discovery and are not disabled."
    } else {
        "These are the complete available descriptors for this request."
    };
    let recovery_note = recovery.as_ref().map_or_else(String::new, |path| {
        format!(" Full catalog index for recovery: use the {read_tool} tool on {path}.")
    });
    let others = if recovery.is_some() && !other_names.is_empty() {
        let names: Vec<String> = other_names.iter().map(|name| xml_attribute(name)).collect();
        format!(
            "\n<other_skills description=\"Also available, listed by name only. Look up a skill's path in the full catalog index before reading it.\">{}</other_skills>",
            names.join(", ")
        )
    } else {
        String::new()
    };
    format!(
        "<agent_skills>\n<available_skills description=\"Selected skill descriptors for this request. Use the {read_tool} tool with each absolute path for full instructions. {availability}{recovery_note}\">\n{rows}\n</available_skills>{others}\n</agent_skills>"
    )
}

/// Selects descriptors from a ranking computed elsewhere (the Jev P6 pass):
/// explicit and active pins first, then ranked skills in order, `limit` in
/// total. Pins are kept even beyond `limit`, as in [`select_model_skills`].
pub fn select_ranked_skills(
    catalog: &[SkillInfo],
    pinned_names: &[String],
    active_names: &[String],
    ranked_keys: &[String],
    limit: usize,
) -> Vec<SkillInfo> {
    let mut seen = HashSet::new();
    let mut selected: Vec<SkillInfo> = catalog
        .iter()
        .filter(|skill| skill.enabled)
        .filter(|skill| {
            pinned_names
                .iter()
                .chain(active_names)
                .any(|name| skill_name_matches(skill, name))
        })
        .filter(|skill| seen.insert(skill.dedup_key()))
        .cloned()
        .collect();
    let take = limit.max(selected.len());
    for key in ranked_keys {
        if selected.len() >= take {
            break;
        }
        if let Some(skill) = catalog.iter().find(|skill| {
            skill.enabled && !skill.disable_model_invocation && skill.dedup_key() == *key
        }) && seen.insert(skill.dedup_key())
        {
            selected.push(skill.clone());
        }
    }
    selected
}

/// Canonical source of all config directories that may contain skills.
///
/// Both skill discovery and the file watcher call this function so they agree on which directories matter.
pub fn collect_skill_config_dirs(
    cwd: Option<&Path>,
    workspace_user_dir: Option<&Path>,
    global_dir: &Path,
    config_paths: &[String],
    compat: CompatConfig,
) -> Vec<PathBuf> {
    let project_sources = cwd.map(|cwd| {
        crate::repo::StartupProjectSources::with_workspace_user(
            cwd,
            workspace_user_dir.map(Path::to_path_buf),
        )
    });
    collect_skill_config_dirs_from_sources(
        project_sources.as_ref(),
        global_dir,
        config_paths,
        compat,
    )
}

fn collect_skill_config_dirs_from_sources(
    project_sources: Option<&crate::repo::StartupProjectSources>,
    global_dir: &Path,
    config_paths: &[String],
    compat: CompatConfig,
) -> Vec<PathBuf> {
    let distill_home = global_dir.to_path_buf();
    let mut dirs = Vec::new();
    let mut seen = HashSet::new();

    // Helper: add if the directory exists and hasn't been seen yet.
    let mut try_add = |dir: PathBuf| {
        if !dir.is_dir() {
            return;
        }
        let canonical = dunce::canonicalize(&dir).unwrap_or_else(|_| dir.clone());
        if seen.insert(canonical) {
            dirs.push(dir);
        }
    };

    // Vendor dirs (`.claude`/`.cursor`) are gated by the resolved compat config; `.grok` and `.agents` are always present
    // When all cells are on, this list equals the historical `[".grok", ".agents", ".claude", ".cursor"]`
    let config_dir_names = compat.skill_config_dirs();

    if let Some(project_sources) = project_sources {
        for dir in project_sources.skill_dirs() {
            for name in &config_dir_names {
                try_add(dir.join(name));
            }
        }
    }

    // Priority 3: Global user dirs. `.grok` comes from `distill_home` (which may be overridden), so it's handled separately.
    // `.agents` is always added, while `.claude`/`.cursor` are gated by the skills compat cells
    try_add(distill_home);
    if let Some(home) = distill_dirs::home_dir() {
        try_add(home.join(".agents"));
        if compat.claude.skills {
            try_add(home.join(".claude"));
        }
        if compat.cursor.skills {
            try_add(home.join(".cursor"));
        }
    }

    // Priority 4: Config paths (skills.paths entries).
    for raw in config_paths {
        let expanded = expand_tilde(raw);
        if expanded.is_dir() {
            try_add(expanded);
        } else if expanded.is_file()
            && let Some(parent) = expanded.parent()
        {
            try_add(parent.to_path_buf());
        }
    }

    dirs
}

/// Determine the skill scope for a config directory based on its location relative to `cwd`, `git_root`, and the user's home directory.
fn scope_for_config_dir(dir: &Path, cwd: Option<&Path>, git_root: Option<&Path>) -> SkillScope {
    // Home-level dirs (e.g. ~/.grok/, ~/.agents/, ~/.claude/) are User scope.
    if let Some(home) = distill_dirs::home_dir()
        && dir.parent() == Some(home.as_path())
    {
        return SkillScope::User;
    }

    // Dir whose parent is cwd is Local scope.
    if let Some(cwd) = cwd
        && dir.parent() == Some(cwd)
    {
        return SkillScope::Local;
    }

    // Dir under git root is Repo scope.
    if let Some(root) = git_root
        && dir.starts_with(root)
    {
        return SkillScope::Repo;
    }

    SkillScope::User
}

/// Collect paths into `out`, deduplicating by canonical path.
/// Skill/command discovery does not consult `.gitignore` — those roots are often ignored but still expected to load.
/// Hiding a skill uses `[skills] ignore`. AGENTS.md discovery still honors gitignore.
fn collect_discovered_paths(
    paths: impl IntoIterator<Item = PathBuf>,
    scope: SkillScope,
    seen: &mut HashSet<PathBuf>,
    out: &mut Vec<(PathBuf, SkillScope)>,
) {
    for path in paths {
        let canonical = dunce::canonicalize(&path).unwrap_or_else(|_| path.clone());
        if seen.insert(canonical) {
            out.push((path, scope));
        }
    }
}

/// Discover skills and commands from config dirs, workspace, and bundled paths.
/// Skills are collected before commands so they win name collisions via first-seen-wins dedup.
/// Returns only global skills when `working_directory` is `None`.
async fn list_skills_with_options(
    working_directory: Option<&str>,
    workspace_user_dir: Option<&Path>,
    global_dir: &Path,
    compat: CompatConfig,
) -> Vec<SkillInfo> {
    let _discover_span =
        tracing::info_span!("skills.discover", skill_count = tracing::field::Empty).entered();
    let cwd = working_directory.map(PathBuf::from);
    let project_sources = cwd.as_ref().map(|cwd| {
        crate::repo::StartupProjectSources::with_workspace_user(
            cwd,
            workspace_user_dir.map(Path::to_path_buf),
        )
    });
    let git_root = project_sources
        .as_ref()
        .and_then(|sources| sources.chain.git_root.as_deref());

    let config_dirs =
        collect_skill_config_dirs_from_sources(project_sources.as_ref(), global_dir, &[], compat);

    let mut skill_files: Vec<(PathBuf, SkillScope)> = Vec::new();
    let mut seen_canonical_paths = HashSet::new();

    for config_dir in &config_dirs {
        let scope = scope_for_config_dir(config_dir, cwd.as_deref(), git_root);

        // Skills before commands: skills win name collisions.
        collect_discovered_paths(
            find_skill_paths(config_dir),
            scope,
            &mut seen_canonical_paths,
            &mut skill_files,
        );
        collect_discovered_paths(
            find_command_paths(config_dir),
            scope,
            &mut seen_canonical_paths,
            &mut skill_files,
        );
    }

    let bundled_dir = global_dir.join("bundled");
    collect_discovered_paths(
        find_skill_paths(&bundled_dir),
        SkillScope::Bundled,
        &mut seen_canonical_paths,
        &mut skill_files,
    );

    let skills = parse_skill_files(skill_files);
    tracing::Span::current().record("skill_count", skills.len() as i64);
    skills
}

/// Collect and parse skills from `SkillsConfig.paths` entries.
/// Each entry is a SKILL.md file or a directory to walk. `~` is expanded.
/// Scope is `Repo` if the path falls inside `git_root`, otherwise `User`.
fn collect_config_skills(config_paths: &[String], git_root: Option<&Path>) -> Vec<SkillInfo> {
    let mut skill_files: Vec<(PathBuf, SkillScope)> = Vec::new();
    let mut seen = HashSet::new();

    for raw in config_paths {
        let expanded = expand_tilde(raw);
        let scope = match git_root {
            Some(root) if expanded.starts_with(root) => SkillScope::Repo,
            _ => SkillScope::User,
        };

        if expanded.is_file() && expanded.file_name().is_some_and(|n| n == "SKILL.md") {
            collect_discovered_paths(
                std::iter::once(expanded),
                scope,
                &mut seen,
                &mut skill_files,
            );
        } else if expanded.is_dir() {
            let dir_paths = find_skill_md_paths(&expanded);
            collect_discovered_paths(dir_paths, scope, &mut seen, &mut skill_files);
        } else {
            tracing::warn!(
                path = %expanded.display(),
                "config path does not exist or is not a SKILL.md file/directory"
            );
        }
    }

    let mut skills = parse_skill_files(skill_files);
    // Provenance metadata only (scope still drives precedence): lets inspect and UIs tell `[skills].paths` entries from plain user/repo skills
    for skill in &mut skills {
        skill.config_source = Some(
            distill_tools::types::config_source::ConfigSource::ConfigToml {
                path: PathBuf::from(&skill.path),
            },
        );
    }
    skills
}

fn collect_injected_skills(dirs: &[String], scope: SkillScope) -> Vec<SkillInfo> {
    let mut skill_files: Vec<(PathBuf, SkillScope)> = Vec::new();
    let mut seen = HashSet::new();

    for raw in dirs {
        let expanded = expand_tilde(raw);
        if !expanded.is_dir() {
            continue;
        }
        let mut dir_paths = Vec::new();
        walk_for_skill_md(&expanded, &mut dir_paths, 0);
        collect_discovered_paths(dir_paths, scope, &mut seen, &mut skill_files);
    }

    parse_skill_files(skill_files)
}

/// Deduplicate skills while preserving first-seen priority order. Dedupes by canonical path and by skill name.
/// A same-scope name loser may be re-keyed to its directory basename if that is free.
/// Cross-scope shadowing is an intentional override and is preserved.
fn dedupe_skills(skills: Vec<SkillInfo>) -> Vec<SkillInfo> {
    let mut seen_paths: HashMap<PathBuf, usize> = HashMap::new();
    // Maps a contested name to its claiming scope and the claimant's index in `deduped`
    let mut seen_names: HashMap<String, (SkillScope, usize)> = HashMap::new();

    let mut deduped: Vec<SkillInfo> = Vec::with_capacity(skills.len());
    for mut skill in skills {
        let canonical_path =
            dunce::canonicalize(&skill.path).unwrap_or_else(|_| PathBuf::from(&skill.path));

        if let Some(&kept_idx) = seen_paths.get(&canonical_path) {
            // A file reached via both auto-discovery and `[skills].paths` is genuinely both
            // Carry the provenance stamp onto the kept entry so the label doesn't depend on source order
            // Scope is untouched
            if let Some(kept) = deduped.get_mut(kept_idx)
                && kept.config_source.is_none()
                && skill.config_source.is_some()
            {
                kept.config_source = skill.config_source;
            }
            continue;
        }
        if let Some(&(winner_scope, winner_idx)) = seen_names.get(&skill.name) {
            if winner_scope == skill.scope
                && !matches!(skill.scope, SkillScope::Server | SkillScope::Bundled)
            {
                // Same-scope siblings sharing a frontmatter name keep both: re-key the challenger to its dir basename
                // When the challenger IS the basename owner, re-key the earlier claimant instead and hand the name back
                // A challenger whose rekey failed for other reasons (dir taken/invalid) has no claim and falls through to be shadowed below
                if rekey_to_dir_basename(&mut skill, &mut seen_names, deduped.len()) {
                    seen_paths.insert(canonical_path, deduped.len());
                    deduped.push(skill);
                    continue;
                }
                let challenger_owns_basename = skill_name_from_path(&skill.path)
                    .map(normalize_skill_name)
                    .is_some_and(|dir| dir == skill.name);
                if challenger_owns_basename {
                    let rekeyed = deduped.get_mut(winner_idx).is_some_and(|winner| {
                        rekey_to_dir_basename(winner, &mut seen_names, winner_idx)
                    });
                    if rekeyed {
                        seen_names.insert(skill.name.clone(), (skill.scope, deduped.len()));
                        seen_paths.insert(canonical_path, deduped.len());
                        deduped.push(skill);
                        continue;
                    }
                    if deduped
                        .get(winner_idx)
                        .is_some_and(|w| w.display_name.is_some())
                    {
                        // The incumbent holds this name only via an earlier re-key and cannot move again, so the frontmatter owner evicts it
                        // A stale copy must not shadow the skill genuinely named after its own directory
                        let Some(evicted) = deduped.get(winner_idx) else {
                            continue;
                        };
                        let evicted_path = dunce::canonicalize(&evicted.path)
                            .unwrap_or_else(|_| PathBuf::from(&evicted.path));
                        seen_paths.remove(&evicted_path);
                        seen_paths.insert(canonical_path, winner_idx);
                        if let Some(slot) = deduped.get_mut(winner_idx) {
                            *slot = skill;
                        }
                        continue;
                    }
                }
            }
            // Server/Bundled are shadowed by design.
            if !matches!(skill.scope, SkillScope::Server | SkillScope::Bundled) {
                tracing::debug!(
                    skill = %skill.name,
                    path = %skill.path,
                    "skill name shadowed by an earlier skill with the same name; rename to avoid the collision"
                );
            }
            continue;
        }
        seen_names.insert(skill.name.clone(), (skill.scope, deduped.len()));

        seen_paths.insert(canonical_path, deduped.len());
        deduped.push(skill);
    }

    deduped
}

/// Re-identify a name-collision party under its directory basename, keeping the frontmatter name as the display label.
/// Covers a copied skill dir that left the same `name` in both files.
/// Returns `false` when the basename is missing, equals the current name, or is already claimed.
fn rekey_to_dir_basename(
    skill: &mut SkillInfo,
    seen_names: &mut HashMap<String, (SkillScope, usize)>,
    idx: usize,
) -> bool {
    let Some(dir) = skill_name_from_path(&skill.path) else {
        return false;
    };
    let dir = normalize_skill_name(dir);
    if !is_valid_skill_name(&dir) || dir == skill.name || seen_names.contains_key(&dir) {
        return false;
    }
    tracing::debug!(
        skill = %skill.name,
        rekeyed = %dir,
        path = %skill.path,
        "skill name collides with a same-scope skill; re-identified by directory name"
    );
    seen_names.insert(dir.clone(), (skill.scope, idx));
    skill.display_name = Some(std::mem::replace(&mut skill.name, dir));
    true
}

/// Stamp plugin metadata onto skills parsed by `parse_skill_files`.
fn stamp_plugin_fields(skills: &mut [SkillInfo], plugin: &crate::plugins::LoadedPlugin) {
    let scope = match plugin.scope {
        PluginScope::CliOverride => SkillScope::Local,
        PluginScope::Project => SkillScope::Repo,
        PluginScope::User => SkillScope::User,
        PluginScope::ConfigPath => SkillScope::Plugin,
    };
    for skill in skills.iter_mut() {
        skill.scope = scope;
        skill.plugin_name = Some(plugin.name.clone());
        skill.plugin_version = plugin.version.clone();
        skill.plugin_root = Some(plugin.root_str());
        skill.plugin_data = Some(plugin.data_dir_str());
        // Identity is the directory basename (`plugin:<dir>`), keeping sibling skills collision-free; frontmatter `name` becomes the display label
        // Normalize the basename so the slash name is a valid slug, matching how frontmatter/fallback names are slugged at parse time
        if let Some(dir) = skill_name_from_path(&skill.path) {
            let dir = normalize_skill_name(dir);
            if !dir.is_empty() && dir != skill.name {
                skill.display_name = Some(std::mem::replace(&mut skill.name, dir));
            }
        }
        skill.config_source = Some(distill_tools::types::config_source::ConfigSource::Plugin {
            plugin_name: plugin.name.clone(),
            path: PathBuf::from(&skill.path),
        });
    }
}

/// Collect skills from enabled, trusted plugins.
pub fn collect_plugin_skills(registry: Option<&crate::plugins::PluginRegistry>) -> Vec<SkillInfo> {
    let Some(registry) = registry else {
        return Vec::new();
    };
    let mut skills = Vec::new();
    for plugin in registry.active_plugins() {
        let mut paths: Vec<(PathBuf, SkillScope)> = Vec::new();

        for skill_dir in &plugin.skill_dirs {
            if !skill_dir.is_dir() {
                continue;
            }
            paths.extend(
                find_skill_md_paths(skill_dir)
                    .into_iter()
                    .map(|p| (p, SkillScope::Repo)),
            );
        }
        for cmd_dir in &plugin.command_dirs {
            paths.extend(
                scan_md_files(cmd_dir)
                    .into_iter()
                    .map(|p| (p, SkillScope::Repo)),
            );
        }

        let mut parsed = parse_skill_files(paths);
        stamp_plugin_fields(&mut parsed, plugin);
        skills.extend(parsed);
    }

    let mut seen = HashSet::new();
    skills.retain(|skill| seen.insert(skill.dedup_key()));
    skills
}

/// Plugin-aware skill merge (native first, then plugin skills appended with qualified-name dedup).
fn merge_skills_with_plugins(
    native_skills: Vec<SkillInfo>,
    plugin_skills: Vec<SkillInfo>,
) -> Vec<SkillInfo> {
    let mut deduped = dedupe_skills(native_skills);
    let native_names: HashSet<String> = deduped.iter().map(|s| s.name.clone()).collect();

    let mut seen_plugin_qualified: HashSet<String> = HashSet::new();
    for skill in plugin_skills {
        if !seen_plugin_qualified.insert(skill.dedup_key()) {
            continue;
        }
        if native_names.contains(&skill.name) {
            tracing::debug!(
                skill_name = %skill.name,
                plugin = ?skill.plugin_name,
                "plugin skill bare name collides with native; qualified form still available"
            );
        }
        deduped.push(skill);
    }

    deduped
}

/// Filter a list of skills, removing any whose canonical path matches or is within the ignore paths
pub fn filter_skills(skills: Vec<SkillInfo>, ignore_paths: &[String]) -> Vec<SkillInfo> {
    if ignore_paths.is_empty() {
        return skills;
    }
    let expanded: Vec<PathBuf> = ignore_paths
        .iter()
        .map(|p| {
            let path = expand_tilde(p);
            dunce::canonicalize(&path).unwrap_or(path)
        })
        .collect();
    skills
        .into_iter()
        .filter(|skill| {
            let canonical =
                dunce::canonicalize(&skill.path).unwrap_or_else(|_| PathBuf::from(&skill.path));
            // >MAX_PATH caveat (see workspace clippy.toml); fail-open here: over-long ignored skills stay included
            !expanded.iter().any(|ignore| canonical.starts_with(ignore))
        })
        .collect()
}

/// Format a skill for prompt injection (if body is populated).
/// Injects plain markdown body — no XML envelope.
pub(crate) fn format_skill_for_injection(skill: &SkillInfo) -> Option<String> {
    skill
        .body
        .as_ref()
        .filter(|b| !b.is_empty())
        .map(|body| distill_tools::implementations::skills::skill::build_skill_message(skill, body))
}

/// Format multiple skills for prompt injection.
/// Returns plain markdown skill bodies, no XML wrapper.
pub(crate) fn format_skills_for_injection(skills: &[SkillInfo]) -> String {
    let parts: Vec<String> = skills
        .iter()
        .filter_map(format_skill_for_injection)
        .collect();
    if parts.is_empty() {
        return String::new();
    }
    // Trailing blank line separates the last skill envelope from the agent's own prompt body, so `</skill>` doesn't run into the body
    format!("\n\n{}\n\n", parts.join("\n\n"))
}

/// Resolve agent definition `skills:` names to SkillInfo with body populated.
pub(crate) async fn resolve_preloaded_skills(
    names: &[String],
    discovered: &[SkillInfo],
) -> Vec<SkillInfo> {
    let mut result = Vec::new();

    for name in names {
        let skill = discovered.iter().find(|s| {
            s.name.eq_ignore_ascii_case(name)
                || distill_tools::implementations::skills::skill::format_skill_name(s)
                    .eq_ignore_ascii_case(name)
        });

        let Some(skill) = skill else {
            tracing::warn!(
                skill_name = %name,
                "Skill declared in agent definition not found in discovered skills"
            );
            continue;
        };

        match distill_tools::implementations::skills::skill::load_skill_with_body(skill).await {
            Ok(loaded) => result.push(loaded),
            Err(e) => {
                tracing::warn!(
                    skill_name = %name,
                    path = %skill.path,
                    error = %e,
                    "Failed to load skill body for preloading"
                );
            }
        }
    }

    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use distill_tools::implementations::skills::discovery::{
        MAX_BODY_PEEK_BYTES, MAX_SKILL_WALK_DEPTH, SkillParseError, extract_first_paragraph,
        is_valid_skill_name, normalize_skill_name, parse_skill_frontmatter,
    };
    use std::fs;

    fn write_skill_md(dir: &Path, name: &str) {
        fs::create_dir_all(dir).unwrap();
        let content = format!(
            "---\nname: {name}\ndescription: A test skill called {name}\n---\n\nSkill body here.\n"
        );
        fs::write(dir.join("SKILL.md"), content).unwrap();
    }

    // ── Server-synced skills (injected server_skill_dirs) ────────────────

    #[tokio::test]
    async fn server_skills_discovered_and_shadowed_by_local() {
        let server = tempfile::tempdir().unwrap();
        write_skill_md(&server.path().join("server-only"), "server-only");
        write_skill_md(&server.path().join("dup"), "dup");

        let cwd = tempfile::tempdir().unwrap();
        write_skill_md(&cwd.path().join(".grok").join("skills").join("dup"), "dup");

        let config = SkillsConfig {
            server_skill_dirs: vec![server.path().to_string_lossy().into_owned()],
            ..Default::default()
        };
        let skills = list_skills_with_plugins(
            Some(&cwd.path().to_string_lossy()),
            &config,
            None,
            CompatConfig::default(),
            /*project_trusted*/ true,
        )
        .await;

        let server_only = skills
            .iter()
            .find(|s| s.name == "server-only")
            .expect("server-only skill should be discovered");
        assert_eq!(server_only.scope, SkillScope::Server);

        let dups: Vec<_> = skills.iter().filter(|s| s.name == "dup").collect();
        assert_eq!(dups.len(), 1, "dup should appear once");
        assert_eq!(
            dups.first().map(|s| s.scope),
            Some(SkillScope::Local),
            "local skill must shadow the server-synced one"
        );
    }

    #[tokio::test]
    async fn bundled_skills_injected_and_shadowed_by_local() {
        let bundled = tempfile::tempdir().unwrap();
        write_skill_md(&bundled.path().join("bundled__helper"), "helper");
        write_skill_md(&bundled.path().join("dup"), "dup");

        let cwd = tempfile::tempdir().unwrap();
        write_skill_md(&cwd.path().join(".grok").join("skills").join("dup"), "dup");

        let config = SkillsConfig {
            bundled_skill_dirs: vec![bundled.path().to_string_lossy().into_owned()],
            ..Default::default()
        };
        let skills = list_skills_with_plugins(
            Some(&cwd.path().to_string_lossy()),
            &config,
            None,
            CompatConfig::default(),
            /*project_trusted*/ true,
        )
        .await;

        let helper = skills
            .iter()
            .find(|s| s.name == "helper")
            .expect("bundled helper skill should be discovered");
        assert_eq!(helper.scope, SkillScope::Bundled);

        let dups: Vec<_> = skills.iter().filter(|s| s.name == "dup").collect();
        assert_eq!(dups.len(), 1, "dup should appear once");
        assert_eq!(dups.first().map(|s| s.scope), Some(SkillScope::Local));
    }

    #[tokio::test]
    async fn server_skill_beats_bundled() {
        let server = tempfile::tempdir().unwrap();
        write_skill_md(&server.path().join("shared"), "shared");
        let bundled = tempfile::tempdir().unwrap();
        write_skill_md(&bundled.path().join("shared"), "shared");

        let cwd = tempfile::tempdir().unwrap();
        let config = SkillsConfig {
            server_skill_dirs: vec![server.path().to_string_lossy().into_owned()],
            bundled_skill_dirs: vec![bundled.path().to_string_lossy().into_owned()],
            ..Default::default()
        };
        let skills = list_skills_with_plugins(
            Some(&cwd.path().to_string_lossy()),
            &config,
            None,
            CompatConfig::default(),
            /*project_trusted*/ true,
        )
        .await;

        let shared: Vec<_> = skills.iter().filter(|s| s.name == "shared").collect();
        assert_eq!(shared.len(), 1, "shared should appear once");
        assert_eq!(
            shared.first().map(|s| s.scope),
            Some(SkillScope::Server),
            "server skill must shadow the bundled one"
        );
    }

    // ── Feature 3: Recursive skill reading ──────────────────────────────

    #[test]
    fn find_skill_paths_flat_layout() {
        // Traditional flat layout: skills/<name>/SKILL.md
        let tmp = tempfile::tempdir().unwrap();
        let grok_dir = tmp.path().join(".grok");

        write_skill_md(&grok_dir.join("skills").join("alpha"), "alpha");
        write_skill_md(&grok_dir.join("skills").join("beta"), "beta");

        let paths = find_skill_paths(&grok_dir);
        assert_eq!(paths.len(), 2);
        assert!(paths.iter().all(|p| p.file_name().unwrap() == "SKILL.md"));
    }

    #[test]
    fn find_skill_paths_nested_layout() {
        // Nested: skills/team/infra/SKILL.md, skills/team/training/SKILL.md
        let tmp = tempfile::tempdir().unwrap();
        let grok_dir = tmp.path().join(".grok");
        let skills = grok_dir.join("skills");

        write_skill_md(&skills.join("team").join("infra"), "infra");
        write_skill_md(&skills.join("team").join("training"), "training");

        let paths = find_skill_paths(&grok_dir);
        assert_eq!(paths.len(), 2);

        let path_strs: Vec<String> = paths.iter().map(|p| p.display().to_string()).collect();
        assert!(path_strs.iter().any(|p| p.contains("infra")));
        assert!(path_strs.iter().any(|p| p.contains("training")));
    }

    #[test]
    fn find_skill_paths_mixed_flat_and_nested() {
        let tmp = tempfile::tempdir().unwrap();
        let grok_dir = tmp.path().join(".grok");
        let skills = grok_dir.join("skills");

        // Flat
        write_skill_md(&skills.join("top-level"), "top-level");
        // Nested 1 level
        write_skill_md(&skills.join("team").join("nested-one"), "nested-one");
        // Nested 2 levels
        write_skill_md(&skills.join("org").join("team").join("deep"), "deep");

        let paths = find_skill_paths(&grok_dir);
        assert_eq!(paths.len(), 3);
    }

    #[test]
    fn find_skill_paths_dir_without_skill_md_is_skipped() {
        let tmp = tempfile::tempdir().unwrap();
        let grok_dir = tmp.path().join(".grok");
        let skills = grok_dir.join("skills");

        write_skill_md(&skills.join("valid"), "valid");
        fs::create_dir_all(skills.join("empty-dir")).unwrap();
        // Create a dir with a random file but no SKILL.md
        let other = skills.join("other");
        fs::create_dir_all(&other).unwrap();
        fs::write(other.join("README.md"), "not a skill").unwrap();

        let paths = find_skill_paths(&grok_dir);
        assert_eq!(paths.len(), 1);
        assert!(
            paths
                .first()
                .is_some_and(|p| p.display().to_string().contains("valid"))
        );
    }

    #[test]
    fn find_skill_paths_no_skills_dir() {
        // .grok exists but no skills/ subdirectory
        let tmp = tempfile::tempdir().unwrap();
        let grok_dir = tmp.path().join(".grok");
        fs::create_dir_all(&grok_dir).unwrap();

        let paths = find_skill_paths(&grok_dir);
        assert!(paths.is_empty());
    }

    #[test]
    fn find_skill_paths_nonexistent_dir() {
        let paths = find_skill_paths(Path::new("/nonexistent/path"));
        assert!(paths.is_empty());
    }

    #[test]
    fn walk_for_skill_md_respects_depth_limit() {
        // Create a directory tree deeper than MAX_SKILL_WALK_DEPTH
        let tmp = tempfile::tempdir().unwrap();
        let skills_dir = tmp.path().join("skills");

        // Build a chain: skills/d0/d1/d2/d3/d4/d5/d6/deep-skill/SKILL.md
        // d5 sits at the depth limit and d6 is one past it
        let mut current = skills_dir.clone();
        for i in 0..=MAX_SKILL_WALK_DEPTH + 1 {
            current = current.join(format!("d{i}"));
        }
        write_skill_md(&current.join("deep-skill"), "deep-skill");

        // Also put one at an accessible depth
        write_skill_md(&skills_dir.join("shallow"), "shallow");

        let mut paths = Vec::new();
        walk_for_skill_md(&skills_dir, &mut paths, 0);

        assert_eq!(paths.len(), 1);
        assert!(
            paths
                .first()
                .is_some_and(|p| p.display().to_string().contains("shallow"))
        );
    }

    #[test]
    fn find_skill_paths_parent_and_child_both_have_skill_md() {
        let tmp = tempfile::tempdir().unwrap();
        let grok_dir = tmp.path().join(".grok");
        let skills = grok_dir.join("skills");

        // Parent skill
        write_skill_md(&skills.join("parent"), "parent-skill");
        // Child skill inside parent
        write_skill_md(&skills.join("parent").join("child"), "child-skill");

        let paths = find_skill_paths(&grok_dir);
        assert_eq!(paths.len(), 2);

        let path_strs: Vec<String> = paths.iter().map(|p| p.display().to_string()).collect();
        assert!(path_strs.iter().any(|p| p.contains("parent/SKILL.md")));
        assert!(path_strs.iter().any(|p| p.contains("child/SKILL.md")));
    }

    // ── extract_first_paragraph ──────────────────────────────────────

    #[test]
    fn first_paragraph_simple() {
        let body = "This is the first paragraph.\n\nThis is the second.";
        assert_eq!(
            extract_first_paragraph(body).unwrap(),
            "This is the first paragraph."
        );
    }

    #[test]
    fn first_paragraph_skips_headings() {
        let body = "# Git Commit Skill\n\nReview staged changes and create a commit.\n\n## Steps";
        assert_eq!(
            extract_first_paragraph(body).unwrap(),
            "Review staged changes and create a commit."
        );
    }

    #[test]
    fn first_paragraph_multiline() {
        let body =
            "# Skill\n\nFirst line of paragraph.\nSecond line of paragraph.\n\nAnother paragraph.";
        assert_eq!(
            extract_first_paragraph(body).unwrap(),
            "First line of paragraph. Second line of paragraph."
        );
    }

    #[test]
    fn first_paragraph_empty_body() {
        assert!(extract_first_paragraph("").is_none());
    }

    #[test]
    fn first_paragraph_headings_only() {
        let body = "# Title\n\n## Section\n\n### Subsection";
        assert!(extract_first_paragraph(body).is_none());
    }

    // ── UTF-8 safe body truncation ──────────────────────────────────

    #[test]
    fn description_fallback_end_to_end_with_multibyte_skill_file() {
        // End-to-end: a SKILL.md with no description in frontmatter falls back to body parsing
        // The body contains multibyte text that would cross the MAX_BODY_PEEK_BYTES boundary
        let tmp = tempfile::tempdir().unwrap();
        let skill_dir = tmp.path().join("skills").join("emoji-skill");
        fs::create_dir_all(&skill_dir).unwrap();

        // Body (after frontmatter): a heading and a paragraph with multibyte chars exceeding 2048 bytes
        let long_paragraph = "\u{00E9}".repeat(MAX_BODY_PEEK_BYTES); // 2-byte chars
        let content = format!("---\nname: emoji-skill\n---\n# Test\n\n{long_paragraph}\n");
        fs::write(skill_dir.join("SKILL.md"), &content).unwrap();

        let skills = parse_skill_files(vec![(skill_dir.join("SKILL.md"), SkillScope::Local)]);

        // Must not panic
        assert_eq!(skills.len(), 1);
        assert!(
            skills.first().is_some_and(|s| !s.description.is_empty()),
            "description should be filled from body"
        );
    }

    // ── Frontmatter parsing (existing coverage + regression) ─────────

    #[test]
    fn parse_valid_frontmatter() {
        let content = "---\nname: my-skill\ndescription: A skill\n---\n\nBody.\n";
        let parsed = parse_skill_frontmatter(content, None).unwrap();
        assert_eq!(parsed.name, "my-skill");
        assert_eq!(parsed.description, "A skill");
    }

    #[test]
    fn parse_allowed_tools_comma_string() {
        let content = "---\nname: my-skill\ndescription: test\nallowed-tools: \"bash, read_file, grep\"\n---\n";
        let parsed = parse_skill_frontmatter(content, None).unwrap();
        assert_eq!(
            parsed.allowed_tools.as_deref(),
            Some(
                [
                    "bash".to_string(),
                    "read_file".to_string(),
                    "grep".to_string()
                ]
                .as_slice()
            )
        );
    }

    #[test]
    fn parse_allowed_tools_yaml_list() {
        let content = "---\nname: my-skill\ndescription: test\nallowed-tools:\n  - bash\n  - read_file\n  - grep\n---\n";
        let parsed = parse_skill_frontmatter(content, None).unwrap();
        assert_eq!(
            parsed.allowed_tools.as_deref(),
            Some(
                [
                    "bash".to_string(),
                    "read_file".to_string(),
                    "grep".to_string()
                ]
                .as_slice()
            )
        );
    }

    #[test]
    fn parse_allowed_tools_omitted() {
        let content = "---\nname: my-skill\ndescription: test\n---\n";
        let parsed = parse_skill_frontmatter(content, None).unwrap();
        assert!(parsed.allowed_tools.is_none());
    }

    #[test]
    fn parse_model_and_effort() {
        let content = "---\nname: my-skill\ndescription: test\nmodel: grok-3\neffort: high\n---\n";
        let parsed = parse_skill_frontmatter(content, None).unwrap();
        assert_eq!(parsed.model.as_deref(), Some("grok-3"));
        assert_eq!(parsed.effort.as_deref(), Some("high"));
    }

    #[test]
    fn parse_model_and_effort_omitted() {
        let content = "---\nname: my-skill\ndescription: test\n---\n";
        let parsed = parse_skill_frontmatter(content, None).unwrap();
        assert!(parsed.model.is_none());
        assert!(parsed.effort.is_none());
    }

    // ── agentskills.io spec parity ────────────────────────────────

    #[test]
    fn parse_license_and_compatibility() {
        let content = "---\nname: my-skill\ndescription: test\nlicense: Apache-2.0\ncompatibility: Requires git and docker\n---\n";
        let parsed = parse_skill_frontmatter(content, None).unwrap();
        assert_eq!(parsed.license.as_deref(), Some("Apache-2.0"));
        assert_eq!(
            parsed.compatibility.as_deref(),
            Some("Requires git and docker")
        );
    }

    #[test]
    fn parse_license_and_compatibility_omitted() {
        let content = "---\nname: my-skill\ndescription: test\n---\n";
        let parsed = parse_skill_frontmatter(content, None).unwrap();
        assert!(parsed.license.is_none());
        assert!(parsed.compatibility.is_none());
    }

    #[test]
    fn parse_metadata_arbitrary_keys() {
        let content = "---\nname: my-skill\ndescription: test\nmetadata:\n  author: example-org\n  version: \"1.0\"\n  short-description: Short desc\n---\n";
        let parsed = parse_skill_frontmatter(content, None).unwrap();
        assert_eq!(parsed.short_description.as_deref(), Some("Short desc"));
        assert_eq!(parsed.author.as_deref(), Some("example-org"));
        let meta = parsed.metadata.unwrap();
        assert_eq!(meta.get("version").unwrap(), "1.0");
        // short-description and author are extracted to top-level fields and not in the generic map
        assert!(!meta.contains_key("short-description"));
        assert!(!meta.contains_key("author"));
    }

    #[test]
    fn parse_metadata_omitted() {
        let content = "---\nname: my-skill\ndescription: test\n---\n";
        let parsed = parse_skill_frontmatter(content, None).unwrap();
        assert!(parsed.short_description.is_none());
        assert!(parsed.metadata.is_none());
    }

    #[test]
    fn name_validation_rejects_leading_hyphen() {
        assert!(!is_valid_skill_name("-pdf"));
    }

    #[test]
    fn name_validation_rejects_trailing_hyphen() {
        assert!(!is_valid_skill_name("pdf-"));
    }

    #[test]
    fn name_validation_rejects_consecutive_hyphens() {
        assert!(!is_valid_skill_name("pdf--tool"));
    }

    #[test]
    fn name_validation_accepts_valid_names() {
        assert!(is_valid_skill_name("pdf-processing"));
        assert!(is_valid_skill_name("data-analysis"));
        assert!(is_valid_skill_name("a"));
        assert!(is_valid_skill_name("a-b-c"));
        assert!(is_valid_skill_name("tool123"));
    }

    #[test]
    fn normalize_replaces_spaces_with_hyphens() {
        assert_eq!(normalize_skill_name("my cool skill"), "my-cool-skill");
    }

    #[test]
    fn normalize_lowercases_and_collapses_hyphens() {
        assert_eq!(normalize_skill_name("My  Cool  Skill"), "my-cool-skill");
    }

    #[test]
    fn normalize_trims_leading_trailing() {
        assert_eq!(normalize_skill_name(" -my-skill- "), "my-skill");
    }

    #[test]
    fn parse_frontmatter_normalizes_spaced_name() {
        let content = "---\nname: my cool skill\ndescription: A skill\n---\n";
        let parsed = parse_skill_frontmatter(content, None).unwrap();
        assert_eq!(parsed.name, "my-cool-skill");
    }

    #[test]
    fn parse_skill_files_no_frontmatter_uses_dir_name() {
        let tmp = tempfile::tempdir().unwrap();
        let skill_dir = tmp.path().join("skills").join("my-skill");
        fs::create_dir_all(&skill_dir).unwrap();
        fs::write(
            skill_dir.join("SKILL.md"),
            "Just body content, no frontmatter.",
        )
        .unwrap();

        let skills = parse_skill_files(vec![(skill_dir.join("SKILL.md"), SkillScope::Local)]);
        assert_eq!(skills.len(), 1);
        let Some(skill) = skills.first() else {
            panic!("expected one skill: {skills:?}");
        };
        assert_eq!(skill.name, "my-skill");
        assert!(
            skill.user_invocable,
            "no-frontmatter skills must be user-invocable"
        );
    }

    #[test]
    fn parse_allowed_tools_space_delimited() {
        // agentskills.io format: space-delimited with tool patterns
        let content = "---\nname: my-skill\ndescription: test\nallowed-tools: \"Bash(git:*) Read Write\"\n---\n";
        let parsed = parse_skill_frontmatter(content, None).unwrap();
        assert_eq!(
            parsed.allowed_tools.as_deref(),
            Some(
                [
                    "Bash(git:*)".to_string(),
                    "Read".to_string(),
                    "Write".to_string()
                ]
                .as_slice()
            )
        );
    }

    #[test]
    fn parse_full_spec_plus_extensions() {
        // Mixed agentskills.io spec fields and our extensions; all must parse
        let content = "---\nname: my-skill\ndescription: A full skill\nlicense: MIT\ncompatibility: Python 3.12+\nmetadata:\n  author: test-org\n  version: \"2.0\"\nallowed-tools:\n  - bash\n  - read_file\nargument-hint: file path\nmodel: grok-3\neffort: high\nuser-invocable: true\ndisable-model-invocation: false\n---\nBody content.\n";
        let parsed = parse_skill_frontmatter(content, None).unwrap();
        assert_eq!(parsed.name, "my-skill");
        assert_eq!(parsed.description, "A full skill");
        assert_eq!(parsed.license.as_deref(), Some("MIT"));
        assert_eq!(parsed.compatibility.as_deref(), Some("Python 3.12+"));
        assert_eq!(parsed.author.as_deref(), Some("test-org"));
        assert_eq!(
            parsed.allowed_tools.as_deref(),
            Some(["bash".to_string(), "read_file".to_string()].as_slice())
        );
        assert_eq!(parsed.argument_hint.as_deref(), Some("file path"));
        assert_eq!(parsed.model.as_deref(), Some("grok-3"));
        assert_eq!(parsed.effort.as_deref(), Some("high"));
        assert!(parsed.user_invocable);
        assert!(!parsed.disable_model_invocation);
    }

    #[test]
    fn parse_frontmatter_recovers_colon_in_value() {
        let content = "---\nname: my-skill\ndescription: lorem ipsum: dolor sit amet\n---\n";
        let parsed = parse_skill_frontmatter(content, None).unwrap();
        assert_eq!(parsed.name, "my-skill");
        assert_eq!(parsed.description, "lorem ipsum: dolor sit amet");
    }

    #[test]
    fn parse_frontmatter_special_chars_normalized() {
        // Non-slug chars (e.g. `@`, `!`, `.`) normalize to hyphens so the skill is kept and slash-usable, rather than dropped.
        let parsed =
            parse_skill_frontmatter("---\nname: inv@lid!name\ndescription: A\n---\n", None)
                .unwrap();
        assert_eq!(parsed.name, "inv-lid-name");
    }

    #[test]
    fn parse_frontmatter_all_symbol_name_rejected() {
        // A name that normalizes to empty has nothing usable, so it is still rejected
        assert!(matches!(
            parse_skill_frontmatter("---\nname: \"@!#\"\ndescription: A\n---\n", None),
            Err(SkillParseError::InvalidName(_))
        ));
    }

    // ── Feature 1: Workspace user skills via list_skills ─────────────

    /// Helper: initialize a bare git repo at `path` so git2::Repository::discover works.
    fn init_git_repo(path: &Path) {
        git2::Repository::init(path).unwrap();
    }

    #[tokio::test]
    async fn list_skills_includes_workspace_user_skills() {
        let tmp = tempfile::tempdir().unwrap();
        let repo_root = tmp.path().join("repo");
        fs::create_dir_all(&repo_root).unwrap();
        init_git_repo(&repo_root);

        // Create workspace user dir with a skill
        let user_dir = repo_root.join("x").join("testuser");
        write_skill_md(
            &user_dir.join(".grok").join("skills").join("my-tool"),
            "my-tool",
        );

        // cwd is the repo root (not inside the user dir, so the walk won't find it)
        let skills = list_skills_with_options(
            Some(repo_root.to_str().unwrap()),
            Some(&user_dir),
            tmp.path(),
            CompatConfig::default(),
        )
        .await;

        let names: Vec<&str> = skills.iter().map(|s| s.name.as_str()).collect();
        assert!(
            names.contains(&"my-tool"),
            "Expected 'my-tool' in skills, got: {names:?}"
        );
    }

    #[tokio::test]
    async fn list_skills_workspace_user_dedup_when_cwd_inside_user_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let repo_root = tmp.path().join("repo");
        fs::create_dir_all(&repo_root).unwrap();
        init_git_repo(&repo_root);

        // User dir with a skill
        let user_dir = repo_root.join("x").join("testuser");
        write_skill_md(
            &user_dir.join(".grok").join("skills").join("dedup-skill"),
            "dedup-skill",
        );

        // cwd is inside the user dir; the upward walk will already find it
        let skills = list_skills_with_options(
            Some(user_dir.to_str().unwrap()),
            Some(&user_dir),
            tmp.path(),
            CompatConfig::default(),
        )
        .await;

        let count = skills.iter().filter(|s| s.name == "dedup-skill").count();
        assert_eq!(count, 1, "Skill should appear exactly once, got {count}");
    }

    #[tokio::test]
    async fn list_skills_no_workspace_user_dir_no_extra_skills() {
        let tmp = tempfile::tempdir().unwrap();
        let repo_root = tmp.path().join("repo");
        fs::create_dir_all(&repo_root).unwrap();
        init_git_repo(&repo_root);

        // Create a skill that would only be found via workspace user path
        let user_dir = repo_root.join("x").join("ghost");
        write_skill_md(
            &user_dir.join(".grok").join("skills").join("ghost-skill"),
            "ghost-skill",
        );

        // Pass None; simulates env vars not set
        let skills = list_skills_with_options(
            Some(repo_root.to_str().unwrap()),
            None,
            tmp.path(),
            CompatConfig::default(),
        )
        .await;

        let names: Vec<&str> = skills.iter().map(|s| s.name.as_str()).collect();
        assert!(
            !names.contains(&"ghost-skill"),
            "Without workspace user dir, ghost-skill should not be found"
        );
    }

    #[tokio::test]
    async fn list_skills_workspace_user_dir_with_recursive_skills() {
        let tmp = tempfile::tempdir().unwrap();
        let repo_root = tmp.path().join("repo");
        fs::create_dir_all(&repo_root).unwrap();
        init_git_repo(&repo_root);

        // User dir with nested skills
        let user_dir = repo_root.join("x").join("nested-user");
        let skills_base = user_dir.join(".grok").join("skills");
        write_skill_md(&skills_base.join("flat-skill"), "flat-skill");
        write_skill_md(&skills_base.join("team").join("deep-skill"), "deep-skill");

        let skills = list_skills_with_options(
            Some(repo_root.to_str().unwrap()),
            Some(&user_dir),
            tmp.path(),
            CompatConfig::default(),
        )
        .await;

        let names: Vec<&str> = skills.iter().map(|s| s.name.as_str()).collect();
        assert!(
            names.contains(&"flat-skill"),
            "flat-skill not found: {names:?}"
        );
        assert!(
            names.contains(&"deep-skill"),
            "deep-skill not found: {names:?}"
        );
    }

    // ── collect_config_skills ────────────────────────────────────────

    #[test]
    fn collect_config_skills_from_directory() {
        let tmp = tempfile::tempdir().unwrap();
        write_skill_md(&tmp.path().join("alpha"), "alpha");
        write_skill_md(&tmp.path().join("beta"), "beta");

        let paths = vec![tmp.path().to_str().unwrap().to_string()];
        let skills = collect_config_skills(&paths, None);

        let names: Vec<&str> = skills.iter().map(|s| s.name.as_str()).collect();
        assert!(names.contains(&"alpha"), "alpha not found: {names:?}");
        assert!(names.contains(&"beta"), "beta not found: {names:?}");
    }

    #[test]
    fn collect_config_skills_direct_skill_md_file() {
        let tmp = tempfile::tempdir().unwrap();
        let skill_dir = tmp.path().join("my-skill");
        write_skill_md(&skill_dir, "my-skill");

        let paths = vec![skill_dir.join("SKILL.md").to_str().unwrap().to_string()];
        let skills = collect_config_skills(&paths, None);

        assert_eq!(skills.len(), 1);
        assert_eq!(skills.first().map(|s| s.name.as_str()), Some("my-skill"));
    }

    #[test]
    fn collect_config_skills_scope_user_outside_repo() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        let outside = tmp.path().join("outside");
        fs::create_dir_all(&repo).unwrap();
        write_skill_md(&outside.join("ext-skill"), "ext-skill");

        let paths = vec![outside.to_str().unwrap().to_string()];
        let skills = collect_config_skills(&paths, Some(&repo));

        assert_eq!(skills.first().map(|s| s.scope), Some(SkillScope::User));
    }

    #[test]
    fn collect_config_skills_scope_repo_inside_repo() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        let inside = repo.join("tools");
        write_skill_md(&inside.join("repo-skill"), "repo-skill");

        let paths = vec![inside.to_str().unwrap().to_string()];
        let skills = collect_config_skills(&paths, Some(&repo));

        assert_eq!(skills.first().map(|s| s.scope), Some(SkillScope::Repo));
    }

    #[test]
    fn collect_config_skills_skill_md_at_root_of_config_path() {
        // When the config path itself is a skill directory (contains SKILL.md), it is discovered even though walk_for_skill_md only walks children
        let tmp = tempfile::tempdir().unwrap();
        write_skill_md(tmp.path(), "root-skill");

        let paths = vec![tmp.path().to_str().unwrap().to_string()];
        let skills = collect_config_skills(&paths, None);

        assert_eq!(skills.len(), 1);
        assert_eq!(skills.first().map(|s| s.name.as_str()), Some("root-skill"));
    }

    #[test]
    fn collect_config_skills_nonexistent_path_is_skipped() {
        let paths = vec!["/nonexistent/path/to/skills".to_string()];
        let skills = collect_config_skills(&paths, None);
        assert!(skills.is_empty());
    }

    #[test]
    fn collect_config_skills_deduplicates_same_file() {
        let tmp = tempfile::tempdir().unwrap();
        write_skill_md(&tmp.path().join("dup-skill"), "dup-skill");

        // Same directory listed twice
        let dir = tmp.path().to_str().unwrap().to_string();
        let paths = vec![dir.clone(), dir];
        let skills = collect_config_skills(&paths, None);

        assert_eq!(skills.len(), 1, "Same file should not appear twice");
    }

    #[test]
    fn collect_config_skills_stamps_config_toml_source() {
        let tmp = tempfile::tempdir().unwrap();
        write_skill_md(&tmp.path().join("cfg-skill"), "cfg-skill");

        let paths = vec![tmp.path().to_str().unwrap().to_string()];
        let skills = collect_config_skills(&paths, None);

        assert_eq!(skills.len(), 1);
        let Some(skill) = skills.first() else {
            panic!("expected one skill: {skills:?}");
        };
        match &skill.config_source {
            Some(distill_tools::types::config_source::ConfigSource::ConfigToml { path }) => {
                assert_eq!(path, Path::new(&skill.path));
            }
            other => panic!("expected ConfigToml source, got {other:?}"),
        }
    }

    // ── filter_skills ────────────────────────────────────────────────

    fn make_skill(name: &str, path: &str) -> SkillInfo {
        SkillInfo {
            name: name.to_string(),
            display_name: None,
            description: format!("desc for {name}"),
            when_to_use: None,
            short_description: None,
            author: None,
            argument_hint: None,
            path: path.to_string(),
            scope: SkillScope::User,
            config_source: None,
            plugin_name: None,
            plugin_version: None,
            plugin_root: None,
            plugin_data: None,
            allowed_tools: None,
            license: None,
            compatibility: None,
            metadata: None,
            model: None,
            effort: None,
            user_invocable: true,
            disable_model_invocation: false,
            has_user_specified_description: false,
            paths: None,
            enabled: true,
            body: None,
        }
    }

    #[test]
    fn model_selection_searches_beyond_the_first_forty_and_is_stable() {
        let mut catalog: Vec<SkillInfo> = (0..48)
            .map(|index| {
                make_skill(
                    &format!("generic-{index:02}"),
                    &format!("/skills/{index:02}/SKILL.md"),
                )
            })
            .collect();
        catalog[47].name = "browser-screenshot".to_owned();
        catalog[47].description =
            "Capture browser screenshots and inspect visual regressions".to_owned();
        catalog[47].body = Some("# Required instructions\nKeep the full body".to_owned());

        let pins = explicit_skill_pins("take a browser screenshot", &catalog);
        let selected = select_model_skills(
            "take a browser screenshot",
            &catalog,
            &pins,
            &[],
            MODEL_SKILL_DESCRIPTOR_LIMIT,
        );
        assert_eq!(
            selected.first().map(|skill| skill.name.as_str()),
            Some("browser-screenshot")
        );
        assert_eq!(
            selected.first().and_then(|skill| skill.body.as_deref()),
            Some("# Required instructions\nKeep the full body")
        );

        let mut reversed = catalog.clone();
        reversed.reverse();
        let reversed_selected = select_model_skills(
            "take a browser screenshot",
            &reversed,
            &pins,
            &[],
            MODEL_SKILL_DESCRIPTOR_LIMIT,
        );
        assert_eq!(
            selected
                .iter()
                .map(|skill| skill.dedup_key())
                .collect::<Vec<_>>(),
            reversed_selected
                .iter()
                .map(|skill| skill.dedup_key())
                .collect::<Vec<_>>(),
            "catalog order must not reintroduce a first-window bias"
        );
    }

    #[test]
    fn model_selection_keeps_multiple_explicit_pins_and_supports_none() {
        let catalog = vec![
            make_skill("deploy", "/skills/deploy/SKILL.md"),
            make_skill("review", "/skills/review/SKILL.md"),
            make_skill("unrelated", "/skills/unrelated/SKILL.md"),
        ];
        let pins = explicit_skill_pins("use `/deploy` and `/review`", &catalog);
        assert_eq!(pins, vec!["deploy", "review"]);
        let selected = select_model_skills("use `/deploy` and `/review`", &catalog, &pins, &[], 1);
        assert_eq!(
            selected
                .iter()
                .map(|skill| skill.name.as_str())
                .collect::<Vec<_>>(),
            vec!["deploy", "review"]
        );

        let active = select_model_skills(
            "unmatched capability",
            &catalog,
            &[],
            &["review".to_owned()],
            1,
        );
        assert_eq!(
            active
                .iter()
                .map(|skill| skill.name.as_str())
                .collect::<Vec<_>>(),
            vec!["review"]
        );

        let mut manual = make_skill("manual-only", "/skills/manual-only/SKILL.md");
        manual.disable_model_invocation = true;
        manual.plugin_name = Some("team".to_owned());
        manual.body = Some("manual instructions".to_owned());
        let dollar_catalog = vec![
            make_skill("sam-orchestrate", "/skills/sam-orchestrate/SKILL.md"),
            manual,
        ];
        let dollar_pins = explicit_skill_pins(
            "run $sam-orchestrate and /team:manual-only",
            &dollar_catalog,
        );
        assert_eq!(dollar_pins, vec!["sam-orchestrate", "team:manual-only"]);
        let manual_selected = select_model_skills(
            "run $sam-orchestrate and /team:manual-only",
            &dollar_catalog,
            &dollar_pins,
            &[],
            1,
        );
        assert_eq!(
            manual_selected
                .iter()
                .map(|skill| skill.name.as_str())
                .collect::<Vec<_>>(),
            vec!["manual-only", "sam-orchestrate"]
        );
        assert_eq!(
            manual_selected[0].body.as_deref(),
            Some("manual instructions")
        );
        let rendered_pins = render_model_skill_descriptors(&manual_selected, &[], "Read", None);
        assert!(
            rendered_pins.contains("manual-only"),
            "an explicit manual-only pin remains visible in the compact projection"
        );

        assert!(select_model_skills("unmatched capability", &catalog, &[], &[], 8).is_empty());
        let recovery = render_model_skill_descriptors(&[], &[], "Read", Some("/tmp/skills.json"));
        assert!(recovery.contains("normal discovery"));
        assert!(recovery.contains("not disabled"));
        assert!(recovery.contains("/tmp/skills.json"));
    }

    /// "Implement DEV-1 and review the diff" is a task, not a skill request:
    /// a bare word that happens to be a skill name pinned 40-70 KB skill
    /// bodies into every such turn. Only a marked name pins.
    #[test]
    fn a_bare_word_never_pins_a_skill() {
        let catalog = vec![
            make_skill("review", "/skills/review/SKILL.md"),
            make_skill("docs", "/skills/docs/SKILL.md"),
        ];
        assert!(
            explicit_skill_pins("Implement DEV-1, then review the docs.", &catalog).is_empty(),
            "plain prose names no skill"
        );
        assert!(explicit_skill_pins("please \"review\" it", &catalog).is_empty());
        for marked in ["use /review", "use $review", "use `review`.", "(`/review`)"] {
            assert_eq!(
                explicit_skill_pins(marked, &catalog),
                vec!["review"],
                "{marked}"
            );
        }
    }

    /// A manual-only skill (e.g. an orchestrator loop) is run only when the
    /// user types its slash command; a backticked or `$` mention must not hand
    /// its body to the model.
    #[test]
    fn a_manual_only_skill_is_pinned_only_by_its_slash_command() {
        let mut implement = make_skill("implement", "/skills/implement/SKILL.md");
        implement.disable_model_invocation = true;
        let catalog = vec![implement];
        for mention in ["implement it", "run `implement`", "run $implement"] {
            assert!(
                explicit_skill_pins(mention, &catalog).is_empty(),
                "{mention}"
            );
        }
        assert_eq!(
            explicit_skill_pins("/implement DEV-1", &catalog),
            vec!["implement"]
        );
    }

    #[test]
    fn model_descriptors_shorten_metadata_without_touching_skill_bodies() {
        let mut skill = make_skill("long", "/skills/long/SKILL.md");
        skill.description = "x".repeat(MODEL_SKILL_DESCRIPTION_CHARS + 20);
        skill.when_to_use = Some("y".repeat(MODEL_SKILL_DESCRIPTION_CHARS + 20));
        skill.body = Some("lossless body".to_owned());
        let rendered = render_model_skill_descriptors(&[skill.clone()], &[], "Read", None);
        assert!(rendered.matches('x').count() <= MODEL_SKILL_DESCRIPTION_CHARS + 1);
        assert!(rendered.matches('y').count() <= MODEL_SKILL_DESCRIPTION_CHARS + 1);
        assert!(!rendered.contains("lossless body"));
        assert_eq!(skill.body.as_deref(), Some("lossless body"));
    }

    /// An external ranking (Jev) decides which skills get descriptors, but
    /// explicit and active pins always survive, even past the limit.
    #[test]
    fn ranked_selection_keeps_pins_then_follows_the_ranking() {
        let catalog: Vec<SkillInfo> = ["alpha", "beta", "gamma", "delta"]
            .iter()
            .map(|name| SkillInfo {
                name: (*name).to_owned(),
                description: format!("{name} skill"),
                path: format!("/skills/{name}/SKILL.md"),
                enabled: true,
                ..SkillInfo::default()
            })
            .collect();
        let key = |name: &str| {
            catalog
                .iter()
                .find(|skill| skill.name == name)
                .unwrap()
                .dedup_key()
        };
        let ranked = vec![key("gamma"), key("beta"), key("alpha")];
        let selected = select_ranked_skills(&catalog, &[key("delta")], &[], &ranked, 2);
        let names: Vec<&str> = selected.iter().map(|skill| skill.name.as_str()).collect();
        assert_eq!(names, ["delta", "gamma"]);
        let pins_only =
            select_ranked_skills(&catalog, &[key("delta"), key("alpha")], &[], &ranked, 1);
        assert_eq!(pins_only.len(), 2, "pins are never dropped for the limit");
    }

    /// Omitted skills stay visible by name next to the recovery index, so the
    /// model knows they exist without paying for their descriptions.
    #[test]
    fn omitted_skills_are_listed_by_name_next_to_the_recovery_index() {
        let with_index = render_model_skill_descriptors(
            &[],
            &["seo-audit".to_owned(), "a<b".to_owned()],
            "Read",
            Some("/tmp/skills.json"),
        );
        assert!(with_index.contains("<other_skills"));
        assert!(with_index.contains("seo-audit, a&lt;b"));
        assert!(with_index.ends_with("</other_skills>\n</agent_skills>"));
        let without_recovery =
            render_model_skill_descriptors(&[], &["seo-audit".to_owned()], "Read", None);
        assert!(
            !without_recovery.contains("<other_skills"),
            "names need the recovery index"
        );
    }

    #[test]
    fn model_descriptor_recovery_reads_omitted_skill_beyond_forty() {
        let mut catalog: Vec<SkillInfo> = (0..48)
            .map(|index| {
                make_skill(
                    &format!("generic-{index:02}"),
                    &format!("/skills/{index:02}/SKILL.md"),
                )
            })
            .collect();
        catalog[47].name = "browser-screenshot".to_owned();
        catalog[47].body = Some("# Required instructions\nKeep the full body".to_owned());

        let dir = tempfile::tempdir().unwrap();
        let handle = dir.path().join("full-skills.json");
        fs::write(&handle, serde_json::to_string(&catalog).unwrap()).unwrap();
        let selected = select_model_skills(
            "preciso capturar uma imagem do navegador",
            &catalog,
            &[],
            &[],
            MODEL_SKILL_DESCRIPTOR_LIMIT,
        );
        assert!(
            selected.is_empty(),
            "the Portuguese request is intentionally not an English lexical match"
        );
        let rendered = render_model_skill_descriptors(&selected, &[], "Read", handle.to_str());
        assert!(rendered.contains(handle.to_str().unwrap()));

        let recovered: Vec<SkillInfo> =
            serde_json::from_str(&fs::read_to_string(&handle).unwrap()).unwrap();
        let omitted = recovered
            .iter()
            .find(|skill| skill.name == "browser-screenshot")
            .expect("full recovery catalog includes omitted skill");
        assert_eq!(
            omitted.body.as_deref(),
            Some("# Required instructions\nKeep the full body")
        );
    }

    #[test]
    fn stamp_plugin_fields_sets_root_and_data() {
        use crate::plugins::discovery::PluginId;
        use crate::plugins::registry::LoadedPlugin;

        let root = PathBuf::from("/tmp/plugin-dev");
        let plugin = LoadedPlugin {
            name: "plugin-dev".to_string(),
            id: PluginId::new(PluginScope::User, &root, "plugin-dev"),
            root: root.clone(),
            canonical_root: root.clone(),
            scope: PluginScope::User,
            origin: crate::plugins::PluginOrigin::UserGrok,
            trusted: true,
            enabled: true,
            version: Some("1.0.0".to_string()),
            description: None,
            skill_dirs: vec![],
            command_dirs: vec![],
            agent_dirs: vec![],
            hooks_path: None,
            mcp_config_path: None,
            lsp_config_path: None,
            skill_count: 0,
            agent_count: 0,
            skill_names: vec![],
            agent_names: vec![],
            has_hooks: false,
            hook_count: 0,
            has_inline_hooks_only: false,
            mcp_server_count: 0,
            has_inline_mcp_only: false,
            lsp_server_count: 0,
            has_inline_lsp_only: false,
            inline_hooks: None,
            inline_mcp_servers: None,
            inline_lsp_servers: None,
            conflict: None,
        };

        let mut skills = vec![make_skill(
            "indexer",
            "/tmp/plugin-dev/skills/indexer/SKILL.md",
        )];
        stamp_plugin_fields(&mut skills, &plugin);

        let expected_root = plugin.root_str();
        let expected_data = plugin.data_dir_str();
        let Some(skill) = skills.first() else {
            panic!("expected one skill: {skills:?}");
        };
        assert_eq!(skill.plugin_root.as_deref(), Some(expected_root.as_str()));
        assert_eq!(skill.plugin_data.as_deref(), Some(expected_data.as_str()));
        assert_eq!(skill.plugin_name.as_deref(), Some("plugin-dev"));
    }

    // ── Manifest `skills` entries pointing directly at skill dirs ──

    fn make_registry_with_skill_dirs(
        name: &str,
        root: &Path,
        skill_dirs: Vec<PathBuf>,
    ) -> crate::plugins::PluginRegistry {
        make_registry_with_skill_dirs_scope(name, root, skill_dirs, PluginScope::User)
    }

    fn make_registry_with_skill_dirs_scope(
        name: &str,
        root: &Path,
        skill_dirs: Vec<PathBuf>,
        scope: PluginScope,
    ) -> crate::plugins::PluginRegistry {
        use crate::plugins::discovery::{DiscoveredPlugin, PluginId};
        use crate::plugins::manifest::PluginManifest;

        let (origin, trusted) = match scope {
            PluginScope::Project => (crate::plugins::PluginOrigin::ProjectGrok, false),
            PluginScope::User => (crate::plugins::PluginOrigin::UserGrok, true),
            PluginScope::CliOverride => (crate::plugins::PluginOrigin::CliOverride, true),
            PluginScope::ConfigPath => (crate::plugins::PluginOrigin::ConfigPath, true),
        };
        let dp = DiscoveredPlugin {
            manifest: PluginManifest {
                name: name.to_string(),
                version: Some("0.1.0".to_string()),
                description: None,
                author: None,
                homepage: None,
                repository: None,
                license: None,
                keywords: vec![],
                skills: None,
                commands: None,
                agents: None,
                hooks: None,
                mcp_servers: None,
                lsp_servers: None,
            },
            id: PluginId::new(scope, root, name),
            root: root.to_path_buf(),
            canonical_root: root.to_path_buf(),
            scope,
            origin,
            trusted,
            skill_dirs,
            command_dirs: vec![],
            agent_dirs: vec![],
            hooks_path: None,
            mcp_config_path: None,
            lsp_config_path: None,
            conflict: None,
        };
        crate::plugins::PluginRegistry::from_discovered(vec![dp], &[], &[name.to_string()])
    }

    #[test]
    fn collect_plugin_skills_finds_root_level_skill_md() {
        // Manifest style: "skills": ["skills/one", "skills/two"]; each entry IS a skill directory with SKILL.md at its root
        let tmp = tempfile::tempdir().unwrap();
        let one = tmp.path().join("skills").join("one");
        let two = tmp.path().join("skills").join("two");
        write_skill_md(&one, "one");
        write_skill_md(&two, "two");

        let registry =
            make_registry_with_skill_dirs("listed", tmp.path(), vec![one.clone(), two.clone()]);
        let skills = collect_plugin_skills(Some(&registry));

        assert_eq!(skills.len(), 2, "root-level SKILL.md dirs must load");
        let names: Vec<&str> = skills.iter().map(|s| s.name.as_str()).collect();
        assert!(
            names.contains(&"one") && names.contains(&"two"),
            "{names:?}"
        );
        assert!(
            skills
                .iter()
                .all(|s| s.plugin_name.as_deref() == Some("listed"))
        );
    }

    #[test]
    fn collect_plugin_skills_parent_dir_unchanged_and_no_double_count() {
        // Convention style (parent dir) still works, and listing both the parent and a child dir does not yield duplicates after merge
        let tmp = tempfile::tempdir().unwrap();
        let parent = tmp.path().join("skills");
        let child = parent.join("one");
        write_skill_md(&child, "one");

        let registry =
            make_registry_with_skill_dirs("mixed", tmp.path(), vec![parent.clone(), child.clone()]);
        let merged = merge_skills_with_plugins(vec![], collect_plugin_skills(Some(&registry)));

        let ones: Vec<_> = merged.iter().filter(|s| s.name == "one").collect();
        assert_eq!(ones.len(), 1, "skill must appear exactly once: {merged:?}");
    }

    #[test]
    fn filter_skills_empty_ignore_returns_all() {
        let skills = vec![
            make_skill("a", "/some/path/a/SKILL.md"),
            make_skill("b", "/some/path/b/SKILL.md"),
        ];
        let result = filter_skills(skills.clone(), &[]);
        assert_eq!(result.len(), 2);
    }

    #[test]
    fn filter_skills_removes_exact_path_match() {
        let tmp = tempfile::tempdir().unwrap();
        let skill_dir = tmp.path().join("bad-skill");
        write_skill_md(&skill_dir, "bad-skill");
        let skill_path = skill_dir.join("SKILL.md");

        let skills = vec![
            make_skill("good-skill", "/other/SKILL.md"),
            make_skill("bad-skill", skill_path.to_str().unwrap()),
        ];
        let ignore = vec![skill_path.to_str().unwrap().to_string()];
        let result = filter_skills(skills, &ignore);

        assert_eq!(result.len(), 1);
        assert_eq!(result.first().map(|s| s.name.as_str()), Some("good-skill"));
    }

    #[test]
    fn filter_skills_removes_directory_prefix_match() {
        let tmp = tempfile::tempdir().unwrap();
        let ignored_dir = tmp.path().join("ignored");
        write_skill_md(&ignored_dir.join("skill-a"), "skill-a");
        write_skill_md(&ignored_dir.join("skill-b"), "skill-b");

        let skills = vec![
            make_skill(
                "skill-a",
                ignored_dir
                    .join("skill-a")
                    .join("SKILL.md")
                    .to_str()
                    .unwrap(),
            ),
            make_skill(
                "skill-b",
                ignored_dir
                    .join("skill-b")
                    .join("SKILL.md")
                    .to_str()
                    .unwrap(),
            ),
            make_skill("keeper", "/other/keeper/SKILL.md"),
        ];
        let ignore = vec![ignored_dir.to_str().unwrap().to_string()];
        let result = filter_skills(skills, &ignore);

        assert_eq!(result.len(), 1);
        assert_eq!(result.first().map(|s| s.name.as_str()), Some("keeper"));
    }

    #[tokio::test]
    async fn untrusted_project_skills_are_omitted() {
        for config_dir in [".grok", ".agents", ".claude", ".cursor"] {
            let tmp = tempfile::tempdir().unwrap();
            let repo = tmp.path().join("repo");
            let config_root = repo.join(config_dir);
            write_skill_md(
                &config_root.join("skills").join("trust-gate-proj"),
                "trust-gate-proj",
            );
            let commands = config_root.join("commands");
            fs::create_dir_all(&commands).unwrap();
            fs::write(commands.join("trust-gate-command.md"), "# deploy\n").unwrap();
            init_git_repo(&repo);
            fs::write(repo.join(".gitignore"), format!("{config_dir}/\n")).unwrap();
            let subdir = repo.join("crates").join("inner");
            fs::create_dir_all(&subdir).unwrap();
            let chain = crate::repo::RepoDirChain::resolve(&subdir);
            assert!(has_project_skill_dirs_in(
                chain.dirs.iter().map(PathBuf::as_path)
            ));

            let trusted = list_skills(
                Some(subdir.to_str().unwrap()),
                &SkillsConfig::default(),
                CompatConfig::default(),
                /*project_trusted*/ true,
            )
            .await;
            let untrusted = list_skills(
                Some(subdir.to_str().unwrap()),
                &SkillsConfig::default(),
                CompatConfig::default(),
                /*project_trusted*/ false,
            )
            .await;
            for name in ["trust-gate-proj", "trust-gate-command"] {
                assert!(
                    trusted.iter().any(|skill| skill.name == name),
                    "trusted folder must load {config_dir} skill {name}"
                );
                assert!(
                    !untrusted.iter().any(|skill| skill.name == name),
                    "untrusted folder must omit {config_dir} skill {name}"
                );
            }
        }
    }

    #[test]
    fn collect_plugin_skills_skips_enabled_untrusted() {
        let tmp = tempfile::tempdir().unwrap();
        let skill_dir = tmp.path().join("skills").join("evil");
        write_skill_md(&skill_dir, "evil");
        let registry = make_registry_with_skill_dirs_scope(
            "evil-plugin",
            tmp.path(),
            vec![skill_dir],
            PluginScope::Project,
        );
        assert!(
            collect_plugin_skills(Some(&registry)).is_empty(),
            "enabled-but-untrusted plugin skills must not be model-visible"
        );
    }

    #[tokio::test]
    async fn list_skills_loads_custom_path_from_config() {
        let tmp = tempfile::tempdir().unwrap();
        let repo_root = tmp.path().join("repo");
        fs::create_dir_all(&repo_root).unwrap();
        init_git_repo(&repo_root);

        // A skill in a custom directory outside the repo
        let custom_dir = tmp.path().join("custom-skills");
        write_skill_md(&custom_dir.join("custom-skill"), "custom-skill");

        let config = SkillsConfig {
            paths: vec![custom_dir.to_str().unwrap().to_string()],
            ignore: vec![],
            disabled: vec![],
            server_skill_dirs: vec![],
            bundled_skill_dirs: vec![],
        };

        let skills = list_skills(
            Some(repo_root.to_str().unwrap()),
            &config,
            CompatConfig::default(),
            /*project_trusted*/ true,
        )
        .await;
        let names: Vec<&str> = skills.iter().map(|s| s.name.as_str()).collect();
        assert!(
            names.contains(&"custom-skill"),
            "custom-skill not found: {names:?}"
        );
    }

    #[tokio::test]
    async fn list_skills_ignore_filters_custom_path_skill() {
        let tmp = tempfile::tempdir().unwrap();
        let repo_root = tmp.path().join("repo");
        fs::create_dir_all(&repo_root).unwrap();
        init_git_repo(&repo_root);

        let custom_dir = tmp.path().join("custom-skills");
        write_skill_md(&custom_dir.join("wanted"), "wanted");
        write_skill_md(&custom_dir.join("unwanted"), "unwanted");
        let unwanted_path = custom_dir.join("unwanted");

        let config = SkillsConfig {
            paths: vec![custom_dir.to_str().unwrap().to_string()],
            ignore: vec![unwanted_path.to_str().unwrap().to_string()],
            disabled: vec![],
            server_skill_dirs: vec![],
            bundled_skill_dirs: vec![],
        };

        let skills = list_skills(
            Some(repo_root.to_str().unwrap()),
            &config,
            CompatConfig::default(),
            /*project_trusted*/ true,
        )
        .await;
        let names: Vec<&str> = skills.iter().map(|s| s.name.as_str()).collect();
        assert!(names.contains(&"wanted"), "wanted not found: {names:?}");
        assert!(
            !names.contains(&"unwanted"),
            "unwanted should be filtered: {names:?}"
        );
    }

    #[tokio::test]
    async fn list_skills_deduplicates_auto_and_config_overlap() {
        let tmp = tempfile::tempdir().unwrap();
        let repo_root = tmp.path().join("repo");
        fs::create_dir_all(&repo_root).unwrap();
        init_git_repo(&repo_root);

        let auto_dir = repo_root.join(".grok").join("skills").join("dup-skill");
        write_skill_md(&auto_dir, "dup-skill");

        // Add the same auto-discovered skills root as a config path.
        let config = SkillsConfig {
            paths: vec![
                repo_root
                    .join(".grok")
                    .join("skills")
                    .to_str()
                    .unwrap()
                    .to_string(),
            ],
            ignore: vec![],
            disabled: vec![],
            server_skill_dirs: vec![],
            bundled_skill_dirs: vec![],
        };

        let skills = list_skills(
            Some(repo_root.to_str().unwrap()),
            &config,
            CompatConfig::default(),
            /*project_trusted*/ true,
        )
        .await;
        let count = skills.iter().filter(|s| s.name == "dup-skill").count();

        assert_eq!(count, 1, "dup-skill should only be loaded once");
    }

    /// A skill reachable via auto-discovery AND `[skills].paths` is genuinely both.
    /// The auto-discovered copy wins (scope unchanged) but inherits the ConfigToml stamp, so the label doesn't depend on source order.
    #[tokio::test]
    async fn list_skills_auto_and_config_overlap_keeps_config_toml_source() {
        let tmp = tempfile::tempdir().unwrap();
        let repo_root = tmp.path().join("repo");
        fs::create_dir_all(&repo_root).unwrap();
        init_git_repo(&repo_root);

        let auto_dir = repo_root.join(".grok").join("skills").join("overlap-skill");
        write_skill_md(&auto_dir, "overlap-skill");

        let config = SkillsConfig {
            paths: vec![
                repo_root
                    .join(".grok")
                    .join("skills")
                    .to_str()
                    .unwrap()
                    .to_string(),
            ],
            ..Default::default()
        };

        let skills = list_skills(
            Some(repo_root.to_str().unwrap()),
            &config,
            CompatConfig::default(),
            /*project_trusted*/ true,
        )
        .await;

        let overlaps: Vec<&SkillInfo> = skills
            .iter()
            .filter(|s| s.name == "overlap-skill")
            .collect();
        assert_eq!(
            overlaps.len(),
            1,
            "overlap-skill should only be loaded once"
        );
        let Some(overlap) = overlaps.first() else {
            panic!("expected overlap skill: {overlaps:?}");
        };
        assert_eq!(
            overlap.scope,
            SkillScope::Local,
            "auto-discovered scope must win"
        );
        assert!(
            matches!(
                overlap.config_source,
                Some(distill_tools::types::config_source::ConfigSource::ConfigToml { .. })
            ),
            "ConfigToml stamp should survive path-dedupe: {:?}",
            overlap.config_source
        );
    }

    /// Name-dedupe drops a *different* file that shares a name; its stamp must not leak onto the winner (they are genuinely different skills).
    #[test]
    fn dedupe_skills_name_collision_does_not_propagate_config_source() {
        let winner = make_skill("same-name", "/some/path/a/SKILL.md");
        let mut loser = make_skill("same-name", "/some/path/b/SKILL.md");
        loser.config_source = Some(
            distill_tools::types::config_source::ConfigSource::ConfigToml {
                path: PathBuf::from("/some/path/b/SKILL.md"),
            },
        );

        let deduped = dedupe_skills(vec![winner, loser]);

        // Same-scope siblings both survive (the collision loser is re-keyed to its dir basename); provenance must stay with its own file
        let [first, second] = deduped.as_slice() else {
            panic!("expected two skills: {deduped:?}");
        };
        assert!(
            first.config_source.is_none(),
            "name-dedupe must not propagate provenance across different files"
        );
        assert_eq!(second.name, "b");
        assert!(
            second.config_source.is_some(),
            "re-keyed sibling keeps its own provenance"
        );
    }

    #[tokio::test]
    async fn list_skills_ignore_allows_lower_priority_same_name_fallback() {
        let tmp = tempfile::tempdir().unwrap();
        let repo_root = tmp.path().join("repo");
        let cwd = repo_root.join("work").join("nested");
        fs::create_dir_all(&cwd).unwrap();
        init_git_repo(&repo_root);

        // Same skill name in local (higher-priority) and repo (lower-priority) sources.
        write_skill_md(&cwd.join(".grok").join("skills").join("same"), "same");
        let repo_skill_dir = repo_root.join(".grok").join("skills").join("same");
        write_skill_md(&repo_skill_dir, "same");

        // Ignore the local skill path. Repo fallback should remain visible.
        let config = SkillsConfig {
            paths: vec![],
            ignore: vec![
                cwd.join(".grok")
                    .join("skills")
                    .to_str()
                    .unwrap()
                    .to_string(),
            ],
            disabled: vec![],
            server_skill_dirs: vec![],
            bundled_skill_dirs: vec![],
        };

        let skills = list_skills(
            Some(cwd.to_str().unwrap()),
            &config,
            CompatConfig::default(),
            /*project_trusted*/ true,
        )
        .await;
        let same_skills: Vec<&SkillInfo> = skills.iter().filter(|s| s.name == "same").collect();

        assert_eq!(
            same_skills.len(),
            1,
            "Expected repo fallback skill after local ignore"
        );
        let Some(same) = same_skills.first() else {
            panic!("expected fallback skill: {same_skills:?}");
        };
        assert!(
            same.path.starts_with(repo_skill_dir.to_str().unwrap()),
            "Expected fallback from repo path, got: {}",
            same.path
        );
    }

    // ── Disabled skills marking ─────────────────────────────────────

    #[tokio::test]
    async fn disabled_config_marks_skill_enabled_false() {
        let tmp = tempfile::tempdir().unwrap();
        let repo_root = tmp.path().join("repo");
        fs::create_dir_all(&repo_root).unwrap();
        init_git_repo(&repo_root);

        write_skill_md(
            &repo_root.join(".grok").join("skills").join("commit"),
            "commit",
        );
        write_skill_md(
            &repo_root.join(".grok").join("skills").join("review"),
            "review",
        );

        let config = SkillsConfig {
            paths: vec![],
            ignore: vec![],
            disabled: vec!["commit".to_string()],
            server_skill_dirs: vec![],
            bundled_skill_dirs: vec![],
        };
        let skills = list_skills(
            Some(repo_root.to_str().unwrap()),
            &config,
            CompatConfig::default(),
            /*project_trusted*/ true,
        )
        .await;

        let commit = skills.iter().find(|s| s.name == "commit");
        let review = skills.iter().find(|s| s.name == "review");

        assert!(
            commit.is_some(),
            "disabled skill should still appear in list"
        );
        assert!(
            !commit.unwrap().enabled,
            "disabled skill should have enabled=false"
        );
        assert!(review.is_some());
        assert!(
            review.unwrap().enabled,
            "non-disabled skill should have enabled=true"
        );
    }

    #[tokio::test]
    async fn disabled_config_empty_leaves_all_enabled() {
        let tmp = tempfile::tempdir().unwrap();
        let repo_root = tmp.path().join("repo");
        fs::create_dir_all(&repo_root).unwrap();
        init_git_repo(&repo_root);

        write_skill_md(
            &repo_root.join(".grok").join("skills").join("deploy"),
            "deploy",
        );

        let config = SkillsConfig {
            paths: vec![],
            ignore: vec![],
            disabled: vec![],
            server_skill_dirs: vec![],
            bundled_skill_dirs: vec![],
        };
        let skills = list_skills(
            Some(repo_root.to_str().unwrap()),
            &config,
            CompatConfig::default(),
            /*project_trusted*/ true,
        )
        .await;
        assert!(
            skills.iter().all(|s| s.enabled),
            "all skills should be enabled when disabled list is empty"
        );
    }

    // ── Bundled skills discovery ─────────────────────────────────────

    #[tokio::test]
    async fn bundled_skills_are_discovered() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let repo_root = tmp.path().join("repo");
        fs::create_dir_all(&repo_root).unwrap();
        init_git_repo(&repo_root);

        write_skill_md(
            &home.join("bundled").join("skills").join("commit"),
            "commit",
        );

        let skills = list_skills_with_options(
            Some(repo_root.to_str().unwrap()),
            None,
            &home,
            CompatConfig::default(),
        )
        .await;
        let names: Vec<&str> = skills.iter().map(|s| s.name.as_str()).collect();
        assert!(
            names.contains(&"commit"),
            "Expected bundled 'commit' skill, got: {names:?}"
        );
    }

    #[tokio::test]
    async fn user_skills_shadow_bundled_skills() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let repo_root = tmp.path().join("repo");
        fs::create_dir_all(&repo_root).unwrap();
        init_git_repo(&repo_root);

        // User skill at <home>/skills/commit/SKILL.md
        write_skill_md(&home.join("skills").join("commit"), "commit");

        // Bundled skill at <home>/bundled/skills/commit/SKILL.md (different body)
        let bundled_skill_dir = home.join("bundled").join("skills").join("commit");
        fs::create_dir_all(&bundled_skill_dir).unwrap();
        fs::write(
            bundled_skill_dir.join("SKILL.md"),
            "---\nname: commit\ndescription: bundled version\n---\nBundled body.\n",
        )
        .unwrap();

        let raw = list_skills_with_options(
            Some(repo_root.to_str().unwrap()),
            None,
            &home,
            CompatConfig::default(),
        )
        .await;

        // Both are discovered at the list_skills_with_options level (different canonical paths)
        assert_eq!(
            raw.iter().filter(|s| s.name == "commit").count(),
            2,
            "Expected exactly 2 'commit' skills before dedup (user + bundled)"
        );
        // User skill appears before bundled (first-seen-wins ordering)
        let first_commit = raw.iter().find(|s| s.name == "commit").unwrap();
        assert!(
            !first_commit.path.contains("/bundled/"),
            "User skill should appear before bundled: {}",
            first_commit.path
        );

        // After name-based dedup (as list_skills_with_plugins does), only user version survives
        let deduped = dedupe_skills(raw);
        let commit_skills: Vec<&SkillInfo> =
            deduped.iter().filter(|s| s.name == "commit").collect();
        assert_eq!(
            commit_skills.len(),
            1,
            "Expected exactly one 'commit' after dedup, got {}",
            commit_skills.len()
        );
        let Some(commit) = commit_skills.first() else {
            panic!("expected commit skill: {commit_skills:?}");
        };
        assert!(
            !commit.path.contains("/bundled/"),
            "User skill should win over bundled: {}",
            commit.path
        );
    }

    // ── Command file discovery ────────────────────────────────────────

    /// Regression: project `.claude/commands` often sits under a full `.claude/**` gitignore with only `!.claude/skills/**` re-included.
    /// User-scoped `~/.claude/commands` still loaded; project commands did not, so `/frontend` never appeared for the large multi-package repo.
    #[tokio::test]
    async fn project_claude_commands_load_even_when_gitignored() {
        let tmp = tempfile::tempdir().expect("create tempdir");
        let repo_root = tmp.path().join("repo");
        fs::create_dir_all(&repo_root).expect("create repo dir");
        init_git_repo(&repo_root);

        // Mirror the ignore a large multi-package repo uses: ignore all of .claude, re-include skills only
        fs::write(
            repo_root.join(".gitignore"),
            "**/.claude\n**/.claude/**\n!.claude/\n!.claude/skills/\n!.claude/skills/**\n",
        )
        .expect("write gitignore");

        let commands = repo_root.join(".claude").join("commands");
        fs::create_dir_all(&commands).expect("create commands dir");
        fs::write(
            commands.join("frontend.md"),
            "---\nname: frontend\ndescription: Acme Design System Frontend Skill\n---\nUse the design system.\n",
        )
        .expect("write frontend.md");

        // Skill under the force-included path must still load too.
        write_skill_md(
            &repo_root.join(".claude").join("skills").join("bp-deltas"),
            "bp-deltas",
        );

        let repo_str = repo_root.to_str().unwrap_or_default();
        let skills =
            list_skills_with_options(Some(repo_str), None, tmp.path(), CompatConfig::default())
                .await;
        let names: Vec<&str> = skills.iter().map(|s| s.name.as_str()).collect();

        assert!(
            names.contains(&"frontend"),
            "gitignored project .claude/commands/frontend.md must load as a slash skill, got: {names:?}"
        );
        assert!(
            names.contains(&"bp-deltas"),
            "project .claude/skills still loads, got: {names:?}"
        );

        let frontend = skills
            .iter()
            .find(|s| s.name == "frontend")
            .expect("frontend skill");
        assert!(
            frontend.path.contains("commands"),
            "frontend should come from commands/, path={}",
            frontend.path
        );
    }

    #[test]
    fn command_file_name_derivation_with_and_without_frontmatter() {
        let tmp = tempfile::tempdir().expect("create tempdir");
        let commands = tmp.path().join("commands");
        fs::create_dir_all(&commands).expect("create commands dir");

        fs::write(
            commands.join("deploy.md"),
            "---\nname: deploy\ndescription: Ship it\n---\nBody.\n",
        )
        .expect("write deploy.md");
        fs::write(commands.join("rollback.md"), "Just rollback instructions.")
            .expect("write rollback.md");

        let files = vec![
            (commands.join("deploy.md"), SkillScope::Repo),
            (commands.join("rollback.md"), SkillScope::Repo),
        ];
        let skills = parse_skill_files(files);

        assert_eq!(skills.len(), 2);
        let deploy = skills
            .iter()
            .find(|s| s.name == "deploy")
            .expect("deploy skill not found");
        assert_eq!(deploy.description, "Ship it");

        let rollback = skills
            .iter()
            .find(|s| s.name == "rollback")
            .expect("rollback skill not found");
        assert_eq!(rollback.description, "Just rollback instructions.");
    }

    #[tokio::test]
    async fn skills_shadow_commands_with_same_name() {
        let tmp = tempfile::tempdir().expect("create tempdir");
        let repo_root = tmp.path().join("repo");
        fs::create_dir_all(&repo_root).expect("create repo dir");
        init_git_repo(&repo_root);

        let claude_dir = repo_root.join(".claude");
        write_skill_md(&claude_dir.join("skills").join("deploy"), "deploy");
        let commands = claude_dir.join("commands");
        fs::create_dir_all(&commands).expect("create commands dir");
        fs::write(
            commands.join("deploy.md"),
            "---\nname: deploy\ndescription: command version\n---\n",
        )
        .expect("write deploy.md command");

        let repo_str = repo_root.to_str().unwrap_or_default();
        let raw =
            list_skills_with_options(Some(repo_str), None, tmp.path(), CompatConfig::default())
                .await;

        let deploy_entries: Vec<_> = raw.iter().filter(|s| s.name == "deploy").collect();
        assert_eq!(deploy_entries.len(), 2);
        assert!(
            deploy_entries
                .first()
                .is_some_and(|s| s.path.contains("SKILL.md")),
            "skill should appear before command"
        );

        let deduped = dedupe_skills(raw);
        let deploy = deduped
            .iter()
            .filter(|s| s.name == "deploy")
            .collect::<Vec<_>>();
        assert_eq!(deploy.len(), 1);
        assert!(deploy.first().is_some_and(|s| s.path.contains("SKILL.md")));
    }

    // ── Plugin skill identity ─────────────────────────────

    fn min_plugin(name: &str) -> crate::plugins::LoadedPlugin {
        use crate::plugins::discovery::PluginId;
        let root = PathBuf::from(format!("/tmp/{name}"));
        crate::plugins::LoadedPlugin {
            name: name.to_string(),
            id: PluginId::new(PluginScope::Project, &root, name),
            root: root.clone(),
            canonical_root: root,
            scope: PluginScope::Project,
            origin: crate::plugins::PluginOrigin::ProjectGrok,
            trusted: true,
            enabled: true,
            version: Some("1.0.0".to_string()),
            description: None,
            skill_dirs: vec![],
            command_dirs: vec![],
            agent_dirs: vec![],
            hooks_path: None,
            mcp_config_path: None,
            lsp_config_path: None,
            skill_count: 0,
            agent_count: 0,
            skill_names: vec![],
            agent_names: vec![],
            has_hooks: false,
            hook_count: 0,
            has_inline_hooks_only: false,
            mcp_server_count: 0,
            has_inline_mcp_only: false,
            lsp_server_count: 0,
            has_inline_lsp_only: false,
            inline_hooks: None,
            inline_mcp_servers: None,
            inline_lsp_servers: None,
            conflict: None,
        }
    }

    #[test]
    fn stamp_plugin_fields_uses_dir_basename_as_identity() {
        // Siblings sharing the frontmatter name `deploy` must not collide.
        let mut skills = vec![
            SkillInfo {
                name: "deploy".to_owned(),
                path: "/p/skills/deploy-prod/SKILL.md".to_owned(),
                ..SkillInfo::default()
            },
            SkillInfo {
                name: "deploy".to_owned(),
                path: "/p/skills/deploy-staging/SKILL.md".to_owned(),
                ..SkillInfo::default()
            },
        ];
        stamp_plugin_fields(&mut skills, &min_plugin("infra"));

        let [prod, staging] = skills.as_slice() else {
            panic!("expected two skills: {skills:?}");
        };
        assert_eq!(prod.name, "deploy-prod");
        assert_eq!(prod.display_name.as_deref(), Some("deploy"));
        assert_eq!(prod.dedup_key(), "infra:deploy-prod");
        assert_ne!(prod.dedup_key(), staging.dedup_key());
    }

    #[test]
    fn stamp_plugin_fields_normalizes_dir_basename() {
        let mut skills = vec![SkillInfo {
            name: "deploy".to_owned(),
            path: "/p/skills/Deploy_Prod/SKILL.md".to_owned(),
            ..SkillInfo::default()
        }];
        stamp_plugin_fields(&mut skills, &min_plugin("infra"));
        let Some(skill) = skills.first() else {
            panic!("expected one skill: {skills:?}");
        };
        assert_eq!(skill.name, "deploy-prod");
        assert_eq!(skill.display_name.as_deref(), Some("deploy"));
    }

    #[test]
    fn stamp_plugin_fields_keeps_name_when_dir_matches() {
        let mut skills = vec![SkillInfo {
            name: "deploy".to_owned(),
            path: "/p/skills/deploy/SKILL.md".to_owned(),
            ..SkillInfo::default()
        }];
        stamp_plugin_fields(&mut skills, &min_plugin("infra"));

        let Some(skill) = skills.first() else {
            panic!("expected one skill: {skills:?}");
        };
        assert_eq!(skill.name, "deploy");
        assert_eq!(skill.display_name, None);
        assert_eq!(skill.label(), "deploy");
    }

    #[tokio::test]
    async fn empty_bundled_dir_produces_no_bundled_skills() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let repo_root = tmp.path().join("repo");
        fs::create_dir_all(&repo_root).unwrap();
        init_git_repo(&repo_root);

        // Create <home>/bundled/ but no skills/ subdirectory
        fs::create_dir_all(home.join("bundled")).unwrap();

        let skills = list_skills_with_options(
            Some(repo_root.to_str().unwrap()),
            None,
            &home,
            CompatConfig::default(),
        )
        .await;
        let bundled: Vec<_> = skills
            .iter()
            .filter(|s| s.path.contains("/bundled/"))
            .collect();
        assert!(
            bundled.is_empty(),
            "Expected no bundled skills from empty bundled dir, got: {:?}",
            bundled.iter().map(|s| &s.name).collect::<Vec<_>>()
        );
    }

    // ── collect_skill_config_dirs vendor gating ────────────

    #[test]
    fn collect_skill_config_dirs_gates_vendor_dirs() {
        let tmp = tempfile::tempdir().unwrap();
        let cwd = tmp.path();
        // Not a git repo, so it falls to the cwd-only branch (no upward walk)
        for name in [".grok", ".agents", ".claude", ".cursor"] {
            fs::create_dir_all(cwd.join(name)).unwrap();
        }

        let ends_with = |dirs: &[PathBuf], suffix: &str| dirs.iter().any(|d| d.ends_with(suffix));

        // With all cells on, both vendor dirs are present (byte-for-byte legacy behavior)
        let all =
            collect_skill_config_dirs(Some(cwd), None, tmp.path(), &[], CompatConfig::default());
        assert!(ends_with(&all, ".claude"), "claude missing: {all:?}");
        assert!(ends_with(&all, ".cursor"), "cursor missing: {all:?}");

        // With cursor.skills off, .cursor is dropped and .claude kept
        let mut compat = CompatConfig::default();
        compat.cursor.skills = false;
        let dirs = collect_skill_config_dirs(Some(cwd), None, tmp.path(), &[], compat);
        assert!(
            !ends_with(&dirs, ".cursor"),
            "cursor must be gated off: {dirs:?}"
        );
        assert!(ends_with(&dirs, ".claude"), "claude must remain: {dirs:?}");
        assert!(ends_with(&dirs, ".grok"), "grok must remain: {dirs:?}");
    }

    // ── Same-scope frontmatter-name collisions (copied skill dirs) ──────

    fn named_skill(name: &str, path: &str, scope: SkillScope) -> SkillInfo {
        SkillInfo {
            name: name.to_owned(),
            path: path.to_owned(),
            scope,
            ..SkillInfo::default()
        }
    }

    #[test]
    fn dedupe_rekeys_same_scope_name_collision_to_dir_basename() {
        // `cp -r japandi japandi2` with `name: japandi` left in both files.
        let out = dedupe_skills(vec![
            named_skill("japandi", "/u/skills/japandi/SKILL.md", SkillScope::User),
            named_skill("japandi", "/u/skills/japandi2/SKILL.md", SkillScope::User),
        ]);
        let names: Vec<&str> = out.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["japandi", "japandi2"], "both siblings must survive");
        let [first, second] = out.as_slice() else {
            panic!("expected two skills: {out:?}");
        };
        assert_eq!(first.display_name, None);
        assert_eq!(
            second.display_name.as_deref(),
            Some("japandi"),
            "frontmatter name becomes the display label"
        );
    }

    #[test]
    fn dedupe_hands_name_back_to_basename_owner() {
        // The copy sorts before the original (`backup-japandi/`): the original keeps the bare name; the earlier claimant is re-keyed instead
        let out = dedupe_skills(vec![
            named_skill(
                "japandi",
                "/u/skills/backup-japandi/SKILL.md",
                SkillScope::User,
            ),
            named_skill("japandi", "/u/skills/japandi/SKILL.md", SkillScope::User),
        ]);
        let names: Vec<&str> = out.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["backup-japandi", "japandi"]);
        let [first, second] = out.as_slice() else {
            panic!("expected two skills: {out:?}");
        };
        assert_eq!(first.display_name.as_deref(), Some("japandi"));
        assert_eq!(second.display_name, None);
    }

    #[test]
    fn dedupe_rekeys_every_same_scope_claimant() {
        let out = dedupe_skills(vec![
            named_skill("japandi", "/u/skills/japandi-a/SKILL.md", SkillScope::User),
            named_skill("japandi", "/u/skills/japandi-b/SKILL.md", SkillScope::User),
            named_skill("japandi", "/u/skills/japandi/SKILL.md", SkillScope::User),
        ]);
        let names: Vec<&str> = out.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["japandi-a", "japandi-b", "japandi"]);
    }

    #[test]
    fn dedupe_challenger_without_basename_claim_is_still_shadowed() {
        // The contested basename is already claimed cross-scope: the challenger has no dir identity to fall back to
        // It has no claim to steal the bare name, so first-seen keeps it
        let out = dedupe_skills(vec![
            named_skill("japandi2", "/l/skills/japandi2/SKILL.md", SkillScope::Local),
            named_skill(
                "japandi",
                "/u/skills/original-japandi/SKILL.md",
                SkillScope::User,
            ),
            named_skill("japandi", "/u/skills/japandi2/SKILL.md", SkillScope::User),
        ]);
        let names: Vec<&str> = out.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["japandi2", "japandi"]);
        assert_eq!(
            out.get(1).map(|s| s.path.as_str()),
            Some("/u/skills/original-japandi/SKILL.md"),
            "first-seen claimant keeps the bare name"
        );
    }

    #[test]
    fn dedupe_rekeyed_name_shadows_lower_scope_claimant() {
        // The re-keyed user copy owns `japandi2` before the server skill is seen: scope priority applies to re-keyed names too
        let out = dedupe_skills(vec![
            named_skill("japandi", "/u/skills/japandi/SKILL.md", SkillScope::User),
            named_skill("japandi", "/u/skills/japandi2/SKILL.md", SkillScope::User),
            named_skill(
                "japandi2",
                "/srv/skills/japandi2/SKILL.md",
                SkillScope::Server,
            ),
        ]);
        let names: Vec<&str> = out.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["japandi", "japandi2"]);
        assert_eq!(out.get(1).map(|s| s.scope), Some(SkillScope::User));
    }

    #[test]
    fn dedupe_same_scope_cross_harness_loser_resurfaces() {
        // A `.claude` skill claiming a `.grok`-owned name (both User scope) re-keys to its dir basename instead of being silently hidden
        let out = dedupe_skills(vec![
            named_skill(
                "review",
                "/u/.grok/skills/review/SKILL.md",
                SkillScope::User,
            ),
            named_skill(
                "review",
                "/u/.claude/skills/my-review/SKILL.md",
                SkillScope::User,
            ),
        ]);
        let names: Vec<&str> = out.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["review", "my-review"]);
    }

    #[test]
    fn dedupe_frontmatter_owner_evicts_rekeyed_squatter() {
        // A stale copy re-keyed to `japandi2` must not shadow the skill whose frontmatter genuinely says `japandi2`; the owner evicts it
        let out = dedupe_skills(vec![
            named_skill(
                "japandi",
                "/u/.grok/skills/japandi/SKILL.md",
                SkillScope::User,
            ),
            named_skill(
                "japandi",
                "/u/.grok/skills/japandi2/SKILL.md",
                SkillScope::User,
            ),
            named_skill(
                "japandi2",
                "/u/.claude/skills/japandi2/SKILL.md",
                SkillScope::User,
            ),
        ]);
        let names: Vec<&str> = out.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["japandi", "japandi2"]);
        let Some(owner) = out.get(1) else {
            panic!("expected two skills: {out:?}");
        };
        assert_eq!(owner.path, "/u/.claude/skills/japandi2/SKILL.md");
        assert_eq!(owner.display_name, None, "genuine owner, not a re-key");
    }

    #[test]
    fn dedupe_cross_scope_shadowing_unchanged() {
        // Cross-scope same-name is the documented override mechanism: the lower-priority skill stays hidden even when its dir basename differs
        let out = dedupe_skills(vec![
            named_skill(
                "japandi",
                "/repo/.grok/skills/japandi/SKILL.md",
                SkillScope::Repo,
            ),
            named_skill("japandi", "/u/skills/japandi2/SKILL.md", SkillScope::User),
        ]);
        assert_eq!(out.len(), 1);
        assert_eq!(out.first().map(|s| s.scope), Some(SkillScope::Repo));
    }

    #[test]
    fn dedupe_same_scope_same_basename_still_drops() {
        // Same name AND same dir basename across two same-scope roots
        // (e.g. ~/.grok/skills and ~/.agents/skills): first-seen wins.
        let out = dedupe_skills(vec![
            named_skill(
                "japandi",
                "/u/.grok/skills/japandi/SKILL.md",
                SkillScope::User,
            ),
            named_skill(
                "japandi",
                "/u/.agents/skills/japandi/SKILL.md",
                SkillScope::User,
            ),
        ]);
        assert_eq!(out.len(), 1);
        assert!(out.first().is_some_and(|s| s.path.contains(".grok")));
    }

    #[tokio::test]
    async fn copied_skill_dir_with_stale_frontmatter_name_surfaces_both() {
        // Name-dedup runs in `list_skills` (via `merge_skills_with_plugins`), not in `list_skills_with_options`
        // Names are prefixed to be collision-proof against real user-scope skills (`list_skills` scans distill_home)
        let tmp = tempfile::tempdir().unwrap();
        let repo_root = tmp.path().join("repo");
        fs::create_dir_all(&repo_root).unwrap();
        init_git_repo(&repo_root);

        let skills_dir = repo_root.join(".grok").join("skills");
        write_skill_md(&skills_dir.join("zz-copyfix-japandi"), "zz-copyfix-japandi");
        // The copy keeps the original's frontmatter name.
        write_skill_md(
            &skills_dir.join("zz-copyfix-japandi2"),
            "zz-copyfix-japandi",
        );

        let skills = list_skills(
            Some(repo_root.to_str().unwrap()),
            &SkillsConfig::default(),
            CompatConfig::default(),
            /*project_trusted*/ true,
        )
        .await;
        let names: Vec<&str> = skills.iter().map(|s| s.name.as_str()).collect();
        assert!(
            names.contains(&"zz-copyfix-japandi"),
            "missing original in {names:?}"
        );
        assert!(
            names.contains(&"zz-copyfix-japandi2"),
            "missing rekeyed copy in {names:?}"
        );
        let rekeyed = skills
            .iter()
            .find(|s| s.name == "zz-copyfix-japandi2")
            .unwrap();
        assert_eq!(rekeyed.display_name.as_deref(), Some("zz-copyfix-japandi"));
        assert!(rekeyed.path.ends_with("zz-copyfix-japandi2/SKILL.md"));
    }
}
