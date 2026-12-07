// Modified for Distill by Samuel Fajreldines, 2026.
//! Which check files carry an older copy of the property checker than the
//! skill ships, so `100x verify status` can say so (upstream `lib/engine-drift.mjs`).

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;

use super::{Row, split_covers, walk};

/// What each engine version added, in a sentence that fits after "engine N adds".
pub const CHANGES: &[(u32, &str)] = &[(
    2,
    "refusal styles (refuses), values:<step>, pinned:<step>, a way out that is a sentence, a limit on the states a missing guard opens, and a progress line for a long run",
)];

static MARK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:^|[\r\n\u{2028}\u{2029}])// ---- ENGINE\.").unwrap());
static VERSION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:^|[\r\n\u{2028}\u{2029}])const ENGINE_VERSION = (\d+);").unwrap()
});
static SCRIPT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\.(?:mjs|cjs|js)$").unwrap());

const BIGGEST: u64 = 2 * 1024 * 1024;

fn shipped_engine_file() -> Option<&'static str> {
    crate::embedded::text("skills/100x/assets/property-checker.mjs")
}

/// The engine version in `text`: the number below its ENGINE line, 1 for a
/// copy made before the number existed, and `None` when the file holds none.
pub fn engine_version(text: &str) -> Option<u32> {
    let mark = MARK.find(text)?;
    let rest = &text[mark.start()..];
    match VERSION.captures(rest) {
        Some(found) => Some(found[1].parse().unwrap_or(1)),
        None => Some(1),
    }
}

/// The script a command runs, as a path inside the project.
fn scripts_of(root: &Path, command: &str) -> Vec<String> {
    let mut out = Vec::new();
    for word in command.split_whitespace() {
        let unquoted = word.strip_prefix(['\'', '"']).unwrap_or(word);
        let unquoted = unquoted.strip_suffix(['\'', '"']).unwrap_or(unquoted);
        let name = unquoted.strip_prefix("./").unwrap_or(unquoted);
        if !SCRIPT.is_match(name)
            || name.starts_with('-')
            || name.contains(['$', '*', '?', '<', '>', '|', ';', '&'])
            || Path::new(name).is_absolute()
            || Path::new(name).has_root()
            || name.split('/').any(|part| part == "..")
        {
            continue;
        }
        if root.join(name).exists() {
            out.push(name.to_owned());
        }
    }
    out
}

/// One check file that carries an older engine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Older {
    pub file: String,
    pub version: u32,
    pub rows: Vec<String>,
}

/// The shipped version, and the check files older than it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Drift {
    pub shipped: Option<u32>,
    pub older: Vec<Older>,
}

struct Seen {
    version: Option<u32>,
    rows: Vec<String>,
}

/// The check files of the ledger with an engine older than the shipped one:
/// the files a property covers, and the script its command runs.
/// The characters ICU orders before the digits, in its order, starting with
/// the space: punctuation and symbols come first, as `localeCompare` sorts.
const BEFORE_DIGITS: &str = " _-,;:!?.'\"()[]{}@*/\\&#%`^+<=>|~$";

/// A character's place in the collation: its group and its order inside the
/// group. Case is kept in a second key, so letters decide before case does.
fn collation_key(name: &str) -> (Vec<(u8, u32)>, Vec<u8>) {
    let mut primary = Vec::with_capacity(name.len());
    let mut case = Vec::with_capacity(name.len());
    for ch in name.chars() {
        if let Some(rank) = BEFORE_DIGITS.find(ch) {
            primary.push((0, rank as u32));
        } else if ch.is_ascii_digit() {
            primary.push((1, ch as u32));
        } else if ch.is_alphabetic() {
            for folded in ch.to_lowercase() {
                primary.push((2, folded as u32));
                case.push(u8::from(folded != ch));
            }
        } else if ch.is_numeric() {
            primary.push((1, ch as u32));
        } else {
            primary.push((0, 1_000 + ch as u32));
        }
    }
    (primary, case)
}

/// `String.localeCompare`, as close as the standard library gets without ICU:
/// punctuation before digits, digits before letters, letters without case, and
/// a lower-case letter sorts before the upper-case one it equals.
fn locale_name_cmp(left: &str, right: &str) -> std::cmp::Ordering {
    let (left_primary, left_case) = collation_key(left);
    let (right_primary, right_case) = collation_key(right);
    left_primary
        .cmp(&right_primary)
        .then_with(|| left_case.cmp(&right_case))
}

pub fn drift(root: &Path, rows: &[Row]) -> Drift {
    let Some(shipped) = shipped_engine_file().and_then(engine_version) else {
        return Drift::default();
    };
    let mut seen: BTreeMap<String, Seen> = BTreeMap::new();
    for row in rows {
        if row.get("kind").map_or("", String::as_str) == "waived" {
            continue;
        }
        let mut files = Vec::new();
        for entry in split_covers(row.get("covers").map_or("", String::as_str)) {
            walk(root, &entry, &mut files);
        }
        files.extend(scripts_of(
            root,
            row.get("command").map_or("", String::as_str),
        ));
        let ids: std::collections::BTreeSet<String> = files.into_iter().collect();
        for file in ids {
            if !SCRIPT.is_match(&file) {
                continue;
            }
            let entry = seen.entry(file.clone()).or_insert_with(|| {
                let path = super::inside(root, &file);
                let version = fs::metadata(&path)
                    .ok()
                    .filter(|meta| meta.len() <= BIGGEST)
                    .and_then(|_| fs::read(&path).ok())
                    .and_then(|bytes| engine_version(&String::from_utf8_lossy(&bytes)));
                Seen {
                    version,
                    rows: Vec::new(),
                }
            });
            entry.rows.push(row.get("id").cloned().unwrap_or_default());
        }
    }
    let mut older: Vec<Older> = seen
        .into_iter()
        .filter_map(|(file, item)| {
            let version = item.version?;
            (version < shipped).then_some(Older {
                file,
                version,
                rows: item.rows,
            })
        })
        .collect();
    older.sort_by(|a, b| locale_name_cmp(&a.file, &b.file));
    Drift {
        shipped: Some(shipped),
        older,
    }
}

/// The note `100x verify status` prints, or `None` when every file is current.
pub fn drift_note(drift: &Drift) -> Option<String> {
    let shipped = &drift.shipped;
    let older = &drift.older;
    if older.is_empty() {
        return None;
    }
    let smallest = older.iter().map(|item| item.version).min().unwrap_or(0);
    let adds = CHANGES
        .iter()
        .filter(|(version, _)| *version > smallest)
        .map(|(version, text)| format!("Engine {version} adds {text}."))
        .collect::<Vec<_>>()
        .join(" ");
    let mut lines = vec![format!(
        "note  {} check file{} an older engine than the skill's property checker, which is engine {}. An old copy keeps checking what it checked.",
        older.len(),
        if older.len() == 1 {
            " carries"
        } else {
            "s carry"
        },
        shipped.unwrap_or_default()
    )];
    for item in older.iter().take(6) {
        let shown = item
            .rows
            .iter()
            .take(3)
            .cloned()
            .collect::<Vec<_>>()
            .join(", ");
        let more = if item.rows.len() > 3 {
            format!(" and {} more", item.rows.len() - 3)
        } else {
            String::new()
        };
        lines.push(format!(
            "  {}  engine {}  used by {shown}{more}",
            item.file, item.version
        ));
    }
    if older.len() > 6 {
        lines.push(format!("  and {} more", older.len() - 6));
    }
    lines.push(format!(
        "{adds} To get them, copy everything below the line that says ENGINE from skills/100x/assets/property-checker.mjs into the file and run it. A big model can take minutes, and the progress lines on stderr say it is still going. Then read what the new checks say about the model. 100x ref properties explains each."
    ));
    Some(lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn row(pairs: &[(&str, &str)]) -> Row {
        pairs
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect()
    }

    #[test]
    fn engine_version_reads_the_number_below_the_line() {
        let shipped = shipped_engine_file().expect("shipped engine");
        assert_eq!(engine_version(shipped), Some(2));
        assert_eq!(
            engine_version("// ---- ENGINE. below\nconst x = 1;\n"),
            Some(1)
        );
        assert_eq!(engine_version("export const x = 1;\n"), None);
        assert_eq!(
            engine_version(
                "// the engine is below the line that says ENGINE\nconst ENGINE_VERSION = 7;\n"
            ),
            None,
            "a mention of the line is not the line"
        );
        assert_eq!(
            engine_version(
                "const ENGINE_VERSION = 9;\n// ---- ENGINE. No need to edit below this line. ----\nconst x = 1;\n"
            ),
            Some(1),
            "a number above the line belongs to the model"
        );
        assert_eq!(
            engine_version("// ---- ENGINE. below\r\nconst ENGINE_VERSION = 4;\r\n"),
            Some(4),
            "a copy saved with Windows line ends is read"
        );
        assert_eq!(
            engine_version("// ---- ENGINE. below\rconst ENGINE_VERSION = 4;\r"),
            Some(4),
            "a lone carriage return separates lines"
        );
        assert_eq!(
            engine_version("// ---- ENGINE. below\u{2028}const ENGINE_VERSION = 4;\u{2028}"),
            Some(4),
            "a Unicode line separator separates lines"
        );
    }

    #[test]
    fn status_names_a_file_either_covered_or_run_by_a_command() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path();
        fs::create_dir_all(root.join("verify")).expect("verify");
        fs::write(root.join("lib.mjs"), "export const x = 1;\n").expect("lib");
        fs::write(root.join("verify/old.check.mjs"), "// ---- ENGINE.\n").expect("old");
        fs::write(
            root.join("verify/fresh.check.mjs"),
            shipped_engine_file().expect("shipped"),
        )
        .expect("fresh");
        let rows = vec![
            row(&[
                ("id", "old-rule"),
                ("kind", "invariant"),
                ("covers", "lib.mjs,verify/old.check.mjs"),
                ("command", "node verify/old.check.mjs"),
            ]),
            row(&[
                ("id", "fresh-rule"),
                ("kind", "invariant"),
                ("covers", "verify/fresh.check.mjs"),
                ("command", "node verify/fresh.check.mjs"),
            ]),
            row(&[
                ("id", "by-command"),
                ("kind", "invariant"),
                ("covers", "lib.mjs"),
                ("command", "node ./verify/old.check.mjs --quiet"),
            ]),
            row(&[
                ("id", "waived"),
                ("kind", "waived"),
                ("covers", "verify/old.check.mjs"),
                ("command", ""),
            ]),
        ];
        let found = drift(root, &rows);
        assert_eq!(found.shipped, Some(2));
        assert_eq!(found.older.len(), 1);
        assert_eq!(found.older[0].file, "verify/old.check.mjs");
        assert_eq!(found.older[0].rows, vec!["old-rule", "by-command"]);
        let note = drift_note(&found).expect("note");
        assert!(note.starts_with("note  1 check file carries an older engine"));
        assert!(note.contains("  verify/old.check.mjs  engine 1  used by old-rule, by-command"));
        assert!(note.contains("Engine 2 adds refusal styles"));
    }

    #[test]
    fn a_word_that_cannot_name_a_project_script_is_left_alone() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path();
        for name in ["-flag.mjs", "a&b.mjs", "plain.mjs", "docs/readme.md"] {
            fs::create_dir_all(root.join(Path::new(name).parent().unwrap_or(Path::new(""))))
                .expect("dir");
            fs::write(root.join(name), "// ---- ENGINE.\n").expect("write");
        }
        let rows = vec![row(&[
            ("id", "words"),
            ("kind", "invariant"),
            ("covers", "docs"),
            (
                "command",
                "node -flag.mjs a&b.mjs /plain.mjs ../out.mjs docs/readme.md plain.mjs",
            ),
        ])];
        let found = drift(root, &rows);
        assert_eq!(
            found
                .older
                .iter()
                .map(|o| o.file.as_str())
                .collect::<Vec<_>>(),
            vec!["plain.mjs"]
        );
    }

    #[test]
    fn six_files_are_listed_and_a_seventh_is_counted() {
        let entry = |n: usize| Older {
            file: format!("verify/f{n}.mjs"),
            version: 1,
            rows: vec!["a".to_owned()],
        };
        let mut drift = Drift {
            shipped: Some(2),
            older: (0..6).map(entry).collect(),
        };
        let six = drift_note(&drift).expect("note");
        assert!(six.contains("6 check files carry"));
        assert!(six.contains("  verify/f5.mjs  engine 1  used by a"));
        assert!(!six.contains("and 1 more"));
        drift.older.push(entry(6));
        let seven = drift_note(&drift).expect("note");
        assert!(seven.contains("  and 1 more"));
        assert!(!seven.contains("verify/f6.mjs"));
    }

    #[test]
    fn a_covered_check_file_with_a_leading_slash_is_read_inside_the_project() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path();
        fs::create_dir_all(root.join("verify")).expect("verify");
        fs::write(root.join("verify/old.check.mjs"), "// ---- ENGINE.\n").expect("old");
        let rows = vec![row(&[
            ("id", "old-rule"),
            ("kind", "invariant"),
            ("covers", "/verify/old.check.mjs"),
            ("command", ""),
        ])];
        let found = drift(root, &rows);
        assert_eq!(
            found
                .older
                .iter()
                .map(|item| item.file.as_str())
                .collect::<Vec<_>>(),
            vec!["/verify/old.check.mjs"]
        );
    }

    #[test]
    fn a_check_file_that_is_not_utf8_is_still_read() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path();
        fs::create_dir_all(root.join("verify")).expect("verify");
        fs::write(
            root.join("verify/old.check.mjs"),
            b"// ---- ENGINE.\n\xFF\n",
        )
        .expect("old");
        let rows = vec![row(&[
            ("id", "old-rule"),
            ("kind", "invariant"),
            ("covers", "verify/old.check.mjs"),
            ("command", ""),
        ])];
        let found = drift(root, &rows);
        assert_eq!(found.older.len(), 1, "{found:?}");
        assert_eq!(found.older[0].version, 1);
    }

    #[test]
    fn a_command_word_loses_one_quote_pair_as_upstream_does() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path();
        fs::create_dir_all(root.join("verify")).expect("verify");
        fs::write(root.join("verify/old.check.mjs"), "// ---- ENGINE.\n").expect("old");
        assert_eq!(
            scripts_of(root, "node 'verify/old.check.mjs'"),
            vec!["verify/old.check.mjs".to_owned()]
        );
        assert!(
            scripts_of(root, r#"sh -c "node 'verify/old.check.mjs'""#).is_empty(),
            "one quote pair is removed, not every quote"
        );
    }

    #[test]
    fn names_sort_as_locale_compare_does() {
        let mut names = vec![
            "scripts/B.mjs",
            "scripts/a.mjs",
            "scripts/A.mjs",
            "scripts/c.mjs",
        ];
        names.sort_by(|left, right| locale_name_cmp(left, right));
        assert_eq!(
            names,
            vec![
                "scripts/a.mjs",
                "scripts/A.mjs",
                "scripts/B.mjs",
                "scripts/c.mjs"
            ]
        );
        // `node -e 'console.log([...].sort((a, b) => a.localeCompare(b)))'`
        let mut names = vec![
            "a1.mjs",
            "a_.mjs",
            "aA.mjs",
            "a-a.mjs",
            "a.mjs",
            "a.mjs.bak",
            "a/b.mjs",
            "a b.mjs",
            "a+b.mjs",
        ];
        names.sort_by(|left, right| locale_name_cmp(left, right));
        assert_eq!(
            names,
            vec![
                "a b.mjs",
                "a_.mjs",
                "a-a.mjs",
                "a.mjs",
                "a.mjs.bak",
                "a/b.mjs",
                "a+b.mjs",
                "a1.mjs",
                "aA.mjs"
            ]
        );
        let mut names = vec!["verify/ac.mjs", "verify/Ab.mjs"];
        names.sort_by(|left, right| locale_name_cmp(left, right));
        assert_eq!(names, vec!["verify/Ab.mjs", "verify/ac.mjs"]);
    }
}
