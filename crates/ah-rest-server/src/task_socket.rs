// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::{
    collections::{HashMap, VecDeque},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use ah_core::task_manager_wire::TaskManagerMessage;
use tokio::sync::{Mutex, broadcast};
use tracing::warn;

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
    fn push(&mut self, msg: TaskManagerMessage) -> usize {
        let len = frame_len(&msg);
        self.frames.push_back((msg, len));
        self.total_bytes = self.total_bytes.saturating_add(len);
        self.evict()
    }

    fn snapshot(&self) -> Vec<TaskManagerMessage> {
        self.frames.iter().map(|(m, _)| m.clone()).collect()
    }

    fn evict(&mut self) -> usize {
        let mut evicted = 0;
        while self.frames.len() > HUB_MAX_FRAMES || self.total_bytes > HUB_MAX_BYTES {
            if let Some((_, len)) = self.frames.pop_front() {
                self.total_bytes = self.total_bytes.saturating_sub(len);
                evicted += 1;
            } else {
                break;
            }
        }
        evicted
    }
}

fn frame_len(msg: &TaskManagerMessage) -> usize {
    msg.to_length_prefixed_bytes().len()
}

/// In-memory buffer + broadcaster for PTY streams coming from the task-manager socket.
pub struct TaskSocketHub {
    buffers: Arc<Mutex<HashMap<String, FrameBuffer>>>,
    senders: Arc<Mutex<HashMap<String, broadcast::Sender<TaskManagerMessage>>>>,
    evicted_frames: AtomicU64,
    evicted_sessions: AtomicU64,
}

impl TaskSocketHub {
    pub fn new() -> Self {
        Self {
            buffers: Arc::new(Mutex::new(HashMap::new())),
            senders: Arc::new(Mutex::new(HashMap::new())),
            evicted_frames: AtomicU64::new(0),
            evicted_sessions: AtomicU64::new(0),
        }
    }

    /// Record an incoming PTY message and broadcast to followers.
    pub async fn record(&self, session: &str, msg: TaskManagerMessage) {
        {
            let mut buffers = self.buffers.lock().await;
            let buf = buffers.entry(session.to_string()).or_default();
            let evicted = buf.push(msg.clone());
            if evicted > 0 {
                self.evicted_frames.fetch_add(evicted as u64, Ordering::Relaxed);
                self.evicted_sessions.fetch_add(1, Ordering::Relaxed);
                warn!(
                    session_id = session,
                    evicted_frames = evicted,
                    total_frames = buf.frames.len(),
                    total_bytes = buf.total_bytes,
                    "Dropping terminal backlog frames to stay within caps"
                );
            }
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

    /// Lightweight counters useful for diagnostics/metrics.
    pub fn stats(&self) -> TaskSocketStats {
        TaskSocketStats {
            evicted_frames: self.evicted_frames.load(Ordering::Relaxed),
            sessions_with_eviction: self.evicted_sessions.load(Ordering::Relaxed),
        }
    }
}

impl Default for TaskSocketHub {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TaskSocketStats {
    pub evicted_frames: u64,
    pub sessions_with_eviction: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verifies backlog is capped by max frame count limit.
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

    /// Verifies backlog is capped by max byte limit.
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

    /// Verifies backlog preserves PTY data, resize, and command chunk variants.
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

    /// Verifies command chunk messages reach live subscribers.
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

    /// Verifies eviction counters increment when frames are dropped.
    #[tokio::test]
    async fn eviction_is_counted_and_logged() {
        let hub = TaskSocketHub::new();
        let oversized = TaskManagerMessage::PtyData(vec![0u8; HUB_MAX_BYTES]);

        // Two oversized frames will force eviction of the first.
        hub.record("sess-evict", oversized.clone()).await;
        hub.record("sess-evict", oversized).await;

        let stats = hub.stats();
        assert!(
            stats.evicted_frames > 0,
            "eviction counter should increment when frames are dropped"
        );
        assert!(
            stats.sessions_with_eviction > 0,
            "session eviction counter should increment"
        );
    }
}
