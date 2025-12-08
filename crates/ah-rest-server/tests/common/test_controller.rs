// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::sync::Arc;

use ah_core::task_manager_wire::TaskManagerMessage;
use tokio::sync::broadcast;

use ah_rest_server::dependencies::TaskController;
use ah_rest_server::task_socket::TaskSocketHub;
use async_trait::async_trait;

/// Lightweight TaskController for tests that need PTY/CommandChunk fanout
/// without the real TaskExecutor. Backed by TaskSocketHub so backlog/live
/// semantics match production code.
#[derive(Clone, Default)]
#[allow(dead_code)]
pub struct TestTaskController {
    hub: Arc<TaskSocketHub>,
}

impl TestTaskController {
    #[allow(dead_code)]
    pub fn new() -> Self {
        Self {
            hub: Arc::new(TaskSocketHub::new()),
        }
    }

    /// Inject a PTY/CommandChunk frame for the given session.
    #[allow(dead_code)]
    pub async fn push(&self, session: &str, msg: TaskManagerMessage) {
        self.hub.record(session, msg).await;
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

    async fn inject_message(&self, _session_id: &str, _message: &str) -> anyhow::Result<()> {
        Ok(())
    }

    async fn inject_bytes(&self, _session_id: &str, _bytes: &[u8]) -> anyhow::Result<()> {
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
}
