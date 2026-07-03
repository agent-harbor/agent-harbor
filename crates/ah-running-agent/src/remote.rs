// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Remote implementation of [`RunningAgent`] backed by an HTTP/QUIC
//! transport.
//!
//! The transport is abstracted via the [`RemoteAgentTransport`] trait so
//! this crate stays dependency-light. Production callers wire it up to
//! `ah-rest-client::RestClient`; tests use [`MockRemoteAgentTransport`].
//!
//! The hybrid ACP server uses the same trait: when a REST handler
//! receives `POST /api/v1/sessions/{id}/input` for an executor-resident
//! session, it forwards the call as a `SendInput` PullRpc; for an
//! in-process session it dispatches to a local `Box<dyn RunningAgent>`.
//! Both routes converge on the same [`RemoteRunningAgent::send_input`]
//! semantics on the client side.

use std::sync::Arc;

use ah_core::task_manager::SessionEvent;
use async_trait::async_trait;
use tokio::sync::{Mutex as TokioMutex, broadcast};
use tokio::task::JoinHandle;
use tracing::{debug, warn};

use crate::{AgentCapabilities, AgentInput, RunningAgent, RunningAgentResult};

/// Transport abstraction used by [`RemoteRunningAgent`].
///
/// Production implementations target `ah-rest-server` over HTTP+SSE plus
/// the executor-control QUIC dispatch. Tests stub the trait with
/// [`MockRemoteAgentTransport`].
///
/// All methods are async and fallible; failures propagate as
/// [`RunningAgentError::Transport`].
#[async_trait]
pub trait RemoteAgentTransport: Send + Sync {
    /// Stable session id this transport is bound to.
    fn session_id(&self) -> &str;

    /// Capabilities reported by the remote backend. Returned as a value
    /// so the trait stays object-safe.
    fn capabilities(&self) -> AgentCapabilities;

    /// `POST /api/v1/sessions/{id}/input`
    async fn send_input(&self, input: AgentInput) -> RunningAgentResult<()>;

    /// Open an SSE stream of [`SessionEvent`]s.
    ///
    /// The transport returns a receiver and an opaque join handle; the
    /// adapter is responsible for aborting the handle on drop.
    async fn open_event_stream(&self) -> RunningAgentResult<EventStreamHandle>;

    /// `POST /api/v1/sessions/{id}/model`
    async fn set_model(&self, model_id: &str) -> RunningAgentResult<()>;

    /// `POST /api/v1/sessions/{id}/permissions/{req_id}`
    async fn respond_to_permission(&self, req_id: &str, allow: bool) -> RunningAgentResult<()>;

    /// `POST /api/v1/sessions/{id}/stop`
    async fn stop(&self) -> RunningAgentResult<()>;

    /// `GET /api/v1/sessions/{id}` (status field). Returns `true` when
    /// the session is in a runnable state.
    async fn is_running(&self) -> RunningAgentResult<bool>;
}

/// Handle returned by [`RemoteAgentTransport::open_event_stream`].
///
/// The receiver carries deserialised events; the join handle is the
/// background task driving the underlying transport. The
/// [`RemoteRunningAgent`] aborts it on drop.
pub struct EventStreamHandle {
    pub receiver: tokio::sync::mpsc::Receiver<RunningAgentResult<SessionEvent>>,
    pub task: JoinHandle<()>,
}

/// HTTP/QUIC-backed implementation of [`RunningAgent`].
///
/// Holds a transport (typically an `Arc<RestClientRemoteTransport>`),
/// an event broadcast that fan-outs SSE deliveries to local subscribers,
/// and a join handle for the SSE drain task.
pub struct RemoteRunningAgent {
    session_id: String,
    capabilities: AgentCapabilities,
    transport: Arc<dyn RemoteAgentTransport>,
    events_tx: broadcast::Sender<SessionEvent>,
    sse_task: TokioMutex<Option<JoinHandle<()>>>,
    exit_signal: Arc<tokio::sync::Notify>,
    exit_state: Arc<TokioMutex<RemoteExitState>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RemoteExitState {
    Live,
    Exited(i32),
}

impl RemoteRunningAgent {
    /// Wrap a transport and start consuming its SSE stream.
    ///
    /// The capability profile is taken from the transport (the server is
    /// the source of truth — the backend may be ACP, PTY, or another
    /// remote forwarder).
    pub async fn connect(transport: Arc<dyn RemoteAgentTransport>) -> RunningAgentResult<Self> {
        let session_id = transport.session_id().to_string();
        let capabilities = transport.capabilities();
        let (events_tx, _) = broadcast::channel(256);
        let exit_signal = Arc::new(tokio::sync::Notify::new());
        let exit_state = Arc::new(TokioMutex::new(RemoteExitState::Live));

        let handle = transport.open_event_stream().await?;
        let sse_task = spawn_sse_forwarder(
            session_id.clone(),
            handle,
            events_tx.clone(),
            Arc::clone(&exit_state),
            Arc::clone(&exit_signal),
        );

        Ok(Self {
            session_id,
            capabilities,
            transport,
            events_tx,
            sse_task: TokioMutex::new(Some(sse_task)),
            exit_signal,
            exit_state,
        })
    }
}

impl Drop for RemoteRunningAgent {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.sse_task.try_lock() {
            if let Some(handle) = guard.take() {
                handle.abort();
            }
        }
    }
}

fn spawn_sse_forwarder(
    session_id: String,
    handle: EventStreamHandle,
    events_tx: broadcast::Sender<SessionEvent>,
    exit_state: Arc<TokioMutex<RemoteExitState>>,
    exit_signal: Arc<tokio::sync::Notify>,
) -> JoinHandle<()> {
    let EventStreamHandle {
        mut receiver,
        task: _underlying_task,
    } = handle;
    tokio::spawn(async move {
        while let Some(item) = receiver.recv().await {
            match item {
                Ok(event) => {
                    // If we observe a terminal Status event, flip the
                    // exit signal so wait_for_exit can return.
                    if let SessionEvent::Status { status, .. } = &event {
                        use ah_domain_types::TaskState;
                        if matches!(
                            status,
                            TaskState::Completed | TaskState::Failed | TaskState::Cancelled
                        ) {
                            let code = if matches!(status, TaskState::Completed) {
                                0
                            } else {
                                1
                            };
                            *exit_state.lock().await = RemoteExitState::Exited(code);
                            exit_signal.notify_waiters();
                        }
                    }
                    let _ = events_tx.send(event);
                }
                Err(err) => {
                    warn!(
                        session_id = %session_id,
                        error = %err,
                        "RemoteRunningAgent SSE error; closing forwarder"
                    );
                    break;
                }
            }
        }
        debug!(session_id = %session_id, "RemoteRunningAgent SSE forwarder done");
    })
}

#[async_trait]
impl RunningAgent for RemoteRunningAgent {
    fn session_id(&self) -> &str {
        &self.session_id
    }

    fn capabilities(&self) -> AgentCapabilities {
        self.capabilities
    }

    async fn send_input(&self, input: AgentInput) -> RunningAgentResult<()> {
        self.transport.send_input(input).await
    }

    fn subscribe_events(&self) -> broadcast::Receiver<SessionEvent> {
        self.events_tx.subscribe()
    }

    async fn set_model(&self, model_id: &str) -> RunningAgentResult<()> {
        self.transport.set_model(model_id).await
    }

    async fn respond_to_permission(&self, req_id: &str, allow: bool) -> RunningAgentResult<()> {
        self.transport.respond_to_permission(req_id, allow).await
    }

    async fn stop(&self) -> RunningAgentResult<()> {
        let res = self.transport.stop().await;
        // Even on transport error, surface the exit locally so
        // wait_for_exit watchers don't hang.
        *self.exit_state.lock().await = RemoteExitState::Exited(0);
        self.exit_signal.notify_waiters();
        res
    }

    async fn wait_for_exit(&self) -> RunningAgentResult<i32> {
        loop {
            match *self.exit_state.lock().await {
                RemoteExitState::Live => {}
                RemoteExitState::Exited(code) => return Ok(code),
            }
            self.exit_signal.notified().await;
        }
    }

    async fn is_running(&self) -> bool {
        if matches!(*self.exit_state.lock().await, RemoteExitState::Exited(_)) {
            return false;
        }
        self.transport.is_running().await.unwrap_or(true)
    }
}

// =============================================================================
// Mock transport for tests
// =============================================================================

/// Test-only [`RemoteAgentTransport`] that records calls and replays a
/// scripted SSE stream.
pub struct MockRemoteAgentTransport {
    session_id: String,
    capabilities: AgentCapabilities,
    scripted_events: TokioMutex<Vec<SessionEvent>>,
    pub recorded_inputs: Arc<TokioMutex<Vec<AgentInput>>>,
    pub recorded_models: Arc<TokioMutex<Vec<String>>>,
    pub recorded_permissions: Arc<TokioMutex<Vec<(String, bool)>>>,
    pub stop_called: Arc<TokioMutex<bool>>,
}

impl MockRemoteAgentTransport {
    pub fn new(session_id: impl Into<String>, scripted_events: Vec<SessionEvent>) -> Self {
        Self {
            session_id: session_id.into(),
            capabilities: AgentCapabilities {
                structured_prompt: true,
                set_model: true,
                permission_callbacks: true,
                raw_terminal_input: false,
                remote: true,
                command_redirect: false,
            },
            scripted_events: TokioMutex::new(scripted_events),
            recorded_inputs: Arc::new(TokioMutex::new(Vec::new())),
            recorded_models: Arc::new(TokioMutex::new(Vec::new())),
            recorded_permissions: Arc::new(TokioMutex::new(Vec::new())),
            stop_called: Arc::new(TokioMutex::new(false)),
        }
    }
}

#[async_trait]
impl RemoteAgentTransport for MockRemoteAgentTransport {
    fn session_id(&self) -> &str {
        &self.session_id
    }

    fn capabilities(&self) -> AgentCapabilities {
        self.capabilities
    }

    async fn send_input(&self, input: AgentInput) -> RunningAgentResult<()> {
        self.recorded_inputs.lock().await.push(input);
        Ok(())
    }

    async fn open_event_stream(&self) -> RunningAgentResult<EventStreamHandle> {
        let events: Vec<SessionEvent> = std::mem::take(&mut *self.scripted_events.lock().await);
        let (tx, rx) = tokio::sync::mpsc::channel(events.len().max(1));
        let task = tokio::spawn(async move {
            for evt in events {
                if tx.send(Ok(evt)).await.is_err() {
                    break;
                }
            }
        });
        Ok(EventStreamHandle { receiver: rx, task })
    }

    async fn set_model(&self, model_id: &str) -> RunningAgentResult<()> {
        self.recorded_models.lock().await.push(model_id.to_string());
        Ok(())
    }

    async fn respond_to_permission(&self, req_id: &str, allow: bool) -> RunningAgentResult<()> {
        self.recorded_permissions.lock().await.push((req_id.to_string(), allow));
        Ok(())
    }

    async fn stop(&self) -> RunningAgentResult<()> {
        *self.stop_called.lock().await = true;
        Ok(())
    }

    async fn is_running(&self) -> RunningAgentResult<bool> {
        Ok(!*self.stop_called.lock().await)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use std::time::Duration;

    fn status(state: ah_core::TaskState) -> SessionEvent {
        SessionEvent::Status {
            status: state,
            ts: Utc::now(),
        }
    }

    #[tokio::test]
    async fn remote_forwards_input_to_transport() {
        let transport = Arc::new(MockRemoteAgentTransport::new("s1", vec![]));
        let agent = RemoteRunningAgent::connect(transport.clone()).await.expect("connect");

        agent.send_input(AgentInput::Prompt("hi".to_string())).await.expect("send");
        agent.set_model("opus").await.expect("model");
        agent.respond_to_permission("req-7", true).await.expect("perm");

        assert_eq!(transport.recorded_inputs.lock().await.len(), 1);
        assert_eq!(transport.recorded_models.lock().await.len(), 1);
        assert_eq!(transport.recorded_permissions.lock().await.len(), 1);
    }

    #[tokio::test]
    async fn remote_forwards_sse_events_to_subscribers() {
        let evt = status(ah_core::TaskState::Running);
        let transport = Arc::new(MockRemoteAgentTransport::new("s2", vec![evt]));
        let agent = RemoteRunningAgent::connect(transport).await.expect("connect");
        let mut rx = agent.subscribe_events();
        let received = tokio::time::timeout(Duration::from_millis(500), rx.recv())
            .await
            .expect("timed out")
            .expect("recv");
        assert!(matches!(received, SessionEvent::Status { .. }));
    }

    #[tokio::test]
    async fn remote_terminal_status_event_triggers_wait_for_exit() {
        let events = vec![status(ah_core::TaskState::Completed)];
        let transport = Arc::new(MockRemoteAgentTransport::new("s3", events));
        let agent = RemoteRunningAgent::connect(transport).await.expect("connect");
        let code = tokio::time::timeout(Duration::from_millis(500), agent.wait_for_exit())
            .await
            .expect("timed out")
            .expect("ok");
        assert_eq!(code, 0);
        assert!(!agent.is_running().await);
    }

    #[tokio::test]
    async fn remote_stop_releases_wait_for_exit() {
        let transport = Arc::new(MockRemoteAgentTransport::new("s4", vec![]));
        let agent = Arc::new(RemoteRunningAgent::connect(transport).await.expect("connect"));
        let cloned = Arc::clone(&agent);
        let waiter = tokio::spawn(async move { cloned.wait_for_exit().await });
        tokio::time::sleep(Duration::from_millis(10)).await;
        agent.stop().await.expect("stop");
        let code = tokio::time::timeout(Duration::from_millis(500), waiter)
            .await
            .expect("timed out")
            .expect("join")
            .expect("ok");
        assert_eq!(code, 0);
        assert!(!agent.is_running().await);
    }
}
