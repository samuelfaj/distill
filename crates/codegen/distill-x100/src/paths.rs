// Modified for Distill by Samuel Fajreldines, 2026.
//! The global 100x folder and the project folder (`.100x/`).

use std::path::{Path, PathBuf};

/// The folder that holds a project's run state.
pub const PROJECT_DIR: &str = ".100x";

/// The global folder: `$X100_HOME` when set, else `<distill home>/x100`.
///
/// A relative `$X100_HOME` is made absolute here: the harness puts its `bin`
/// folder on PATH, and a relative entry would follow a later `cd` and let a
/// project folder shadow `100x` and other commands.
pub fn global_dir() -> PathBuf {
    global_from(std::env::var_os("X100_HOME"))
}

/// The folder a `$X100_HOME` value names, made absolute, or the default when absent.
fn global_from(value: Option<std::ffi::OsString>) -> PathBuf {
    match value.filter(|value| !value.is_empty()) {
        Some(dir) => {
            let dir = PathBuf::from(dir);
            std::path::absolute(&dir).unwrap_or(dir)
        }
        None => distill_dirs::distill_home().join("x100"),
    }
}

fn same_folder(a: &Path, b: &Path) -> bool {
    match (dunce::canonicalize(a), dunce::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

/// The nearest folder at or above `from` that holds a `.100x` folder, which is
/// neither the global folder nor an install home (a `.100x` with `install.json`).
pub fn find_project_root(from: &Path, global: &Path) -> Option<PathBuf> {
    let mut dir = Some(from);
    while let Some(current) = dir {
        let candidate = current.join(PROJECT_DIR);
        if candidate.exists()
            && !same_folder(&candidate, global)
            && !candidate.join("install.json").exists()
        {
            return Some(current.to_path_buf());
        }
        dir = current.parent();
    }
    None
}

/// `<root>/.100x/<parts...>`.
pub fn project_file(root: &Path, parts: &[&str]) -> PathBuf {
    let mut path = root.join(PROJECT_DIR);
    for part in parts {
        path.push(part);
    }
    path
}

/// A path relative to `root`, written with `/` on every system, as text and logs name files.
pub fn relative(root: &Path, path: &Path) -> String {
    let relative = path.strip_prefix(root).unwrap_or(path);
    relative.to_string_lossy().replace('\\', "/")
}

/// A path relative to `from`, with `..` parts when `to` is outside it, as Node's `path.relative` names it.
pub fn relative_lexical(from: &Path, to: &Path) -> String {
    let from_parts = lexical_parts(from);
    let to_parts = lexical_parts(to);
    let common = from_parts
        .iter()
        .zip(&to_parts)
        .take_while(|(left, right)| left == right)
        .count();
    let mut relative = PathBuf::new();
    for _ in common..from_parts.len() {
        relative.push("..");
    }
    for part in &to_parts[common..] {
        relative.push(part.as_os_str());
    }
    relative.to_string_lossy().replace('\\', "/")
}

fn lexical_parts(path: &Path) -> Vec<std::path::Component<'_>> {
    let mut parts: Vec<_> = Vec::new();
    for component in path.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => match parts.last() {
                Some(std::path::Component::Normal(_)) => {
                    parts.pop();
                }
                Some(std::path::Component::RootDir | std::path::Component::Prefix(_)) => {}
                _ => parts.push(component),
            },
            _ => parts.push(component),
        }
    }
    parts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_relative_home_becomes_absolute() {
        let folder = global_from(Some("rel/x100".into()));
        assert!(folder.is_absolute(), "{}", folder.display());
        assert!(folder.ends_with("rel/x100"), "{}", folder.display());
    }

    #[test]
    fn a_regular_file_named_100x_still_marks_its_folder() {
        let temp = tempfile::tempdir().expect("tempdir");
        let global = temp.path().join("home/.100x");
        std::fs::create_dir_all(&global).expect("global");
        let project = temp.path().join("work/app");
        std::fs::create_dir_all(project.join("src")).expect("src");
        std::fs::write(project.join(".100x"), "not a folder").expect("file");
        assert_eq!(
            find_project_root(&project.join("src"), &global),
            Some(project.clone())
        );
    }

    #[test]
    fn finds_the_nearest_project_and_skips_the_global_folder() {
        let temp = tempfile::tempdir().expect("tempdir");
        let global = temp.path().join("home/.100x");
        std::fs::create_dir_all(&global).expect("global");
        let project = temp.path().join("home/work/app");
        std::fs::create_dir_all(project.join(".100x")).expect("project");
        std::fs::create_dir_all(project.join("src/deep")).expect("deep");
        assert_eq!(
            find_project_root(&project.join("src/deep"), &global),
            Some(project.clone())
        );
        assert_eq!(find_project_root(&temp.path().join("home"), &global), None);
        assert_eq!(relative(&project, &project.join("src/a.rs")), "src/a.rs");
    }

    #[test]
    fn a_path_outside_the_root_is_named_with_parent_parts() {
        assert_eq!(
            relative_lexical(Path::new("/work/app"), Path::new("/work/seed/init.js")),
            "../seed/init.js"
        );
        assert_eq!(
            relative_lexical(Path::new("/work/app/sub"), Path::new("/work/app/a.js")),
            "../a.js"
        );
        assert_eq!(
            relative_lexical(Path::new("/work/app"), Path::new("/work/app/a/b.js")),
            "a/b.js"
        );
        assert_eq!(
            relative_lexical(Path::new("/work/app"), Path::new("/work/app")),
            ""
        );
    }
}
