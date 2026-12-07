// Modified for Distill by Samuel Fajreldines, 2026.
//! The local server behind `100x morning --serve` (upstream `lib/morning-server.mjs`).

use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use chrono::{SecondsFormat, Utc};
use regex::Regex;
use serde_json::{Map, Value, json};

use crate::Fail;
use crate::proc::{ShellOptions, kill_tree, open_log, process_alive, process_command, spawn_shell};
use crate::runlog::in_progress::in_progress;

use super::page::{GalleryOptions, THEME, esc, render_gallery, startable_address, window_words};
use super::registry::{count_left_out, read_registry, select};
use super::run_dir::run_dir;

const TYPES: [(&str, &str); 14] = [
    (".png", "image/png"),
    (".jpg", "image/jpeg"),
    (".jpeg", "image/jpeg"),
    (".webp", "image/webp"),
    (".gif", "image/gif"),
    (".svg", "image/svg+xml"),
    (".html", "text/html; charset=utf-8"),
    (".md", "text/plain; charset=utf-8"),
    (".txt", "text/plain; charset=utf-8"),
    (".tsv", "text/plain; charset=utf-8"),
    (".log", "text/plain; charset=utf-8"),
    (".json", "application/json"),
    (".css", "text/css"),
    (".js", "text/javascript"),
];

fn content_type(path: &Path) -> &'static str {
    let extension = path
        .extension()
        .map(|extension| format!(".{}", extension.to_string_lossy().to_ascii_lowercase()))
        .unwrap_or_default();
    TYPES
        .iter()
        .find(|(key, _)| *key == extension)
        .map(|(_, kind)| *kind)
        .unwrap_or("application/octet-stream")
}

fn sleep(ms: u64) {
    thread::sleep(Duration::from_millis(ms));
}

fn connects(port: u16, host: &str) -> bool {
    let address = format!("{host}:{port}");
    let Ok(mut addresses) = std::net::ToSocketAddrs::to_socket_addrs(&address) else {
        return false;
    };
    addresses
        .any(|address| TcpStream::connect_timeout(&address, Duration::from_millis(500)).is_ok())
}

/// Whether something answers at this port on this machine.
pub fn listening(port: u16) -> bool {
    connects(port, "127.0.0.1") || connects(port, "[::1]")
}

/// A free TCP port on 127.0.0.1.
pub fn free_port() -> std::io::Result<u16> {
    Ok(TcpListener::bind("127.0.0.1:0")?.local_addr()?.port())
}

pub fn info_file(global: &Path) -> PathBuf {
    global.join("morning/server.json")
}

/// A pid in server.json can outlive the server and be handed to some other program.
/// Signal it only when its command line says it is this gallery server. The
/// standalone binary runs as `x100.exe`, so it counts too.
fn is_gallery_command(command: &str) -> bool {
    static SERVER_COMMAND: OnceLock<Regex> = OnceLock::new();
    SERVER_COMMAND
        .get_or_init(|| {
            Regex::new(r#"(?:^|[\s/\\])(?:100x(?:\.mjs)?|x100(?:\.exe)?)"?\s+morning\s.*--serve"#)
                .expect("valid server command")
        })
        .is_match(command)
}

fn is_gallery_server(pid: u32) -> bool {
    process_command(pid).is_some_and(|command| is_gallery_command(&command))
}

/// The running server's record, or `None` when nothing is answering.
pub fn read_info(global: &Path) -> Option<Value> {
    let text = fs::read_to_string(info_file(global)).ok()?;
    let info: Value = serde_json::from_str(&text).ok()?;
    let pid = info.get("pid").and_then(Value::as_u64)? as u32;
    (process_alive(pid) && is_gallery_server(pid)).then_some(info)
}

/// Ends the server and, with it, the prototypes it started.
#[allow(
    clippy::disallowed_methods,
    reason = "the gallery server's child processes are ended with it"
)]
pub fn stop_server(global: &Path, info: &Value) -> Result<(), Fail> {
    let pid = info.get("pid").and_then(Value::as_u64).unwrap_or(0) as u32;
    if cfg!(windows) {
        kill_tree(pid);
    } else {
        let _ = std::process::Command::new("kill")
            .args(["-TERM", &pid.to_string()])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
    let _ = fs::remove_file(info_file(global));
    for _ in 0..30 {
        if !process_alive(pid) {
            break;
        }
        sleep(100);
    }
    Ok(())
}

/// A server keeps the code it started with, so one started from other files serves
/// the old page.
pub fn staleness(info: &Value) -> Option<Value> {
    let build = info.get("build").and_then(Value::as_str).unwrap_or("");
    if build == super::build_stamp() {
        return None;
    }
    let running = info
        .get("url")
        .and_then(Value::as_str)
        .and_then(http_get_json)
        .map(|status| {
            status
                .as_object()
                .map(|map| {
                    map.values()
                        .filter(|held| held.get("running").and_then(Value::as_bool) == Some(true))
                        .count()
                })
                .unwrap_or(0)
        })
        .unwrap_or(0);
    Some(json!({ "running": running }))
}

fn http_get_json(url: &str) -> Option<Value> {
    let (host, port, path) = url_parts(url)?;
    let mut stream = TcpStream::connect_timeout(
        &format!("{host}:{port}").to_socket_addrs().ok()?.next()?,
        Duration::from_millis(1500),
    )
    .ok()?;
    stream
        .set_read_timeout(Some(Duration::from_millis(1500)))
        .ok()?;
    write!(
        stream,
        "GET {path}api/status HTTP/1.1\r\nHost: {host}:{port}\r\nConnection: close\r\n\r\n"
    )
    .ok()?;
    let mut response = String::new();
    stream.read_to_string(&mut response).ok()?;
    let body = response.split("\r\n\r\n").nth(1)?;
    serde_json::from_str(body).ok()
}

/// Splits an authority into its host and optional port. Bracketed IPv6 such
/// as `[::1]:3000` keeps its brackets, so the colon inside it is not a port.
fn split_authority(authority: &str) -> (&str, Option<&str>) {
    if let Some(rest) = authority.strip_prefix('[')
        && let Some(end) = rest.find(']')
    {
        return (&authority[..end + 2], rest[end + 1..].strip_prefix(':'));
    }
    match authority.rsplit_once(':') {
        Some((host, port)) if !host.is_empty() && port.chars().all(|c| c.is_ascii_digit()) => {
            (host, Some(port))
        }
        _ => (authority, None),
    }
}

fn url_parts(url: &str) -> Option<(String, u16, String)> {
    let rest = url.strip_prefix("http://")?;
    let (authority, path) = match rest.find(['/', '?', '#']) {
        Some(at) => (&rest[..at], &rest[at..]),
        None => (rest, "/"),
    };
    let (host, port) = split_authority(authority);
    Some((
        host.to_owned(),
        port.and_then(|port| port.parse().ok()).unwrap_or(80),
        path.to_owned(),
    ))
}

// `ToSocketAddrs` is a trait on strings; keep the import local to the helpers above.
use std::net::ToSocketAddrs;

fn url_port(url: &str) -> Option<u16> {
    let rest = url.split_once("://").map(|(_, rest)| rest)?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let (_, port) = split_authority(authority);
    let fallback = if url.starts_with("https:") { 443 } else { 80 };
    // `Number('0') || 80` upstream: a zero port means the scheme default.
    Some(
        port.and_then(|port| port.parse::<u16>().ok())
            .filter(|port| *port != 0)
            .unwrap_or(fallback),
    )
}

fn set_url_port(url: &str, port: u16) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return format!("http://localhost:{port}/");
    };
    let (authority, tail) = match rest.find(['/', '?', '#']) {
        Some(at) => (&rest[..at], &rest[at..]),
        None => (rest, ""),
    };
    let (host, _) = split_authority(authority);
    let path = if tail.is_empty() {
        "/".to_owned()
    } else if tail.starts_with('/') {
        tail.to_owned()
    } else {
        format!("/{tail}")
    };
    format!("{scheme}://{host}:{port}{path}")
}

struct Held {
    child: Child,
    url: Option<String>,
    port: Option<u16>,
}

impl Held {
    fn running(&mut self) -> bool {
        self.child.try_wait().ok().flatten().is_none()
    }
}

/// A reserved id holds its place while its command starts, so two requests for the
/// same run cannot both spawn a child. A `Starting` slot keeps the url the second
/// request answers with.
enum Slot {
    Starting {
        url: Option<String>,
        port: Option<u16>,
    },
    Held(Held),
}

/// `{ ok: true, url }` as upstream sends it: a run with no address leaves the
/// key out, because `JSON.stringify` drops `undefined`.
fn start_reply(url: &Option<String>) -> Value {
    let mut result = Map::new();
    result.insert("ok".to_owned(), Value::Bool(true));
    if let Some(url) = url {
        result.insert("url".to_owned(), Value::String(url.clone()));
    }
    Value::Object(result)
}

/// One `status()` entry; the url key is left out when the run has no address.
fn status_entry(url: Option<String>) -> Value {
    let mut entry = Map::new();
    entry.insert("running".to_owned(), Value::Bool(true));
    if let Some(url) = url {
        entry.insert("url".to_owned(), Value::String(url));
    }
    Value::Object(entry)
}

pub struct Controller {
    children: Mutex<HashMap<String, Slot>>,
    /// Set by `stop_all`, before it stops what it finds, so a run that is still
    /// starting cannot spawn a child after the sweep has passed its id.
    closing: AtomicBool,
}

/// The run this page started on `port`, if any, while dropping the ones whose process
/// has exited: upstream deletes a child when it exits, and a stale pid must not be
/// signalled later.
fn holder_for_port(children: &mut HashMap<String, Slot>, id: &str, port: u16) -> Option<String> {
    let mut holder = None;
    let mut exited = Vec::new();
    for (other, slot) in children.iter_mut() {
        match slot {
            Slot::Starting {
                port: starting_port,
                ..
            } => {
                if holder.is_none() && other.as_str() != id && *starting_port == Some(port) {
                    holder = Some(other.clone());
                }
            }
            Slot::Held(held) => {
                if !held.running() {
                    exited.push(other.clone());
                } else if holder.is_none() && other.as_str() != id && held.port == Some(port) {
                    holder = Some(other.clone());
                }
            }
        }
    }
    for other in exited {
        children.remove(&other);
    }
    holder
}

/// Ends and reaps a child a new start is replacing, so it is not left running.
fn end_replaced(slot: Option<Slot>) {
    if let Some(Slot::Held(mut old)) = slot
        && old.running()
    {
        let pid = old.child.id();
        if !kill_tree(pid) {
            let _ = old.child.kill();
        }
        reap(&mut old.child);
    }
}

fn fail_result(status: i64, error: &str) -> Value {
    let mut out = Map::new();
    out.insert("ok".to_owned(), Value::Bool(false));
    out.insert("status".to_owned(), json!(status));
    out.insert("error".to_owned(), Value::String(error.to_owned()));
    Value::Object(out)
}

impl Default for Controller {
    fn default() -> Self {
        Self::new()
    }
}

impl Controller {
    pub fn new() -> Self {
        Self {
            children: Mutex::new(HashMap::new()),
            closing: AtomicBool::new(false),
        }
    }

    fn registry(global: &Path) -> Vec<Value> {
        read_registry(global)
    }

    /// Starts a run's own command, waits for its address, and remembers the child.
    #[allow(
        clippy::disallowed_methods,
        reason = "the prototype is a long-lived child the server starts, tracks and stops"
    )]
    pub fn run(&self, global: &Path, id: &str) -> Value {
        let entries = Self::registry(global);
        let Some(entry) = entries
            .iter()
            .find(|entry| entry.get("id").and_then(Value::as_str) == Some(id))
        else {
            return fail_result(404, "unknown run");
        };
        let path = entry.get("path").and_then(Value::as_str).unwrap_or("");
        if !Path::new(path).exists() {
            return fail_result(410, &format!("the project folder is gone, {path}"));
        }
        {
            let mut children = self.children.lock().expect("children");
            let mut stale = false;
            match children.get_mut(id) {
                Some(Slot::Starting { url, .. }) => {
                    return start_reply(url);
                }
                Some(Slot::Held(existing)) => {
                    if existing.running() {
                        return start_reply(&existing.url);
                    }
                    stale = true;
                }
                None => {}
            }
            if stale {
                children.remove(id);
            }
        }
        let url_text = entry
            .get("url")
            .and_then(Value::as_str)
            .filter(|url| !url.is_empty());
        if let Some(url) = url_text
            && !startable_address(url)
        {
            return fail_result(
                422,
                "its address is not a server on this machine, so the page cannot start it",
            );
        }
        let run_cmd = entry.get("runCmd").and_then(Value::as_str).unwrap_or("");
        let mut url = url_text.map(str::to_owned);
        let mut command = run_cmd.to_owned();
        let mut port = url_text.and_then(url_port);
        if let Some(port_flag) = entry
            .get("portFlag")
            .and_then(Value::as_str)
            .filter(|flag| !flag.is_empty())
        {
            let Ok(free) = free_port() else {
                return fail_result(500, "no free port");
            };
            port = Some(free);
            command = format!(
                "{run_cmd} {}",
                port_flag.replacen("{port}", &free.to_string(), 1)
            );
            url = Some(match url_text {
                Some(original) => set_url_port(original, free),
                None => format!("http://localhost:{free}/"),
            });
        } else if let Some(existing_port) = port
            && listening(existing_port)
        {
            let holder = {
                let mut children = self.children.lock().expect("children");
                holder_for_port(&mut children, id, existing_port)
            };
            let holder_title = holder.and_then(|holder| {
                entries
                    .iter()
                    .find(|candidate| {
                        candidate.get("id").and_then(Value::as_str) == Some(holder.as_str())
                    })
                    .and_then(|candidate| candidate.get("title"))
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            });
            let title = entry.get("title").and_then(Value::as_str).unwrap_or("");
            let address = url.clone().unwrap_or_default();
            return match holder_title {
                Some(holder_title) => fail_result(
                    409,
                    &format!(
                        "{holder_title}, which this page started, is already running at {address}. Stop it to run {title}."
                    ),
                ),
                None => {
                    let mut result = fail_result(
                        409,
                        &format!(
                            "Something is already running at {address}, so this page did not start {title}. Open it only if that is {title}."
                        ),
                    );
                    if let Some(object) = result.as_object_mut() {
                        object.insert("openAnyway".to_owned(), Value::String(address));
                    }
                    result
                }
            };
        }
        let log_file = Path::new(path).join(".100x/dev.log");
        let log = (run_dir(entry) == log_file.parent().unwrap_or(Path::new("")))
            .then(|| format!("file/{id}/dev.log"));
        if let Some(parent) = log_file.parent()
            && fs::create_dir_all(parent).is_err()
        {
            return fail_result(500, &format!("could not make {}", parent.display()));
        }
        let Ok(log_handle) = open_log(&log_file) else {
            return fail_result(500, &format!("could not open {}", log_file.display()));
        };
        let stdout = match log_handle.try_clone() {
            Ok(handle) => handle,
            Err(error) => return fail_result(500, &error.to_string()),
        };
        let mut env = vec![
            ("BROWSER".to_owned(), "none".to_owned()),
            ("NO_COLOR".to_owned(), "1".to_owned()),
        ];
        if let Some(port) = port {
            env.push(("PORT".to_owned(), port.to_string()));
        }
        let url_text = url.clone();
        {
            let mut children = self.children.lock().expect("children");
            if self.closing.load(Ordering::SeqCst) {
                return fail_result(503, "the page is stopping");
            }
            match children.get_mut(id) {
                Some(Slot::Starting { url, .. }) => {
                    return start_reply(url);
                }
                Some(Slot::Held(existing)) => {
                    if existing.running() {
                        return start_reply(&existing.url);
                    }
                }
                None => {}
            }
            children.insert(
                id.to_owned(),
                Slot::Starting {
                    url: url_text,
                    port,
                },
            );
        }
        let spawned = spawn_shell(
            &command,
            ShellOptions {
                cwd: Some(PathBuf::from(path)),
                env,
                detached: true,
                stdin: Some(std::process::Stdio::null()),
                stdout: Some(std::process::Stdio::from(stdout)),
                stderr: Some(std::process::Stdio::from(log_handle)),
                require_sh: false,
            },
        );
        let child = match spawned {
            Ok(child) => child,
            Err(error) => {
                self.children.lock().expect("children").remove(id);
                return fail_result(500, &error.message);
            }
        };
        let spawned_pid = child.id();
        let kept = self.hold(
            id,
            Held {
                child,
                url: url.clone(),
                port,
            },
        );
        if !kept {
            return fail_result(503, "the page is stopping");
        }
        let deadline = std::time::Instant::now() + Duration::from_secs(45);
        while std::time::Instant::now() < deadline {
            let exited = {
                let mut children = self.children.lock().expect("children");
                match children.get_mut(id) {
                    Some(Slot::Held(held)) if held.child.id() == spawned_pid => {
                        match held.child.try_wait() {
                            // A child killed by a signal has no code; upstream keeps
                            // waiting for it, because `exitCode` stays null.
                            Ok(Some(status)) => status.code(),
                            _ => None,
                        }
                    }
                    _ => None,
                }
            };
            if let Some(code) = exited {
                {
                    let mut children = self.children.lock().expect("children");
                    if matches!(children.get(id), Some(Slot::Held(held)) if held.child.id() == spawned_pid)
                    {
                        children.remove(id);
                    }
                }
                let mut result = fail_result(
                    500,
                    &format!(
                        "the run command exited with code {code}. See {}",
                        log_file.display()
                    ),
                );
                if let (Some(object), Some(log)) = (result.as_object_mut(), log.as_ref()) {
                    object.insert("log".to_owned(), Value::String(log.clone()));
                }
                return result;
            }
            if port.is_none() || listening(port.unwrap_or(0)) {
                return start_reply(&url);
            }
            sleep(250);
        }
        let mut result = fail_result(
            504,
            &format!(
                "nothing listened on port {} within 45 seconds. See {}",
                port.unwrap_or(0),
                log_file.display()
            ),
        );
        if let (Some(object), Some(log)) = (result.as_object_mut(), log.as_ref()) {
            object.insert("log".to_owned(), Value::String(log.clone()));
        }
        result
    }

    /// Remembers a child, or ends it when `stop_all` began while it was spawning.
    /// Returns whether the child was kept.
    fn hold(&self, id: &str, held: Held) -> bool {
        let replaced = self
            .children
            .lock()
            .expect("children")
            .insert(id.to_owned(), Slot::Held(held));
        end_replaced(replaced);
        if !self.closing.load(Ordering::SeqCst) {
            return true;
        }
        let stopping = self.children.lock().expect("children").remove(id);
        end_replaced(stopping);
        false
    }

    pub fn stop(&self, id: &str) -> bool {
        let held = {
            let mut children = self.children.lock().expect("children");
            if matches!(children.get(id), Some(Slot::Held(_))) {
                children.remove(id)
            } else {
                None
            }
        };
        let Some(Slot::Held(mut held)) = held else {
            return false;
        };
        if !held.running() {
            return false;
        }
        let pid = held.child.id();
        if !kill_tree(pid) {
            let _ = held.child.kill();
        }
        reap(&mut held.child);
        true
    }

    pub fn stop_all(&self) {
        self.closing.store(true, Ordering::SeqCst);
        // A run that was between its `Starting` insert and its `Held` insert
        // when this sweep passed has spawned its child after the sweep. It ends
        // that child once it sees `closing`, so wait for the slot to resolve and
        // sweep again; a slot stuck for a minute is not worth a hung shutdown.
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let (ids, starting) = {
                let children = self.children.lock().expect("children");
                (
                    children.keys().cloned().collect::<Vec<_>>(),
                    children
                        .values()
                        .any(|slot| matches!(slot, Slot::Starting { .. })),
                )
            };
            for id in ids {
                self.stop(&id);
            }
            if !starting || Instant::now() >= deadline {
                return;
            }
            sleep(10);
        }
    }

    pub fn status(&self) -> Value {
        let mut children = self.children.lock().expect("children");
        let ids: Vec<String> = children.keys().cloned().collect();
        let mut out = Map::new();
        for id in ids {
            let exited = match children.get_mut(&id) {
                Some(Slot::Held(held)) => !held.running(),
                Some(Slot::Starting { .. }) => false,
                None => true,
            };
            if exited {
                children.remove(&id);
                continue;
            }
            let url = match children.get(&id) {
                Some(Slot::Held(held)) => held.url.clone(),
                Some(Slot::Starting { url, .. }) => url.clone(),
                None => continue,
            };
            out.insert(id, status_entry(url));
        }
        Value::Object(out)
    }
}

/// Waits for a stopped child so it is not left a zombie, and kills it if it
/// ignored the signal.
fn reap(child: &mut Child) {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return,
            Ok(None) if Instant::now() < deadline => sleep(50),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return;
            }
        }
    }
}

/// What an old link says. Every restart makes a new address.
const EXPIRED_TAIL: &str = r##"
body{margin:0;background:var(--bg);color:var(--ink);font:16px/1.5 ui-sans-serif,system-ui,-apple-system,"Segoe UI",sans-serif}
main{max-width:40rem;margin:0 auto;padding:48px 24px}
h1{font:700 2rem/1.1 ui-serif,Georgia,serif;margin:0 0 12px}
code{font:.875rem/1.4 ui-monospace,SFMono-Regular,Menlo,monospace;background:var(--panel);border:1px solid var(--line);border-radius:0;padding:2px 8px}
"##;

fn expired() -> String {
    format!(
        "<!doctype html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n<title>This link has expired</title>\n<style>{THEME}{EXPIRED_TAIL}</style>\n</head>\n<body><main><h1>This link has expired.</h1><p>Call <code>100x-report</code> and you get a new one.</p></main></body>\n</html>\n"
    )
}

fn send(stream: &mut TcpStream, code: u16, body: &[u8], content_type: &str) {
    let head = format!(
        "HTTP/1.1 {code} {}\r\nContent-Type: {content_type}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        if code == 200 { "OK" } else { "ERROR" },
        body.len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body);
    let _ = stream.flush();
}

/// Decodes `%XX` on the bytes themselves, so a multi-byte character is never
/// sliced in the middle. A broken escape is `None`, as `decodeURIComponent`
/// throws on one.
fn percent_decode(bytes: &[u8]) -> Option<Vec<u8>> {
    fn digit(byte: u8) -> Option<u8> {
        match byte {
            b'0'..=b'9' => Some(byte - b'0'),
            b'a'..=b'f' => Some(byte - b'a' + 10),
            b'A'..=b'F' => Some(byte - b'A' + 10),
            _ => None,
        }
    }
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let (Some(high), Some(low)) = (
                bytes.get(index + 1).copied().and_then(digit),
                bytes.get(index + 2).copied().and_then(digit),
            ) else {
                return None;
            };
            out.push(high * 16 + low);
            index += 3;
            continue;
        }
        out.push(bytes[index]);
        index += 1;
    }
    Some(out)
}

/// Node's http server accepts at most 16 KB of request head and times a
/// request out; one thread reads one connection, so both limits stay here.
const MAX_HEAD_BYTES: u64 = 16 * 1024;
const REQUEST_DEADLINE: Duration = Duration::from_secs(10);
/// One thread per connection, so a client that opens many and never finishes a
/// head must not use up the process.
const MAX_CONNECTIONS: usize = 64;

enum ReadError {
    Closed,
    TimedOut,
    TooLarge,
    NotUtf8,
}

struct Request {
    method: String,
    target: String,
    host: String,
    origin: String,
    header_token: bool,
}

fn read_head_line(
    stream: &TcpStream,
    reader: &mut std::io::BufReader<std::io::Take<TcpStream>>,
    deadline: Instant,
    line: &mut String,
) -> Result<(), ReadError> {
    // The read timeout is per read syscall, so recompute the time left before
    // every fill: a client that drips a byte at a time still meets the deadline.
    let mut bytes = Vec::new();
    loop {
        let left = deadline
            .checked_duration_since(Instant::now())
            .filter(|left| !left.is_zero())
            .ok_or(ReadError::TimedOut)?;
        stream
            .set_read_timeout(Some(left))
            .map_err(|_| ReadError::TimedOut)?;
        let buf = match reader.fill_buf() {
            Ok(buf) => buf,
            Err(error) => {
                return Err(match error.kind() {
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut => {
                        ReadError::TimedOut
                    }
                    _ => ReadError::Closed,
                });
            }
        };
        if buf.is_empty() {
            return Err(if reader.get_ref().limit() == 0 || !bytes.is_empty() {
                ReadError::TooLarge
            } else {
                ReadError::Closed
            });
        }
        let newline = buf.iter().position(|byte| *byte == b'\n');
        let take = newline.map_or(buf.len(), |at| at + 1);
        bytes.extend_from_slice(&buf[..take]);
        reader.consume(take);
        if newline.is_some() {
            break;
        }
    }
    let text = std::str::from_utf8(&bytes).map_err(|_| ReadError::NotUtf8)?;
    line.clear();
    line.push_str(text);
    Ok(())
}

fn read_request(stream: &mut TcpStream) -> Result<Request, ReadError> {
    let deadline = Instant::now() + REQUEST_DEADLINE;
    let mut reader = std::io::BufReader::new(
        stream
            .try_clone()
            .map_err(|_| ReadError::Closed)?
            .take(MAX_HEAD_BYTES),
    );
    let mut line = String::new();
    read_head_line(stream, &mut reader, deadline, &mut line)?;
    let mut parts = line.split_whitespace();
    let method = parts.next().ok_or(ReadError::Closed)?.to_owned();
    let target = parts.next().ok_or(ReadError::Closed)?.to_owned();
    let mut host = String::new();
    let mut origin = String::new();
    let mut header_token = false;
    loop {
        read_head_line(stream, &mut reader, deadline, &mut line)?;
        let header = line.trim_end();
        if header.is_empty() {
            break;
        }
        if let Some((name, value)) = header.split_once(':') {
            let name = name.trim().to_ascii_lowercase();
            let value = value.trim();
            if name == "host" {
                host = value.to_owned();
            }
            if name == "origin" {
                origin = value.to_owned();
            }
            if name == "x-100x" && value == "1" {
                header_token = true;
            }
        }
    }
    Ok(Request {
        method,
        target,
        host,
        origin,
        header_token,
    })
}

fn gallery_file(global: &Path) -> PathBuf {
    global.join("morning/index.html")
}

fn host_ok(host: &str) -> bool {
    static HOST: OnceLock<Regex> = OnceLock::new();
    HOST.get_or_init(|| {
        Regex::new(r"^(127\.0\.0\.1|localhost|\[::1\])(:\d+)?$").expect("valid host")
    })
    .is_match(host)
}

/// A command may only be started by a page on this machine: a page on another
/// site sends its own origin, which is not one of these. Requests without an
/// Origin (curl and other non-browser clients) still need the `X-100x` header.
fn origin_ok(origin: &str) -> bool {
    if origin.is_empty() {
        return true;
    }
    static ORIGIN: OnceLock<Regex> = OnceLock::new();
    ORIGIN
        .get_or_init(|| {
            Regex::new(r"^http://(127\.0\.0\.1|localhost|\[::1\])(:\d+)?$").expect("valid origin")
        })
        .is_match(origin)
}

fn query_all(target: &str) -> bool {
    let Some((_, query)) = target.split_once('?') else {
        return false;
    };
    query
        .split('&')
        .find_map(|pair| {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            (query_decode(key) == "all").then(|| query_decode(value))
        })
        .is_some_and(|value| value == "1")
}

/// `URLSearchParams` decoding: `+` is a space and `%XX` is one byte.
fn query_decode(text: &str) -> String {
    let spaced = text.replace('+', " ");
    let decoded = percent_decode(spaced.as_bytes()).unwrap_or_else(|| spaced.into_bytes());
    String::from_utf8_lossy(&decoded).into_owned()
}

/// Upstream refreshes reports on its one thread; this server answers requests on
/// many, so the refresh runs alone and two of them never write the same files.
fn with_refresh_lock<T>(work: impl FnOnce() -> T) -> T {
    static REFRESH: Mutex<()> = Mutex::new(());
    let _held = REFRESH.lock().expect("refresh reports");
    work()
}

fn handle(
    mut stream: TcpStream,
    global: &Path,
    token: &str,
    hours: Option<f64>,
    all: bool,
    controller: &Controller,
    refresh: fn(&Path, &Path) -> Result<(), Fail>,
) {
    let request = match read_request(&mut stream) {
        Ok(request) => request,
        Err(ReadError::TooLarge) => {
            return send(
                &mut stream,
                431,
                b"request header fields too large",
                "text/plain; charset=utf-8",
            );
        }
        Err(ReadError::TimedOut) => {
            return send(
                &mut stream,
                408,
                b"request timeout",
                "text/plain; charset=utf-8",
            );
        }
        Err(ReadError::NotUtf8) => {
            return send(
                &mut stream,
                400,
                b"request head is not valid UTF-8",
                "text/plain; charset=utf-8",
            );
        }
        Err(ReadError::Closed) => return,
    };
    if !host_ok(&request.host) {
        return send(
            &mut stream,
            403,
            b"forbidden host",
            "text/plain; charset=utf-8",
        );
    }
    let pathname = request
        .target
        .split('?')
        .next()
        .unwrap_or(request.target.as_str());
    let prefix = format!("/t/{token}/");
    if pathname == prefix.trim_end_matches('/') {
        let head = format!(
            "HTTP/1.1 302 Found\r\nLocation: {prefix}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
        let _ = stream.write_all(head.as_bytes());
        return;
    }
    if !pathname.starts_with(&prefix) {
        return send(
            &mut stream,
            404,
            expired().as_bytes(),
            "text/html; charset=utf-8",
        );
    }
    let Some(decoded) = percent_decode(&pathname.as_bytes()[prefix.len()..]) else {
        return send(
            &mut stream,
            500,
            b"URI malformed",
            "text/plain; charset=utf-8",
        );
    };
    let Ok(route) = String::from_utf8(decoded) else {
        return send(
            &mut stream,
            500,
            b"URI malformed",
            "text/plain; charset=utf-8",
        );
    };
    if request.method == "GET" && route.is_empty() {
        let everything = all || hours.is_none() || query_all(&request.target);
        let entries = select(global, hours, everything, Utc::now().timestamp_millis());
        with_refresh_lock(|| super::refresh_reports(&entries, refresh));
        let nothing_older = everything
            || (entries.is_empty()
                && select(global, None, true, Utc::now().timestamp_millis()).is_empty());
        let unfinished = in_progress(global, hours, everything, Utc::now().timestamp_millis());
        let html = render_gallery(
            &entries,
            &GalleryOptions {
                mode: "serve",
                generated_at: Utc::now(),
                window_label: &window_words(hours, everything),
                all: nothing_older,
                older_href: None,
                left_out: count_left_out(global, hours, everything, Utc::now().timestamp_millis()),
                in_progress: Some(&unfinished),
            },
        );
        return send(
            &mut stream,
            200,
            html.as_bytes(),
            "text/html; charset=utf-8",
        );
    }
    if request.method == "GET" && route == "api/status" {
        let body = controller.status().to_string();
        return send(&mut stream, 200, body.as_bytes(), "application/json");
    }
    if request.method == "GET" && route.starts_with("file/") {
        let mut parts = route.splitn(3, '/');
        let _ = parts.next();
        let Some(id) = parts.next() else {
            return send(
                &mut stream,
                404,
                b"unknown run",
                "text/plain; charset=utf-8",
            );
        };
        let rest = parts.next().unwrap_or("");
        let Some(entry) = read_registry(global)
            .into_iter()
            .find(|entry| entry.get("id").and_then(Value::as_str) == Some(id))
        else {
            return send(
                &mut stream,
                404,
                b"unknown run",
                "text/plain; charset=utf-8",
            );
        };
        let base = run_dir(&entry);
        let target = base.join(rest);
        if !target.is_file() {
            return send(&mut stream, 404, b"not found", "text/plain; charset=utf-8");
        }
        let real = match dunce::canonicalize(&target) {
            Ok(real) => real,
            Err(_) => {
                return send(&mut stream, 404, b"not found", "text/plain; charset=utf-8");
            }
        };
        let base_real = dunce::canonicalize(&base).unwrap_or_else(|_| base.clone());
        if !real.starts_with(&base_real) {
            return send(
                &mut stream,
                403,
                b"outside the run folder",
                "text/plain; charset=utf-8",
            );
        }
        let Ok(content) = fs::read(&real) else {
            return send(&mut stream, 404, b"not found", "text/plain; charset=utf-8");
        };
        if real.file_name().and_then(|name| name.to_str()) == Some("REPORT.html") {
            let text = String::from_utf8_lossy(&content);
            let from = format!("href=\"{}\"", esc(&file_url(&gallery_file(global))));
            let body = text.replace(&from, "href=\"../../\"");
            return send(
                &mut stream,
                200,
                body.as_bytes(),
                "text/html; charset=utf-8",
            );
        }
        return send(&mut stream, 200, &content, content_type(&real));
    }
    if request.method == "POST" && route.starts_with("api/") {
        if !origin_ok(&request.origin) {
            return send(
                &mut stream,
                403,
                b"forbidden origin",
                "text/plain; charset=utf-8",
            );
        }
        if !request.header_token {
            return send(
                &mut stream,
                403,
                b"missing header",
                "text/plain; charset=utf-8",
            );
        }
        let parts: Vec<&str> = route.split('/').collect();
        let action = parts.get(1).copied().unwrap_or("");
        let id = parts.get(2).copied().unwrap_or("");
        if action == "run" {
            let result = controller.run(global, id);
            let code = result.get("status").and_then(Value::as_u64).unwrap_or(200) as u16;
            let code = if result.get("ok").and_then(Value::as_bool) == Some(true) {
                200
            } else {
                code
            };
            return send(
                &mut stream,
                code,
                result.to_string().as_bytes(),
                "application/json",
            );
        }
        if action == "stop" {
            let body = json!({ "ok": controller.stop(id) }).to_string();
            return send(&mut stream, 200, body.as_bytes(), "application/json");
        }
    }
    send(&mut stream, 404, b"not found", "text/plain; charset=utf-8");
}

fn file_url(path: &Path) -> String {
    super::page::file_url(path)
}

pub struct RunningServer {
    pub port: u16,
    pub token: String,
    pub url: String,
    pub controller: Arc<Controller>,
    shutdown: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl RunningServer {
    pub fn close(&mut self) {
        self.controller.stop_all();
        self.shutdown.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

/// Starts the local server, only on 127.0.0.1, with a random token in the URL.
pub fn start_server(
    global: &Path,
    port: u16,
    hours: Option<f64>,
    all: bool,
    refresh: fn(&Path, &Path) -> Result<(), Fail>,
) -> Result<RunningServer, Fail> {
    let token: String = {
        use rand::RngCore;
        let mut bytes = [0u8; 12];
        rand::rng().fill_bytes(&mut bytes);
        bytes.iter().map(|byte| format!("{byte:02x}")).collect()
    };
    let listener = TcpListener::bind(("127.0.0.1", port))?;
    listener.set_nonblocking(true)?;
    let actual = listener.local_addr()?.port();
    let controller = Arc::new(Controller::new());
    let shutdown = Arc::new(AtomicBool::new(false));
    let url = format!("http://127.0.0.1:{actual}/t/{token}/");
    let global = global.to_path_buf();
    let thread_controller = Arc::clone(&controller);
    let thread_shutdown = Arc::clone(&shutdown);
    let thread_token = token.clone();
    let live = Arc::new(AtomicUsize::new(0));
    let handle = thread::spawn(move || {
        while !thread_shutdown.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    // The listener is non-blocking; an accepted socket on BSD
                    // inherits that, and reads and writes would then give up
                    // instead of waiting for the rest of the request.
                    let _ = stream.set_nonblocking(false);
                    if live.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECTIONS {
                        live.fetch_sub(1, Ordering::SeqCst);
                        send(
                            &mut stream,
                            503,
                            b"too many connections",
                            "text/plain; charset=utf-8",
                        );
                        continue;
                    }
                    let global = global.clone();
                    let token = thread_token.clone();
                    let controller = Arc::clone(&thread_controller);
                    let live = Arc::clone(&live);
                    thread::spawn(move || {
                        handle(stream, &global, &token, hours, all, &controller, refresh);
                        live.fetch_sub(1, Ordering::SeqCst);
                    });
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => sleep(10),
                Err(_) => sleep(50),
            }
        }
    });
    Ok(RunningServer {
        port: actual,
        token,
        url,
        controller,
        shutdown,
        handle: Some(handle),
    })
}

/// Ends the prototypes and removes the record, as upstream's SIGINT and
/// SIGTERM handler does. The caller exits with 0 afterwards.
pub fn shutdown(global: &Path, server: &mut RunningServer) {
    let _ = fs::remove_file(info_file(global));
    server.close();
}

/// Runs until SIGINT or SIGTERM, then shuts the server down and exits 0, as
/// upstream's `shutdown` does. The cleanup goes through `signals::on_interrupt`
/// so the signal handler runs it before exiting; quitting must not leave the
/// prototypes this page started running.
pub fn wait_for_shutdown(global: &Path, server: &mut RunningServer) {
    let _exit = crate::signals::interrupt_exits_with(0);
    let global = global.to_path_buf();
    let controller = Arc::clone(&server.controller);
    let stopped = Arc::clone(&server.shutdown);
    let _cleanup = crate::signals::on_interrupt(move || stop_now(&global, &controller, &stopped));
    loop {
        sleep(60_000);
    }
}

/// Ends the prototypes and removes the record. The signal handler exits the
/// process right after, so it does not wait for the accept thread.
fn stop_now(global: &Path, controller: &Controller, stopped: &AtomicBool) {
    let _ = fs::remove_file(info_file(global));
    controller.stop_all();
    stopped.store(true, Ordering::SeqCst);
}

/// `{pid, port, url, build, startedAt}` in `~/.100x/morning/server.json`.
pub fn info_record(port: u16, url: &str) -> Value {
    let mut out = Map::new();
    out.insert("pid".to_owned(), json!(std::process::id()));
    out.insert("port".to_owned(), json!(port));
    out.insert("url".to_owned(), Value::String(url.to_owned()));
    out.insert("build".to_owned(), Value::String(super::build_stamp()));
    out.insert(
        "startedAt".to_owned(),
        Value::String(Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)),
    );
    Value::Object(out)
}

/// Kept private so the morning command and the server agree on the build string.
pub fn build_stamp() -> String {
    super::build_stamp()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server(global: &Path) -> RunningServer {
        start_server(global, 0, None, true, |_, _| Ok(())).expect("server")
    }

    fn raw(port: u16, request: &[u8]) -> Vec<u8> {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect");
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("timeout");
        let _ = stream.write_all(request);
        let _ = stream.shutdown(std::net::Shutdown::Write);
        let mut out = Vec::new();
        let _ = stream.read_to_end(&mut out);
        out
    }

    fn text(response: &[u8]) -> String {
        String::from_utf8_lossy(response).into_owned()
    }

    fn status(response: &[u8]) -> u16 {
        text(response)
            .lines()
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            .and_then(|code| code.parse().ok())
            .unwrap_or(0)
    }

    fn header(response: &[u8], name: &str) -> String {
        text(response)
            .split("\r\n\r\n")
            .next()
            .unwrap_or("")
            .lines()
            .find_map(|line| {
                let (key, value) = line.split_once(':')?;
                key.trim()
                    .eq_ignore_ascii_case(name)
                    .then(|| value.trim().to_owned())
            })
            .unwrap_or_default()
    }

    fn body(response: &[u8]) -> String {
        text(response)
            .split_once("\r\n\r\n")
            .map(|(_, body)| body.to_owned())
            .unwrap_or_default()
    }

    /// A registry row whose run folder holds one file of each kind the page serves.
    fn run_files(global: &Path) {
        let project = global.join("project");
        let run = project.join(".100x");
        fs::create_dir_all(&run).expect("run folder");
        fs::write(
            run.join("finished.json"),
            json!({ "runId": "run1" }).to_string(),
        )
        .expect("marker");
        fs::write(run.join("style.css"), "body{}").expect("css");
        fs::write(run.join("app.js"), "1;").expect("js");
        fs::write(run.join("shot.png"), b"\x89PNG").expect("png");
        fs::write(run.join("a b.txt"), "hi").expect("spaced name");
        fs::write(
            global.join("runs.jsonl"),
            format!("{}\n", json!({ "id": "run1", "path": project })),
        )
        .expect("registry");
    }

    fn get(port: u16, path: &str, host: &str) -> Vec<u8> {
        raw(
            port,
            format!("GET {path} HTTP/1.1\r\nHost: {host}\r\n\r\n").as_bytes(),
        )
    }

    /// True when the server holding `token` still answers on `port`. A failed
    /// connect alone cannot prove it stopped: another test's server may bind
    /// the port as soon as this one frees it.
    fn still_answers(port: u16, token: &str) -> bool {
        let Ok(mut stream) = TcpStream::connect(("127.0.0.1", port)) else {
            return false;
        };
        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
        let _ = stream.write_all(
            format!("GET /t/{token}/api/status HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n")
                .as_bytes(),
        );
        let _ = stream.shutdown(std::net::Shutdown::Write);
        let mut reply = Vec::new();
        let _ = stream.read_to_end(&mut reply);
        status(&reply) == 200
    }

    #[test]
    fn a_request_that_arrives_after_accept_is_still_read() {
        let temp = tempfile::tempdir().expect("tempdir");
        let mut server = server(temp.path());
        let mut stream = TcpStream::connect(("127.0.0.1", server.port)).expect("connect");
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("timeout");
        thread::sleep(Duration::from_millis(150));
        stream
            .write_all(
                format!(
                    "GET /t/{}/api/status HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\r\n",
                    server.token, server.port
                )
                .as_bytes(),
            )
            .expect("send");
        let mut reply = Vec::new();
        stream.read_to_end(&mut reply).expect("read");
        assert_eq!(status(&reply), 200);
        server.close();
    }

    #[test]
    fn an_oversized_header_gets_431() {
        let temp = tempfile::tempdir().expect("tempdir");
        let mut server = server(temp.path());
        let mut request = format!(
            "GET /t/{}/api/status HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nX-Big: ",
            server.token, server.port
        )
        .into_bytes();
        request.extend(std::iter::repeat_n(b'a', 32 * 1024));
        request.extend_from_slice(b"\r\n\r\n");
        assert_eq!(status(&raw(server.port, &request)), 431);
        server.close();
    }

    #[test]
    fn a_request_head_that_is_not_utf8_gets_400() {
        let temp = tempfile::tempdir().expect("tempdir");
        let mut server = server(temp.path());
        let mut request = format!(
            "GET /t/{}/api/status HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nX-Word: ",
            server.token, server.port
        )
        .into_bytes();
        request.extend_from_slice(&[0xff, 0xfe]);
        request.extend_from_slice(b"\r\n\r\n");
        assert_eq!(status(&raw(server.port, &request)), 400);
        server.close();
    }

    #[test]
    fn a_raw_utf8_percent_path_answers_500_without_panicking_the_server() {
        let temp = tempfile::tempdir().expect("tempdir");
        let mut server = server(temp.path());
        run_files(temp.path());
        assert_eq!(percent_decode("%aé".as_bytes()), None);
        let host = format!("127.0.0.1:{}", server.port);
        let decoded = get(
            server.port,
            &format!("/t/{}/file/run1/a%20b.txt", server.token),
            &host,
        );
        assert_eq!(status(&decoded), 200);
        assert_eq!(body(&decoded), "hi");
        let raw_utf8 = raw(
            server.port,
            format!(
                "GET /t/{}/%aé HTTP/1.1\r\nHost: {host}\r\n\r\n",
                server.token
            )
            .as_bytes(),
        );
        assert_eq!(status(&raw_utf8), 500);
        assert_eq!(body(&raw_utf8), "URI malformed");
        let plain_utf8 = raw(
            server.port,
            format!(
                "GET /t/{}/héllo HTTP/1.1\r\nHost: {host}\r\n\r\n",
                server.token
            )
            .as_bytes(),
        );
        assert_eq!(status(&plain_utf8), 404);
        for broken in ["%", "%ff"] {
            let reply = raw(
                server.port,
                format!(
                    "GET /t/{}/{broken} HTTP/1.1\r\nHost: {host}\r\n\r\n",
                    server.token
                )
                .as_bytes(),
            );
            assert_eq!(status(&reply), 500, "{broken}");
            assert_eq!(body(&reply), "URI malformed", "{broken}");
        }
        let status_reply = get(
            server.port,
            &format!("/t/{}/api/status", server.token),
            &host,
        );
        assert_eq!(status(&status_reply), 200);
        server.close();
    }

    #[test]
    fn a_request_that_never_finishes_its_head_times_out() {
        let temp = tempfile::tempdir().expect("tempdir");
        let mut server = server(temp.path());
        let mut stream = TcpStream::connect(("127.0.0.1", server.port)).expect("connect");
        stream
            .set_read_timeout(Some(Duration::from_secs(15)))
            .expect("timeout");
        stream
            .write_all(
                format!(
                    "GET /t/{}/api/status HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n",
                    server.token, server.port
                )
                .as_bytes(),
            )
            .expect("send");
        // The blank line never comes; the deadline turns that into 408.
        let mut reply = Vec::new();
        let _ = stream.read_to_end(&mut reply);
        assert_eq!(status(&reply), 408);
        server.close();
    }

    #[test]
    fn a_head_that_drips_bytes_one_at_a_time_still_meets_the_deadline() {
        let temp = tempfile::tempdir().expect("tempdir");
        let mut server = server(temp.path());
        let mut stream = TcpStream::connect(("127.0.0.1", server.port)).expect("connect");
        stream
            .set_read_timeout(Some(Duration::from_secs(20)))
            .expect("timeout");
        stream
            .write_all(
                format!(
                    "GET /t/{}/api/status HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nX-Drip: ",
                    server.token, server.port
                )
                .as_bytes(),
            )
            .expect("send");
        // One byte a second never lets a single read time out; the whole head must.
        for _ in 0..15 {
            if stream.write_all(b"a").is_err() {
                break;
            }
            thread::sleep(Duration::from_secs(1));
        }
        let _ = stream.shutdown(std::net::Shutdown::Write);
        let mut reply = Vec::new();
        let _ = stream.read_to_end(&mut reply);
        assert_eq!(status(&reply), 408);
        server.close();
    }

    #[test]
    fn a_file_outside_the_run_folder_is_refused() {
        let temp = tempfile::tempdir().expect("tempdir");
        let mut server = server(temp.path());
        run_files(temp.path());
        fs::write(temp.path().join("secret.txt"), "secret").expect("secret");
        let reply = get(
            server.port,
            &format!("/t/{}/file/run1/../../secret.txt", server.token),
            &format!("127.0.0.1:{}", server.port),
        );
        assert_eq!(status(&reply), 403);
        server.close();
    }

    #[test]
    fn css_js_and_png_are_served_with_their_types() {
        let temp = tempfile::tempdir().expect("tempdir");
        let mut server = server(temp.path());
        run_files(temp.path());
        let host = format!("127.0.0.1:{}", server.port);
        for (file, kind) in [
            ("style.css", "text/css"),
            ("app.js", "text/javascript"),
            ("shot.png", "image/png"),
        ] {
            let reply = get(
                server.port,
                &format!("/t/{}/file/run1/{file}", server.token),
                &host,
            );
            assert_eq!(status(&reply), 200, "{file}");
            assert_eq!(header(&reply, "content-type"), kind, "{file}");
        }
        server.close();
    }

    #[test]
    fn a_page_on_another_site_cannot_start_or_stop_a_command() {
        let temp = tempfile::tempdir().expect("tempdir");
        let mut server = server(temp.path());
        run_files(temp.path());
        let host = format!("127.0.0.1:{}", server.port);
        let path = format!("/t/{}/api/stop/run1", server.token);
        let evil = raw(
            server.port,
            format!(
                "POST {path} HTTP/1.1\r\nHost: {host}\r\nOrigin: http://evil.example\r\nX-100x: 1\r\nContent-Length: 0\r\n\r\n"
            )
            .as_bytes(),
        );
        assert_eq!(status(&evil), 403);
        assert!(body(&evil).contains("forbidden origin"));
        let local = raw(
            server.port,
            format!(
                "POST {path} HTTP/1.1\r\nHost: {host}\r\nOrigin: http://localhost:{}\r\nX-100x: 1\r\nContent-Length: 0\r\n\r\n",
                server.port
            )
            .as_bytes(),
        );
        assert_eq!(status(&local), 200);
        server.close();
    }

    #[test]
    fn shutdown_removes_the_record_and_stops_listening() {
        let temp = tempfile::tempdir().expect("tempdir");
        let mut server = server(temp.path());
        let info = info_file(temp.path());
        fs::create_dir_all(info.parent().expect("morning folder")).expect("folder");
        fs::write(&info, info_record(server.port, &server.url).to_string()).expect("record");
        let port = server.port;
        let token = server.token.clone();
        shutdown(temp.path(), &mut server);
        assert!(!info.exists());
        assert!(!still_answers(port, &token));
    }

    #[test]
    fn the_signal_cleanup_stops_the_server_and_removes_the_record() {
        let temp = tempfile::tempdir().expect("tempdir");
        let server = server(temp.path());
        let info = info_file(temp.path());
        fs::create_dir_all(info.parent().expect("morning folder")).expect("folder");
        fs::write(&info, info_record(server.port, &server.url).to_string()).expect("record");
        stop_now(temp.path(), &server.controller, &server.shutdown);
        assert!(!info.exists());
        assert!(server.shutdown.load(Ordering::SeqCst));
    }

    #[cfg(unix)]
    #[test]
    fn stopping_a_prototype_ends_and_reaps_it() {
        let controller = Controller::new();
        let child = spawn_shell(
            "sleep 60",
            ShellOptions {
                detached: true,
                ..Default::default()
            },
        )
        .expect("spawn");
        let pid = child.id();
        controller.children.lock().expect("children").insert(
            "run1".to_owned(),
            Slot::Held(Held {
                child,
                url: None,
                port: None,
            }),
        );
        assert!(controller.stop("run1"));
        assert!(!process_alive(pid));
    }

    #[cfg(unix)]
    #[test]
    fn stop_all_waits_for_a_run_that_was_still_starting_and_stops_it() {
        let controller = Arc::new(Controller::new());
        controller.children.lock().expect("children").insert(
            "run1".to_owned(),
            Slot::Starting {
                url: Some("http://localhost:3000".to_owned()),
                port: Some(3000),
            },
        );
        let starter = {
            let controller = Arc::clone(&controller);
            thread::spawn(move || {
                // The run spawns and records its child after the first sweep.
                sleep(50);
                let child = spawn_shell(
                    "sleep 60",
                    ShellOptions {
                        detached: true,
                        ..Default::default()
                    },
                )
                .expect("spawn");
                let pid = child.id();
                controller.children.lock().expect("children").insert(
                    "run1".to_owned(),
                    Slot::Held(Held {
                        child,
                        url: None,
                        port: None,
                    }),
                );
                pid
            })
        };
        controller.stop_all();
        let pid = starter.join().expect("starter");
        assert!(!process_alive(pid));
        assert!(
            controller
                .children
                .lock()
                .expect("children")
                .get("run1")
                .is_none()
        );
    }

    #[test]
    fn stopping_while_a_run_starts_keeps_its_reservation() {
        let controller = Controller::new();
        controller.children.lock().expect("children").insert(
            "run1".to_owned(),
            Slot::Starting {
                url: Some("http://localhost:3000".to_owned()),
                port: Some(3000),
            },
        );
        assert!(!controller.stop("run1"));
        assert!(matches!(
            controller.children.lock().expect("children").get("run1"),
            Some(Slot::Starting { .. })
        ));
    }

    #[test]
    fn a_reply_leaves_out_a_url_the_run_does_not_have() {
        let temp = tempfile::tempdir().expect("tempdir");
        let project = temp.path().join("project");
        fs::create_dir_all(&project).expect("project");
        let row = json!({
            "id": "run1",
            "title": "Run one",
            "verdict": "fine",
            "finishedAt": "2026-11-15T00:00:00.000Z",
            "pitch": "A pitch.",
            "moment": "The moment.",
            "verdictWhy": "Because.",
            "path": project,
            "heroRel": ".100x/shots/x/hero.png",
            "runCmd": "echo started > marker.txt",
            "review": { "status": "reviewed" }
        });
        fs::write(temp.path().join("runs.jsonl"), format!("{row}\n")).expect("registry");
        let controller = Controller::new();
        controller.children.lock().expect("children").insert(
            "run1".to_owned(),
            Slot::Starting {
                url: None,
                port: None,
            },
        );
        let reply = controller.run(temp.path(), "run1");
        assert_eq!(reply.get("ok"), Some(&Value::Bool(true)), "{reply}");
        assert!(reply.get("url").is_none(), "{reply}");
        let status = controller.status();
        assert_eq!(status["run1"]["running"], true, "{status}");
        assert!(status["run1"].get("url").is_none(), "{status}");
    }

    #[test]
    fn a_run_after_the_page_stops_is_refused() {
        let temp = tempfile::tempdir().expect("tempdir");
        let project = temp.path().join("project");
        fs::create_dir_all(&project).expect("project");
        let row = json!({
            "id": "run1",
            "title": "Run one",
            "verdict": "fine",
            "finishedAt": "2026-11-15T00:00:00.000Z",
            "pitch": "A pitch.",
            "moment": "The moment.",
            "verdictWhy": "Because.",
            "path": project,
            "heroRel": ".100x/shots/x/hero.png",
            "runCmd": "echo started > marker.txt",
            "review": { "status": "reviewed" }
        });
        fs::write(temp.path().join("runs.jsonl"), format!("{row}\n")).expect("registry");
        let controller = Controller::new();
        controller.stop_all();
        let reply = controller.run(temp.path(), "run1");
        assert_eq!(reply.get("ok"), Some(&Value::Bool(false)), "{reply}");
        assert!(controller.children.lock().expect("children").is_empty());
        assert!(!project.join("marker.txt").exists(), "no command ran");
    }

    #[cfg(unix)]
    #[test]
    fn a_child_spawned_as_the_page_stops_is_ended_instead_of_kept() {
        let controller = Controller::new();
        let child = spawn_shell(
            "sleep 60",
            ShellOptions {
                detached: true,
                ..Default::default()
            },
        )
        .expect("spawn");
        let pid = child.id();
        controller.stop_all();
        let kept = controller.hold(
            "run1",
            Held {
                child,
                url: None,
                port: None,
            },
        );
        assert!(!kept);
        assert!(!process_alive(pid));
        assert!(controller.children.lock().expect("children").is_empty());
    }

    #[test]
    fn stop_refuses_a_prototype_that_already_exited_and_forgets_it() {
        let controller = Controller::new();
        let mut child = spawn_shell("exit 0", ShellOptions::default()).expect("spawn");
        let _ = child.wait();
        controller.children.lock().expect("children").insert(
            "run1".to_owned(),
            Slot::Held(Held {
                child,
                url: None,
                port: None,
            }),
        );
        assert!(!controller.stop("run1"));
        assert!(controller.children.lock().expect("children").is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn a_port_check_forgets_a_prototype_whose_process_has_exited() {
        let controller = Controller::new();
        let mut done = spawn_shell("exit 0", ShellOptions::default()).expect("spawn");
        let _ = done.wait();
        let live = spawn_shell(
            "sleep 60",
            ShellOptions {
                detached: true,
                ..Default::default()
            },
        )
        .expect("spawn");
        let live_pid = live.id();
        {
            let mut children = controller.children.lock().expect("children");
            children.insert(
                "old".to_owned(),
                Slot::Held(Held {
                    child: done,
                    url: None,
                    port: Some(3000),
                }),
            );
            children.insert(
                "live".to_owned(),
                Slot::Held(Held {
                    child: live,
                    url: None,
                    port: Some(3000),
                }),
            );
            assert_eq!(
                holder_for_port(&mut children, "new", 3000),
                Some("live".to_owned())
            );
            assert!(!children.contains_key("old"));
            assert!(children.contains_key("live"));
        }
        assert!(controller.stop("live"));
        assert!(!process_alive(live_pid));
    }

    #[cfg(unix)]
    #[test]
    fn two_starts_of_the_same_run_leave_one_child_and_no_orphan() {
        use std::sync::Barrier;
        let temp = tempfile::tempdir().expect("tempdir");
        let project = temp.path().join("project");
        fs::create_dir_all(&project).expect("project");
        let row = json!({
            "id": "run1",
            "title": "Run one",
            "verdict": "fine",
            "finishedAt": "2026-11-15T00:00:00.000Z",
            "pitch": "A pitch.",
            "moment": "The moment.",
            "verdictWhy": "Because.",
            "path": project,
            "heroRel": ".100x/shots/x/hero.png",
            "runCmd": "echo $$ >> spawned.txt; sleep 30",
            "review": { "status": "reviewed" }
        });
        fs::write(temp.path().join("runs.jsonl"), format!("{row}\n")).expect("registry");
        let controller = Arc::new(Controller::new());
        let barrier = Arc::new(Barrier::new(2));
        let handles: Vec<_> = (0..2)
            .map(|_| {
                let controller = Arc::clone(&controller);
                let barrier = Arc::clone(&barrier);
                let global = temp.path().to_path_buf();
                thread::spawn(move || {
                    barrier.wait();
                    controller.run(&global, "run1")
                })
            })
            .collect();
        for handle in handles {
            let reply = handle.join().expect("join");
            assert_eq!(reply.get("ok"), Some(&Value::Bool(true)), "{reply}");
        }
        let spawned_path = project.join("spawned.txt");
        let deadline = Instant::now() + Duration::from_secs(5);
        while !spawned_path.exists() && Instant::now() < deadline {
            sleep(10);
        }
        // Give a wrongly spawned second child time to write its pid too.
        sleep(300);
        let spawned = fs::read_to_string(&spawned_path).expect("spawned");
        assert_eq!(spawned.lines().count(), 1, "one child spawned: {spawned}");
        assert_eq!(controller.children.lock().expect("children").len(), 1);
        assert!(controller.stop("run1"));
    }

    #[test]
    fn more_than_sixty_four_live_connections_are_refused_with_503() {
        let temp = tempfile::tempdir().expect("tempdir");
        let mut server = server(temp.path());
        let mut held = Vec::new();
        for _ in 0..64 {
            let mut stream = TcpStream::connect(("127.0.0.1", server.port)).expect("connect");
            stream.write_all(b"G").expect("send");
            held.push(stream);
        }
        // Let the accept loop take every socket before the next one arrives.
        thread::sleep(Duration::from_millis(500));
        let reply = get(
            server.port,
            &format!("/t/{}/api/status", server.token),
            &format!("127.0.0.1:{}", server.port),
        );
        assert_eq!(status(&reply), 503);
        drop(held);
        server.close();
    }

    #[test]
    fn only_all_1_opens_every_run() {
        assert!(query_all("/t/x/?all=1"));
        assert!(query_all("/t/x/?since=2d&all=1"));
        assert!(!query_all("/t/x/?all=true"));
        assert!(!query_all("/t/x/"));
        assert!(query_all("/t/x/?all=%31"));
        assert!(query_all("/t/x/?%61ll=1"));
        assert!(query_all("/t/x/?all=1&all=0"));
        assert!(!query_all("/t/x/?all=0&all=1"));
        assert!(!query_all("/t/x/?all=+1"));
    }

    #[test]
    fn two_requests_do_not_refresh_reports_at_once() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static ACTIVE: AtomicUsize = AtomicUsize::new(0);
        static PEAK: AtomicUsize = AtomicUsize::new(0);
        let threads: Vec<_> = (0..2)
            .map(|_| {
                thread::spawn(|| {
                    with_refresh_lock(|| {
                        let now = ACTIVE.fetch_add(1, Ordering::SeqCst) + 1;
                        PEAK.fetch_max(now, Ordering::SeqCst);
                        thread::sleep(Duration::from_millis(100));
                        ACTIVE.fetch_sub(1, Ordering::SeqCst);
                    });
                })
            })
            .collect();
        for thread in threads {
            thread.join().expect("refresh thread");
        }
        assert_eq!(PEAK.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn the_standalone_exe_is_recognised_as_the_gallery_server() {
        assert!(is_gallery_command(
            r#""C:\Program Files\x100\x100.exe" morning --serve --detach"#
        ));
        assert!(is_gallery_command("node /home/u/100x.mjs morning --serve"));
        assert!(is_gallery_command("/usr/local/bin/100x morning --serve"));
        assert!(!is_gallery_command("x100 morning --stop"));
        assert!(!is_gallery_command("vim notes.txt"));
    }

    #[test]
    fn bracketed_ipv6_urls_keep_their_brackets_and_port() {
        assert_eq!(url_port("http://[::1]/"), Some(80));
        assert_eq!(url_port("http://[::1]:3000/t/x/"), Some(3000));
        // `Number('0') || 80` upstream: zero means the scheme default.
        assert_eq!(url_port("http://localhost:0/"), Some(80));
        assert_eq!(url_port("https://localhost:0/"), Some(443));
        assert_eq!(set_url_port("http://[::1]/", 3001), "http://[::1]:3001/");
        assert_eq!(
            url_parts("http://[::1]:3000/t/x/"),
            Some(("[::1]".to_owned(), 3000, "/t/x/".to_owned()))
        );
        assert_eq!(url_port("http://localhost/"), Some(80));
        assert_eq!(
            set_url_port("http://localhost", 1234),
            "http://localhost:1234/"
        );
    }
}
