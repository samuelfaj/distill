// Modified for Distill by Samuel Fajreldines, 2026.
//! The pinned upstream skills and the Distill additions, compiled into the
//! binary, and their extraction to a folder the skill discovery scans.

use std::fs;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

include!(concat!(env!("OUT_DIR"), "/embedded_files.rs"));

/// The upstream release this build embeds.
pub const UPSTREAM_VERSION: &str = "0.1.6";
pub const UPSTREAM_COMMIT: &str = "c14a9a6d9400f3e09e4595332f3e416475c60837";

const REFERENCES: &str = "skills/100x/references/";
const ADDENDUM: &str = "distill/ADDENDUM.md";
const ADDENDUM_UNSLOP: &str = "distill/ADDENDUM-unslop.md";
const APPS: &str = "distill/apps.md";
const AGENTS: &str = "distill/agents/";
const VERSION_FILE: &str = ".distill-x100-version";

/// The bytes of an embedded file by its path, such as `skills/100x/SKILL.md`.
pub fn file(path: &str) -> Option<&'static [u8]> {
    FILES
        .iter()
        .find(|(name, _)| *name == path)
        .map(|(_, bytes)| *bytes)
}

/// The text of an embedded file. Every embedded text file is UTF-8.
pub fn text(path: &str) -> Option<&'static str> {
    file(path).and_then(|bytes| std::str::from_utf8(bytes).ok())
}

/// The reference names `100x ref` lists: the files of the 100x skill's references folder.
pub fn references() -> Vec<String> {
    let mut names: Vec<String> = FILES
        .iter()
        .filter_map(|(name, _)| name.strip_prefix(REFERENCES)?.strip_suffix(".md"))
        .filter(|name| !name.contains('/'))
        .map(str::to_owned)
        .collect();
    names.sort();
    names
}

/// The text `100x ref <name>` prints. `apps` carries the Distill section after the upstream text.
pub fn reference(name: &str) -> Option<String> {
    let body = text(&format!("{REFERENCES}{name}.md"))?;
    if name == "apps" {
        return Some(format!(
            "{}\n{}",
            body.trim_end(),
            text(APPS).unwrap_or_default()
        ));
    }
    Some(body.to_owned())
}

/// Each extracted skill folder: its name, and the embedded prefix it comes from.
pub fn skill_sources() -> Vec<(String, String)> {
    let mut skills: Vec<(String, String)> = FILES
        .iter()
        .filter_map(|(name, _)| {
            let rest = name.strip_prefix("skills/")?;
            let (skill, file) = rest.split_once('/')?;
            (file == "SKILL.md").then(|| (skill.to_owned(), format!("skills/{skill}/")))
        })
        .collect();
    skills.push(("prove-it".to_owned(), "standalone/prove-it/".to_owned()));
    skills.push(("unslop-text".to_owned(), "vendor/unslop-text/".to_owned()));
    skills.sort();
    skills
}

/// A digest of every embedded file, so an extraction knows when it is stale.
pub fn content_hash() -> String {
    let mut hasher = Sha256::new();
    for (name, bytes) in FILES {
        hasher.update(name.as_bytes());
        hasher.update([0]);
        hasher.update(bytes);
        hasher.update([0]);
    }
    hasher
        .finalize()
        .iter()
        .take(8)
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// A skill body as Distill ships it: the upstream `SKILL.md` with the Distill addendum after it.
pub fn skill_markdown(skill: &str, upstream: &str) -> String {
    let addendum = if skill == "unslop-text" {
        ADDENDUM_UNSLOP
    } else {
        ADDENDUM
    };
    format!(
        "{}\n{}",
        upstream.trim_end(),
        text(addendum).unwrap_or_default()
    )
}

/// The body of an embedded skill as a session states it: the Distill
/// `SKILL.md` without its frontmatter.
pub fn skill_body(skill: &str) -> Option<String> {
    let (_, prefix) = skill_sources()
        .into_iter()
        .find(|(name, _)| name == skill)?;
    let markdown = skill_markdown(skill, text(&format!("{prefix}SKILL.md"))?);
    let body = markdown
        .strip_prefix("---\n")
        .and_then(|rest| rest.split_once("\n---\n"))
        .map_or(markdown.as_str(), |(_, body)| body);
    Some(body.trim_start().to_owned())
}

/// The agent definitions Distill ships with 100x, by file name.
pub fn agents() -> Vec<(&'static str, &'static [u8])> {
    FILES
        .iter()
        .filter_map(|(name, bytes)| Some((name.strip_prefix(AGENTS)?, *bytes)))
        .collect()
}

/// Extracts the skills and the agents. Returns the skills folder and the
/// agents folder, which skill and agent discovery scan.
pub fn extract(global: &Path) -> std::io::Result<(PathBuf, PathBuf)> {
    let skills = extract_skills(global)?;
    let agents = global.join("agents");
    fs::create_dir_all(&agents)?;
    for (name, bytes) in self::agents() {
        let target = agents.join(name);
        if fs::read(&target).ok().as_deref() != Some(bytes) {
            fs::write(&target, bytes)?;
        }
    }
    Ok((skills, agents))
}

/// Extracts every skill to `<global>/skills/<name>/` and returns that folder.
/// The folder is managed: it is rewritten whole when the embedded content
/// changes, so a local edit there does not survive an update. A skill of the
/// same name in a user skills folder takes precedence over it.
pub fn extract_skills(global: &Path) -> std::io::Result<PathBuf> {
    let dest = global.join("skills");
    let hash = content_hash();
    if fs::read_to_string(dest.join(VERSION_FILE)).is_ok_and(|text| text.trim() == hash) {
        return Ok(dest);
    }
    fs::create_dir_all(global)?;
    let staging = global.join(format!("skills.{}.tmp", std::process::id()));
    let _ = fs::remove_dir_all(&staging);
    for (skill, prefix) in skill_sources() {
        for (name, bytes) in FILES
            .iter()
            .filter(|(name, _)| name.starts_with(prefix.as_str()))
        {
            let relative = &name[prefix.len()..];
            let target = staging.join(&skill).join(relative);
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            if relative == "SKILL.md" {
                let upstream = std::str::from_utf8(bytes).unwrap_or_default();
                fs::write(&target, skill_markdown(&skill, upstream))?;
            } else {
                fs::write(&target, bytes)?;
            }
        }
    }
    fs::write(staging.join(VERSION_FILE), format!("{hash}\n"))?;
    let _ = fs::remove_dir_all(&dest);
    match fs::rename(&staging, &dest) {
        Ok(()) => Ok(dest),
        // Another process extracted the same content first.
        Err(_)
            if fs::read_to_string(dest.join(VERSION_FILE))
                .is_ok_and(|text| text.trim() == hash) =>
        {
            let _ = fs::remove_dir_all(&staging);
            Ok(dest)
        }
        Err(error) => {
            let _ = fs::remove_dir_all(&staging);
            Err(error)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embeds_every_upstream_skill_and_reference() {
        let names: Vec<String> = skill_sources().into_iter().map(|(name, _)| name).collect();
        for skill in [
            "100x",
            "100x-adhd",
            "100x-bakeoff",
            "100x-continue",
            "100x-grind",
            "100x-judge",
            "100x-mockup",
            "100x-overnight",
            "100x-report",
            "100x-setup",
            "100x-solo",
            "100x-status",
            "100x-wrapup",
            "prove-it",
            "unslop-text",
        ] {
            assert!(
                names.iter().any(|name| name == skill),
                "missing skill {skill}"
            );
        }
        assert!(references().iter().any(|name| name == "properties"));
        assert!(reference("apps").is_some_and(|text| text.contains("## Distill")));
        assert!(file("skills/100x/assets/property-checker.mjs").is_some());
    }

    #[test]
    fn extraction_appends_the_addendum_and_is_idempotent() {
        let temp = tempfile::tempdir().expect("tempdir");
        let dir = extract_skills(temp.path()).expect("extract");
        let body = fs::read_to_string(dir.join("100x/SKILL.md")).expect("skill");
        assert!(body.starts_with("---\nname: 100x\n"));
        assert!(body.contains("## In Distill"));
        let unslop = fs::read_to_string(dir.join("unslop-text/SKILL.md")).expect("unslop");
        assert!(unslop.contains("`100x text`"));
        assert!(dir.join("100x/references/core.md").is_file());
        assert!(dir.join("prove-it/SKILL.md").is_file());
        let body = skill_body("100x").expect("body");
        assert!(
            body.starts_with("# 100x"),
            "frontmatter stripped: {}",
            &body[..40]
        );
        let (_, agents) = extract(temp.path()).expect("extract all");
        assert!(agents.join("x100-judge.md").is_file());
        fs::write(dir.join("100x/extra.txt"), "x").expect("write");
        extract_skills(temp.path()).expect("again");
        assert!(
            dir.join("100x/extra.txt").exists(),
            "an unchanged version is not rewritten"
        );
    }
}
