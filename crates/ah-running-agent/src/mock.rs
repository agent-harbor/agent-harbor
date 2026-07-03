// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! In-memory mock implementation of [`RunningAgent`] for tests.
//!
//! `MockRunningAgent` records every input sent through it and emits a
//! caller-supplied sequence of [`SessionEvent`]s on a tokio interval. The
//! events fire as soon as the mock is constructed, which makes tests
//! straightforward: subscribe, send input, await events. There is no
//! background thread bookkeeping for callers to manage.
//!
//! ```rust,ignore
//! use ah_running_agent::{mock::MockRunningAgent, AgentInput, RunningAgent};
//! use ah_core::task_manager::SessionEvent;
//! use chrono::Utc;
//!
//! # async fn example() -> anyhow::Result<()> {
//! let events = vec![SessionEvent::Status {
//!     status: ah_domain_types::TaskState::Running,
//!     ts: Utc::now(),
//! }];
//! let agent = MockRunningAgent::new("test-session", events);
//! let mut rx = agent.subscribe_events();
//! agent.send_input(AgentInput::Prompt("hi".to_string())).await?;
//! let _evt = rx.recv().await?;
//! # Ok(())
//! # }
//! ```

use std::sync::Arc;
use std::time::Duration;

use ah_core::task_manager::SessionEvent;
use async_trait::async_trait;
use tokio::sync::{Mutex, broadcast};

use crate::{AgentCapabilities, AgentInput, RunningAgent, RunningAgentError, RunningAgentResult};

/// In-memory test double for [`RunningAgent`].
#[derive(Clone)]
pub struct MockRunningAgent {
    session_id: String,
    capabilities: AgentCapabilities,
    /// Inputs are pushed here in the order they were received. Tests can
    /// snapshot via [`MockRunningAgent::recorded_inputs`].
    inputs: Arc<Mutex<Vec<AgentInput>>>,
    /// Models set via `set_model`.
    models: Arc<Mutex<Vec<String>>>,
    /// Permission responses dispatched via `respond_to_permission`.
    permissions: Arc<Mutex<Vec<(String, bool)>>>,
    /// Broadcast channel for scripted events.
    events_tx: broadcast::Sender<SessionEvent>,
    /// `true` once `stop()` has been observed (also signalled via
    /// `exit_signal`).
    stopped: Arc<Mutex<bool>>,
    exit_signal: Arc<tokio::sync::Notify>,
    /// Exit code returned by `wait_for_exit` once `stop()` is invoked.
    exit_code: Arc<Mutex<i32>>,
}

impl MockRunningAgent {
    /// Create a mock and immediately schedule the supplied events to fire
    /// at 5 ms intervals. The events fire even if no subscriber is
    /// attached — the broadcast channel buffers up to 64 events for a
    /// late joiner; beyond that, the oldest events are dropped (standard
    /// `tokio::sync::broadcast` semantics).
    pub fn new(session_id: impl Into<String>, scripted_events: Vec<SessionEvent>) -> Self {
        Self::with_capabilities(session_id, scripted_events, AgentCapabilities::MOCK)
    }

    /// Same as [`Self::new`] but lets the caller declare a custom
    /// capability profile (useful for testing `NotSupported` branches).
    pub fn with_capabilities(
        session_id: impl Into<String>,
        scripted_events: Vec<SessionEvent>,
        capabilities: AgentCapabilities,
    ) -> Self {
        let (events_tx, _) = broadcast::channel(64);
        let agent = Self {
            session_id: session_id.into(),
            capabilities,
            inputs: Arc::new(Mutex::new(Vec::new())),
            models: Arc::new(Mutex::new(Vec::new())),
            permissions: Arc::new(Mutex::new(Vec::new())),
            events_tx: events_tx.clone(),
            stopped: Arc::new(Mutex::new(false)),
            exit_signal: Arc::new(tokio::sync::Notify::new()),
            exit_code: Arc::new(Mutex::new(0)),
        };

        if !scripted_events.is_empty() {
            let tx = events_tx;
            tokio::spawn(async move {
                for evt in scripted_events {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                    // Best-effort: if no subscriber, the send returns Err
                    // but we still want to walk the script for the next
                    // late joiner that joins before backlog overflows.
                    let _ = tx.send(evt);
                }
            });
        }

        agent
    }

    /// Snapshot of every input observed so far.
    pub async fn recorded_inputs(&self) -> Vec<AgentInput> {
        self.inputs.lock().await.clone()
    }

    /// Snapshot of every model id passed to `set_model`.
    pub async fn recorded_models(&self) -> Vec<String> {
        self.models.lock().await.clone()
    }

    /// Snapshot of every permission response.
    pub async fn recorded_permissions(&self) -> Vec<(String, bool)> {
        self.permissions.lock().await.clone()
    }

    /// Push a single event into the broadcast channel.
    pub fn emit(&self, event: SessionEvent) {
        let _ = self.events_tx.send(event);
    }

    /// Configure the exit code returned by `wait_for_exit`. The default is
    /// 0. Call before invoking `stop()` for a clean signal.
    pub async fn set_exit_code(&self, code: i32) {
        *self.exit_code.lock().await = code;
    }
}

#[async_trait]
impl RunningAgent for MockRunningAgent {
    fn session_id(&self) -> &str {
        &self.session_id
    }

    fn capabilities(&self) -> AgentCapabilities {
        self.capabilities
    }

    async fn send_input(&self, input: AgentInput) -> RunningAgentResult<()> {
        // Honour the declared capability profile so tests of NotSupported
        // branches can drive the mock against the same code paths.
        match &input {
            AgentInput::Keystrokes(_) if !self.capabilities.raw_terminal_input => {
                return Err(RunningAgentError::not_supported("send_input(Keystrokes)"));
            }
            AgentInput::Prompt(_) if !self.capabilities.structured_prompt => {
                return Err(RunningAgentError::not_supported("send_input(Prompt)"));
            }
            _ => {}
        }
        self.inputs.lock().await.push(input);
        Ok(())
    }

    fn subscribe_events(&self) -> broadcast::Receiver<SessionEvent> {
        self.events_tx.subscribe()
    }

    async fn set_model(&self, model_id: &str) -> RunningAgentResult<()> {
        if !self.capabilities.set_model {
            return Err(RunningAgentError::not_supported("set_model"));
        }
        self.models.lock().await.push(model_id.to_string());
        Ok(())
    }

    async fn respond_to_permission(&self, req_id: &str, allow: bool) -> RunningAgentResult<()> {
        if !self.capabilities.permission_callbacks {
            return Err(RunningAgentError::not_supported("respond_to_permission"));
        }
        self.permissions.lock().await.push((req_id.to_string(), allow));
        Ok(())
    }

    async fn stop(&self) -> RunningAgentResult<()> {
        *self.stopped.lock().await = true;
        self.exit_signal.notify_waiters();
        Ok(())
    }

    async fn wait_for_exit(&self) -> RunningAgentResult<i32> {
        loop {
            if *self.stopped.lock().await {
                return Ok(*self.exit_code.lock().await);
            }
            self.exit_signal.notified().await;
        }
    }

    async fn is_running(&self) -> bool {
        !*self.stopped.lock().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;

    fn status_event() -> SessionEvent {
        SessionEvent::Status {
            status: ah_core::TaskState::Running,
            ts: Utc::now(),
        }
    }

    #[tokio::test]
    async fn mock_records_inputs() {
        let agent = MockRunningAgent::new("s1", vec![]);
        agent.send_input(AgentInput::Prompt("hello".to_string())).await.expect("send");
        agent.send_input(AgentInput::Keystrokes(vec![0x0a])).await.expect("send");

        let recorded = agent.recorded_inputs().await;
        assert_eq!(recorded.len(), 2);
        match &recorded[0] {
            AgentInput::Prompt(s) => assert_eq!(s, "hello"),
            other => panic!("unexpected input: {:?}", other),
        }
    }

    #[tokio::test]
    async fn mock_emits_scripted_events() {
        let agent = MockRunningAgent::new("s2", vec![status_event(), status_event()]);
        let mut rx = agent.subscribe_events();
        // The first scripted event sleeps 5 ms; a generous timeout absorbs
        // CI jitter without making the test slow.
        let evt = tokio::time::timeout(Duration::from_millis(500), rx.recv())
            .await
            .expect("did not receive event in time")
            .expect("recv");
        assert!(matches!(evt, SessionEvent::Status { .. }));
    }

    #[tokio::test]
    async fn mock_honours_capability_profile() {
        let cap = AgentCapabilities {
            structured_prompt: true,
            set_model: false,
            permission_callbacks: false,
            raw_terminal_input: false,
            remote: false,
            command_redirect: false,
        };
        let agent = MockRunningAgent::with_capabilities("s3", vec![], cap);
        let err = agent
            .send_input(AgentInput::Keystrokes(vec![1, 2, 3]))
            .await
            .expect_err("must reject keystrokes");
        assert!(matches!(err, RunningAgentError::NotSupported(_)));
        let err = agent.set_model("opus").await.expect_err("must reject set_model");
        assert!(matches!(err, RunningAgentError::NotSupported(_)));
        let err = agent
            .respond_to_permission("req-1", true)
            .await
            .expect_err("must reject permissions");
        assert!(matches!(err, RunningAgentError::NotSupported(_)));
    }

    #[tokio::test]
    async fn mock_rejects_command_redirect_by_default() {
        use crate::CommandRedirect;
        let agent = MockRunningAgent::new("s-redirect", vec![]);
        // The mock relies on the trait's default `set_command_redirect`, which
        // returns NotSupported — mirroring a backend that cannot honor a
        // redirect.
        let err = agent
            .set_command_redirect(CommandRedirect::Remote {
                command_exec_socket: std::path::PathBuf::from("/tmp/x.sock"),
                exec_nonce: None,
            })
            .await
            .expect_err("mock must reject command redirect");
        assert!(matches!(err, RunningAgentError::NotSupported(_)));
    }

    #[tokio::test]
    async fn mock_stop_wakes_wait_for_exit() {
        let agent = MockRunningAgent::new("s4", vec![]);
        agent.set_exit_code(7).await;
        let cloned = agent.clone();
        let waiter = tokio::spawn(async move { cloned.wait_for_exit().await });

        tokio::time::sleep(Duration::from_millis(10)).await;
        assert!(agent.is_running().await);
        agent.stop().await.expect("stop");

        let code = tokio::time::timeout(Duration::from_millis(500), waiter)
            .await
            .expect("waited")
            .expect("join")
            .expect("ok");
        assert_eq!(code, 7);
        assert!(!agent.is_running().await);
    }
}
