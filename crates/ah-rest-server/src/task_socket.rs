// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::{
    collections::{HashMap, VecDeque},
    sync::Arc,
};

use ah_core::task_manager_wire::TaskManagerMessage;
use tokio::sync::{Mutex, broadcast};

/// Maximum number of frames to keep per session.
const HUB_MAX_FRAMES: usize = 1_024;
/// Maximum total encoded bytes to keep per session backlog.
const HUB_MAX_BYTES: usize = 4 * 1024 * 1024; // 4 MiB

#[derive(Default)]
struct FrameBuffer {
    frames: VecDeque<(TaskManagerMessage, usize)>,
    total_bytes: usize,
}

impl FrameBuffer {
    fn push(&mut self, msg: TaskManagerMessage) {
        let len = frame_len(&msg);
        self.frames.push_back((msg, len));
        self.total_bytes = self.total_bytes.saturating_add(len);
        self.evict();
    }

    fn snapshot(&self) -> Vec<TaskManagerMessage> {
        self.frames.iter().map(|(m, _)| m.clone()).collect()
    }

    fn evict(&mut self) {
        while self.frames.len() > HUB_MAX_FRAMES || self.total_bytes > HUB_MAX_BYTES {
            if let Some((_, len)) = self.frames.pop_front() {
                self.total_bytes = self.total_bytes.saturating_sub(len);
            } else {
                break;
            }
        }
    }
}

fn frame_len(msg: &TaskManagerMessage) -> usize {
    msg.to_length_prefixed_bytes().len()
}

/// In-memory buffer + broadcaster for PTY streams coming from the task-manager socket.
pub struct TaskSocketHub {
    buffers: Arc<Mutex<HashMap<String, FrameBuffer>>>,
    senders: Arc<Mutex<HashMap<String, broadcast::Sender<TaskManagerMessage>>>>,
}

impl TaskSocketHub {
    pub fn new() -> Self {
        Self {
            buffers: Arc::new(Mutex::new(HashMap::new())),
            senders: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Record an incoming PTY message and broadcast to followers.
    pub async fn record(&self, session: &str, msg: TaskManagerMessage) {
        {
            let mut buffers = self.buffers.lock().await;
            buffers.entry(session.to_string()).or_default().push(msg.clone());
        }

        if let Some(tx) = self.senders.lock().await.get(session) {
            let _ = tx.send(msg);
        }
    }

    /// Subscribe to live stream and get current backlog snapshot.
    pub async fn subscribe(
        &self,
        session: &str,
    ) -> (
        Vec<TaskManagerMessage>,
        broadcast::Receiver<TaskManagerMessage>,
    ) {
        let backlog = {
            let buffers = self.buffers.lock().await;
            buffers.get(session).map(FrameBuffer::snapshot).unwrap_or_default()
        };

        let tx = {
            let mut senders = self.senders.lock().await;
            senders
                .entry(session.to_string())
                .or_insert_with(|| broadcast::channel(512).0)
                .clone()
        };

        (backlog, tx.subscribe())
    }
}

impl Default for TaskSocketHub {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn backlog_is_capped_by_frame_count() {
        let hub = TaskSocketHub::new();
        for _ in 0..(HUB_MAX_FRAMES + 128) {
            hub.record("s1", TaskManagerMessage::PtyData(vec![0u8; 8])).await;
        }

        let (backlog, _rx) = hub.subscribe("s1").await;
        assert!(
            backlog.len() <= HUB_MAX_FRAMES,
            "backlog should be capped at {} frames, got {}",
            HUB_MAX_FRAMES,
            backlog.len()
        );
    }

    #[tokio::test]
    async fn backlog_is_capped_by_bytes() {
        let hub = TaskSocketHub::new();
        let big = TaskManagerMessage::PtyData(vec![0u8; HUB_MAX_BYTES / 2]);

        // Push three oversized frames; the oldest should be evicted to stay within byte cap.
        for _ in 0..3 {
            hub.record("s2", big.clone()).await;
        }

        let (backlog, _rx) = hub.subscribe("s2").await;
        let total: usize = backlog.iter().map(frame_len).sum();
        assert!(
            total <= HUB_MAX_BYTES,
            "backlog exceeded byte cap ({} > {})",
            total,
            HUB_MAX_BYTES
        );
    }

    #[tokio::test]
    async fn backlog_preserves_terminal_variants() {
        let hub = TaskSocketHub::new();
        let session = "sess-backlog";

        hub.record(session, TaskManagerMessage::PtyData(vec![1, 2, 3])).await;
        hub.record(session, TaskManagerMessage::PtyResize((120, 40))).await;
        hub.record(
            session,
            TaskManagerMessage::CommandChunk(ah_core::task_manager_wire::CommandChunkPayload {
                execution_id: b"exec-1".to_vec(),
                stream: 0,
                data: b"out".to_vec(),
            }),
        )
        .await;

        let (backlog, mut rx) = hub.subscribe(session).await;
        assert_eq!(backlog.len(), 3);

        // Live broadcasts reach subscribers.
        hub.record(session, TaskManagerMessage::PtyData(vec![9u8])).await;
        let next = rx.recv().await.expect("live frame");
        match next {
            TaskManagerMessage::PtyData(bytes) => assert_eq!(bytes, vec![9u8]),
            other => panic!("unexpected frame {:?}", other),
        }
    }

    #[tokio::test]
    async fn command_chunk_reaches_subscribers() {
        let hub = TaskSocketHub::new();
        let session = "sess-cmd";

        let (backlog, mut rx) = hub.subscribe(session).await;
        assert!(backlog.is_empty(), "new session should start empty");

        let chunk =
            TaskManagerMessage::CommandChunk(ah_core::task_manager_wire::CommandChunkPayload {
                execution_id: b"exec-123".to_vec(),
                stream: 1,
                data: b"stderr".to_vec(),
            });
        hub.record(session, chunk.clone()).await;

        // Subscriber should see the command chunk.
        let seen = rx.recv().await.expect("broadcast");
        assert_eq!(seen, chunk);
    }
}
