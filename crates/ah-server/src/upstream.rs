// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The daemon's upstream broker (Federated-Remote-Daemon M1–M3): the
//! connection pool together with what rides it — the coarse lifecycle sync
//! that keeps the index of remote sessions, the on-demand elevated streams of
//! individual sessions, and M3's session routing table, which resolves a
//! session through this daemon's own store and [`UpstreamBroker::index`] and
//! proxies remote operations over [`UpstreamBroker::pool`]. The control
//! socket serves all of them from one [`UpstreamBroker`].
//!
//! Self-Hosted-Fleet M13 adds the terminal attach: `ah session attach` of a
//! remote session asks the control socket for an attach
//! ([`UpstreamBroker::open_terminal`]); the broker resolves the session
//! through the routing table and hands its server's pooled client to the
//! daemon's [`TerminalOpener`], which opens the server's terminal WebSocket
//! with that client's credential and returns it as a session-socket byte
//! stream the control connection is then bridged to.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use ah_ipc::BoxedIpcStream;
use ah_rest_client::RestClient;
use serde::{Deserialize, Serialize};

use crate::adaptive_stream::{AdaptiveStreamConfig, AdaptiveStreamManager, ElevationStatus};
use crate::lifecycle_sync::{LifecycleSync, LifecycleSyncConfig};
use crate::server_pool::ServerConnectionPool;
use crate::session_index::{RemoteSessionEntry, RemoteSessionIndex, ServerSyncStatus};
use crate::session_router::{
    LocalSessionLookup, SessionRouteReply, SessionRouterConfig, SessionRoutingTable,
};

/// How a local client wants a remote session's terminal attached: the
/// options of `GET /api/v1/sessions/{id}/terminal` (`specs/REST-Service/API.md`
/// § "Attach Session Terminal"), carried as JSON by the control socket's
/// `AttachSessionTerminal` request.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalAttachOptions {
    /// Watch without typing (`mode=observer`); enforced again on the machine
    /// running the session.
    #[serde(default)]
    pub read_only: bool,
    /// `screen`, a byte count, or `none`; `None`: the server's default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backlog: Option<String>,
    /// The attaching viewport.
    pub cols: u16,
    pub rows: u16,
}

/// Opens the terminal of `session_id` on the server `client` reaches,
/// authenticated with `client`'s credential (renewed through it when
/// refused), as a byte stream carrying the session-socket protocol — the
/// stream a local attach reads from the recorder's socket. `Err` is a
/// credential-free reason. The daemon supplies it (the CLI's attach
/// transport, `crates/ah-cli/src/session_attach.rs`), so the WebSocket
/// framing and reconnect logic exist once.
pub type TerminalOpener = Arc<
    dyn Fn(
            String,
            RestClient,
            TerminalAttachOptions,
        ) -> Pin<Box<dyn Future<Output = Result<BoxedIpcStream, String>> + Send>>
        + Send
        + Sync,
>;

/// The daemon's index of remote sessions as the control socket's
/// `GetRemoteSessions` reports it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RemoteSessionsSnapshot {
    pub sessions: Vec<RemoteSessionEntry>,
    /// How each server's sessions are kept current.
    pub servers: Vec<ServerSyncStatus>,
    /// The sessions elevated for local subscribers right now.
    pub elevations: Vec<ElevationStatus>,
}

/// The pool, the lifecycle sync, the elevation manager and the session
/// routing table. Cheap to clone; clones share everything.
#[derive(Clone)]
pub struct UpstreamBroker {
    pool: ServerConnectionPool,
    sync: LifecycleSync,
    streams: AdaptiveStreamManager,
    router: SessionRoutingTable,
    terminal_opener: Option<TerminalOpener>,
    /// This machine's device id, which the captcha ledger's forwarded calls
    /// carry (`X-AH-Device-Id`, AQ13); unset until resolved.
    device_id: std::sync::Arc<std::sync::OnceLock<String>>,
}

impl UpstreamBroker {
    /// Start the lifecycle sync over `pool`, with the default settings. Must
    /// be called within a Tokio runtime.
    pub fn start(pool: ServerConnectionPool) -> Self {
        Self::with_config(
            pool,
            LifecycleSyncConfig::default(),
            AdaptiveStreamConfig::default(),
        )
    }

    /// [`Self::start`] with explicit settings.
    pub fn with_config(
        pool: ServerConnectionPool,
        sync: LifecycleSyncConfig,
        streams: AdaptiveStreamConfig,
    ) -> Self {
        let index = RemoteSessionIndex::new();
        let sync = LifecycleSync::start(&pool, index.clone(), sync);
        let streams = AdaptiveStreamManager::new(pool.downgrade(), index.clone(), streams);
        let router = SessionRoutingTable::new(
            pool.downgrade(),
            index,
            None,
            SessionRouterConfig::default(),
        );
        Self {
            pool,
            sync,
            streams,
            router,
            terminal_opener: None,
            device_id: std::sync::Arc::default(),
        }
    }

    /// This broker naming `device_id` as this machine on the calls that need
    /// it (the captcha ledger's, AQ13).
    pub fn with_device_id(self, device_id: impl Into<String>) -> Self {
        let _ = self.device_id.set(device_id.into());
        self
    }

    /// [`Self::with_device_id`] with the id resolved by `resolve` on a
    /// blocking thread, so resolving it never delays the daemon's start;
    /// until it is resolved, the calls that need it are refused.
    pub fn resolving_device_id(
        self,
        resolve: impl FnOnce() -> Result<String, String> + Send + 'static,
    ) -> Self {
        let slot = std::sync::Arc::clone(&self.device_id);
        tokio::spawn(async move {
            match tokio::task::spawn_blocking(resolve).await {
                Ok(Ok(device_id)) => {
                    let _ = slot.set(device_id);
                }
                Ok(Err(error)) => tracing::warn!(
                    %error,
                    "no device id for this machine; captcha reservations on a ledger server are refused"
                ),
                Err(error) => tracing::warn!(%error, "resolving this machine's device id failed"),
            }
        });
        self
    }

    /// This machine's device id, once resolved.
    pub fn device_id(&self) -> Option<&str> {
        self.device_id.get().map(String::as_str)
    }

    /// This broker attaching remote sessions' terminals through `opener`;
    /// without one, [`Self::open_terminal`] refuses.
    pub fn with_terminal_opener(mut self, opener: TerminalOpener) -> Self {
        self.terminal_opener = Some(opener);
        self
    }

    /// Attach the terminal of `session_id` wherever it runs (on `server`
    /// when given): the routing reply, plus the stream when the reply is
    /// `remote` (its `body` is then `null`). Every other reply is the routing
    /// table's (`local`: the caller attaches locally; `server_offline`,
    /// `not_found`), or `remote_failed` when the server refused or could not
    /// be reached for the attach. `Err`: a malformed id, or a daemon that
    /// cannot attach remote terminals.
    pub async fn open_terminal(
        &self,
        session_id: &str,
        server: Option<&str>,
        options: TerminalAttachOptions,
    ) -> Result<(SessionRouteReply, Option<BoxedIpcStream>), String> {
        let Some(opener) = self.terminal_opener.clone() else {
            return Err("this daemon does not attach remote session terminals".to_string());
        };
        let (server, client) = match self.router.remote_target(session_id, server).await? {
            Ok(target) => target,
            Err(reply) => return Ok((reply, None)),
        };
        tracing::info!(
            session_id,
            server = %server,
            read_only = options.read_only,
            "attaching a remote session's terminal through its server"
        );
        match opener(session_id.to_string(), client, options).await {
            Ok(stream) => Ok((
                SessionRouteReply::Remote {
                    server,
                    body: serde_json::Value::Null,
                },
                Some(stream),
            )),
            Err(error) => Ok((
                SessionRouteReply::RemoteFailed {
                    server,
                    status: None,
                    error,
                },
                None,
            )),
        }
    }

    /// This broker with its routing table answering local sessions from
    /// `local` (the daemon's own session store); without it nothing is local.
    pub fn with_local_sessions(mut self, local: Arc<dyn LocalSessionLookup>) -> Self {
        self.router = self.router.with_local_sessions(Some(local));
        self
    }

    /// This broker with the routing table's timeouts replaced.
    pub fn with_router_config(mut self, config: SessionRouterConfig) -> Self {
        self.router =
            SessionRoutingTable::new(self.pool.downgrade(), self.index().clone(), None, config)
                .with_local_sessions(self.router.local_sessions());
        self
    }

    /// The session routing table (Federated-Remote-Daemon M3).
    pub fn router(&self) -> &SessionRoutingTable {
        &self.router
    }

    pub fn pool(&self) -> &ServerConnectionPool {
        &self.pool
    }

    pub fn index(&self) -> &RemoteSessionIndex {
        self.sync.index()
    }

    pub fn streams(&self) -> &AdaptiveStreamManager {
        &self.streams
    }

    /// The index, its servers' sync state and the current elevations.
    pub fn snapshot(&self) -> RemoteSessionsSnapshot {
        RemoteSessionsSnapshot {
            sessions: self.index().sessions(),
            servers: self.index().sync_status(),
            elevations: self.streams.elevations(),
        }
    }

    /// Stop the elevated streams and the lifecycle sync. The pool itself is
    /// shut down by its owner ([`ServerConnectionPool::shutdown`]).
    pub fn shutdown(&self) {
        self.streams.shutdown();
        self.sync.shutdown();
    }
}
