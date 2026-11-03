// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::{
    collections::{HashMap, VecDeque},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};

use ah_core::task_manager_wire::TaskManagerMessage;
use tokio::sync::broadcast;
use tracing::debug;

/// Maximum number of frames to keep per session.
const HUB_MAX_FRAMES: usize = 1_024;
/// Maximum total encoded bytes to keep per session backlog.
const HUB_MAX_BYTES: usize = 4 * 1024 * 1024; // 4 MiB
/// Live-subscriber queue depth per session.
const HUB_BROADCAST_CAPACITY: usize = 512;
/// How long a session's terminal state outlives the end of its stream (its
/// `PtyExit`, or its recorder leaving). Long enough for a follower that is
/// still draining to finish; after it, the session's `recording.ahr` is the
/// backlog (`/pty` replays it) and the memory is returned.
pub const HUB_ENDED_RETENTION: Duration = Duration::from_secs(60);
/// How long a live session may produce no terminal output, with nobody
/// following it, before its in-memory backlog is dropped. Only the frames go;
/// the stream position stays, so a later follower is served the gap from
/// `recording.ahr` instead.
pub const HUB_IDLE_BACKLOG_RETENTION: Duration = Duration::from_secs(10 * 60);
/// Minimum interval between eviction sweeps.
const HUB_SWEEP_INTERVAL: Duration = Duration::from_secs(10);

/// The backlog cost of one frame: its payload plus the framing it travels
/// with. An estimate, never an encode — this runs for every PTY read the
/// recorder forwards, and the caps only need to be proportional.
fn frame_len(msg: &TaskManagerMessage) -> usize {
    const FRAME_OVERHEAD: usize = 16;
    FRAME_OVERHEAD
        + match msg {
            TaskManagerMessage::PtyData(bytes) | TaskManagerMessage::InjectInput(bytes) => {
                bytes.len()
            }
            TaskManagerMessage::CommandChunk(chunk) => chunk.execution_id.len() + chunk.data.len(),
            _ => 0,
        }
}

/// One session's terminal stream.
struct SessionTerminal {
    /// Retained frames, oldest first.
    frames: VecDeque<(TaskManagerMessage, usize)>,
    total_bytes: usize,
    /// PTY byte offset of the first `PtyData` in `frames` (or of the next one
    /// when `frames` holds none) — the stream's *floor*. `None` until the
    /// recorder announced a position with `BacklogFloor`: a recorder that never
    /// does (the legacy raw opener) gets the pre-offset behaviour.
    floor: Option<u64>,
    /// PTY byte offset just past the last `PtyData` recorded.
    next_offset: Option<u64>,
    sender: broadcast::Sender<TaskManagerMessage>,
    recorder_attached: bool,
    /// When the stream ended (its `PtyExit`), or its recorder left.
    ended_at: Option<Instant>,
    last_frame_at: Instant,
    /// Whether the backlog has ever evicted a frame. Once it is full every
    /// new frame evicts one, so the session is counted in
    /// `sessions_with_eviction` and logged only on its first eviction.
    ever_evicted: bool,
}

impl SessionTerminal {
    fn new(now: Instant) -> Self {
        Self {
            frames: VecDeque::new(),
            total_bytes: 0,
            floor: None,
            next_offset: None,
            sender: broadcast::channel(HUB_BROADCAST_CAPACITY).0,
            recorder_attached: false,
            ended_at: None,
            last_frame_at: now,
            ever_evicted: false,
        }
    }

    /// Drop every retained frame; the floor moves up to the stream position.
    fn clear_frames(&mut self) {
        self.frames.clear();
        self.total_bytes = 0;
        self.floor = self.next_offset;
    }

    fn push(&mut self, msg: TaskManagerMessage) -> usize {
        let len = frame_len(&msg);
        self.frames.push_back((msg, len));
        self.total_bytes = self.total_bytes.saturating_add(len);
        let mut evicted = 0;
        while self.frames.len() > HUB_MAX_FRAMES || self.total_bytes > HUB_MAX_BYTES {
            let Some((frame, len)) = self.frames.pop_front() else {
                break;
            };
            self.total_bytes = self.total_bytes.saturating_sub(len);
            if let (TaskManagerMessage::PtyData(bytes), Some(floor)) = (&frame, self.floor) {
                self.floor = Some(floor + bytes.len() as u64);
            }
            evicted += 1;
        }
        evicted
    }
}

/// What a follower subscribes to: the retained backlog and the live stream
/// after it, taken under one lock so no frame is in both or in neither.
pub struct TerminalSubscription {
    /// PTY byte offset of the first `PtyData` in [`Self::backlog`] (or of the
    /// next live one). `None` when the session's recorder announced no stream
    /// position, so offsets are unknown.
    pub floor: Option<u64>,
    /// Retained frames, oldest first.
    pub backlog: Vec<TaskManagerMessage>,
    /// Every frame recorded after the backlog was taken. A `BacklogFloor`
    /// frame in it moves the stream position (the recorder reconnected or
    /// skipped bytes).
    pub receiver: broadcast::Receiver<TaskManagerMessage>,
}

/// In-memory buffer + broadcaster for PTY streams coming from the task-manager socket.
pub struct TaskSocketHub {
    /// One lock for both the backlogs and the broadcasters: recording a frame
    /// and taking a subscription are atomic with respect to each other.
    sessions: std::sync::Mutex<HashMap<String, SessionTerminal>>,
    last_sweep: std::sync::Mutex<Instant>,
    evicted_frames: AtomicU64,
    evicted_sessions: AtomicU64,
}

impl TaskSocketHub {
    pub fn new() -> Self {
        Self {
            sessions: std::sync::Mutex::new(HashMap::new()),
            last_sweep: std::sync::Mutex::new(Instant::now()),
            evicted_frames: AtomicU64::new(0),
            evicted_sessions: AtomicU64::new(0),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, SessionTerminal>> {
        // A panic while holding the lock leaves plain data behind; keep serving.
        self.sessions.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Record an incoming PTY message and broadcast to followers.
    ///
    /// `BacklogFloor(offset)` is the recorder announcing the PTY byte offset of
    /// its next `PtyData`. When that is not where the stream already stands —
    /// the first announcement, a reconnect after this daemon restarted or the
    /// recorder dropped frames — the retained frames are no longer contiguous
    /// with what follows, so they are dropped and live followers are told the
    /// new position. An announcement that changes nothing is not forwarded.
    pub async fn record(&self, session: &str, msg: TaskManagerMessage) {
        self.sweep_if_due();
        let now = Instant::now();
        let mut sessions = self.lock();
        let terminal =
            sessions.entry(session.to_string()).or_insert_with(|| SessionTerminal::new(now));
        terminal.last_frame_at = now;

        match &msg {
            TaskManagerMessage::BacklogFloor(offset) => {
                if terminal.next_offset == Some(*offset) {
                    return;
                }
                terminal.next_offset = Some(*offset);
                terminal.clear_frames();
                terminal.ended_at = None;
                let _ = terminal.sender.send(msg);
                return;
            }
            TaskManagerMessage::PtyData(bytes) => {
                if let Some(next) = terminal.next_offset.as_mut() {
                    *next += bytes.len() as u64;
                }
            }
            TaskManagerMessage::PtyExit(_) => {
                terminal.ended_at = Some(now);
            }
            _ => {}
        }

        let evicted = terminal.push(msg.clone());
        if evicted > 0 {
            self.evicted_frames.fetch_add(evicted as u64, Ordering::Relaxed);
            // A full backlog evicts on every frame: that is its steady state,
            // not a fault. Count and log the session once, on its first
            // eviction (Auto-Daemonization.md § "Terminal backlog").
            if !terminal.ever_evicted {
                terminal.ever_evicted = true;
                self.evicted_sessions.fetch_add(1, Ordering::Relaxed);
                debug!(
                    session_id = session,
                    evicted_frames = evicted,
                    total_frames = terminal.frames.len(),
                    total_bytes = terminal.total_bytes,
                    "Terminal backlog is full; evicting its oldest frames from now on"
                );
            }
        }
        let _ = terminal.sender.send(msg);
    }

    /// Subscribe to live stream and get current backlog snapshot.
    pub async fn subscribe(
        &self,
        session: &str,
    ) -> (
        Vec<TaskManagerMessage>,
        broadcast::Receiver<TaskManagerMessage>,
    ) {
        let subscription = self.subscribe_from_floor(session).await;
        (subscription.backlog, subscription.receiver)
    }

    /// [`Self::subscribe`] with the stream position of the backlog's start.
    pub async fn subscribe_from_floor(&self, session: &str) -> TerminalSubscription {
        self.sweep_if_due();
        let now = Instant::now();
        let mut sessions = self.lock();
        let terminal =
            sessions.entry(session.to_string()).or_insert_with(|| SessionTerminal::new(now));
        TerminalSubscription {
            floor: terminal.floor,
            backlog: terminal.frames.iter().map(|(frame, _)| frame.clone()).collect(),
            receiver: terminal.sender.subscribe(),
        }
    }

    /// A recorder control connection for `session` was registered.
    pub async fn recorder_attached(&self, session: &str) {
        let now = Instant::now();
        let mut sessions = self.lock();
        let terminal =
            sessions.entry(session.to_string()).or_insert_with(|| SessionTerminal::new(now));
        terminal.recorder_attached = true;
        terminal.ended_at = None;
    }

    /// `session`'s recorder control connection went away. Its terminal state is
    /// kept for [`HUB_ENDED_RETENTION`] in case it reconnects, then evicted.
    pub async fn recorder_detached(&self, session: &str) {
        let now = Instant::now();
        if let Some(terminal) = self.lock().get_mut(session) {
            terminal.recorder_attached = false;
            terminal.ended_at.get_or_insert(now);
        }
    }

    /// Evict ended sessions and idle backlogs, at most every
    /// [`HUB_SWEEP_INTERVAL`].
    fn sweep_if_due(&self) {
        let now = Instant::now();
        {
            let mut last =
                self.last_sweep.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if now.duration_since(*last) < HUB_SWEEP_INTERVAL {
                return;
            }
            *last = now;
        }
        self.sweep(now);
    }

    /// The eviction policy, with an explicit clock for tests.
    fn sweep(&self, now: Instant) {
        let mut sessions = self.lock();
        // A session whose stream ended goes entirely once the retention has
        // passed; dropping its broadcaster ends every live follower's stream.
        // So does one no recorder ever attached to — a follower subscribed to
        // a session that never streamed — once nobody follows it any more.
        sessions.retain(|_, terminal| match terminal.ended_at {
            Some(ended) => {
                terminal.recorder_attached || now.duration_since(ended) < HUB_ENDED_RETENTION
            }
            None => {
                terminal.recorder_attached
                    || terminal.sender.receiver_count() > 0
                    || now.duration_since(terminal.last_frame_at) < HUB_ENDED_RETENTION
            }
        });
        // A live session nobody follows keeps its position but not its frames
        // — when it has a position: without one, the frames are the only
        // backlog a follower could be served.
        for terminal in sessions.values_mut() {
            if !terminal.frames.is_empty()
                && terminal.next_offset.is_some()
                && terminal.sender.receiver_count() == 0
                && now.duration_since(terminal.last_frame_at) >= HUB_IDLE_BACKLOG_RETENTION
            {
                terminal.clear_frames();
            }
        }
    }

    /// [`Self::sweep`] at an explicit instant, so a test need not wait out the
    /// retention.
    #[doc(hidden)]
    pub fn sweep_at_for_tests(&self, now: Instant) {
        self.sweep(now);
    }

    /// Number of sessions holding terminal state, for diagnostics and tests.
    pub fn session_count(&self) -> usize {
        self.lock().len()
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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

    /// Once a session's backlog is full, every new frame evicts the oldest:
    /// that is steady-state ring-buffer operation, not a warning condition.
    /// `sessions_with_eviction` counts sessions (one per session that ever
    /// evicted), `evicted_frames` counts every evicted frame, and the
    /// eviction is logged once per session, below `WARN`.
    #[tracing_test::traced_test]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn steady_state_eviction_counts_sessions_once_and_never_warns() {
        let hub = TaskSocketHub::new();
        let overflow = 500;
        for session in ["sess-ring-a", "sess-ring-b"] {
            for _ in 0..(HUB_MAX_FRAMES + overflow) {
                hub.record(session, TaskManagerMessage::PtyData(vec![0u8; 8])).await;
            }
        }

        let stats = hub.stats();
        assert_eq!(
            stats.evicted_frames,
            2 * overflow as u64,
            "every evicted frame is counted"
        );
        assert_eq!(
            stats.sessions_with_eviction, 2,
            "each session that evicted is counted once"
        );
        logs_assert(|lines: &[&str]| {
            let warnings = lines
                .iter()
                .filter(|line| {
                    line.contains("WARN") && line.to_lowercase().contains("terminal backlog")
                })
                .count();
            let notices = lines
                .iter()
                .filter(|line| line.to_lowercase().contains("terminal backlog"))
                .count();
            match (warnings, notices) {
                (0, 2) => Ok(()),
                _ => Err(format!(
                    "expected one non-warning eviction line per session, got {notices} lines \
                     ({warnings} at WARN)"
                )),
            }
        });
    }

    /// The floor a subscriber is handed is the PTY offset of the first
    /// retained `PtyData`, and moves with byte-cap eviction, so the subscriber
    /// can ask `recording.ahr` for exactly the bytes in front of it. A
    /// `BacklogFloor` that restates the current position is not forwarded; one
    /// that moves it drops the now non-contiguous backlog.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn the_floor_tracks_the_first_retained_byte() {
        let hub = TaskSocketHub::new();
        let session = "sess-floor";
        hub.record(session, TaskManagerMessage::BacklogFloor(100)).await;
        hub.record(session, TaskManagerMessage::PtyData(vec![b'a'; 10])).await;
        let first = hub.subscribe_from_floor(session).await;
        assert_eq!(first.floor, Some(100));
        assert_eq!(
            first.backlog,
            vec![TaskManagerMessage::PtyData(vec![b'a'; 10])]
        );
        let mut rx = first.receiver;

        // Restating the position the stream is at is a no-op.
        hub.record(session, TaskManagerMessage::BacklogFloor(110)).await;
        hub.record(session, TaskManagerMessage::PtyData(vec![b'b'; 5])).await;
        assert_eq!(
            rx.recv().await.unwrap(),
            TaskManagerMessage::PtyData(vec![b'b'; 5])
        );

        // A jump (the recorder skipped bytes) clears the backlog and reaches
        // live subscribers.
        hub.record(session, TaskManagerMessage::BacklogFloor(500)).await;
        assert_eq!(
            rx.recv().await.unwrap(),
            TaskManagerMessage::BacklogFloor(500)
        );
        let after = hub.subscribe_from_floor(session).await;
        assert_eq!(after.floor, Some(500));
        assert!(after.backlog.is_empty());

        // Byte-cap eviction raises the floor by the evicted bytes.
        let big = HUB_MAX_BYTES / 2;
        for _ in 0..3 {
            hub.record(session, TaskManagerMessage::PtyData(vec![0u8; big])).await;
        }
        let capped = hub.subscribe_from_floor(session).await;
        let retained: u64 = capped
            .backlog
            .iter()
            .map(|frame| match frame {
                TaskManagerMessage::PtyData(bytes) => bytes.len() as u64,
                _ => 0,
            })
            .sum();
        assert_eq!(
            capped.floor.unwrap() + retained,
            500 + 3 * big as u64,
            "floor + retained bytes must end at the stream position"
        );
    }

    /// A session whose stream ended is evicted once the retention passed —
    /// its broadcaster with it, which ends live followers — and an idle live
    /// session nobody follows loses its frames but keeps its position.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn ended_sessions_are_evicted_and_idle_backlogs_are_dropped() {
        let hub = TaskSocketHub::new();
        hub.recorder_attached("ended").await;
        hub.record("ended", TaskManagerMessage::BacklogFloor(0)).await;
        hub.record("ended", TaskManagerMessage::PtyData(b"bye".to_vec())).await;
        let mut follower = hub.subscribe_from_floor("ended").await.receiver;
        hub.record("ended", TaskManagerMessage::PtyExit(0)).await;
        hub.recorder_detached("ended").await;

        hub.recorder_attached("idle").await;
        hub.record("idle", TaskManagerMessage::BacklogFloor(7)).await;
        hub.record("idle", TaskManagerMessage::PtyData(b"quiet".to_vec())).await;

        let now = Instant::now();
        hub.sweep(now);
        assert_eq!(
            hub.session_count(),
            2,
            "nothing is evicted before its retention"
        );

        hub.sweep(now + HUB_ENDED_RETENTION + Duration::from_secs(1));
        assert_eq!(hub.session_count(), 1, "the ended session is evicted");
        assert_eq!(
            follower.recv().await.unwrap(),
            TaskManagerMessage::PtyExit(0)
        );
        assert!(
            matches!(
                follower.recv().await,
                Err(broadcast::error::RecvError::Closed)
            ),
            "evicting a session ends its live followers"
        );

        hub.sweep(now + HUB_IDLE_BACKLOG_RETENTION + Duration::from_secs(1));
        let idle = hub.subscribe_from_floor("idle").await;
        assert!(idle.backlog.is_empty(), "an idle backlog is dropped");
        assert_eq!(idle.floor, Some(12), "but its stream position is kept");
    }

    /// Subscribing to a session creates its entry, so that a follower that
    /// arrives before the recorder still gets the stream. If the recorder
    /// never comes and the follower leaves, the entry must not stay forever.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_session_that_never_streamed_is_evicted_once_unfollowed() {
        let hub = TaskSocketHub::new();
        let follower = hub.subscribe_from_floor("never-streamed").await;
        let now = Instant::now();
        hub.sweep(now + HUB_ENDED_RETENTION + Duration::from_secs(1));
        assert_eq!(hub.session_count(), 1, "a followed session is kept");
        drop(follower);
        hub.sweep(now + HUB_ENDED_RETENTION + Duration::from_secs(1));
        assert_eq!(hub.session_count(), 0, "an unfollowed one is evicted");
    }
}
