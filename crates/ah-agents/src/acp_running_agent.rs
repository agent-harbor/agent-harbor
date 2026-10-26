// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `RunningAgent` adapter on top of [`crate::acp_session::AcpAgentSession`].
//!
//! This is the SC32 ACP backend: it takes an already-constructed
//! `AcpAgentSession`, subscribes to its raw JSON-RPC broadcast, translates
//! each incoming notification into a `SessionEvent` via
//! `ah_acp_bridge::notification_to_session_event`, and republishes the
//! events on a `tokio::sync::broadcast` channel that any number of
//! subscribers can consume.
//!
//! See `specs/RunningAgent.md` for the trait surface and the
//! capability profile this adapter declares.

use std::sync::Arc;

use ah_acp_bridge::{acp_message_to_session_events, parse_acp_message};
use ah_core::task_manager::SessionEvent;
use ah_domain_types::AgentActivitySource;
use ah_running_agent::{
    AgentCapabilities, AgentInput, CommandRedirect, RunningAgent, RunningAgentError,
    RunningAgentResult,
};
use async_trait::async_trait;
use serde_json::Value;
use tokio::sync::{Mutex as TokioMutex, broadcast};
use tokio::task::JoinHandle;
use tracing::{debug, warn};

use crate::acp_session::AcpAgentSession;

/// Adapter that exposes an [`AcpAgentSession`] as a [`RunningAgent`].
///
/// The session is held behind an `Arc<TokioMutex<_>>` because the
/// underlying methods take `&mut self`. Locking is fine-grained (one
/// `send_prompt` per lock acquisition) so concurrent subscribers can
/// continue reading events while another caller drives input.
pub struct AcpRunningAgent {
    session_id: String,
    inner: Arc<TokioMutex<AcpAgentSession>>,
    events_tx: broadcast::Sender<SessionEvent>,
    /// Forwarder task that bridges `subscribe_raw()` → `events_tx`. Held
    /// to keep the task alive for the lifetime of this handle; aborted on
    /// drop so the session can be reused or torn down cleanly.
    forwarder: TokioMutex<Option<JoinHandle<()>>>,
}

impl AcpRunningAgent {
    /// Wrap an existing `AcpAgentSession`.
    ///
    /// The session must already have been `start()`ed so that the raw
    /// broadcast is live (otherwise `subscribe_raw()` returns `None` for
    /// sessions that don't have backlog enabled — in that case the
    /// adapter falls back to a no-op forwarder and only events emitted
    /// through `emit()` paths reach subscribers, which is sufficient for
    /// the test harness).
    pub fn new(session: AcpAgentSession) -> Self {
        let session_id = session.session_id().to_string();
        let inner = Arc::new(TokioMutex::new(session));
        let (events_tx, _) = broadcast::channel(256);

        let forwarder = {
            let inner = Arc::clone(&inner);
            let events_tx = events_tx.clone();
            let session_id = session_id.clone();
            tokio::spawn(async move {
                let mut raw_rx = {
                    let guard = inner.lock().await;
                    guard.subscribe_raw()
                };
                let mut raw_rx = match raw_rx.take() {
                    Some(rx) => rx,
                    None => {
                        debug!(
                            session_id = %session_id,
                            "AcpRunningAgent: raw broadcast disabled; forwarder is a no-op"
                        );
                        return;
                    }
                };
                loop {
                    match raw_rx.recv().await {
                        Ok(line) => {
                            for event in parse_raw_line_to_session_events(&line) {
                                let _ = events_tx.send(event);
                            }
                        }
                        Err(broadcast::error::RecvError::Closed) => break,
                        Err(broadcast::error::RecvError::Lagged(n)) => {
                            warn!(
                                session_id = %session_id,
                                lagged = n,
                                "AcpRunningAgent forwarder lagged; dropping older raw frames"
                            );
                            continue;
                        }
                    }
                }
            })
        };

        Self {
            session_id,
            inner,
            events_tx,
            forwarder: TokioMutex::new(Some(forwarder)),
        }
    }

    /// Borrow the wrapped session. Useful for tests that need to push
    /// events directly into the underlying buffer.
    pub fn inner(&self) -> Arc<TokioMutex<AcpAgentSession>> {
        Arc::clone(&self.inner)
    }
}

impl Drop for AcpRunningAgent {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.forwarder.try_lock() {
            if let Some(handle) = guard.take() {
                handle.abort();
            }
        }
    }
}

/// Take an outgoing JSON-RPC line as produced by the agent's stdout and
/// reshape it into zero or more [`SessionEvent`]s.
///
/// Uses `ah_acp_bridge::parse_acp_message` to recover a typed `AcpMessage`
/// and then `ah_acp_bridge::acp_message_to_session_events` to fan it out
/// into one or more canonical [`SessionEvent`]s. Lines we cannot parse
/// (responses to outbound requests, control frames) become a single
/// [`SessionEvent::RawAcpMessage`] so observers can still see them.
fn parse_raw_line_to_session_events(line: &str) -> Vec<SessionEvent> {
    let value: Value = match serde_json::from_str(line) {
        Ok(v) => v,
        Err(_) => return Vec::new(),
    };

    let method = value.get("method").and_then(|m| m.as_str()).map(String::from);
    let session_id = value
        .get("params")
        .and_then(|p| p.get("sessionId"))
        .and_then(|s| s.as_str())
        .map(String::from);

    // Structured path: typed ACP message → canonical SessionEvents.
    if let Ok(msg) = parse_acp_message(&value) {
        let events = acp_message_to_session_events(&msg);
        if !events.is_empty() {
            return events;
        }
    }

    // Fallback: surface the raw frame so subscribers can still observe it.
    vec![SessionEvent::RawAcpMessage {
        raw_json: line.to_string(),
        method,
        session_id,
        ts: chrono::Utc::now(),
    }]
}

#[async_trait]
impl RunningAgent for AcpRunningAgent {
    fn session_id(&self) -> &str {
        &self.session_id
    }

    fn capabilities(&self) -> AgentCapabilities {
        AgentCapabilities::ACP
    }

    async fn send_input(&self, input: AgentInput) -> RunningAgentResult<()> {
        match input {
            AgentInput::Prompt(text) => {
                let mut guard = self.inner.lock().await;
                guard
                    .send_prompt(&text)
                    .await
                    .map_err(|e| RunningAgentError::SendFailed(format!("send_prompt: {e}")))
            }
            AgentInput::Keystrokes(_) => Err(RunningAgentError::not_supported(
                "AcpRunningAgent does not accept Keystrokes; use a PTY backend",
            )),
            AgentInput::AcpRequest(value) => {
                // Use the JSON-RPC stdin channel that the session exposes
                // via send_prompt's underlying helper. The session's
                // internal `send_to_agent` is private; we re-encode the
                // value as a one-shot `respond_to_permission`-shaped path
                // is the wrong tool. Instead, the cleanest in-tree route
                // is to call into the session through its public surface:
                // for now we surface this as an explicit not-supported
                // until acp_session exposes a generic `send_raw` method.
                //
                // The trait contract still holds: the variant exists so
                // callers can express intent; the actual delivery lands
                // when the session crate exposes a generic JSON-RPC
                // injection helper (tracked as a follow-up in
                // specs/RunningAgent.md).
                let _ = value;
                Err(RunningAgentError::not_supported(
                    "AcpRunningAgent: generic AcpRequest passthrough pending acp_session::send_raw",
                ))
            }
        }
    }

    fn subscribe_events(&self) -> broadcast::Receiver<SessionEvent> {
        self.events_tx.subscribe()
    }

    async fn set_model(&self, model_id: &str) -> RunningAgentResult<()> {
        let mut guard = self.inner.lock().await;
        guard
            .set_model(model_id)
            .await
            .map_err(|e| RunningAgentError::SendFailed(format!("set_model: {e}")))
    }

    async fn respond_to_permission(&self, req_id: &str, allow: bool) -> RunningAgentResult<()> {
        let mut guard = self.inner.lock().await;
        guard
            .respond_to_permission(req_id, allow)
            .await
            .map_err(|e| RunningAgentError::SendFailed(format!("respond_to_permission: {e}")))
    }

    async fn stop(&self) -> RunningAgentResult<()> {
        let mut guard = self.inner.lock().await;
        guard
            .stop()
            .await
            .map_err(|e| RunningAgentError::Transport(format!("stop: {e}")))
    }

    async fn wait_for_exit(&self) -> RunningAgentResult<i32> {
        // AcpAgentSession::run_until_ended waits for the internal `ended`
        // flag to flip. The session does not surface an exit code, so we
        // return 0 on normal completion. Failures during the run are
        // surfaced through SessionEvent::Status before exit.
        let mut guard = self.inner.lock().await;
        guard
            .run_until_ended()
            .await
            .map_err(|e| RunningAgentError::Transport(format!("wait_for_exit: {e}")))?;
        Ok(0)
    }

    async fn set_command_redirect(&self, redirect: CommandRedirect) -> RunningAgentResult<()> {
        // Delegate to the owned session. `set_command_redirect` only mutates a
        // small shared slot, so it never blocks on agent I/O.
        let guard = self.inner.lock().await;
        guard.set_command_redirect(redirect);
        Ok(())
    }

    async fn is_running(&self) -> bool {
        // We can't peek at the session's private `ended` flag without
        // taking the lock; do so non-blockingly to keep this method cheap.
        match self.inner.try_lock() {
            Ok(guard) => {
                // The session is considered "running" if it isn't in a
                // terminal state. Use the session id presence as a proxy
                // (it's always set post-start) and the state poll method
                // via get_translated_events as a tie-breaker is overkill;
                // until acp_session exposes an `is_ended()` accessor,
                // optimistically return true while we hold a lock.
                let _ = guard;
                true
            }
            // Locked == busy == running.
            Err(_) => true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp_session::AcpSessionConfig;
    use ah_domain_types::AcpLaunchCommand;
    use std::path::PathBuf;

    fn test_config(socket_dir: PathBuf) -> AcpSessionConfig {
        AcpSessionConfig {
            agent_command: AcpLaunchCommand::from_command_string("/bin/sh -c 'sleep 0.1'")
                .expect("command"),
            workspace_dir: None,
            session_socket_dir: socket_dir,
            sandbox_config: None,
            initial_prompt: None,
            protocol_version: 1,
            pty_cols: 80,
            pty_rows: 24,
            session_socket_grace_period_ms: 1000,
            // Enable raw broadcast so the adapter's forwarder is active.
            backlog_size: 16,
            event_cache_size: 16,
            task_manager_socket: None,
            agent_env_vars: Vec::new(),
        }
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn adapter_session_id_matches_inner() {
        let tmp = tempfile::tempdir().unwrap();
        let session = AcpAgentSession::new("sid-abc".into(), test_config(tmp.path().to_path_buf()))
            .expect("create");
        let agent = AcpRunningAgent::new(session);
        assert_eq!(agent.session_id(), "sid-abc");
        assert!(agent.capabilities().structured_prompt);
        assert!(!agent.capabilities().raw_terminal_input);
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn keystrokes_rejected_for_acp() {
        let tmp = tempfile::tempdir().unwrap();
        let session = AcpAgentSession::new("sid".into(), test_config(tmp.path().to_path_buf()))
            .expect("create");
        let agent = AcpRunningAgent::new(session);
        let err = agent
            .send_input(AgentInput::Keystrokes(vec![1, 2, 3]))
            .await
            .expect_err("must reject");
        assert!(matches!(err, RunningAgentError::NotSupported(_)));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn raw_line_translates_to_raw_event_when_unstructured() {
        let line = r#"{"jsonrpc":"2.0","id":42,"result":{"ok":true}}"#;
        let events = parse_raw_line_to_session_events(line);
        assert_eq!(events.len(), 1);
        match &events[0] {
            SessionEvent::RawAcpMessage { raw_json, .. } => assert!(raw_json.contains("jsonrpc")),
            other => panic!("unexpected event: {:?}", other),
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn raw_line_translates_session_update_to_canonical_event() {
        // A session/update notification carrying an agent_message_chunk
        // should fan out into a non-raw, structured SessionEvent via the
        // ah_acp_bridge translator.
        let line = serde_json::json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "sess-1",
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": { "type": "text", "text": "ok" }
                }
            }
        })
        .to_string();
        let events = parse_raw_line_to_session_events(&line);
        assert!(
            !events.is_empty(),
            "expected at least one event from session/update"
        );
        assert!(
            events.iter().any(|e| !matches!(e, SessionEvent::RawAcpMessage { .. })),
            "expected a structured event, got: {:?}",
            events
        );
    }
}
