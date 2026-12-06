// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::collections::HashMap;
use std::sync::Arc;

use ah_core::task_manager_wire::TaskManagerMessage;
use tokio::sync::{Mutex, broadcast};

use crate::dependencies::TaskController;
use crate::task_socket::TaskSocketHub;
use async_trait::async_trait;

/// A single inbound frame captured by [`TestTaskController`] so terminal-WS
/// tests can assert that keystrokes / resizes actually reached the controller
/// (the `InjectInput` boundary that stands in for the agent's TTY).
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code)]
pub enum InjectedFrame {
    Bytes(Vec<u8>),
    Resize(u16, u16),
    /// The Manager's answer to a question the session's recorder parked
    /// (`TaskController::deliver_manager_question_answer`).
    ManagerQuestionAnswer(Vec<u8>),
    /// A person's decision on a request the session's launcher parked
    /// (`TaskController::deliver_gate_decision`).
    GateDecision(ah_core::task_manager_wire::GateDecisionPayload),
}

/// Lightweight TaskController for tests that need PTY/CommandChunk fanout
/// without the real TaskExecutor. Backed by TaskSocketHub so backlog/live
/// semantics match production code.
#[derive(Clone, Default)]
#[allow(dead_code)]
pub struct TestTaskController {
    hub: Arc<TaskSocketHub>,
    injected: Arc<Mutex<HashMap<String, Vec<InjectedFrame>>>>,
}

impl TestTaskController {
    #[allow(dead_code)]
    pub fn new() -> Self {
        Self {
            hub: Arc::new(TaskSocketHub::new()),
            injected: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Inject a PTY/CommandChunk frame for the given session.
    #[allow(dead_code)]
    pub async fn push(&self, session: &str, msg: TaskManagerMessage) {
        self.hub.record(session, msg).await;
    }

    /// Return the inbound frames the controller received for a session (input
    /// bytes and resizes forwarded over the terminal WS).
    #[allow(dead_code)]
    pub async fn injected_frames(&self, session: &str) -> Vec<InjectedFrame> {
        self.injected.lock().await.get(session).cloned().unwrap_or_default()
    }
}

#[async_trait]
impl TaskController for TestTaskController {
    async fn stop_task(&self, _session_id: &str) -> anyhow::Result<()> {
        Ok(())
    }

    async fn pause_task(&self, _session_id: &str) -> anyhow::Result<()> {
        Ok(())
    }

    async fn resume_task(&self, _session_id: &str) -> anyhow::Result<()> {
        Ok(())
    }

    async fn inject_message(&self, session_id: &str, message: &str) -> anyhow::Result<()> {
        self.injected
            .lock()
            .await
            .entry(session_id.to_string())
            .or_default()
            .push(InjectedFrame::Bytes(message.as_bytes().to_vec()));
        Ok(())
    }

    async fn deliver_manager_question_answer(
        &self,
        session_id: &str,
        answer: &str,
    ) -> anyhow::Result<()> {
        self.injected.lock().await.entry(session_id.to_string()).or_default().push(
            InjectedFrame::ManagerQuestionAnswer(answer.as_bytes().to_vec()),
        );
        Ok(())
    }

    async fn deliver_gate_decision(
        &self,
        session_id: &str,
        decision: ah_core::task_manager_wire::GateDecisionPayload,
    ) -> anyhow::Result<()> {
        self.injected
            .lock()
            .await
            .entry(session_id.to_string())
            .or_default()
            .push(InjectedFrame::GateDecision(decision));
        Ok(())
    }

    async fn structured_prompt_ready(&self, _session_id: &str) -> bool {
        true
    }

    async fn send_prompt(
        &self,
        session_id: &str,
        message: &str,
    ) -> Result<(), ah_core::structured_prompt::StructuredPromptDeliveryError> {
        self.injected
            .lock()
            .await
            .entry(session_id.to_string())
            .or_default()
            .push(InjectedFrame::Bytes(message.as_bytes().to_vec()));
        Ok(())
    }

    async fn inject_bytes(&self, session_id: &str, bytes: &[u8]) -> anyhow::Result<()> {
        self.injected
            .lock()
            .await
            .entry(session_id.to_string())
            .or_default()
            .push(InjectedFrame::Bytes(bytes.to_vec()));
        Ok(())
    }

    async fn inject_resize(&self, session_id: &str, cols: u16, rows: u16) -> anyhow::Result<()> {
        self.injected
            .lock()
            .await
            .entry(session_id.to_string())
            .or_default()
            .push(InjectedFrame::Resize(cols, rows));
        Ok(())
    }

    async fn session_socket_path(
        &self,
        _session_id: &str,
    ) -> anyhow::Result<Option<std::path::PathBuf>> {
        Ok(None)
    }

    async fn subscribe_pty(
        &self,
        session_id: &str,
    ) -> anyhow::Result<(
        Vec<TaskManagerMessage>,
        broadcast::Receiver<TaskManagerMessage>,
    )> {
        Ok(self.hub.subscribe(session_id).await)
    }

    async fn subscribe_pty_from_floor(
        &self,
        session_id: &str,
    ) -> anyhow::Result<crate::task_socket::TerminalSubscription> {
        Ok(self.hub.subscribe_from_floor(session_id).await)
    }

    async fn subscribe_pty_screen(
        &self,
        session_id: &str,
    ) -> anyhow::Result<crate::task_socket::ScreenSubscription> {
        Ok(self.hub.subscribe_screen(session_id).await)
    }
}
