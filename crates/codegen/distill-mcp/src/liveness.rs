//! Watches one client's connection, asleep until it ends or its server has gone unused.
//!
//! Each connection carries a token that its transport cancels when it ends (`servers::Watched`), so nothing polls for it.
//! What happens then is the client's decision ([`McpClient::connection_ended`]): a server that a call can start again is quietly marked as not running, and any other one emits a single [`McpClientEvent::TransportClosed`], which the session-side dispatcher turns into an `unavailable` status and a restart.
//!
//! A watcher follows its client across connections and ends when there is none to watch.
//! It frees [`McpClient::arm_liveness_watcher`]'s slot in the same step, so the next connection can install a fresh one.
//!
//! Dropping the [`TransportLivenessHandle`] cancels the task via [`tokio_util::sync::DropGuard`], without an event.
//!
//! [`McpClientEvent::TransportClosed`]: crate::servers::McpClientEvent::TransportClosed

use std::sync::Arc;

use tokio_util::sync::{CancellationToken, DropGuard};

use crate::servers::{McpClient, McpServerName};

/// RAII handle for the per-client liveness task.
/// There is no public `abort()` or `stop()`: the contract is "tie the handle to the client".
pub struct TransportLivenessHandle {
    /// Exposed for diagnostics and log lines.
    pub server_name: McpServerName,
    /// On drop, cancels the spawned task.
    /// Field is held purely for its `Drop`; never read.
    _cancel: DropGuard,
}

impl std::fmt::Debug for TransportLivenessHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TransportLivenessHandle")
            .field("server_name", &self.server_name)
            .finish()
    }
}

impl TransportLivenessHandle {
    pub fn server_name(&self) -> &str {
        &self.server_name
    }
}

/// Spawn the watcher of a `Ready` client. The caller stores the handle in the client's slot.
pub(crate) fn spawn_transport_liveness(client: Arc<McpClient>) -> TransportLivenessHandle {
    let token = CancellationToken::new();
    let handle = TransportLivenessHandle {
        server_name: client.server_name().to_string(),
        _cancel: token.clone().drop_guard(),
    };
    tokio::spawn(async move {
        while let Some(closed) = client.watched_connection().await {
            tokio::select! {
                biased;
                () = token.cancelled() => return,
                () = closed.cancelled() => client.connection_ended().await,
                () = client.idle_timeout_reached() => client.stop_if_unused().await,
            }
        }
    });
    handle
}
