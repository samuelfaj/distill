//! Real stdio servers through the session path: which process runs, when, and what the session is told.

use std::time::Duration;

use tokio::sync::mpsc::UnboundedReceiver;

use super::*;

/// Counts its starts, offers the tools named in a file, and answers a call with its process id.
const SERVER: &str = r#"
import json, os, sys, time
home = sys.argv[1]
with open(os.path.join(home, "starts"), "a") as starts:
    starts.write("x")
if os.path.exists(os.path.join(home, "broken")):
    sys.exit(1)
for line in sys.stdin:
    message = json.loads(line)
    if "id" not in message:
        continue
    method = message["method"]
    if method == "initialize":
        result = {
            "protocolVersion": message["params"]["protocolVersion"],
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "fixture", "version": "1"},
            "instructions": "be nice",
        }
    elif method == "tools/list":
        with open(os.path.join(home, "tools")) as tools:
            names = tools.read().split()
        result = {"tools": [{"name": n, "inputSchema": {"type": "object"}} for n in names]}
    else:
        name = message["params"]["name"]
        if name == "crash":
            os._exit(1)
        if name == "slow":
            time.sleep(0.6)
        result = {"content": [{"type": "text", "text": str(os.getpid())}]}
    print(json.dumps({"jsonrpc": "2.0", "id": message["id"], "result": result}), flush=True)
"#;

struct Fixture {
    home: tempfile::TempDir,
    idle_timeout_ms: u64,
}

impl Fixture {
    /// `idle_timeout_ms` far above the length of a test leaves the server alone.
    fn new(idle_timeout_ms: u64) -> Self {
        crate::isolate_distill_home_for_tests();
        let home = tempfile::tempdir().unwrap();
        std::fs::write(home.path().join("server.py"), SERVER).unwrap();
        std::fs::write(home.path().join("tools"), "pid slow crash").unwrap();
        Self {
            home,
            idle_timeout_ms,
        }
    }

    fn starts(&self) -> usize {
        std::fs::read(self.home.path().join("starts")).map_or(0, |starts| starts.len())
    }

    /// What a session does with this server before its first turn.
    async fn open_session(&self) -> Session {
        let path = |name: &str| self.home.path().join(name).to_str().unwrap().to_owned();
        let server =
            acp::McpServer::Stdio(acp::McpServerStdio::new("fixture", "python3").args(vec![
                "-u".to_owned(),
                path("server.py"),
                path(""),
            ]));
        let meta = McpServerMetaConfig {
            idle_timeout_ms: Some(self.idle_timeout_ms),
            ..Default::default()
        };
        let events = distill_session_events::EventWriter::noop();
        let ctx =
            McpSpawnCtx::for_session("sess", &events, OauthInteractivity::NonInteractive, None)
                .with_on_demand_servers();
        let client = start_mcp_server(server, None, Some(&meta), None, &ctx)
            .await
            .unwrap();
        let (event_tx, events) = tokio::sync::mpsc::unbounded_channel();
        client.set_event_tx(Some(event_tx));
        let deferred = client.is_deferred().await;
        let session = Session {
            client: Arc::new(client),
            events,
            deferred,
        };
        assert!(session.tools().await.contains(&"pid".to_owned()));
        session.client.arm_liveness_watcher().await;
        session
    }

    /// A session that found the catalog an earlier one left, so no process runs for it yet.
    async fn open_known_session(&self) -> Session {
        let first = self.open_session().await;
        assert!(!first.deferred, "nothing is known about the server yet");
        wait_until("the catalog", async || {
            first
                .client
                .on_demand
                .as_ref()
                .unwrap()
                .slot
                .load()
                .is_some()
        })
        .await;
        drop(first);
        let session = self.open_session().await;
        assert!(session.deferred);
        assert_eq!(self.starts(), 1);
        session
    }
}

struct Session {
    client: Arc<McpClient>,
    events: UnboundedReceiver<McpClientEvent>,
    deferred: bool,
}

impl Drop for Session {
    fn drop(&mut self) {
        self.client.discard();
    }
}

impl Session {
    async fn tools(&self) -> Vec<String> {
        self.client
            .get_tool_registrations(Arc::new(Mutex::new(McpState::new(Vec::new()))))
            .await
            .unwrap()
            .into_iter()
            .map(|tool| tool.name.trim_start_matches("fixture__").to_owned())
            .collect()
    }

    async fn call(&self, tool: &str) -> Result<String, String> {
        let _in_use = InUse::new(&self.client);
        let service = self.client.service().await.map_err(|e| e.to_string())?;
        let result = service
            .call_tool(CallToolRequestParams::new(tool.to_owned()))
            .await
            .map_err(|e| e.to_string())?;
        let result = serde_json::to_value(&result).unwrap();
        Ok(result["content"][0]["text"].as_str().unwrap().to_owned())
    }

    fn seen(&mut self) -> Vec<McpClientEventKind> {
        std::iter::from_fn(|| self.events.try_recv().ok())
            .map(|event| match event {
                McpClientEvent::Ready { .. } => McpClientEventKind::Ready,
                McpClientEvent::CatalogChanged { .. } => McpClientEventKind::CatalogChanged,
                McpClientEvent::HandshakeFailed { .. } => McpClientEventKind::HandshakeFailed,
                McpClientEvent::TransportClosed { .. } => McpClientEventKind::TransportClosed,
                other => panic!("unexpected event {other:?}"),
            })
            .collect()
    }
}

async fn wait_until(what: &str, mut done: impl AsyncFnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while !done().await {
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[cfg(unix)]
fn is_running(pid: &str) -> bool {
    // SAFETY: signal 0 only checks that the process exists.
    unsafe { libc::kill(pid.parse().unwrap(), 0) == 0 }
}

/// Most sessions never call most of their servers, and each one used to cost a process for the whole session.
#[tokio::test]
async fn a_known_server_starts_at_its_first_call() {
    let fixture = Fixture::new(3_600_000);
    let mut session = fixture.open_known_session().await;

    // The session has everything a running server would have given it
    assert_eq!(session.tools().await, ["pid", "slow", "crash"]);
    let instructions = session.client.server_instructions().await;
    assert_eq!(instructions.as_deref(), Some("be nice"));
    assert!(session.client.is_ready().await && session.client.is_healthy().await);
    assert!(!session.client.may_have_resources());
    assert_eq!(fixture.starts(), 1);

    let pid = session.call("pid").await.unwrap();
    assert_eq!(session.call("pid").await.unwrap(), pid);
    assert_eq!(fixture.starts(), 2);
    assert_eq!(session.seen(), [McpClientEventKind::Ready]);
}

#[cfg(unix)]
#[tokio::test]
async fn an_unused_server_is_stopped_until_the_next_call() {
    let fixture = Fixture::new(300);
    let mut session = fixture.open_known_session().await;
    let pid = session.call("pid").await.unwrap();

    let client = Arc::clone(&session.client);
    wait_until("the idle stop", async || client.is_deferred().await).await;
    assert!(!is_running(&pid));
    assert!(session.client.is_healthy().await, "its tools still work");

    assert_ne!(session.call("pid").await.unwrap(), pid);
    // The second process is watched too
    wait_until("the second idle stop", async || client.is_deferred().await).await;
    assert!(
        !session
            .seen()
            .contains(&McpClientEventKind::TransportClosed)
    );
}

/// Stopping a server under a call loses the call, and under a question it loses what the user is about to answer.
#[tokio::test]
async fn a_server_in_use_is_not_stopped() {
    let fixture = Fixture::new(100);
    let session = fixture.open_known_session().await;
    let pid = session.call("slow").await.unwrap();

    let question = InUse::new(&session.client);
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(session.call("pid").await.unwrap(), pid);
    drop(question);
    let client = Arc::clone(&session.client);
    wait_until("the idle stop", async || client.is_deferred().await).await;
}

/// Hosts clean up processes they take for forgotten. Bringing every such server back at once, for nobody, cost more than the servers.
#[tokio::test]
async fn a_server_that_died_waits_for_the_next_call() {
    let fixture = Fixture::new(3_600_000);
    let mut session = fixture.open_known_session().await;
    session.call("crash").await.unwrap_err();
    let client = Arc::clone(&session.client);
    wait_until("the exit", async || client.is_deferred().await).await;
    assert_eq!(fixture.starts(), 2, "nobody asked for it");
    assert_eq!(session.seen(), [McpClientEventKind::Ready]);

    session.call("pid").await.unwrap();
    assert_eq!(fixture.starts(), 3);
}

/// The user can remove a server while its first call is starting it. A watcher installed after that kept the process for the whole idle timeout.
#[cfg(unix)]
#[tokio::test]
async fn a_server_removed_during_its_first_start_ends_with_the_call() {
    let fixture = Fixture::new(3_600_000);
    let mut session = fixture.open_known_session().await;
    let mut clients = crate::owned_clients::OwnedClients::new();
    clients.insert("fixture".to_owned(), Arc::clone(&session.client));

    let mut call = Box::pin(session.call("pid"));
    assert!(futures::poll!(call.as_mut()).is_pending());
    clients.remove("fixture");
    let pid = call.await.unwrap();

    session.client = Arc::new(McpClient::stub("fixture"));
    wait_until("the exit", async || !is_running(&pid)).await;
}

/// The connection can end before the watcher first looks at it, and then nobody else would tell the session.
#[tokio::test]
async fn a_connection_that_ended_before_it_was_watched_is_reported_once() {
    let mut fixture = Fixture::new(3_600_000);
    fixture.idle_timeout_ms = 0;
    let mut session = fixture.open_session().await;
    session.client.set_liveness_handle(None);
    session.call("crash").await.unwrap_err();
    session.seen();

    assert!(session.client.arm_liveness_watcher().await);
    wait_until("the report", async || {
        session.client.liveness_handle.lock().is_none()
    })
    .await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(session.seen(), [McpClientEventKind::TransportClosed]);
}

/// The catalog would hide a broken server from every later session.
#[tokio::test]
async fn a_server_that_does_not_start_loses_its_catalog() {
    let fixture = Fixture::new(3_600_000);
    let mut session = fixture.open_known_session().await;
    std::fs::write(fixture.home.path().join("broken"), "").unwrap();

    session.call("pid").await.unwrap_err();
    assert!(!session.client.is_healthy().await);
    assert_eq!(session.seen(), [McpClientEventKind::HandshakeFailed]);
    let on_demand = session.client.on_demand.as_ref().unwrap();
    assert_eq!(on_demand.slot.load(), None);

    // The session it broke in recovers as soon as the server does
    std::fs::remove_file(fixture.home.path().join("broken")).unwrap();
    session.call("pid").await.unwrap();
}

#[tokio::test]
async fn a_server_that_offers_something_new_is_reported() {
    let fixture = Fixture::new(3_600_000);
    let mut session = fixture.open_known_session().await;
    std::fs::write(fixture.home.path().join("tools"), "pid added").unwrap();
    assert_eq!(session.tools().await, ["pid", "slow", "crash"]);

    session.call("pid").await.unwrap();
    let client = Arc::clone(&session.client);
    wait_until("the new catalog", async || {
        client.catalog().unwrap().tools.len() == 2
    })
    .await;
    assert_eq!(session.tools().await, ["pid", "added"]);
    assert_eq!(
        session.seen(),
        [
            McpClientEventKind::Ready,
            McpClientEventKind::CatalogChanged
        ]
    );
}

#[tokio::test]
async fn a_zero_idle_timeout_keeps_the_server_running() {
    let mut fixture = Fixture::new(3_600_000);
    drop(fixture.open_known_session().await);
    fixture.idle_timeout_ms = 0;

    let session = fixture.open_session().await;
    assert!(!session.deferred);
    assert_eq!(fixture.starts(), 2);
    assert!(session.client.on_demand.is_none());
}
