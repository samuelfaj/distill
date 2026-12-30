//! What a stdio MCP server offers, kept on disk so the server can stay off until something calls it.
//!
//! A catalog speaks for a server only while nothing that could change the answer has changed.
//! The file name covers the command, its arguments, the files they name, the working directory, and which environment variables are configured.
//! The environment the server would run with, inherited variables included, is compared one variable at a time, because a host may pass one that differs in every session, such as a run id.
//! A variable seen to change repeatedly while the answer stayed the same is no longer compared.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use agent_client_protocol as acp;

use crate::servers::McpIcon;

/// A server run as `npx server@latest` changes without anything local changing, so a session asks it again after this long.
const MAX_AGE: Duration = Duration::from_secs(24 * 60 * 60);
/// An expired catalog still knows which environment values do not matter; this is when it is deleted.
const KEEP: Duration = Duration::from_secs(30 * 24 * 60 * 60);
/// Two values can give the same tools by chance, as two accounts with the same rights do, so one harmless change proves little.
const HARMLESS_CHANGES: u32 = 2;

/// A server's answers to the handshake and `tools/list`.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub(crate) struct ServerCatalog {
    pub tools: Vec<rmcp::model::Tool>,
    pub instructions: Option<String>,
    pub icons: Vec<McpIcon>,
    pub has_resources: bool,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct StoredCatalog {
    /// Hash of each environment value the server ran with.
    env: BTreeMap<String, String>,
    /// How often the value of each variable changed without changing the catalog.
    harmless_changes: BTreeMap<String, u32>,
    catalog: ServerCatalog,
}

/// Where the catalog of one way to run a server is kept.
#[derive(Debug, Clone)]
pub(crate) struct CatalogSlot {
    path: PathBuf,
    env: BTreeMap<String, String>,
}

impl CatalogSlot {
    pub(crate) fn new(
        dir: &Path,
        server: &str,
        command: &str,
        args: &[String],
        env: &[acp::EnvVariable],
    ) -> Self {
        let cwd = std::env::current_dir().unwrap_or_default();
        let search = env
            .iter()
            .find(|var| var.name.eq_ignore_ascii_case("PATH"))
            .map(|var| var.value.clone().into())
            .or_else(|| std::env::var_os("PATH"));
        let program =
            which::which_in(command, search, &cwd).unwrap_or_else(|_| PathBuf::from(command));

        let mut parts = vec![
            distill_version::VERSION.to_owned(),
            server.to_owned(),
            cwd.to_string_lossy().into_owned(),
            command.to_owned(),
            file_version(&program),
        ];
        for arg in args {
            parts.push(arg.clone());
            let file = cwd.join(arg);
            if !is_working_data(&file) {
                parts.push(file_version(&file));
            }
        }
        // Keeps `a` as the last argument apart from `a` as the first variable
        parts.push(format!("env {}", env.len()));
        let mut names: Vec<&String> = env.iter().map(|var| &var.name).collect();
        names.sort();
        parts.extend(names.into_iter().cloned());
        let key = short_hash(parts.iter().map(|part| part.as_bytes()));
        let name = crate::servers::sanitize_descriptor_segment(server);
        Self {
            path: dir.join(format!("{name}-{key}.json")),
            env: effective_env(std::env::vars_os(), env),
        }
    }

    /// The catalog, when it still speaks for this server.
    pub(crate) fn load(&self) -> Option<ServerCatalog> {
        let modified = std::fs::metadata(&self.path).ok()?.modified().ok()?;
        if modified.elapsed().ok()? > MAX_AGE {
            return None;
        }
        let stored = self.read()?;
        let harmless = self
            .changed_env(&stored)
            .all(|name| stored.harmless_changes.get(name) >= Some(&HARMLESS_CHANGES));
        harmless.then_some(stored.catalog)
    }

    /// Records what the running server just answered. Best effort: without a file the next session starts the server.
    pub(crate) fn save(&self, catalog: ServerCatalog) {
        let mut harmless_changes = BTreeMap::new();
        if let Some(stored) = self.read()
            && stored.catalog == catalog
        {
            harmless_changes.clone_from(&stored.harmless_changes);
            for name in self.changed_env(&stored) {
                *harmless_changes.entry(name.clone()).or_default() += 1;
            }
        }
        let stored = StoredCatalog {
            env: self.env.clone(),
            harmless_changes,
            catalog,
        };
        if let Err(error) = self.write(&stored) {
            tracing::debug!(path = %self.path.display(), %error, "MCP catalog was not saved");
        }
    }

    /// The server did not start, so its catalog must not hide that from the next session.
    pub(crate) fn forget(&self) {
        let _ = std::fs::remove_file(&self.path);
    }

    fn changed_env<'a>(&'a self, stored: &'a StoredCatalog) -> impl Iterator<Item = &'a String> {
        let names: BTreeSet<&String> = self.env.keys().chain(stored.env.keys()).collect();
        names
            .into_iter()
            .filter(|name| self.env.get(*name) != stored.env.get(*name))
    }

    fn read(&self) -> Option<StoredCatalog> {
        serde_json::from_slice(&std::fs::read(&self.path).ok()?).ok()
    }

    fn write(&self, stored: &StoredCatalog) -> std::io::Result<()> {
        let dir = self
            .path
            .parent()
            .ok_or_else(|| std::io::Error::other("catalog path has no directory"))?;
        distill_config::create_dir_all_owner_only(dir)?;
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        file.write_all(&serde_json::to_vec(stored)?)?;
        file.persist(&self.path).map_err(|error| error.error)?;
        for entry in std::fs::read_dir(dir)?.flatten() {
            let old = entry
                .metadata()
                .and_then(|metadata| metadata.modified())
                .is_ok_and(|at| at.elapsed().is_ok_and(|age| age > KEEP));
            if old {
                let _ = std::fs::remove_file(entry.path());
            }
        }
        Ok(())
    }
}

/// Hash of each variable the server process gets: what it inherits, with the configured ones on top.
fn effective_env(
    inherited: impl Iterator<Item = (std::ffi::OsString, std::ffi::OsString)>,
    configured: &[acp::EnvVariable],
) -> BTreeMap<String, String> {
    inherited
        .map(|(name, value)| {
            let hash = short_hash([value.as_encoded_bytes()]);
            (name.to_string_lossy().into_owned(), hash)
        })
        .chain(
            configured
                .iter()
                .map(|var| (var.name.clone(), short_hash([var.value.as_bytes()]))),
        )
        .collect()
}

/// A database or a log changes with every use of the server and says nothing about its tools.
fn is_working_data(file: &Path) -> bool {
    let extension = file.extension().and_then(|extension| extension.to_str());
    matches!(
        extension,
        Some("db" | "sqlite" | "sqlite3" | "duckdb" | "jsonl" | "log")
    )
}

/// Changes when the file does. Empty for anything else, such as an argument that names no file.
fn file_version(path: &Path) -> String {
    std::fs::metadata(path)
        .ok()
        .filter(|metadata| metadata.is_file())
        .map(|metadata| format!("{}:{:?}", metadata.len(), metadata.modified().ok()))
        .unwrap_or_default()
}

/// Each part is hashed with its length, so moving a byte from one part to the next changes the result.
fn short_hash<'a>(parts: impl IntoIterator<Item = &'a [u8]>) -> String {
    let mut hasher = blake3::Hasher::new();
    for part in parts {
        hasher.update(&(part.len() as u64).to_le_bytes());
        hasher.update(part);
    }
    hasher.finalize().to_hex().chars().take(16).collect()
}

#[cfg(test)]
#[path = "catalog_tests.rs"]
mod tests;
