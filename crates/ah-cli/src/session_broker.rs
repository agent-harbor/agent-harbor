// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Transparent CLI brokering of session commands (Federated-Remote-Daemon M3,
//! `specs/Remote-Mode.md` §3.5).
//!
//! `ah session view`, `stop`, `prompt`, `diff`, `timeline` and (Self-Hosted-
//! Fleet M13) `attach` name a session and nothing else: where it runs is the
//! daemon's business. Before its usual path, such a command asks the running
//! local daemon's session routing table ([`ah_server::session_router`]) over
//! the control socket:
//!
//! - **Remote session.** The daemon proxies the operation over its pooled
//!   connection to the session's server and the command prints the server's
//!   answer exactly as it prints the local one. The CLI process opens no
//!   connection to the server.
//!   An attach ([`broker_terminal_attach`]) is the one exception to "the
//!   daemon proxies a request": the daemon opens the server's terminal
//!   WebSocket with its credential and hands this command the terminal as a
//!   session-socket byte stream over the control connection.
//! - **Server offline.** The command fails with the server's connection
//!   status (what `ah servers status` shows); nothing is dialled for it.
//! - **Local session, or nobody knows it.** The command runs its usual local
//!   path unchanged. For a session nobody knows, a failure of that path says
//!   which servers were asked.
//!
//! The fallback, by design: the command keeps its pre-M3 behaviour when it
//! names a target (`--server`, `--remote-server`, `--api-base-url`, their
//! environment variables, or a configured `remote-server`), when no daemon is
//! running (brokering never starts one; the usual path decides that, as
//! before), and when the running daemon cannot broker (no connection pool, or
//! a daemon that predates these requests).

use std::time::Duration;

use ah_server::adaptive_stream::{ElevatedFrame, ElevatedStreamKind};
use ah_server::server_pool::{ConnectionState, ServerConnectionStatus};
use ah_server::session_router::{SessionOperation, SessionRequest, SessionRouteReply};
use anyhow::{Result, bail};
use base64::Engine as _;
use serde::de::DeserializeOwned;

use crate::config::Config;
use crate::rest_cli::RestTargetArgs;

/// How long a brokered command waits for the daemon. The daemon bounds its
/// own work (a 5 s lookup per server and a 60 s proxied request), so this only
/// catches a daemon that stopped answering.
const DAEMON_ANSWER_TIMEOUT: Duration = Duration::from_secs(90);

/// What a session command does after asking the daemon.
#[derive(Debug, Clone, PartialEq)]
pub enum Brokered {
    /// Run the command's usual path. `unknown` is set when the daemon knew
    /// the session neither locally nor on any connected server: a note for
    /// the usual path's error.
    UsualPath { unknown: Option<String> },
    /// The session's server answered through the daemon.
    Remote {
        server: String,
        body: serde_json::Value,
    },
}

impl Brokered {
    const USUAL: Self = Self::UsualPath { unknown: None };
}

/// A control stream to the running daemon, or `None` when none runs (or its
/// socket does not answer). Never starts a daemon.
pub async fn running_daemon_control_stream() -> Option<ah_ipc::BoxedIpcStream> {
    let pid_file_path = crate::daemon::resolve_active_pid_file_path();
    match ah_server::rpc::client::connect_running_daemon(&pid_file_path).await {
        ah_server::rpc::client::RunningDaemon::Connected(stream) => Some(stream),
        ah_server::rpc::client::RunningDaemon::Unreachable(error) => {
            tracing::debug!(%error, "the daemon's control socket does not answer");
            None
        }
        ah_server::rpc::client::RunningDaemon::NotRunning => None,
    }
}

/// Ask the running daemon to carry `operation` on `session_id` to wherever
/// the session runs (see the module docs for when the usual path is kept).
pub async fn broker_session_operation(
    config: &Config,
    rest: &RestTargetArgs,
    session_id: &str,
    operation: SessionOperation,
) -> Result<Brokered> {
    if rest.has_configured_base_url(config) {
        return Ok(Brokered::USUAL);
    }
    let Some(mut stream) = running_daemon_control_stream().await else {
        return Ok(Brokered::USUAL);
    };
    let what = operation_name(&operation);
    let request = SessionRequest {
        session_id: session_id.to_string(),
        server: None,
        operation,
    };
    let answer = tokio::time::timeout(
        DAEMON_ANSWER_TIMEOUT,
        ah_server::rpc::client::route_session_on_stream(&mut stream, &request),
    )
    .await;
    let reply = match answer {
        Ok(Ok(reply)) => reply,
        Ok(Err(error)) => {
            tracing::debug!(%error, "the daemon does not broker sessions; using the usual path");
            return Ok(Brokered::USUAL);
        }
        Err(_) => bail!(
            "the local daemon did not answer the {what} of session {session_id} within {}s",
            DAEMON_ANSWER_TIMEOUT.as_secs()
        ),
    };
    interpret(session_id, what, reply)
}

/// What `ah session attach` does after asking the daemon (Self-Hosted-Fleet
/// M13).
pub enum BrokeredAttach {
    /// Attach the usual way; `unknown` as in [`Brokered::UsualPath`].
    UsualPath { unknown: Option<String> },
    /// The daemon attached the session's terminal on server `server`; the
    /// stream carries the session-socket protocol, as a recorder's socket
    /// does.
    Attached {
        server: String,
        stream: ah_ipc::BoxedIpcStream,
    },
}

/// Ask the running daemon to attach the terminal of `session_id` wherever it
/// runs: the brokered form of `ah session attach` (Remote-Mode.md §3.5). The
/// usual path is kept exactly when [`broker_session_operation`] keeps it (a
/// named target, no daemon, a daemon that cannot broker), and for a session
/// the daemon answers `local` or nobody knows. A session on an offline
/// server, or one its server refused to attach, fails with that reason.
pub async fn broker_terminal_attach(
    config: &Config,
    rest: &RestTargetArgs,
    session_id: &str,
    options: &ah_server::upstream::TerminalAttachOptions,
) -> Result<BrokeredAttach> {
    const USUAL: BrokeredAttach = BrokeredAttach::UsualPath { unknown: None };
    if rest.has_configured_base_url(config) {
        return Ok(USUAL);
    }
    let Some(stream) = running_daemon_control_stream().await else {
        return Ok(USUAL);
    };
    let answer = tokio::time::timeout(
        DAEMON_ANSWER_TIMEOUT,
        ah_server::rpc::client::attach_session_terminal_on_stream(
            stream, session_id, None, options,
        ),
    )
    .await;
    let (reply, stream) = match answer {
        Ok(Ok(answer)) => answer,
        Ok(Err(error)) => {
            tracing::debug!(%error, "the daemon does not broker attaches; using the usual path");
            return Ok(USUAL);
        }
        Err(_) => bail!(
            "the local daemon did not answer the attach of session {session_id} within {}s",
            DAEMON_ANSWER_TIMEOUT.as_secs()
        ),
    };
    Ok(match interpret(session_id, "attach", reply)? {
        Brokered::Remote { server, .. } => BrokeredAttach::Attached { server, stream },
        Brokered::UsualPath { unknown } => BrokeredAttach::UsualPath { unknown },
    })
}

/// What a [`SessionRouteReply`] means for the command.
pub fn interpret(session_id: &str, what: &str, reply: SessionRouteReply) -> Result<Brokered> {
    match reply {
        SessionRouteReply::Local => Ok(Brokered::USUAL),
        SessionRouteReply::Remote { server, body } => {
            tracing::info!(session_id, server = %server, "{what} brokered by the local daemon");
            Ok(Brokered::Remote { server, body })
        }
        SessionRouteReply::RemoteFailed {
            server,
            status,
            error,
        } => {
            let status = status.map(|status| format!(" ({status})")).unwrap_or_default();
            bail!("the {what} of session {session_id} failed on server {server}{status}: {error}")
        }
        SessionRouteReply::ServerOffline { server, connection } => {
            bail!(
                "session {session_id} runs on server {server}, which is not connected{}; \
                 the local daemon reconnects on its own (see `ah servers status`)",
                describe_connection(connection.as_ref())
            )
        }
        SessionRouteReply::NotFound {
            searched,
            unreachable,
            ..
        } => {
            let mut note = String::from("this machine's daemon does not hold it");
            if searched.is_empty() && unreachable.is_empty() {
                note.push_str(" and no server is connected");
            }
            if !searched.is_empty() {
                note.push_str(&format!(
                    "; not found on the connected servers ({})",
                    searched.join(", ")
                ));
            }
            if !unreachable.is_empty() {
                note.push_str(&format!(
                    "; servers that could not be asked: {}",
                    unreachable.join("; ")
                ));
            }
            Ok(Brokered::UsualPath {
                unknown: Some(note),
            })
        }
    }
}

/// `result`, with `unknown`'s note added to its error.
pub fn with_unknown_note<T>(result: Result<T>, unknown: Option<String>) -> Result<T> {
    match (result, unknown) {
        (Err(error), Some(note)) => Err(error.context(format!("session not found: {note}"))),
        (result, _) => result,
    }
}

/// Decode the server's JSON answer into the type the usual path decodes.
pub fn decode_body<T: DeserializeOwned>(server: &str, body: serde_json::Value) -> Result<T> {
    serde_json::from_value(body)
        .map_err(|e| anyhow::anyhow!("server {server} answered in an unexpected shape: {e}"))
}

fn operation_name(operation: &SessionOperation) -> &'static str {
    match operation {
        SessionOperation::Get => "lookup",
        SessionOperation::Stop { .. } => "stop",
        SessionOperation::Prompt(_) => "prompt",
        SessionOperation::Diff { .. } => "diff",
        SessionOperation::Timeline => "timeline",
    }
}

/// The parts of a `GetServerConnections` row that say why a server is not
/// connected and when it is retried.
fn describe_connection(connection: Option<&ServerConnectionStatus>) -> String {
    let Some(row) = connection else {
        return " (it is no longer in the server catalog)".to_string();
    };
    let state = match row.state {
        ConnectionState::Connecting => "connecting",
        ConnectionState::Online => "online",
        ConnectionState::Offline => "offline",
    };
    let mut parts = vec![format!("state {state}")];
    if let Some(error) = &row.last_error {
        parts.push(format!("last error: {error}"));
    }
    if row.consecutive_failures > 0 {
        parts.push(format!("{} failed attempts", row.consecutive_failures));
    }
    if let Some(next) = row.next_retry_ms {
        parts.push(format!("next retry in {:.1}s", next as f64 / 1000.0));
    }
    format!(" ({})", parts.join(", "))
}

/// The terminal bytes of an elevated PTY frame (`GET
/// /api/v1/sessions/{id}/pty`'s `terminal` events, base64 in JSON), or
/// `None` for anything else (event-stream frames, resizes, lifecycle frames).
pub fn pty_bytes(frame: &ElevatedFrame) -> Option<Vec<u8>> {
    let ElevatedFrame::Event {
        stream: ElevatedStreamKind::Pty,
        data,
        ..
    } = frame
    else {
        return None;
    };
    let payload: serde_json::Value = serde_json::from_str(data).ok()?;
    if payload.get("type")?.as_str()? != "terminal" {
        return None;
    }
    if payload.get("encoding").and_then(|e| e.as_str()).unwrap_or("base64") != "base64" {
        return None;
    }
    base64::engine::general_purpose::STANDARD
        .decode(payload.get("data")?.as_str()?)
        .ok()
}

/// `ah session view` of a session on server `server`, through the running
/// daemon: the daemon elevates the session (M2's `SubscribeSessionEvents`,
/// one more stream on its pooled connection) and the viewer renders the PTY
/// frames it forwards. The view is read-only — keys typed into it are
/// dropped, and the viewer's first one says so in the log; `ah session
/// prompt` reaches the session through the daemon. Leaving the viewer closes
/// the control connection, which releases the elevation.
pub async fn view_remote_session(session_id: &str, server: &str) -> Result<()> {
    use ah_server::rpc::client::{read_session_stream_frame, subscribe_session_events_on_stream};
    use std::sync::Arc;

    let Some(mut stream) = running_daemon_control_stream().await else {
        bail!("cannot view session {session_id}: the local daemon stopped answering");
    };
    let (subscription_id, server) =
        subscribe_session_events_on_stream(&mut stream, 1, session_id, server)
            .await
            .map_err(|e| {
                anyhow::anyhow!(
                    "cannot view session {session_id}: the local daemon could not stream it \
                     from server {server}: {e}"
                )
            })?;
    tracing::info!(session_id, server = %server, "viewing a remote session through the daemon");

    let (pty_tx, pty_rx) = crossbeam_channel::unbounded::<Vec<u8>>();
    let (keystroke_tx, mut keystroke_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
    // The viewer reads its seek floor from this; a brokered view has no
    // recording to seek in, so nothing is ever sent, but the sender lives as
    // long as the viewer.
    let (_backlog_floor_tx, backlog_floor_rx) = crossbeam_channel::unbounded::<u64>();
    let forward_session = session_id.to_string();
    let forward = tokio::spawn(async move {
        loop {
            match read_session_stream_frame(&mut stream).await {
                Ok((id, frame)) if id == subscription_id => {
                    if let Some(bytes) = pty_bytes(&frame) {
                        if pty_tx.send(bytes).is_err() {
                            return;
                        }
                    }
                    if let ElevatedFrame::Interrupted { error } = &frame {
                        tracing::warn!(session_id = %forward_session, %error, "the remote session's stream was interrupted; the daemon reconnects");
                    }
                    if matches!(frame, ElevatedFrame::Ended { .. }) {
                        return;
                    }
                }
                Ok(_) => continue,
                Err(error) => {
                    tracing::debug!(session_id = %forward_session, %error, "the daemon's session stream ended");
                    return;
                }
            }
        }
    });
    let drain_session = session_id.to_string();
    let drain = tokio::spawn(async move {
        let mut told = false;
        while keystroke_rx.recv().await.is_some() {
            if !told {
                tracing::warn!(
                    session_id = %drain_session,
                    "this view of a remote session is read-only; use `ah session prompt` to \
                     reach it"
                );
                told = true;
            }
        }
    });
    let deps = ah_tui::agent_session_loop::build_follower_session_view_deps(
        Arc::new(BrokeredShareApi {
            server: server.clone(),
        }),
        session_id.to_string(),
        pty_rx,
        keystroke_tx,
        None,
        None,
        backlog_floor_rx,
    );
    let result = ah_tui::agent_session_loop::run_session_viewer(deps).await;
    forward.abort();
    drain.abort();
    result
}

/// The Share popup of a session viewed through the daemon: sharing is the
/// session's server's to do, and the CLI holds no connection to it.
pub struct BrokeredShareApi {
    pub server: String,
}

impl BrokeredShareApi {
    fn refusal(&self, session_id: &str) -> String {
        format!(
            "session {session_id} runs on server {}; share it with \
             `ah session share --server {} {session_id}`",
            self.server, self.server
        )
    }
}

#[async_trait::async_trait]
impl ah_tui::view_model::share_modal::SessionShareApi for BrokeredShareApi {
    async fn create_session_share(
        &self,
        session_id: &str,
        _req: &ah_rest_api_contract::sharing::MintShareRequest,
    ) -> std::result::Result<ah_rest_api_contract::sharing::MintShareResponse, String> {
        Err(self.refusal(session_id))
    }

    async fn list_session_shares(
        &self,
        session_id: &str,
    ) -> std::result::Result<ah_rest_api_contract::sharing::ShareListResponse, String> {
        Err(self.refusal(session_id))
    }

    async fn revoke_session_share(
        &self,
        session_id: &str,
        _grant_id: &str,
    ) -> std::result::Result<(), String> {
        Err(self.refusal(session_id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pty_frame(data: serde_json::Value) -> ElevatedFrame {
        ElevatedFrame::Event {
            stream: ElevatedStreamKind::Pty,
            event: Some("pty".to_string()),
            id: None,
            data: data.to_string(),
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn only_terminal_pty_frames_carry_bytes() {
        let encoded = base64::engine::general_purpose::STANDARD.encode(b"hello\r\n");
        assert_eq!(
            pty_bytes(&pty_frame(serde_json::json!({
                "type": "terminal", "encoding": "base64", "data": encoded,
            }))),
            Some(b"hello\r\n".to_vec())
        );
        assert_eq!(
            pty_bytes(&pty_frame(serde_json::json!({
                "type": "terminal_resize", "cols": 80, "rows": 24,
            }))),
            None
        );
        let event_stream = ElevatedFrame::Event {
            stream: ElevatedStreamKind::Events,
            event: None,
            id: None,
            data: serde_json::json!({"type": "terminal", "data": encoded}).to_string(),
        };
        assert_eq!(pty_bytes(&event_stream), None);
        assert_eq!(
            pty_bytes(&ElevatedFrame::Connected {
                resumed: false,
                pty: true
            }),
            None
        );
        assert_eq!(
            pty_bytes(&pty_frame(serde_json::json!({
                "type": "terminal", "encoding": "base64", "data": "%%%",
            }))),
            None
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn replies_map_to_the_usual_path_a_remote_answer_or_an_error() {
        assert_eq!(
            interpret("s-1", "stop", SessionRouteReply::Local).unwrap(),
            Brokered::USUAL
        );
        assert_eq!(
            interpret(
                "s-1",
                "stop",
                SessionRouteReply::Remote {
                    server: "hub".to_string(),
                    body: serde_json::Value::Null,
                }
            )
            .unwrap(),
            Brokered::Remote {
                server: "hub".to_string(),
                body: serde_json::Value::Null
            }
        );
        let failed = interpret(
            "s-1",
            "stop",
            SessionRouteReply::RemoteFailed {
                server: "hub".to_string(),
                status: Some(409),
                error: "already ended".to_string(),
            },
        )
        .unwrap_err()
        .to_string();
        assert_eq!(
            failed,
            "the stop of session s-1 failed on server hub (409): already ended"
        );
        let offline = interpret(
            "s-1",
            "diff",
            SessionRouteReply::ServerOffline {
                server: "hub".to_string(),
                connection: Some(ServerConnectionStatus {
                    name: "hub".to_string(),
                    url: "http://127.0.0.1:1".to_string(),
                    state: ConnectionState::Offline,
                    protocol: None,
                    stream: false,
                    online_since: None,
                    last_seen: None,
                    probe_rtt_ms: None,
                    consecutive_failures: 3,
                    next_retry_ms: Some(4000),
                    address_index: 0,
                    connects: 1,
                    last_failure: None,
                    last_error: Some("connection failed".to_string()),
                    stopped_uploads: 0,
                    open_streams: Default::default(),
                }),
            },
        )
        .unwrap_err()
        .to_string();
        assert!(
            offline.contains(
                "runs on server hub, which is not connected (state offline, last error: \
                 connection failed, 3 failed attempts, next retry in 4.0s)"
            ),
            "{offline}"
        );
        let unknown = interpret(
            "s-1",
            "diff",
            SessionRouteReply::NotFound {
                session_id: "s-1".to_string(),
                searched: vec!["hub".to_string()],
                unreachable: vec!["lab: offline".to_string()],
            },
        )
        .unwrap();
        let Brokered::UsualPath {
            unknown: Some(note),
        } = unknown
        else {
            panic!("an unknown session keeps the usual path: {unknown:?}");
        };
        assert_eq!(
            note,
            "this machine's daemon does not hold it; not found on the connected servers \
             (hub); servers that could not be asked: lab: offline"
        );
        let error = with_unknown_note::<()>(Err(anyhow::anyhow!("404")), Some(note)).unwrap_err();
        assert!(format!("{error:#}").contains("not found on the connected servers"));
    }
}
