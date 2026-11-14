// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::{
    collections::{HashMap, VecDeque},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};

use ah_core::task_manager_wire::TaskManagerMessage;
use ah_recorder::screen_snapshot::ScreenModel;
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
    /// The grid the recorder last reported (`PtyResize`).
    last_size: Option<(u16, u16)>,
    /// The grid in effect where `frames` begin ([`ScreenSubscription::size`]):
    /// the last size when the frames were cleared, then each resize the
    /// backlog evicts.
    start_size: Option<(u16, u16)>,
    recorder_attached: bool,
    /// When the stream ended (its `PtyExit`), or its recorder left.
    ended_at: Option<Instant>,
    last_frame_at: Instant,
    /// Whether the backlog has ever evicted a frame. Once it is full every
    /// new frame evicts one, so the session is counted in
    /// `sessions_with_eviction` and logged only on its first eviction.
    ever_evicted: bool,
    /// The terminal model attaching followers are painted from. Unlike the
    /// frames it is never evicted while the session is kept: it is what
    /// stays correct after the start of the stream left the backlog.
    screen: ScreenTracker,
    /// The session's `PtyExit`, once seen: a follower painted from the
    /// snapshot after the exit still has to learn it. A new stream (a floor
    /// that moves the position) clears it.
    exit: Option<TaskManagerMessage>,
}

/// The hub's [`ScreenModel`] of one session, aligned to the PTY stream by
/// byte offset.
///
/// A recorder that reconnects announces with `BacklogFloor` where its resent
/// output starts, which is usually before where the stream already stands
/// (it resends what `recording.ahr` may lack); those bytes are already in the
/// model and are skipped. A floor beyond the model's position means bytes the
/// model never saw — the server joined the stream late, or the recorder
/// dropped output — and the model no longer holds the whole stream
/// (`complete` is false): a follower is then painted from `recording.ahr`
/// instead (`crate::terminal_snapshot`).
struct ScreenTracker {
    model: ScreenModel,
    /// PTY offset just past the last byte in `model`, once a position is known.
    offset: Option<u64>,
    /// Resent bytes still to skip.
    skip: u64,
    /// Whether `model` holds the stream from its first byte.
    complete: bool,
    /// Whether the recorder announced the agent's terminal size (`PtyResize`).
    /// Until it does, `model` lays the output out on its default 80x24 grid,
    /// which is not the grid the agent drew on: a recorder built before it
    /// announced its size on connecting never does, unless the agent's
    /// terminal is resized (2026-11-05: a 197-column session painted on
    /// 80 columns).
    sized: bool,
}

impl ScreenTracker {
    fn new() -> Self {
        Self {
            // The recorder announces the real size after its first floor.
            model: ScreenModel::new(80, 24),
            offset: None,
            skip: 0,
            complete: true,
            sized: false,
        }
    }

    fn floor(&mut self, floor: u64) {
        match self.offset {
            None => {
                // Output modelled before any position is known cannot be
                // aligned with the stream that follows.
                if floor != 0 || self.model.has_output() {
                    self.complete = false;
                }
                self.offset = Some(floor);
                self.skip = 0;
            }
            Some(at) if floor < at => self.skip = at - floor,
            Some(at) if floor > at => {
                self.complete = false;
                self.offset = Some(floor);
                self.skip = 0;
            }
            Some(_) => self.skip = 0,
        }
    }

    fn data(&mut self, bytes: &[u8]) {
        let skipped = usize::try_from(self.skip).unwrap_or(usize::MAX).min(bytes.len());
        self.skip -= skipped as u64;
        let fresh = &bytes[skipped..];
        self.model.process(fresh);
        if let Some(offset) = self.offset.as_mut() {
            *offset += fresh.len() as u64;
        }
    }

    /// Whether the model shows what the session's terminal shows. Besides
    /// `complete` and `sized`, the model must have seen the stream at all: an
    /// entry made for a follower before any recorder spoke to this server (it
    /// just restarted, or the entry was swept) is blank, not the session's
    /// screen. When it is not trustworthy, the snapshot is rebuilt from the
    /// session's `recording.ahr`, which records the agent's size.
    fn trustworthy(&self) -> bool {
        self.complete && self.sized && (self.offset.is_some() || self.model.has_output())
    }

    /// The agent's terminal is `cols`x`rows` from here on.
    fn resize(&mut self, cols: u16, rows: u16) {
        self.model.resize(cols, rows);
        self.sized = true;
    }
}

/// A [`ScreenModel`]'s snapshot as follower frames: the agent's grid, then the
/// bytes that paint it.
pub fn snapshot_frames(model: &ScreenModel) -> Vec<TaskManagerMessage> {
    vec![
        TaskManagerMessage::PtyResize(model.size()),
        TaskManagerMessage::PtyData(model.snapshot()),
    ]
}

impl SessionTerminal {
    fn new(now: Instant) -> Self {
        Self {
            frames: VecDeque::new(),
            total_bytes: 0,
            floor: None,
            next_offset: None,
            sender: broadcast::channel(HUB_BROADCAST_CAPACITY).0,
            last_size: None,
            start_size: None,
            recorder_attached: false,
            ended_at: None,
            last_frame_at: now,
            ever_evicted: false,
            screen: ScreenTracker::new(),
            exit: None,
        }
    }

    /// Drop every retained frame; the floor moves up to the stream position.
    fn clear_frames(&mut self) {
        self.frames.clear();
        self.start_size = self.last_size;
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
            if let TaskManagerMessage::PtyResize(size) = frame {
                self.start_size = Some(size);
            }
            evicted += 1;
        }
        evicted
    }

    fn raw_subscription(&self) -> TerminalSubscription {
        TerminalSubscription {
            floor: self.floor,
            backlog: self.frames.iter().map(|(frame, _)| frame.clone()).collect(),
            receiver: self.sender.subscribe(),
        }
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

/// What a follower painted from a screen snapshot subscribes to
/// ([`TaskSocketHub::subscribe_screen`]).
pub struct ScreenSubscription {
    /// The frames that paint the current screen — the grid, the snapshot and,
    /// after the session's exit, its `PtyExit` — when the hub's model shows
    /// the session's terminal. `None` when it does not; the caller then
    /// paints from `recording.ahr` up to [`Self::raw`]'s floor and
    /// [`Self::raw`]'s backlog, or, without a recording, from the backlog
    /// alone.
    pub snapshot: Option<Vec<TaskManagerMessage>>,
    /// PTY offset the snapshot stands at, when known: the offset of the first
    /// live byte that follows it (after [`Self::skip`]).
    pub offset: Option<u64>,
    /// Bytes of `PtyData` at the front of the live stream the snapshot
    /// already holds: output a reconnecting recorder is resending. The
    /// follower drops them ([`ResentFilter`]).
    pub skip: u64,
    /// The live stream, and — only when there is no snapshot — the retained
    /// frames. Taken under the same lock as the snapshot, so the first live
    /// frame follows the snapshot exactly.
    pub raw: TerminalSubscription,
    /// Without a snapshot: the PTY's grid where [`Self::raw`]'s retained
    /// frames begin, when the recorder has reported one. The frames may no
    /// longer hold that report (the backlog evicted it, or a gap in the stream
    /// cleared it), so a follower painted from them alone is told the grid
    /// first: without it the agent's cursor movements land on the follower's
    /// default grid, and a 197×43 screen is drawn as garbage on 80×24. A later
    /// resize the frames hold applies from where it stands.
    pub size: Option<(u16, u16)>,
}

/// Drops the `PtyData` bytes at the front of a live stream that a snapshot
/// already painted ([`ScreenSubscription::skip`]).
#[derive(Debug, Default)]
pub struct ResentFilter {
    skip: u64,
}

impl ResentFilter {
    pub fn new(skip: u64) -> Self {
        Self { skip }
    }

    /// `msg` with what the snapshot already holds removed; `None` when
    /// nothing of it is left.
    pub fn admit(&mut self, msg: TaskManagerMessage) -> Option<TaskManagerMessage> {
        match msg {
            TaskManagerMessage::PtyData(bytes) if self.skip > 0 => {
                let skipped = usize::try_from(self.skip).unwrap_or(usize::MAX).min(bytes.len());
                self.skip -= skipped as u64;
                (skipped < bytes.len())
                    .then(|| TaskManagerMessage::PtyData(bytes[skipped..].to_vec()))
            }
            other => Some(other),
        }
    }
}

/// One session's terminal state, behind its own lock.
type SharedTerminal = std::sync::Arc<std::sync::Mutex<SessionTerminal>>;

/// In-memory buffer + broadcaster for PTY streams coming from the task-manager socket.
pub struct TaskSocketHub {
    /// The sessions. Each has its own lock, held for both recording a frame
    /// (backlog, terminal model, broadcast) and taking a subscription, so the
    /// two are atomic with respect to each other; the map's lock is held only
    /// to find or add a session, so one session's output — parsed into its
    /// terminal model as it arrives — never delays another's.
    sessions: std::sync::Mutex<HashMap<String, SharedTerminal>>,
    last_sweep: std::sync::Mutex<Instant>,
    evicted_frames: AtomicU64,
    evicted_sessions: AtomicU64,
}

/// Lock `terminal`. A panic while holding the lock leaves plain data behind;
/// keep serving.
fn lock_terminal(terminal: &SharedTerminal) -> std::sync::MutexGuard<'_, SessionTerminal> {
    terminal.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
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

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, SharedTerminal>> {
        // A panic while holding the lock leaves plain data behind; keep serving.
        self.sessions.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// `session`'s terminal state, added if this is the first that is heard
    /// of it.
    fn terminal(&self, session: &str) -> SharedTerminal {
        let now = Instant::now();
        std::sync::Arc::clone(self.lock().entry(session.to_string()).or_insert_with(|| {
            std::sync::Arc::new(std::sync::Mutex::new(SessionTerminal::new(now)))
        }))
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
        let shared = self.terminal(session);
        let mut terminal = lock_terminal(&shared);
        terminal.last_frame_at = now;

        match &msg {
            TaskManagerMessage::BacklogFloor(offset) => {
                terminal.screen.floor(*offset);
                if terminal.next_offset == Some(*offset) {
                    return;
                }
                terminal.next_offset = Some(*offset);
                terminal.clear_frames();
                terminal.ended_at = None;
                terminal.exit = None;
                let _ = terminal.sender.send(msg);
                return;
            }
            TaskManagerMessage::PtyData(bytes) => {
                if let Some(next) = terminal.next_offset.as_mut() {
                    *next += bytes.len() as u64;
                }
                terminal.screen.data(bytes);
            }
            // A command's output is drawn into the same terminal by every
            // follower (`pty_to_ws_message`), so it is part of the screen.
            // It carries no PTY offset.
            TaskManagerMessage::CommandChunk(chunk) => {
                terminal.screen.model.process(&chunk.data);
            }
            TaskManagerMessage::PtyResize((cols, rows)) => {
                terminal.last_size = Some((*cols, *rows));
                terminal.screen.resize(*cols, *rows);
            }
            TaskManagerMessage::PtyExit(_) => {
                terminal.ended_at = Some(now);
                terminal.exit = Some(msg.clone());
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
        let shared = self.terminal(session);
        let terminal = lock_terminal(&shared);
        terminal.raw_subscription()
    }

    /// Subscribe to the live stream, painted first from the hub's screen
    /// model (`specs/REST-Service/API.md` § "Attach Session Terminal",
    /// backlog `screen`).
    pub async fn subscribe_screen(&self, session: &str) -> ScreenSubscription {
        self.sweep_if_due();
        let shared = self.terminal(session);
        let terminal = lock_terminal(&shared);
        if !terminal.screen.trustworthy() {
            return ScreenSubscription {
                snapshot: None,
                offset: None,
                skip: 0,
                raw: terminal.raw_subscription(),
                size: terminal.start_size,
            };
        }
        let mut frames = snapshot_frames(&terminal.screen.model);
        if terminal.last_size.is_none() {
            // No size was ever reported: the model's grid is its default, not
            // the agent's, and the follower keeps its own.
            frames.retain(|frame| !matches!(frame, TaskManagerMessage::PtyResize(_)));
        }
        frames.extend(terminal.exit.clone());
        ScreenSubscription {
            snapshot: Some(frames),
            offset: terminal.screen.offset,
            skip: terminal.screen.skip,
            // The retained frames are not needed beside a snapshot.
            raw: TerminalSubscription {
                floor: terminal.floor,
                backlog: Vec::new(),
                receiver: terminal.sender.subscribe(),
            },
            size: None,
        }
    }

    /// A recorder control connection for `session` was registered.
    pub async fn recorder_attached(&self, session: &str) {
        let shared = self.terminal(session);
        let mut terminal = lock_terminal(&shared);
        terminal.recorder_attached = true;
        terminal.ended_at = None;
    }

    /// `session`'s recorder control connection went away. Its terminal state is
    /// kept for [`HUB_ENDED_RETENTION`] in case it reconnects, then evicted.
    pub async fn recorder_detached(&self, session: &str) {
        let now = Instant::now();
        let shared = self.lock().get(session).cloned();
        if let Some(shared) = shared {
            let mut terminal = lock_terminal(&shared);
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
    ///
    /// Lock order is the map, then a session; nothing takes the map while
    /// holding a session's lock. A frame recorded into a session in the
    /// instant it is evicted (it ended, or nobody followed it) is lost with
    /// it, as a frame arriving just after would start a fresh entry anyway.
    fn sweep(&self, now: Instant) {
        let mut sessions = self.lock();
        // A session whose stream ended goes entirely once the retention has
        // passed; dropping its broadcaster ends every live follower's stream.
        // So does one no recorder ever attached to — a follower subscribed to
        // a session that never streamed — once nobody follows it any more.
        sessions.retain(|_, shared| {
            let terminal = lock_terminal(shared);
            match terminal.ended_at {
                Some(ended) => {
                    terminal.recorder_attached || now.duration_since(ended) < HUB_ENDED_RETENTION
                }
                None => {
                    terminal.recorder_attached
                        || terminal.sender.receiver_count() > 0
                        || now.duration_since(terminal.last_frame_at) < HUB_ENDED_RETENTION
                }
            }
        });
        // A live session nobody follows keeps its position but not its frames
        // — when it has a position: without one, the frames are the only
        // backlog a follower could be served.
        for shared in sessions.values() {
            let mut terminal = lock_terminal(shared);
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

    /// The screen a snapshot paints, as a fresh terminal of its grid shows it.
    fn painted(snapshot: &[TaskManagerMessage]) -> ScreenModel {
        let mut terminal = ScreenModel::new(80, 24);
        for frame in snapshot {
            match frame {
                TaskManagerMessage::PtyResize((cols, rows)) => terminal.resize(*cols, *rows),
                TaskManagerMessage::PtyData(bytes) => terminal.process(bytes),
                _ => {}
            }
        }
        terminal
    }

    /// A follower that attaches after the start of the stream left the
    /// backlog is still painted the whole screen, on the agent's grid, with
    /// the modes the agent set at its start; and the first live frame is the
    /// one after the snapshot.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_late_follower_is_painted_the_whole_screen() {
        let hub = TaskSocketHub::new();
        let session = "sess-snapshot";
        hub.record(session, TaskManagerMessage::BacklogFloor(0)).await;
        hub.record(session, TaskManagerMessage::PtyResize((100, 30))).await;
        hub.record(
            session,
            TaskManagerMessage::PtyData(b"\x1b[?2004h\x1b[?1049h\x1b[HHEADER".to_vec()),
        )
        .await;
        // Enough incremental redraws to evict the header from the backlog.
        for i in 0..(HUB_MAX_FRAMES + 50) {
            hub.record(
                session,
                TaskManagerMessage::PtyData(format!("\x1b[10;5Htick {i:06}").into_bytes()),
            )
            .await;
        }
        let raw = hub.subscribe(session).await.0;
        assert!(
            !raw.iter().any(
                |frame| matches!(frame, TaskManagerMessage::PtyData(bytes) if bytes.windows(6).any(|w| w == b"HEADER"))
            ),
            "the premise: the header left the backlog"
        );

        let subscription = hub.subscribe_screen(session).await;
        let snapshot = subscription.snapshot.expect("the model holds the whole stream");
        assert_eq!(snapshot[0], TaskManagerMessage::PtyResize((100, 30)));
        let screen = painted(&snapshot);
        let text = screen.screen().contents();
        assert!(text.contains("HEADER"), "{text}");
        assert!(
            text.contains(&format!("tick {:06}", HUB_MAX_FRAMES + 49)),
            "{text}"
        );
        assert!(screen.screen().bracketed_paste());
        assert!(screen.screen().alternate_screen());

        let mut live = subscription.raw.receiver;
        hub.record(session, TaskManagerMessage::PtyData(b"next".to_vec())).await;
        assert_eq!(
            live.recv().await.unwrap(),
            TaskManagerMessage::PtyData(b"next".to_vec())
        );
    }

    /// A recorder that reconnects resends output the model already holds; it
    /// is not drawn twice. A floor past the model's position (bytes it never
    /// saw) leaves no snapshot to trust, and neither does a stream that
    /// starts past offset 0 (this server joined it late).
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn the_model_follows_the_stream_by_offset() {
        let hub = TaskSocketHub::new();
        let session = "sess-offsets";
        hub.record(session, TaskManagerMessage::BacklogFloor(0)).await;
        hub.record(session, TaskManagerMessage::PtyResize((80, 24))).await;
        hub.record(session, TaskManagerMessage::PtyData(b"abc".to_vec())).await;
        hub.record(session, TaskManagerMessage::PtyData(b"def".to_vec())).await;
        // Reconnect: resend from 2 ("cdef"), then new output.
        hub.record(session, TaskManagerMessage::BacklogFloor(2)).await;
        hub.record(session, TaskManagerMessage::PtyData(b"cd".to_vec())).await;
        hub.record(session, TaskManagerMessage::PtyData(b"efGH".to_vec())).await;
        let snapshot = hub.subscribe_screen(session).await.snapshot.expect("complete");
        assert_eq!(
            painted(&snapshot).screen().contents().trim_end(),
            "abcdefGH"
        );

        // A gap: bytes 8..20 never reached this server.
        hub.record(session, TaskManagerMessage::BacklogFloor(20)).await;
        hub.record(session, TaskManagerMessage::PtyData(b"late".to_vec())).await;
        assert!(hub.subscribe_screen(session).await.snapshot.is_none());

        let joined_late = "sess-late";
        hub.record(joined_late, TaskManagerMessage::BacklogFloor(4096)).await;
        hub.record(joined_late, TaskManagerMessage::PtyData(b"tail".to_vec())).await;
        let late = hub.subscribe_screen(joined_late).await;
        assert!(late.snapshot.is_none());
        assert_eq!(
            late.raw.floor,
            Some(4096),
            "the caller rebuilds up to the floor"
        );
    }

    /// A follower painted after the session exited learns the exit too.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_snapshot_after_the_exit_carries_it() {
        let hub = TaskSocketHub::new();
        let session = "sess-exited";
        hub.record(session, TaskManagerMessage::BacklogFloor(0)).await;
        hub.record(session, TaskManagerMessage::PtyResize((80, 24))).await;
        hub.record(session, TaskManagerMessage::PtyData(b"done".to_vec())).await;
        hub.record(session, TaskManagerMessage::PtyExit(3)).await;
        let snapshot = hub.subscribe_screen(session).await.snapshot.expect("complete");
        assert_eq!(snapshot.last(), Some(&TaskManagerMessage::PtyExit(3)));
    }

    /// A follower that subscribes while a reconnecting recorder is resending
    /// output is told how much of the live stream its snapshot already
    /// holds, and with [`ResentFilter`] it draws every byte once.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_follower_attached_mid_resend_draws_each_byte_once() {
        let hub = TaskSocketHub::new();
        let session = "sess-resend";
        hub.record(session, TaskManagerMessage::BacklogFloor(0)).await;
        hub.record(session, TaskManagerMessage::PtyResize((80, 24))).await;
        hub.record(session, TaskManagerMessage::PtyData(b"abcdef".to_vec())).await;
        // Reconnect: resend from 2; part of it has arrived.
        hub.record(session, TaskManagerMessage::BacklogFloor(2)).await;
        hub.record(session, TaskManagerMessage::PtyData(b"cd".to_vec())).await;

        let subscription = hub.subscribe_screen(session).await;
        assert_eq!(subscription.skip, 2, "\"ef\" is still to be resent");
        assert_eq!(subscription.offset, Some(6));
        assert!(
            subscription.raw.backlog.is_empty(),
            "no retained frames beside a snapshot"
        );
        let mut screen = painted(&subscription.snapshot.expect("complete"));
        let mut live = subscription.raw.receiver;
        let mut filter = ResentFilter::new(subscription.skip);

        hub.record(session, TaskManagerMessage::PtyData(b"efGH".to_vec())).await;
        if let Some(TaskManagerMessage::PtyData(bytes)) = filter.admit(live.recv().await.unwrap()) {
            screen.process(&bytes);
        }
        assert_eq!(screen.screen().contents().trim_end(), "abcdefGH");
    }

    /// An entry made for a follower before any recorder spoke to this server
    /// (it restarted, or the entry was swept) offers no snapshot: it would be
    /// a blank screen, not the session's.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn an_entry_no_recorder_spoke_to_offers_no_snapshot() {
        let hub = TaskSocketHub::new();
        let subscription = hub.subscribe_screen("sess-unheard").await;
        assert!(subscription.snapshot.is_none());
        assert_eq!(subscription.raw.floor, None);
        hub.record("sess-unheard", TaskManagerMessage::BacklogFloor(0)).await;
        hub.record("sess-unheard", TaskManagerMessage::PtyResize((80, 24))).await;
        assert!(hub.subscribe_screen("sess-unheard").await.snapshot.is_some());
    }

    /// A recorder built before recorders announced their size on connecting
    /// (2026-11-05: session 1655739a, recorded since before the daemon's
    /// upgrade) never sends a `PtyResize` unless its terminal is resized. The
    /// hub then modelled a 197-column agent on its default 80x24 grid and
    /// offered that as the session's screen. A model that never learned the
    /// agent's size offers no snapshot (the caller rebuilds one from the
    /// recording, which records the size) until the size is announced.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_model_that_never_learned_the_agents_size_offers_no_snapshot() {
        let hub = TaskSocketHub::new();
        let session = "sess-unsized";
        hub.record(session, TaskManagerMessage::BacklogFloor(0)).await;
        hub.record(session, TaskManagerMessage::PtyData(vec![b'x'; 197])).await;
        let subscription = hub.subscribe_screen(session).await;
        assert!(
            subscription.snapshot.is_none(),
            "an 80x24 guess is not the agent's screen"
        );
        assert_eq!(
            subscription.raw.floor,
            Some(0),
            "the caller rebuilds from the recording"
        );

        hub.record(session, TaskManagerMessage::PtyResize((197, 42))).await;
        let snapshot = hub.subscribe_screen(session).await.snapshot.expect("sized now");
        assert_eq!(snapshot[0], TaskManagerMessage::PtyResize((197, 42)));
    }

    /// A stream that starts again after an exit (the recorder came back)
    /// does not carry the old exit into new snapshots.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_new_stream_clears_the_old_exit() {
        let hub = TaskSocketHub::new();
        let session = "sess-again";
        hub.record(session, TaskManagerMessage::BacklogFloor(0)).await;
        hub.record(session, TaskManagerMessage::PtyResize((80, 24))).await;
        hub.record(session, TaskManagerMessage::PtyData(b"one".to_vec())).await;
        hub.record(session, TaskManagerMessage::PtyExit(0)).await;
        hub.record(session, TaskManagerMessage::BacklogFloor(1)).await;
        let snapshot = hub.subscribe_screen(session).await.snapshot.expect("complete");
        assert!(!snapshot.iter().any(|frame| matches!(frame, TaskManagerMessage::PtyExit(_))));
    }
}
