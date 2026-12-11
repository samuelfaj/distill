// Modified for Distill by Samuel Fajreldines, 2026.
//! A small headless Chrome driver over the DevTools protocol.
//!
//! The browser is found by [`crate::shots::browser::find_browser`], launched
//! with a fresh profile, and spoken to over the WebSocket the browser opens.
//! One [`Page`] is one tab.

use std::collections::HashMap;
use std::io::ErrorKind;
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
#[cfg(not(test))]
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine as _;
use serde_json::{Value, json};
use tungstenite::Message;
use tungstenite::protocol::WebSocketConfig;

use crate::{Fail, signals};

const ACTION_TIMEOUT_MS: u64 = 10_000;
const CALL_TIMEOUT: Duration = Duration::from_secs(60);
const READ_TIMEOUT: Duration = Duration::from_millis(200);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const LAUNCH_TIMEOUT: Duration = Duration::from_secs(20);
const STOPPED_ANSWERING: &str = "the browser stopped answering";
/// Closing a page is best effort. A frozen browser must not hold the run for
/// the full command timeout twice.
const DROP_TIMEOUT: Duration = Duration::from_secs(5);
/// The length upstream's `url.slice(0, 160)` keeps.
const URL_LIMIT: usize = 160;
/// The error a page returns once its viewport deadline passed, so the matrix
/// can name the viewport and the limit the way upstream does.
pub const VIEWPORT_STOPPED: &str = "the page stopped answering before the viewport deadline";

/// Sleeps for `duration`, but never past the page deadline. A wait that would
/// cross the deadline stops at it and reports `VIEWPORT_STOPPED`, because
/// upstream races every page wait against the viewport deadline.
fn sleep_within(duration: Duration, deadline: Option<Instant>) -> Result<(), Fail> {
    let Some(deadline) = deadline else {
        std::thread::sleep(duration);
        return Ok(());
    };
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(Fail::new(VIEWPORT_STOPPED));
    }
    if duration >= remaining {
        std::thread::sleep(remaining);
        return Err(Fail::new(VIEWPORT_STOPPED));
    }
    std::thread::sleep(duration);
    Ok(())
}

fn time_left_at(
    deadline: Instant,
    page_deadline: Option<Instant>,
    now: Instant,
) -> Result<Duration, Fail> {
    let left = deadline.saturating_duration_since(now);
    match page_deadline {
        Some(page) => {
            let page_left = page.saturating_duration_since(now);
            if page_left.is_zero() {
                Err(Fail::new(VIEWPORT_STOPPED))
            } else {
                Ok(page_left.min(left))
            }
        }
        None => Ok(left),
    }
}

/// A failed HTTP response, with the URL cut as upstream does.
fn http_problem(status: u64, url: &str) -> PageProblem {
    PageProblem {
        kind: "http",
        text: format!("{status} {}", truncate_url(url)),
    }
}

/// Cuts a URL to the 160 UTF-16 units upstream's `slice(0, 160)` keeps,
/// without splitting a surrogate pair.
fn truncate_url(url: &str) -> String {
    let mut kept = String::new();
    let mut units = 0;
    for character in url.chars() {
        let width = character.len_utf16();
        if units + width > URL_LIMIT {
            break;
        }
        kept.push(character);
        units += width;
    }
    kept
}

/// How a launched browser should treat sound.
#[derive(Debug, Clone, Copy, Default)]
pub struct LaunchOptions {
    pub sound: bool,
}

// An interrupt kills the browser in the signal thread while the main thread
// may still be waking from a dead socket. Without this flag the main thread
// relaunches a browser that no cleanup covers, and the process exit leaves it
// and its temp profile behind.
#[cfg(not(test))]
static INTERRUPTED: AtomicBool = AtomicBool::new(false);
#[cfg(test)]
thread_local! {
    static INTERRUPTED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// True once an interrupt cleanup has killed the browser, so a relaunch would
/// start a browser the finished cleanup can no longer reach.
pub fn interrupted() -> bool {
    #[cfg(not(test))]
    return INTERRUPTED.load(Ordering::SeqCst);
    #[cfg(test)]
    INTERRUPTED.with(std::cell::Cell::get)
}

pub(crate) fn mark_interrupted() {
    #[cfg(not(test))]
    INTERRUPTED.store(true, Ordering::SeqCst);
    #[cfg(test)]
    INTERRUPTED.with(|flag| flag.set(true));
}

#[cfg(test)]
pub(crate) fn clear_interrupted() {
    INTERRUPTED.with(|flag| flag.set(false));
}

/// Marks the run interrupted before the child dies, so `ensure_browser` stops
/// relaunching as soon as the socket closes.
fn interrupt_cleanup(
    child: Arc<Mutex<Child>>,
    profile: PathBuf,
    group: Option<Arc<distill_tty_utils::ProcessGroup>>,
) -> impl Fn() + Send + 'static {
    move || {
        mark_interrupted();
        if let Some(group) = &group {
            let _ = group.kill();
        }
        if let Ok(mut child) = child.lock() {
            let _ = child.kill();
            let _ = child.wait();
        }
        let _ = std::fs::remove_dir_all(&profile);
    }
}

/// One browser process and its DevTools connection.
pub struct Browser {
    child: Arc<Mutex<Child>>,
    /// The browser's own process group, enrolled in the global scope so an
    /// exit path reaps the whole Chrome tree, not just the leader.
    group: Option<Arc<distill_tty_utils::ProcessGroup>>,
    profile: PathBuf,
    socket: tungstenite::WebSocket<TcpStream>,
    next_id: u64,
    events: Vec<Event>,
    requests: HashMap<String, String>,
    dead: bool,
    _cleanup: signals::Guard,
}

/// A protocol event kept for the caller, with the session it belongs to.
#[derive(Debug, Clone, PartialEq)]
pub struct Event {
    pub method: String,
    pub params: Value,
    pub session_id: Option<String>,
}

enum Frame {
    Response {
        id: u64,
        result: Result<Value, Fail>,
    },
    Event(Event),
    Ignored,
}

enum Incoming {
    Response {
        id: u64,
        result: Result<Value, Fail>,
    },
    Event,
    Ignored,
}

impl Browser {
    #[allow(
        clippy::disallowed_methods,
        reason = "the browser is killed and waited on when Browser drops"
    )]
    pub fn launch(path: &Path, options: &LaunchOptions) -> Result<Self, Fail> {
        let profile = fresh_profile()?;
        let mut command = Command::new(path);
        command.args([
            "--headless=new",
            "--remote-debugging-port=0",
            "--no-first-run",
            "--no-default-browser-check",
            "--hide-scrollbars",
            "--ignore-gpu-blocklist",
            "--enable-unsafe-swiftshader",
            "--use-angle=swiftshader",
            "--autoplay-policy=user-gesture-required",
        ]);
        command.arg(format!("--user-data-dir={}", profile.display()));
        if running_as_root() {
            command.arg("--no-sandbox");
        }
        if !options.sound {
            command.arg("--mute-audio");
        }
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt as _;
            // Own group, so the global scope can reap Chrome's helpers too.
            command.process_group(0);
        }
        let child = match command.spawn() {
            Ok(child) => Arc::new(Mutex::new(child)),
            Err(error) => {
                let _ = std::fs::remove_dir_all(&profile);
                return Err(Fail::new(format!(
                    "could not start {}: {error}",
                    path.display()
                )));
            }
        };
        let group = child.lock().ok().and_then(|child| {
            distill_tty_utils::global_process_scope()
                .enroll_std(&child)
                .ok()
        });
        // An interrupt during startup must kill the browser too, not only one
        // that arrives after the DevTools handshake.
        let cleanup = signals::on_interrupt(interrupt_cleanup(
            Arc::clone(&child),
            profile.clone(),
            group.clone(),
        ));
        match connect(&child, &profile) {
            Ok(socket) => Ok(Self {
                child,
                group,
                profile,
                socket,
                next_id: 1,
                events: Vec::new(),
                requests: HashMap::new(),
                dead: false,
                _cleanup: cleanup,
            }),
            Err(error) => {
                if let Some(group) = &group {
                    let _ = group.kill();
                }
                if let Ok(mut child) = child.lock() {
                    let _ = child.kill();
                    let _ = child.wait();
                }
                let _ = std::fs::remove_dir_all(&profile);
                Err(error)
            }
        }
    }

    /// Sends one command and returns its result, keeping other frames as events.
    pub fn call(
        &mut self,
        method: &str,
        params: Value,
        session_id: Option<&str>,
    ) -> Result<Value, Fail> {
        self.call_with_timeout(method, params, session_id, CALL_TIMEOUT)
    }

    fn call_with_timeout(
        &mut self,
        method: &str,
        params: Value,
        session_id: Option<&str>,
        timeout: Duration,
    ) -> Result<Value, Fail> {
        let id = self.next_id;
        self.next_id += 1;
        self.send(id, method, &params, session_id)?;
        self.await_response(id, timeout)
    }

    /// False once the connection failed or the browser process exited, the two
    /// ways upstream's `isConnected` goes false. The matrix relaunches then.
    pub fn is_connected(&self) -> bool {
        if self.dead {
            return false;
        }
        self.child
            .lock()
            .map(|mut child| matches!(child.try_wait(), Ok(None)))
            .unwrap_or(false)
    }

    /// Ends the browser process as a crash would, so the matrix can test that
    /// a dead browser is replaced more than once.
    #[cfg(test)]
    pub(crate) fn stop_for_test(&mut self) {
        if let Ok(mut child) = self.child.lock() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    /// Waits for one event and removes it from the queue.
    pub fn wait_event(
        &mut self,
        method: &str,
        session_id: Option<&str>,
        timeout: Duration,
    ) -> Result<Value, Fail> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(index) = self.events.iter().position(|event| {
                event.method == method && event.session_id.as_deref() == session_id
            }) {
                return Ok(self.events.remove(index).params);
            }
            self.read_incoming(deadline)?;
        }
    }

    /// Removes the queued events of one session.
    pub fn take_events(&mut self, session_id: Option<&str>) -> Vec<Event> {
        let mut taken = Vec::new();
        let mut kept = Vec::new();
        for event in self.events.drain(..) {
            if event.session_id.as_deref() == session_id {
                taken.push(event);
            } else {
                kept.push(event);
            }
        }
        self.events = kept;
        taken
    }

    /// Opens a tab in a fresh browser context and enables the page, runtime,
    /// network and log domains. The context is disposed when the page drops.
    pub fn new_page(&mut self) -> Result<Page<'_>, Fail> {
        let context = self.call("Target.createBrowserContext", Value::Null, None)?;
        let context_id = context
            .get("browserContextId")
            .and_then(Value::as_str)
            .ok_or_else(|| Fail::new("the browser did not create a context"))?
            .to_owned();
        match self.open_page(&context_id) {
            Ok((target_id, session_id)) => Ok(Page {
                browser: self,
                session_id,
                target_id,
                context_id,
                deadline: None,
                dpr: 1.0,
                mobile: false,
                touch: false,
            }),
            Err(error) => {
                let _ = self.call(
                    "Target.disposeBrowserContext",
                    json!({"browserContextId": context_id}),
                    None,
                );
                Err(error)
            }
        }
    }

    fn open_page(&mut self, context_id: &str) -> Result<(String, String), Fail> {
        let target = self.call(
            "Target.createTarget",
            json!({"url": "about:blank", "browserContextId": context_id}),
            None,
        )?;
        let target_id = target
            .get("targetId")
            .and_then(Value::as_str)
            .ok_or_else(|| Fail::new("the browser did not create a tab"))?
            .to_owned();
        let attached = self.call(
            "Target.attachToTarget",
            json!({"targetId": target_id, "flatten": true}),
            None,
        )?;
        let session_id = attached
            .get("sessionId")
            .and_then(Value::as_str)
            .ok_or_else(|| Fail::new("the browser did not attach to the tab"))?
            .to_owned();
        self.call("Page.enable", Value::Null, Some(&session_id))?;
        self.call("Runtime.enable", Value::Null, Some(&session_id))?;
        self.call("Network.enable", Value::Null, Some(&session_id))?;
        self.call("Log.enable", Value::Null, Some(&session_id))?;
        self.call(
            "Page.setLifecycleEventsEnabled",
            json!({"enabled": true}),
            Some(&session_id),
        )?;
        Ok((target_id, session_id))
    }

    fn send(
        &mut self,
        id: u64,
        method: &str,
        params: &Value,
        session_id: Option<&str>,
    ) -> Result<(), Fail> {
        let mut message = serde_json::Map::new();
        message.insert("id".to_owned(), Value::from(id));
        message.insert("method".to_owned(), Value::from(method));
        if !params.is_null() {
            message.insert("params".to_owned(), params.clone());
        }
        if let Some(session) = session_id {
            message.insert("sessionId".to_owned(), Value::from(session));
        }
        let text = Value::Object(message).to_string();
        match self.socket.send(Message::text(text)) {
            Ok(()) => Ok(()),
            Err(error) => {
                self.dead = true;
                Err(Fail::new(error.to_string()))
            }
        }
    }

    fn await_response(&mut self, id: u64, timeout: Duration) -> Result<Value, Fail> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Incoming::Response {
                id: response_id,
                result,
            } = self.read_incoming(deadline)?
                && response_id == id
            {
                return result;
            }
        }
    }

    fn read_incoming(&mut self, deadline: Instant) -> Result<Incoming, Fail> {
        loop {
            if Instant::now() >= deadline {
                return Err(Fail::new(STOPPED_ANSWERING));
            }
            match self.socket.read() {
                Ok(Message::Text(text)) => {
                    let value: Value = serde_json::from_str(text.as_str())
                        .map_err(|error| Fail::new(format!("bad frame: {error}")))?;
                    return Ok(match classify_frame(value, &mut self.requests) {
                        Frame::Event(event) => {
                            let dialog = event.method == "Page.javascriptDialogOpening";
                            let session = event.session_id.clone();
                            self.events.push(event);
                            if dialog {
                                let _ = self.handle_dialog(session.as_deref());
                            }
                            Incoming::Event
                        }
                        Frame::Response { id, result } => Incoming::Response { id, result },
                        Frame::Ignored => Incoming::Ignored,
                    });
                }
                Ok(Message::Close(_)) => {
                    self.dead = true;
                    return Err(Fail::new("the browser closed the connection"));
                }
                Ok(
                    Message::Binary(_) | Message::Ping(_) | Message::Pong(_) | Message::Frame(_),
                ) => {}
                Err(tungstenite::Error::Io(error))
                    if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
                Err(error) => {
                    self.dead = true;
                    return Err(Fail::new(error.to_string()));
                }
            }
        }
    }

    fn handle_dialog(&mut self, session_id: Option<&str>) -> Result<(), Fail> {
        let id = self.next_id;
        self.next_id += 1;
        self.send(
            id,
            "Page.handleJavaScriptDialog",
            &json!({"accept": false}),
            session_id,
        )
    }

    fn discard_events(&mut self, method: &str, session_id: Option<&str>) {
        self.events
            .retain(|event| !(event.method == method && event.session_id.as_deref() == session_id));
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        let _ = self.socket.close(None);
        if let Some(group) = &self.group {
            let _ = group.kill();
        }
        if let Ok(mut child) = self.child.lock() {
            let _ = child.kill();
            let _ = child.wait();
        }
        let _ = std::fs::remove_dir_all(&self.profile);
    }
}

#[cfg(target_os = "linux")]
fn running_as_root() -> bool {
    use std::os::unix::fs::MetadataExt as _;
    std::fs::metadata("/proc/self").is_ok_and(|metadata| metadata.uid() == 0)
}

#[cfg(not(target_os = "linux"))]
fn running_as_root() -> bool {
    false
}

fn classify_frame(value: Value, requests: &mut HashMap<String, String>) -> Frame {
    if let Some(id) = value.get("id").and_then(Value::as_u64) {
        if let Some(error) = value.get("error") {
            let message = error
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("protocol error");
            return Frame::Response {
                id,
                result: Err(Fail::new(message)),
            };
        }
        let result = value.get("result").cloned().unwrap_or(Value::Null);
        return Frame::Response {
            id,
            result: Ok(result),
        };
    }
    let Some(method) = value
        .get("method")
        .and_then(Value::as_str)
        .map(str::to_owned)
    else {
        return Frame::Ignored;
    };
    let params = value.get("params").cloned().unwrap_or(Value::Null);
    let session_id = value
        .get("sessionId")
        .and_then(Value::as_str)
        .map(str::to_owned);
    if method == "Network.requestWillBeSent"
        && let (Some(request_id), Some(url)) = (
            params.get("requestId").and_then(Value::as_str),
            params.pointer("/request/url").and_then(Value::as_str),
        )
    {
        requests.insert(request_id.to_owned(), url.to_owned());
    }
    Frame::Event(Event {
        method,
        params,
        session_id,
    })
}

fn parse_active_port(text: &str) -> Option<(u16, String)> {
    let mut lines = text.lines();
    let port: u16 = lines.next()?.trim().parse().ok()?;
    let path = lines.next()?.trim();
    if path.is_empty() {
        return None;
    }
    Some((port, path.to_owned()))
}

fn fresh_profile() -> Result<PathBuf, Fail> {
    let base = std::env::temp_dir();
    for _ in 0..100 {
        let path = base.join(format!(
            "distill-x100-{}-{}",
            std::process::id(),
            rand::random::<u64>()
        ));
        match std::fs::create_dir(&path) {
            Ok(()) => return Ok(path),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.into()),
        }
    }
    Err(Fail::new("could not make a temporary browser profile"))
}

fn connect(
    child: &Mutex<Child>,
    profile: &Path,
) -> Result<tungstenite::WebSocket<TcpStream>, Fail> {
    let active = profile.join("DevToolsActivePort");
    let deadline = Instant::now() + LAUNCH_TIMEOUT;
    loop {
        if let Ok(text) = std::fs::read_to_string(&active)
            && let Some((port, path)) = parse_active_port(&text)
        {
            return connect_websocket(port, &path);
        }
        if let Some(status) = child
            .lock()
            .map_err(|_| Fail::new("the browser process lock was poisoned"))?
            .try_wait()?
        {
            return Err(Fail::new(format!(
                "the browser exited before it was ready ({status})"
            )));
        }
        if Instant::now() >= deadline {
            return Err(Fail::new(
                "the browser did not open a DevTools port in 20 s",
            ));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// A screenshot of a full page at dpr 3 is larger than tungstenite's default
/// 16 MiB frame and 64 MiB message limits, so the driver sets no limit.
fn websocket_config() -> WebSocketConfig {
    WebSocketConfig::default()
        .max_message_size(None)
        .max_frame_size(None)
}

fn connect_websocket(port: u16, path: &str) -> Result<tungstenite::WebSocket<TcpStream>, Fail> {
    let stream = TcpStream::connect(("127.0.0.1", port))?;
    stream.set_nodelay(true)?;
    stream.set_write_timeout(Some(Duration::from_secs(10)))?;
    stream.set_read_timeout(Some(HANDSHAKE_TIMEOUT))?;
    let url = format!("ws://127.0.0.1:{port}{path}");
    let (socket, _) =
        tungstenite::client::client_with_config(url.as_str(), stream, Some(websocket_config()))
            .map_err(|error| Fail::new(format!("could not connect to the browser: {error}")))?;
    socket.get_ref().set_read_timeout(Some(READ_TIMEOUT))?;
    Ok(socket)
}

/// One tab, with the page, runtime and network domains enabled.
pub struct Page<'a> {
    browser: &'a mut Browser,
    session_id: String,
    target_id: String,
    context_id: String,
    deadline: Option<Instant>,
    dpr: f64,
    mobile: bool,
    touch: bool,
}

impl<'a> Page<'a> {
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// Caps every command of this page at `deadline`, so a page whose main
    /// thread stopped answering cannot hold the whole run.
    pub fn set_deadline(&mut self, deadline: Instant) {
        self.deadline = Some(deadline);
    }

    pub fn deadline_passed(&self) -> bool {
        self.deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
    }

    fn remaining(&self) -> Option<Duration> {
        self.deadline
            .map(|deadline| deadline.saturating_duration_since(Instant::now()))
    }

    /// Sleeps for this page, stopping at its viewport deadline.
    pub fn sleep(&self, duration: Duration) -> Result<(), Fail> {
        sleep_within(duration, self.deadline)
    }

    fn timeout_until(&self, deadline: Instant) -> Result<Duration, Fail> {
        time_left_at(deadline, self.deadline, Instant::now())
    }

    fn call(&mut self, method: &str, params: Value) -> Result<Value, Fail> {
        let timeout = match self.remaining() {
            Some(remaining) if remaining.is_zero() => return Err(Fail::new(VIEWPORT_STOPPED)),
            Some(remaining) => remaining.min(CALL_TIMEOUT),
            None => CALL_TIMEOUT,
        };
        self.browser
            .call_with_timeout(method, params, Some(&self.session_id), timeout)
    }

    /// Emulates one screen size, its pixel density and touch support.
    pub fn set_viewport(
        &mut self,
        width: u32,
        height: u32,
        dpr: f64,
        mobile: bool,
        touch: bool,
    ) -> Result<(), Fail> {
        self.dpr = dpr;
        self.mobile = mobile;
        self.touch = touch;
        self.apply_metrics(width, height)?;
        self.call(
            "Emulation.setTouchEmulationEnabled",
            json!({"enabled": touch, "maxTouchPoints": 1}),
        )?;
        Ok(())
    }

    /// Changes the size and keeps the pixel density, without reloading.
    pub fn resize(&mut self, width: u32, height: u32) -> Result<(), Fail> {
        self.apply_metrics(width, height)
    }

    fn apply_metrics(&mut self, width: u32, height: u32) -> Result<(), Fail> {
        self.call(
            "Emulation.setDeviceMetricsOverride",
            json!({
                "width": width,
                "height": height,
                "deviceScaleFactor": self.dpr,
                "mobile": self.mobile,
            }),
        )?;
        Ok(())
    }

    /// Runs `source` before every document in this tab loads.
    pub fn add_init_script(&mut self, source: &str) -> Result<(), Fail> {
        self.call(
            "Page.addScriptToEvaluateOnNewDocument",
            json!({"source": source}),
        )?;
        Ok(())
    }

    /// Navigates and waits for the load event within one timeout.
    pub fn goto(&mut self, url: &str, timeout_ms: u64) -> Result<(), Fail> {
        let deadline = Instant::now() + Duration::from_millis(timeout_ms);
        let session = self.session_id.clone();
        self.browser
            .discard_events("Page.loadEventFired", Some(&session));
        let navigate_timeout = self.timeout_until(deadline)?;
        let response = self.browser.call_with_timeout(
            "Page.navigate",
            json!({"url": url}),
            Some(&self.session_id),
            navigate_timeout,
        )?;
        if let Some(error) = response.get("errorText").and_then(Value::as_str) {
            return Err(Fail::new(error.to_owned()));
        }
        // A same-document navigation (a hash) has no loader and fires no load.
        if response.get("loaderId").and_then(Value::as_str).is_none() {
            return Ok(());
        }
        let wait = self.timeout_until(deadline)?;
        self.browser
            .wait_event("Page.loadEventFired", Some(&session), wait)
            .map(|_| ())
            .map_err(|error| Fail::new(format!("could not open {url}: {}", error.message)))
    }

    /// Runs an expression and returns its value; a thrown exception is a failure.
    /// Upstream `page.evaluate` has no timeout of its own: it waits until the
    /// viewport cap stops the page.
    pub fn evaluate(&mut self, expression: &str) -> Result<Value, Fail> {
        let timeout = evaluate_timeout(self.remaining())?;
        let response = self.browser.call_with_timeout(
            "Runtime.evaluate",
            json!({
                "expression": expression,
                "awaitPromise": true,
                "returnByValue": true,
            }),
            Some(&self.session_id),
            timeout,
        )?;
        if let Some(details) = response.get("exceptionDetails") {
            let description = details
                .pointer("/exception/description")
                .and_then(Value::as_str)
                .or_else(|| details.get("text").and_then(Value::as_str))
                .unwrap_or("the page threw an exception");
            return Err(Fail::new(description.to_owned()));
        }
        Ok(response
            .get("result")
            .and_then(|result| result.get("value"))
            .cloned()
            .unwrap_or(Value::Null))
    }

    /// Calls a JavaScript function with spread arguments.
    pub fn call_function(&mut self, source: &str, args: &Value) -> Result<Value, Fail> {
        let args = match args {
            Value::Array(values) => values
                .iter()
                .map(Value::to_string)
                .collect::<Vec<_>>()
                .join(","),
            Value::Null => String::new(),
            other => other.to_string(),
        };
        self.evaluate(&format!("({source})({args})"))
    }

    /// Captures a PNG of the viewport or the whole document.
    pub fn screenshot(&mut self, full_page: bool) -> Result<Vec<u8>, Fail> {
        let mut params = json!({"format": "png"});
        if full_page {
            let metrics = self.call("Page.getLayoutMetrics", Value::Null)?;
            let size = metrics
                .get("cssContentSize")
                .or_else(|| metrics.get("contentSize"));
            let width = size
                .and_then(|size| size.get("width"))
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            let height = size
                .and_then(|size| size.get("height"))
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            if let Some(object) = params.as_object_mut() {
                object.insert("captureBeyondViewport".to_owned(), Value::Bool(true));
                object.insert(
                    "clip".to_owned(),
                    json!({
                        "x": 0.0,
                        "y": 0.0,
                        "width": width,
                        "height": height,
                        "scale": 1.0,
                    }),
                );
            }
        }
        self.capture(params)
    }

    /// Captures a PNG of a rectangle at the top of the page, in CSS pixels.
    pub fn screenshot_clip(&mut self, width: f64, height: f64) -> Result<Vec<u8>, Fail> {
        self.capture(json!({
            "format": "png",
            "captureBeyondViewport": true,
            "clip": {"x": 0.0, "y": 0.0, "width": width, "height": height, "scale": 1.0},
        }))
    }

    fn capture(&mut self, params: Value) -> Result<Vec<u8>, Fail> {
        let response = self.call("Page.captureScreenshot", params)?;
        let data = response
            .get("data")
            .and_then(Value::as_str)
            .ok_or_else(|| Fail::new("the browser did not return a screenshot"))?;
        base64::engine::general_purpose::STANDARD
            .decode(data)
            .map_err(|error| Fail::new(format!("could not read the screenshot: {error}")))
    }

    pub fn click(&mut self, selector: &str) -> Result<(), Fail> {
        let (x, y) = self.element_center(selector)?;
        self.mouse("mouseMoved", x, y, None)?;
        self.mouse("mousePressed", x, y, Some(1))?;
        self.mouse("mouseReleased", x, y, Some(1))?;
        Ok(())
    }

    pub fn dblclick(&mut self, selector: &str) -> Result<(), Fail> {
        let (x, y) = self.element_center(selector)?;
        self.mouse("mouseMoved", x, y, None)?;
        self.mouse("mousePressed", x, y, Some(1))?;
        self.mouse("mouseReleased", x, y, Some(1))?;
        self.mouse("mousePressed", x, y, Some(2))?;
        self.mouse("mouseReleased", x, y, Some(2))?;
        Ok(())
    }

    pub fn hover(&mut self, selector: &str) -> Result<(), Fail> {
        let (x, y) = self.element_center(selector)?;
        self.mouse("mouseMoved", x, y, None)
    }

    /// Taps the centre of an element with a touch event.
    pub fn tap(&mut self, selector: &str) -> Result<(), Fail> {
        let (x, y) = self.element_center(selector)?;
        if !self.touch {
            self.call(
                "Emulation.setTouchEmulationEnabled",
                json!({"enabled": true, "maxTouchPoints": 1}),
            )?;
            self.touch = true;
        }
        let point = json!([{"x": x, "y": y, "radiusX": 1, "radiusY": 1, "force": 1}]);
        self.call(
            "Input.dispatchTouchEvent",
            json!({"type": "touchStart", "touchPoints": point}),
        )?;
        self.call(
            "Input.dispatchTouchEvent",
            json!({"type": "touchEnd", "touchPoints": []}),
        )?;
        Ok(())
    }

    /// Focuses the field, clears it, inserts the text and fires input and change.
    pub fn fill(&mut self, selector: &str, value: &str) -> Result<(), Fail> {
        if !self.wait_for_selector(selector, ACTION_TIMEOUT_MS) {
            return Err(Fail::new(format!("no element matches {selector}")));
        }
        let focus = selector_expression(
            selector,
            "el.focus(); if ('value' in el) el.value = ''; else el.textContent = ''; return true;",
        );
        if self.evaluate(&focus)? != Value::Bool(true) {
            return Err(Fail::new(format!("no element matches {selector}")));
        }
        self.call("Input.insertText", json!({"text": value}))?;
        let events = selector_expression(
            selector,
            "el.dispatchEvent(new Event('input', {bubbles: true})); el.dispatchEvent(new Event('change', {bubbles: true})); return true;",
        );
        self.evaluate(&events)?;
        Ok(())
    }

    /// Sends one key down and up, with any `+` modifiers held around it.
    pub fn press(&mut self, key: &str) -> Result<(), Fail> {
        let (modifiers, base) = match key.rsplit_once('+') {
            Some((head, tail)) if !tail.is_empty() => {
                let mut modifiers = Vec::new();
                for name in head.split('+') {
                    let (flag, spec) = modifier_spec(name)
                        .ok_or_else(|| Fail::new(format!("unknown key {key}")))?;
                    modifiers.push((flag, spec));
                }
                (modifiers, tail)
            }
            _ => (Vec::new(), key),
        };
        let mut spec = key_spec(base).ok_or_else(|| Fail::new(format!("unknown key {key}")))?;
        let mut flags = 0;
        for (flag, modifier) in &modifiers {
            flags |= flag;
            let mut modifier = modifier.clone();
            modifier.modifiers = flags;
            self.dispatch_key("keyDown", &modifier)?;
        }
        spec.modifiers = flags;
        self.dispatch_key("keyDown", &spec)?;
        self.dispatch_key("keyUp", &spec)?;
        for (flag, modifier) in modifiers.iter().rev() {
            flags &= !flag;
            let mut modifier = modifier.clone();
            modifier.modifiers = flags;
            self.dispatch_key("keyUp", &modifier)?;
        }
        Ok(())
    }

    /// Types text one character at a time.
    pub fn type_text(&mut self, text: &str, delay_ms: u64) -> Result<(), Fail> {
        for character in text.chars() {
            self.press(&character.to_string())?;
            if delay_ms > 0 {
                self.sleep(Duration::from_millis(delay_ms))?;
            }
        }
        Ok(())
    }

    /// Polls for a selector until the timeout ends.
    pub fn wait_for_selector(&mut self, selector: &str, timeout_ms: u64) -> bool {
        let Ok(quoted) = serde_json::to_string(selector) else {
            return false;
        };
        let expression = format!(
            "(() => {{ {SELECTOR_JS}\nreturn x100Find(document, {quoted}).some({VISIBLE_JS}); }})()"
        );
        let mut deadline = Instant::now() + Duration::from_millis(timeout_ms);
        if let Some(page_deadline) = self.deadline {
            deadline = deadline.min(page_deadline);
        }
        loop {
            if matches!(self.evaluate(&expression), Ok(Value::Bool(true))) {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            if self.sleep(Duration::from_millis(50)).is_err() {
                return false;
            }
        }
    }

    /// Scrolls to the top, the bottom or a pixel offset.
    pub fn scroll(&mut self, to: &Value) -> Result<(), Fail> {
        self.evaluate(&scroll_expression(to))?;
        Ok(())
    }

    /// Drains the events of this tab and turns the ones that matter into problems.
    pub fn take_problems(&mut self) -> Vec<PageProblem> {
        let session = self.session_id.clone();
        let events = self.browser.take_events(Some(&session));
        let mut problems = Vec::new();
        for event in events {
            match event.method.as_str() {
                "Runtime.consoleAPICalled" => {
                    if let Some(problem) = runtime_console_problem(&event.params) {
                        problems.push(problem);
                    }
                }
                "Log.entryAdded" => {
                    if let Some(problem) = log_problem(&event.params) {
                        problems.push(problem);
                    }
                }
                "Runtime.exceptionThrown" => {
                    problems.push(PageProblem {
                        kind: "pageerror",
                        text: exception_text(&event.params),
                    });
                }
                "Network.loadingFailed" => {
                    let error = event
                        .params
                        .get("errorText")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    if !error.contains("ERR_ABORTED") {
                        let url = truncate_url(
                            event
                                .params
                                .get("requestId")
                                .and_then(Value::as_str)
                                .and_then(|id| self.browser.requests.get(id))
                                .map(String::as_str)
                                .unwrap_or(""),
                        );
                        problems.push(PageProblem {
                            kind: "requestfailed",
                            text: format!("{url} {error}").trim().to_owned(),
                        });
                    }
                }
                "Network.responseReceived" => {
                    let response = event.params.get("response");
                    let status = response
                        .and_then(|response| response.get("status"))
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    let url = response
                        .and_then(|response| response.get("url"))
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    if status >= 400 && !is_favicon(url) {
                        problems.push(http_problem(status, url));
                    }
                }
                _ => {}
            }
        }
        problems
    }

    fn element_center(&mut self, selector: &str) -> Result<(f64, f64), Fail> {
        if !self.wait_for_selector(selector, ACTION_TIMEOUT_MS) {
            return Err(Fail::new(format!("no element matches {selector}")));
        }
        let expression = selector_expression(
            selector,
            "el.scrollIntoView({block: 'center', inline: 'center'}); const r = el.getBoundingClientRect(); return [r.left + r.width / 2, r.top + r.height / 2];",
        );
        let value = self.evaluate(&expression)?;
        let x = value
            .as_array()
            .and_then(|point| point.first())
            .and_then(Value::as_f64);
        let y = value
            .as_array()
            .and_then(|point| point.get(1))
            .and_then(Value::as_f64);
        match (x, y) {
            (Some(x), Some(y)) => Ok((x, y)),
            _ => Err(Fail::new(format!("no element matches {selector}"))),
        }
    }

    fn mouse(&mut self, kind: &str, x: f64, y: f64, clicks: Option<u32>) -> Result<(), Fail> {
        let moving = kind == "mouseMoved";
        let mut params = json!({
            "type": kind,
            "x": x,
            "y": y,
            "button": if moving { "none" } else { "left" },
            "buttons": if moving { 0 } else { 1 },
        });
        if let Some(clicks) = clicks
            && let Some(object) = params.as_object_mut()
        {
            object.insert("clickCount".to_owned(), Value::from(clicks));
        }
        self.call("Input.dispatchMouseEvent", params)?;
        Ok(())
    }

    fn dispatch_key(&mut self, kind: &str, spec: &KeySpec) -> Result<(), Fail> {
        let mut params = json!({
            "type": kind,
            "key": spec.key,
            "code": spec.code,
            "windowsVirtualKeyCode": spec.key_code,
            "nativeVirtualKeyCode": spec.key_code,
            "modifiers": spec.modifiers,
        });
        if kind == "keyDown"
            && spec.modifiers & 0b0111 == 0
            && let Some(text) = &spec.text
            && let Some(object) = params.as_object_mut()
        {
            object.insert("text".to_owned(), Value::from(text.clone()));
        }
        self.call("Input.dispatchKeyEvent", params)?;
        Ok(())
    }
}

impl Drop for Page<'_> {
    fn drop(&mut self) {
        if !self.browser.is_connected() {
            return;
        }
        let timeout = drop_timeout(self.deadline);
        let _ = self.browser.call_with_timeout(
            "Target.closeTarget",
            json!({"targetId": self.target_id}),
            None,
            timeout,
        );
        let _ = self.browser.call_with_timeout(
            "Target.disposeBrowserContext",
            json!({"browserContextId": self.context_id}),
            None,
            timeout,
        );
    }
}

/// The expression upstream's scroll step evaluates: `top` and `bottom` are
/// special, anything else goes through `Number`, so a non-number becomes NaN
/// and `scrollTo` ignores it instead of the step failing.
fn scroll_expression(to: &Value) -> String {
    match to {
        Value::String(text) if text == "top" => "window.scrollTo(0, 0); true".to_owned(),
        Value::String(text) if text == "bottom" => {
            "window.scrollTo(0, document.documentElement.scrollHeight); true".to_owned()
        }
        other => format!("window.scrollTo(0, Number({other})); true"),
    }
}

/// What an evaluate may wait: the rest of the viewport deadline, not the
/// shorter command cap, because upstream's `page.evaluate` has no own timeout.
fn evaluate_timeout(remaining: Option<Duration>) -> Result<Duration, Fail> {
    match remaining {
        Some(remaining) if remaining.is_zero() => Err(Fail::new(VIEWPORT_STOPPED)),
        Some(remaining) => Ok(remaining),
        None => Ok(CALL_TIMEOUT),
    }
}

/// What a page close may wait: the viewport deadline when less, never more
/// than [`DROP_TIMEOUT`].
fn drop_timeout(deadline: Option<Instant>) -> Duration {
    match deadline {
        Some(deadline) => deadline
            .saturating_duration_since(Instant::now())
            .min(DROP_TIMEOUT),
        None => DROP_TIMEOUT,
    }
}

/// The selector forms the embedded skills use, resolved inside the page because
/// Playwright's engines are not available here: `text=` (quoted is an exact
/// match, unquoted a trimmed case-insensitive substring), `css=`, `xpath=`,
/// `id=`, `data-testid=`, `:has-text(...)` and `>>` chaining. Anything else is
/// a CSS selector.
const VISIBLE_JS: &str = r#"((el) => {
  const style = getComputedStyle(el);
  if (style.display === 'none' || style.visibility === 'hidden' || style.visibility === 'collapse') return false;
  const box = el.getBoundingClientRect();
  return box.width > 0 && box.height > 0;
})"#;
const SELECTOR_JS: &str = r#"function x100Find(root, selector) {
  const normalize = (value) => String(value == null ? '' : value).replace(/\s+/g, ' ').trim();
  const unquote = (value) => {
    const trimmed = String(value).trim();
    if (trimmed.length >= 2) {
      const first = trimmed[0];
      const last = trimmed[trimmed.length - 1];
      if ((first === '"' && last === '"') || (first === '\'' && last === '\'')) {
        return { text: trimmed.slice(1, -1), exact: true };
      }
    }
    return { text: trimmed, exact: false };
  };
  const textMatches = (element, argument) => {
    const { text, exact } = unquote(argument);
    const shown = normalize(
      element.tagName === 'INPUT' && /^(button|submit|reset)$/i.test(element.type)
        ? element.value
        : (element.innerText || element.textContent || '')
    );
    return exact ? shown === text : shown.toLowerCase().includes(text.toLowerCase());
  };
  const deepest = (elements) =>
    elements.filter((element) => !Array.from(element.children).some((child) => elements.includes(child)));
  const within = (root, css) => {
    try {
      return Array.from(root.querySelectorAll(css));
    } catch {
      return [];
    }
  };
  const byAttribute = (root, name, value) =>
    within(root, '*').filter((element) => element.getAttribute(name) === value);
  const byXpath = (root, expression) => {
    const document_ = root.nodeType === 9 ? root : root.ownerDocument;
    try {
      const result = document_.evaluate(expression, root, null, XPathResult.ORDERED_NODE_SNAPSHOT_TYPE, null);
      const nodes = [];
      for (let index = 0; index < result.snapshotLength; index += 1) {
        const node = result.snapshotItem(index);
        if (node && node.nodeType === 1) nodes.push(node);
      }
      return nodes;
    } catch {
      return [];
    }
  };
  const query = (root, part) => {
    const raw = part.trim();
    if (raw === '') return [];
    if (raw.startsWith('text=')) {
      const argument = raw.slice(5);
      return deepest(within(root, '*').filter((element) => textMatches(element, argument)));
    }
    if (raw.startsWith('css=')) return within(root, raw.slice(4));
    if (raw.startsWith('xpath=')) return byXpath(root, raw.slice(6));
    if (raw.startsWith('id=')) return byAttribute(root, 'id', raw.slice(3));
    if (raw.startsWith('data-testid=')) return byAttribute(root, 'data-testid', raw.slice('data-testid='.length));
    const hasText = raw.lastIndexOf(':has-text(');
    if (hasText !== -1 && raw.endsWith(')')) {
      const base = raw.slice(0, hasText).trim() || '*';
      const argument = raw.slice(hasText + ':has-text('.length, -1);
      return within(root, base).filter((element) => textMatches(element, argument));
    }
    return within(root, raw);
  };
  const split = (value) => {
    const parts = [];
    let depth = 0;
    let quote = null;
    let start = 0;
    for (let index = 0; index < value.length; index += 1) {
      const character = value[index];
      if (quote) {
        if (character === '\\') index += 1;
        else if (character === quote) quote = null;
        continue;
      }
      if (character === '"' || character === '\'') quote = character;
      else if (character === '(') depth += 1;
      else if (character === ')') depth = Math.max(0, depth - 1);
      else if (character === '>' && value[index + 1] === '>' && depth === 0) {
        parts.push(value.slice(start, index));
        index += 1;
        start = index + 1;
      }
    }
    parts.push(value.slice(start));
    return parts;
  };
  let current = [root];
  for (const part of split(selector)) {
    const next = [];
    for (const base of current) next.push(...query(base, part));
    current = next;
    if (current.length === 0) return [];
  }
  return current;
}"#;

fn selector_expression(selector: &str, body: &str) -> String {
    let quoted = serde_json::to_string(selector).unwrap_or_else(|_| "\"\"".to_owned());
    format!(
        "(() => {{ {SELECTOR_JS}\nconst el = x100Find(document, {quoted})[0]; if (!el) return null; {body} }})()"
    )
}

#[derive(Clone)]
struct KeySpec {
    key: String,
    code: String,
    key_code: u32,
    text: Option<String>,
    modifiers: u32,
}

fn modifier_spec(name: &str) -> Option<(u32, KeySpec)> {
    let (flag, key, code, key_code) = match name {
        "Alt" => (1, "Alt", "AltLeft", 18),
        "Control" | "Ctrl" => (2, "Control", "ControlLeft", 17),
        "Meta" | "Command" => (4, "Meta", "MetaLeft", 91),
        "Shift" => (8, "Shift", "ShiftLeft", 16),
        _ => return None,
    };
    Some((
        flag,
        KeySpec {
            key: key.to_owned(),
            code: code.to_owned(),
            key_code,
            text: None,
            modifiers: 0,
        },
    ))
}

fn key_spec(key: &str) -> Option<KeySpec> {
    let (key, code, key_code, text) = match key {
        "Enter" => ("Enter", "Enter", 13, Some("\r")),
        "Tab" => ("Tab", "Tab", 9, None),
        "Escape" => ("Escape", "Escape", 27, None),
        "ArrowUp" => ("ArrowUp", "ArrowUp", 38, None),
        "ArrowDown" => ("ArrowDown", "ArrowDown", 40, None),
        "ArrowLeft" => ("ArrowLeft", "ArrowLeft", 37, None),
        "ArrowRight" => ("ArrowRight", "ArrowRight", 39, None),
        "Backspace" => ("Backspace", "Backspace", 8, None),
        "Delete" => ("Delete", "Delete", 46, None),
        "Home" => ("Home", "Home", 36, None),
        "End" => ("End", "End", 35, None),
        "PageUp" => ("PageUp", "PageUp", 33, None),
        "PageDown" => ("PageDown", "PageDown", 34, None),
        "Space" => (" ", "Space", 32, Some(" ")),
        other if other.len() >= 2 && other.starts_with('F') => {
            let number: u32 = other[1..].parse().ok()?;
            if !(1..=12).contains(&number) {
                return None;
            }
            (other, other, 111 + number, None)
        }
        other => {
            let mut characters = other.chars();
            let character = characters.next()?;
            if characters.next().is_some() {
                return None;
            }
            let text = character.to_string();
            let (code, key_code) = character_key(character);
            return Some(KeySpec {
                key: text.clone(),
                code,
                key_code,
                text: Some(text),
                modifiers: 0,
            });
        }
    };
    Some(KeySpec {
        key: key.to_owned(),
        code: code.to_owned(),
        key_code,
        text: text.map(str::to_owned),
        modifiers: 0,
    })
}

/// The DOM code and the Windows virtual key code Chrome expects for one
/// character. `character as u32` is wrong for punctuation: `%` is Digit5 (53),
/// not 37 (ArrowLeft).
fn character_key(character: char) -> (String, u32) {
    if character.is_ascii_alphabetic() {
        return (
            format!("Key{}", character.to_ascii_uppercase()),
            u32::from(character.to_ascii_uppercase()),
        );
    }
    if character.is_ascii_digit() {
        return (format!("Digit{character}"), u32::from(character));
    }
    let (code, key_code) = match character {
        ' ' => ("Space", 32),
        '`' | '~' => ("Backquote", 192),
        '-' | '_' => ("Minus", 189),
        '=' | '+' => ("Equal", 187),
        '[' | '{' => ("BracketLeft", 219),
        ']' | '}' => ("BracketRight", 221),
        '\\' | '|' => ("Backslash", 220),
        ';' | ':' => ("Semicolon", 186),
        '\'' | '"' => ("Quote", 222),
        ',' | '<' => ("Comma", 188),
        '.' | '>' => ("Period", 190),
        '/' | '?' => ("Slash", 191),
        '!' => ("Digit1", 49),
        '@' => ("Digit2", 50),
        '#' => ("Digit3", 51),
        '$' => ("Digit4", 52),
        '%' => ("Digit5", 53),
        '^' => ("Digit6", 54),
        '&' => ("Digit7", 55),
        '*' => ("Digit8", 56),
        '(' => ("Digit9", 57),
        ')' => ("Digit0", 48),
        _ => ("", 0),
    };
    (code.to_owned(), key_code)
}

/// One problem the page showed while it was being driven.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageProblem {
    pub kind: &'static str,
    pub text: String,
}

fn console_text(params: &Value) -> String {
    params
        .get("args")
        .and_then(Value::as_array)
        .map(|args| {
            args.iter()
                .filter_map(remote_text)
                .collect::<Vec<_>>()
                .join(" ")
        })
        .unwrap_or_default()
}

fn remote_text(value: &Value) -> Option<String> {
    if let Some(text) = value.get("value").and_then(Value::as_str) {
        return Some(text.to_owned());
    }
    if let Some(description) = value.get("description").and_then(Value::as_str) {
        return Some(description.to_owned());
    }
    value.get("value").map(Value::to_string)
}

fn is_favicon(url: &str) -> bool {
    url.contains("favicon.ico")
}

fn runtime_console_problem(params: &Value) -> Option<PageProblem> {
    if params.get("type").and_then(Value::as_str) != Some("error") {
        return None;
    }
    let text = console_text(params);
    (!text.starts_with("Failed to load resource")).then_some(PageProblem {
        kind: "console",
        text,
    })
}

fn log_problem(params: &Value) -> Option<PageProblem> {
    let entry = params.get("entry")?;
    if entry.get("level").and_then(Value::as_str) != Some("error") {
        return None;
    }
    let text = entry.get("text").and_then(Value::as_str)?;
    if text.starts_with("Failed to load resource") {
        return None;
    }
    Some(PageProblem {
        kind: "console",
        text: text.to_owned(),
    })
}

fn exception_text(params: &Value) -> String {
    let details = params.get("exceptionDetails");
    let description = details
        .and_then(|details| details.pointer("/exception/description"))
        .and_then(Value::as_str)
        .or_else(|| {
            details
                .and_then(|details| details.get("text"))
                .and_then(Value::as_str)
        })
        .unwrap_or("the page threw an error");
    // Upstream reports `error.message`, which is the first line without the name.
    let line = description.lines().next().unwrap_or(description);
    let line = line.strip_prefix("Uncaught ").unwrap_or(line);
    match line.split_once(": ") {
        Some((name, message)) if name.ends_with("Error") => message.to_owned(),
        _ => line.to_owned(),
    }
}

/// The pid encoded in a `distill-x100-<pid>-<rand>` profile directory name.
pub(crate) fn profile_pid(name: &str) -> Option<u32> {
    let rest = name.strip_prefix("distill-x100-")?;
    let (pid, _) = rest.split_once('-')?;
    pid.parse().ok()
}

/// True when `name` is one of our profile dirs and the pid that created it is gone.
fn stale_profile(name: &str, alive: impl Fn(u32) -> bool) -> bool {
    profile_pid(name).is_some_and(|pid| !alive(pid))
}

/// True when the command's executable looks like a Chrome-family browser or
/// one of its helpers. Used so a recycled --user-data-dir argument on an
/// unrelated process is never signalled.
fn is_browser_command(command: &str) -> bool {
    let executable = command.split(" --").next().unwrap_or(command).trim();
    let name = std::path::Path::new(executable)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(executable);
    name == "Google Chrome"
        || name.starts_with("Google Chrome Helper")
        || name == "Chromium"
        || name == "chrome"
        || name == "chrome_crashpad_handler"
        || name.starts_with("Microsoft Edge")
        || name.starts_with("Brave Browser")
}

/// Kill Chrome processes left behind by a run that was SIGKILLed and remove
/// their profile dirs. Only the exact `--user-data-dir=<tmp>/distill-x100-<pid>-*`
/// pattern with a dead pid matches.
pub fn cleanup_orphan_browsers() {
    #[cfg(unix)]
    {
        if !distill_tty_utils::kept_resources::registry_healthy() {
            return;
        }
        const PREFIX: &str = "--user-data-dir=";
        let Ok(output) = Command::new("ps").args(["-axo", "pid=,command="]).output() else {
            return;
        };
        let temp = std::env::temp_dir();
        let text = String::from_utf8_lossy(&output.stdout);
        let mut stale_profiles = Vec::new();
        for line in text.lines() {
            let line = line.trim_start();
            let Some((pid, command)) = line.split_once(char::is_whitespace) else {
                continue;
            };
            let Ok(pid) = pid.parse::<u32>() else {
                continue;
            };
            let Some(dir) = command
                .split_whitespace()
                .find_map(|arg| arg.strip_prefix(PREFIX))
            else {
                continue;
            };
            let path = Path::new(dir);
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if path.parent().is_none_or(|parent| parent != temp)
                || !stale_profile(name, pid_alive)
                || !is_browser_command(command)
                || distill_tty_utils::kept_resources::pid_is_kept(pid)
            {
                continue;
            }
            let Some(start) = distill_tty_utils::process_start_time_secs(pid) else {
                continue;
            };
            if distill_tty_utils::process_start_time_secs(pid) != Some(start) {
                continue;
            }
            // SAFETY: plain libc call; an ESRCH is the benign race we expect.
            unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) };
            stale_profiles.push(path.to_path_buf());
        }
        for path in stale_profiles {
            let _ = std::fs::remove_dir_all(path);
        }
    }
}

#[cfg(unix)]
fn pid_alive(pid: u32) -> bool {
    // SAFETY: plain libc call with no pointers.
    let result = unsafe { libc::kill(pid as libc::pid_t, 0) };
    result == 0 || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn profile_pid_parses_only_our_profile_names() {
        assert_eq!(profile_pid("distill-x100-4242-99"), Some(4242));
        assert_eq!(profile_pid("distill-x100-42-0"), Some(42));
        assert_eq!(profile_pid("distill-x100-abc-1"), None);
        assert_eq!(profile_pid("distill-x100-42"), None);
        assert_eq!(profile_pid("other-x100-42-1"), None);
        assert_eq!(profile_pid("distill-x100--42"), None);
    }

    #[test]
    fn stale_profile_only_matches_a_dead_creator() {
        assert!(stale_profile("distill-x100-4242-99", |_| false));
        assert!(!stale_profile("distill-x100-4242-99", |pid| pid == 4242));
        assert!(!stale_profile("not-a-profile", |_| false));
        assert!(stale_profile("distill-x100-4242-99-extra", |_| false));
    }

    #[test]
    fn active_port_needs_a_port_then_a_path() {
        assert_eq!(
            parse_active_port("9222\n/devtools/browser/abc\n"),
            Some((9222, "/devtools/browser/abc".to_owned()))
        );
        assert_eq!(
            parse_active_port("  0\n/devtools/browser/abc"),
            Some((0, "/devtools/browser/abc".to_owned()))
        );
        assert_eq!(parse_active_port("9222\n"), None);
        assert_eq!(parse_active_port("nope\n/devtools/browser/abc"), None);
        assert_eq!(parse_active_port("9222\n   \n"), None);
    }

    #[test]
    fn frames_route_by_id_and_events_keep_their_session() {
        let mut requests = HashMap::new();
        match classify_frame(json!({"id": 7, "result": {"ok": true}}), &mut requests) {
            Frame::Response {
                id,
                result: Ok(value),
            } => {
                assert_eq!(id, 7);
                assert_eq!(value, json!({"ok": true}));
            }
            _ => panic!("a result frame is a response"),
        }
        match classify_frame(
            json!({"id": 8, "error": {"code": -1, "message": "boom"}}),
            &mut requests,
        ) {
            Frame::Response {
                id,
                result: Err(failure),
            } => {
                assert_eq!(id, 8);
                assert_eq!(failure.message, "boom");
            }
            _ => panic!("an error frame is a failed response"),
        }
        match classify_frame(
            json!({"method": "Page.loadEventFired", "sessionId": "s1", "params": {"timestamp": 1}}),
            &mut requests,
        ) {
            Frame::Event(event) => {
                assert_eq!(event.method, "Page.loadEventFired");
                assert_eq!(event.session_id.as_deref(), Some("s1"));
            }
            _ => panic!("a method frame is an event"),
        }
        classify_frame(
            json!({"method": "Network.requestWillBeSent", "sessionId": "s1", "params": {"requestId": "r1", "request": {"url": "https://example.test/a"}}}),
            &mut requests,
        );
        assert_eq!(
            requests.get("r1").map(String::as_str),
            Some("https://example.test/a")
        );
        assert!(matches!(
            classify_frame(
                json!({"method": "Network.loadingFailed", "sessionId": "s1", "params": {"requestId": "r1", "errorText": "net::ERR_FAILED"}}),
                &mut requests
            ),
            Frame::Event(event) if event.method == "Network.loadingFailed"
        ));
        assert!(matches!(
            classify_frame(json!({"id": 1}), &mut requests),
            Frame::Response {
                id: 1,
                result: Ok(Value::Null)
            }
        ));
    }

    #[test]
    fn headless_chrome_takes_a_phone_screenshot_and_reports_console_errors() {
        let Some(path) = crate::shots::browser::find_browser() else {
            println!("no Chrome-family browser found; the browser test did not run");
            return;
        };
        let started = Instant::now();
        let mut browser =
            Browser::launch(&path, &LaunchOptions { sound: true }).expect("launch the browser");
        let mut page = browser.new_page().expect("open a tab");
        page.set_viewport(390, 844, 3.0, true, true)
            .expect("set the phone viewport");
        page.goto(
            "data:text/html,<h1 style=\"color:red\">hi</h1><script>console.error(\"boom\")</script>",
            20_000,
        )
        .expect("open the page");
        let shot = page.screenshot(false).expect("take a screenshot");
        assert_eq!(&shot[..8], &[137, 80, 78, 71, 13, 10, 26, 10]);
        let width = u32::from_be_bytes([shot[16], shot[17], shot[18], shot[19]]);
        let height = u32::from_be_bytes([shot[20], shot[21], shot[22], shot[23]]);
        assert_eq!((width, height), (1170, 2532));
        assert_eq!(
            page.evaluate("document.querySelector('h1').textContent")
                .expect("read the heading"),
            Value::from("hi")
        );
        let problems = page.take_problems();
        let console: Vec<&PageProblem> = problems
            .iter()
            .filter(|problem| problem.kind == "console" && problem.text.contains("boom"))
            .collect();
        assert_eq!(console.len(), 1, "{problems:?}");
        println!(
            "browser integration test took {} ms",
            started.elapsed().as_millis()
        );
    }

    #[test]
    fn playwright_selectors_click_the_elements_the_skills_name() {
        let Some(path) = crate::shots::browser::find_browser() else {
            println!("no Chrome-family browser found; the selector test did not run");
            return;
        };
        let temp = tempfile::tempdir().expect("tempdir");
        let file = temp.path().join("selectors.html");
        std::fs::write(
            &file,
            r#"<button id="up">Upgrade</button>
<button id="again" data-testid="shop">Again</button>
<button id="third">Third</button>
<button id="fourth">Fourth</button>
<div id="parent"><span id="chain">Chain Link</span></div>
<div id="hidden" style="display:none">Hidden</div>
<div id="invisible" style="visibility:hidden">Invisible</div>
<p id="state">none</p>
<script>
  for (const button of document.querySelectorAll('button')) {
    button.addEventListener('click', () => { document.getElementById('state').textContent = button.id; });
  }
  document.getElementById('chain').addEventListener('click', () => {
    document.getElementById('state').textContent = 'chain';
  });
  document.addEventListener('keydown', (event) => {
    document.getElementById('state').textContent = event.ctrlKey ? `ctrl+${event.key}` : event.key;
  });
</script>"#,
        )
        .expect("write page");
        let url = format!("file://{}", file.display());
        let mut browser =
            Browser::launch(&path, &LaunchOptions { sound: true }).expect("launch the browser");
        let mut page = browser.new_page().expect("open a tab");
        page.goto(&url, 10_000).expect("open the page");

        let state = |page: &mut Page<'_>| {
            page.evaluate("document.getElementById('state').textContent")
                .expect("read the state")
        };
        page.click("text=Upgrade").expect("text= click");
        assert_eq!(state(&mut page), Value::from("up"));
        page.click("id=again").expect("id= click");
        assert_eq!(state(&mut page), Value::from("again"));
        page.click("data-testid=shop").expect("data-testid= click");
        assert_eq!(state(&mut page), Value::from("again"));
        page.click("xpath=//button[@id='third']")
            .expect("xpath= click");
        assert_eq!(state(&mut page), Value::from("third"));
        page.click("css=#fourth").expect("css= click");
        assert_eq!(state(&mut page), Value::from("fourth"));
        page.click("button:has-text(\"Fourth\")")
            .expect(":has-text click");
        assert_eq!(state(&mut page), Value::from("fourth"));
        page.click("#parent >> text=Chain")
            .expect("chained text= click");
        assert_eq!(state(&mut page), Value::from("chain"));
        assert!(!page.wait_for_selector("text=Nowhere", 100));
        assert!(page.wait_for_selector("#fourth", 100));
        assert!(!page.wait_for_selector("#hidden", 100));
        assert!(!page.wait_for_selector("#invisible", 100));
        page.press("Control+a").expect("Control+a");
        assert_eq!(state(&mut page), Value::from("ctrl+a"));
        page.press("F5").expect("F5");
        assert_eq!(state(&mut page), Value::from("F5"));
        let error = page.click("text=Nowhere").expect_err("missing element");
        assert!(error.message.contains("text=Nowhere"), "{error:?}");
    }

    #[test]
    fn a_hash_goto_returns_without_waiting_for_a_load_event() {
        let Some(path) = crate::shots::browser::find_browser() else {
            println!("no Chrome-family browser found; the hash test did not run");
            return;
        };
        let temp = tempfile::tempdir().expect("tempdir");
        let file = temp.path().join("hash.html");
        std::fs::write(&file, "<div id=shop>shop</div><p>page</p>").expect("write page");
        let url = format!("file://{}", file.display());
        let mut browser =
            Browser::launch(&path, &LaunchOptions { sound: true }).expect("launch the browser");
        let mut page = browser.new_page().expect("open a tab");
        page.goto(&url, 10_000).expect("open the page");
        page.goto(&format!("{url}#shop"), 1_000)
            .expect("a hash change must not wait for load");
        assert_eq!(
            page.evaluate("location.hash").expect("read the hash"),
            Value::from("#shop")
        );
    }

    #[test]
    fn browser_log_errors_are_console_problems_with_the_upstream_filters() {
        let error = json!({"entry": {"level": "error", "text": "boom", "source": "network"}});
        assert_eq!(
            log_problem(&error),
            Some(PageProblem {
                kind: "console",
                text: "boom".to_owned()
            })
        );
        let resource = json!({"entry": {"level": "error", "text": "Failed to load resource: net::ERR_FILE_NOT_FOUND"}});
        assert_eq!(log_problem(&resource), None);
        let warning = json!({"entry": {"level": "warning", "text": "careful"}});
        assert_eq!(log_problem(&warning), None);
        let console = json!({"type": "error", "args": [{"value": "Failed to load resource: net::ERR_FILE_NOT_FOUND"}]});
        assert_eq!(runtime_console_problem(&console), None);
        let console =
            json!({"type": "error", "args": [{"value": "it said Failed to load resource"}]});
        assert!(runtime_console_problem(&console).is_some());
        assert!(is_favicon("https://example.test/favicon.ico?v=2"));
        assert!(!is_favicon("https://example.test/favicon.svg"));
    }

    #[test]
    fn the_socket_accepts_screenshots_beyond_tungstenites_default_limits() {
        let config = websocket_config();
        assert_eq!(config.max_frame_size, None);
        assert_eq!(config.max_message_size, None);
    }

    #[test]
    fn typed_punctuation_uses_the_key_code_chrome_expects() {
        let spec = key_spec("%").expect("percent");
        assert_eq!(spec.code, "Digit5");
        assert_eq!(spec.key_code, 53);
        assert_eq!(spec.text.as_deref(), Some("%"));
        let spec = key_spec(";").expect("semicolon");
        assert_eq!(spec.code, "Semicolon");
        assert_eq!(spec.key_code, 186);
        let spec = key_spec("?").expect("question mark");
        assert_eq!(spec.code, "Slash");
        assert_eq!(spec.key_code, 191);
    }

    #[test]
    fn a_page_error_reports_the_message_not_the_stack() {
        let params = json!({"exceptionDetails": {
            "text": "Uncaught",
            "exception": {"description": "Error: boom\n    at file:///page.html:1:1"}
        }});
        assert_eq!(exception_text(&params), "boom");
    }

    #[test]
    fn a_goto_has_one_deadline_for_navigate_and_load() {
        let started = Instant::now();
        let deadline = started + Duration::from_secs(20);
        assert_eq!(
            time_left_at(deadline, None, started).expect("fresh budget"),
            Duration::from_secs(20)
        );
        assert_eq!(
            time_left_at(deadline, None, started + Duration::from_secs(19)).expect("shared budget"),
            Duration::from_secs(1)
        );
        assert_eq!(
            time_left_at(
                deadline,
                Some(started + Duration::from_millis(500)),
                started
            )
            .expect("viewport budget"),
            Duration::from_millis(500)
        );
        assert_eq!(
            time_left_at(deadline, Some(started), started)
                .expect_err("expired viewport budget")
                .message,
            VIEWPORT_STOPPED
        );
    }

    #[test]
    fn a_sleep_stops_at_the_viewport_deadline() {
        let started = Instant::now();
        let error = sleep_within(
            Duration::from_secs(10),
            Some(started + Duration::from_millis(50)),
        )
        .expect_err("the deadline was crossed");
        assert_eq!(error.message, VIEWPORT_STOPPED);
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(
            sleep_within(
                Duration::from_millis(1),
                Some(started + Duration::from_secs(10))
            )
            .is_ok()
        );
    }

    #[test]
    fn a_url_is_cut_to_160_utf16_units_without_splitting_a_pair() {
        assert_eq!(truncate_url(&"a".repeat(200)).chars().count(), 160);
        let keep = format!("{}😀", "a".repeat(158));
        assert_eq!(truncate_url(&keep), keep);
        let split = format!("{}😀", "a".repeat(159));
        assert_eq!(truncate_url(&split), "a".repeat(159));
        assert!(truncate_url(&split).encode_utf16().count() <= 160);
    }

    #[test]
    fn a_scroll_sends_the_value_as_a_number_like_upstream() {
        assert_eq!(
            scroll_expression(&json!("top")),
            "window.scrollTo(0, 0); true"
        );
        assert_eq!(
            scroll_expression(&json!("bottom")),
            "window.scrollTo(0, document.documentElement.scrollHeight); true"
        );
        assert_eq!(
            scroll_expression(&json!("middle")),
            r#"window.scrollTo(0, Number("middle")); true"#,
            "NaN is left to scrollTo, which ignores it"
        );
        assert_eq!(
            scroll_expression(&json!("Infinity")),
            r#"window.scrollTo(0, Number("Infinity")); true"#
        );
        assert_eq!(
            scroll_expression(&json!(500)),
            "window.scrollTo(0, Number(500)); true"
        );
    }

    #[test]
    fn evaluate_waits_for_the_rest_of_the_viewport_not_sixty_seconds() {
        assert_eq!(
            evaluate_timeout(Some(Duration::from_secs(70))).expect("wait"),
            Duration::from_secs(70)
        );
        assert_eq!(evaluate_timeout(None).expect("wait"), CALL_TIMEOUT);
        assert_eq!(
            evaluate_timeout(Some(Duration::ZERO)).unwrap_err().message,
            VIEWPORT_STOPPED
        );
    }

    #[test]
    fn an_http_problem_cuts_its_url_to_160_units() {
        let problem = http_problem(404, &"a".repeat(200));
        assert_eq!(problem.kind, "http");
        assert_eq!(problem.text, format!("404 {}", "a".repeat(160)));
    }

    #[test]
    #[allow(
        clippy::disallowed_methods,
        reason = "the test spawns a stand-in child and the cleanup kills and waits on it"
    )]
    fn an_interrupt_cleanup_marks_the_run_before_it_kills_the_browser() {
        let folder = tempfile::tempdir().expect("tempdir");
        std::fs::write(folder.path().join("marker"), "x").expect("write");
        let child = Arc::new(Mutex::new(
            Command::new("sleep").arg("30").spawn().expect("spawn"),
        ));
        let cleanup = interrupt_cleanup(Arc::clone(&child), folder.path().to_path_buf(), None);
        assert!(!interrupted());
        cleanup();
        assert!(interrupted(), "the flag is set before the child dies");
        assert!(!folder.path().exists(), "the profile is removed");
        let status = child.lock().expect("child").try_wait().expect("try_wait");
        assert!(status.is_some(), "the child was killed and waited on");
    }

    #[test]
    fn a_page_close_never_waits_more_than_the_drop_cap() {
        let now = Instant::now();
        assert_eq!(drop_timeout(None), DROP_TIMEOUT);
        assert_eq!(
            drop_timeout(Some(now + Duration::from_secs(240))),
            DROP_TIMEOUT
        );
        assert_eq!(
            drop_timeout(Some(now - Duration::from_secs(1))),
            Duration::ZERO
        );
    }

    #[test]
    fn orphan_sweep_matches_browser_commands_only() {
        for command in [
            "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome --x",
            "/Applications/Google Chrome Helper.app/Contents/MacOS/Google Chrome Helper (Renderer) --x",
            "Chromium --x",
            "chrome --x",
            "Microsoft Edge --x",
            "Brave Browser --x",
            "chrome_crashpad_handler --x",
        ] {
            assert!(is_browser_command(command), "{command}");
        }
        for command in [
            "python3 -m http.server --user-data-dir=/tmp/distill-x100-1-x",
            "sleep 600",
            "Google Chrome Beta --x",
        ] {
            assert!(!is_browser_command(command), "{command}");
        }
    }
}
