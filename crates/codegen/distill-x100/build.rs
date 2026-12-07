// Modified for Distill by Samuel Fajreldines, 2026.
//! Embeds the pinned upstream skills and the Distill additions as a static
//! table of `(relative path, bytes)`.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

const ROOTS: &[&str] = &[
    "upstream/evals",
    "upstream/skills",
    "upstream/standalone",
    "upstream/vendor",
    "distill",
];

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = entries.flatten().map(|entry| entry.path()).collect();
    entries.sort();
    for path in entries {
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("");
        if name.starts_with('.') {
            continue;
        }
        if path.is_dir() {
            walk(&path, out);
        } else {
            out.push(path);
        }
    }
}

fn main() {
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    for root in ROOTS {
        println!("cargo:rerun-if-changed={root}");
        walk(&manifest.join(root), &mut files);
    }
    let out = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR")).join("embedded_files.rs");
    let mut code = String::from("pub static FILES: &[(&str, &[u8])] = &[\n");
    for file in files {
        let relative = file
            .strip_prefix(&manifest)
            .expect("under the manifest dir");
        let key = relative.to_string_lossy().replace('\\', "/");
        let key = key.strip_prefix("upstream/").unwrap_or(&key).to_owned();
        code.push_str(&format!(
            "    ({key:?}, include_bytes!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/\", {path:?}))),\n",
            path = relative.to_string_lossy().replace('\\', "/"),
        ));
    }
    code.push_str("];\n");
    let mut handle = fs::File::create(out).expect("create embedded_files.rs");
    handle
        .write_all(code.as_bytes())
        .expect("write embedded_files.rs");
}
