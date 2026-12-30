// Modified for Distill by Samuel Fajreldines, 2026.
//! A session has the tools of a server it already knows while that server is not running.

use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;

use agent_client_protocol as acp;

use super::spawn::SessionRestartActions;
use super::support::*;
use super::{SessionActor, StartupTaskSet};
use crate::session::mcp_dispatcher::{new_shutdown_state, run_dispatcher};

/// Counts its starts and offers the tools named in a file.
const SERVER: &str = r#"
import json, sys
folder = sys.argv[1]
with open(folder + "/starts", "a") as starts:
    starts.write("x")
for line in sys.stdin:
    message = json.loads(line)
    if "id" not in message:
        continue
    if message["method"] == "initialize":
        result = {
            "protocolVersion": message["params"]["protocolVersion"],
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "fixture", "version": "1"},
        }
    elif message["method"] == "tools/list":
        with open(folder + "/tools") as tools:
            names = tools.read().split()
        result = {"tools": [{"name": n, "inputSchema": {"type": "object"}} for n in names]}
    else:
        result = {"content": [{"type": "text", "text": "done"}]}
    print(json.dumps({"jsonrpc": "2.0", "id": message["id"], "result": result}), flush=True)
"#;

async fn open_session(folder: &Path) -> (Arc<SessionActor>, StartupTaskSet) {
    let argument = |path: &Path| path.to_str().unwrap().to_owned();
    let server = acp::McpServer::Stdio(acp::McpServerStdio::new("fixture", "python3").args(vec![
        "-u".to_owned(),
        argument(&folder.join("server.py")),
        argument(folder),
    ]));
    let (actor, startup_tasks) = with_run_loop(actor_with_mcp(vec![server], false, vec![]).await);
    let (event_tx, event_rx) = tokio::sync::mpsc::unbounded_channel();
    actor
        .mcp_state
        .lock()
        .await
        .set_client_event_tx(Some(event_tx));
    let shutdown = new_shutdown_state();
    // Restarts are a setting of their own, and new tools have to show up without them
    let actions = SessionRestartActions::new(Arc::clone(&actor), Arc::clone(&shutdown), false);
    tokio::task::spawn_local(run_dispatcher(
        "session".to_owned(),
        event_rx,
        actor.notifications.gateway.clone(),
        Arc::clone(&actor.mcp_state),
        shutdown,
        Some(Rc::new(actions)),
        folder.to_path_buf(),
    ));
    assert!(actor.ensure_mcp_tools_initialized().await);
    (actor, startup_tasks)
}

/// Waits until the model is offered exactly these tools of the server.
async fn assert_offered(actor: &SessionActor, expected: &[&str]) {
    let bridge = actor.agent.borrow().tool_bridge().clone();
    let mut offered = Vec::new();
    for _ in 0..200 {
        offered = bridge
            .tool_definitions()
            .await
            .into_iter()
            .map(|tool| tool.function.name)
            .filter(|name| name.starts_with("fixture__"))
            .collect();
        offered.sort();
        if offered == expected {
            return;
        }
        tokio::time::sleep(ms(50)).await;
    }
    panic!("the model is offered {offered:?} instead of {expected:?}");
}

#[tokio::test(flavor = "current_thread")]
async fn a_known_server_runs_from_its_first_call_and_then_shows_the_tools_it_has_now() {
    let folder = tempfile::tempdir().unwrap();
    let path = |name: &str| folder.path().join(name);
    let starts = || std::fs::read(path("starts")).unwrap().len();
    std::fs::write(path("server.py"), SERVER).unwrap();
    std::fs::write(path("tools"), "kept removed").unwrap();

    tokio::task::LocalSet::new()
        .run_until(async {
            let (actor, _startup_tasks) = open_session(folder.path()).await;
            assert_offered(&actor, &["fixture__kept", "fixture__removed"]).await;
            assert_eq!(starts(), 1, "nothing was known about the server");

            std::fs::write(path("tools"), "kept new").unwrap();
            let (actor, _startup_tasks) = open_session(folder.path()).await;
            assert_offered(&actor, &["fixture__kept", "fixture__removed"]).await;
            assert_eq!(starts(), 1, "opening a session started a known server");

            let bridge = actor.agent.borrow().tool_bridge().clone();
            bridge
                .call("fixture__kept", serde_json::json!({}), "call-1")
                .await
                .expect("the call starts the server");
            assert_eq!(starts(), 2);
            assert_offered(&actor, &["fixture__kept", "fixture__new"]).await;
        })
        .await;
}
