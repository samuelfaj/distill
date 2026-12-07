// Modified for Distill by Samuel Fajreldines, 2026.
//! The local server behind `100x morning --serve` (upstream `lib/morning-server.mjs`).

use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::Duration;

use chrono::{SecondsFormat, Utc};
use regex::Regex;
use serde_json::{Map, Value, json};

use crate::Fail;
use crate::proc::{ShellOptions, kill_tree, open_log, process_command, spawn_shell};
use crate::runlog::in_progress::in_progress;

use super::page::{GalleryOptions, THEME, esc, render_gallery, startable_address, window_words};
use super::registry::{count_left_out, read_registry, select};
use super::run_dir::run_dir;

const TYPES: [(&str, &str); 12] = [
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

fn alive(pid: u32) -> bool {
    std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// A pid in server.json can outlive the server and be handed to some other program.
/// Signal it only when its command line says it is this gallery server.
fn is_gallery_server(pid: u32) -> bool {
    static SERVER_COMMAND: OnceLock<Regex> = OnceLock::new();
    let re = SERVER_COMMAND.get_or_init(|| {
        Regex::new(r#"(?:^|[\s/\\])(?:100x(?:\.mjs)?|x100)"?\s+morning\s.*--serve"#)
            .expect("valid server command")
    });
    process_command(pid).is_some_and(|command| re.is_match(&command))
}

/// The running server's record, or `None` when nothing is answering.
pub fn read_info(global: &Path) -> Option<Value> {
    let text = fs::read_to_string(info_file(global)).ok()?;
    let info: Value = serde_json::from_str(&text).ok()?;
    let pid = info.get("pid").and_then(Value::as_u64)? as u32;
    (alive(pid) && is_gallery_server(pid)).then_some(info)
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
        if !alive(pid) {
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

fn url_parts(url: &str) -> Option<(String, u16, String)> {
    let rest = url.strip_prefix("http://")?;
    let (authority, path) = match rest.find('/') {
        Some(at) => (&rest[..at], &rest[at..]),
        None => (rest, "/"),
    };
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) => (host.to_owned(), port.parse().ok()?),
        None => (authority.to_owned(), 80),
    };
    Some((host, port, path.to_owned()))
}

// `ToSocketAddrs` is a trait on strings; keep the import local to the helpers above.
use std::net::ToSocketAddrs;

fn url_port(url: &str) -> Option<u16> {
    let rest = url.split_once("://").map(|(_, rest)| rest)?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    match authority.rsplit_once(':') {
        Some((_, port)) => port.parse().ok(),
        None => Some(if url.starts_with("https:") { 443 } else { 80 }),
    }
}

fn set_url_port(url: &str, port: u16) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return format!("http://localhost:{port}/");
    };
    let (authority, tail) = match rest.find(['/', '?', '#']) {
        Some(at) => (&rest[..at], &rest[at..]),
        None => (rest, ""),
    };
    let host = authority
        .rsplit_once(':')
        .map(|(host, _)| host)
        .unwrap_or(authority);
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
    url: String,
    port: Option<u16>,
}

impl Held {
    fn running(&mut self) -> bool {
        self.child.try_wait().ok().flatten().is_none()
    }
}

pub struct Controller {
    children: Mutex<HashMap<String, Held>>,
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
            if let Some(existing) = children.get_mut(id)
                && existing.running()
            {
                return json!({ "ok": true, "url": existing.url });
            }
            children.remove(id);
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
                port_flag.replace("{port}", &free.to_string())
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
                let mut holder = None;
                for (other, held) in children.iter_mut() {
                    if other.as_str() != id && held.port == Some(existing_port) && held.running() {
                        holder = Some(other.clone());
                        break;
                    }
                }
                holder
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
            Err(error) => return fail_result(500, &error.message),
        };
        {
            let mut children = self.children.lock().expect("children");
            children.insert(
                id.to_owned(),
                Held {
                    child,
                    url: url.clone().unwrap_or_default(),
                    port,
                },
            );
        }
        let deadline = std::time::Instant::now() + Duration::from_secs(45);
        while std::time::Instant::now() < deadline {
            let exited = {
                let mut children = self.children.lock().expect("children");
                match children.get_mut(id) {
                    Some(held) => match held.child.try_wait() {
                        Ok(Some(status)) => Some(status.code()),
                        _ => None,
                    },
                    None => Some(None),
                }
            };
            if let Some(code) = exited {
                self.children.lock().expect("children").remove(id);
                let mut result = fail_result(
                    500,
                    &format!(
                        "the run command exited with code {}. See {}",
                        code.unwrap_or(0),
                        log_file.display()
                    ),
                );
                if let (Some(object), Some(log)) = (result.as_object_mut(), log.as_ref()) {
                    object.insert("log".to_owned(), Value::String(log.clone()));
                }
                return result;
            }
            if port.is_none() || listening(port.unwrap_or(0)) {
                let mut result = Map::new();
                result.insert("ok".to_owned(), Value::Bool(true));
                result.insert(
                    "url".to_owned(),
                    Value::String(url.clone().unwrap_or_default()),
                );
                return Value::Object(result);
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

    pub fn stop(&self, id: &str) -> bool {
        let held = self.children.lock().expect("children").remove(id);
        let Some(mut held) = held else {
            return false;
        };
        let pid = held.child.id();
        if !kill_tree(pid) {
            let _ = held.child.kill();
        }
        true
    }

    pub fn stop_all(&self) {
        let ids: Vec<String> = self
            .children
            .lock()
            .expect("children")
            .keys()
            .cloned()
            .collect();
        for id in ids {
            self.stop(&id);
        }
    }

    pub fn status(&self) -> Value {
        let mut children = self.children.lock().expect("children");
        let ids: Vec<String> = children.keys().cloned().collect();
        let mut out = Map::new();
        for id in ids {
            let exited = match children.get_mut(&id) {
                Some(held) => !held.running(),
                None => true,
            };
            if exited {
                children.remove(&id);
                continue;
            }
            if let Some(held) = children.get(&id) {
                out.insert(id, json!({ "running": true, "url": held.url }));
            }
        }
        Value::Object(out)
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

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && index + 2 < bytes.len()
            && let Ok(value) = u8::from_str_radix(&text[index + 1..index + 3], 16)
        {
            out.push(value);
            index += 3;
            continue;
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

struct Request {
    method: String,
    target: String,
    host: String,
    header_token: bool,
}

fn read_request(stream: &mut TcpStream) -> Option<Request> {
    stream.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
    let mut reader = std::io::BufReader::new(stream.try_clone().ok()?);
    let mut line = String::new();
    std::io::BufRead::read_line(&mut reader, &mut line).ok()?;
    let mut parts = line.split_whitespace();
    let method = parts.next()?.to_owned();
    let target = parts.next()?.to_owned();
    let mut host = String::new();
    let mut header_token = false;
    loop {
        line.clear();
        std::io::BufRead::read_line(&mut reader, &mut line).ok()?;
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            let name = name.trim().to_ascii_lowercase();
            let value = value.trim();
            if name == "host" {
                host = value.to_owned();
            }
            if name == "x-100x" && value == "1" {
                header_token = true;
            }
        }
    }
    Some(Request {
        method,
        target,
        host,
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

fn query_all(target: &str) -> bool {
    target
        .split_once('?')
        .map(|(_, query)| {
            query
                .split('&')
                .any(|pair| pair == "all=1" || pair == "all=true")
        })
        .unwrap_or(false)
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
    let Some(request) = read_request(&mut stream) else {
        return;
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
    let route = percent_decode(&pathname[prefix.len()..]);
    if request.method == "GET" && route.is_empty() {
        let everything = all || hours.is_none() || query_all(&request.target);
        let entries = select(global, hours, everything, Utc::now().timestamp_millis());
        super::refresh_reports(&entries, refresh);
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
    let handle = thread::spawn(move || {
        while !thread_shutdown.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((stream, _)) => {
                    let global = global.clone();
                    let token = thread_token.clone();
                    let controller = Arc::clone(&thread_controller);
                    thread::spawn(move || {
                        handle(stream, &global, &token, hours, all, &controller, refresh);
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
