// Modified for Distill by Samuel Fajreldines, 2026.
//! Runs that began and have not finished (upstream `lib/in-progress.mjs`).
//!
//! A run joins the report from its first logged decision, under the id `100x finish` will use, so a
//! run that never finishes is still listed. The registry is `runs.jsonl` in the global folder.

use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

use serde_json::{Value, json};

use crate::Fail;
use crate::project::started_at;
use crate::runlog::runfile::modern;

/// No decision and no file touched for this long: the run most likely stopped.
pub const IDLE_MINUTES: u64 = 90;

fn registry_file(global: &Path) -> std::path::PathBuf {
    global.join("runs.jsonl")
}

fn sha1(data: &[u8]) -> [u8; 20] {
    let mut state: [u32; 5] = [
        0x6745_2301,
        0xefcd_ab89,
        0x98ba_dcfe,
        0x1032_5476,
        0xc3d2_e1f0,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut message = data.to_vec();
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in message.chunks(64) {
        let mut words = [0u32; 80];
        for (index, word) in words.iter_mut().take(16).enumerate() {
            let at = index * 4;
            *word = u32::from_be_bytes([chunk[at], chunk[at + 1], chunk[at + 2], chunk[at + 3]]);
        }
        for index in 16..80 {
            words[index] =
                (words[index - 3] ^ words[index - 8] ^ words[index - 14] ^ words[index - 16])
                    .rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) =
            (state[0], state[1], state[2], state[3], state[4]);
        for (index, word) in words.iter().enumerate() {
            let (f, k) = match index {
                0..=19 => ((b & c) | ((!b) & d), 0x5a82_7999),
                20..=39 => (b ^ c ^ d, 0x6ed9_eba1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8f1b_bcdc),
                _ => (b ^ c ^ d, 0xca62_c1d6),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(*word);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
        state[4] = state[4].wrapping_add(e);
    }

    let mut out = [0u8; 20];
    for (index, word) in state.iter().enumerate() {
        out[index * 4..index * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

/// The id a finished row will use: the first ten hex digits of the SHA-1 of the folder and start time.
fn run_id(root: &Path, started_at: &str) -> String {
    let digest = sha1(format!("{}\n{started_at}", root.to_string_lossy()).as_bytes());
    digest
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>()[..10]
        .to_owned()
}

fn read_registry(global: &Path) -> Result<Vec<Value>, Fail> {
    let file = registry_file(global);
    let text = match fs::read_to_string(&file) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    let mut rows: Vec<Value> = Vec::new();
    for line in text.split('\n') {
        if line.trim().is_empty() {
            continue;
        }
        let Ok(row) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let Some(id) = row.get("id").and_then(Value::as_str) else {
            continue;
        };
        let id = id.to_owned();
        if row.get("removed") == Some(&Value::Bool(true)) {
            rows.retain(|seen| seen.get("id").and_then(Value::as_str) != Some(id.as_str()));
        } else {
            match rows
                .iter()
                .position(|seen| seen.get("id").and_then(Value::as_str) == Some(id.as_str()))
            {
                Some(at) => rows[at] = modern(&row),
                None => rows.push(modern(&row)),
            }
        }
    }
    Ok(rows)
}

fn append_registry(global: &Path, row: &Value) -> Result<(), Fail> {
    fs::create_dir_all(global)?;
    let mut file = fs::OpenOptions::new()
        .create(true)
        .read(true)
        .append(true)
        .open(registry_file(global))?;
    let size = file.metadata()?.len();
    let open = if size > 0 {
        file.seek(SeekFrom::Start(size - 1))?;
        let mut last = [0u8; 1];
        file.read_exact(&mut last)?;
        last[0] != b'\n'
    } else {
        false
    };
    let line = serde_json::to_string(row).map_err(|error| Fail::new(error.to_string()))?;
    writeln!(file, "{}{line}", if open { "\n" } else { "" })?;
    Ok(())
}

/// Puts the run on the report if it is not there yet. An earlier start in the same folder stays as its own row.
pub fn track(root: &Path, global: &Path) -> Result<bool, Fail> {
    let Some(at) = started_at(root) else {
        return Ok(false);
    };
    let id = run_id(root, &at);
    let rows = read_registry(global)?;
    if rows
        .iter()
        .any(|row| row.get("id").and_then(Value::as_str) == Some(id.as_str()))
    {
        return Ok(false);
    }
    append_registry(
        global,
        &json!({
            "id": id,
            "started": true,
            "path": root.to_string_lossy(),
            "startedAt": at,
        }),
    )?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha1_matches_the_known_vectors() {
        assert_eq!(
            sha1(b"abc")
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>(),
            "a9993e364706816aba3e25717850c26c9cd0d89d"
        );
        assert_eq!(
            sha1(b"")
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>(),
            "da39a3ee5e6b4b0d3255bfef95601890afd80709"
        );
    }

    #[test]
    fn a_run_is_tracked_once_and_a_start_row_gives_its_start_time() {
        let temp = tempfile::tempdir().expect("tempdir");
        let project = temp.path().join("project");
        std::fs::create_dir_all(project.join(".100x")).expect("project");
        let global = temp.path().join("global");
        std::fs::write(
            project.join(".100x/decisions.tsv"),
            "ts\tphase\tdecision\twhy\tevidence\tresult\n2026-01-01T00:00:00Z\tstart\tRun a began.\twhy\ta\tok\n",
        )
        .expect("log");
        assert!(track(&project, &global).expect("track"));
        assert!(!track(&project, &global).expect("track"));
        let rows = read_registry(&global).expect("registry");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].get("started"), Some(&Value::Bool(true)));
        assert_eq!(
            rows[0].get("startedAt").and_then(Value::as_str),
            Some("2026-01-01T00:00:00Z")
        );
        assert_eq!(
            rows[0].get("id").and_then(Value::as_str).map(str::len),
            Some(10)
        );
    }

    #[test]
    fn the_global_folder_is_x100_home_and_keeps_the_same_file() {
        let temp = tempfile::tempdir().expect("tempdir");
        let project = temp.path().join("project");
        std::fs::create_dir_all(project.join(".100x")).expect("project");
        std::fs::write(
            project.join(".100x/decisions.tsv"),
            "ts\tphase\tdecision\twhy\tevidence\tresult\n2026-01-01T00:00:00Z\tstart\tRun a began.\twhy\ta\tok\n",
        )
        .expect("log");
        let global = temp.path().join("global");
        track(&project, &global).expect("track");
        assert!(global.join("runs.jsonl").exists());
    }
}
