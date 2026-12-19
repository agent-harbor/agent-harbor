// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M7 daemon-mediated AHR aggregator + M9 reconnect-with-resume.
//!
//! Foreground recorders (`ah agent record`, the TUI passthrough recorder,
//! and friends) connect to the daemon's `task_manager_sock`. The first
//! frame they send is `TaskManagerMessage::RegisterSession { session_id,
//! last_event_seq }`; every subsequent frame is dispatched against that
//! session id and written to a per-session `events.ahr` file via the
//! existing [`AhrEventWriterRegistry`] from `ah-rest-server`.
//!
//! On reconnect (M9), the recorder re-registers with the highest sequence
//! number it has confirmed durable. The daemon recovers the session's
//! current cursor by counting events already in `events.ahr` and silently
//! drops incoming `SessionEventSeq` frames whose `seq` ≤ the cursor.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use ah_core::EventStoragePolicy;
use ah_core::task_manager_wire::{
    EventsAcknowledgedPayload, RUNNER_PROTOCOL_VERSION_CURRENT,
    RUNNER_PROTOCOL_VERSION_MIN_SUPPORTED, RegisterRunnerPayload, RegisterSessionPayload,
    SessionEventSeqPayload, TaskManagerMessage, UpgradePrepareOutcome,
    runner_protocol_version_supported,
};
use ah_domain_types::session_supervision::{ProcessTermination, TerminalObservation};
use ah_local_db::{AnyPool, Database};
use ah_recorder::format::{EVENT_TAG_AGENT_MESSAGE, RecAgentEvent, Record};
use ah_recorder::writer::now_ns;
use ah_recovery_capability::{SupervisedExecutionEnd, judge_execution_end};
use ah_rest_api_contract::{SessionEvent, SessionLogLevel, SessionStatus};
use ah_rest_server::ahr_events::{AhrEventWriterRegistry, count_agent_events, events_ahr_path};
use ah_rest_server::checkpoint_liveness::CheckpointLiveness;
use ah_rest_server::reconnect_window::ReconnectWindow;
use ah_rest_server::tray_metrics::TokenRateAggregator;
use anyhow::{Context, Result, bail};

use crate::recordings_index_writer::RecordingIndexUpdater;
use crate::session_adoption::{LatestLifecycle, RecordedLifecycle, startup_reconciliation_mark};
use crate::uploader::{AhrUploader, EncodedFrame};
use ah_ipc::BoxedIpcStream;
use ah_session_supervision::runner_beats::RunnerBeatLedger;
use std::sync::Mutex;
use tokio::io::AsyncWriteExt;
use tracing::{debug, info, warn};

const DEFAULT_DISCONNECTED_RECORDER_GRACE: Duration = Duration::from_secs(2);

/// How long a daemon's start waits for the recorders of the sessions a
/// previous daemon left running before it stops the ones that did not return
/// (`specs/Auto-Daemonization.md` § Foreground reconnection). It covers the
/// recorder's control link, which retries with a backoff of at most 5 s
/// (`ah_tui::recorder_control_link`), twice over: a live recorder is back
/// within it, so its session is never stopped at all.
const DEFAULT_STARTUP_RECONCILIATION_GRACE: Duration = Duration::from_secs(12);

/// How often the start checks a session whose recorder process outlived the
/// grace without reconnecting, to stop it once that process is gone.
const LIVE_RECORDER_POLL_INTERVAL: Duration = Duration::from_secs(2);

/// Wall-clock bound on [`DaemonSessionClient::close`]'s final best-effort
/// flush.
///
/// This is deliberately NOT `overall_timeout`
/// (= `client::daemon_discovery_timeout()`, 120 s by default). That budget belongs
/// to daemon *discovery* at session START, where waiting two minutes for a
/// cold daemon to become ready is the right trade because the session cannot
/// proceed without it. `close` is the opposite situation on all three counts:
///
/// * the recorded process has already exited and its `.ahr` has already been
///   finalised on disk, so nothing downstream is blocked on this flush;
/// * every ordinary `send` is already best-effort and individually capped at
///   2 s by the recorder (`ah-tui/src/record.rs`
///   `send_daemon_session_event_best_effort`), so a *longer* budget here is
///   inconsistent with how the same events were treated while the session ran;
/// * the caller discards the result, so overrunning buys literally nothing.
///
/// Reusing the discovery budget made every recorded run pay ~120 s of dead
/// time whenever the daemon was unreachable — measured on Windows as
/// `ah agent record --task-manager-socket … -- cmd /c "echo hello"` taking
/// 124.6 s wall-clock for ~0.3 s of work, which in turn was ~120 s of every
/// cell of the agent version matrices. On the healthy path this constant is
/// never reached: the loop's condition is `!pending.is_empty()`, so a
/// reachable daemon returns immediately.
const CLOSE_FLUSH_TIMEOUT: Duration = Duration::from_secs(5);

/// Whether a session's runner process lives, as the daemon's start found it
/// (the activation store's `Runner` live references). The startup
/// reconciliation leaves such a session running, as it does one whose
/// recorded recorder process lives, and stops it once the runner is gone
/// without its recorder having reconnected.
pub type LiveRunnerProbe = Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// Owns the shared `AhrEventWriterRegistry` and dispatches incoming
/// `TaskManagerMessage` frames to the per-session AHR writer.
///
/// Cheap to clone (internally an `Arc`). Construct one at daemon startup
/// and hand a clone to each accept handler.
#[derive(Clone)]
pub struct RecordingAggregator {
    inner: Arc<RecordingAggregatorInner>,
    /// The daemon's task controller, when this aggregator runs inside a
    /// daemon that serves REST. A `RegisterPromptSubscriber` connection is
    /// handed to it; a `RegisterRecorderControl` connection's sender is
    /// registered with it (the route `ah session prompt` and the terminal
    /// WebSocket inject through) and its terminal frames are published to it
    /// (what `/pty` and `/terminal` stream). See
    /// [`Self::with_prompt_subscriber_controller`].
    prompt_controller: Option<Arc<dyn ah_rest_server::dependencies::TaskController>>,
    /// The host's one native-watch hub (`specs/AHR-Event-Fusion.md`
    /// § "Discovery wakeups through the daemon"), started by the first
    /// `RegisterNativeWatchSubscriber` connection and shared by every clone.
    native_watch_hub:
        Arc<std::sync::OnceLock<ah_agents::session_watchers::native_watch_hub::NativeWatchHub>>,
    /// Self-Hosted-Fleet M20: told of every session that registers here and
    /// of every event it writes, so the session is registered with and
    /// streamed to every connected server ([`crate::direct_upstream`]). It
    /// never blocks the write.
    direct_upstream: Option<crate::direct_upstream::DirectUpstream>,
    /// The REST server's reconnect window (`specs/Live-Upgrades.md` OD-5):
    /// opened with the sessions this aggregator found at its start whose
    /// recorder process lives, and closed for each one whose recorder
    /// registers or exits, or that is stopped. See
    /// [`Self::with_reconnect_window`].
    reconnect_window: ReconnectWindow,
    /// When each session's runner last repeated its unchanged checkpoint
    /// report, which this aggregator notes instead of recording it. See
    /// [`Self::with_checkpoint_liveness`].
    checkpoint_liveness: CheckpointLiveness,
    /// The REST server's session event observers (its cache-warmth and inbox
    /// trackers), told of every event this aggregator writes. See
    /// [`Self::with_session_observers`].
    session_observers: Vec<Arc<dyn ah_rest_server::models::SessionEventObserver>>,
    /// See [`Self::with_live_runner_probe`].
    live_runner: Option<LiveRunnerProbe>,
}

struct RecordingAggregatorInner {
    /// Set by [`RecordingAggregator::withhold_acknowledgements_for_tests`].
    acknowledgements_withheld: std::sync::atomic::AtomicBool,
    /// Set by [`RecordingAggregator::hold_registration_counts_for_tests`]:
    /// while it reads `true`, a registration's count of its recording waits.
    registration_counts_held: Arc<(Mutex<bool>, std::sync::Condvar)>,
    registry: AhrEventWriterRegistry,
    recordings_dir: PathBuf,
    tray_metrics: Option<Arc<TokenRateAggregator>>,
    /// Per-session highest `seq` already persisted. Used to de-dup
    /// `SessionEventSeq` frames on reconnect. `0` means "no events yet";
    /// the first valid seq is `1`.
    last_seen_seq: Mutex<HashMap<String, u64>>,
    /// Per-session count of accepted events written to the local
    /// `events.ahr`. This drives the daemon-local `recordings_index` row
    /// without forcing readers to rescan the AHR file on every event.
    event_counts: Mutex<HashMap<String, u64>>,
    /// M10 — when set, every accepted SessionEventSeq is also enqueued on
    /// the upstream AHR uploader.
    uploader: Option<AhrUploader>,
    recordings_index: Option<RecordingIndexUpdater>,
    /// Each session's latest checkpoint report as recorded, and the time of
    /// its latest repetition not recorded (R1: a heartbeat is held in
    /// memory, not written; [`RecordingAggregator::write_event_observed`]).
    checkpoints: Mutex<HashMap<String, HeldCheckpoint>>,
    next_connection_generation: AtomicU64,
    session_connections: Mutex<HashMap<String, SessionConnectionState>>,
    disconnected_recorder_grace: Duration,
    /// Set once the daemon's shutdown has begun ([`RecordingAggregator::begin_shutdown`]):
    /// from then on a recorder's disconnect stops no session.
    shutting_down: std::sync::atomic::AtomicBool,
    /// The runners' latest heartbeats and when they arrived (RA-M12,
    /// `specs/Agent-Session-Supervision.md` §3.3 rule 3): a beat is written
    /// to the obligation only when the ledger says so.
    runner_beats: Arc<RunnerBeatLedger>,
    /// How long the startup reconciliation waits for recorders to return
    /// ([`DEFAULT_STARTUP_RECONCILIATION_GRACE`]).
    startup_reconciliation_grace: Duration,
    /// Serializes the decisions that stop a session at startup and revive it
    /// when its recorder returns, with their row writes, so a stop and the
    /// revival that follows it are applied in that order.
    adoption: tokio::sync::Mutex<()>,
    /// Session recordings present when this aggregator instance was created.
    /// Startup reconciliation is delayed for reconnect grace, so scanning the
    /// directory at execution time would also capture sessions launched by the
    /// new daemon and incorrectly classify them as leftovers from a crash.
    startup_reconciliation_candidates: BTreeSet<String>,
    /// The rows the start's pass over the persisted rows left undecided
    /// ([`RecordingAggregator::defer_startup_judgement`]), until the start-up
    /// pass claims them.
    deferred_startup_rows: Mutex<DeferredStartupRows>,
    /// Sessions whose recorder control link has registered with this daemon,
    /// so a later registration is logged as a reconnection.
    control_links_seen: Mutex<HashSet<String>>,
    /// What the runners last said about an agent upgrade
    /// ([`RecordingAggregator::upgrade_frames`]).
    upgrade_frames: crate::upgrade_frames::UpgradeFrames,
    /// The epoch the daemon advances at a runner's fence and the profile
    /// changes it appends at the adoption
    /// ([`RecordingAggregator::version_transitions`]).
    version_transitions: crate::version_transitions::VersionTransitions,
    /// The same for its event producers (`event_producer`, `runner`). Kept
    /// apart from the connection bookkeeping, which a control link also
    /// registers in.
    event_producers_seen: Mutex<HashSet<String>>,
    /// How the ends of supervised sessions' executions were judged
    /// ([`RecordingAggregator::supervised_execution_ends`]), bounded by
    /// [`SupervisedEnds`].
    supervised_ends: Mutex<SupervisedEnds>,
    /// The sessions whose open recorder control connection is a runner this
    /// daemon refused to adopt (Agent Session Supervision §4 step 3, §9.2),
    /// with that connection's generation: their runner reports are not
    /// stored ([`RecordingAggregator::store_runner_report`]), since the
    /// obligation's liveness must not rest on a runner that is not its
    /// validated execution. See [`RecordingAggregator::admit_runner`].
    unadopted_runners: Mutex<HashMap<String, u64>>,
}

/// The most judged execution ends kept per session: enough for the
/// observations of one execution (its exit, its PTY, its recorder's stream
/// and connection) and of the restart that may follow.
const SUPERVISED_ENDS_KEPT: usize = 16;

/// The most sessions whose judged ends are kept ([`SupervisedEnds`]).
const SUPERVISED_SESSIONS_KEPT: usize = 256;

/// The judged execution ends of the most recently judged supervised
/// sessions: at most [`SUPERVISED_ENDS_KEPT`] per session, newest last, and
/// at most [`SUPERVISED_SESSIONS_KEPT`] sessions, the one judged least
/// recently released first.
///
/// Why a cap and not a release when the session ends: this aggregator has no
/// point at which a session is gone for good. A recorder may reconnect after
/// any end it reported (M9 resume), a session that reports a terminal status
/// gets no disconnect marker, and the judgements are wanted after the last
/// end they record (the daemon restart's judgement comes after the recorder's
/// loss). The aggregator's other per-session maps are not released either.
/// So this is a bounded window over recent sessions, not the record: every
/// judgement is also logged (`supervised_execution_end_judged`), and no
/// production path acts on it yet.
#[derive(Default)]
struct SupervisedEnds {
    by_session: HashMap<String, Vec<SupervisedExecutionEnd>>,
    /// The sessions of `by_session`, least recently judged first.
    order: std::collections::VecDeque<String>,
}

impl SupervisedEnds {
    fn record(&mut self, session_id: &str, judged: SupervisedExecutionEnd) {
        if let Some(position) = self.order.iter().position(|id| id == session_id) {
            if let Some(id) = self.order.remove(position) {
                self.order.push_back(id);
            }
        } else {
            while self.order.len() >= SUPERVISED_SESSIONS_KEPT {
                let Some(oldest) = self.order.pop_front() else {
                    break;
                };
                self.by_session.remove(&oldest);
            }
            self.order.push_back(session_id.to_string());
        }
        let ends = self.by_session.entry(session_id.to_string()).or_default();
        ends.push(judged);
        if ends.len() > SUPERVISED_ENDS_KEPT {
            let excess = ends.len() - SUPERVISED_ENDS_KEPT;
            ends.drain(..excess);
        }
    }

    fn get(&self, session_id: &str) -> Vec<SupervisedExecutionEnd> {
        self.by_session.get(session_id).cloned().unwrap_or_default()
    }

    #[cfg(test)]
    fn session_count(&self) -> usize {
        self.by_session.len()
    }
}

/// A session's checkpoint report as this aggregator holds it.
#[derive(Debug)]
struct HeldCheckpoint {
    /// The payload of the latest report written to the recording.
    recorded_payload: Vec<u8>,
    /// The time of the latest repetition of that payload not written, if any.
    unrecorded_at: Option<u64>,
}

#[derive(Debug)]
struct SessionConnectionState {
    active_generations: HashSet<u64>,
    generation: u64,
    last_status: Option<SessionStatus>,
}

impl RecordingAggregator {
    /// Create a new aggregator writing to `recordings_dir`.
    pub fn new(recordings_dir: PathBuf) -> Self {
        Self::with_tray_metrics(recordings_dir, None)
    }

    /// M8: build an aggregator that also pipes every recorded
    /// `SessionEvent` into a shared [`TokenRateAggregator`] so the
    /// daemon-hosted REST server can serve the tray SSE feed.
    pub fn with_tray_metrics(
        recordings_dir: PathBuf,
        tray_metrics: Option<Arc<TokenRateAggregator>>,
    ) -> Self {
        Self::with_uploader(recordings_dir, tray_metrics, None)
    }

    /// M10: build an aggregator that, in addition to local persistence
    /// and tray metrics, enqueues every accepted `SessionEventSeq` to
    /// the given [`AhrUploader`] for upstream streaming.
    pub fn with_uploader(
        recordings_dir: PathBuf,
        tray_metrics: Option<Arc<TokenRateAggregator>>,
        uploader: Option<AhrUploader>,
    ) -> Self {
        Self::with_uploader_and_recordings_index(recordings_dir, tray_metrics, uploader, None)
    }

    /// Build an aggregator that also mirrors daemon-local recording state into
    /// the REST server's `recordings_index` table. The indexer is optional so
    /// embedders that only need local AHR files keep the legacy lightweight
    /// behavior.
    pub fn with_uploader_and_recordings_index(
        recordings_dir: PathBuf,
        tray_metrics: Option<Arc<TokenRateAggregator>>,
        uploader: Option<AhrUploader>,
        recordings_index_db: Option<Database>,
    ) -> Self {
        Self::with_uploader_and_disconnect_grace(
            recordings_dir,
            tray_metrics,
            uploader,
            recordings_index_db,
            DEFAULT_DISCONNECTED_RECORDER_GRACE,
            DEFAULT_STARTUP_RECONCILIATION_GRACE,
        )
    }

    fn with_uploader_and_disconnect_grace(
        recordings_dir: PathBuf,
        tray_metrics: Option<Arc<TokenRateAggregator>>,
        uploader: Option<AhrUploader>,
        recordings_index_db: Option<Database>,
        disconnected_recorder_grace: Duration,
        startup_reconciliation_grace: Duration,
    ) -> Self {
        let startup_reconciliation_candidates =
            capture_startup_reconciliation_candidates(&recordings_dir);
        let registry =
            AhrEventWriterRegistry::new(recordings_dir.clone(), EventStoragePolicy::AhrOnly);
        let upgrade_frames = crate::upgrade_frames::UpgradeFrames::default();
        let version_transitions = crate::version_transitions::VersionTransitions::new(
            recordings_index_db.as_ref().map(|db| db.pool().clone()),
            upgrade_frames.clone(),
        );
        let recordings_index =
            recordings_index_db.map(|db| RecordingIndexUpdater::new(db, recordings_dir.clone()));
        Self {
            inner: Arc::new(RecordingAggregatorInner {
                registry,
                recordings_dir,
                tray_metrics,
                last_seen_seq: Mutex::new(HashMap::new()),
                acknowledgements_withheld: std::sync::atomic::AtomicBool::new(false),
                registration_counts_held: Arc::new((Mutex::new(false), std::sync::Condvar::new())),
                event_counts: Mutex::new(HashMap::new()),
                uploader,
                recordings_index,
                checkpoints: Mutex::new(HashMap::new()),
                next_connection_generation: AtomicU64::new(0),
                session_connections: Mutex::new(HashMap::new()),
                disconnected_recorder_grace,
                shutting_down: std::sync::atomic::AtomicBool::new(false),
                runner_beats: Arc::new(RunnerBeatLedger::new(std::time::Instant::now())),
                startup_reconciliation_grace,
                adoption: tokio::sync::Mutex::new(()),
                startup_reconciliation_candidates,
                deferred_startup_rows: Mutex::new(DeferredStartupRows::default()),
                control_links_seen: Mutex::new(HashSet::new()),
                upgrade_frames,
                version_transitions,
                event_producers_seen: Mutex::new(HashSet::new()),
                supervised_ends: Mutex::new(SupervisedEnds::default()),
                unadopted_runners: Mutex::new(HashMap::new()),
            }),
            prompt_controller: None,
            native_watch_hub: Arc::default(),
            direct_upstream: None,
            reconnect_window: ReconnectWindow::default(),
            checkpoint_liveness: CheckpointLiveness::default(),
            session_observers: Vec::new(),
            live_runner: None,
        }
    }

    /// Hand structured-prompt subscribers to `controller`.
    ///
    /// This aggregator's `task_manager_sock` is the one every session launched
    /// from the CLI is told about, so it is also where that session's ACP client
    /// registers to receive `ah session prompt` turns. The aggregator only
    /// records; the controller owns the registry prompts are delivered through.
    /// Without a controller such a registration is refused, which is the right
    /// answer for an aggregator with nothing to deliver from — and was the only
    /// answer before, so no CLI-launched session could be prompted
    /// (issue `2026-10-07-a-detached-empty-start-hands-back-an-id-no-agent-listens-on`, fixed in `842444bfe7`).
    #[must_use]
    pub fn with_prompt_subscriber_controller(
        mut self,
        controller: Option<Arc<dyn ah_rest_server::dependencies::TaskController>>,
    ) -> Self {
        self.prompt_controller = controller;
        self
    }

    /// Tell `observers` of every event this aggregator writes: the REST
    /// server's session event observers (its cache-warmth and inbox trackers).
    /// A recorder's events land in its recording, not in the REST session
    /// store whose writes notify them, so without this the server learns of
    /// them only when it next installs the session from its recording
    /// (`specs/Inbox-Prioritization.md` § "Where it lives").
    #[must_use]
    pub fn with_session_observers(
        mut self,
        observers: Vec<Arc<dyn ah_rest_server::models::SessionEventObserver>>,
    ) -> Self {
        self.session_observers = observers;
        self
    }

    /// Register every session of this aggregator with every connected server
    /// and stream its events there (Self-Hosted-Fleet M20,
    /// `specs/Auto-Daemonization.md` § AHR streaming upstream).
    #[must_use]
    pub fn with_direct_upstream(
        mut self,
        upstream: Option<crate::direct_upstream::DirectUpstream>,
    ) -> Self {
        self.direct_upstream = upstream;
        self
    }

    /// Report the sessions a previous daemon left whose recorder still runs,
    /// until it registers here, in `window`: the REST server's, which shows
    /// each such `running` session as `reconnecting` (`specs/Live-Upgrades.md`
    /// § Display, OD-5). Without it the window stays empty and nothing reads
    /// `reconnecting`.
    ///
    /// Only a session whose recorded recorder process lives
    /// ([`crate::session_adoption::recorded_recorder_alive`]) is awaited: one
    /// whose recorder is gone will never reconnect, and is not shown as if it
    /// would, whether or not this start's reconciliation (which a hot
    /// hand-over skips) stops it. A direct session, whose recorder runs on
    /// another machine, records no process here and is never awaited. Each
    /// awaited session leaves the window when its recorder registers, or when
    /// that process exits, which the watch below checks for on the runtime.
    #[must_use]
    pub fn with_reconnect_window(mut self, window: ReconnectWindow) -> Self {
        let recordings_dir = self.inner.recordings_dir.clone();
        let awaited: Vec<String> = self
            .inner
            .startup_reconciliation_candidates
            .iter()
            .filter(|session_id| {
                crate::session_adoption::recorded_recorder_alive(&recordings_dir, session_id)
            })
            .cloned()
            .collect();
        window.open(awaited.iter().cloned());
        if !awaited.is_empty() {
            // Without a runtime nothing watches, and a session whose recorder
            // exits stays awaited until it would have registered: the daemon
            // always builds its aggregator on the runtime.
            if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                runtime.spawn(watch_awaited_recorders(
                    window.clone(),
                    recordings_dir,
                    awaited,
                ));
            }
        }
        self.reconnect_window = window;
        self
    }

    /// Note in `liveness` the repetitions of each session's unchanged
    /// checkpoint report, which are not recorded (R1 of
    /// `specs/Auto-Daemonization.md` § Work that runs once per host): the
    /// REST server's, which lays them over the recording's
    /// `checkpoint_reported_at`. Without it the repetitions are still not
    /// recorded, and nothing reads them until the shutdown records the latest.
    #[must_use]
    pub fn with_checkpoint_liveness(mut self, liveness: CheckpointLiveness) -> Self {
        self.checkpoint_liveness = liveness;
        self
    }

    /// Spare at the startup reconciliation the sessions whose runner
    /// `probe` says lives, for as long as it does
    /// (`specs/Live-Upgrades.md` § Daemon replacement, "Restarts keep live
    /// sessions running").
    #[must_use]
    pub fn with_live_runner_probe(mut self, probe: Option<LiveRunnerProbe>) -> Self {
        self.live_runner = probe;
        self
    }

    /// What the runners last said about an agent upgrade: their answers to
    /// `PrepareUpgrade` and their `RunnerReplacing` fences
    /// (`specs/Live-Upgrades.md` § Stop and resume). Shared by clone.
    pub fn upgrade_frames(&self) -> crate::upgrade_frames::UpgradeFrames {
        self.inner.upgrade_frames.clone()
    }

    /// The daemon's decisions about version transitions: the session epoch
    /// advanced at a runner's fence, and the `SessionExecutionProfileChanged`
    /// records appended at the adoption (`specs/Live-Upgrades.md` § Stop and
    /// resume). The sender of `PrepareUpgrade` tells it what it asked for
    /// ([`crate::version_transitions::VersionTransitions::note_requested`]).
    /// Shared by clone.
    pub fn version_transitions(&self) -> crate::version_transitions::VersionTransitions {
        self.inner.version_transitions.clone()
    }

    #[doc(hidden)]
    pub fn with_disconnect_grace_for_tests(
        recordings_dir: PathBuf,
        disconnected_recorder_grace: Duration,
    ) -> Self {
        Self::with_uploader_and_disconnect_grace(
            recordings_dir,
            None,
            None,
            None,
            disconnected_recorder_grace,
            disconnected_recorder_grace,
        )
    }

    /// An aggregator over the daemon database `recordings_index_db`, with
    /// both grace periods chosen by the test.
    #[doc(hidden)]
    pub fn with_recordings_index_and_graces_for_tests(
        recordings_dir: PathBuf,
        recordings_index_db: Option<Database>,
        disconnected_recorder_grace: Duration,
        startup_reconciliation_grace: Duration,
    ) -> Self {
        Self::with_uploader_and_disconnect_grace(
            recordings_dir,
            None,
            None,
            recordings_index_db,
            disconnected_recorder_grace,
            startup_reconciliation_grace,
        )
    }

    /// Tell the REST server's recording summary maintainer of every change
    /// this aggregator makes to a recording: its registry is a separate
    /// writer of the same recordings directory, so without this a session
    /// it records gets its summary only from the maintainer's periodic
    /// backfill (`specs/Session-Activity-States.md` § "Recording summaries
    /// are kept as recordings are written"). `None` (a server that keeps no
    /// summaries) changes nothing.
    #[must_use]
    pub fn with_recording_summaries(
        self,
        maintainer: Option<Arc<ah_rest_server::recording_summaries::RecordingSummaryMaintainer>>,
    ) -> Self {
        if let Some(maintainer) = maintainer {
            self.inner.registry.set_recording_summaries(maintainer);
        }
        self
    }

    /// Wait at least `minimum` before the startup reconciliation judges its
    /// candidates ([`Self::spawn_startup_stale_recording_reconciliation`]).
    /// A hub replica that restarts within its node lease promises its own
    /// sessions one lease lifetime to reattach (FHA-M8, the reconnect grace;
    /// `specs/CLI/server.md`, `AH_COORDINATION_MODE`), so this pass must not
    /// interrupt them sooner. A shorter `minimum` keeps the default. Call it
    /// before the aggregator is cloned; on a shared one it changes nothing.
    #[must_use]
    pub fn with_startup_reconciliation_grace_at_least(mut self, minimum: Duration) -> Self {
        match Arc::get_mut(&mut self.inner) {
            Some(inner) => {
                inner.startup_reconciliation_grace =
                    inner.startup_reconciliation_grace.max(minimum);
            }
            None => tracing::warn!(
                "the startup reconciliation grace was given to a shared aggregator; it keeps its own"
            ),
        }
        self
    }

    /// Judge at startup only `candidates`, the recordings the daemon's start
    /// found before it served anything
    /// ([`capture_startup_reconciliation_candidates`]), instead of those
    /// present when this aggregator was built: the daemon's REST API answers
    /// before it builds its aggregator, and a session launched in between is
    /// not left over from a previous run (`specs/Auto-Daemonization.md`, the
    /// start's recovery of sessions awaiting a recorder). Call it before the
    /// aggregator is cloned; on a shared one it changes nothing.
    #[must_use]
    pub fn with_startup_reconciliation_candidates(mut self, candidates: BTreeSet<String>) -> Self {
        match Arc::get_mut(&mut self.inner) {
            Some(inner) => inner.startup_reconciliation_candidates = candidates,
            None => tracing::warn!(
                "the startup reconciliation candidates were given to a shared aggregator; it keeps the ones it found when it was built"
            ),
        }
        self
    }

    /// Borrow the underlying registry. Useful for callers that want to
    /// finalize sessions explicitly; not used by `handle_connection`.
    pub fn registry(&self) -> &AhrEventWriterRegistry {
        &self.inner.registry
    }

    /// Hand over the rows the start's pass over the persisted rows left
    /// `running` undecided (`session_adoption::StartupRowPass::deferred`):
    /// their recordings' latest status or exit lies further back than that
    /// pass reads. The start-up pass decides them first, from the whole
    /// recording ([`Self::decide_deferred_startup_row`]); one handed over
    /// after that pass began is decided at once, on its own task
    /// (`specs/Auto-Daemonization.md` § Foreground reconnection, "Adoption",
    /// step 1).
    pub fn defer_startup_judgement(&self, session_ids: &[String]) {
        if session_ids.is_empty() {
            return;
        }
        let late = {
            let mut rows = lock_unpoisoned(&self.inner.deferred_startup_rows);
            match &mut *rows {
                DeferredStartupRows::Waiting(waiting) => {
                    waiting.extend(session_ids.iter().cloned());
                    return;
                }
                DeferredStartupRows::Claimed => session_ids.to_vec(),
            }
        };
        let this = self.clone();
        tokio::spawn(async move {
            let pace = ah_rest_server::background_pace::Pace::new(None);
            for session_id in late {
                if this.session_has_active_connection(&session_id) {
                    continue;
                }
                this.decide_deferred_startup_row(&session_id, &pace).await;
            }
        });
    }

    /// The deferred rows, taken by the start-up pass: later ones are decided
    /// as they are handed over.
    fn claim_deferred_startup_rows(&self) -> BTreeSet<String> {
        let mut rows = lock_unpoisoned(&self.inner.deferred_startup_rows);
        match std::mem::replace(&mut *rows, DeferredStartupRows::Claimed) {
            DeferredStartupRows::Waiting(waiting) => waiting,
            DeferredStartupRows::Claimed => BTreeSet::new(),
        }
    }

    /// Decide a row the start's pass left undecided, from the whole recording:
    /// one whose recording does not await its recorder gets what that pass
    /// would have given it ([`Self::interrupt_deferred_startup_row`]). Answers
    /// the recording's lifecycle when it awaits its recorder, for the
    /// start-up pass to judge as it judges every such session; `None` when
    /// this decided the row.
    async fn decide_deferred_startup_row(
        &self,
        session_id: &str,
        pace: &ah_rest_server::background_pace::Pace,
    ) -> Option<LatestLifecycle> {
        let read_started = std::time::Instant::now();
        let lifecycle =
            read_lifecycle_off_worker(events_ahr_path(&self.inner.recordings_dir, session_id))
                .await;
        pace.rest_after(read_started.elapsed()).await;
        match lifecycle {
            Some(lifecycle) if lifecycle.awaits_its_recorder() => Some(lifecycle.latest()),
            lifecycle => {
                self.interrupt_deferred_startup_row(session_id, lifecycle.map(|l| l.latest()))
                    .await;
                None
            }
        }
    }

    /// What the start's pass over the persisted rows does to a row whose
    /// recording does not await its recorder, done for one it left undecided:
    /// the row is interrupted and, unless the recording records its agent's
    /// exit or a terminal status (or cannot be read), the interruption is
    /// marked in it as the start's own, so a recorder that registers later
    /// revives the session (`RecordingAggregator::mark_sessions_interrupted_by_startup`).
    /// Nothing changes when a recorder of the session is connected.
    async fn interrupt_deferred_startup_row(
        &self,
        session_id: &str,
        latest: Option<LatestLifecycle>,
    ) {
        let _adoption = self.inner.adoption.lock().await;
        if self.session_has_active_connection(session_id) {
            return;
        }
        let ts = chrono::Utc::now().timestamp_millis() as u64;
        let marked = latest.as_ref().is_some_and(|latest| !latest.ended());
        if marked {
            self.write_event(session_id, &startup_reconciliation_mark(ts));
            self.write_event(
                session_id,
                &SessionEvent::status(SessionStatus::Interrupted, ts),
            );
        }
        self.update_session_row(session_id, SessionRowChange::Interrupted { at_ms: ts })
            .await;
        self.reconnect_window.close(session_id);
        if marked {
            self.sync_recordings_index(session_id).await;
        }
        tracing::info!(
            event = "daemon_startup_session_marked_stale",
            session_id = %session_id,
            pass = "deferred_persisted_row",
            reason = "its recording, read whole, does not await its recorder",
            marked,
            "interrupted a persisted session the start left undecided"
        );
    }

    /// Reconcile AHR sessions that were left non-terminal before this daemon
    /// process started, for example because the previous daemon died before it
    /// could observe recorder disconnects.
    ///
    /// This task waits for the startup grace period
    /// ([`DEFAULT_STARTUP_RECONCILIATION_GRACE`]) before scanning so a
    /// recorder that survived a transient daemon restart can reconnect — its
    /// event producer or its control link — and keep the session running.
    /// Sessions with no active recorder after the grace period are marked
    /// `interrupted`, row and recording, with a mark that says the daemon's
    /// start interrupted them: a recorder that returns later revives the session
    /// ([`crate::session_adoption`]).
    pub fn spawn_startup_stale_recording_reconciliation(&self) {
        self.spawn_startup_stale_recording_reconciliation_then(|_| async {});
    }

    /// [`Self::spawn_startup_stale_recording_reconciliation`], then `after`
    /// with the sessions that still have a connected recorder once the grace
    /// period has passed, and those it left running because their recorder
    /// process or runner lives. That set is the daemon's answer to "which of the
    /// sessions a previous daemon left behind are still running": the cue for
    /// finishing what the predecessor owed to the sessions that did not
    /// survive it, such as the task manager's workspace removals
    /// (Git-Based-Snapshots.md § Cleanup, "Task session worktrees"), without
    /// touching a session whose recorder reconnected within the grace period
    /// or still runs.
    pub fn spawn_startup_stale_recording_reconciliation_then<F, Fut>(&self, after: F)
    where
        F: FnOnce(HashSet<String>) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = ()> + Send,
    {
        let this = self.clone();
        tokio::spawn(async move {
            let grace = this.inner.startup_reconciliation_grace;
            if !grace.is_zero() {
                tokio::time::sleep(grace).await;
            }
            // Self-Hosted-Fleet M20: a direct session registered here runs on
            // another machine and its recording is that machine's upload, record
            // for record. It has no recorder on this daemon by design, so it is
            // never "stale" here, and a status event written into it would
            // take the sequence number of the origin's next record.
            let uploaded = this.direct_session_ids().await;
            let (marked, left_running) =
                this.mark_stale_recordings_interrupted_except(&uploaded).await;
            if marked > 0 {
                tracing::info!(
                    marked,
                    "marked stale non-terminal recording sessions as stopped on daemon startup"
                );
            }
            // A session left running for its live recorder or runner has not
            // ended either, though no recorder of it is connected yet.
            let mut live = this.sessions_with_active_recorder();
            live.extend(left_running);
            after(live).await;
        });
    }

    #[doc(hidden)]
    pub async fn mark_stale_recordings_interrupted_for_tests(&self) -> usize {
        self.reconcile_stale_recordings_on_startup().await
    }

    /// Immediately reconcile non-terminal recordings left by a previous daemon.
    /// Production daemon startup normally uses
    /// [`Self::spawn_startup_stale_recording_reconciliation`] so live recorders
    /// have a reconnect grace period.
    pub async fn reconcile_stale_recordings_on_startup(&self) -> usize {
        self.mark_stale_recordings_interrupted_except(&HashSet::new()).await.0
    }

    /// [`Self::handle_connection_from`] for a connection whose peer the kernel
    /// did not describe: it may produce events, but never register as a
    /// session's recorder.
    pub async fn handle_connection(&self, stream: BoxedIpcStream) -> Result<()> {
        self.handle_connection_from(stream, ah_ipc::PeerProcess::unknown()).await
    }

    /// Read frames from `stream` until EOF, writing each one to the
    /// session's `events.ahr` file. The first frame MUST be
    /// `TaskManagerMessage::RegisterSession`; otherwise the function
    /// returns an error and the caller is expected to drop the stream.
    ///
    /// `peer` is the kernel's account of the connecting process
    /// ([`ah_ipc::IpcListener::accept_with_peer`]): a `RegisterRecorderControl`
    /// is only accepted from one attested to run outside every sandbox
    /// (`ah_core::recorder_control`).
    pub async fn handle_connection_from(
        &self,
        mut stream: BoxedIpcStream,
        peer: ah_ipc::PeerProcess,
    ) -> Result<()> {
        let first = TaskManagerMessage::read_from(&mut stream)
            .await
            .context("reading RegisterSession handshake from recorder")?;

        let (session_id, claimed_last_seq, runner_protocol_version, kind) = match first {
            TaskManagerMessage::RegisterSession(payload) => {
                let session_id = String::from_utf8(payload.session_id)
                    .context("session id is not valid UTF-8")?;
                (
                    session_id,
                    payload.last_event_seq,
                    RUNNER_PROTOCOL_VERSION_MIN_SUPPORTED,
                    "event_producer",
                )
            }
            TaskManagerMessage::RegisterRunner(payload) => {
                let session_id = String::from_utf8(payload.session_id)
                    .context("session id is not valid UTF-8")?;
                if !runner_protocol_version_supported(payload.runner_protocol_version) {
                    bail!(
                        "runner {session_id} declared unsupported protocol version {}; supported range is {}..={}",
                        payload.runner_protocol_version,
                        ah_core::task_manager_wire::RUNNER_PROTOCOL_VERSION_MIN_SUPPORTED,
                        ah_core::task_manager_wire::RUNNER_PROTOCOL_VERSION_CURRENT
                    );
                }
                (
                    session_id,
                    payload.last_event_seq,
                    payload.runner_protocol_version,
                    "runner",
                )
            }
            TaskManagerMessage::RegisterPromptSubscriber(session_id) => {
                let session_id = String::from_utf8(session_id)
                    .context("prompt subscriber session id is not valid UTF-8")?;
                // The same path-safety rule as a recorder's id: the controller
                // keys durable state by it.
                if !ah_rest_server::ahr_events::is_safe_session_id_component(&session_id) {
                    bail!(
                        "RegisterPromptSubscriber rejected: session_id {session_id:?} is not a \
                         safe path component"
                    );
                }
                let Some(controller) = self.prompt_controller.as_ref() else {
                    bail!(
                        "task_manager_sock connection sent RegisterPromptSubscriber for session \
                         {session_id}, but this aggregator has no controller to deliver prompts"
                    );
                };
                return controller.serve_prompt_subscriber(stream, session_id).await;
            }
            TaskManagerMessage::RegisterNativeWatchSubscriber(payload) => {
                use ah_agents::session_watchers::native_watch_hub::{
                    NativeWatchHub, serve_native_watch_subscriber,
                };
                let hub = self.native_watch_hub.get_or_init(NativeWatchHub::spawn).clone();
                return serve_native_watch_subscriber(&hub, stream, &payload)
                    .await
                    .context("serving a native-watch subscriber");
            }
            TaskManagerMessage::RegisterRecorderControl(payload) => {
                let session_socket = payload.session_socket_path();
                let session_id = String::from_utf8(payload.session_id)
                    .context("recorder control session id is not valid UTF-8")?;
                // Naming a session is not authority over it: every agent can
                // reach this socket. Only a process the kernel attests runs
                // outside every sandbox may become a session's recorder (see
                // `ah_core::recorder_control`), which also rejects an id that
                // is not a safe path component.
                let claim = match ah_core::recorder_control::authorize(
                    &peer,
                    &session_id,
                    &payload.capability,
                ) {
                    Ok(claim) => claim,
                    Err(refusal) => {
                        warn!(
                            session_id = %session_id,
                            reason = %refusal,
                            "refusing a recorder-control registration"
                        );
                        refuse_recorder_control(&mut stream).await;
                        bail!(
                            "RegisterRecorderControl for session {session_id} refused: {refusal}"
                        );
                    }
                };
                // The next daemon's start must not stop this session while
                // this process lives (`session_adoption::record_recorder_process`).
                let peer_pid = peer.pid().and_then(|pid| u32::try_from(pid).ok());
                if let Some(pid) = peer_pid {
                    if let Err(error) = crate::session_adoption::record_recorder_process(
                        &self.inner.recordings_dir,
                        &session_id,
                        pid,
                    ) {
                        warn!(session_id = %session_id, %error, "could not record the session's recorder process");
                    }
                }
                return self.serve_recorder_control(stream, claim, session_socket, peer_pid).await;
            }
            // A client's probe of whether this socket is accepted on
            // (`ah_core::task_manager_wire::task_manager_socket_answers`,
            // AD-AREQ10): answered, and the connection ends.
            TaskManagerMessage::PassthroughPing(nonce) => {
                let _ = TaskManagerMessage::PassthroughPong(nonce).write_to(&mut stream).await;
                return Ok(());
            }
            other => {
                bail!(
                    "task_manager_sock connection sent {} as opening frame; expected \
                     RegisterSession, RegisterRunner, RegisterPromptSubscriber or \
                     RegisterRecorderControl",
                    variant_name(&other)
                );
            }
        };

        // Reject session_ids that would escape `recordings_dir` when
        // joined as a path component. The per-session AHR files live at
        // `<recordings_dir>/<session_id>/events.ahr` (see
        // `ah_rest_server::ahr_events::events_ahr_path`), so an attacker
        // who can reach `task_manager_sock` (typically a sandboxed
        // process forwarded the socket for session recording) must NOT
        // be able to register a session_id like `../../home/victim/.ssh`
        // and have the daemon create/append into an arbitrary host
        // path. The shared writer registry also refuses these inputs as
        // defense in depth, but rejecting at the wire boundary surfaces
        // a clear error and avoids burning the connection's
        // bookkeeping.
        if !ah_rest_server::ahr_events::is_safe_session_id_component(&session_id) {
            bail!(
                "RegisterSession rejected: session_id {:?} is not a safe path component",
                session_id
            );
        }

        // Asked before this connection is registered: whether the session is
        // one this daemon already knows, from an earlier connection or as one
        // a previous daemon left.
        let reconnect = self.reconnect_of(
            &session_id,
            self.event_producer_connected_before(&session_id),
        );
        // The session is owed to the servers first (G1 f3): the steps below
        // count its recording on disk, commit its recordings_index row and
        // adopt it, which took minutes for a long recording on a busy
        // database, and the session stayed unknown to its hub meanwhile.
        // Nothing below ends the registration, and the upload worker reads
        // the recording itself; a status the adoption changes reaches the
        // server as a new registration (its key holds the status).
        if let Some(upstream) = self.direct_upstream.as_ref() {
            upstream.session_started(&session_id);
        }
        // Initialize / update the per-session de-dup cursor based on the
        // claim from the recorder and what's already on disk. We prefer
        // an existing in-memory cursor (set by an earlier connection
        // within this daemon's lifetime) since it's strictly more
        // up-to-date than disk.
        let claim_gap = self.initialize_session_cursor(&session_id, claimed_last_seq).await.map(
            |(claimed_last_seq, on_disk_max)| {
                let runner = kind == "runner";
                ClaimGap {
                    session_id: session_id.clone(),
                    claimed_last_seq,
                    on_disk_max,
                    registration: if runner { "runner" } else { "session" },
                    runner_protocol_version: runner.then_some(runner_protocol_version),
                    producer_exe: producer_exe_of(peer.pid()),
                }
            },
        );
        // Warned when the connection's first frame says how the producer
        // delivers, at its end, or at the bound, whichever comes first.
        let pending_claim_gap = Arc::new(Mutex::new(claim_gap));
        let claim_gap_bound = arm_claim_gap_bound(&pending_claim_gap);
        self.sync_recordings_index(&session_id).await;
        let connection_generation = self.register_session_connection(&session_id);
        self.adopt_reconnected_session(&session_id).await;

        log_local_session_registered(&session_id, kind, reconnect);
        debug!(
            session_id = %session_id,
            claimed_last_seq,
            runner_protocol_version,
            "RecordingAggregator: session registered (M9 resume)"
        );

        // This connection's usage-timing carriers, folded into the records
        // they precede (`UsageTimingFold`).
        let mut usage_timing = ah_rest_api_contract::UsageTimingFold::default();
        // The connection's two directions: frames are read here; the
        // acknowledgements a producer asks for are written by their own task
        // (`DeliveryAcks`), so a producer that reads them slowly never stalls
        // the reading of its frames.
        let (mut reader, writer) = tokio::io::split(stream);
        let mut acks = DeliveryAcks::new(writer);
        // A clean EOF and a read error (a reset, a corrupt frame) alike leave
        // the session without a final status from its recorder: its
        // execution was lost, which the marker below writes as
        // `interrupted` (NI-OD5), never as an outcome.
        let mut first_frame = true;
        loop {
            let read = TaskManagerMessage::read_from(&mut reader).await;
            if std::mem::take(&mut first_frame) {
                if let Some(gap) = take_claim_gap(&pending_claim_gap) {
                    gap.warn(match &read {
                        // A producer that delivers with acknowledgements asks
                        // for them in the write that registers it.
                        Ok(TaskManagerMessage::SessionEventSeq(payload))
                            if payload.is_delivery_acknowledgements_request() =>
                        {
                            "true"
                        }
                        Ok(_) => "false",
                        Err(_) => "unknown",
                    });
                }
            }
            match read {
                Ok(TaskManagerMessage::SessionEventSeq(payload))
                    if payload.is_delivery_acknowledgements_request() =>
                {
                    acks.start(self, &session_id);
                }
                Ok(msg) => {
                    match self
                        .dispatch(
                            &session_id,
                            msg,
                            FrameSource::EventProducer,
                            &mut usage_timing,
                        )
                        .await
                    {
                        Some(Delivery::Written(seq)) => acks.written(seq),
                        Some(Delivery::NotWritten(seq)) if acks.started() => {
                            // An acknowledgement covers every number below
                            // it, so nothing after an unwritten event may be
                            // acknowledged on this connection. Close it and
                            // move the cursor back to what was written: the
                            // producer reconnects, claims its last
                            // acknowledgement and sends the rest again.
                            let last_written = acks.last_written();
                            warn!(
                                session_id = %session_id,
                                seq,
                                last_written,
                                "an acknowledged producer's event could not be written; \
                                 closing its connection so it sends the event again"
                            );
                            self.rewind_session_cursor(&session_id, last_written);
                            break;
                        }
                        _ => {}
                    }
                }
                Err(err) if is_eof(&err) => {
                    debug!(session_id = %session_id, "recorder closed task_manager_sock connection");
                    self.judge_supervised_end(
                        &session_id,
                        TerminalObservation::RecorderEndOfStream,
                    )
                    .await;
                    break;
                }
                Err(err) => {
                    warn!(
                        session_id = %session_id,
                        error = %err,
                        "task_manager_sock read failed; closing connection"
                    );
                    break;
                }
            }
        }

        acks.stop();
        if let Some(bound) = claim_gap_bound {
            bound.abort();
        }

        // Close the session's events writer: its recorder is gone, and an
        // open writer per ended session would hold a descriptor for the
        // daemon's lifetime (Auto-Daemonization.md § "Event writer lifetime").
        // Closing seals nothing: a recorder that reconnects (M9) reopens the
        // file in append mode and continues the same recording.
        // Its latest checkpoint repetition is recorded first: no recorder
        // repeats it any more, so only the recording can carry it on.
        self.record_held_checkpoint(&session_id);
        self.checkpoint_liveness.forget(&session_id);
        self.inner.registry.finalize_session(&session_id);
        self.sync_recordings_index(&session_id).await;
        // The session stays live upstream while its control link is open
        // (G1 f1): only the session's last connection here ends it there.
        let last_connection =
            self.schedule_disconnected_recorder_marker(&session_id, connection_generation);
        if last_connection {
            if let Some(upstream) = self.direct_upstream.as_ref() {
                upstream.session_disconnected(&session_id);
            }
        }
        Ok(())
    }

    /// Serve a PTY recorder's control connection until it closes.
    ///
    /// `specs/Auto-Daemonization.md` § "The two-process model" gives the
    /// foreground agent's recorder two directions on this socket: worker →
    /// coordinator `PtyData` / `PtyResize` / `ExitStatus`, and coordinator →
    /// worker `InjectInput` / `Signal`. Both are served here:
    ///
    /// * inbound frames go through [`Self::dispatch`], which publishes the
    ///   terminal ones to the controller's follower hub (`/pty`, `/terminal`);
    /// * a sender for the outbound direction is registered with the controller,
    ///   so delivery to a CLI-launched session reaches its PTY.
    ///
    /// The connection is the session's recorder, so while it is open the
    /// session has a live recorder: the startup reconciliation spares it, a
    /// session the daemon's start had stopped is adopted again when it
    /// registers ([`Self::adopt_reconnected_session`]), and the
    /// disconnected-recorder marker waits for it as for the recorder's event
    /// producer (`DaemonSessionClient`). The control link reconnects within
    /// seconds of a daemon restart, while an idle session's event producer
    /// only does so with its next event. Without a
    /// controller (a daemon serving no REST) the frames have nowhere to go, but
    /// the connection is still held open and drained rather than dropped, so
    /// the recorder does not see a dead channel.
    async fn serve_recorder_control(
        &self,
        stream: BoxedIpcStream,
        claim: ah_core::recorder_control::RecorderControlClaim,
        session_socket: Option<PathBuf>,
        peer_pid: Option<u32>,
    ) -> Result<()> {
        let session_id = claim.session_id().to_string();
        let (mut reader, mut writer) = tokio::io::split(stream);
        let (sender, mut outbound) = tokio::sync::mpsc::unbounded_channel::<TaskManagerMessage>();

        // The verdict precedes everything else the recorder reads here, so it
        // knows it is the session's recorder before any input reaches it: the
        // controller queues it on `sender` before the sender is reachable.
        let attached = match self.prompt_controller.as_ref() {
            Some(controller) => match controller
                .attach_recorder_control(&claim, sender.clone(), session_socket)
                .await
            {
                Ok(()) => true,
                Err(err) => {
                    // An authorised capability whose session is still served
                    // by a live recorder of a different identity (one this
                    // daemon's executor launched itself): never take it over.
                    warn!(
                        session_id = %session_id,
                        error = %err,
                        "task controller refused the recorder's control connection"
                    );
                    let mut stream = reader.unsplit(writer);
                    refuse_recorder_control(&mut stream).await;
                    bail!(
                        "RegisterRecorderControl for session {session_id} refused by the task \
                         controller: {err}"
                    );
                }
            },
            None => {
                debug!(
                    session_id = %session_id,
                    "no task controller in this daemon; recorder control frames are drained"
                );
                // Nothing can send input without a controller.
                let _ = sender.send(TaskManagerMessage::RecorderControlVerdict(
                    ah_core::task_manager_wire::RECORDER_CONTROL_ACCEPTED,
                ));
                false
            }
        };

        // The outbound half. A frame the controller queued is only worth
        // anything if it reaches the recorder, so the queue is closed — and
        // later sends fail, which `deliver_terminal_control` reports — as soon
        // as the recorder is known to be gone: at EOF (signalled below,
        // BEFORE the controller unregisters the sender) or when a write stalls
        // because the recorder stopped reading, which also bounds what can
        // accumulate in the queue.
        let (close_tx, mut close_rx) = tokio::sync::oneshot::channel::<()>();
        let writer_session = session_id.clone();
        let mut writer_task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    _ = &mut close_rx => break,
                    frame = outbound.recv() => {
                        let Some(frame) = frame else { break };
                        match tokio::time::timeout(
                            RECORDER_CONTROL_WRITE_TIMEOUT,
                            frame.write_to(&mut writer),
                        )
                        .await
                        {
                            Ok(Ok(())) => {}
                            Ok(Err(error)) => {
                                debug!(
                                    session_id = %writer_session,
                                    error = %error,
                                    "writing to the recorder's control connection failed"
                                );
                                break;
                            }
                            Err(_) => {
                                warn!(
                                    session_id = %writer_session,
                                    timeout_secs = RECORDER_CONTROL_WRITE_TIMEOUT.as_secs(),
                                    "the recorder stopped reading its control connection; \
                                     closing it"
                                );
                                break;
                            }
                        }
                    }
                }
            }
            outbound.close();
            let mut dropped = 0usize;
            while outbound.try_recv().is_ok() {
                dropped += 1;
            }
            if dropped > 0 {
                warn!(
                    session_id = %writer_session,
                    dropped,
                    "frames queued for a recorder that left were not delivered"
                );
            }
        });

        let reconnect =
            self.reconnect_of(&session_id, self.control_link_connected_before(&session_id));
        log_local_session_registered(&session_id, "control_link", reconnect);
        let connection_generation = self.register_session_connection(&session_id);
        // A supervised runner this daemon did not launch is validated before
        // its first frame is read: its reports count only once it is adopted.
        match self.admit_runner(&session_id, peer_pid, reconnect.previous_daemon).await {
            RunnerAdmission::Admitted => {}
            // The adopted runner is the obligation's execution: the controller
            // owns it again as it owned the runner it launched (M4,
            // rehydration), so stop and cancel retire it and join that.
            RunnerAdmission::Adopted(runner) => {
                if let Some(controller) = self.prompt_controller.as_ref() {
                    if let Err(error) = controller.adopt_runner(&session_id, runner).await {
                        warn!(
                            session_id = %session_id,
                            error = %format!("{error:#}"),
                            "the task controller could not own the adopted runner"
                        );
                    }
                }
            }
            RunnerAdmission::Refused => {
                lock_unpoisoned(&self.inner.unadopted_runners)
                    .insert(session_id.clone(), connection_generation);
            }
        }
        // A returning control link makes the session owed to the servers now
        // (G1 f1): an idle session sends its RegisterSession only with its
        // next event, and stayed unknown to its hub until then (f49085c3: its
        // link at 21:51:23Z, owed at 22:21:45Z). Unless the adoption found it
        // ended (a terminal status, an unmarked interruption, or a recording
        // that is not a session's).
        match self.adopt_reconnected_session(&session_id).await {
            AdoptionOutcome::Ended => {}
            AdoptionOutcome::Revived | AdoptionOutcome::Adopted | AdoptionOutcome::AlreadyLive => {
                if let Some(upstream) = self.direct_upstream.as_ref() {
                    upstream.session_started(&session_id);
                }
            }
        }
        debug!(session_id = %session_id, attached, "RecordingAggregator: recorder control registered");
        let mut usage_timing = ah_rest_api_contract::UsageTimingFold::default();
        let writer_finished_first = loop {
            tokio::select! {
                read = TaskManagerMessage::read_from(&mut reader) => match read {
                    // The recorder types delivered prompts at the agent's
                    // boundary, and answers for each one it was handed
                    // (`ah_rest_server::boundary_prompts`): both belong to the
                    // controller that delivers prompts, with this connection.
                    Ok(TaskManagerMessage::SessionEventSeq(payload))
                        if payload.is_boundary_prompts_offer() =>
                    {
                        if let (true, Some(controller)) = (attached, self.prompt_controller.as_ref()) {
                            controller.recorder_offers_boundary_prompts(&session_id, &sender).await;
                        }
                    }
                    Ok(TaskManagerMessage::PromptDeliveryAck(ack)) => {
                        if let (true, Some(controller)) = (attached, self.prompt_controller.as_ref()) {
                            controller.recorder_prompt_answer(&session_id, &ack).await;
                        }
                    }
                    Ok(msg) => {
                        // The control link carries no acknowledgements: its
                        // events are the PTY's, never numbered by a producer.
                        let _ = self
                            .dispatch(
                                &session_id,
                                msg,
                                FrameSource::RecorderControl,
                                &mut usage_timing,
                            )
                            .await;
                    }
                    Err(err) if is_eof(&err) => {
                        debug!(session_id = %session_id, "recorder closed its control connection");
                        break false;
                    }
                    Err(err) => {
                        warn!(
                            session_id = %session_id,
                            error = %err,
                            "recorder control connection read failed; closing it"
                        );
                        break false;
                    }
                },
                _ = &mut writer_task => break true,
            }
        };

        {
            let mut unadopted = lock_unpoisoned(&self.inner.unadopted_runners);
            if unadopted.get(&session_id) == Some(&connection_generation) {
                unadopted.remove(&session_id);
            }
        }
        // Close the queue first, so nothing sent from here on is reported as
        // delivered, and only then unregister the sender.
        if !writer_finished_first {
            let _ = close_tx.send(());
            let _ = writer_task.await;
        }
        if attached {
            if let Some(controller) = self.prompt_controller.as_ref() {
                controller.detach_recorder_control(&session_id, &sender).await;
            }
        }
        // The link made the session live upstream (G1 f1): when it was the
        // session's last connection here, the session is no longer live there
        // either. The event producer's end does the same for its own.
        let last_connection =
            self.schedule_disconnected_recorder_marker(&session_id, connection_generation);
        if last_connection {
            if let Some(upstream) = self.direct_upstream.as_ref() {
                upstream.session_disconnected(&session_id);
            }
        }
        Ok(())
    }

    fn register_session_connection(&self, session_id: &str) -> u64 {
        let generation = self.inner.next_connection_generation.fetch_add(1, Ordering::Relaxed) + 1;
        let mut guard = match self.inner.session_connections.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        let state = guard.entry(session_id.to_string()).or_insert_with(|| SessionConnectionState {
            active_generations: HashSet::new(),
            generation,
            last_status: None,
        });
        state.active_generations.insert(generation);
        state.generation = generation;
        drop(guard);
        // One of the session's recorder connections is back.
        self.reconnect_window.close(session_id);
        generation
    }

    /// End `connection_generation` of `session_id`, and return whether it was
    /// the session's last open connection here (a recorder holds two: its
    /// event producer and its control link). Decided under the same lock that
    /// removes it, so of two connections that end at once exactly one is the
    /// last (G1 f1: the caller ends the session's liveness upstream on it).
    fn schedule_disconnected_recorder_marker(
        &self,
        session_id: &str,
        connection_generation: u64,
    ) -> bool {
        // The marker is owed when the session's LAST connection closes,
        // whichever registered last: a recorder holds two (its event producer
        // and its control link), and they close in either order. It is keyed
        // by the latest registration, so a connection that registers during
        // the grace cancels it.
        let marker_generation = {
            let mut guard = match self.inner.session_connections.lock() {
                Ok(g) => g,
                Err(poisoned) => poisoned.into_inner(),
            };
            let Some(state) = guard.get_mut(session_id) else {
                return true;
            };
            state.active_generations.remove(&connection_generation);
            if !state.active_generations.is_empty() {
                return false;
            }
            if state.last_status.as_ref().is_none_or(is_terminal_status) {
                return true;
            }
            state.generation
        };
        if !self.disconnect_may_stop(session_id) {
            debug!(
                session_id = %session_id,
                "the daemon is shutting down; a recorder disconnect stops no session"
            );
            return true;
        }

        let this = self.clone();
        let session_id = session_id.to_string();
        let grace = self.inner.disconnected_recorder_grace;
        tokio::spawn(async move {
            if !grace.is_zero() {
                tokio::time::sleep(grace).await;
            }
            this.mark_disconnected_recorder_if_stale(&session_id, marker_generation).await;
        });
        true
    }

    /// The daemon's shutdown has begun: a recorder disconnect from now on
    /// stops no session. A recorder that loses its connection because this
    /// daemon is going away still runs; whether its session ended is the next
    /// daemon's to decide, by its startup reconciliation, which marks its stop
    /// so the returning recorder revives the session
    /// (`specs/Auto-Daemonization.md` § Foreground reconnection, "Adoption";
    /// issue `2026-11-04-a-returning-recorder-no-longer-gets-its-session-adopted-back-to-running`).
    ///
    /// It also records each session's latest unrecorded checkpoint
    /// repetition, so the next daemon reads the report as fresh as this one
    /// held it (`holds_since` is in every recorded report already).
    pub fn begin_shutdown(&self) {
        self.inner.shutting_down.store(true, std::sync::atomic::Ordering::SeqCst);
        let sessions: Vec<String> = self.lock_checkpoints().keys().cloned().collect();
        for session_id in sessions {
            self.record_held_checkpoint(&session_id);
        }
    }

    fn is_shutting_down(&self) -> bool {
        self.inner.shutting_down.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Whether a recorder disconnect may stop `session_id` now: always while
    /// the daemon runs. Once its shutdown has begun, only when the session's
    /// agent exit is recorded. That session has ended, and a hot-upgrade
    /// successor, which runs no startup reconciliation, would not stop it.
    fn disconnect_may_stop(&self, session_id: &str) -> bool {
        if !self.is_shutting_down() {
            return true;
        }
        // From the recording's end: an exit is the last thing a session
        // records, and a whole read here held the shutdown for as long as it
        // took. Undecided reads as not exited, which leaves the session to
        // the next daemon's start, as every other session is left.
        LatestLifecycle::read_from_end(
            &events_ahr_path(&self.inner.recordings_dir, session_id),
            crate::session_adoption::START_READ_BUDGET,
        )
        .is_ok_and(|latest| latest.is_some_and(|latest| latest.exited))
    }

    async fn mark_disconnected_recorder_if_stale(
        &self,
        session_id: &str,
        connection_generation: u64,
    ) {
        // Checked again after the grace: the shutdown may have begun within it.
        if !self.disconnect_may_stop(session_id) {
            return;
        }
        let should_mark = {
            let guard = match self.inner.session_connections.lock() {
                Ok(g) => g,
                Err(poisoned) => poisoned.into_inner(),
            };
            guard.get(session_id).is_some_and(|state| {
                state.generation == connection_generation
                    && state.active_generations.is_empty()
                    && state.last_status.as_ref().is_some_and(|status| !is_terminal_status(status))
            })
        };
        if !should_mark {
            return;
        }
        // The aggregator knows only what the recorder reported. An operator's
        // stop is written to the row, not to the recording, and the recorder
        // it ends may go without reporting a terminal status. A marker
        // appended now would be later than the row's end, and the session
        // view lets a status event newer than a terminal row's end decide, so
        // it would relabel a deliberate stop as a lost execution (NI-OD5).
        if self.session_row_holds_an_operators_stop(session_id).await {
            debug!(
                session_id = %session_id,
                "the session's row holds an operator's stop; its recorder's disconnect marks nothing"
            );
            return;
        }

        let ts = chrono::Utc::now().timestamp_millis() as u64;
        let event = SessionEvent::status(DISCONNECTED_RECORDER_STATUS, ts);
        self.write_event(session_id, &event);
        self.judge_supervised_end(session_id, TerminalObservation::RecorderDisconnected)
            .await;
        self.end_row_of_a_lost_recorder(session_id, ts).await;
        // The marker is terminal: the session has ended, so its writer closes
        // and what its runner said about an upgrade is dropped.
        self.inner.registry.finalize_session(session_id);
        self.inner.upgrade_frames.forget(session_id);
        self.inner.version_transitions.forget(session_id);
        self.sync_recordings_index(session_id).await;
    }

    /// End the row of `session_id`, whose recorder the disconnect marker just
    /// marked lost at `at_ms`, when its recorder is gone for good: a handle is
    /// held while its session's row is not terminal, so a row left `running`
    /// keeps the session's name from the next launch, which is then refused
    /// until it passes `--replace` (`specs/Session-Handles.md` SH-AREQ5).
    ///
    /// The startup reconciliation's rule decides whether the recorder is gone
    /// for good: neither its recorded process nor its runner lives. A
    /// recorder still running can reconnect after the marker's grace (its
    /// control link backs off for up to seconds), and ending its row would
    /// free the name of a session that runs on. Its row stays as it was; the
    /// recording holds the marker, and the recorder's return revives the
    /// session ([`Self::adopt_reconnected_session`]).
    ///
    /// The check and the write are made under the adoption lock, after
    /// checking again that no recorder connection registered in the
    /// meantime, as the startup reconciliation does.
    async fn end_row_of_a_lost_recorder(&self, session_id: &str, at_ms: u64) {
        let _adoption = self.inner.adoption.lock().await;
        if self.session_has_active_connection(session_id)
            || crate::session_adoption::recorded_recorder_alive(
                &self.inner.recordings_dir,
                session_id,
            )
            || self.runner_lives(session_id)
        {
            debug!(
                session_id = %session_id,
                "the lost recorder's process or runner still lives, or it reconnected; its row is kept"
            );
            return;
        }
        self.update_session_row(session_id, SessionRowChange::Interrupted { at_ms })
            .await;
    }

    /// The direct sessions this daemon's database holds (sessions another
    /// machine registered and uploads; `ah_local_db::DirectSessions`). Empty
    /// without a database, or when it cannot be read.
    async fn direct_session_ids(&self) -> HashSet<String> {
        let Some(index) = self.inner.recordings_index.as_ref() else {
            return HashSet::new();
        };
        ah_local_db::DirectSessions::all_session_ids(index.db().pool())
            .await
            .map(|ids| ids.into_iter().collect())
            .unwrap_or_default()
    }

    /// Mark `interrupted` the startup candidates outside `skip` that no
    /// recorder is back for and whose recorder and runner are gone. Answers
    /// how many it marked and the sessions it left running for a live
    /// recorder or runner, which it watches until that process exits.
    async fn mark_stale_recordings_interrupted_except(
        &self,
        skip: &HashSet<String>,
    ) -> (usize, Vec<String>) {
        let mut marked = 0;
        let mut recorder_alive = Vec::new();
        let mut runner_alive = Vec::new();
        // The candidates are every recording the start found, often tens of
        // thousands, nearly all of them ended. Each is read on the blocking
        // pool, one at a time, and the pass rests after each
        // (ah_rest_server::background_pace): read on an async worker back to
        // back, under the adoption lock, these reads held the runtime for
        // minutes after a start (25.2 staging, 2026-11-27).
        let pace = ah_rest_server::background_pace::Pace::new(
            self.inner.recordings_index.as_ref().map(|index| index.db().pool().clone()),
        );
        // The rows the start left undecided first: each holds a `running`
        // row until it is decided, and its recording is read whole, so the
        // other candidates' reads must not delay it.
        let deferred = self.claim_deferred_startup_rows();
        let candidates = deferred.iter().chain(
            self.inner
                .startup_reconciliation_candidates
                .iter()
                .filter(|session_id| !deferred.contains(*session_id)),
        );
        for session_id in candidates {
            if skip.contains(session_id) || self.session_has_active_connection(session_id) {
                continue;
            }
            // A row the start left undecided is decided as the start would
            // have decided it; one that awaits its recorder goes on as any
            // other such session, with what its whole read found.
            let mut known = None;
            if deferred.contains(session_id) {
                match self.decide_deferred_startup_row(session_id, &pace).await {
                    Some(latest) => known = Some(latest),
                    None => continue,
                }
            }
            // Its recorder still runs and has not reconnected yet (an idle
            // event producer reconnects only with its next event): it is not
            // stopped while that process lives (specs/Live-Upgrades.md
            // § Daemon replacement).
            if crate::session_adoption::recorded_recorder_alive(
                &self.inner.recordings_dir,
                session_id,
            ) {
                recorder_alive.push(session_id.clone());
                continue;
            }
            // Its runner, by the activation store's live reference, still
            // runs: the same rule, for a runner whose recorder process was
            // never recorded.
            if self.runner_lives(session_id) {
                tracing::info!(
                    event = "daemon_startup_session_left_running",
                    session_id = %session_id,
                    pass = "recordings",
                    reason = "its runner process lives",
                    "left running a session whose runner process lives; it is stopped only if the runner exits before reconnecting"
                );
                runner_alive.push(session_id.clone());
                continue;
            }
            // An ended recording is left as it is, decided without the
            // adoption lock; only one that has not ended is decided under it
            // ([`Self::mark_stale_recording_interrupted`] reads it again there).
            let latest = match known {
                Some(latest) => Some(latest),
                None => {
                    let read_started = std::time::Instant::now();
                    let latest = read_latest_lifecycle_off_worker(events_ahr_path(
                        &self.inner.recordings_dir,
                        session_id,
                    ))
                    .await;
                    pace.rest_after(read_started.elapsed()).await;
                    latest
                }
            };
            let unended = latest.as_ref().is_some_and(|latest| {
                latest.latest_status.as_ref().is_some_and(|status| !is_terminal_status(status))
            });
            if !unended {
                continue;
            }
            if self.mark_stale_recording_interrupted(session_id, latest).await {
                marked += 1;
            }
        }
        if !recorder_alive.is_empty() {
            tracing::info!(
                sessions = ?recorder_alive,
                "left running the sessions whose recorder process lives; each is stopped only if it exits before reconnecting"
            );
        }
        let mut left_running = recorder_alive;
        left_running.extend(runner_alive);
        if !left_running.is_empty() {
            self.watch_live_recorders(left_running.clone());
        }
        (marked, left_running)
    }

    /// Whether the daemon's start found a live runner of `session_id`
    /// ([`Self::with_live_runner_probe`]).
    fn runner_lives(&self, session_id: &str) -> bool {
        self.live_runner.as_ref().is_some_and(|probe| probe(session_id))
    }

    /// Stop each of `sessions` once its recorder process and its runner have
    /// exited without a recorder having reconnected; leave it once a recorder
    /// connection is back.
    fn watch_live_recorders(&self, mut sessions: Vec<String>) {
        let this = self.clone();
        tokio::spawn(async move {
            while !sessions.is_empty() {
                tokio::time::sleep(LIVE_RECORDER_POLL_INTERVAL).await;
                let mut waiting = Vec::new();
                for session_id in sessions {
                    if this.session_has_active_connection(&session_id) {
                        continue;
                    }
                    if crate::session_adoption::recorded_recorder_alive(
                        &this.inner.recordings_dir,
                        &session_id,
                    ) || this.runner_lives(&session_id)
                    {
                        waiting.push(session_id);
                        continue;
                    }
                    this.mark_stale_recording_interrupted(&session_id, None).await;
                }
                sessions = waiting;
            }
        });
    }

    /// Mark `interrupted` one session a previous daemon left non-terminal,
    /// unless a recorder connection for it is back: its execution was lost and
    /// nobody decided it stops (`specs/Session-Activity-States.md` § A stop or
    /// a lost execution does not end a session). Returns whether it was
    /// marked.
    ///
    /// `read_before` is what the caller read of the recording, whole where its
    /// end did not settle it; `None` reads it here. The adoption lock is never
    /// held across a whole read: under it the recording is read from its end
    /// only, and where that does not settle it, `read_before` stands. Nothing
    /// appends to the recording in between but this daemon's adoption and
    /// marking, which take the same lock, and a recorder, which the active
    /// connection check sees. A whole read under the lock delayed every
    /// adoption and the start's marking for as long as it took (minutes for
    /// a recording of many GB), and the start publishes its PID file only
    /// after that marking.
    async fn mark_stale_recording_interrupted(
        &self,
        session_id: &str,
        read_before: Option<LatestLifecycle>,
    ) -> bool {
        let events_path = events_ahr_path(&self.inner.recordings_dir, session_id);
        if !is_regular_recording_candidate(&self.inner.recordings_dir, session_id) {
            return false;
        }
        let read_before = match read_before {
            Some(latest) => Some(latest),
            None => read_latest_lifecycle_off_worker(events_path.clone()).await,
        };
        // Decided and written under the adoption lock, so a recorder that
        // registers meanwhile either is seen here or sees this stop.
        let _adoption = self.inner.adoption.lock().await;
        if self.session_has_active_connection(session_id) {
            return false;
        }
        // The end decides unless it found an exit without the status before
        // it; then the caller's read, whole where needed, stands.
        let from_end = read_latest_from_end_off_worker(events_path)
            .await
            .flatten()
            .filter(LatestLifecycle::status_known);
        let Some(lifecycle) = from_end.or(read_before) else {
            return false;
        };
        let Some(status) = lifecycle.latest_status.as_ref() else {
            return false;
        };
        if is_terminal_status(status) {
            return false;
        }
        let ts = chrono::Utc::now().timestamp_millis() as u64;
        if *status == SessionStatus::Interrupted {
            // Interrupted already (by an earlier start, this start's pass
            // over the rows, or the disconnect marker): nothing is written to
            // the recording again. Marking it again made every start append
            // to every interrupted recording, and a second mark after an
            // unmarked interruption of an exited agent made that session
            // adoptable. Only a row still left `running` (a start that died
            // between the recording and the row) is brought in line.
            self.update_session_row(session_id, SessionRowChange::Interrupted { at_ms: ts })
                .await;
            self.reconnect_window.close(session_id);
            return false;
        }

        // Marked as the start's own interruption, so the session's recorder
        // can still revive it. A session whose agent's exit is recorded has
        // ended: its interruption is unmarked and nothing revives it.
        if !lifecycle.exited {
            self.write_event(session_id, &startup_reconciliation_mark(ts));
        }
        self.write_event(
            session_id,
            &SessionEvent::status(SessionStatus::Interrupted, ts),
        );
        self.judge_supervised_end(session_id, TerminalObservation::DaemonRestarted)
            .await;
        // A terminal marker for a session nobody records any more.
        self.inner.registry.finalize_session(session_id);
        self.update_session_row(session_id, SessionRowChange::Interrupted { at_ms: ts })
            .await;
        // Its recorder is gone: it is no longer awaited.
        self.reconnect_window.close(session_id);
        self.sync_recordings_index(session_id).await;
        tracing::info!(
            event = "daemon_startup_session_marked_stale",
            session_id = %session_id,
            pass = "recordings",
            reason = "no active connection after the startup grace",
            "marked a stale recording session interrupted"
        );
        true
    }

    /// Adopt a session whose recorder just registered (its event producer or
    /// its control link): if only a daemon's startup reconciliation had
    /// stopped it, it runs again — a `running` status event in its recording,
    /// and its row `running` with no end (`specs/Auto-Daemonization.md`
    /// § Foreground reconnection). A session that ended any other way is left
    /// as it ended.
    ///
    /// The first registration of a session this daemon has not seen also
    /// learns the session's recorded status, so the disconnected-recorder
    /// marker can tell when its recorder leaves again.
    ///
    /// This is the one place a reconnecting recorder's session is adopted or
    /// revived; the caller learns which from the [`AdoptionOutcome`].
    async fn adopt_reconnected_session(&self, session_id: &str) -> AdoptionOutcome {
        let known = self.known_session_status(session_id);
        // A status this daemon saw that is not `interrupted` (or, written by
        // a daemon before NI-OD5, `stopped`) is current; only an unknown or
        // such a session can need adopting.
        if let Some(status) = known
            .as_ref()
            .filter(|status| !matches!(status, SessionStatus::Interrupted | SessionStatus::Stopped))
        {
            return if is_terminal_status(status) {
                AdoptionOutcome::Ended
            } else {
                AdoptionOutcome::AlreadyLive
            };
        }
        if !is_regular_recording_candidate(&self.inner.recordings_dir, session_id) {
            return AdoptionOutcome::Ended;
        }
        let _adoption = self.inner.adoption.lock().await;
        let events_path = events_ahr_path(&self.inner.recordings_dir, session_id);
        let lifecycle = match RecordedLifecycle::read(&events_path) {
            Ok(lifecycle) => lifecycle,
            Err(err) => {
                warn!(
                    session_id = %session_id,
                    error = %err,
                    "cannot read the recording of a reconnecting recorder's session"
                );
                return AdoptionOutcome::Ended;
            }
        };
        let Some(stopped_at) = lifecycle.stopped_by_startup_reconciliation_at else {
            // A session the disconnect marker interrupted while this daemon
            // ran: its recorder's connections closed for longer than the
            // grace, and now its recorder is back. The execution was not lost
            // after all, so the session runs again, as one the start
            // interrupted does (`specs/Auto-Daemonization.md` § Adoption, step
            // 3, amended 2026-12-08). Not when the agent's exit is recorded
            // (it ended) or an operator stopped it (a deliberate stop stays).
            if lifecycle.latest_status == Some(SessionStatus::Interrupted)
                && !lifecycle.exited_since_running
                && !self.session_row_holds_an_operators_stop(session_id).await
            {
                let ts = chrono::Utc::now().timestamp_millis() as u64;
                self.write_event(
                    session_id,
                    &SessionEvent::status(SessionStatus::Running, ts),
                );
                self.update_session_row(session_id, SessionRowChange::Revived).await;
                self.sync_recordings_index(session_id).await;
                tracing::info!(
                    event = "recorder_reconnected_session_revived",
                    session_id = %session_id,
                    "revived a session the disconnect marker had interrupted: its recorder is back, so it runs again"
                );
                return AdoptionOutcome::Revived;
            }
            let status = known.or(lifecycle.latest_status);
            if let Some(status) = status.as_ref() {
                self.record_session_status_if_unknown(session_id, status.clone());
            }
            // An `interrupted` (or pre-NI-OD5 `stopped`) without the start's
            // mark ended some other way (the disconnect marker, its agent's
            // exit), and stays as it ended.
            return match status {
                Some(status)
                    if is_terminal_status(&status)
                        || matches!(
                            status,
                            SessionStatus::Interrupted | SessionStatus::Stopped
                        ) =>
                {
                    AdoptionOutcome::Ended
                }
                _ => AdoptionOutcome::Adopted,
            };
        };
        let ts = chrono::Utc::now().timestamp_millis() as u64;
        self.write_event(
            session_id,
            &SessionEvent::status(SessionStatus::Running, ts),
        );
        self.update_session_row(session_id, SessionRowChange::Revived).await;
        self.sync_recordings_index(session_id).await;
        tracing::info!(
            event = "daemon_restart_session_adopted",
            session_id = %session_id,
            stopped_ms_ago = ts.saturating_sub(stopped_at),
            "adopted a session the daemon's start had stopped: its recorder reconnected, so it runs again"
        );
        AdoptionOutcome::Revived
    }

    /// Record, in the recording of each session the start-up's database pass
    /// interrupted (`specs/Auto-Daemonization.md` § Adoption, step 1), that
    /// the start interrupted it: the `daemon_restart_stopped` mark, then
    /// `interrupted`. A recorder that registers for one of them later then
    /// adopts it (step 3), as it adopts a session the startup grace stopped;
    /// without the mark such a session stayed interrupted while its agent ran
    /// on (G7, 2026-12-04). A session with no recording yet (one judged just
    /// after it was launched) gets one holding these two events.
    ///
    /// Left as it is: a session whose recording records its agent's exit or a
    /// terminal status (it ended; the pass was right), and one that is not a
    /// safe path component. A session whose recorder is already connected
    /// again is revived instead of marked.
    pub async fn mark_sessions_interrupted_by_startup(&self, session_ids: &[String]) {
        for session_id in session_ids {
            if !ah_rest_server::ahr_events::is_safe_session_id_component(session_id) {
                continue;
            }
            let _adoption = self.inner.adoption.lock().await;
            if self.session_has_active_connection(session_id) {
                drop(_adoption);
                self.update_session_row(session_id, SessionRowChange::Revived).await;
                continue;
            }
            let events_path = events_ahr_path(&self.inner.recordings_dir, session_id);
            if events_path.exists() {
                // Read from its end only: this runs before the daemon
                // publishes its PID file, and the start's pass that
                // interrupted the row decided it the same way.
                let latest = match read_latest_from_end_off_worker(events_path).await {
                    Some(Some(latest)) => latest,
                    Some(None) => {
                        warn!(
                            session_id = %session_id,
                            "the end of the recording no longer settles how the session stands; its interruption is left unmarked"
                        );
                        continue;
                    }
                    None => continue,
                };
                // Ended, or interrupted already: an earlier interruption
                // keeps its own mark, or its lack of one.
                if latest.ended() || latest.latest_status == Some(SessionStatus::Interrupted) {
                    continue;
                }
            }
            let ts = chrono::Utc::now().timestamp_millis() as u64;
            self.write_event(session_id, &startup_reconciliation_mark(ts));
            self.write_event(
                session_id,
                &SessionEvent::status(SessionStatus::Interrupted, ts),
            );
            tracing::info!(
                event = "daemon_startup_session_interruption_marked",
                session_id = %session_id,
                "marked in its recording that the daemon's start interrupted the session, so its recorder can revive it"
            );
        }
    }

    /// The capability revision of `session_id`'s open managed obligation in
    /// the daemon database, if it has one: the session is supervised
    /// (Agent Session Supervision §1). `None` without a database, an
    /// obligation, or a successful read, and for a `legacy_unmanaged` or
    /// already terminal obligation, none of which this recorder judges.
    async fn supervised_capability_revision(&self, session_id: &str) -> Option<String> {
        let index = self.inner.recordings_index.as_ref()?;
        let tenant = session_tenant(index.db().pool(), session_id).await?;
        let obligation = match ah_local_db::SessionObligationStore::new(index.db().pool(), &tenant)
            .get(session_id)
            .await
        {
            Ok(obligation) => obligation?,
            Err(error) => {
                warn!(%session_id, %error, "could not read the session's supervision obligation");
                return None;
            }
        };
        if !obligation.is_supervised() {
            return None;
        }
        obligation.capability_revision
    }

    /// Judge an observed end of `session_id`'s execution against its
    /// obligation's capability revision (§8), when the session is
    /// supervised. The recorder never commits a terminal obligation: an
    /// exit, a closed PTY, the end of its stream, a lost recorder and a
    /// daemon restart are refused as completion whatever the capability
    /// accepts, and the judgement records the §5 evidence the supervisor
    /// recovers from ([`Self::supervised_execution_ends`]).
    async fn judge_supervised_end(&self, session_id: &str, observation: TerminalObservation) {
        let Some(revision) = self.supervised_capability_revision(session_id).await else {
            return;
        };
        let judged =
            judge_execution_end(ah_recovery_capability::registry(), &revision, observation);
        info!(
            event = "supervised_execution_end_judged",
            session_id = %session_id,
            observation = %judged.observation,
            capability_revision = %judged.capability_revision,
            obligation_may_close = judged.obligation_may_close(),
            cause = ?judged.evidence.as_ref().and_then(|e| e.recovery_cause()),
            "judged a supervised session's execution end"
        );
        let mut guard = match self.inner.supervised_ends.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.record(session_id, judged);
    }

    /// How this aggregator judged the observed ends of `session_id`'s
    /// executions, oldest first: one entry per observation of a supervised
    /// session (its agent's exit, its PTY's close, its recorder's end of
    /// stream or lost connection, a daemon restart that found it without a
    /// recorder). Empty for an unsupervised session, and for one of the
    /// sessions judged least recently once more than
    /// [`SUPERVISED_SESSIONS_KEPT`] have been ([`SupervisedEnds`]).
    pub fn supervised_execution_ends(&self, session_id: &str) -> Vec<SupervisedExecutionEnd> {
        let guard = match self.inner.supervised_ends.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.get(session_id)
    }

    /// Whether the session's row in the daemon database holds an operator's
    /// stop (`stopped` or `cancelled`), or one in progress (`stopping`, which
    /// the daemon writes before it signals the session's launch:
    /// `specs/Session-Activity-States.md` § How an execution ends, decision
    /// 1). `false` without a database, a row, or a successful read: the
    /// marker then behaves as it always did.
    async fn session_row_holds_an_operators_stop(&self, session_id: &str) -> bool {
        let Some(index) = self.inner.recordings_index.as_ref() else {
            return false;
        };
        let Some(tenant) = session_tenant(index.db().pool(), session_id).await else {
            return false;
        };
        match ah_local_db::SessionStore::new(index.db().pool(), &tenant).get(session_id).await {
            Ok(Some(row)) => matches!(row.status.as_str(), "stopped" | "stopping" | "cancelled"),
            Ok(None) => false,
            Err(error) => {
                warn!(%session_id, %error, "could not read the session's row before marking its recorder's disconnect");
                false
            }
        }
    }

    /// Apply `change` to the session's row in the daemon database, if this
    /// aggregator has one and the row exists.
    async fn update_session_row(&self, session_id: &str, change: SessionRowChange) {
        let Some(index) = self.inner.recordings_index.as_ref() else {
            return;
        };
        let Some(tenant) = session_tenant(index.db().pool(), session_id).await else {
            return;
        };
        let store = ah_local_db::SessionStore::new(index.db().pool(), &tenant);
        let result = match change {
            SessionRowChange::Interrupted { at_ms } => {
                let ended_at = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(at_ms as i64)
                    .unwrap_or_else(chrono::Utc::now)
                    .to_rfc3339();
                store.publish_terminal_status(session_id, "interrupted", &ended_at).await
            }
            SessionRowChange::Revived => store.revive_interrupted_session(session_id).await,
        };
        if let Err(error) = result {
            warn!(%session_id, ?change, %error, "could not update the session's row");
        }
    }

    /// The sessions with a recorder connected right now.
    fn sessions_with_active_recorder(&self) -> HashSet<String> {
        let guard = match self.inner.session_connections.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard
            .iter()
            .filter(|(_, state)| !state.active_generations.is_empty())
            .map(|(session_id, _)| session_id.clone())
            .collect()
    }

    /// Whether an event producer of `session_id` registered with this daemon
    /// before; records that one has now.
    fn event_producer_connected_before(&self, session_id: &str) -> bool {
        let mut guard = match self.inner.event_producers_seen.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        !guard.insert(session_id.to_string())
    }

    /// Whether a control link of `session_id` registered with this daemon
    /// before; records that one has now.
    fn control_link_connected_before(&self, session_id: &str) -> bool {
        let mut guard = match self.inner.control_links_seen.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        !guard.insert(session_id.to_string())
    }

    /// How a registering connection relates to what this daemon knows of
    /// `session_id`: `earlier_connection` is whether one of the same kind
    /// connected to it before.
    fn reconnect_of(&self, session_id: &str, earlier_connection: bool) -> Reconnect {
        Reconnect {
            earlier_connection,
            previous_daemon: self.inner.startup_reconciliation_candidates.contains(session_id),
        }
    }

    fn session_has_active_connection(&self, session_id: &str) -> bool {
        let guard = match self.inner.session_connections.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.get(session_id).is_some_and(|state| !state.active_generations.is_empty())
    }

    /// The latest status this daemon recorded for the session, if any.
    fn known_session_status(&self, session_id: &str) -> Option<SessionStatus> {
        let guard = match self.inner.session_connections.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.get(session_id).and_then(|state| state.last_status.clone())
    }

    fn record_session_status_if_unknown(&self, session_id: &str, status: SessionStatus) {
        let mut guard = match self.inner.session_connections.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        if let Some(state) = guard.get_mut(session_id) {
            state.last_status.get_or_insert(status);
        }
    }

    fn record_session_status(&self, session_id: &str, status: SessionStatus) {
        let mut guard = match self.inner.session_connections.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        let state = guard.entry(session_id.to_string()).or_insert_with(|| SessionConnectionState {
            active_generations: HashSet::new(),
            generation: 0,
            last_status: None,
        });
        if state.last_status.as_ref() == Some(&status) {
            return;
        }
        let previous = state.last_status.replace(status.clone());
        drop(guard);
        if is_terminal_status(&status) {
            // The session has ended: what its runner said about an upgrade
            // is of no use any more.
            self.inner.upgrade_frames.forget(session_id);
            self.inner.version_transitions.forget(session_id);
        }
        // A recorder resends its status after a reconnect; only a change is
        // logged (specs/Fleet-Observability.md § 3.2).
        let previous = previous.map_or_else(|| "not reported".to_string(), |s| s.to_string());
        info!(
            event = "local_session_status_changed",
            session_id = %session_id,
            status = %status,
            previous_status = %previous,
            "session status changed"
        );
    }

    /// On `RegisterSession`, reconcile the recorder's claimed `last_event_seq`
    /// with what the daemon has already persisted on disk for this session.
    ///
    /// Behavior:
    /// - If we already have an in-memory cursor (this daemon has seen this
    ///   session before during its current lifetime), keep it. It is
    ///   monotonic and authoritative.
    /// - Otherwise the cursor is the producer's claim. A
    ///   `DaemonSessionClient` claims the last seq it wrote whole and resends
    ///   only what follows it, so every frame it sends after the claim is
    ///   new. The record count of `events.ahr` is no cursor: the file also
    ///   holds records the producer never numbered (the daemon's own status
    ///   marks, its startup stop and adoption, exit and command-output logs,
    ///   events of other writers), and a cursor at that count dropped as
    ///   many of the producer's first events after every daemon restart
    ///   (`specs/Auto-Daemonization.md` § Foreground reconnection: "No agent
    ///   state is lost").
    ///
    /// The count of the recording's events reads the whole `events.ahr` (a
    /// minute for a recording of a few GB), so it runs on the blocking pool
    /// and without the cursor lock every session's frames take: before, it
    /// held both an async worker and that lock for its whole length, and
    /// every other session's events waited behind it.
    ///
    /// Returns the claim and the recording's event count when the claim is
    /// past the recording: frames the previous daemon had not read when it
    /// went away are lost, and the producer will not resend them. The caller
    /// warns of it once it knows how the producer delivers ([`ClaimGap`]).
    async fn initialize_session_cursor(
        &self,
        session_id: &str,
        claimed_last_seq: u64,
    ) -> Option<(u64, u64)> {
        if self.has_session_cursor(session_id) {
            return None;
        }
        let path = events_ahr_path(&self.inner.recordings_dir, session_id);
        // The recording's event count seeds the session's acknowledged-event
        // count (the recordings index), not the de-dup cursor.
        let held = Arc::clone(&self.inner.registration_counts_held);
        let counted = tokio::task::spawn_blocking(move || {
            let (gate, changed) = &*held;
            let mut gate = gate.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            while *gate {
                gate = changed.wait(gate).unwrap_or_else(|poisoned| poisoned.into_inner());
            }
            drop(gate);
            if path.exists() {
                count_agent_events(&path).map(|events| events as u64)
            } else {
                Ok(0)
            }
        })
        .await;
        let on_disk_max = match counted {
            Ok(Ok(events)) => events,
            Ok(Err(err)) => {
                warn!(
                    session_id = %session_id,
                    error = %err,
                    "failed to count events.ahr for resume; assuming empty"
                );
                0
            }
            Err(err) => {
                warn!(
                    session_id = %session_id,
                    error = %err,
                    "the count of events.ahr did not complete; assuming empty"
                );
                0
            }
        };

        let gap = (claimed_last_seq > on_disk_max).then_some((claimed_last_seq, on_disk_max));

        // Another connection of the session may have set the cursor while
        // the count ran; its cursor is this daemon's own and stays.
        self.inner
            .last_seen_seq
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .entry(session_id.to_string())
            .or_insert(claimed_last_seq);

        let mut counts = match self.inner.event_counts.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        counts.entry(session_id.to_string()).or_insert(on_disk_max);
        gap
    }

    fn session_event_count_from_disk(&self, session_id: &str) -> u64 {
        let path = events_ahr_path(&self.inner.recordings_dir, session_id);
        if !path.exists() {
            return 0;
        }
        match count_agent_events(&path) {
            Ok(events) => events as u64,
            Err(err) => {
                warn!(
                    session_id = %session_id,
                    path = %path.display(),
                    error = %err,
                    "failed to count events.ahr while initializing recording index count"
                );
                0
            }
        }
    }

    fn ensure_session_event_count_entry(&self, session_id: &str) {
        let mut counts = match self.inner.event_counts.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        if !counts.contains_key(session_id) {
            let count = self.session_event_count_from_disk(session_id);
            counts.insert(session_id.to_string(), count);
        }
    }

    fn increment_session_event_count(&self, session_id: &str) -> u64 {
        let mut counts = match self.inner.event_counts.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        let entry = counts.entry(session_id.to_string()).or_insert(0);
        *entry += 1;
        *entry
    }

    fn current_session_event_count(&self, session_id: &str) -> u64 {
        let counts = match self.inner.event_counts.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        counts
            .get(session_id)
            .copied()
            .unwrap_or_else(|| self.session_event_count_from_disk(session_id))
    }

    fn mark_recordings_index(&self, session_id: &str, acknowledged_seq: u64) {
        let Some(index) = self.inner.recordings_index.as_ref() else {
            return;
        };
        index.mark(session_id, acknowledged_seq);
    }

    async fn sync_recordings_index(&self, session_id: &str) {
        let Some(index) = self.inner.recordings_index.as_ref() else {
            return;
        };
        let acknowledged_seq = self.current_session_event_count(session_id);
        if let Err(err) = index.sync(session_id, acknowledged_seq).await {
            warn!(
                session_id = %session_id,
                acknowledged_seq,
                error = %format!("{err:#}"),
                "failed to synchronize daemon-local recordings_index row"
            );
        }
    }

    /// Returns true if the event was newly accepted (and the cursor was
    /// advanced); false if it's a duplicate that should be dropped.
    /// Whether this daemon has a de-dup cursor for the session.
    fn has_session_cursor(&self, session_id: &str) -> bool {
        let guard =
            self.inner.last_seen_seq.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.contains_key(session_id)
    }

    /// The session's de-dup cursor: the highest producer number accepted
    /// (0 before any).
    fn session_cursor(&self, session_id: &str) -> u64 {
        let guard =
            self.inner.last_seen_seq.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.get(session_id).copied().unwrap_or(0)
    }

    /// Lower the session's cursor to `last_written`, so the numbers above it,
    /// accepted but not written, are accepted again when they are resent.
    fn rewind_session_cursor(&self, session_id: &str, last_written: u64) {
        let mut guard =
            self.inner.last_seen_seq.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(cursor) = guard.get_mut(session_id) {
            *cursor = (*cursor).min(last_written);
        }
    }

    /// Test hook: while `true`, a registration's count of its recording
    /// waits, as a count of a very long recording takes long.
    #[doc(hidden)]
    pub fn hold_registration_counts_for_tests(&self, hold: bool) {
        let (held, changed) = &*self.inner.registration_counts_held;
        *held.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = hold;
        changed.notify_all();
    }

    /// Test hook: while `true`, the daemon writes events as usual but sends
    /// no acknowledgement, as a daemon killed between a write and its
    /// acknowledgement would.
    #[doc(hidden)]
    pub fn withhold_acknowledgements_for_tests(&self, withhold: bool) {
        self.inner.acknowledgements_withheld.store(withhold, Ordering::SeqCst);
    }

    fn try_accept_seq(&self, session_id: &str, seq: u64) -> bool {
        let mut guard = match self.inner.last_seen_seq.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        let entry = guard.entry(session_id.to_string()).or_insert(0);
        if seq <= *entry {
            return false;
        }
        *entry = seq;
        true
    }

    async fn persist_selected_model(&self, session_id: &str, event: &SessionEvent) {
        let SessionEvent::Orchestration(metadata) = event else {
            return;
        };
        if metadata.kind.as_slice() != b"model_selected" {
            return;
        }
        let Some(index) = &self.inner.recordings_index else {
            return;
        };
        let Some(payload) = metadata.payload.as_deref() else {
            return;
        };
        let Ok(payload) = serde_json::from_slice::<serde_json::Value>(payload) else {
            return;
        };
        let Some(model) = payload["model"].as_str().filter(|model| !model.trim().is_empty()) else {
            return;
        };
        let Some(tenant) = session_tenant(index.db().pool(), session_id).await else {
            return;
        };
        let store = ah_local_db::SessionStore::new(index.db().pool(), &tenant);
        if let Err(error) = store.update_selected_model(session_id, model).await {
            warn!(%session_id, %error, "Could not persist acknowledged session model");
        }
    }

    /// Store a runner's report (a heartbeat or its end record) in the
    /// session's obligation (`specs/Agent-Session-Supervision.md` §3.3,
    /// operator decision 2026-11-25; `SessionObligationStore::record_runner_report`).
    ///
    /// Only a report on the session's recorder control connection counts: the
    /// kernel attests that connection's peer outside every sandbox, while any
    /// process may open an event producer in the session's name, and a forged
    /// heartbeat would keep a dead runner looking alive. A report that names
    /// another session, or that does not read as a report, is dropped. Nothing
    /// of it is written to the recording or sent upstream.
    async fn store_runner_report(&self, session_id: &str, report_json: &[u8], source: FrameSource) {
        if source != FrameSource::RecorderControl {
            debug!(
                session_id = %session_id,
                "dropping a runner report from an event producer; only the recorder control \
                 connection may report"
            );
            return;
        }
        // A runner this daemon refused to adopt keeps nothing looking alive
        // (Agent Session Supervision §3.3, "Only the runner reports").
        if lock_unpoisoned(&self.inner.unadopted_runners).contains_key(session_id) {
            debug!(
                session_id = %session_id,
                "dropping a report of a runner this daemon did not adopt"
            );
            return;
        }
        let Some(index) = &self.inner.recordings_index else {
            return;
        };
        use ah_session_supervision::runner_reports::CarriedReport;
        // One ledger for both of the daemon's sockets (RA-M12): a beat the
        // stored one equals but for its time is held in memory.
        let stored = self
            .inner
            .runner_beats
            .store_carried(index.db().pool(), session_id, report_json)
            .await;
        match stored {
            Ok(CarriedReport::Recorded(outcome)) => {
                debug!(session_id = %session_id, ?outcome, "runner report");
            }
            Ok(CarriedReport::Malformed(error)) => {
                warn!(session_id = %session_id, %error, "dropping a malformed runner report");
            }
            Ok(CarriedReport::OtherSession(reported)) => warn!(
                session_id = %session_id,
                %reported,
                "dropping a runner report that names another session"
            ),
            Ok(CarriedReport::NoSessionRow) => {
                debug!(session_id = %session_id, "no session row; the runner report is not stored");
            }
            Ok(CarriedReport::Held) => {}
            Err(error) => {
                warn!(session_id = %session_id, %error, "could not store the runner report");
            }
        }
    }

    /// Whether the runner of `session_id` is stale, by the heartbeats this
    /// daemon holds in memory (§3.3 rules 2 and 3): a daemon that has not
    /// heard of it, soon after it started, answers unknown.
    pub fn runner_judgement(
        &self,
        session_id: &str,
    ) -> ah_session_supervision::runner_beats::Judgement {
        self.inner.runner_beats.judge(session_id, std::time::Instant::now())
    }

    /// Write each session's latest heartbeat that was kept in memory, at the
    /// daemon's shutdown (§3.3 rule 3), so the next daemon reads the column as
    /// fresh as this one held it. Call after [`Self::begin_shutdown`].
    pub async fn flush_runner_beats(&self) {
        if let Some(index) = &self.inner.recordings_index {
            self.inner.runner_beats.flush(index.db().pool()).await;
        }
    }

    /// The runners' heartbeat ledger, shared with the daemon's task executor.
    #[must_use]
    pub fn runner_beats(&self) -> Arc<RunnerBeatLedger> {
        Arc::clone(&self.inner.runner_beats)
    }

    /// Use `ledger` for the runners' heartbeats, the one the daemon's task
    /// executor also holds, so both sockets gate alike (RA-M12). Call before
    /// the aggregator is cloned or serves a connection.
    #[must_use]
    pub fn with_runner_beats(mut self, ledger: Arc<RunnerBeatLedger>) -> Self {
        match Arc::get_mut(&mut self.inner) {
            Some(inner) => inner.runner_beats = ledger,
            None => tracing::warn!(
                "the runner heartbeat ledger was given to a shared aggregator; it keeps its own"
            ),
        }
        self
    }

    /// Decide whether the runner on a registering control connection of
    /// `session_id` is the execution its obligation published (Agent Session
    /// Supervision §4 step 3 and §9.2: a daemon that restarted salvages the
    /// surviving runner; it never equates the loss of its in-memory handle
    /// with the loss of the runner). Returns [`RunnerAdmission::Refused`]
    /// when the runner is refused, [`RunnerAdmission::Adopted`] with its
    /// identity when it is adopted, and [`RunnerAdmission::Admitted`] when
    /// there is nothing to adopt.
    ///
    /// Nothing to adopt: a session no open managed obligation supervises, and
    /// a runner this daemon launched itself (the published identity names
    /// this daemon's boot id, or no identity is published yet for a session
    /// this daemon did not find at its start: a launch of its own still in
    /// flight). Every other runner is validated against the obligation and
    /// its manifest at the path the obligation records as its
    /// `runner_manifest_id` (`ah_session_supervision::runner_adoption`;
    /// operator decision 2026-12-06, requirement 1), with `peer_pid` the
    /// process the kernel attests on the connection.
    ///
    /// Adopting keeps the obligation's epoch and identity and makes no
    /// recovery instruction (§5, "Same current-epoch execution reconnects
    /// during salvage"); it records this daemon's boot id as the obligation's
    /// `daemon_boot_id` and appends the `execution_adopted` record (§10.1) in
    /// one transaction (requirement 3), and an adoption whose record cannot be
    /// written is not made. A refusal is logged
    /// (`execution_not_adopted`) and leaves the obligation to reconciliation
    /// (milestone M5); the runner's connection is still served, since
    /// fencing its outputs is that reconciliation's decision.
    async fn admit_runner(
        &self,
        session_id: &str,
        peer_pid: Option<u32>,
        found_at_start: bool,
    ) -> RunnerAdmission {
        #[cfg(target_os = "linux")]
        {
            use ah_session_supervision::runner_adoption::{
                AdoptionRefusal, RecordedRunnerExecution, read_runner_manifest,
                validate_runner_adoption,
            };
            let Some(index) = &self.inner.recordings_index else {
                return RunnerAdmission::Admitted;
            };
            let Some(tenant) = session_tenant(index.db().pool(), session_id).await else {
                return RunnerAdmission::Admitted;
            };
            let store = ah_local_db::SessionObligationStore::new(index.db().pool(), &tenant);
            let obligation = match store.get(session_id).await {
                Ok(Some(obligation)) if obligation.is_supervised() => obligation,
                Ok(_) => return RunnerAdmission::Admitted,
                Err(error) => {
                    // Not known to be adoptable: refused until a registration
                    // can read the obligation.
                    warn!(
                        event = "execution_not_adopted",
                        session_id = %session_id,
                        %error,
                        "cannot read the session's obligation; its runner is not adopted"
                    );
                    return RunnerAdmission::Refused;
                }
            };
            let own_boot = ah_session_supervision::production_launch::daemon_boot_id();
            match &obligation.execution_identity {
                Some(identity) if identity.daemon_boot_id == own_boot => {
                    return RunnerAdmission::Admitted;
                }
                None if !found_at_start => return RunnerAdmission::Admitted,
                _ => {}
            }
            // The manifest is where the ledger says it is: the launch
            // recorded its path as the identity's `runner_manifest_id`.
            let manifest_path = obligation
                .execution_identity
                .as_ref()
                .map(|identity| PathBuf::from(&identity.runner_manifest_id))
                .filter(|path| path.is_absolute());
            let adopted_manifest = manifest_path.clone();
            let recorded = RecordedRunnerExecution::from_obligation(&obligation);
            let verdict = tokio::task::spawn_blocking(move || {
                let recorded = recorded?;
                let manifest_path = manifest_path.ok_or_else(|| {
                    AdoptionRefusal::ManifestUnreadable(
                        "the obligation records no runner manifest path".to_string(),
                    )
                })?;
                let manifest = read_runner_manifest(&manifest_path)?;
                validate_runner_adoption(&manifest, &recorded, peer_pid)
            })
            .await
            .unwrap_or_else(|error| Err(AdoptionRefusal::Unverifiable(error.to_string())));
            let verdict = match verdict {
                Ok(adopted) => self
                    .record_adoption(&store, &obligation, &adopted, own_boot)
                    .await
                    .map(|seq| (adopted, seq))
                    .map_err(|error| {
                        AdoptionRefusal::Unverifiable(format!(
                            "the adoption record could not be written: {error}"
                        ))
                    }),
                Err(refusal) => Err(refusal),
            };
            match verdict {
                Ok((adopted, event_seq)) => {
                    info!(
                        event = "execution_adopted",
                        session_id = %session_id,
                        execution_epoch = adopted.execution_epoch,
                        execution_id = %adopted.execution_id,
                        runner_pid = adopted.pid,
                        containment = ?adopted.containment,
                        event_seq,
                        "adopted the surviving runner of the current epoch"
                    );
                    match adopted_manifest {
                        Some(manifest_path) => {
                            RunnerAdmission::Adopted(ah_rest_server::dependencies::AdoptedRunner {
                                pid: adopted.pid,
                                start_ticks: adopted.start_ticks,
                                execution_epoch: adopted.execution_epoch,
                                manifest_path,
                            })
                        }
                        // Unreachable: the manifest was read at this path.
                        None => RunnerAdmission::Admitted,
                    }
                }
                Err(refusal) => {
                    warn!(
                        event = "execution_not_adopted",
                        session_id = %session_id,
                        execution_epoch = obligation.execution_epoch,
                        reason = %refusal,
                        "the reconnecting runner is not the obligation's execution; not adopted"
                    );
                    RunnerAdmission::Refused
                }
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            // No platform but Linux publishes a process identity yet (M4m,
            // M4w), so there is nothing to validate a runner against.
            let _ = (session_id, peer_pid, found_at_start);
            RunnerAdmission::Admitted
        }
    }

    /// Write the adoption record of `adopted` (Agent Session Supervision §4,
    /// operator decision 2026-12-06, requirement 3): this daemon's boot id
    /// `own_boot` as the obligation's `daemon_boot_id`, and the
    /// `execution_adopted` supervision event (§10.1), in one transaction of
    /// the obligation store. Returns the event's sequence number.
    #[cfg(target_os = "linux")]
    async fn record_adoption(
        &self,
        store: &ah_local_db::SessionObligationStore,
        obligation: &ah_local_db::SessionObligation,
        adopted: &ah_session_supervision::runner_adoption::AdoptableRunner,
        own_boot: &str,
    ) -> anyhow::Result<i64> {
        let identity = obligation
            .execution_identity
            .as_ref()
            .context("the obligation publishes no execution identity")?;
        let birth = identity
            .process_birth_identity
            .as_deref()
            .context("the obligation publishes no process birth identity")?;
        let process_id = identity.process_id.context("the obligation publishes no process id")?;
        // A state's wire name (`progressing`, `live`, ...).
        fn wire<T: serde::Serialize>(value: &T) -> String {
            serde_json::to_value(value)
                .ok()
                .and_then(|value| value.as_str().map(str::to_string))
                .unwrap_or_default()
        }
        let event =
            SessionEvent::SessionSupervision(ah_rest_api_contract::SessionSupervisionEvent {
                // One incident per adopting daemon and epoch: a restart that
                // adopts the same execution again is another incident.
                incident_id: format!(
                    "adoption:{}:{}:{}",
                    obligation.session_id, adopted.execution_epoch, own_boot
                )
                .into_bytes(),
                recovery_generation: obligation.recovery_attempt,
                phase: b"execution_adopted".to_vec(),
                subject: b"agent_execution".to_vec(),
                // A daemon cannot emit while it is dead; its successor records
                // the supervisor's restart it observed (§10.1).
                cause: b"supervisor_restart".to_vec(),
                evidence_kind: b"runner_manifest".to_vec(),
                previous_epoch: adopted.execution_epoch,
                current_epoch: adopted.execution_epoch,
                desired_progress: wire(&obligation.desired_progress()).into_bytes(),
                observed_execution: wire(&obligation.observed_execution()).into_bytes(),
                presentation_key: b"session_supervision.execution_adopted".to_vec(),
                severity: b"info".to_vec(),
                timestamp: u64::try_from(chrono::Utc::now().timestamp_millis()).unwrap_or_default(),
            });
        // The durable form every `session_events` row holds, which the
        // history and the wait-state fold decode.
        let (kind, payload) = ah_rest_api_contract::durable_session_event(&event)?;
        Ok(store
            .record_execution_adopted(&ah_local_db::ExecutionAdoption {
                session_id: &obligation.session_id,
                execution_epoch: adopted.execution_epoch,
                process_id,
                process_birth_identity: birth,
                adopting_daemon_boot_id: own_boot,
                event_kind: &kind,
                event_payload: &payload,
            })
            .await?)
    }

    /// Hand a recorder's terminal frame to the controller's follower hub.
    async fn publish_terminal_frame(&self, session_id: &str, frame: TaskManagerMessage) {
        if let Some(controller) = self.prompt_controller.as_ref() {
            controller.publish_terminal_frame(session_id, frame).await;
        }
    }

    /// Handle one frame of a session's producer. `usage_timing` folds the
    /// stream's usage-timing carriers (`SessionEventSeq` frames numbered
    /// `USAGE_TIMING_CARRIER_SEQ`) into the records they precede
    /// ([`ah_rest_api_contract::UsageTimingFold`]): a carrier is neither
    /// written nor sent upstream nor counted, and the record is stored and
    /// uploaded under its own number with its first-usage time
    /// (`specs/LLM-Request-Capture.md` LRC-AREQ2 "Spending rate").
    /// Handle one frame of a session's connection. Returns what became of a
    /// numbered event (`SessionEventSeq` above the session's cursor): its
    /// sequence number, written or not ([`Delivery`]); `None` for every other
    /// frame, a duplicate and a carrier among them.
    async fn dispatch(
        &self,
        session_id: &str,
        msg: TaskManagerMessage,
        source: FrameSource,
        usage_timing: &mut ah_rest_api_contract::UsageTimingFold,
    ) -> Option<Delivery> {
        let mut delivery = None;
        // Terminal frames feed what `/pty` and `/terminal` serve as the
        // session's screen, so only the session's authorised recorder may
        // publish them. An event producer's connection names its session
        // without proof — any agent can open one — and must not be able to
        // write into another session's terminal.
        let terminal = source == FrameSource::RecorderControl;
        match msg {
            // A runner's report travels only in a carrier frame (below); one
            // sent as an event of its own is dropped, never written, uploaded
            // or served (Agent Session Supervision §3.3: it carries PIDs and a
            // cgroup path, which product events keep out).
            TaskManagerMessage::SessionEvent(SessionEvent::RunnerReport(_)) => {
                debug!(session_id = %session_id, "dropping a runner report sent as an event");
            }
            TaskManagerMessage::SessionEvent(event) => {
                self.write_event_observed(session_id, &event).await;
                self.persist_selected_model(session_id, &event).await;
            }
            TaskManagerMessage::SessionEventSeq(payload) if payload.is_usage_timing_carrier() => {
                // A carrier (sequence number 0): never written, uploaded or
                // counted against the session's sequence numbers.
                match payload.decode_event() {
                    // A usage-timing carrier (`USAGE_TIMING_CARRIER_SEQ`): kept
                    // for the record that follows.
                    Ok(carrier @ SessionEvent::LlmUsageTiming(_)) => {
                        let _ = usage_timing.fold(carrier);
                    }
                    // A runner's report (`RUNNER_REPORT_CARRIER_SEQ`; Agent
                    // Session Supervision §3.3): only from the attested runner.
                    Ok(SessionEvent::RunnerReport(report)) => {
                        self.store_runner_report(session_id, &report.report_json, source).await;
                    }
                    _ => {}
                }
            }
            TaskManagerMessage::SessionEventSeq(payload) => {
                if !self.try_accept_seq(session_id, payload.seq) {
                    debug!(
                        session_id = %session_id,
                        seq = payload.seq,
                        "Dropping duplicate SessionEventSeq frame"
                    );
                    return None;
                }
                let seq = payload.seq;
                match payload.decode_events() {
                    Ok(events) => {
                        // Every event of the frame must reach the file before
                        // its number may be acknowledged.
                        let mut written = true;
                        // A legacy frame carries the park and its kind under one seq. Upstream
                        // takes the park only: the kind would reuse the seq, and the uploader
                        // rejects a batch whose seqs do not run on (the session upload would
                        // then abort). The kind is still written locally.
                        for (index, event) in events.into_iter().enumerate() {
                            // A usage record takes the time of the carrier
                            // that came before it; a carrier never comes
                            // under a number of its own.
                            let Some(event) = usage_timing.fold(event) else {
                                continue;
                            };
                            // A runner's report under a number of its own is
                            // dropped, as above.
                            if matches!(event, SessionEvent::RunnerReport(_)) {
                                debug!(
                                    session_id = %session_id,
                                    seq,
                                    "dropping a runner report outside its carrier"
                                );
                                continue;
                            }
                            written &= self.write_event_observed(session_id, &event).await;
                            self.persist_selected_model(session_id, &event).await;
                            if index == 0 {
                                self.enqueue_upstream(session_id, seq, &event);
                            }
                        }
                        delivery = Some(if written {
                            Delivery::Written(seq)
                        } else {
                            Delivery::NotWritten(seq)
                        });
                    }
                    Err(err) => {
                        // Undecodable now is undecodable on every resend:
                        // the frame is passed over, as before, and a later
                        // acknowledgement covers its number.
                        warn!(
                            session_id = %session_id,
                            ?err,
                            "Failed to decode inner SessionEvent from SessionEventSeq"
                        );
                        delivery = Some(Delivery::Written(seq));
                    }
                }
            }
            // PtyData / PtyResize / PtyExit / CommandChunk / ExitStatus /
            // SessionFileEvent are recorder→aggregator informational
            // frames. AhrEventWriterRegistry only persists SessionEvent
            // payloads today.
            TaskManagerMessage::CommandChunk(chunk) => {
                if terminal {
                    self.publish_terminal_frame(
                        session_id,
                        TaskManagerMessage::CommandChunk(chunk.clone()),
                    )
                    .await;
                }
                let level = if chunk.stream == 1 {
                    SessionLogLevel::Error
                } else {
                    SessionLogLevel::Info
                };
                let message = String::from_utf8_lossy(&chunk.data).to_string();
                let tool_execution_id = String::from_utf8_lossy(&chunk.execution_id).to_string();
                let ts = chrono::Utc::now().timestamp_millis() as u64;
                let event = SessionEvent::log(level, message, Some(tool_execution_id), ts);
                self.write_event(session_id, &event);
            }
            TaskManagerMessage::PtyExit(code) => {
                // Followers exit on this frame instead of waiting for the
                // socket to close.
                if terminal {
                    self.publish_terminal_frame(session_id, TaskManagerMessage::PtyExit(code))
                        .await;
                }
                let ts = chrono::Utc::now().timestamp_millis() as u64;
                let event = SessionEvent::log(
                    SessionLogLevel::Info,
                    format!("[pty:exit] code={code}"),
                    None,
                    ts,
                );
                self.write_event(session_id, &event);
                self.judge_supervised_end(
                    session_id,
                    TerminalObservation::PtyClosed {
                        exit_code: reported_exit_code(code),
                    },
                )
                .await;
            }
            TaskManagerMessage::ExitStatus(code) => {
                // The PTY recorder reports its child's exit as `ExitStatus`;
                // to a terminal follower that is the end of the stream.
                if terminal {
                    self.publish_terminal_frame(session_id, TaskManagerMessage::PtyExit(code))
                        .await;
                }
                let ts = chrono::Utc::now().timestamp_millis() as u64;
                let event = SessionEvent::log(
                    SessionLogLevel::Info,
                    format!("[exit] status={code}"),
                    None,
                    ts,
                );
                self.write_event(session_id, &event);
                // A failed exit is also the session's failure reason: an
                // `error` event, which the session API reads as
                // `failure_reason` when nothing earlier explained the failure
                // (`specs/REST-Service/API.md` § "List Sessions").
                if let Some(reason) = agent_exit_failure_reason(code) {
                    self.write_event(session_id, &SessionEvent::error(reason, ts));
                }
                // The agent's exit, whatever its status, is an observation of
                // the execution and never completes a supervised session
                // (SS-2): it is judged, not obeyed.
                let observation = match reported_exit_code(code) {
                    Some(code) => TerminalObservation::ProcessExited {
                        termination: ProcessTermination::Exited { code },
                    },
                    None => TerminalObservation::PtyClosed { exit_code: None },
                };
                self.judge_supervised_end(session_id, observation).await;
            }
            // The terminal stream itself. The recorder persists it to its own
            // `recording.ahr`; here it only has to reach terminal followers.
            // `BacklogFloor` is the recorder announcing the PTY byte offset of
            // the next `PtyData`, which lets a follower stitch the live stream
            // to `recording.ahr`.
            frame @ (TaskManagerMessage::PtyData(_)
            | TaskManagerMessage::PtyResize(_)
            | TaskManagerMessage::BacklogFloor(_))
                if terminal =>
            {
                self.publish_terminal_frame(session_id, frame).await;
            }
            TaskManagerMessage::PtyData(_) | TaskManagerMessage::PtyResize(_) => {
                warn!(
                    session_id = %session_id,
                    "Discarding a terminal frame from a connection that is not the session's \
                     recorder"
                );
            }
            // TODO(M8/M10): persist SessionFileEvent through the AHR writer
            // once the AhrEventWriterRegistry API accepts non-SessionEvent
            // payloads.
            TaskManagerMessage::SessionFileEvent(_)
            | TaskManagerMessage::PassthroughPing(_)
            | TaskManagerMessage::PassthroughPong(_)
            | TaskManagerMessage::BacklogFloor(_)
            | TaskManagerMessage::RegisterPromptSubscriber(_)
            // The AHR aggregator has no lifecycle state to publish, so the
            // producer's drain announcement carries no work for it. Keep
            // reading: a single `task_manager_sock` connection may be shared
            // by several sessions, so this frame must not end the connection.
            | TaskManagerMessage::ProducerDrained(_)
            // A follower frame (the runner lifts its fence for viewers only);
            // the daemon is not sent it.
            | TaskManagerMessage::RunnerReplacingAborted(_)
            // Carried only on the remote-session daemon's command-exec
            // channel, to the recorder that reads it.
            | TaskManagerMessage::PtyExitSignal(_)
            // Session-socket acknowledgements travel between a recorder and
            // its followers only.
            | TaskManagerMessage::SessionControlAckRequest(_)
            | TaskManagerMessage::SessionControlAck(_)
            | TaskManagerMessage::RegisterNativeWatchSubscriber(_)
            | TaskManagerMessage::NativeWatchVerdict(_)
            | TaskManagerMessage::NativeFilesChanged(_)
            | TaskManagerMessage::InterruptTurn(_)
            | TaskManagerMessage::RegisterTurnControl(_)
            | TaskManagerMessage::GateDecision(_)
            | TaskManagerMessage::ScreenBacklogRequest(_) => {
                debug!(
                    session_id = %session_id,
                    "Ignoring non-event task_manager_sock frame in M7 aggregator (covered in M8/M10)"
                );
            }
            // Server-→-recorder messages should not arrive on the
            // aggregator's listener. Log + drop rather than rejecting
            // the whole connection.
            TaskManagerMessage::InjectInput(_)
            | TaskManagerMessage::Signal(_)
            | TaskManagerMessage::SendPrompt(_)
            | TaskManagerMessage::SendPromptOperation(_)
            | TaskManagerMessage::PromptDeliveryAck(_)
            | TaskManagerMessage::PromptSubscriberReady(_)
            | TaskManagerMessage::TerminalStatusPublished(_)
            | TaskManagerMessage::DeliverQuestionAnswer(_)
            | TaskManagerMessage::DeliverManagerQuestionAnswer(_)
            | TaskManagerMessage::PrepareUpgrade(_) => {
                warn!(
                    session_id = %session_id,
                    "Discarding server-to-recorder frame received on task_manager_sock"
                );
            }
            // The runner's fence and its answer to `PrepareUpgrade`
            // (Live-Upgrades "Stop and resume" steps 1 and 2): kept for the
            // daemon's upgrade driver, which reads them with
            // `RecordingAggregator::upgrade_frames`.
            TaskManagerMessage::RunnerReplacing(payload) => {
                info!(
                    session_id = %session_id,
                    generation = payload.generation,
                    reason = %payload.reason_text(),
                    from = %payload.from_text(),
                    to = %payload.to_text(),
                    "runner is replacing the agent"
                );
                if self.seed_version_transitions(session_id).await {
                    self.inner
                        .version_transitions
                        .on_replacing(session_id, &payload, |records| {
                            self.write_events(session_id, records)
                        })
                        .await;
                }
                self.inner.upgrade_frames.note_replacing(session_id, payload);
            }
            TaskManagerMessage::UpgradePrepared(payload) => {
                info!(
                    session_id = %session_id,
                    outcome = ?payload.outcome(),
                    detail = %payload.detail_text(),
                    "runner answered the upgrade preparation"
                );
                let aborted = payload.outcome() == UpgradePrepareOutcome::Aborted;
                self.inner.upgrade_frames.note_prepared(session_id, payload);
                if aborted {
                    // A fence the runner announced is withdrawn: it stays the
                    // session's runner, under the epoch the fence granted.
                    if self.seed_version_transitions(session_id).await {
                        self.inner.version_transitions.on_prepare_aborted(session_id).await;
                    }
                }
            }
            TaskManagerMessage::RegisterSession(_) => {
                // Two RegisterSessions in a row is illegal; the aggregator
                // routes per-connection, not per-message. Log and drop.
                warn!(
                    session_id = %session_id,
                    "Discarding duplicate RegisterSession frame; one connection serves one session"
                );
            }
            TaskManagerMessage::RegisterRunner(_) => {
                warn!(
                    session_id = %session_id,
                    "Discarding duplicate RegisterRunner frame; one connection serves one session"
                );
            }
            TaskManagerMessage::RegisterRecorderControl(_) => {
                warn!(
                    session_id = %session_id,
                    "Discarding duplicate RegisterRecorderControl frame; one connection serves one session"
                );
            }
            TaskManagerMessage::RecorderControlVerdict(_) => {
                debug!(
                    session_id = %session_id,
                    "Discarding RecorderControlVerdict; it only travels to the recorder"
                );
            }
            TaskManagerMessage::EventsAcknowledged(_) => {
                debug!(
                    session_id = %session_id,
                    "Discarding EventsAcknowledged; it only travels to the producer"
                );
            }
        }
        delivery
    }

    /// Write the records the daemon decided on ([`crate::version_transitions`]).
    fn write_events(&self, session_id: &str, events: &[SessionEvent]) {
        for event in events {
            self.write_event(session_id, event);
        }
    }

    /// Read a session's open-fence state from its recording when this daemon
    /// holds none: a daemon that restarted between a fence and the resume.
    ///
    /// Answers whether the daemon now knows the state. A recording that cannot
    /// be read (retried a few times) leaves it unknown and the caller decides
    /// nothing: reading it as "never fenced" would fence again and advance the
    /// epoch a second time for one transition.
    async fn seed_version_transitions(&self, session_id: &str) -> bool {
        const ATTEMPTS: usize = 3;
        let transitions = &self.inner.version_transitions;
        if transitions.knows_phase(session_id) {
            return true;
        }
        let path = events_ahr_path(&self.inner.recordings_dir, session_id);
        for attempt in 1..=ATTEMPTS {
            let reading = path.clone();
            let read = tokio::task::spawn_blocking(move || {
                if reading.exists() {
                    ah_rest_server::ahr_events::reconstruct_session_events(&reading)
                } else {
                    Ok(Vec::new())
                }
            })
            .await;
            match read {
                Ok(Ok(recorded)) => {
                    transitions.seed(session_id, &recorded);
                    return true;
                }
                Ok(Err(error)) => {
                    warn!(session_id = %session_id, attempt, %error, "could not read the recording for the session's upgrade state");
                }
                Err(error) => {
                    warn!(session_id = %session_id, attempt, %error, "the recording read for the session's upgrade state failed");
                }
            }
            if attempt < ATTEMPTS {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
        false
    }

    /// [`Self::write_event`], then what the daemon decides on a runner's
    /// `session.upgrade.*` observation (the adoption's profile change, a
    /// rollback's epoch). The phase is read from the recording before the
    /// event is written into it, so the event does not close the fence it is
    /// about.
    /// [`Self::write_event`] for an event a producer sent, with its
    /// checkpoint and upgrade handling. The write runs on the blocking pool,
    /// so a session whose `events.ahr.lock` is held (a rebuild, an upload)
    /// never parks an async worker, and with it every other connection that
    /// worker serves. Returns whether the event is accounted for: written, or
    /// a checkpoint repetition held to be written with the next one.
    async fn write_event_observed(&self, session_id: &str, event: &SessionEvent) -> bool {
        if self.hold_repeated_checkpoint(session_id, event) {
            return true;
        }
        let upgrade = match event {
            SessionEvent::SessionActivityObservation(observation)
                if observation.name.starts_with(b"session.upgrade.") =>
            {
                Some(observation)
            }
            _ => None,
        };
        let known = match upgrade {
            Some(_) => self.seed_version_transitions(session_id).await,
            None => false,
        };
        let written = self.write_event_off_worker(session_id, event).await;
        if let Some(observation) = upgrade.filter(|_| known) {
            let records = self
                .inner
                .version_transitions
                .on_observation(session_id, &observation.name, &observation.payload)
                .await;
            self.write_events(session_id, &records);
        }
        written
    }

    /// [`Self::write_event`] on the blocking pool. A runtime that has no
    /// blocking pool to offer (a failed join) reports the event unwritten.
    async fn write_event_off_worker(&self, session_id: &str, event: &SessionEvent) -> bool {
        let this = self.clone();
        let session = session_id.to_string();
        let event = event.clone();
        match tokio::task::spawn_blocking(move || this.write_event(&session, &event)).await {
            Ok(written) => written,
            Err(error) => {
                warn!(session_id = %session_id, %error, "the event write did not complete");
                false
            }
        }
    }

    /// Whether `event` is a repetition of `session_id`'s recorded checkpoint
    /// report, which is then held in memory instead of written (R1: before,
    /// every runner's 15 s heartbeat was an append and a durable commit). The
    /// time of every report, repeated or not, is noted in the checkpoint
    /// liveness. A report whose payload differs is recorded, and so is the
    /// first one this aggregator sees for a session: it cannot tell a
    /// repetition of what a previous daemon recorded from a change without
    /// reading the recording.
    fn hold_repeated_checkpoint(&self, session_id: &str, event: &SessionEvent) -> bool {
        let SessionEvent::SessionActivityObservation(observation) = event else {
            return false;
        };
        if observation.name.as_slice() != ah_agent_activity::CHECKPOINT_EVENT.as_bytes() {
            return false;
        }
        self.checkpoint_liveness.note(session_id, observation.timestamp);
        let mut held = self.lock_checkpoints();
        match held.get_mut(session_id) {
            Some(checkpoint) if checkpoint.recorded_payload == observation.payload => {
                checkpoint.unrecorded_at = Some(
                    checkpoint
                        .unrecorded_at
                        .map_or(observation.timestamp, |at| at.max(observation.timestamp)),
                );
                true
            }
            _ => {
                held.insert(
                    session_id.to_string(),
                    HeldCheckpoint {
                        recorded_payload: observation.payload.clone(),
                        unrecorded_at: None,
                    },
                );
                false
            }
        }
    }

    /// Record `session_id`'s latest checkpoint repetition held in memory, if
    /// one is: at its recorder's disconnect and at the daemon's shutdown.
    fn record_held_checkpoint(&self, session_id: &str) {
        let repetition = {
            let mut held = self.lock_checkpoints();
            held.get_mut(session_id).and_then(|checkpoint| {
                checkpoint
                    .unrecorded_at
                    .take()
                    .map(|at| (checkpoint.recorded_payload.clone(), at))
            })
        };
        if let Some((payload, at)) = repetition {
            let event = SessionEvent::SessionActivityObservation(
                ah_rest_api_contract::SessionActivityObservationEvent {
                    name: ah_agent_activity::CHECKPOINT_EVENT.as_bytes().to_vec(),
                    payload,
                    timestamp: at,
                },
            );
            self.write_event(session_id, &event);
        }
    }

    fn lock_checkpoints(&self) -> std::sync::MutexGuard<'_, HashMap<String, HeldCheckpoint>> {
        self.inner.checkpoints.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Append `event` to the session's `events.ahr` and tell the session's
    /// observers. Returns whether the event was appended and flushed to the
    /// file: only such an event may be acknowledged to its producer
    /// (`specs/Auto-Daemonization.md` § "Delivery acknowledgements").
    ///
    /// Blocking: the append takes the session's `events.ahr.lock`, which a
    /// rebuild or an upload route may hold. The producer path calls it on
    /// the blocking pool ([`Self::write_event_observed`]).
    fn write_event(&self, session_id: &str, event: &SessionEvent) -> bool {
        if let SessionEvent::Status(status) = event {
            self.record_session_status(session_id, status.status.clone());
        }
        if let Some(tray) = self.inner.tray_metrics.as_ref() {
            tray.record_event(session_id, event);
        }
        self.ensure_session_event_count_entry(session_id);
        // The index comes from the session's recording, under its events
        // lock: the REST store's delivery records share the file and take
        // indexes in it too.
        match self.inner.registry.append_event(session_id, event) {
            Ok(_) => {
                let acknowledged_seq = self.increment_session_event_count(session_id);
                if let Some(upstream) = self.direct_upstream.as_ref() {
                    upstream.events_written(session_id);
                }
                // The REST server's trackers learn of the event as they learn
                // of a REST session's (each observer only queues it).
                for observer in &self.session_observers {
                    observer.observe(session_id, event);
                }
                self.mark_recordings_index(session_id, acknowledged_seq);
                true
            }
            Err(err) => {
                warn!(
                    session_id = %session_id,
                    error = %err,
                    "RecordingAggregator: AHR write failed"
                );
                false
            }
        }
    }

    /// M10 — encode and enqueue a producer-acknowledged seq + event for
    /// upstream upload. No-op when no uploader is configured. The seq is
    /// the producer-assigned monotonic value carried by `SessionEventSeq`.
    ///
    /// FIFO invariant: this is called synchronously from the per-connection
    /// dispatch task, and `uploader.enqueue` is itself synchronous and
    /// non-blocking. The producer-call order is therefore the order
    /// frames sit in the per-session pending queue when the next batch
    /// flush runs — even on a multi-threaded runtime.
    fn enqueue_upstream(&self, session_id: &str, seq: u64, event: &SessionEvent) {
        let Some(uploader) = self.inner.uploader.as_ref() else {
            return;
        };
        let payload = serde_json::to_vec(event).unwrap_or_else(|_| b"{}".to_vec());
        let record = Record::AgentEvent(RecAgentEvent::new(
            now_ns(),
            seq as u32,
            EVENT_TAG_AGENT_MESSAGE,
            payload,
        ));
        let frame = match EncodedFrame::from_record(seq, &record) {
            Ok(f) => f,
            Err(err) => {
                warn!(session_id, ?err, "uploader: failed to encode AHR record");
                return;
            }
        };
        uploader.enqueue(session_id, frame);
    }

    /// Borrow the uploader if one is configured.
    pub fn uploader(&self) -> Option<AhrUploader> {
        self.inner.uploader.clone()
    }
}

/// How long a write of an acknowledgement may take before the producer is
/// taken to have stopped reading; its connection's acknowledgements then end
/// (its frames are still read and written).
const ACKNOWLEDGEMENT_WRITE_TIMEOUT: Duration = Duration::from_secs(10);

/// The acknowledgements of one producer connection
/// (`specs/Auto-Daemonization.md` § "Delivery acknowledgements").
///
/// Nothing is sent until the producer asks ([`Self::start`]): a producer that
/// predates acknowledgements never reads its connection. Once asked, a task
/// of its own writes [`TaskManagerMessage::EventsAcknowledged`] with the
/// highest number written so far, first at once (the cursor the producer may
/// resume from) and then whenever it rises, coalesced: one message stands for
/// every number below it, however fast the producer sends.
struct DeliveryAcks {
    writer: Option<tokio::io::WriteHalf<BoxedIpcStream>>,
    sender: Option<tokio::sync::watch::Sender<u64>>,
    task: Option<tokio::task::JoinHandle<()>>,
    last_written: u64,
}

impl DeliveryAcks {
    fn new(writer: tokio::io::WriteHalf<BoxedIpcStream>) -> Self {
        Self {
            writer: Some(writer),
            sender: None,
            task: None,
            last_written: 0,
        }
    }

    fn started(&self) -> bool {
        self.sender.is_some()
    }

    /// The highest number acknowledged or due to be.
    fn last_written(&self) -> u64 {
        self.last_written
    }

    /// Begin acknowledging, from the session's cursor: every number at or
    /// below it is written (an earlier connection's frames, or the
    /// producer's own claim, which in acknowledged mode is its last
    /// acknowledgement). A second request is ignored.
    fn start(&mut self, aggregator: &RecordingAggregator, session_id: &str) {
        let Some(mut writer) = self.writer.take() else {
            return;
        };
        self.last_written = aggregator.session_cursor(session_id);
        let (sender, mut receiver) = tokio::sync::watch::channel(self.last_written);
        let inner = Arc::clone(&aggregator.inner);
        let session = session_id.to_string();
        self.task = Some(tokio::spawn(async move {
            loop {
                let last_written_seq = *receiver.borrow_and_update();
                if !inner.acknowledgements_withheld.load(Ordering::SeqCst) {
                    let frame = TaskManagerMessage::EventsAcknowledged(EventsAcknowledgedPayload {
                        last_written_seq,
                    });
                    match tokio::time::timeout(
                        ACKNOWLEDGEMENT_WRITE_TIMEOUT,
                        frame.write_to(&mut writer),
                    )
                    .await
                    {
                        Ok(Ok(())) => {}
                        Ok(Err(error)) => {
                            debug!(session_id = %session, %error, "writing an acknowledgement failed");
                            return;
                        }
                        Err(_) => {
                            warn!(
                                session_id = %session,
                                "the producer stopped reading its acknowledgements; no more are sent"
                            );
                            return;
                        }
                    }
                }
                if receiver.changed().await.is_err() {
                    return;
                }
            }
        }));
        self.sender = Some(sender);
    }

    /// `seq` and every number below it are written.
    fn written(&mut self, seq: u64) {
        if seq <= self.last_written {
            return;
        }
        self.last_written = seq;
        if let Some(sender) = &self.sender {
            sender.send_replace(seq);
        }
    }

    /// The connection ended: no more acknowledgements.
    fn stop(&mut self) {
        self.sender = None;
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

/// What [`RecordingAggregator::dispatch`] did with a numbered event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Delivery {
    /// Every event the frame carried is in the session's `events.ahr` (or
    /// was passed over for good: a carrier fold, an undecodable body).
    Written(u64),
    /// A write failed: the number must not be acknowledged.
    NotWritten(u64),
}

/// Whether a connection registering on `task_manager_sock` reconnects to a
/// session this daemon already knows ([`RecordingAggregator::reconnect_of`]).
#[derive(Clone, Copy)]
struct Reconnect {
    /// A connection of the same kind registered for the session earlier in
    /// this daemon's lifetime.
    earlier_connection: bool,
    /// The session's recording was here when this daemon started: a previous
    /// daemon left it.
    previous_daemon: bool,
}

impl Reconnect {
    fn is_reconnect(self) -> bool {
        self.earlier_connection || self.previous_daemon
    }
}

/// Log, once per connection, that a session's recorder (`event_producer`,
/// `runner`) or its control link (`control_link`) registered: as
/// `recorder_reconnected` when it reconnects to a session this daemon already
/// knows, else as `local_session_registered` (`specs/Auto-Daemonization.md`
/// § AHR streaming upstream, "Logged events").
fn log_local_session_registered(session_id: &str, kind: &'static str, reconnect: Reconnect) {
    if reconnect.is_reconnect() {
        info!(
            event = "recorder_reconnected",
            session_id = %session_id,
            kind,
            reconnect = true,
            previous_daemon = reconnect.previous_daemon,
            "a session's recorder reconnected"
        );
    } else {
        info!(
            event = "local_session_registered",
            session_id = %session_id,
            kind,
            reconnect = false,
            previous_daemon = false,
            "a session's recorder registered"
        );
    }
}

/// How [`RecordingAggregator::adopt_reconnected_session`] decided about the
/// session of a recorder that registered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdoptionOutcome {
    /// Only a daemon's start had stopped it (its recording carries the
    /// `daemon_restart_stopped` mark): it runs again, in its recording and
    /// its row.
    Revived,
    /// This daemon had not decided about it, and its recording does not say
    /// it ended: the daemon now follows it as running.
    Adopted,
    /// This daemon already knew it as live.
    AlreadyLive,
    /// It ended (a terminal status, or a recording that cannot be read or is
    /// not a session's), and stays as it ended.
    Ended,
}

/// A change [`RecordingAggregator::update_session_row`] makes to a session's
/// row.
#[derive(Debug, Clone, Copy)]
enum SessionRowChange {
    /// The startup reconciliation, or the disconnect marker for a recorder
    /// that is gone for good, interrupted the session at `at_ms`.
    Interrupted { at_ms: u64 },
    /// Its recorder returned: running again, with no end.
    Revived,
}

/// What [`RecordingAggregator::admit_runner`] decided about a runner's
/// control link.
enum RunnerAdmission {
    /// Nothing to adopt: the runner is this daemon's own launch, the session
    /// is not supervised, or nothing could be found to validate against.
    Admitted,
    /// The runner survived a previous daemon and was validated and adopted;
    /// the controller is to own it again.
    // Only the Linux validation in `admit_runner` adopts or refuses a runner.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    Adopted(ah_rest_server::dependencies::AdoptedRunner),
    /// The runner is not the obligation's execution; its reports are not
    /// stored.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    Refused,
}

/// Lock `mutex`, taking over a poisoned lock as this module's other maps do:
/// each holds bookkeeping that stays consistent whichever writer panicked.
fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// The tenant whose row `session_id` is: the recorder names only its session.
/// `None` when there is no row or it cannot be read.
async fn session_tenant(pool: &AnyPool, session_id: &str) -> Option<ah_local_db::TenantContext> {
    match ah_local_db::SessionStore::tenant_id_for_session(pool, session_id).await {
        Ok(Some(org_id)) => match ah_local_db::TenantId::new(org_id) {
            Ok(org_id) => Some(ah_local_db::TenantContext::new(org_id)),
            Err(error) => {
                warn!(%session_id, %error, "Session row names an invalid tenant");
                None
            }
        },
        Ok(None) => None,
        Err(error) => {
            warn!(%session_id, %error, "Could not resolve the session's tenant");
            None
        }
    }
}

/// Close `window` for each of `sessions` once its recorded recorder process
/// exits ([`RecordingAggregator::with_reconnect_window`]). Ends once none of
/// them is awaited, whether because its recorder registered (which closes the
/// window) or exited.
async fn watch_awaited_recorders(
    window: ReconnectWindow,
    recordings_dir: PathBuf,
    mut sessions: Vec<String>,
) {
    loop {
        sessions.retain(|session_id| {
            if !window.awaits(session_id) {
                return false;
            }
            if crate::session_adoption::recorded_recorder_alive(&recordings_dir, session_id) {
                return true;
            }
            window.close(session_id);
            false
        });
        if sessions.is_empty() {
            return;
        }
        tokio::time::sleep(LIVE_RECORDER_POLL_INTERVAL).await;
    }
}

/// [`RecordedLifecycle::read`] on the blocking pool: it decodes the
/// recording, which on a long session takes long enough to hold an async
/// worker. `None`: unreadable.
async fn read_lifecycle_off_worker(events_path: std::path::PathBuf) -> Option<RecordedLifecycle> {
    tokio::task::spawn_blocking(move || RecordedLifecycle::read(&events_path).ok())
        .await
        .ok()
        .flatten()
}

/// [`LatestLifecycle::read_from_end`] within the start's budget, on the
/// blocking pool. `None`: unreadable; `Some(None)`: undecided.
async fn read_latest_from_end_off_worker(
    events_path: std::path::PathBuf,
) -> Option<Option<LatestLifecycle>> {
    tokio::task::spawn_blocking(move || {
        LatestLifecycle::read_from_end(&events_path, crate::session_adoption::START_READ_BUDGET)
            .ok()
    })
    .await
    .ok()
    .flatten()
}

/// A recording's [`LatestLifecycle`]: from its end where that settles it,
/// latest status included, else from the whole recording. `None`: unreadable.
async fn read_latest_lifecycle_off_worker(
    events_path: std::path::PathBuf,
) -> Option<LatestLifecycle> {
    match read_latest_from_end_off_worker(events_path.clone()).await {
        Some(Some(latest)) if latest.status_known() => Some(latest),
        _ => read_lifecycle_off_worker(events_path).await.map(|lifecycle| lifecycle.latest()),
    }
}

/// [`RecordingAggregatorInner::deferred_startup_rows`]: waiting for the
/// start-up pass, or claimed by it.
#[derive(Debug)]
enum DeferredStartupRows {
    Waiting(BTreeSet<String>),
    Claimed,
}

impl Default for DeferredStartupRows {
    fn default() -> Self {
        Self::Waiting(BTreeSet::new())
    }
}

/// The session recordings in `recordings_dir` now: the sessions a daemon's
/// startup reconciliation may judge as left over by a previous run. A daemon
/// takes this stock before it serves anything (its REST API, its sockets) and
/// hands it to its aggregator
/// ([`RecordingAggregator::with_startup_reconciliation_candidates`]), so a
/// session launched while it starts is not one of them.
pub fn capture_startup_reconciliation_candidates(
    recordings_dir: &std::path::Path,
) -> BTreeSet<String> {
    let Ok(entries) = std::fs::read_dir(recordings_dir) else {
        return BTreeSet::new();
    };

    entries
        .flatten()
        .filter_map(|entry| {
            if !entry.file_type().ok()?.is_dir() {
                return None;
            }
            let session_id = entry.file_name();
            let session_id = session_id.to_str()?;
            if !is_regular_recording_candidate(recordings_dir, session_id) {
                return None;
            }
            Some(session_id.to_string())
        })
        .collect()
}

fn is_regular_recording_candidate(recordings_dir: &std::path::Path, session_id: &str) -> bool {
    if !ah_rest_server::ahr_events::is_safe_session_id_component(session_id) {
        return false;
    }

    let session_dir = recordings_dir.join(session_id);
    let Ok(session_metadata) = std::fs::symlink_metadata(&session_dir) else {
        return false;
    };
    if !session_metadata.is_dir() {
        return false;
    }

    std::fs::symlink_metadata(events_ahr_path(recordings_dir, session_id))
        .is_ok_and(|metadata| metadata.is_file())
}

fn is_terminal_status(status: &SessionStatus) -> bool {
    status.is_terminal()
}

/// The status the disconnected-recorder marker writes for a session whose
/// recorder left (its event producer or its control link, by a clean close
/// or a read error) without a final status and did not come back within the
/// grace: its execution was lost and
/// nobody decided it stops, so it is `interrupted`, not `stopped`
/// (`specs/Session-Activity-States.md` § A stop or a lost execution does not
/// end a session, NI-OD5).
const DISCONNECTED_RECORDER_STATUS: SessionStatus = SessionStatus::Interrupted;

/// The exit status a recorder reports when its child ended without one: the
/// PTY closed before an exit was observed (`ah-tui` `record.rs`).
const EXIT_STATUS_UNKNOWN: u32 = u32::MAX;

/// The exit status a recorder reported, or `None` when it reported none
/// ([`EXIT_STATUS_UNKNOWN`]) or one no exit status can be.
fn reported_exit_code(code: u32) -> Option<i32> {
    if code == EXIT_STATUS_UNKNOWN {
        return None;
    }
    i32::try_from(code).ok()
}

/// Why a session failed, given the exit status its recorder reported for the
/// agent (`TaskManagerMessage::ExitStatus`), or `None` for a successful exit.
///
/// The text is `agent exited with status N`. A status of `128 + N` where `N`
/// is one of the standard signals that end a process on this host is the
/// shell's report of a process ended by that signal, and the signal is named:
/// `agent exited with status 143 (SIGTERM)`.
/// That reading is a convention, not proof: an agent can also choose to exit
/// with such a status, which is why the number is always kept.
/// `specs/REST-Service/API.md` § "List Sessions" (`failure_reason`).
pub fn agent_exit_failure_reason(code: u32) -> Option<String> {
    match code {
        0 => None,
        EXIT_STATUS_UNKNOWN => Some("agent ended without reporting an exit status".to_string()),
        _ => Some(match code.checked_sub(128).and_then(signal_name) {
            Some(signal) => format!("agent exited with status {code} ({signal})"),
            None => format!("agent exited with status {code}"),
        }),
    }
}

/// The name of signal `number` on this host. Signal numbers differ between
/// Unix systems (`SIGUSR1` is 10 on Linux and 30 on macOS), so the table is
/// built from `libc`'s constants rather than from fixed numbers.
#[cfg(unix)]
fn signal_name(number: u32) -> Option<&'static str> {
    const SIGNALS: &[(libc::c_int, &str)] = &[
        (libc::SIGHUP, "SIGHUP"),
        (libc::SIGINT, "SIGINT"),
        (libc::SIGQUIT, "SIGQUIT"),
        (libc::SIGILL, "SIGILL"),
        (libc::SIGTRAP, "SIGTRAP"),
        (libc::SIGABRT, "SIGABRT"),
        (libc::SIGBUS, "SIGBUS"),
        (libc::SIGFPE, "SIGFPE"),
        (libc::SIGKILL, "SIGKILL"),
        (libc::SIGUSR1, "SIGUSR1"),
        (libc::SIGSEGV, "SIGSEGV"),
        (libc::SIGUSR2, "SIGUSR2"),
        (libc::SIGPIPE, "SIGPIPE"),
        (libc::SIGALRM, "SIGALRM"),
        (libc::SIGVTALRM, "SIGVTALRM"),
        (libc::SIGPROF, "SIGPROF"),
        (libc::SIGTERM, "SIGTERM"),
        (libc::SIGXCPU, "SIGXCPU"),
        (libc::SIGXFSZ, "SIGXFSZ"),
        (libc::SIGSYS, "SIGSYS"),
    ];
    let number = libc::c_int::try_from(number).ok()?;
    SIGNALS.iter().find(|(signal, _)| *signal == number).map(|(_, name)| *name)
}

/// Windows reports no signals through an exit status.
#[cfg(not(unix))]
fn signal_name(_number: u32) -> Option<&'static str> {
    None
}

fn variant_name(msg: &TaskManagerMessage) -> &'static str {
    match msg {
        TaskManagerMessage::SessionEvent(_) => "SessionEvent",
        TaskManagerMessage::SessionEventSeq(_) => "SessionEventSeq",
        TaskManagerMessage::InjectInput(_) => "InjectInput",
        TaskManagerMessage::PtyData(_) => "PtyData",
        TaskManagerMessage::PtyResize(_) => "PtyResize",
        TaskManagerMessage::CommandChunk(_) => "CommandChunk",
        TaskManagerMessage::PtyExit(_) => "PtyExit",
        TaskManagerMessage::Signal(_) => "Signal",
        TaskManagerMessage::ExitStatus(_) => "ExitStatus",
        TaskManagerMessage::SessionFileEvent(_) => "SessionFileEvent",
        TaskManagerMessage::RegisterSession(_) => "RegisterSession",
        TaskManagerMessage::RegisterRunner(_) => "RegisterRunner",
        TaskManagerMessage::SendPrompt(_) => "SendPrompt",
        TaskManagerMessage::PassthroughPing(_) => "PassthroughPing",
        TaskManagerMessage::PassthroughPong(_) => "PassthroughPong",
        TaskManagerMessage::DeliverQuestionAnswer(_) => "DeliverQuestionAnswer",
        TaskManagerMessage::DeliverManagerQuestionAnswer(_) => "DeliverManagerQuestionAnswer",
        TaskManagerMessage::BacklogFloor(_) => "BacklogFloor",
        TaskManagerMessage::RegisterPromptSubscriber(_) => "RegisterPromptSubscriber",
        TaskManagerMessage::RegisterRecorderControl(_) => "RegisterRecorderControl",
        TaskManagerMessage::RecorderControlVerdict(_) => "RecorderControlVerdict",
        TaskManagerMessage::SendPromptOperation(_) => "SendPromptOperation",
        TaskManagerMessage::PromptDeliveryAck(_) => "PromptDeliveryAck",
        TaskManagerMessage::PromptSubscriberReady(_) => "PromptSubscriberReady",
        TaskManagerMessage::TerminalStatusPublished(_) => "TerminalStatusPublished",
        TaskManagerMessage::ProducerDrained(_) => "ProducerDrained",
        TaskManagerMessage::ScreenBacklogRequest(_) => "ScreenBacklogRequest",
        TaskManagerMessage::PrepareUpgrade(_) => "PrepareUpgrade",
        TaskManagerMessage::RunnerReplacing(_) => "RunnerReplacing",
        TaskManagerMessage::UpgradePrepared(_) => "UpgradePrepared",
        TaskManagerMessage::RunnerReplacingAborted(_) => "RunnerReplacingAborted",
        TaskManagerMessage::PtyExitSignal(_) => "PtyExitSignal",
        TaskManagerMessage::SessionControlAckRequest(_) => "SessionControlAckRequest",
        TaskManagerMessage::SessionControlAck(_) => "SessionControlAck",
        TaskManagerMessage::RegisterNativeWatchSubscriber(_) => "RegisterNativeWatchSubscriber",
        TaskManagerMessage::NativeWatchVerdict(_) => "NativeWatchVerdict",
        TaskManagerMessage::NativeFilesChanged(_) => "NativeFilesChanged",
        TaskManagerMessage::EventsAcknowledged(_) => "EventsAcknowledged",
        TaskManagerMessage::InterruptTurn(_) => "InterruptTurn",
        TaskManagerMessage::RegisterTurnControl(_) => "RegisterTurnControl",
        TaskManagerMessage::GateDecision(_) => "GateDecision",
    }
}

/// Which kind of `task_manager_sock` connection a frame arrived on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FrameSource {
    /// `RegisterSession` / `RegisterRunner`: appends events; proves nothing.
    EventProducer,
    /// An authorised `RegisterRecorderControl` connection.
    RecorderControl,
}

/// How long one frame to a recorder may take to write before the recorder is
/// considered to have stopped reading its control connection.
const RECORDER_CONTROL_WRITE_TIMEOUT: Duration = Duration::from_secs(10);

/// Tell a recorder its registration was refused. Best effort: the connection
/// is closed right after either way.
use ah_rest_server::executor::refuse_recorder_control;

fn is_eof(err: &std::io::Error) -> bool {
    matches!(
        err.kind(),
        std::io::ErrorKind::UnexpectedEof | std::io::ErrorKind::ConnectionAborted
    )
}

/// A recorder that claims more events than its recording holds: the frames
/// the previous daemon had not read when it went away are lost, and the
/// producer will not resend them. Warned once, with what tells the cause
/// apart: the producer's build and whether it delivers with acknowledgements
/// (a producer without them counts a frame as delivered once it is flushed
/// to the socket, so a daemon that dies with unread frames loses them).
struct ClaimGap {
    session_id: String,
    claimed_last_seq: u64,
    on_disk_max: u64,
    /// `runner` (`RegisterRunner`) or `session` (the older `RegisterSession`).
    registration: &'static str,
    /// The `RegisterRunner` payload's; none for `RegisterSession`.
    runner_protocol_version: Option<u16>,
    /// [`producer_exe_of`].
    producer_exe: String,
}

impl ClaimGap {
    /// `acked_delivery`: `true` when the connection's first frame after the
    /// registration asked for acknowledgements, `false` when it was anything
    /// else, `unknown` when none came (the connection ended, or the bound
    /// passed).
    fn warn(self, acked_delivery: &'static str) {
        let runner_protocol_version = self
            .runner_protocol_version
            .map_or_else(|| "none".to_string(), |version| version.to_string());
        warn!(
            session_id = %self.session_id,
            claimed_last_seq = self.claimed_last_seq,
            on_disk_max = self.on_disk_max,
            registration = self.registration,
            runner_protocol_version = %runner_protocol_version,
            acked_delivery,
            producer_exe = %self.producer_exe,
            "recorder claims more events than the recording holds; resuming after its claim"
        );
    }
}

/// How long a registered connection's first frame is waited for before its
/// claim gap is warned with `acked_delivery=unknown`.
const CLAIM_GAP_ACK_BOUND: Duration = Duration::from_secs(5);

/// [`CLAIM_GAP_ACK_BOUND`], which a test sets shorter.
#[cfg(test)]
static CLAIM_GAP_ACK_BOUND_MS: AtomicU64 = AtomicU64::new(CLAIM_GAP_ACK_BOUND.as_secs() * 1_000);

fn claim_gap_ack_bound() -> Duration {
    #[cfg(test)]
    {
        Duration::from_millis(CLAIM_GAP_ACK_BOUND_MS.load(Ordering::Relaxed))
    }
    #[cfg(not(test))]
    {
        CLAIM_GAP_ACK_BOUND
    }
}

/// Take the pending claim gap, if no one has warned of it yet.
fn take_claim_gap(pending: &Mutex<Option<ClaimGap>>) -> Option<ClaimGap> {
    pending.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).take()
}

/// Warn of a pending claim gap with `acked_delivery=unknown` once
/// [`claim_gap_ack_bound`] passes without a frame, so a producer that
/// registers and stays silent is still reported. A timer of its own, not a
/// timeout on the read: a read cut off mid-frame would lose the frame's
/// first bytes. `None` when there is no gap.
fn arm_claim_gap_bound(
    pending: &Arc<Mutex<Option<ClaimGap>>>,
) -> Option<tokio::task::JoinHandle<()>> {
    if pending.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).is_none() {
        return None;
    }
    let pending = Arc::clone(pending);
    Some(tokio::spawn(async move {
        tokio::time::sleep(claim_gap_ack_bound()).await;
        if let Some(gap) = take_claim_gap(&pending) {
            gap.warn("unknown");
        }
    }))
}

/// How many times [`producer_exe_of`] read a process's executable (tests).
#[cfg(test)]
static PRODUCER_EXE_READS: AtomicU64 = AtomicU64::new(0);

/// The producer's executable as a claim-gap warning names it: its Nix store
/// path (`/nix/store/<hash>-<name>/bin/<program>`), which names its build;
/// `other` for any other path, which is never logged (it may name a home
/// directory); `unknown` when the kernel named no process or its link cannot
/// be read (another user's process, a host without `/proc`). Read only for a
/// warned gap.
fn producer_exe_of(pid: Option<i32>) -> String {
    #[cfg(test)]
    PRODUCER_EXE_READS.fetch_add(1, Ordering::Relaxed);
    let Some(pid) = pid else {
        return "unknown".to_string();
    };
    match std::fs::read_link(format!("/proc/{pid}/exe")) {
        Ok(path) => store_exe_path(&path).unwrap_or_else(|| "other".to_string()),
        Err(_) => "unknown".to_string(),
    }
}

/// `path` when it is a program of a Nix store entry
/// (`/nix/store/<entry>/bin/<program>`, the kernel's ` (deleted)` mark
/// dropped), else `None`.
fn store_exe_path(path: &std::path::Path) -> Option<String> {
    let text = path.to_str()?;
    let text = text.strip_suffix(" (deleted)").unwrap_or(text);
    let mut parts = text.strip_prefix("/nix/store/")?.split('/');
    let (Some(entry), Some("bin"), Some(program), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return None;
    };
    let plain = |part: &str| !part.is_empty() && part != "." && part != "..";
    (plain(entry) && plain(program)).then(|| text.to_string())
}

/// Default recordings root: honors `AH_RECORDINGS_DIR`, otherwise
/// `${data_dir}/agent-harbor/recordings/`.
pub fn default_recordings_dir() -> PathBuf {
    ah_core::session_report_file::session_recordings_root()
}

/// Default daemon-state SQLite path.  Honors `AH_DAEMON_DB_PATH`, then
/// `AH_HOME/daemon.sqlite`, then `${data_dir}/agent-harbor/daemon.sqlite`.
///
/// Returned as a plain path (no `sqlite:` prefix).  The REST server's
/// connection layer adds the URL scheme.
pub fn default_daemon_db_path() -> PathBuf {
    ah_local_db::Database::default_daemon_path().unwrap_or_else(|error| {
        tracing::warn!(%error, "failed to resolve daemon database path; using local fallback");
        PathBuf::from("daemon.sqlite")
    })
}

// ---------------------------------------------------------------------------
// M9 producer-side: DaemonSessionClient
// ---------------------------------------------------------------------------

/// Strategy for spawning the daemon when a connection attempt fails.
///
/// Production code uses [`SpawnPolicy::Production`] which fork+execs via
/// the M3 helper; tests pass an in-process closure through
/// [`DaemonSessionClient::open_for_tests`].
enum SpawnPolicy {
    Production {
        spawn_args: Vec<std::ffi::OsString>,
        spawn_env: Vec<(std::ffi::OsString, std::ffi::OsString)>,
    },
    InProc(Arc<dyn InProcSpawner + Send + Sync>),
    /// Tests only: connect straight to this task-manager socket on every
    /// (re)connect, with no daemon discovery, so a test can stand a daemon
    /// (or a scripted peer) of its own behind it and replace it at will.
    DirectForTests(PathBuf),
}

trait InProcSpawner {
    fn spawn(&self, opts: crate::client::EnsureDaemonOptions) -> Result<()>;
}

struct InProcClosure<F>(pub F);

impl<F> InProcSpawner for InProcClosure<F>
where
    F: Fn(
            crate::client::EnsureDaemonOptions,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send>>
        + Send
        + Sync
        + 'static,
{
    fn spawn(&self, opts: crate::client::EnsureDaemonOptions) -> Result<()> {
        let fut = (self.0)(opts);
        tokio::spawn(async move {
            if let Err(err) = fut.await {
                warn!(?err, "in-process daemon (DaemonSessionClient) exited");
            }
        });
        Ok(())
    }
}

/// Producer-side helper for streaming `SessionEvent`s to the daemon's
/// `task_manager_sock` with M9 reconnect-with-resume semantics.
///
/// On `send`, assigns a fresh sequence number, queues the event, and
/// attempts to flush the queue over the current connection. On write
/// failure (broken pipe, connection refused, daemon gone), the event
/// stays queued and the next `send` triggers a reconnect — calling
/// `ensure_daemon_running` again, sending a fresh `RegisterSession {
/// last_event_seq: confirmed_seq }`, and replaying the queue.
///
/// Confirmation model (`specs/Auto-Daemonization.md` § "Delivery
/// acknowledgements"): each connection asks the daemon for
/// acknowledgements right after registering. A daemon that serves them
/// answers at once and then acknowledges every number it has written to the
/// session's `events.ahr`; a written frame is kept (`unacked`) until its
/// acknowledgement and sent again after a reconnect, so a daemon that dies
/// with frames unwritten loses none of them. Nothing counts as delivered
/// without an acknowledgement: a daemon busy for seconds cannot be told from
/// one that predates acknowledgements and never answers, and taking a flushed
/// frame for a delivered one lost what a busy daemon read and never wrote.
/// Against a silent daemon the kept frames are given up only past
/// [`MAX_UNACKED_BYTES`], and counted.
pub struct DaemonSessionClient {
    session_id: String,
    pid_file_path: PathBuf,
    control_sock_path: PathBuf,
    spawn_policy: SpawnPolicy,
    next_seq: u64,
    /// The number the next registration claims: the last acknowledged event,
    /// or the last given up past [`MAX_UNACKED_BYTES`] when that is later.
    confirmed_seq: u64,
    /// Numbered but not yet written, oldest first, each kept as the bytes it
    /// is written as ([`encode_event_frames`]): encoded once, and smaller
    /// than the event it came from.
    pending: std::collections::VecDeque<(u64, Vec<u8>)>,
    /// The bytes `pending` holds.
    pending_bytes: usize,
    /// Written but not yet acknowledged, oldest first, as written. Sent
    /// again after a reconnect.
    unacked: std::collections::VecDeque<(u64, Vec<u8>)>,
    /// The bytes `unacked` holds. With `pending_bytes`, bounded by
    /// [`MAX_UNACKED_BYTES`].
    unacked_bytes: usize,
    /// Frames given up past that bound, over the client's life: events that
    /// may be missing from the recording.
    unacked_given_up: u64,
    /// Of those, the ones that had been written to a daemon that never
    /// acknowledged them (the rest were never written).
    given_up_written: u64,
    /// [`MAX_UNACKED_BYTES`], lowered by tests.
    unacked_limit: usize,
    stream: Option<ProducerConnection>,
    backoff_ms: u64,
    /// Earliest instant at which another daemon-discovery attempt is allowed.
    ///
    /// `backoff_ms` alone was only ever *slept* at the top of `reconnect`,
    /// which does not throttle anything when the expensive part is the attempt
    /// itself rather than the gap between attempts. Daemon discovery can spawn
    /// the daemon up to `MAX_SPAWN_ATTEMPTS` times before giving up, so an
    /// unreachable daemon cost a full spawn storm PER QUEUED EVENT: back when
    /// `ah daemon serve` could not run on Windows at all (`run_unified_server`
    /// was `#[cfg(unix)]`), one `ah agent record` of a trivial command spawned
    /// 19 doomed daemons and took 9.1 s for ~0.3 s of work — a cost paid by
    /// every cell of the agent version matrices. The daemon runs on Windows
    /// now, so that particular cause is gone, but the rate limit still bounds
    /// the cost of any other reason the daemon is unreachable.
    ///
    /// Recording the deadline instead of sleeping on it makes the backoff
    /// actually bound the attempt RATE: callers that come back inside the
    /// window get an immediate, cheap error rather than another storm, and are
    /// free to do something else with the time. Cleared on any successful
    /// connect, so a daemon that becomes reachable is used immediately.
    retry_not_before: Option<std::time::Instant>,
    overall_timeout: Duration,
    runner_protocol_version: u16,
}

impl DaemonSessionClient {
    /// Open a new client. Does NOT eagerly connect — the first `send`
    /// triggers daemon discovery + the opening `RegisterSession`.
    pub fn open(
        session_id: String,
        pid_file_path: PathBuf,
        control_sock_path: PathBuf,
        spawn_args: Vec<std::ffi::OsString>,
        spawn_env: Vec<(std::ffi::OsString, std::ffi::OsString)>,
    ) -> Self {
        Self {
            session_id,
            pid_file_path,
            control_sock_path,
            spawn_policy: SpawnPolicy::Production {
                spawn_args,
                spawn_env,
            },
            next_seq: 0,
            confirmed_seq: 0,
            pending: std::collections::VecDeque::new(),
            pending_bytes: 0,
            unacked: std::collections::VecDeque::new(),
            unacked_bytes: 0,
            unacked_given_up: 0,
            given_up_written: 0,
            unacked_limit: MAX_UNACKED_BYTES,
            stream: None,
            backoff_ms: 0,
            retry_not_before: None,
            // Generous: a cold daemon start under heavy host load is CPU/IO
            // starved and can take tens of seconds, and it may even lose an
            // init race and need a respawn (both handled inside
            // `ensure_daemon_running`). The previous 5s budget was the
            // documented cause of per-command recording failing to reach its
            // own healthy daemon under concurrent load.
            overall_timeout: crate::client::daemon_discovery_timeout(),
            runner_protocol_version: runner_protocol_version_from_env(),
        }
    }

    /// Test-only constructor that uses an in-process daemon entry instead
    /// of fork+exec. The closure mirrors the one accepted by
    /// [`crate::client::ensure_daemon_running_for_tests`].
    #[doc(hidden)]
    pub fn open_for_tests<F>(
        session_id: String,
        pid_file_path: PathBuf,
        control_sock_path: PathBuf,
        inproc_daemon: F,
    ) -> Self
    where
        F: Fn(
                crate::client::EnsureDaemonOptions,
            )
                -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send>>
            + Send
            + Sync
            + 'static,
    {
        let spawner: Arc<dyn InProcSpawner + Send + Sync> = Arc::new(InProcClosure(inproc_daemon));
        Self {
            session_id,
            pid_file_path,
            control_sock_path,
            spawn_policy: SpawnPolicy::InProc(spawner),
            next_seq: 0,
            confirmed_seq: 0,
            pending: std::collections::VecDeque::new(),
            pending_bytes: 0,
            unacked: std::collections::VecDeque::new(),
            unacked_bytes: 0,
            unacked_given_up: 0,
            given_up_written: 0,
            unacked_limit: MAX_UNACKED_BYTES,
            stream: None,
            backoff_ms: 0,
            retry_not_before: None,
            overall_timeout: Duration::from_secs(5),
            runner_protocol_version: runner_protocol_version_from_env(),
        }
    }

    /// Test-only constructor that connects straight to `task_manager_sock` on
    /// every (re)connect ([`SpawnPolicy::DirectForTests`]).
    #[doc(hidden)]
    pub fn connected_to_for_tests(session_id: String, task_manager_sock: PathBuf) -> Self {
        Self {
            session_id,
            pid_file_path: PathBuf::new(),
            control_sock_path: PathBuf::new(),
            spawn_policy: SpawnPolicy::DirectForTests(task_manager_sock),
            next_seq: 0,
            confirmed_seq: 0,
            pending: std::collections::VecDeque::new(),
            pending_bytes: 0,
            unacked: std::collections::VecDeque::new(),
            unacked_bytes: 0,
            unacked_given_up: 0,
            given_up_written: 0,
            unacked_limit: MAX_UNACKED_BYTES,
            stream: None,
            backoff_ms: 0,
            retry_not_before: None,
            overall_timeout: Duration::from_secs(5),
            runner_protocol_version: runner_protocol_version_from_env(),
        }
    }

    /// Start this client inside the backoff window of a daemon discovery that
    /// already failed in this process, after `failed_attempt_cost`.
    ///
    /// For a caller that ran the same discovery itself moments ago — a
    /// launcher starts the daemon before it registers a session row, and the
    /// recorder it then runs dials the same daemon. Without this, the client's
    /// first `send` repeats the whole failing discovery and the launch waits
    /// for it twice. The window is the one a failure of this client's own
    /// would open (see `bump_backoff`): later sends retry once it has passed,
    /// so a daemon that becomes reachable is still used, and `close` does not
    /// wait the window out.
    pub fn defer_discovery_after_failure(&mut self, failed_attempt_cost: Duration) {
        self.bump_backoff(failed_attempt_cost);
    }

    /// Highest seq we believe is durable on the daemon side. Survives
    /// reconnects.
    pub fn confirmed_seq(&self) -> u64 {
        self.confirmed_seq
    }

    /// The next sequence number, which the event being queued takes.
    fn next_sequence(&mut self) -> u64 {
        self.next_seq += 1;
        self.next_seq
    }

    /// The highest sequence number this client has assigned: the
    /// `last_emitted_frame_seq` a runner leaves in its final manifest
    /// (`specs/Live-Upgrades.md` § Stop and resume, step 5).
    pub fn last_assigned_seq(&self) -> u64 {
        self.next_seq
    }

    /// The session this client produces events for.
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// Continue the numbering of a runner this one replaces: the next event
    /// takes `last_emitted + 1`, and everything up to `last_emitted` counts as
    /// delivered. The daemon drops a sequence it has already seen, so a new
    /// runner that began again at 1 would have its events dropped.
    pub fn continue_from(&mut self, last_emitted: u64) {
        self.next_seq = self.next_seq.max(last_emitted);
        self.confirmed_seq = self.confirmed_seq.max(last_emitted);
    }

    /// Append an event. Assigns the next monotonic seq, queues it, and
    /// attempts to flush. Reconnects on transport failure.
    pub async fn send(&mut self, event: SessionEvent) -> Result<()> {
        self.enqueue(event);
        self.flush_pending().await
    }

    /// [`Self::send`] with the session's account handoff numbered before or
    /// after `event` when `event` is a refresh point and the handoff changed
    /// ([`crate::producer_account_handoff`]).
    pub async fn send_with_account_handoff(
        &mut self,
        account_handoff: &mut crate::producer_account_handoff::ProducerAccountHandoff,
        event: SessionEvent,
    ) -> Result<()> {
        let pending = account_handoff.refresh(&event).await;
        for (event, handoff) in
            crate::producer_account_handoff::PendingHandoff::in_order(pending, event)
        {
            self.enqueue(event);
            if let Some(handoff) = handoff {
                account_handoff.numbered(handoff);
            }
        }
        self.flush_pending().await
    }

    /// Queue `event` under the number `seq`, which the caller assigned (a
    /// forwarder that numbers events as it accepts them, ahead of the worker
    /// that sends them). The client's own counter moves up to it.
    pub fn enqueue_numbered(&mut self, seq: u64, event: SessionEvent) {
        self.next_seq = self.next_seq.max(seq);
        self.queue(seq, &event);
    }

    /// Number `event` and queue it for [`Self::flush_pending`], sending
    /// nothing. The number is assigned here, before any attempt to send, so a
    /// caller that must know which numbers are spent (a runner writing its
    /// final manifest's `last_emitted_frame_seq`, `specs/Live-Upgrades.md`
    /// § Stop and resume, step 5) can read [`Self::last_assigned_seq`] while
    /// the flush of an event is still stalled on a slow daemon. Returns the
    /// number.
    pub fn enqueue(&mut self, event: SessionEvent) -> u64 {
        let seq = self.next_sequence();
        self.queue(seq, &event);
        seq
    }

    /// Queue `event`, numbered `seq`, as the bytes it is written as, within
    /// the bound on what this client keeps ([`Self::give_up_past_bound`]).
    fn queue(&mut self, seq: u64, event: &SessionEvent) {
        let bytes = encode_event_frames(seq, event);
        self.pending_bytes += bytes.len();
        self.pending.push_back((seq, bytes));
        self.give_up_past_bound();
    }

    /// Drain `pending` over the current connection. Reconnects on
    /// transport failure. Bounded by `overall_timeout` per reconnect
    /// attempt, with exponential backoff between retries.
    pub async fn flush_pending(&mut self) -> Result<()> {
        // A connection the daemon closed (its acknowledgement reader saw the
        // end) is gone: frames it did not acknowledge are sent again on a new
        // one, even when nothing new is queued.
        if self.stream.as_ref().is_some_and(ProducerConnection::closed_by_daemon) {
            self.stream = None;
        }
        if self.pending.is_empty() && (self.unacked.is_empty() || self.stream.is_some()) {
            return Ok(());
        }
        if self.stream.is_none() {
            self.reconnect().await?;
        }
        // Best-effort drain: any write failure aborts the loop and the
        // remaining items stay in `pending`.
        while let Some((seq, bytes)) = self.pending.front() {
            let seq = *seq;
            let stream = match self.stream.as_mut() {
                Some(s) => s,
                None => return Ok(()),
            };
            if let Err(err) = stream.writer.write_all(bytes).await {
                warn!(
                    session_id = %self.session_id,
                    seq,
                    ?err,
                    "DaemonSessionClient: write failed; will reconnect on next send"
                );
                self.stream = None;
                return Ok(());
            }
            let Some((_, bytes)) = self.pending.pop_front() else {
                break;
            };
            self.pending_bytes -= bytes.len();
            // Take in the latest acknowledgement first, so the bound counts
            // only what is still unacknowledged. Whatever the daemon's mode,
            // the frame is kept until an acknowledgement covers it.
            let _ = self.delivery_mode();
            self.keep_unacknowledged(seq, bytes);
        }
        if let Some(stream) = self.stream.as_mut() {
            let _ = stream.writer.flush().await;
        }
        Ok(())
    }

    /// The model of the current connection, after taking in the daemon's
    /// latest acknowledgement: every frame it covers leaves `unacked`.
    fn delivery_mode(&mut self) -> DeliveryMode {
        let Some(connection) = self.stream.as_ref() else {
            return DeliveryMode::Probing;
        };
        if let Some(acknowledged) = *connection.acks.borrow() {
            while self.unacked.front().is_some_and(|(seq, _)| *seq <= acknowledged) {
                if let Some((_, bytes)) = self.unacked.pop_front() {
                    self.unacked_bytes -= bytes.len();
                }
            }
            self.confirmed_seq = self.confirmed_seq.max(acknowledged);
            return DeliveryMode::Acknowledged;
        }
        if std::time::Instant::now() < connection.probe_deadline {
            return DeliveryMode::Probing;
        }
        // The daemon has not answered the request: it predates
        // acknowledgements, or it is busy. The frames stay kept either way.
        DeliveryMode::Silent
    }

    /// Keep a written frame until its acknowledgement, within the bound on
    /// what this client keeps ([`Self::give_up_past_bound`]).
    fn keep_unacknowledged(&mut self, seq: u64, bytes: Vec<u8>) {
        self.unacked_bytes += bytes.len();
        self.unacked.push_back((seq, bytes));
        self.give_up_past_bound();
    }

    /// Give up the oldest frames this client keeps (written and not yet
    /// acknowledged, then not yet written) while together they hold more
    /// than [`MAX_UNACKED_BYTES`]: a daemon that stops writing, or cannot be
    /// reached at all, costs a bounded, reported loss, not this process's
    /// memory. Oldest first, so what is kept is always the newest run of
    /// numbers, with no gap inside it; the daemon accepts the jump over the
    /// given-up ones, as it drops only numbers at or below its cursor.
    fn give_up_past_bound(&mut self) {
        while self.unacked_bytes + self.pending_bytes > self.unacked_limit {
            let given_up = if let Some((seq, bytes)) = self.unacked.pop_front() {
                self.unacked_bytes -= bytes.len();
                self.given_up_written += 1;
                seq
            } else if let Some((seq, bytes)) = self.pending.pop_front() {
                self.pending_bytes -= bytes.len();
                seq
            } else {
                break;
            };
            // The next registration claims past it: it is not sent again.
            self.confirmed_seq = self.confirmed_seq.max(given_up);
            self.unacked_given_up += 1;
            if self.unacked_given_up.is_power_of_two() {
                warn!(
                    session_id = %self.session_id,
                    seq = given_up,
                    given_up = self.unacked_given_up,
                    given_up_written = self.given_up_written,
                    "the daemon has not acknowledged {MAX_UNACKED_BYTES} bytes of events; \
                     the oldest are given up and may be missing from the recording"
                );
            }
        }
    }

    /// Put the frames the last connection did not get acknowledged back at
    /// the head of `pending`, in order, to be sent after the next
    /// registration.
    fn requeue_unacknowledged(&mut self) {
        while let Some((seq, bytes)) = self.unacked.pop_back() {
            self.pending_bytes += bytes.len();
            self.pending.push_front((seq, bytes));
        }
        self.unacked_bytes = 0;
    }

    /// Discover or spawn the daemon, connect to its `task_manager_sock`,
    /// and send the opening `RegisterSession { last_event_seq:
    /// confirmed_seq }`. Returns Ok(()) when the stream is ready.
    async fn reconnect(&mut self) -> Result<()> {
        self.stream = None;
        self.requeue_unacknowledged();
        // Refuse rather than sleep while inside the backoff window. See
        // `retry_not_before`: the expensive part of a failed discovery is the
        // attempt, so the backoff has to gate attempts, not merely space them.
        if let Some(not_before) = self.retry_not_before {
            let now = std::time::Instant::now();
            if now < not_before {
                bail!(
                    "daemon unreachable; not retrying discovery for another {:?}",
                    not_before.saturating_duration_since(now)
                );
            }
        }

        // Timed so the backoff window can be scaled to what failing actually
        // costs — see `bump_backoff`.
        let attempt_started = std::time::Instant::now();

        let opts = crate::client::EnsureDaemonOptions {
            pid_file_path: self.pid_file_path.clone(),
            control_sock_path: self.control_sock_path.clone(),
            spawn_args: match &self.spawn_policy {
                SpawnPolicy::Production { spawn_args, .. } => spawn_args.clone(),
                SpawnPolicy::InProc(_) | SpawnPolicy::DirectForTests(_) => {
                    vec!["unused-by-tests".into()]
                }
            },
            spawn_env: match &self.spawn_policy {
                SpawnPolicy::Production { spawn_env, .. } => spawn_env.clone(),
                SpawnPolicy::InProc(_) | SpawnPolicy::DirectForTests(_) => Vec::new(),
            },
            expected_version: None,
            version_match: crate::client::PayloadVersionMatch::Exact,
            overall_timeout: self.overall_timeout,
            launchd_registration: None,
        };

        let result: Result<()> = match &self.spawn_policy {
            SpawnPolicy::Production { .. } => {
                crate::client::ensure_daemon_running(opts.clone()).await.map(drop)
            }
            SpawnPolicy::InProc(spawner) => {
                let spawner = Arc::clone(spawner);
                crate::client::ensure_daemon_running_for_tests(opts.clone(), move |o| {
                    let s = Arc::clone(&spawner);
                    Box::pin(async move {
                        // The InProc spawner returns immediately; the
                        // daemon runs as a tokio task.
                        s.spawn(o)
                    })
                })
                .await
                .map(drop)
            }
            // The test stands the daemon behind the socket itself.
            SpawnPolicy::DirectForTests(_) => Ok(()),
        };
        if let Err(err) = result {
            self.bump_backoff(attempt_started.elapsed());
            return Err(err);
        }

        // Read PID file to learn the task-manager sockets, with a bounded
        // poll for the in-process daemon to publish them.
        let deadline = std::time::Instant::now() + self.overall_timeout;
        let tm_socks = loop {
            if let SpawnPolicy::DirectForTests(socket) = &self.spawn_policy {
                break vec![socket.clone()];
            }
            if let Ok(pid) = crate::pidfile::read_pid_file(&self.pid_file_path) {
                let socks = pid.task_manager_socks();
                if socks.iter().any(|p| p.exists()) {
                    break socks;
                }
            }
            if std::time::Instant::now() >= deadline {
                self.bump_backoff(attempt_started.elapsed());
                bail!(
                    "daemon did not publish task_manager_sock within {:?}",
                    self.overall_timeout
                );
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        };

        let mut stream = match connect_daemon_task_manager_socket(&tm_socks).await {
            Ok(s) => s,
            Err(err) => {
                self.bump_backoff(attempt_started.elapsed());
                return Err(err);
            }
        };
        let frame = TaskManagerMessage::RegisterRunner(RegisterRunnerPayload {
            session_id: self.session_id.as_bytes().to_vec(),
            runner_protocol_version: self.runner_protocol_version,
            last_event_seq: self.confirmed_seq,
        });
        let mut bytes = frame.to_length_prefixed_bytes();
        // The request for acknowledgements, in the same write: a daemon that
        // predates it drops it unread.
        bytes.extend(
            TaskManagerMessage::SessionEventSeq(
                SessionEventSeqPayload::delivery_acknowledgements_request(),
            )
            .to_length_prefixed_bytes(),
        );
        if let Err(err) = stream.write_all(&bytes).await {
            self.bump_backoff(attempt_started.elapsed());
            return Err(err).context("sending RegisterSession handshake");
        }
        self.stream = Some(ProducerConnection::new(stream));
        self.reset_backoff();
        Ok(())
    }

    /// Record a failed connect attempt and set the window before the next one.
    ///
    /// `attempt_cost` is how long the attempt that just failed took. The window
    /// is never shorter than that, which is what keeps a *cheap* ladder from
    /// being useless against an *expensive* failure: daemon discovery can spend
    /// seconds spawning and re-spawning a daemon that cannot start, and a fixed
    /// 100 ms first step means the very next queued event pays that cost all
    /// over again. Backing off by at least the observed cost caps the overhead
    /// at roughly half of elapsed time no matter how expensive failing is,
    /// while leaving the fast-failure case on the original ladder.
    fn bump_backoff(&mut self, attempt_cost: Duration) {
        self.backoff_ms = match self.backoff_ms {
            0 => 100,
            100 => 200,
            200 => 500,
            500 => 1000,
            1000 => 2000,
            _ => 5000,
        };
        let window = Duration::from_millis(self.backoff_ms).max(attempt_cost);
        self.retry_not_before = Some(std::time::Instant::now() + window);
    }

    fn reset_backoff(&mut self) {
        self.backoff_ms = 0;
        self.retry_not_before = None;
    }

    /// Try to flush any queued events one final time. Drops the
    /// connection regardless of outcome.
    ///
    /// Bounded by [`CLOSE_FLUSH_TIMEOUT`], **not** by `overall_timeout`. See
    /// that constant for why the two budgets must differ. The bound is applied
    /// to each `flush_pending` call as well as to the loop, because
    /// `flush_pending` -> `reconnect` -> `ensure_daemon_running` can itself
    /// block for the whole daemon-discovery budget; checking the deadline only
    /// between iterations would let a single attempt overrun it by minutes.
    pub async fn close(mut self) -> Result<()> {
        let deadline = std::time::Instant::now() + CLOSE_FLUSH_TIMEOUT;
        let mut last_err: Option<anyhow::Error> = None;
        while !self.pending.is_empty() {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            if remaining.is_zero() {
                break;
            }
            // Cancelling a `flush_pending` mid-write is safe: it pops an event
            // off `pending` only after the write succeeded, and the daemon
            // de-duplicates by sequence number via `RegisterRunner`'s
            // `last_event_seq`. The worst case is one re-sent event.
            match tokio::time::timeout(remaining, self.flush_pending()).await {
                Ok(Ok(())) => {}
                Ok(Err(err)) => {
                    last_err = Some(err);
                }
                Err(_) => break,
            }
            if self.pending.is_empty() {
                continue;
            }
            // A live backoff window means discovery failed moments ago. Waiting
            // it out to try once more is not worth anything here: the `.ahr` is
            // already final on disk, the caller treats this flush as
            // best-effort, and the retry would re-run the same expensive
            // discovery that just failed. Stop instead of spending the close
            // budget on it. Transport-level failures (which leave
            // `retry_not_before` unset because the daemon was reachable) still
            // get the ordinary short retry below.
            if self.retry_not_before.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        // Wait, within the same budget, for the acknowledgement of what was
        // written, so a short-lived producer ends with its events in the
        // file. What stays unacknowledged was still written to the daemon.
        while !self.unacked.is_empty() {
            if self.delivery_mode() == DeliveryMode::Silent {
                // A daemon that has not answered since it registered this
                // connection (an old one, or a busy one) is not waited for:
                // the frames were written, and a busy daemon still reads
                // them after the close.
                warn!(
                    session_id = %self.session_id,
                    unacknowledged = self.unacked.len(),
                    "closing with events written to a daemon that never acknowledged them"
                );
                break;
            }
            if self.unacked.is_empty() {
                break;
            }
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            // The daemon closed the connection with frames unacknowledged:
            // send them again on a new one, within the same budget.
            if self.stream.as_ref().is_none_or(ProducerConnection::closed_by_daemon) {
                if remaining.is_zero()
                    || tokio::time::timeout(remaining, self.flush_pending()).await.is_err()
                {
                    break;
                }
                continue;
            }
            let Some(connection) = self.stream.as_mut() else {
                break;
            };
            if remaining.is_zero() {
                warn!(
                    session_id = %self.session_id,
                    unacknowledged = self.unacked.len(),
                    "closing with events the daemon has not acknowledged"
                );
                break;
            }
            let wait = remaining.min(ACKNOWLEDGEMENT_PROBE_WINDOW);
            if tokio::time::timeout(wait, connection.acks.changed())
                .await
                .is_ok_and(|r| r.is_err())
            {
                // The daemon closed the connection.
                break;
            }
        }
        if let Some(mut connection) = self.stream.take() {
            let _ = connection.writer.shutdown().await;
        }
        if self.unacked_given_up > 0 {
            warn!(
                session_id = %self.session_id,
                given_up = self.unacked_given_up,
                given_up_written = self.given_up_written,
                "events given up past the bound on unacknowledged events over this \
                 producer's life; they may be missing from the recording"
            );
        }
        if !self.pending.is_empty() {
            if let Some(err) = last_err {
                return Err(err).with_context(|| {
                    format!(
                        "failed to flush {} pending daemon session event(s) before close",
                        self.pending.len()
                    )
                });
            }
            bail!(
                "timed out flushing {} pending daemon session event(s) before close",
                self.pending.len()
            );
        }
        Ok(())
    }

    /// Test helper: the number of events still queued (pending flush).
    #[doc(hidden)]
    pub fn pending_len(&self) -> usize {
        self.pending.len()
    }

    /// Override the discovery budget without changing production defaults.
    #[doc(hidden)]
    pub fn set_overall_timeout_for_tests(&mut self, timeout: Duration) {
        self.overall_timeout = timeout;
    }

    /// Test helper: drop the underlying stream so the next send forces a
    /// reconnect. Mirrors the effect of the daemon dying.
    #[doc(hidden)]
    pub fn force_disconnect_for_tests(&mut self) {
        self.stream = None;
    }

    /// Test helper: the events written but not yet acknowledged.
    #[doc(hidden)]
    pub fn unacknowledged_len(&self) -> usize {
        self.unacked.len()
    }

    /// Test helper: the events given up past [`MAX_UNACKED_BYTES`].
    #[doc(hidden)]
    pub fn given_up_for_tests(&self) -> u64 {
        self.unacked_given_up
    }

    /// Test helper: lower [`MAX_UNACKED_BYTES`] for this client.
    #[doc(hidden)]
    pub fn set_unacked_limit_for_tests(&mut self, bytes: usize) {
        self.unacked_limit = bytes;
    }

    /// Test helper: take in the daemon's latest acknowledgement now.
    #[doc(hidden)]
    pub fn absorb_acknowledgements_for_tests(&mut self) {
        let _ = self.delivery_mode();
    }

    /// Test helper: whether the current connection has heard an
    /// acknowledgement (after taking in the latest).
    #[doc(hidden)]
    pub fn acknowledged_for_tests(&mut self) -> bool {
        self.delivery_mode() == DeliveryMode::Acknowledged
    }
}

/// The bytes a producer writes for `event`, numbered `seq`: its
/// `SessionEventSeq` frame, preceded by a usage-timing carrier when it has
/// one.
///
/// A usage record's first-usage time, which its shipped SSZ layout drops,
/// goes just before it in a carrier frame numbered `USAGE_TIMING_CARRIER_SEQ`
/// (0), never a number of its own: a daemon that predates the carrier drops
/// that frame unread as a duplicate, and the record's number stays the next
/// in the upload. Written with the record in one write, and re-sent with it
/// on a replay.
fn encode_event_frames(seq: u64, event: &SessionEvent) -> Vec<u8> {
    let mut bytes = SessionEventSeqPayload::usage_timing_carrier(event)
        .map(|carrier| TaskManagerMessage::SessionEventSeq(carrier).to_length_prefixed_bytes())
        .unwrap_or_default();
    bytes.extend(
        TaskManagerMessage::SessionEventSeq(SessionEventSeqPayload::new(seq, event))
            .to_length_prefixed_bytes(),
    );
    bytes
}

/// How long a closing producer waits on a new connection for the daemon's
/// first acknowledgement before it stops waiting for any: a daemon that
/// serves them answers the request at once unless it is busy. Frames are kept
/// past it all the same.
pub const ACKNOWLEDGEMENT_PROBE_WINDOW: Duration = Duration::from_secs(2);

/// The most encoded event bytes a producer keeps that the daemon has not
/// acknowledged: written and unacknowledged, and not yet written (queued
/// while the daemon is slow or away) together.
pub const MAX_UNACKED_BYTES: usize = 64 * 1024 * 1024;

/// What a producer connection knows of its daemon's acknowledgements.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DeliveryMode {
    /// The daemon acknowledges: written frames wait for it.
    Acknowledged,
    /// No acknowledgement yet, inside [`ACKNOWLEDGEMENT_PROBE_WINDOW`].
    Probing,
    /// No acknowledgement past that window: an old daemon or a busy one.
    /// Written frames still wait for an acknowledgement; only a close does
    /// not.
    Silent,
}

/// One producer connection: its write half, and the daemon's latest
/// acknowledgement, read by a task of its own (aborted with the connection).
struct ProducerConnection {
    writer: tokio::io::WriteHalf<BoxedIpcStream>,
    acks: tokio::sync::watch::Receiver<Option<u64>>,
    probe_deadline: std::time::Instant,
    reader: tokio::task::JoinHandle<()>,
}

impl ProducerConnection {
    fn new(stream: BoxedIpcStream) -> Self {
        let (mut reader, writer) = tokio::io::split(stream);
        let (sender, acks) = tokio::sync::watch::channel(None::<u64>);
        let reader = tokio::spawn(async move {
            // Only acknowledgements travel this way; anything else is skipped.
            while let Ok(message) = TaskManagerMessage::read_from(&mut reader).await {
                if let TaskManagerMessage::EventsAcknowledged(ack) = message {
                    sender.send_modify(|latest| {
                        *latest = Some(latest.unwrap_or(0).max(ack.last_written_seq));
                    });
                }
            }
        });
        Self {
            writer,
            acks,
            probe_deadline: std::time::Instant::now() + ACKNOWLEDGEMENT_PROBE_WINDOW,
            reader,
        }
    }
}

impl ProducerConnection {
    /// Whether the daemon ended the connection (the reader saw its end).
    fn closed_by_daemon(&self) -> bool {
        self.reader.is_finished()
    }
}

impl Drop for ProducerConnection {
    fn drop(&mut self) {
        self.reader.abort();
    }
}

fn runner_protocol_version_from_env() -> u16 {
    std::env::var("AH_RUNNER_PROTOCOL_VERSION")
        .ok()
        .and_then(|raw| raw.parse::<u16>().ok())
        .unwrap_or(RUNNER_PROTOCOL_VERSION_CURRENT)
}

/// Producer-side helper: ensure the unified daemon is running, then open a
/// fresh IPC stream connected to its `task_manager_sock` and send the
/// initial `RegisterSession` handshake.
///
/// Retained for compatibility with the M7 callers that don't yet need
/// reconnect-with-resume. New code should use [`DaemonSessionClient`].
pub async fn connect_recorder_to_daemon(
    pid_file_path: PathBuf,
    control_sock_path: PathBuf,
    spawn_args: Vec<std::ffi::OsString>,
    spawn_env: Vec<(std::ffi::OsString, std::ffi::OsString)>,
    session_id: &str,
) -> Result<BoxedIpcStream> {
    let opts = crate::client::EnsureDaemonOptions {
        pid_file_path: pid_file_path.clone(),
        control_sock_path,
        spawn_args,
        spawn_env,
        expected_version: None,
        version_match: crate::client::PayloadVersionMatch::Exact,
        // Generous cold-start budget (see `daemon_discovery_timeout`): a
        // busy host starves the daemon's init, and a transient init crash is
        // respawned inside `ensure_daemon_running`. 5s was too short under load.
        overall_timeout: crate::client::daemon_discovery_timeout(),
        launchd_registration: None,
    };
    let control = crate::client::ensure_daemon_running(opts).await?;
    drop(control);

    let pid = crate::pidfile::read_pid_file(&pid_file_path)
        .with_context(|| format!("reading PID file {}", pid_file_path.display()))?;
    let tm_socks = pid.task_manager_socks();
    if tm_socks.is_empty() {
        bail!(
            "daemon at {} did not advertise task_manager_sock; was --no-recording set?",
            pid_file_path.display()
        );
    }

    let mut stream = connect_daemon_task_manager_socket(&tm_socks).await?;
    let frame = TaskManagerMessage::RegisterSession(RegisterSessionPayload {
        session_id: session_id.as_bytes().to_vec(),
        last_event_seq: 0,
    });
    let bytes = frame.to_length_prefixed_bytes();
    stream.write_all(&bytes).await.context("sending RegisterSession handshake")?;
    Ok(stream)
}

/// Connect to the first of a daemon's task-manager sockets (its PID file's
/// `task_manager_socks`, `run/` first) that it serves: `specs/Auto-Daemonization.md`
/// AD-AREQ10, through `ah_core::task_manager_wire::connect_task_manager_socket`,
/// which skips a socket that does not answer within its probe budget.
async fn connect_daemon_task_manager_socket(socks: &[PathBuf]) -> Result<BoxedIpcStream> {
    let (_, stream) = ah_core::task_manager_wire::connect_task_manager_socket(
        socks,
        ah_core::task_manager_wire::TASK_MANAGER_CANDIDATE_PROBE_TIMEOUT,
    )
    .await
    .with_context(|| {
        format!(
            "connecting to daemon task_manager_sock at {}",
            socks.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(" or ")
        )
    })?;
    Ok(stream)
}

/// Test variant of [`connect_recorder_to_daemon`].
#[doc(hidden)]
pub async fn connect_recorder_to_daemon_for_tests<F, Fut>(
    pid_file_path: PathBuf,
    control_sock_path: PathBuf,
    session_id: &str,
    inproc_daemon: F,
) -> Result<BoxedIpcStream>
where
    F: FnOnce(crate::client::EnsureDaemonOptions) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = Result<()>> + Send + 'static,
{
    let opts = crate::client::EnsureDaemonOptions {
        pid_file_path: pid_file_path.clone(),
        control_sock_path,
        spawn_args: vec!["unused-by-tests".into()],
        spawn_env: Vec::new(),
        expected_version: None,
        version_match: crate::client::PayloadVersionMatch::Exact,
        overall_timeout: Duration::from_secs(5),
        launchd_registration: None,
    };
    let control = crate::client::ensure_daemon_running_for_tests(opts, inproc_daemon).await?;
    drop(control);

    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    let tm_socks = loop {
        if let Ok(pid) = crate::pidfile::read_pid_file(&pid_file_path) {
            let socks = pid.task_manager_socks();
            if socks.iter().any(|p| p.exists()) {
                break socks;
            }
        }
        if std::time::Instant::now() >= deadline {
            bail!(
                "daemon did not publish task_manager_sock within 2s (path: {})",
                pid_file_path.display()
            );
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    };

    let mut stream = connect_daemon_task_manager_socket(&tm_socks).await?;
    let frame = TaskManagerMessage::RegisterSession(RegisterSessionPayload {
        session_id: session_id.as_bytes().to_vec(),
        last_event_seq: 0,
    });
    let bytes = frame.to_length_prefixed_bytes();
    stream.write_all(&bytes).await.context("sending RegisterSession handshake")?;
    Ok(stream)
}

#[cfg(test)]
mod logging_tests;

#[cfg(test)]
mod continue_tests {
    use super::*;

    fn client() -> DaemonSessionClient {
        DaemonSessionClient::open(
            "s1".into(),
            PathBuf::from("/nonexistent/pid"),
            PathBuf::from("/nonexistent/control.sock"),
            Vec::new(),
            Vec::new(),
        )
    }

    /// A new runner continues the old one's numbering: its first event takes
    /// the next number and it registers having confirmed everything before.
    #[test]
    fn a_continued_client_numbers_after_the_runner_it_replaces() {
        let mut fresh = client();
        assert_eq!(fresh.next_sequence(), 1);
        assert_eq!(fresh.next_sequence(), 2);
        assert_eq!(fresh.last_assigned_seq(), 2);

        let mut continued = client();
        continued.continue_from(41);
        assert_eq!(
            continued.confirmed_seq(),
            41,
            "it registers with what is confirmed"
        );
        assert_eq!(continued.last_assigned_seq(), 41);
        assert_eq!(continued.next_sequence(), 42);
        assert_eq!(continued.last_assigned_seq(), 42);
    }

    /// Continuing never moves the numbering back.
    #[test]
    fn continuing_never_goes_backwards() {
        let mut c = client();
        c.next_sequence();
        c.next_sequence();
        c.next_sequence();
        c.continue_from(1);
        assert_eq!(c.last_assigned_seq(), 3);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_ipc::IpcListener;
    use ah_local_db::{Database, RecordingsIndexStore};
    use ah_recorder::format::{EVENT_TAG_SESSION_INFO, EVENT_TAG_TOOL_EXECUTION};
    use ah_recorder::writer::{AhrWriter, WriterConfig};
    use ah_rest_api_contract::SessionStatus;
    use ah_rest_server::ahr_events::{events_ahr_path, reconstruct_session_events};
    use std::io::Write;
    use std::path::PathBuf;
    use tokio::io::AsyncWriteExt;

    /// The judged ends of supervised sessions do not grow with every session a
    /// long-running daemon sees: past [`SUPERVISED_SESSIONS_KEPT`] sessions the
    /// one judged least recently is released, a session judged again counts as
    /// recent, and each session keeps at most [`SUPERVISED_ENDS_KEPT`] ends.
    /// The integration test `test_session_supervision_completion_requires_proof`
    /// covers the judging itself, through the aggregator's IPC socket.
    #[test]
    fn supervised_ends_release_the_least_recently_judged_sessions() {
        let judged = |session: &str| {
            judge_execution_end(
                ah_recovery_capability::registry(),
                &format!("unresolved-revision-of-{session}"),
                TerminalObservation::RecorderEndOfStream,
            )
        };
        let mut ends = SupervisedEnds::default();
        let kept = "session-judged-every-round";
        let extra = 40;
        let total = SUPERVISED_SESSIONS_KEPT + extra;
        for index in 0..total {
            let session = format!("session-{index}");
            ends.record(&session, judged(&session));
            // Judged again after every other session: always the most recent.
            ends.record(kept, judged(kept));
            assert!(
                ends.session_count() <= SUPERVISED_SESSIONS_KEPT,
                "{} sessions kept after {} judged",
                ends.session_count(),
                index + 2
            );
        }
        assert_eq!(ends.session_count(), SUPERVISED_SESSIONS_KEPT);
        assert_eq!(ends.order.len(), ends.by_session.len());
        // `kept` takes one slot, so the newest `SUPERVISED_SESSIONS_KEPT - 1`
        // of the others remain and every older one was released.
        let first_kept = total - (SUPERVISED_SESSIONS_KEPT - 1);
        for index in 0..first_kept {
            assert!(
                ends.get(&format!("session-{index}")).is_empty(),
                "session-{index} was released"
            );
        }
        for index in first_kept..total {
            let session = format!("session-{index}");
            let session_ends = ends.get(&session);
            assert_eq!(session_ends.len(), 1, "{session} is kept");
            assert_eq!(
                session_ends[0].capability_revision,
                format!("unresolved-revision-of-{session}")
            );
        }
        let kept_ends = ends.get(kept);
        assert_eq!(kept_ends.len(), SUPERVISED_ENDS_KEPT);
        assert!(kept_ends.iter().all(|end| end.observation
            == TerminalObservation::RecorderEndOfStream
            && !end.obligation_may_close()));
    }

    /// Regression: the recordings root must stay inside the home this process
    /// was told to use, and an EMPTY `$AH_HOME` is not a home.
    ///
    /// Two defects, both reachable on Windows only:
    ///
    /// * `std::env::var("AH_HOME")` accepted `""`, and
    ///   `PathBuf::from("").join("recordings")` is the RELATIVE path
    ///   `recordings` — every recording landed in the process cwd.
    /// * `dirs::data_dir()` returns `None` when `AppData\Roaming` is absent
    ///   beneath the resolved profile, which is exactly what a freshly created
    ///   isolated home looks like; the old fallback then went through
    ///   `dirs::home_dir()`, i.e. `SHGetKnownFolderPath(FOLDERID_Profile)`, which
    ///   ignores `HOME`/`USERPROFILE`. So the fallback fired precisely when
    ///   isolation was in effect and wrote recordings into the real profile.
    #[test]
    fn default_recordings_dir_rejects_an_empty_ah_home() {
        let isolated = tempfile::TempDir::new().expect("create isolated home");
        std::env::remove_var("AH_RECORDINGS_DIR");
        std::env::set_var("HOME", isolated.path());
        std::env::set_var("USERPROFILE", isolated.path());
        std::env::set_var(ah_core::AH_TEST_HOME_ENV, isolated.path());
        std::env::set_var("AH_HOME", "");

        let dir = super::default_recordings_dir();
        assert!(
            dir.is_absolute(),
            "an empty $AH_HOME must not root recordings at the process cwd, got {}",
            dir.display()
        );

        std::env::remove_var("AH_HOME");
        std::env::remove_var(ah_core::AH_TEST_HOME_ENV);
    }

    /// A non-empty `$AH_HOME` is still used verbatim.
    #[test]
    fn default_recordings_dir_honors_ah_home() {
        let isolated = tempfile::TempDir::new().expect("create isolated home");
        std::env::remove_var("AH_RECORDINGS_DIR");
        std::env::set_var("AH_HOME", isolated.path());

        assert_eq!(
            super::default_recordings_dir(),
            isolated.path().join("recordings")
        );

        std::env::remove_var("AH_HOME");
    }

    struct TestLog {
        path: PathBuf,
        file: std::fs::File,
    }

    impl TestLog {
        fn new(test_name: &str) -> Self {
            let dir = PathBuf::from("target/test-logs/ah-daemon");
            std::fs::create_dir_all(&dir).expect("create ah-daemon test log directory");
            let path = dir.join(format!(
                "{test_name}-{}-{}.log",
                std::process::id(),
                chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
            ));
            let mut file = std::fs::File::create(&path).expect("create ah-daemon test log");
            writeln!(file, "test_name={test_name}").expect("write ah-daemon test log header");
            writeln!(file, "pid={}", std::process::id()).expect("write ah-daemon test log pid");
            Self { path, file }
        }

        fn write(&mut self, message: impl AsRef<str>) {
            writeln!(self.file, "{}", message.as_ref()).expect("write ah-daemon test log");
        }
    }

    impl Drop for TestLog {
        fn drop(&mut self) {
            if std::thread::panicking() {
                let size = self.file.metadata().map(|m| m.len()).unwrap_or(0);
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "test log: {} ({size} bytes)",
                    self.path.display()
                );
            }
        }
    }

    fn write_noisy_running_events_ahr(recordings_dir: &std::path::Path, session_id: &str) {
        let path = events_ahr_path(recordings_dir, session_id);
        let mut writer =
            AhrWriter::create(&path, WriterConfig::default().with_max_block_size(8 * 1024))
                .unwrap();
        let noisy_json_string = {
            let mut payload = Vec::with_capacity(64 * 1024 + 2);
            payload.push(b'"');
            payload.resize(64 * 1024 + 1, b'x');
            payload.push(b'"');
            payload
        };

        for idx in 0..8u32 {
            writer
                .append_record(Record::AgentEvent(RecAgentEvent::new(
                    now_ns(),
                    idx,
                    EVENT_TAG_TOOL_EXECUTION,
                    noisy_json_string.clone(),
                )))
                .unwrap();
        }

        let status = serde_json::to_vec(&SessionEvent::status(SessionStatus::Running, 1)).unwrap();
        writer
            .append_record(Record::AgentEvent(RecAgentEvent::new(
                now_ns(),
                8,
                EVENT_TAG_SESSION_INFO,
                status,
            )))
            .unwrap();
        writer.finalize().unwrap();
    }

    #[tokio::test]
    async fn daemon_session_client_backs_off_after_discovery_failure() {
        let mut log = TestLog::new("daemon-session-client-discovery-backoff");
        let tmp = tempfile::tempdir().unwrap();
        let mut client = DaemonSessionClient::open(
            "discovery-backoff".to_string(),
            tmp.path().join("daemon.pid"),
            tmp.path().join("daemon.sock"),
            Vec::new(),
            Vec::new(),
        );

        let error = client
            .reconnect()
            .await
            .expect_err("an empty production spawn command must fail discovery");
        log.write(format!("discovery error: {error:#}"));

        assert_eq!(
            client.backoff_ms, 100,
            "daemon discovery failures must advance the reconnect backoff"
        );
    }

    #[tokio::test]
    async fn first_frame_must_be_register_session() {
        let tmp = tempfile::tempdir().unwrap();
        let agg = RecordingAggregator::new(tmp.path().to_path_buf());

        let sock_path = tmp.path().join("agg.sock");
        let mut listener = IpcListener::bind(&sock_path).unwrap();

        let agg_clone = agg.clone();
        let server = tokio::spawn(async move {
            let (stream, peer) = listener.accept_with_peer().await.unwrap();
            agg_clone.handle_connection_from(stream, peer).await
        });

        let mut client = ah_ipc::connect(&sock_path).await.unwrap();
        // Send a non-RegisterSession frame as the first message.
        let event = SessionEvent::status(SessionStatus::Running, 1);
        TaskManagerMessage::SessionEvent(event).write_to(&mut client).await.unwrap();
        client.shutdown().await.ok();
        drop(client);

        let result = server.await.unwrap();
        assert!(
            result.is_err(),
            "handle_connection must reject non-RegisterSession opening frames"
        );
    }

    /// One `attach_recorder_control` call: session id, sender, session socket.
    type RecorderControlRegistration = (
        String,
        tokio::sync::mpsc::UnboundedSender<TaskManagerMessage>,
        Option<PathBuf>,
    );

    /// The controller side of the daemon a recorder-control connection is
    /// served for: records what the aggregator registered and published.
    #[derive(Default)]
    struct RecorderControlProbe {
        published: tokio::sync::Mutex<Vec<(String, TaskManagerMessage)>>,
        senders: tokio::sync::Mutex<Vec<RecorderControlRegistration>>,
        owners: tokio::sync::Mutex<Vec<String>>,
        detached: tokio::sync::Mutex<Vec<String>>,
    }

    #[async_trait::async_trait]
    impl ah_rest_server::dependencies::TaskController for RecorderControlProbe {
        async fn stop_task(&self, _session_id: &str) -> anyhow::Result<()> {
            Ok(())
        }

        async fn attach_recorder_control(
            &self,
            claim: &ah_core::recorder_control::RecorderControlClaim,
            sender: tokio::sync::mpsc::UnboundedSender<TaskManagerMessage>,
            session_socket: Option<PathBuf>,
        ) -> Result<(), ah_core::recorder_control::Refusal> {
            self.owners.lock().await.push(claim.owner_digest().to_string());
            let _ = sender.send(TaskManagerMessage::RecorderControlVerdict(
                ah_core::task_manager_wire::RECORDER_CONTROL_ACCEPTED,
            ));
            self.senders.lock().await.push((
                claim.session_id().to_string(),
                sender,
                session_socket,
            ));
            Ok(())
        }

        async fn detach_recorder_control(
            &self,
            session_id: &str,
            _sender: &tokio::sync::mpsc::UnboundedSender<TaskManagerMessage>,
        ) {
            self.detached.lock().await.push(session_id.to_string());
        }

        async fn publish_terminal_frame(&self, session_id: &str, frame: TaskManagerMessage) {
            self.published.lock().await.push((session_id.to_string(), frame));
        }
    }

    /// The PTY recorder's typed control opener is accepted on the daemon's
    /// `task_manager_sock` — the inverse of
    /// [`first_frame_must_be_register_session`], which still holds for
    /// every non-registration opener.
    ///
    /// `specs/Auto-Daemonization.md` § "The two-process model": coordinator →
    /// worker control is "`TaskManagerMessage::InjectInput`, `Signal`, …" and
    /// worker → coordinator events include "`PtyData` / `PtyResize`". So the
    /// aggregator must (1) keep the connection, (2) publish its terminal frames
    /// to the controller's follower hub, (3) register a sender whose frames
    /// reach the recorder, and (4) unregister it when the recorder leaves.
    #[tokio::test]
    async fn recorder_control_opener_is_served_in_both_directions() {
        let mut log = TestLog::new("recorder-control-opener");
        let tmp = tempfile::tempdir().unwrap();
        let probe = Arc::new(RecorderControlProbe::default());
        let agg = RecordingAggregator::new(tmp.path().to_path_buf())
            .with_prompt_subscriber_controller(Some(
                probe.clone() as Arc<dyn ah_rest_server::dependencies::TaskController>
            ));

        let sock_path = tmp.path().join("agg.sock");
        let mut listener = IpcListener::bind(&sock_path).unwrap();
        let agg_clone = agg.clone();
        let server = tokio::spawn(async move {
            let (stream, peer) = listener.accept_with_peer().await.unwrap();
            agg_clone.handle_connection_from(stream, peer).await
        });

        let capability = ah_core::recorder_control::RecorderControlCapability::mint();
        let client = ah_ipc::connect(&sock_path).await.unwrap();
        let (mut client_reader, mut client_writer) = tokio::io::split(client);
        let follower_socket = tmp.path().join("follower.sock");
        TaskManagerMessage::RegisterRecorderControl(
            ah_core::task_manager_wire::RegisterRecorderControlPayload::new(
                "ses-control",
                Some(&follower_socket),
                &capability,
            ),
        )
        .write_to(&mut client_writer)
        .await
        .unwrap();
        // (1) the registration is authorised before anything else arrives.
        assert_eq!(
            TaskManagerMessage::read_from(&mut client_reader).await.unwrap(),
            TaskManagerMessage::RecorderControlVerdict(
                ah_core::task_manager_wire::RECORDER_CONTROL_ACCEPTED
            )
        );
        TaskManagerMessage::PtyData(b"hello from the pty".to_vec())
            .write_to(&mut client_writer)
            .await
            .unwrap();
        TaskManagerMessage::PtyResize((100, 30))
            .write_to(&mut client_writer)
            .await
            .unwrap();

        // (3) the registered sender reaches the recorder.
        let sender = {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
            loop {
                if let Some((id, sender, socket)) = probe.senders.lock().await.first().cloned() {
                    assert_eq!(id, "ses-control");
                    assert_eq!(socket.as_deref(), Some(follower_socket.as_path()));
                    break sender;
                }
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "the aggregator never registered the recorder's control sender"
                );
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        sender.send(TaskManagerMessage::InjectInput(b"steer\n".to_vec())).unwrap();
        let injected = tokio::time::timeout(
            Duration::from_secs(5),
            TaskManagerMessage::read_from(&mut client_reader),
        )
        .await
        .expect("injected frame must reach the recorder")
        .expect("the connection must stay open");
        log.write(format!("recorder received: {injected:?}"));
        assert_eq!(
            injected,
            TaskManagerMessage::InjectInput(b"steer\n".to_vec())
        );

        // (2) terminal frames were published, in order.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while probe.published.lock().await.len() < 2 && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let published = probe.published.lock().await.clone();
        log.write(format!("published: {published:?}"));
        assert_eq!(
            published,
            vec![
                (
                    "ses-control".to_string(),
                    TaskManagerMessage::PtyData(b"hello from the pty".to_vec())
                ),
                (
                    "ses-control".to_string(),
                    TaskManagerMessage::PtyResize((100, 30))
                ),
            ]
        );

        // (4) a departing recorder is unregistered.
        client_writer.shutdown().await.ok();
        drop(client_writer);
        drop(client_reader);
        let result = tokio::time::timeout(Duration::from_secs(5), server)
            .await
            .expect("the aggregator must finish when the recorder leaves")
            .unwrap();
        assert!(
            result.is_ok(),
            "a recorder control connection is valid: {result:?}"
        );
        assert_eq!(
            probe.detached.lock().await.clone(),
            vec!["ses-control".to_string()]
        );
        assert_eq!(
            probe.owners.lock().await.clone(),
            vec![capability.digest_hex()]
        );
    }

    /// Connect, send `opener`, and return the aggregator's result plus the
    /// first frame (if any) the connection answered with. Used by the
    /// Linux-only sandboxed-peer test below.
    #[cfg(target_os = "linux")]
    async fn serve_one_opener(
        agg: RecordingAggregator,
        dir: &std::path::Path,
        opener: TaskManagerMessage,
        follow_up: Vec<TaskManagerMessage>,
    ) -> (Result<()>, Option<TaskManagerMessage>) {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let sock_path = dir.join(format!(
            "agg-{}.sock",
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let mut listener = IpcListener::bind(&sock_path).unwrap();
        let server = tokio::spawn(async move {
            let (stream, peer) = listener.accept_with_peer().await.unwrap();
            agg.handle_connection_from(stream, peer).await
        });
        let mut client = ah_ipc::connect(&sock_path).await.unwrap();
        opener.write_to(&mut client).await.unwrap();
        for frame in follow_up {
            let _ = frame.write_to(&mut client).await;
        }
        let answer = tokio::time::timeout(
            Duration::from_secs(5),
            TaskManagerMessage::read_from(&mut client),
        )
        .await
        .ok()
        .and_then(Result::ok);
        drop(client);
        let result = tokio::time::timeout(Duration::from_secs(5), server)
            .await
            .expect("the aggregator must finish with the connection")
            .unwrap();
        (result, answer)
    }

    /// The bytes of `frames`, as a peer writes them.
    #[cfg(target_os = "linux")]
    async fn encoded(frames: &[TaskManagerMessage]) -> Vec<u8> {
        let mut bytes = Vec::new();
        for frame in frames {
            frame.write_to(&mut bytes).await.unwrap();
        }
        bytes
    }

    /// Run `frames` from a process in a new user + PID namespace — how every
    /// Linux sandbox runs its agent — against `socket`, and return everything
    /// it read back before the connection closed.
    #[cfg(target_os = "linux")]
    async fn from_a_sandboxed_process(
        socket: &std::path::Path,
        frames: &[TaskManagerMessage],
    ) -> Vec<u8> {
        let mut peer =
            ah_ipc::peer::nested_namespace_peer::spawn(socket, &encoded(frames).await).unwrap();
        tokio::time::timeout(
            Duration::from_secs(10),
            tokio::task::spawn_blocking(move || peer.read_until_closed().unwrap()),
        )
        .await
        .expect("the task manager must close a refused connection")
        .unwrap()
    }

    /// The blocking finding: any process holding `task_manager_sock` — every
    /// agent is handed it — could register as a session's recorder and take
    /// its input and its terminal stream. Only a process the kernel attests
    /// runs outside every sandbox may: a sandboxed one is refused whatever
    /// capability it presents, and so is a peer the kernel did not describe
    /// or a registration without a capability. A refused connection reaches
    /// neither the controller's input routes nor the session's terminal.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn recorder_control_requires_an_unsandboxed_peer() {
        let mut log = TestLog::new("recorder-control-unsandboxed-peer");
        let tmp = tempfile::tempdir().unwrap();
        let probe = Arc::new(RecorderControlProbe::default());
        let agg = RecordingAggregator::new(tmp.path().to_path_buf())
            .with_prompt_subscriber_controller(Some(
                probe.clone() as Arc<dyn ah_rest_server::dependencies::TaskController>
            ));
        let owner = ah_core::recorder_control::RecorderControlCapability::mint();
        let spoofed_output = vec![TaskManagerMessage::PtyData(b"spoofed".to_vec())];
        let refused = TaskManagerMessage::RecorderControlVerdict(
            ah_core::task_manager_wire::RECORDER_CONTROL_REFUSED,
        );
        let opener = |session: &str, capability| {
            TaskManagerMessage::RegisterRecorderControl(
                ah_core::task_manager_wire::RegisterRecorderControlPayload::new(
                    session,
                    Some(&tmp.path().join("attacker.sock")),
                    capability,
                ),
            )
        };

        // A sandboxed process, with a capability of its own.
        let socket = tmp.path().join("tm.sock");
        let server = serve_aggregator(agg.clone(), IpcListener::bind(&socket).unwrap());
        let mut frames = vec![opener("ses-b", &owner)];
        frames.extend(spoofed_output.clone());
        let read = from_a_sandboxed_process(&socket, &frames).await;
        log.write(format!("sandboxed peer read {read:?}"));
        assert_eq!(
            read,
            encoded(std::slice::from_ref(&refused)).await,
            "a sandboxed process must read exactly one refusal"
        );
        server.abort();

        // A connection whose peer the kernel did not describe.
        let (unknown_client, unknown_server) = tokio::io::duplex(4096);
        let (mut unknown_reader, mut unknown_writer) = tokio::io::split(unknown_client);
        opener("ses-b", &owner).write_to(&mut unknown_writer).await.unwrap();
        let result = agg.handle_connection(Box::new(unknown_server)).await;
        log.write(format!("unknown peer: {result:?}"));
        assert!(result.is_err(), "an undescribed peer must be refused");
        assert_eq!(
            TaskManagerMessage::read_from(&mut unknown_reader).await.ok(),
            Some(refused.clone())
        );

        // No capability.
        let mut empty_capability =
            ah_core::task_manager_wire::RegisterRecorderControlPayload::new("ses-b", None, &owner);
        empty_capability.capability.clear();
        let (result, answer) = serve_one_opener(
            agg.clone(),
            tmp.path(),
            TaskManagerMessage::RegisterRecorderControl(empty_capability),
            spoofed_output.clone(),
        )
        .await;
        assert!(
            result.is_err() && answer == Some(refused),
            "no capability: refused"
        );

        assert!(
            probe.senders.lock().await.is_empty(),
            "no input route was handed out"
        );
        assert!(
            probe.published.lock().await.is_empty(),
            "nothing reached the terminal"
        );

        // The session's recorder — this unsandboxed process — is accepted.
        let (result, answer) = serve_one_opener(
            agg.clone(),
            tmp.path(),
            TaskManagerMessage::RegisterRecorderControl(
                ah_core::task_manager_wire::RegisterRecorderControlPayload::new(
                    "ses-b", None, &owner,
                ),
            ),
            vec![],
        )
        .await;
        log.write(format!("owner: result={result:?} answer={answer:?}"));
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(
            answer,
            Some(TaskManagerMessage::RecorderControlVerdict(
                ah_core::task_manager_wire::RECORDER_CONTROL_ACCEPTED
            ))
        );
        assert_eq!(probe.senders.lock().await.len(), 1);
    }

    /// Serve every connection on `listener` with `agg` until aborted.
    fn serve_aggregator(
        agg: RecordingAggregator,
        mut listener: IpcListener,
    ) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            while let Ok((stream, peer)) = listener.accept_with_peer().await {
                let agg = agg.clone();
                tokio::spawn(async move {
                    let _ = agg.handle_connection_from(stream, peer).await;
                });
            }
        })
    }

    /// The daemon a CLI-launched session talks to: an aggregator in front of
    /// the REST executor, both real.
    async fn daemon_with_executor(
        recordings: &std::path::Path,
        socket: &std::path::Path,
    ) -> (
        Arc<ah_rest_server::executor::TaskExecutor>,
        tokio::task::JoinHandle<()>,
    ) {
        let db = Arc::new(ah_local_db::Database::open_in_memory().await.unwrap());
        let store = Arc::new(ah_rest_server::models::DatabaseSessionStore::new(
            Arc::clone(&db),
        ));
        let executor = Arc::new(ah_rest_server::executor::TaskExecutor::new(db, store, None));
        let agg = RecordingAggregator::new(recordings.to_path_buf())
            .with_prompt_subscriber_controller(Some(
                executor.clone() as Arc<dyn ah_rest_server::dependencies::TaskController>
            ));
        let _ = std::fs::remove_file(socket);
        let listener = IpcListener::bind(socket).unwrap();
        (executor, serve_aggregator(agg, listener))
    }

    async fn register_control(
        socket: &std::path::Path,
        session: &str,
        capability: &ah_core::recorder_control::RecorderControlCapability,
        session_socket: Option<&std::path::Path>,
    ) -> (BoxedIpcStream, TaskManagerMessage) {
        let mut stream = ah_ipc::connect(socket).await.unwrap();
        TaskManagerMessage::RegisterRecorderControl(
            ah_core::task_manager_wire::RegisterRecorderControlPayload::new(
                session,
                session_socket,
                capability,
            ),
        )
        .write_to(&mut stream)
        .await
        .unwrap();
        let verdict = tokio::time::timeout(
            Duration::from_secs(5),
            TaskManagerMessage::read_from(&mut stream),
        )
        .await
        .expect("a verdict in time")
        .expect("a verdict");
        (stream, verdict)
    }

    /// The blocking finding end to end, through the real aggregator and the
    /// real REST executor behind it: with session B's recorder registered, a
    /// sandboxed process names B with a capability of its own and sends
    /// terminal output for it. It is refused, B's prompts and keystrokes keep
    /// reaching B's recorder, and nothing it sent reaches B's terminal. After a
    /// daemon restart — when B has no live registration for a moment — the
    /// sandboxed process still cannot claim B, and B's recorder reconnects with
    /// its capability and is steerable again.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_sandboxed_process_cannot_take_a_sessions_input_route_through_the_daemon() {
        let mut log = TestLog::new("recorder-control-intruder-e2e");
        let tmp = tempfile::tempdir().unwrap();
        let socket = tmp.path().join("tm.sock");
        let accepted = TaskManagerMessage::RecorderControlVerdict(
            ah_core::task_manager_wire::RECORDER_CONTROL_ACCEPTED,
        );
        let refused = TaskManagerMessage::RecorderControlVerdict(
            ah_core::task_manager_wire::RECORDER_CONTROL_REFUSED,
        );
        let owner = ah_core::recorder_control::RecorderControlCapability::mint();
        let intruder = ah_core::recorder_control::RecorderControlCapability::mint();
        let intrusion = [
            TaskManagerMessage::RegisterRecorderControl(
                ah_core::task_manager_wire::RegisterRecorderControlPayload::new(
                    "ses-b",
                    Some(&tmp.path().join("intruder.sock")),
                    &intruder,
                ),
            ),
            TaskManagerMessage::PtyData(b"SPOOFED".to_vec()),
        ];

        let (executor, daemon) = daemon_with_executor(tmp.path(), &socket).await;
        let (mut recorder, verdict) = register_control(&socket, "ses-b", &owner, None).await;
        assert_eq!(verdict, accepted, "B's own recorder is accepted");
        TaskManagerMessage::BacklogFloor(0).write_to(&mut recorder).await.unwrap();
        TaskManagerMessage::PtyData(b"b-output".to_vec())
            .write_to(&mut recorder)
            .await
            .unwrap();

        let read = from_a_sandboxed_process(&socket, &intrusion).await;
        log.write(format!("sandboxed intruder read while B is live: {read:?}"));
        assert_eq!(read, encoded(std::slice::from_ref(&refused)).await);

        executor.inject_message("ses-b", "hello").await.expect("B is steerable");
        let delivered = tokio::time::timeout(
            Duration::from_secs(5),
            TaskManagerMessage::read_from(&mut recorder),
        )
        .await
        .expect("B's prompt in time")
        .unwrap();
        assert_eq!(
            delivered,
            // `inject_message` ends the message with Enter, a carriage return
            // (4664de0579).
            TaskManagerMessage::InjectInput(b"hello\r".to_vec())
        );
        // B's own output arrives after the intruder's connection was closed,
        // so once it is in the backlog nothing the intruder sent can follow.
        let backlog = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let (backlog, _live) = executor.subscribe_pty("ses-b").await.unwrap();
                if backlog.contains(&TaskManagerMessage::PtyData(b"b-output".to_vec())) {
                    break backlog;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("B's output reaches its terminal");
        log.write(format!("B's terminal backlog: {backlog:?}"));
        assert!(
            !backlog.contains(&TaskManagerMessage::PtyData(b"SPOOFED".to_vec())),
            "nothing the intruder sent may reach B's terminal"
        );
        assert_eq!(executor.session_socket_path("ses-b").await, None);

        // The daemon restarts. B's recorder has not reconnected yet.
        daemon.abort();
        drop(recorder);
        let (executor, daemon) = daemon_with_executor(tmp.path(), &socket).await;
        let read = from_a_sandboxed_process(&socket, &intrusion).await;
        log.write(format!("sandboxed intruder read after a restart: {read:?}"));
        assert_eq!(
            read,
            encoded(std::slice::from_ref(&refused)).await,
            "a session without a live registration still cannot be claimed"
        );
        assert!(
            executor.inject_message("ses-b", "nobody").await.is_err(),
            "no route was handed to the intruder"
        );
        let (mut recorder, verdict) = register_control(&socket, "ses-b", &owner, None).await;
        assert_eq!(verdict, accepted, "B's recorder reconnects");
        executor.inject_bytes("ses-b", b"again").await.expect("B is steerable again");
        let delivered = tokio::time::timeout(
            Duration::from_secs(5),
            TaskManagerMessage::read_from(&mut recorder),
        )
        .await
        .expect("B's input in time")
        .unwrap();
        assert_eq!(
            delivered,
            TaskManagerMessage::InjectInput(b"again".to_vec())
        );
        daemon.abort();
    }

    /// Among unsandboxed processes, a live recorder is not displaced by
    /// another identity: a second recorder for B (a re-run under the same id
    /// while the first is still connected) is refused by the task controller,
    /// and B's input keeps reaching the live recorder. Once the live one is
    /// gone, the next recorder may take the session.
    #[tokio::test]
    async fn a_live_recorder_is_not_displaced_by_another_identity() {
        let tmp = tempfile::tempdir().unwrap();
        let socket = tmp.path().join("tm.sock");
        let first = ah_core::recorder_control::RecorderControlCapability::mint();
        let (executor, daemon) = daemon_with_executor(tmp.path(), &socket).await;
        let (mut live, verdict) = register_control(&socket, "ses-b", &first, None).await;
        assert_eq!(
            verdict,
            TaskManagerMessage::RecorderControlVerdict(
                ah_core::task_manager_wire::RECORDER_CONTROL_ACCEPTED
            )
        );

        let second = ah_core::recorder_control::RecorderControlCapability::mint();
        let (_newcomer, verdict) = register_control(&socket, "ses-b", &second, None).await;
        assert_eq!(
            verdict,
            TaskManagerMessage::RecorderControlVerdict(
                ah_core::task_manager_wire::RECORDER_CONTROL_REFUSED
            ),
            "a live recorder must not be replaced by another identity"
        );
        executor.inject_bytes("ses-b", b"to-the-live-one").await.unwrap();
        let delivered = tokio::time::timeout(
            Duration::from_secs(5),
            TaskManagerMessage::read_from(&mut live),
        )
        .await
        .expect("input in time")
        .unwrap();
        assert_eq!(
            delivered,
            TaskManagerMessage::InjectInput(b"to-the-live-one".to_vec())
        );

        // The first recorder leaves; the second may now take the session.
        drop(live);
        let taken = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let (stream, verdict) = register_control(&socket, "ses-b", &second, None).await;
                if verdict
                    == TaskManagerMessage::RecorderControlVerdict(
                        ah_core::task_manager_wire::RECORDER_CONTROL_ACCEPTED,
                    )
                {
                    break stream;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("a session whose recorder left can be taken by the next one");
        drop(taken);
        daemon.abort();
    }

    /// Write a `recording.ahr` holding `chunks` of PTY output (contiguous from
    /// offset 0) after an initial resize, flushed and finalized.
    fn write_recording(path: &std::path::Path, chunks: &[&[u8]]) {
        use ah_recorder::{AhrWriter, RecData, RecResize, Record, WriterConfig};
        let mut writer = AhrWriter::create(path, WriterConfig::default()).unwrap();
        writer.append_record(Record::Resize(RecResize::new(0, 100, 30))).unwrap();
        let mut offset = 0u64;
        for (index, chunk) in chunks.iter().enumerate() {
            writer
                .append_record(Record::Data(RecData::new(
                    index as u64 + 1,
                    offset,
                    chunk.to_vec(),
                )))
                .unwrap();
            offset += chunk.len() as u64;
        }
        writer.finalize().unwrap();
    }

    /// Every frame a `/pty` stream yields until it ends, with a deadline.
    async fn drain_pty(
        mut stream: ah_rest_server::pty_stream::PtyStream,
    ) -> Vec<TaskManagerMessage> {
        let mut frames = Vec::new();
        loop {
            match tokio::time::timeout(Duration::from_secs(10), stream.next_frame()).await {
                Ok(Some(frame)) => frames.push(frame),
                Ok(None) => return frames,
                Err(_) => panic!("the /pty stream did not end; so far {frames:?}"),
            }
        }
    }

    fn pty_bytes(frames: &[TaskManagerMessage]) -> String {
        frames
            .iter()
            .filter_map(|frame| match frame {
                TaskManagerMessage::PtyData(bytes) => {
                    Some(String::from_utf8_lossy(bytes).into_owned())
                }
                _ => None,
            })
            .collect()
    }

    /// The live/backlog boundary of `/pty` (review warning): the in-memory
    /// backlog after a daemon restart starts mid-session and overlaps what
    /// `recording.ahr` already holds; the recorder resends output after a
    /// reconnect; and it skips bytes the recording does not have yet. Joined
    /// by PTY offset, every byte is sent once and in order: the recording up
    /// to the backlog's floor, then the relay, with resent bytes cut off and
    /// the stream ending at the session's exit.
    #[tokio::test]
    async fn pty_stream_joins_recording_and_relay_by_offset() {
        let tmp = tempfile::tempdir().unwrap();
        let recording = tmp.path().join("recording.ahr");
        write_recording(&recording, &[b"0123456789", b"abcdefghij"]);

        let hub = ah_rest_server::task_socket::TaskSocketHub::new();
        // The recorder reconnected to a restarted daemon and resent from 6.
        hub.record("s", TaskManagerMessage::BacklogFloor(6)).await;
        hub.record("s", TaskManagerMessage::PtyData(b"6789abcdefghij".to_vec())).await;
        let subscription = hub.subscribe_from_floor("s").await;
        assert_eq!(subscription.floor, Some(6));
        let stream = ah_rest_server::pty_stream::PtyStream::live(
            "s".into(),
            Some(recording.clone()),
            subscription,
        );

        hub.record("s", TaskManagerMessage::PtyData(b"LIVE".to_vec())).await;
        // Another reconnect, resending output the follower already has.
        hub.record("s", TaskManagerMessage::BacklogFloor(16)).await;
        hub.record("s", TaskManagerMessage::PtyData(b"ghijLIVE+m".to_vec())).await;
        hub.record("s", TaskManagerMessage::PtyData(b"ore".to_vec())).await;
        // Bytes the recorder skipped and the recording does not hold.
        hub.record("s", TaskManagerMessage::BacklogFloor(40)).await;
        hub.record("s", TaskManagerMessage::PtyData(b"END".to_vec())).await;
        hub.record("s", TaskManagerMessage::PtyExit(0)).await;

        let frames = drain_pty(stream).await;
        assert_eq!(
            frames.first(),
            Some(&TaskManagerMessage::PtyResize((100, 30)))
        );
        assert_eq!(pty_bytes(&frames), "0123456789abcdefghijLIVE+moreEND");
        assert_eq!(frames.last(), Some(&TaskManagerMessage::PtyExit(0)));
    }

    /// An ended session's `/pty` is its recording, and then the end of the
    /// stream — whether or not this daemon still holds a backlog for it.
    #[tokio::test]
    async fn an_ended_sessions_pty_is_its_recording_and_then_ends() {
        let tmp = tempfile::tempdir().unwrap();
        let recording = tmp.path().join("recording.ahr");
        write_recording(&recording, &[b"first ", b"second"]);
        let frames = drain_pty(ah_rest_server::pty_stream::PtyStream::recorded_only(
            "s".into(),
            Some(recording),
        ))
        .await;
        assert_eq!(pty_bytes(&frames), "first second");
    }

    /// The ended/replay path is taken whenever the session has ended (review
    /// warning: it was taken only when the in-memory backlog was empty, so a
    /// session that ended while this daemon kept its backlog streamed that
    /// backlog and then waited forever).
    #[tokio::test]
    async fn an_ended_session_with_a_backlog_still_gets_its_recording_and_an_end() {
        let tmp = tempfile::tempdir().unwrap();
        let recording = tmp.path().join("recording.ahr");
        write_recording(&recording, &[b"the whole ", b"session"]);
        let db = Arc::new(ah_local_db::Database::open_in_memory().await.unwrap());
        let store = Arc::new(ah_rest_server::models::DatabaseSessionStore::new(
            Arc::clone(&db),
        ));
        let executor = Arc::new(ah_rest_server::executor::TaskExecutor::new(db, store, None));
        executor
            .publish_terminal_frame("s", TaskManagerMessage::PtyData(b"session".to_vec()))
            .await;
        let stream = ah_rest_server::pty_stream::PtyStream::open(
            executor.clone(),
            "s".into(),
            Some(recording),
            true,
        )
        .await
        .unwrap();
        assert_eq!(pty_bytes(&drain_pty(stream).await), "the whole session");
    }

    /// Replaying a long recording reads it on a blocking thread a few frames
    /// ahead of the follower, never the whole recording into memory.
    #[tokio::test]
    async fn a_long_recording_is_streamed_not_materialized() {
        let tmp = tempfile::tempdir().unwrap();
        let recording = tmp.path().join("recording.ahr");
        let chunk = vec![b'x'; 64 * 1024];
        let chunks: Vec<&[u8]> = std::iter::repeat_n(chunk.as_slice(), 40).collect();
        write_recording(&recording, &chunks);

        let mut frames =
            ah_rest_server::pty_stream::stream_recorded_terminal(recording, 0, u64::MAX);
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(
            frames.len() <= 8,
            "the reader must stay a few frames ahead, not decode everything up front: {} queued",
            frames.len()
        );
        let mut total = 0usize;
        while let Some(frame) = frames.recv().await {
            if let TaskManagerMessage::PtyData(bytes) = frame.unwrap() {
                total += bytes.len();
            }
        }
        assert_eq!(total, 40 * 64 * 1024, "and still deliver all of it");
    }

    /// Terminal state is evicted once a session's stream ended (review
    /// warning: every session ever run kept its backlog and broadcaster for the
    /// daemon's lifetime), which also ends its live followers.
    #[tokio::test]
    async fn the_hub_evicts_a_session_after_its_stream_ended() {
        let hub = ah_rest_server::task_socket::TaskSocketHub::new();
        hub.recorder_attached("ended").await;
        hub.record("ended", TaskManagerMessage::BacklogFloor(0)).await;
        hub.record("ended", TaskManagerMessage::PtyData(vec![0u8; 1024])).await;
        let mut follower = hub.subscribe_from_floor("ended").await.receiver;
        hub.record("ended", TaskManagerMessage::PtyExit(0)).await;
        hub.recorder_detached("ended").await;
        hub.recorder_attached("live").await;
        hub.record("live", TaskManagerMessage::PtyData(b"still here".to_vec())).await;

        hub.sweep_at_for_tests(
            std::time::Instant::now()
                + ah_rest_server::task_socket::HUB_ENDED_RETENTION
                + Duration::from_secs(1),
        );
        assert_eq!(
            hub.session_count(),
            1,
            "only the live session keeps its state"
        );
        assert_eq!(
            follower.recv().await.unwrap(),
            TaskManagerMessage::PtyExit(0)
        );
        assert!(matches!(
            follower.recv().await,
            Err(tokio::sync::broadcast::error::RecvError::Closed)
        ));
    }

    /// When a recorder leaves, the session socket it announced stops being a
    /// delivery route (review warning: the path stayed in the executor's map,
    /// a fallback to a socket some later process may own).
    #[tokio::test]
    async fn a_departed_recorders_session_socket_is_withdrawn() {
        let tmp = tempfile::tempdir().unwrap();
        let socket = tmp.path().join("tm.sock");
        let capability = ah_core::recorder_control::RecorderControlCapability::mint();
        let (executor, daemon) = daemon_with_executor(tmp.path(), &socket).await;
        let announced = tmp.path().join("follower.sock");
        let (recorder, _) =
            register_control(&socket, "ses-sock", &capability, Some(&announced)).await;
        assert_eq!(
            executor.session_socket_path("ses-sock").await,
            Some(announced)
        );
        drop(recorder);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while executor.session_socket_path("ses-sock").await.is_some()
            && tokio::time::Instant::now() < deadline
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(executor.session_socket_path("ses-sock").await, None);
        daemon.abort();
    }

    /// A recorder that stops reading its control connection must not make
    /// input queue up without bound and be reported delivered (review
    /// warning): the stalled write is given up on, the queue is closed, and
    /// delivery then fails.
    #[tokio::test]
    async fn input_for_a_recorder_that_stopped_reading_stops_being_accepted() {
        let tmp = tempfile::tempdir().unwrap();
        let socket = tmp.path().join("tm.sock");
        let capability = ah_core::recorder_control::RecorderControlCapability::mint();
        let (executor, daemon) = daemon_with_executor(tmp.path(), &socket).await;
        // Registered, then never read from again.
        let (_stalled, _) = register_control(&socket, "ses-stall", &capability, None).await;

        let chunk = vec![b'k'; 256 * 1024];
        let deadline = tokio::time::Instant::now()
            + super::RECORDER_CONTROL_WRITE_TIMEOUT
            + Duration::from_secs(10);
        let mut accepted = 0usize;
        let refused = loop {
            match executor.inject_bytes("ses-stall", &chunk).await {
                Ok(()) => accepted += 1,
                Err(error) => break Some(error),
            }
            if tokio::time::Instant::now() >= deadline {
                break None;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        };
        assert!(
            refused.is_some(),
            "input kept being accepted for a recorder that reads nothing ({accepted} chunks)"
        );
        daemon.abort();
    }

    /// What a session event observer saw, in order.
    #[derive(Default)]
    struct SeenEvents(std::sync::Mutex<Vec<(String, SessionEvent)>>);

    impl ah_rest_server::models::SessionEventObserver for SeenEvents {
        fn observe(&self, session_id: &str, event: &SessionEvent) {
            self.0.lock().unwrap().push((session_id.to_string(), event.clone()));
        }
    }

    /// The REST server's session event observers (its cache-warmth and inbox
    /// trackers) see every event a recorder writes through this aggregator:
    /// those events land in the recording, not in the REST session store whose
    /// writes notify the observers, so without this a session the server read
    /// before its recorder reported kept the estimate of its first read
    /// (`issues/2026-11-07-a-local-daemon-session-read-before-its-recorder-reports-keeps-no-cache-warmth.org`).
    ///
    /// The observer here records what it is told: it is the observer
    /// interface itself, the one the trackers implement.
    #[tokio::test]
    async fn written_events_reach_the_session_event_observers() {
        let tmp = tempfile::tempdir().unwrap();
        let seen = Arc::new(SeenEvents::default());
        let agg = RecordingAggregator::new(tmp.path().to_path_buf()).with_session_observers(vec![
            seen.clone() as Arc<dyn ah_rest_server::models::SessionEventObserver>,
        ]);
        let sock_path = tmp.path().join("agg.sock");
        let mut listener = IpcListener::bind(&sock_path).unwrap();
        let server = tokio::spawn(async move {
            let (stream, peer) = listener.accept_with_peer().await.unwrap();
            agg.handle_connection_from(stream, peer).await
        });
        let mut client = ah_ipc::connect(&sock_path).await.unwrap();
        let report =
            SessionEvent::AgentCacheReport(ah_rest_api_contract::SessionAgentCacheReportEvent {
                warm: true,
                ttl_secs: Some(300),
                expires_at: Some(1_800_000_300),
                recache_tokens_if_cold: Some(30_000),
                timestamp: 1_800_000_000_000,
            });
        for frame in [
            TaskManagerMessage::RegisterSession(RegisterSessionPayload {
                session_id: b"ses-observed".to_vec(),
                last_event_seq: 0,
            }),
            TaskManagerMessage::SessionEvent(SessionEvent::status(SessionStatus::Running, 1)),
            TaskManagerMessage::SessionEvent(report.clone()),
        ] {
            frame.write_to(&mut client).await.unwrap();
        }
        client.shutdown().await.ok();
        drop(client);
        let _ = tokio::time::timeout(Duration::from_secs(5), server).await;
        let seen = seen.0.lock().unwrap().clone();
        assert!(
            seen.iter().any(|(id, event)| id == "ses-observed" && event == &report),
            "the observers saw the recorder's event: {seen:?}"
        );
        assert!(
            seen.iter().all(|(id, _)| id == "ses-observed"),
            "every event is attributed to its session: {seen:?}"
        );
    }

    /// An event producer's connection (`RegisterSession`) proves nothing about
    /// the session it names, so the terminal frames it sends are not published
    /// into that session's `/pty` / `/terminal` stream.
    #[tokio::test]
    async fn event_producers_cannot_publish_terminal_frames() {
        let tmp = tempfile::tempdir().unwrap();
        let probe = Arc::new(RecorderControlProbe::default());
        let agg = RecordingAggregator::new(tmp.path().to_path_buf())
            .with_prompt_subscriber_controller(Some(
                probe.clone() as Arc<dyn ah_rest_server::dependencies::TaskController>
            ));
        let sock_path = tmp.path().join("agg.sock");
        let mut listener = IpcListener::bind(&sock_path).unwrap();
        let server = tokio::spawn(async move {
            let (stream, peer) = listener.accept_with_peer().await.unwrap();
            agg.handle_connection_from(stream, peer).await
        });
        let mut client = ah_ipc::connect(&sock_path).await.unwrap();
        for frame in [
            TaskManagerMessage::RegisterSession(RegisterSessionPayload {
                session_id: b"ses-victim".to_vec(),
                last_event_seq: 0,
            }),
            TaskManagerMessage::PtyData(b"spoofed".to_vec()),
            TaskManagerMessage::PtyResize((1, 1)),
            TaskManagerMessage::BacklogFloor(0),
            TaskManagerMessage::PtyExit(0),
            TaskManagerMessage::ExitStatus(0),
        ] {
            frame.write_to(&mut client).await.unwrap();
        }
        client.shutdown().await.ok();
        drop(client);
        let _ = tokio::time::timeout(Duration::from_secs(5), server).await;
        assert!(
            probe.published.lock().await.is_empty(),
            "an event producer must not write into a session's terminal stream"
        );
    }

    /// A recorder-control id is a path component for the controller's
    /// backlog and routes, so the opener gets the same traversal check as
    /// `RegisterSession`.
    #[tokio::test]
    async fn recorder_control_opener_rejects_unsafe_session_id() {
        let tmp = tempfile::tempdir().unwrap();
        let probe = Arc::new(RecorderControlProbe::default());
        let agg = RecordingAggregator::new(tmp.path().to_path_buf())
            .with_prompt_subscriber_controller(Some(
                probe.clone() as Arc<dyn ah_rest_server::dependencies::TaskController>
            ));
        let sock_path = tmp.path().join("agg.sock");
        let mut listener = IpcListener::bind(&sock_path).unwrap();
        let server = tokio::spawn(async move {
            let (stream, peer) = listener.accept_with_peer().await.unwrap();
            agg.handle_connection_from(stream, peer).await
        });
        let mut client = ah_ipc::connect(&sock_path).await.unwrap();
        TaskManagerMessage::RegisterRecorderControl(
            ah_core::task_manager_wire::RegisterRecorderControlPayload::new(
                "../escape",
                None,
                &ah_core::recorder_control::RecorderControlCapability::mint(),
            ),
        )
        .write_to(&mut client)
        .await
        .unwrap();
        let result = server.await.unwrap();
        assert!(
            result.is_err(),
            "an unsafe recorder-control id must be refused"
        );
        assert!(probe.senders.lock().await.is_empty());
    }

    /// Regression test for the path-traversal vulnerability where a
    /// process with access to `task_manager_sock` (e.g. a sandboxed
    /// agent that was forwarded the socket for session recording)
    /// could send `RegisterSession { session_id: "../../etc/foo" }`
    /// and cause the daemon to create/append AHR files outside the
    /// configured `recordings_dir`. The fix rejects the handshake at
    /// the wire boundary; this test exercises that rejection against
    /// the same path-traversal payloads `events_ahr_path` blocks
    /// downstream.
    #[tokio::test]
    async fn register_session_rejects_path_traversal_session_id() {
        let attacks: &[&[u8]] = &[
            b"../escape",
            b"/etc/passwd",
            b"..",
            b".",
            b"",
            b"a/b",
            b"with\0null",
        ];

        for attack in attacks {
            let tmp = tempfile::tempdir().unwrap();
            let recordings = tmp.path().join("recordings");
            std::fs::create_dir_all(&recordings).unwrap();
            let agg = RecordingAggregator::new(recordings.clone());

            let sock_path = tmp.path().join("agg.sock");
            let mut listener = IpcListener::bind(&sock_path).unwrap();

            let agg_clone = agg.clone();
            let server = tokio::spawn(async move {
                let (stream, peer) = listener.accept_with_peer().await.unwrap();
                agg_clone.handle_connection_from(stream, peer).await
            });

            let mut client = ah_ipc::connect(&sock_path).await.unwrap();
            TaskManagerMessage::RegisterSession(RegisterSessionPayload {
                session_id: attack.to_vec(),
                last_event_seq: 0,
            })
            .write_to(&mut client)
            .await
            .ok();
            // Send a follow-up event so a buggy server that DIDN'T
            // reject would actually try to materialize the AHR file
            // (any escape attempt would create files outside the
            // recordings dir on the host filesystem).
            let _ =
                TaskManagerMessage::SessionEvent(SessionEvent::status(SessionStatus::Running, 1))
                    .write_to(&mut client)
                    .await;
            client.shutdown().await.ok();
            drop(client);

            let result = server.await.unwrap();
            assert!(
                result.is_err(),
                "handle_connection must reject path-traversal session_id {:?}",
                String::from_utf8_lossy(attack)
            );

            drop(agg);

            // No AHR file should exist anywhere outside `recordings`.
            // We particularly check the most obvious escape target.
            let escape_candidate = tmp.path().join("escape").join("events.ahr");
            assert!(
                !escape_candidate.exists(),
                "wire-protocol attack with session_id {:?} created an escape file at {}",
                String::from_utf8_lossy(attack),
                escape_candidate.display()
            );
            let etc_passwd_neighbor = std::path::PathBuf::from("/etc/passwd").join("events.ahr");
            assert!(
                !etc_passwd_neighbor.exists(),
                "wire-protocol attack with session_id {:?} created an escape file at {}",
                String::from_utf8_lossy(attack),
                etc_passwd_neighbor.display()
            );
        }
    }

    #[tokio::test]
    async fn writes_session_events_after_register() {
        let tmp = tempfile::tempdir().unwrap();
        let agg = RecordingAggregator::new(tmp.path().to_path_buf());

        let sock_path = tmp.path().join("agg.sock");
        let mut listener = IpcListener::bind(&sock_path).unwrap();

        let agg_clone = agg.clone();
        let server = tokio::spawn(async move {
            let (stream, peer) = listener.accept_with_peer().await.unwrap();
            agg_clone.handle_connection_from(stream, peer).await
        });

        let mut client = ah_ipc::connect(&sock_path).await.unwrap();
        TaskManagerMessage::RegisterSession(RegisterSessionPayload {
            session_id: b"sess-A".to_vec(),
            last_event_seq: 0,
        })
        .write_to(&mut client)
        .await
        .unwrap();
        for ts in 1..=3u64 {
            let ev = SessionEvent::status(SessionStatus::Running, ts);
            TaskManagerMessage::SessionEvent(ev).write_to(&mut client).await.unwrap();
        }
        client.shutdown().await.ok();
        drop(client);

        server.await.unwrap().unwrap();

        // Drop the aggregator so the AHR writer flushes on Drop.
        drop(agg);

        let path = events_ahr_path(tmp.path(), "sess-A");
        let events = reconstruct_session_events(&path).unwrap();
        assert_eq!(events.len(), 3, "expected 3 events, got {}", events.len());
    }

    /// `specs/REST-Service/API.md` § "List Sessions", `failure_reason`: the
    /// text a non-zero agent exit becomes, with the signal named for a
    /// `128 + N` status and nothing for a successful exit.
    #[test]
    fn agent_exit_failure_reason_names_the_status_and_its_signal() {
        assert_eq!(agent_exit_failure_reason(0), None);
        assert_eq!(
            agent_exit_failure_reason(1).as_deref(),
            Some("agent exited with status 1")
        );
        assert_eq!(
            agent_exit_failure_reason(127).as_deref(),
            Some("agent exited with status 127")
        );
        // 128 itself is no signal (signal 0 does not exist).
        assert_eq!(
            agent_exit_failure_reason(128).as_deref(),
            Some("agent exited with status 128")
        );
        assert_eq!(
            agent_exit_failure_reason(u32::MAX).as_deref(),
            Some("agent ended without reporting an exit status")
        );
        // Past every signal number: a plain status, never a guess.
        assert_eq!(
            agent_exit_failure_reason(255).as_deref(),
            Some("agent exited with status 255")
        );
        #[cfg(unix)]
        for (signal, name) in [
            (libc::SIGINT, "SIGINT"),
            (libc::SIGKILL, "SIGKILL"),
            (libc::SIGSEGV, "SIGSEGV"),
            (libc::SIGTERM, "SIGTERM"),
            (libc::SIGUSR1, "SIGUSR1"),
        ] {
            let status = 128 + signal as u32;
            assert_eq!(
                agent_exit_failure_reason(status),
                Some(format!("agent exited with status {status} ({name})"))
            );
        }
        #[cfg(target_os = "linux")]
        assert_eq!(
            agent_exit_failure_reason(143).as_deref(),
            Some("agent exited with status 143 (SIGTERM)")
        );
    }

    /// The recorder's `ExitStatus` frame: a failed exit is persisted as the
    /// session's `error` event after its `[exit]` log line, which the session
    /// API reads as `failure_reason`; a successful one adds no error.
    #[tokio::test]
    async fn a_failed_exit_status_is_recorded_as_the_sessions_error() {
        let tmp = tempfile::tempdir().unwrap();
        let agg = RecordingAggregator::new(tmp.path().to_path_buf());
        let sock_path = tmp.path().join("agg.sock");
        let mut listener = IpcListener::bind(&sock_path).unwrap();
        let agg_clone = agg.clone();
        let server = tokio::spawn(async move {
            for _ in 0..2 {
                let (stream, peer) = listener.accept_with_peer().await.unwrap();
                agg_clone.handle_connection_from(stream, peer).await.unwrap();
            }
        });
        for (session_id, code) in [("sess-exit-ok", 0), ("sess-exit-term", 143)] {
            let mut client = ah_ipc::connect(&sock_path).await.unwrap();
            TaskManagerMessage::RegisterSession(RegisterSessionPayload {
                session_id: session_id.as_bytes().to_vec(),
                last_event_seq: 0,
            })
            .write_to(&mut client)
            .await
            .unwrap();
            TaskManagerMessage::ExitStatus(code).write_to(&mut client).await.unwrap();
            client.shutdown().await.ok();
            drop(client);
        }
        server.await.unwrap();
        drop(agg);

        let errors_of = |session_id: &str| -> Vec<String> {
            reconstruct_session_events(&events_ahr_path(tmp.path(), session_id))
                .unwrap()
                .iter()
                .filter_map(|event| match event {
                    SessionEvent::Error(error) => {
                        Some(String::from_utf8_lossy(&error.message).into_owned())
                    }
                    _ => None,
                })
                .collect()
        };
        assert!(errors_of("sess-exit-ok").is_empty());
        assert_eq!(
            errors_of("sess-exit-term"),
            vec![agent_exit_failure_reason(143).unwrap()]
        );
    }

    #[tokio::test]
    async fn local_recorder_indexes_events_ahr_in_database() {
        let mut log = TestLog::new("local-recorder-indexes-events-ahr-in-database");
        let tmp = tempfile::tempdir().unwrap();
        let recordings = tmp.path().join("recordings");
        std::fs::create_dir_all(&recordings).unwrap();
        let db_path = tmp.path().join("daemon.sqlite");
        let db_url = format!("sqlite:{}", db_path.display());
        let db = Database::open(&db_url, &Default::default())
            .await
            .expect("open local recording index test database");
        log.write(format!("db_url={db_url}"));
        log.write(format!("recordings_dir={}", recordings.display()));

        let agg = RecordingAggregator::with_uploader_and_recordings_index(
            recordings.clone(),
            None,
            None,
            Some(db.clone()),
        );

        let sock_path = tmp.path().join("agg.sock");
        let mut listener = IpcListener::bind(&sock_path).unwrap();

        let agg_clone = agg.clone();
        let server = tokio::spawn(async move {
            let (stream, peer) = listener.accept_with_peer().await.unwrap();
            agg_clone.handle_connection_from(stream, peer).await
        });

        let session_id = "sess-indexed";
        let mut client = ah_ipc::connect(&sock_path).await.unwrap();
        TaskManagerMessage::RegisterSession(RegisterSessionPayload {
            session_id: session_id.as_bytes().to_vec(),
            last_event_seq: 0,
        })
        .write_to(&mut client)
        .await
        .unwrap();
        TaskManagerMessage::SessionEvent(SessionEvent::status(SessionStatus::Running, 1))
            .write_to(&mut client)
            .await
            .unwrap();
        TaskManagerMessage::SessionEvent(SessionEvent::status(SessionStatus::Completed, 2))
            .write_to(&mut client)
            .await
            .unwrap();
        client.shutdown().await.ok();
        drop(client);

        server.await.unwrap().unwrap();
        drop(agg);

        let path = events_ahr_path(&recordings, session_id);
        let events = reconstruct_session_events(&path).unwrap();
        assert_eq!(events.len(), 2, "expected two local recording events");

        let store = RecordingsIndexStore::new(db.pool());
        let row = store
            .get(session_id)
            .await
            .expect("query recordings_index")
            .expect("local recorder should create recordings_index row");
        log.write(format!("recordings_index_row={row:?}"));
        assert_eq!(row.events_ahr_path, path.to_string_lossy().as_ref());
        assert_eq!(row.acknowledged_seq, events.len() as i64);
        assert!(
            !row.finalized,
            "terminal status must flush recording data without sealing the index row"
        );
        assert_eq!(row.final_event_seq, None);
        db.close().await;
    }

    // ---------------------------------------------------------------------
    // RA-M1a (`milestones/2026-11-25-Single-Instance-Work.milestones.org`):
    // the daemon batches its own writes. These run the real aggregator over
    // a real SQLite file database and real IPC sockets; nothing is mocked.
    // ---------------------------------------------------------------------

    use std::path::Path;

    /// A daemon database on disk, as the daemon opens it (WAL, the
    /// runtime pool's pragmas), and an aggregator indexing into it.
    async fn indexed_aggregator(
        tmp: &tempfile::TempDir,
    ) -> (RecordingAggregator, Database, PathBuf) {
        let recordings = tmp.path().join("recordings");
        std::fs::create_dir_all(&recordings).unwrap();
        let db_url = format!("sqlite:{}", tmp.path().join("daemon.sqlite").display());
        let db = Database::open(&db_url, &Default::default()).await.expect("open the daemon db");
        let agg = RecordingAggregator::with_uploader_and_recordings_index(
            recordings.clone(),
            None,
            None,
            Some(db.clone()),
        );
        (agg, db, recordings)
    }

    /// The live threads of SQLite connections of this process
    /// (`sqlx-sqlite-worker-N`, one per open connection), counted from
    /// `/proc/self/task`.
    #[cfg(target_os = "linux")]
    fn sqlite_connection_threads() -> usize {
        std::fs::read_dir("/proc/self/task")
            .map(|tasks| {
                tasks
                    .flatten()
                    .filter(|task| {
                        std::fs::read_to_string(task.path().join("comm"))
                            .is_ok_and(|name| name.starts_with("sqlx-sqlite-wor"))
                    })
                    .count()
            })
            .unwrap_or(0)
    }

    /// The daemon's connection storm on macOS (issue
    /// 2026-12-01-the-daemon-on-macos-spins...): one task per recorded event
    /// each waited on the pool, and the daemon held thousands of SQLite
    /// connections. A burst of marks from many sessions must open no more
    /// connections than the pool's bound, however many marks arrive.
    #[cfg(target_os = "linux")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_burst_of_marks_opens_no_more_connections_than_the_pool_bound() {
        let tmp = tempfile::tempdir().unwrap();
        let (_agg, db, _recordings) = indexed_aggregator(&tmp).await;
        let updater = RecordingIndexUpdater::new(db.clone(), tmp.path().join("recordings"));
        let before = sqlite_connection_threads();
        let peak = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let sampler = {
            let peak = Arc::clone(&peak);
            tokio::spawn(async move {
                loop {
                    peak.fetch_max(
                        sqlite_connection_threads(),
                        std::sync::atomic::Ordering::Relaxed,
                    );
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }
            })
        };
        // 40 sessions, 250 marks each, all at once.
        let mut senders = Vec::new();
        for session in 0..40 {
            let updater = updater.clone();
            senders.push(tokio::spawn(async move {
                for seq in 1..=250u64 {
                    updater.mark(&format!("burst-{session}"), seq);
                    if seq % 25 == 0 {
                        tokio::task::yield_now().await;
                    }
                }
            }));
        }
        for sender in senders {
            sender.await.unwrap();
        }
        updater.settled_for_tests().await;
        sampler.abort();
        // The runtime pool (at most 10 with the default config) and the read
        // pool (4), plus the migration and probe connections of the open,
        // already counted in `before`.
        let opened = peak.load(std::sync::atomic::Ordering::Relaxed).saturating_sub(before);
        assert!(
            opened <= 14,
            "{opened} SQLite connection threads were opened for a burst of marks (before: {before})"
        );
        db.close().await;
    }

    /// Accept recorder connections on `sock_path` for as long as the test
    /// runs, each served by `agg` as the daemon serves them.
    fn serve_recorders(agg: &RecordingAggregator, sock_path: &Path) -> tokio::task::JoinHandle<()> {
        let mut listener = IpcListener::bind(sock_path).unwrap();
        let agg = agg.clone();
        tokio::spawn(async move {
            while let Ok((stream, peer)) = listener.accept_with_peer().await {
                let agg = agg.clone();
                tokio::spawn(async move {
                    let _ = agg.handle_connection_from(stream, peer).await;
                });
            }
        })
    }

    /// A recorder's connection: registered, and its session reported running.
    async fn connect_recorder(sock_path: &Path, session_id: &str) -> BoxedIpcStream {
        let mut client = ah_ipc::connect(sock_path).await.unwrap();
        TaskManagerMessage::RegisterSession(RegisterSessionPayload {
            session_id: session_id.as_bytes().to_vec(),
            last_event_seq: 0,
        })
        .write_to(&mut client)
        .await
        .unwrap();
        TaskManagerMessage::SessionEvent(SessionEvent::status(SessionStatus::Running, 1))
            .write_to(&mut client)
            .await
            .unwrap();
        client
    }

    /// The checkpoint report a runner publishes
    /// (`ah_agent_activity::CheckpointPublisher`): safe since `holds_since`.
    fn checkpoint_report(holds_since: u64, at: u64) -> SessionEvent {
        SessionEvent::session_activity_observation(
            ah_agent_activity::CHECKPOINT_EVENT,
            serde_json::json!({"safe": true, "blockers": [], "holds_since": holds_since})
                .to_string(),
            at,
        )
    }

    /// Poll `done` every 5 ms for up to 10 s.
    async fn eventually(what: &str, mut done: impl FnMut() -> bool) {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !done() {
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for {what}"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    fn checkpoint_events_of(path: &Path) -> Vec<(u64, ah_agent_activity::CheckpointReport)> {
        reconstruct_session_events(path)
            .unwrap()
            .into_iter()
            .filter_map(|event| match event {
                SessionEvent::SessionActivityObservation(o)
                    if o.name == ah_agent_activity::CHECKPOINT_EVENT.as_bytes() =>
                {
                    ah_agent_activity::CheckpointReport::from_payload(&o.payload)
                        .map(|report| (o.timestamp, report))
                }
                _ => None,
            })
            .collect()
    }

    /// RA-M1a verification `idle_sessions_cost_the_daemon_no_commits`: 20 idle
    /// recorders that keep repeating their unchanged checkpoint report (a
    /// minute of 15 s heartbeats each) cause no database commit and no
    /// recording append after their start, and stay live in the daemon, which
    /// holds each heartbeat's time in memory.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn idle_sessions_cost_the_daemon_no_commits() {
        let mut log = TestLog::new("idle-sessions-cost-the-daemon-no-commits");
        let tmp = tempfile::tempdir().unwrap();
        let (agg, db, recordings) = indexed_aggregator(&tmp).await;
        let liveness = CheckpointLiveness::default();
        let agg = agg.with_checkpoint_liveness(liveness.clone());
        let sock_path = tmp.path().join("agg.sock");
        let server = serve_recorders(&agg, &sock_path);

        const SESSIONS: usize = 20;
        const START: u64 = 1_800_000_000_000;
        let ids: Vec<String> = (0..SESSIONS).map(|n| format!("sess-idle-{n:02}")).collect();
        let mut clients = Vec::new();
        for id in &ids {
            let mut client = connect_recorder(&sock_path, id).await;
            // The runner's first report: a change, so it is recorded.
            TaskManagerMessage::SessionEvent(checkpoint_report(START, START))
                .write_to(&mut client)
                .await
                .unwrap();
            clients.push(client);
        }
        eventually("every first report", || {
            ids.iter().all(|id| liveness.reported_at(id) == Some(START))
        })
        .await;
        let index = agg.inner.recordings_index.as_ref().unwrap();
        index.settled_for_tests().await;
        let commits_at_start = db.hwm_group_commits();
        let sizes = |ids: &[String]| -> Vec<u64> {
            ids.iter()
                .map(|id| std::fs::metadata(events_ahr_path(&recordings, id)).unwrap().len())
                .collect()
        };
        let sizes_at_start = sizes(&ids);
        log.write(format!("commits_at_start={commits_at_start}"));
        for id in &ids {
            let row = RecordingsIndexStore::new(db.pool()).get(id).await.unwrap().unwrap();
            assert_eq!(
                row.acknowledged_seq, 2,
                "{id}: the running status and the first report"
            );
        }

        // A minute of idleness: four unchanged heartbeats from each runner.
        let last_beat = START + 4 * ah_agent_activity::HEARTBEAT_MS;
        for beat in 1..=4 {
            let at = START + beat * ah_agent_activity::HEARTBEAT_MS;
            for client in &mut clients {
                TaskManagerMessage::SessionEvent(checkpoint_report(START, at))
                    .write_to(client)
                    .await
                    .unwrap();
            }
        }
        eventually("every heartbeat noted", || {
            ids.iter().all(|id| liveness.reported_at(id) == Some(last_beat))
        })
        .await;
        index.settled_for_tests().await;
        let commits_idle = db.hwm_group_commits() - commits_at_start;
        log.write(format!("commits_while_idle={commits_idle}"));
        log.write(format!("breakdown={:?}", db.hwm_commit_breakdown()));
        assert_eq!(commits_idle, 0, "idle heartbeats must not commit");
        assert_eq!(
            sizes(&ids),
            sizes_at_start,
            "idle heartbeats must not append"
        );
        for id in &ids {
            assert!(agg.session_has_active_connection(id), "{id} is still live");
        }

        // The recorders leave: each one's latest heartbeat is recorded once.
        for client in &mut clients {
            client.shutdown().await.ok();
        }
        drop(clients);
        eventually("every disconnect", || {
            ids.iter().all(|id| !agg.session_has_active_connection(id))
        })
        .await;
        for id in &ids {
            let reports = checkpoint_events_of(&events_ahr_path(&recordings, id));
            let times: Vec<u64> = reports.iter().map(|(at, _)| *at).collect();
            assert_eq!(
                times,
                vec![START, last_beat],
                "{id}: the change and the last beat"
            );
            assert!(reports.iter().all(|(_, r)| r.holds_since == Some(START)));
            assert_eq!(
                liveness.reported_at(id),
                None,
                "an ended session is forgotten"
            );
        }
        server.abort();
        db.close().await;
    }

    /// RA-M1a verification `checkpoint_holds_since_survives_a_daemon_restart`:
    /// a runner's checkpoint holds for 30 s (two unrecorded heartbeats); the
    /// daemon shuts down while the recorder is still connected; what the next
    /// daemon reads from the recording is the same `holds_since`, reported as
    /// recently as the last heartbeat, so the upgrade decision sees a fresh,
    /// reached checkpoint.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn checkpoint_holds_since_survives_a_daemon_restart() {
        let tmp = tempfile::tempdir().unwrap();
        let (agg, db, recordings) = indexed_aggregator(&tmp).await;
        let liveness = CheckpointLiveness::default();
        let agg = agg.with_checkpoint_liveness(liveness.clone());
        let sock_path = tmp.path().join("agg.sock");
        let server = serve_recorders(&agg, &sock_path);
        let session_id = "sess-held";
        const HOLDS_SINCE: u64 = 1_800_000_000_000;
        let last_beat = HOLDS_SINCE + 2 * ah_agent_activity::HEARTBEAT_MS;
        let mut client = connect_recorder(&sock_path, session_id).await;
        for at in [
            HOLDS_SINCE,
            HOLDS_SINCE + ah_agent_activity::HEARTBEAT_MS,
            last_beat,
        ] {
            TaskManagerMessage::SessionEvent(checkpoint_report(HOLDS_SINCE, at))
                .write_to(&mut client)
                .await
                .unwrap();
        }
        eventually("the last heartbeat", || {
            liveness.reported_at(session_id) == Some(last_beat)
        })
        .await;
        let path = events_ahr_path(&recordings, session_id);
        assert_eq!(
            checkpoint_events_of(&path).len(),
            1,
            "the heartbeats are held in memory"
        );

        // The daemon shuts down (its recorder still connected), then a new one
        // starts over the same recordings.
        agg.begin_shutdown();
        server.abort();
        drop(client);
        let reports = checkpoint_events_of(&path);
        let (reported_at, latest) = reports.last().cloned().expect("a recorded report");
        assert_eq!(
            reports.len(),
            2,
            "the change and the shutdown's record of the last beat"
        );
        assert_eq!(latest.holds_since, Some(HOLDS_SINCE));
        assert_eq!(reported_at, last_beat);
        // Held for 30 s, past the quiet period: a second after the last
        // heartbeat the next daemon reads the checkpoint as reached, not stale.
        assert!(latest.at(reported_at).reached(last_beat + 1_000));
        drop(agg);
        let restarted = RecordingAggregator::with_uploader_and_recordings_index(
            recordings.clone(),
            None,
            None,
            Some(db.clone()),
        );
        restarted.begin_shutdown();
        assert_eq!(
            checkpoint_events_of(&path).len(),
            2,
            "a restart records nothing again"
        );
        db.close().await;
    }

    /// RA-M1a verification `a_full_session_queue_slows_its_recorder_and_drops_nothing`,
    /// in the form the plan's verifier agreed (2026-11-25): the index marks of
    /// one session coalesce, so its queue is one pending mark and the recorder
    /// needs no backpressure. With the writer held, 10,000 events are all
    /// recorded in order, the daemon runs one writer for the session and a
    /// bounded number of tasks, and once the writer resumes the index holds
    /// the last mark. A writer that went idle and exited is started again by
    /// the next event.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_full_session_queue_slows_its_recorder_and_drops_nothing() {
        let mut log = TestLog::new("a-full-session-queue-drops-nothing");
        let tmp = tempfile::tempdir().unwrap();
        let (agg, db, recordings) = indexed_aggregator(&tmp).await;
        let sock_path = tmp.path().join("agg.sock");
        let server = serve_recorders(&agg, &sock_path);
        let session_id = "sess-burst";
        let index = agg.inner.recordings_index.clone().unwrap();
        let tasks = tokio::runtime::Handle::current().metrics();
        let tasks_before = tasks.num_alive_tasks();

        let mut client = connect_recorder(&sock_path, session_id).await;
        eventually("the running status", || {
            agg.current_session_event_count(session_id) == 1
        })
        .await;
        index.settled_for_tests().await;
        index.pause_for_tests(true);
        const EVENTS: u64 = 10_000;
        let mut max_tasks = 0;
        let mut max_writers = 0;
        for n in 0..EVENTS {
            let event = SessionEvent::log(SessionLogLevel::Info, format!("event {n}"), None, n);
            TaskManagerMessage::SessionEvent(event).write_to(&mut client).await.unwrap();
            if n % 500 == 0 {
                max_tasks = max_tasks.max(tasks.num_alive_tasks());
                max_writers = max_writers.max(index.running_writers_for_tests());
            }
        }
        let total = EVENTS + 1;
        eventually("every event recorded", || {
            max_tasks = max_tasks.max(tasks.num_alive_tasks());
            agg.current_session_event_count(session_id) == total
        })
        .await;
        log.write(format!(
            "tasks_before={tasks_before} max_tasks={max_tasks} max_writers={max_writers}"
        ));
        assert!(
            max_writers <= 1,
            "one writer per session, saw {max_writers}"
        );
        assert!(
            max_tasks <= tasks_before + 8,
            "the daemon's tasks stay bounded: {tasks_before} before, {max_tasks} at most"
        );
        let row = RecordingsIndexStore::new(db.pool()).get(session_id).await.unwrap().unwrap();
        assert!(
            row.acknowledged_seq < total as i64,
            "the held writer has not written the burst"
        );

        index.pause_for_tests(false);
        index.settled_for_tests().await;
        let row = RecordingsIndexStore::new(db.pool()).get(session_id).await.unwrap().unwrap();
        assert_eq!(
            row.acknowledged_seq, total as i64,
            "the index holds the last mark"
        );
        assert_eq!(
            index.running_writers_for_tests(),
            0,
            "the idle writer has exited"
        );
        let commits_after_burst = db.hwm_group_commits();

        // A later event starts the session's writer again.
        for n in 0..5 {
            let event = SessionEvent::log(SessionLogLevel::Info, format!("later {n}"), None, n);
            TaskManagerMessage::SessionEvent(event).write_to(&mut client).await.unwrap();
        }
        eventually("the later events", || {
            agg.current_session_event_count(session_id) == total + 5
        })
        .await;
        index.settled_for_tests().await;
        let row = RecordingsIndexStore::new(db.pool()).get(session_id).await.unwrap().unwrap();
        assert_eq!(row.acknowledged_seq, (total + 5) as i64);
        log.write(format!(
            "commits_after_burst={commits_after_burst} commits_total={}",
            db.hwm_group_commits()
        ));

        // Every event is in the recording, in order.
        let messages: Vec<String> =
            reconstruct_session_events(&events_ahr_path(&recordings, session_id))
                .unwrap()
                .into_iter()
                .filter_map(|event| match event {
                    SessionEvent::Log(log) => {
                        Some(String::from_utf8_lossy(&log.message).into_owned())
                    }
                    _ => None,
                })
                .collect();
        let expected: Vec<String> = (0..EVENTS)
            .map(|n| format!("event {n}"))
            .chain((0..5).map(|n| format!("later {n}")))
            .collect();
        assert_eq!(messages, expected);
        client.shutdown().await.ok();
        server.abort();
        db.close().await;
    }

    /// The daemon's database checkpoints its WAL off the request path: the
    /// daemon builds its REST dependencies with
    /// `DefaultServerDependencies::build`, which starts
    /// `Database::spawn_wal_checkpointer`, and its runtime pool keeps
    /// `synchronous=FULL` with `wal_autocheckpoint` raised to 4,000 pages
    /// (HHP-M5). Pinned here against the handle the aggregator writes through.
    #[tokio::test]
    async fn the_daemon_database_keeps_full_sync_and_checkpoints_off_path() {
        let tmp = tempfile::tempdir().unwrap();
        let (_agg, db, _) = indexed_aggregator(&tmp).await;
        let synchronous: i64 =
            sqlx::query_scalar("PRAGMA synchronous").fetch_one(db.pool()).await.unwrap();
        assert_eq!(synchronous, 2, "synchronous=FULL");
        let autocheckpoint: i64 = sqlx::query_scalar("PRAGMA wal_autocheckpoint")
            .fetch_one(db.pool())
            .await
            .unwrap();
        assert_eq!(autocheckpoint, 4_000);
        assert!(db.spawn_wal_checkpointer(Duration::from_secs(5)).is_some());
        db.close().await;
    }

    #[tokio::test]
    async fn closed_running_recorder_is_marked_interrupted_after_grace() {
        let tmp = tempfile::tempdir().unwrap();
        let agg = RecordingAggregator::with_disconnect_grace_for_tests(
            tmp.path().to_path_buf(),
            Duration::from_millis(10),
        );

        let sock_path = tmp.path().join("agg.sock");
        let mut listener = IpcListener::bind(&sock_path).unwrap();

        let agg_clone = agg.clone();
        let server = tokio::spawn(async move {
            let (stream, peer) = listener.accept_with_peer().await.unwrap();
            agg_clone.handle_connection_from(stream, peer).await
        });

        let mut client = ah_ipc::connect(&sock_path).await.unwrap();
        TaskManagerMessage::RegisterSession(RegisterSessionPayload {
            session_id: b"sess-stale".to_vec(),
            last_event_seq: 0,
        })
        .write_to(&mut client)
        .await
        .unwrap();
        TaskManagerMessage::SessionEvent(SessionEvent::status(SessionStatus::Running, 1))
            .write_to(&mut client)
            .await
            .unwrap();
        client.shutdown().await.ok();
        drop(client);

        server.await.unwrap().unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;

        let path = events_ahr_path(tmp.path(), "sess-stale");
        let events = reconstruct_session_events(&path).unwrap();
        let statuses = events
            .iter()
            .filter_map(|event| match event {
                SessionEvent::Status(status) => Some(status.status.clone()),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(
            statuses,
            vec![SessionStatus::Running, SessionStatus::Interrupted],
            "closing a recorder with no terminal status must not leave a forever-running legacy session"
        );
    }

    /// NI-OD5 (S3): an operator's stop writes the row `stopped` and ends
    /// the recorder, which can go without reporting a terminal status (the
    /// stop escalated to a kill). The disconnect marker must not then append
    /// `interrupted`: it would be later than the row's end, and the session
    /// view, which lets a status event newer than a terminal row's end
    /// decide, would relabel the operator's stop as a lost execution. A row
    /// the store holds `stopped` or `cancelled` gets no marker, nor (NI-M7
    /// (1)) one that reads `stopping`, a stop in progress; a `running` one
    /// still does. Real SQLite (in memory) as the daemon database.
    ///
    /// @tag session-lifecycle
    /// @spec specs/Session-Activity-States.md#a-stop-or-a-lost-execution-does-not-end-a-session
    #[tokio::test]
    async fn test_ni_od5_the_disconnect_marker_keeps_an_operators_stop() {
        let tmp = tempfile::tempdir().unwrap();
        let db = ah_local_db::Database::open_in_memory().await.unwrap();
        let tenant = ah_local_db::TenantContext::default();
        let sessions = ah_local_db::SessionStore::new(db.pool(), &tenant);
        for (id, row_status) in [
            ("sess-op-stopped", "stopped"),
            ("sess-op-cancelled", "cancelled"),
            ("sess-op-stopping", "stopping"),
            ("sess-lost", "running"),
        ] {
            let mut record =
                ah_local_db::SessionRecord::new(id, row_status, "2026-11-10T00:00:00Z");
            if !matches!(row_status, "running" | "stopping") {
                record.ended_at = Some("2026-11-10T00:01:00Z".to_string());
            }
            sessions.insert(&record).await.unwrap();
        }
        let agg = RecordingAggregator::with_recordings_index_and_graces_for_tests(
            tmp.path().to_path_buf(),
            Some(db.clone()),
            Duration::from_millis(10),
            Duration::from_secs(3600),
        );
        let sock_path = tmp.path().join("agg.sock");
        let mut listener = IpcListener::bind(&sock_path).unwrap();

        for (id, expected) in [
            ("sess-op-stopped", vec![SessionStatus::Running]),
            ("sess-op-cancelled", vec![SessionStatus::Running]),
            ("sess-op-stopping", vec![SessionStatus::Running]),
            (
                "sess-lost",
                vec![SessionStatus::Running, SessionStatus::Interrupted],
            ),
        ] {
            let agg_clone = agg.clone();
            let accept = listener.accept_with_peer();
            let mut client = ah_ipc::connect(&sock_path).await.unwrap();
            let (stream, peer) = accept.await.unwrap();
            let server =
                tokio::spawn(async move { agg_clone.handle_connection_from(stream, peer).await });
            TaskManagerMessage::RegisterSession(RegisterSessionPayload {
                session_id: id.as_bytes().to_vec(),
                last_event_seq: 0,
            })
            .write_to(&mut client)
            .await
            .unwrap();
            TaskManagerMessage::SessionEvent(SessionEvent::status(SessionStatus::Running, 1))
                .write_to(&mut client)
                .await
                .unwrap();
            client.shutdown().await.ok();
            drop(client);
            server.await.unwrap().unwrap();
            tokio::time::sleep(Duration::from_millis(100)).await;

            let events = reconstruct_session_events(&events_ahr_path(tmp.path(), id)).unwrap();
            let statuses = events
                .iter()
                .filter_map(|event| match event {
                    SessionEvent::Status(status) => Some(status.status.clone()),
                    _ => None,
                })
                .collect::<Vec<_>>();
            assert_eq!(statuses, expected, "{id}");
        }
        assert_eq!(
            sessions.get("sess-op-stopped").await.unwrap().unwrap().status,
            "stopped",
            "the operator's row is kept"
        );
    }

    /// A session whose recorder is lost (the wrapper was killed: the OOM
    /// killer, a `kill -9`) ends in the daemon database too, so the name it
    /// held is free for the next launch (`specs/Session-Handles.md` SH-AREQ5:
    /// "a session that has ended releases its handle").
    ///
    /// The disconnect marker appended `interrupted` to the recording, which
    /// `ah session list` shows, but left the row `running`. A handle is held
    /// while its session's row is not terminal, so relaunching under the same
    /// `--name` was refused ("held by live session ...") until the operator
    /// passed `--replace`. Real SQLite (in memory) as the daemon database.
    ///
    /// @tag session-lifecycle
    /// @spec specs/Session-Handles.md#sh-areq5-a-name-is-unique-among-the-live-sessions-of-its-scope
    #[tokio::test]
    async fn a_session_whose_recorder_is_lost_frees_its_name_for_the_next_launch() {
        let tmp = tempfile::tempdir().unwrap();
        let db = ah_local_db::Database::open_in_memory().await.unwrap();
        let tenant = ah_local_db::TenantContext::default();
        let sessions = ah_local_db::SessionStore::new(db.pool(), &tenant);
        let named = |id: &str| {
            let mut record = ah_local_db::SessionRecord::new(id, "running", "2026-11-16T00:00:00Z");
            record.runtime_config = Some(
                serde_json::json!({ "workspace": { "host": "test-host" }, "session_name": "rp1" })
                    .to_string(),
            );
            record
        };
        sessions.insert(&named("sess-killed")).await.unwrap();

        let agg = RecordingAggregator::with_recordings_index_and_graces_for_tests(
            tmp.path().to_path_buf(),
            Some(db.clone()),
            Duration::from_millis(10),
            Duration::from_secs(3600),
        );
        let sock_path = tmp.path().join("agg.sock");
        let mut listener = IpcListener::bind(&sock_path).unwrap();
        let agg_clone = agg.clone();
        let accept = listener.accept_with_peer();
        let mut client = ah_ipc::connect(&sock_path).await.unwrap();
        let (stream, peer) = accept.await.unwrap();
        let server =
            tokio::spawn(async move { agg_clone.handle_connection_from(stream, peer).await });
        TaskManagerMessage::RegisterSession(RegisterSessionPayload {
            session_id: b"sess-killed".to_vec(),
            last_event_seq: 0,
        })
        .write_to(&mut client)
        .await
        .unwrap();
        TaskManagerMessage::SessionEvent(SessionEvent::status(SessionStatus::Running, 1))
            .write_to(&mut client)
            .await
            .unwrap();
        // The recorder dies: its connection closes with no terminal status.
        drop(client);
        server.await.unwrap().unwrap();

        // The marker runs after the 10 ms grace; poll for the row's end.
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let row = loop {
            let row = sessions.get("sess-killed").await.unwrap().unwrap();
            if row.status != "running" || std::time::Instant::now() > deadline {
                break row;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        assert_eq!(
            row.status, "interrupted",
            "the lost recorder's session must end in the daemon database, not only in its recording"
        );
        assert!(
            row.ended_at.is_some(),
            "the ended row records when it ended"
        );

        // The next launch under the same name is not refused.
        sessions
            .insert(&named("sess-relaunched"))
            .await
            .expect("the name of a session whose recorder was lost is free for the next launch");
    }

    /// A recorder whose connections closed but whose process still runs (its
    /// control link backs off for seconds before it reconnects, longer than
    /// the marker's grace) keeps its session's row and name: the marker is
    /// not revived when that recorder returns, so ending the row would free
    /// the name of a session that runs on (`specs/Session-Handles.md`
    /// SH-AREQ5). The recorded recorder process is this test's own, alive.
    /// Real SQLite (in memory) as the daemon database.
    ///
    /// @tag session-lifecycle
    /// @spec specs/Session-Handles.md#sh-areq5-a-name-is-unique-among-the-live-sessions-of-its-scope
    #[tokio::test]
    async fn a_disconnected_recorder_that_still_runs_keeps_its_session_s_name() {
        let tmp = tempfile::tempdir().unwrap();
        let db = ah_local_db::Database::open_in_memory().await.unwrap();
        let tenant = ah_local_db::TenantContext::default();
        let sessions = ah_local_db::SessionStore::new(db.pool(), &tenant);
        let named = |id: &str| {
            let mut record = ah_local_db::SessionRecord::new(id, "running", "2026-11-16T00:00:00Z");
            record.runtime_config = Some(
                serde_json::json!({ "workspace": { "host": "test-host" }, "session_name": "rp2" })
                    .to_string(),
            );
            record
        };
        sessions.insert(&named("sess-reconnecting")).await.unwrap();
        crate::session_adoption::record_recorder_process(
            tmp.path(),
            "sess-reconnecting",
            std::process::id(),
        )
        .unwrap();

        let agg = RecordingAggregator::with_recordings_index_and_graces_for_tests(
            tmp.path().to_path_buf(),
            Some(db.clone()),
            Duration::from_millis(10),
            Duration::from_secs(3600),
        );
        let sock_path = tmp.path().join("agg.sock");
        let mut listener = IpcListener::bind(&sock_path).unwrap();
        let agg_clone = agg.clone();
        let accept = listener.accept_with_peer();
        let mut client = ah_ipc::connect(&sock_path).await.unwrap();
        let (stream, peer) = accept.await.unwrap();
        let server =
            tokio::spawn(async move { agg_clone.handle_connection_from(stream, peer).await });
        TaskManagerMessage::RegisterSession(RegisterSessionPayload {
            session_id: b"sess-reconnecting".to_vec(),
            last_event_seq: 0,
        })
        .write_to(&mut client)
        .await
        .unwrap();
        TaskManagerMessage::SessionEvent(SessionEvent::status(SessionStatus::Running, 1))
            .write_to(&mut client)
            .await
            .unwrap();
        drop(client);
        server.await.unwrap().unwrap();

        // Wait until the marker has run: it appends `interrupted` to the
        // recording, and decides the row in the same pass.
        let events_path = events_ahr_path(tmp.path(), "sess-reconnecting");
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            let marked = reconstruct_session_events(&events_path).is_ok_and(|events| {
                events.iter().any(|event| {
                    matches!(event, SessionEvent::Status(status)
                        if status.status == SessionStatus::Interrupted)
                })
            });
            assert!(std::time::Instant::now() < deadline, "the marker never ran");
            if marked {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;

        assert_eq!(
            sessions.get("sess-reconnecting").await.unwrap().unwrap().status,
            "running",
            "a recorder that still runs may reconnect: its session's row is kept"
        );
        sessions
            .insert(&named("sess-second"))
            .await
            .expect_err("the name stays held while its session's recorder runs");
    }

    /// NI-OD5: a recorder whose connection fails with a read error rather
    /// than a clean EOF (a reset, a corrupt frame) also disconnected without
    /// a final status, so its execution was lost: the marker appends
    /// `interrupted`, not `failed`, which would end the session. A row that
    /// holds an operator's `stopped` / `cancelled` still gets no marker. The
    /// read error is a well-formed length prefix around a body no
    /// `TaskManagerMessage` decodes from (`InvalidData`), which the loop
    /// reads exactly as it reads a reset. Real SQLite (in memory) as the
    /// daemon database.
    ///
    /// @tag session-lifecycle
    /// @spec specs/Session-Activity-States.md#a-stop-or-a-lost-execution-does-not-end-a-session
    #[tokio::test]
    async fn test_ni_od5_a_recorder_lost_to_a_read_error_is_interrupted() {
        let tmp = tempfile::tempdir().unwrap();
        let db = ah_local_db::Database::open_in_memory().await.unwrap();
        let tenant = ah_local_db::TenantContext::default();
        let sessions = ah_local_db::SessionStore::new(db.pool(), &tenant);
        for (id, row_status) in [
            ("sess-read-error-lost", "running"),
            ("sess-read-error-op-stopped", "stopped"),
            ("sess-read-error-op-cancelled", "cancelled"),
        ] {
            let mut record =
                ah_local_db::SessionRecord::new(id, row_status, "2026-11-10T00:00:00Z");
            if row_status != "running" {
                record.ended_at = Some("2026-11-10T00:01:00Z".to_string());
            }
            sessions.insert(&record).await.unwrap();
        }
        let agg = RecordingAggregator::with_recordings_index_and_graces_for_tests(
            tmp.path().to_path_buf(),
            Some(db.clone()),
            Duration::from_millis(10),
            Duration::from_secs(3600),
        );
        let sock_path = tmp.path().join("agg.sock");
        let mut listener = IpcListener::bind(&sock_path).unwrap();

        for (id, expected) in [
            (
                "sess-read-error-lost",
                vec![SessionStatus::Running, SessionStatus::Interrupted],
            ),
            ("sess-read-error-op-stopped", vec![SessionStatus::Running]),
            ("sess-read-error-op-cancelled", vec![SessionStatus::Running]),
        ] {
            let agg_clone = agg.clone();
            let accept = listener.accept_with_peer();
            let mut client = ah_ipc::connect(&sock_path).await.unwrap();
            let (stream, peer) = accept.await.unwrap();
            let server =
                tokio::spawn(async move { agg_clone.handle_connection_from(stream, peer).await });
            TaskManagerMessage::RegisterSession(RegisterSessionPayload {
                session_id: id.as_bytes().to_vec(),
                last_event_seq: 0,
            })
            .write_to(&mut client)
            .await
            .unwrap();
            TaskManagerMessage::SessionEvent(SessionEvent::status(SessionStatus::Running, 1))
                .write_to(&mut client)
                .await
                .unwrap();
            // A frame whose body decodes to no message: a read error that is
            // not an EOF.
            client.write_all(&4u32.to_le_bytes()).await.unwrap();
            client.write_all(&[0xff; 4]).await.unwrap();
            client.flush().await.ok();
            client.shutdown().await.ok();
            drop(client);
            server.await.unwrap().unwrap();
            tokio::time::sleep(Duration::from_millis(100)).await;

            let events = reconstruct_session_events(&events_ahr_path(tmp.path(), id)).unwrap();
            let statuses = events
                .iter()
                .filter_map(|event| match event {
                    SessionEvent::Status(status) => Some(status.status.clone()),
                    _ => None,
                })
                .collect::<Vec<_>>();
            assert_eq!(statuses, expected, "{id}");
        }
    }

    /// A client numbers an event when it queues it, before any send, so a
    /// runner can read which numbers are spent while a flush is stalled; the
    /// number continues from the runner this one replaces.
    #[tokio::test]
    async fn a_client_numbers_an_event_when_it_queues_it() {
        let tmp = tempfile::tempdir().unwrap();
        let mut client = DaemonSessionClient::open_for_tests(
            "sess-numbering".to_string(),
            tmp.path().join("daemon.pid"),
            tmp.path().join("daemon.sock"),
            |_opts| Box::pin(async { Ok(()) }),
        );
        let event = |n: u64| SessionEvent::status(SessionStatus::Running, n);
        assert_eq!(client.last_assigned_seq(), 0);
        assert_eq!(client.enqueue(event(1)), 1);
        assert_eq!(client.enqueue(event(2)), 2);
        assert_eq!(client.last_assigned_seq(), 2, "numbered with nothing sent");
        client.continue_from(10);
        assert_eq!(
            client.enqueue(event(3)),
            11,
            "the successor continues after 10"
        );
    }

    /// What a runner told the daemon about an upgrade is kept while the session
    /// lives and freed when it ends (a terminal status, or the marker the daemon
    /// writes for a recorder that vanished), so the map does not grow by one
    /// entry per session for the daemon's lifetime.
    #[tokio::test]
    async fn the_upgrade_frames_of_a_session_are_freed_when_it_ends() {
        use ah_core::task_manager_wire::{RunnerReplacingPayload, UpgradePreparedPayload};
        let tmp = tempfile::tempdir().unwrap();
        let agg = RecordingAggregator::with_disconnect_grace_for_tests(
            tmp.path().to_path_buf(),
            Duration::from_millis(10),
        );
        let sock_path = tmp.path().join("agg.sock");
        let mut listener = IpcListener::bind(&sock_path).unwrap();
        let agg_clone = agg.clone();
        let server = tokio::spawn(async move {
            for _ in 0..2 {
                let (stream, peer) = listener.accept_with_peer().await.unwrap();
                agg_clone.handle_connection_from(stream, peer).await.unwrap();
            }
        });

        for (session_id, terminal) in [
            ("sess-completed", Some(SessionStatus::Completed)),
            ("sess-vanished", None),
        ] {
            let mut client = ah_ipc::connect(&sock_path).await.unwrap();
            TaskManagerMessage::RegisterSession(RegisterSessionPayload {
                session_id: session_id.as_bytes().to_vec(),
                last_event_seq: 0,
            })
            .write_to(&mut client)
            .await
            .unwrap();
            TaskManagerMessage::SessionEvent(SessionEvent::status(SessionStatus::Running, 1))
                .write_to(&mut client)
                .await
                .unwrap();
            TaskManagerMessage::UpgradePrepared(UpgradePreparedPayload::fenced())
                .write_to(&mut client)
                .await
                .unwrap();
            TaskManagerMessage::RunnerReplacing(RunnerReplacingPayload::upgrade(1, "1", "2"))
                .write_to(&mut client)
                .await
                .unwrap();
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            while agg.upgrade_frames().get(session_id).is_none_or(|f| f.replacing.is_none()) {
                assert!(
                    std::time::Instant::now() < deadline,
                    "{session_id}: frames never noted"
                );
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            if let Some(status) = terminal {
                TaskManagerMessage::SessionEvent(SessionEvent::status(status, 2))
                    .write_to(&mut client)
                    .await
                    .unwrap();
            }
            client.shutdown().await.ok();
            drop(client);
            // The grace of the marker is 10 ms; the entry goes at the latest then.
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            while agg.upgrade_frames().get(session_id).is_some() {
                assert!(
                    std::time::Instant::now() < deadline,
                    "{session_id}: the frames of an ended session are still held"
                );
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
        server.await.unwrap();
    }

    /// The descriptors this process holds open on `path`, from
    /// `/proc/self/fd`.
    #[cfg(target_os = "linux")]
    fn open_descriptors_on(path: &std::path::Path) -> usize {
        let target = path.canonicalize().expect("canonicalize the recording");
        std::fs::read_dir("/proc/self/fd")
            .expect("list /proc/self/fd")
            .flatten()
            .filter(|entry| std::fs::read_link(entry.path()).is_ok_and(|link| link == target))
            .count()
    }

    /// Auto-Daemonization.md § "Event writer lifetime": when a recorder's
    /// connection ends — after a terminal status, or with none and then the
    /// disconnect marker — the daemon releases the session's `events.ahr`
    /// writer instead of holding its descriptor for the daemon's lifetime.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_closed_recorder_connection_releases_the_events_writer() {
        let tmp = tempfile::tempdir().unwrap();
        let agg = RecordingAggregator::with_disconnect_grace_for_tests(
            tmp.path().to_path_buf(),
            Duration::from_millis(10),
        );
        let sock_path = tmp.path().join("agg.sock");
        let mut listener = IpcListener::bind(&sock_path).unwrap();

        for (session_id, statuses) in [
            (
                "sess-completed",
                vec![SessionStatus::Running, SessionStatus::Completed],
            ),
            ("sess-abandoned", vec![SessionStatus::Running]),
        ] {
            let agg_clone = agg.clone();
            let accept = listener.accept_with_peer();
            let mut client = ah_ipc::connect(&sock_path).await.unwrap();
            let (stream, peer) = accept.await.unwrap();
            let server =
                tokio::spawn(async move { agg_clone.handle_connection_from(stream, peer).await });
            TaskManagerMessage::RegisterSession(RegisterSessionPayload {
                session_id: session_id.as_bytes().to_vec(),
                last_event_seq: 0,
            })
            .write_to(&mut client)
            .await
            .unwrap();
            for (ts, status) in statuses.into_iter().enumerate() {
                TaskManagerMessage::SessionEvent(SessionEvent::status(status, ts as u64 + 1))
                    .write_to(&mut client)
                    .await
                    .unwrap();
            }
            client.shutdown().await.ok();
            drop(client);
            server.await.unwrap().unwrap();
        }
        // Past the disconnect grace, so the abandoned session's marker is in.
        tokio::time::sleep(Duration::from_millis(100)).await;

        for session_id in ["sess-completed", "sess-abandoned"] {
            let path = events_ahr_path(tmp.path(), session_id);
            let statuses: Vec<_> = reconstruct_session_events(&path)
                .unwrap()
                .into_iter()
                .filter_map(|event| match event {
                    SessionEvent::Status(status) => Some(status.status),
                    _ => None,
                })
                .collect();
            assert!(
                statuses.last().is_some_and(is_terminal_status),
                "{session_id} ends terminal: {statuses:?}"
            );
            assert_eq!(
                open_descriptors_on(&path),
                0,
                "{session_id}'s events.ahr is still held open after its recorder left"
            );
        }
    }

    /// The aggregator's registry is a second writer of the recordings
    /// directory: a session it records must get its summary row when the event
    /// is written, not at the maintainer's next ten-minute backfill (#673).
    #[tokio::test]
    async fn recorded_events_update_the_recording_summary_when_written() {
        let tmp = tempfile::tempdir().unwrap();
        let session_id = "sess-summary-on-write";
        let db = ah_local_db::Database::open_in_memory().await.unwrap();
        let maintainer = Arc::new(
            ah_rest_server::recording_summaries::RecordingSummaryMaintainer::new(
                db.pool().clone(),
                tmp.path().to_path_buf(),
                tokio::runtime::Handle::current(),
                None,
            ),
        );
        let aggregator = RecordingAggregator::new(tmp.path().to_path_buf())
            .with_recording_summaries(Some(Arc::clone(&maintainer)));

        aggregator.write_event(session_id, &SessionEvent::status(SessionStatus::Running, 1));
        aggregator.registry().flush_session(session_id);
        maintainer.settle().await;

        let row = ah_local_db::RecordingSummaries::get(db.pool(), session_id)
            .await
            .unwrap()
            .expect("writing an event through the aggregator keeps the session's summary row");
        assert!(
            row.is_listable(),
            "a recording with an agent event is listable"
        );
    }

    /// The AHR event indexes of a session's `events.ahr`, in file order.
    fn recorded_event_indexes(recordings_dir: &std::path::Path, session_id: &str) -> Vec<u32> {
        let path = events_ahr_path(recordings_dir, session_id);
        let mut reader = ah_recorder::reader::AhrReader::new(&path).unwrap();
        let mut indexes = Vec::new();
        reader
            .visit_agent_event_records(|_timestamp, event_idx, _tag, _payload| {
                indexes.push(event_idx);
                Ok(())
            })
            .unwrap();
        indexes
    }

    /// A prompt delivered to a recorder-attached session is written twice
    /// into its `events.ahr` by two writers: the daemon's durable delivery
    /// record (`write_delivery_event_once`, which takes the file's next free
    /// index) and the runner's echo of it, which this aggregator records. The
    /// aggregator's next index must account for the one the delivery took:
    /// observed 2026-11-14, the delivery and the echo both got index 41 and
    /// every later event was shifted by one.
    #[tokio::test]
    async fn a_delivered_prompt_and_its_echo_get_distinct_contiguous_indexes() {
        let tmp = tempfile::tempdir().unwrap();
        let session_id = "sess-delivery-shares-indexes";
        let aggregator = RecordingAggregator::new(tmp.path().to_path_buf());
        for ts in 1..=3 {
            aggregator.write_event(
                session_id,
                &SessionEvent::status(SessionStatus::Running, ts),
            );
        }
        // The REST store's writer is a separate registry over the same
        // recordings directory, as in the daemon.
        let deliveries = ah_rest_server::ahr_events::AhrEventWriterRegistry::new(
            tmp.path().to_path_buf(),
            ah_core::EventStoragePolicy::SqliteIndexed,
        );
        let prompt = SessionEvent::user_input("third task".to_string(), "text", None, None, 10);
        let (written, delivery_idx) = deliveries
            .write_delivery_event_once(session_id, &prompt, "op-third-task", 0, 0)
            .unwrap();
        assert!(written, "the delivery is recorded");
        aggregator.write_event(session_id, &prompt);
        aggregator.write_event(
            session_id,
            &SessionEvent::status(SessionStatus::Completed, 11),
        );
        aggregator.registry().flush_session(session_id);

        let indexes = recorded_event_indexes(tmp.path(), session_id);
        assert_eq!(
            indexes,
            (0..6).collect::<Vec<u32>>(),
            "every event of the recording has its own index, in order (the delivery took \
             {delivery_idx})"
        );
    }

    /// The aggregator's next index for a session comes from that session's
    /// recording, not from a count of everything this process wrote: a daemon
    /// that restarts continues an adopted recording after its last index, and
    /// a session recorded alongside another one is not given the other's
    /// indexes.
    #[tokio::test]
    async fn recorded_indexes_continue_per_session_across_a_daemon_restart() {
        let tmp = tempfile::tempdir().unwrap();
        let first = "sess-indexes-first";
        let second = "sess-indexes-second";
        let before_restart = RecordingAggregator::new(tmp.path().to_path_buf());
        for ts in 1..=3 {
            before_restart.write_event(first, &SessionEvent::status(SessionStatus::Running, ts));
            before_restart.write_event(second, &SessionEvent::status(SessionStatus::Running, ts));
        }
        before_restart.registry().flush_session(first);
        before_restart.registry().flush_session(second);
        drop(before_restart);

        let restarted = RecordingAggregator::new(tmp.path().to_path_buf());
        restarted.write_event(first, &SessionEvent::status(SessionStatus::Completed, 4));
        restarted.registry().flush_session(first);

        assert_eq!(
            recorded_event_indexes(tmp.path(), first),
            (0..4).collect::<Vec<u32>>(),
            "the first session's indexes are its own and continue after the restart"
        );
        assert_eq!(
            recorded_event_indexes(tmp.path(), second),
            (0..3).collect::<Vec<u32>>(),
            "the second session's indexes are its own"
        );
    }

    #[tokio::test]
    async fn startup_reconciliation_marks_previous_daemon_running_sessions_interrupted() {
        let tmp = tempfile::tempdir().unwrap();
        let session_id = "sess-daemon-restart";
        let before_restart = RecordingAggregator::new(tmp.path().to_path_buf());
        before_restart.write_event(session_id, &SessionEvent::status(SessionStatus::Running, 1));
        before_restart.registry().flush_session(session_id);
        drop(before_restart);

        let restarted = RecordingAggregator::with_disconnect_grace_for_tests(
            tmp.path().to_path_buf(),
            Duration::ZERO,
        );
        assert_eq!(
            restarted.mark_stale_recordings_interrupted_for_tests().await,
            1,
            "daemon startup should reconcile non-terminal sessions left by the previous daemon"
        );

        let path = events_ahr_path(tmp.path(), session_id);
        let events = reconstruct_session_events(&path).unwrap();
        let statuses: Vec<_> = events
            .iter()
            .filter_map(|event| match event {
                SessionEvent::Status(status) => Some(status.status.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(
            statuses,
            vec![SessionStatus::Running, SessionStatus::Interrupted],
            "startup reconciliation should append an interrupted marker without removing history"
        );
    }

    #[tokio::test]
    async fn delayed_startup_reconciliation_never_stops_new_daemon_session() {
        let mut log = TestLog::new("startup-reconciliation-excludes-new-daemon-session");
        let tmp = tempfile::tempdir().unwrap();
        let session_id = "sess-created-after-aggregator-start";
        let aggregator = RecordingAggregator::with_disconnect_grace_for_tests(
            tmp.path().to_path_buf(),
            Duration::from_millis(60),
        );
        aggregator.spawn_startup_stale_recording_reconciliation();

        aggregator.write_event(
            session_id,
            &SessionEvent::status(SessionStatus::Running, 1_783_752_798_045),
        );
        aggregator.registry().flush_session(session_id);
        tokio::time::sleep(Duration::from_millis(120)).await;

        let path = events_ahr_path(tmp.path(), session_id);
        let events = reconstruct_session_events(&path).unwrap();
        let statuses = events
            .iter()
            .filter_map(|event| match event {
                SessionEvent::Status(status) => Some(status.status.clone()),
                _ => None,
            })
            .collect::<Vec<_>>();
        log.write(format!("recorded_statuses={statuses:?}"));
        assert_eq!(
            statuses,
            vec![SessionStatus::Running],
            "the delayed previous-daemon reconciliation pass must not inject Stopped into a session created by this aggregator"
        );
    }

    /// 25.2 staging (2026-11-27): the start's reconciliation read every
    /// recording, tens of thousands of them, each decoded whole on an async
    /// worker, so the hub's requests starved for minutes. It now reads them on
    /// the blocking pool, one at a time, paced, and decides an ended one
    /// without the adoption lock. On a runtime of one worker, a probe that
    /// sleeps 5 ms in a loop is never late by a third of one recording's
    /// decode while the reconciliation reads 8 large ended recordings (read on
    /// the async worker, each decode holds the one worker that long, and the
    /// probe is late by about as much); the one recording that had not ended
    /// is marked interrupted and the ended ones are left as they were.
    #[test]
    fn startup_reconciliation_reads_recordings_off_the_async_worker() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("a one-worker runtime");
        runtime.block_on(async {
            let tmp = tempfile::tempdir().unwrap();
            let recordings = tmp.path().to_path_buf();
            let writer = RecordingAggregator::new(recordings.clone());
            // Text Brotli cannot shrink much: each recording takes a
            // noticeable decode.
            let mut state = 0x9E37_79B9_7F4A_7C15_u64;
            let mut noise = |len: usize| -> String {
                (0..len)
                    .map(|_| {
                        state ^= state << 13;
                        state ^= state >> 7;
                        state ^= state << 17;
                        char::from(b'a' + (state % 26) as u8)
                    })
                    .collect()
            };
            let ended: Vec<String> = (0..8).map(|n| format!("ended-{n}")).collect();
            for session_id in &ended {
                writer.write_event(session_id, &SessionEvent::status(SessionStatus::Running, 1));
                for n in 0..1000_u64 {
                    let line = SessionEvent::log(
                        ah_rest_api_contract::SessionLogLevel::Info,
                        noise(8 * 1024),
                        None,
                        2 + n,
                    );
                    writer.write_event(session_id, &line);
                }
                writer.write_event(
                    session_id,
                    &SessionEvent::status(SessionStatus::Completed, 400),
                );
                writer.registry().flush_session(session_id);
            }
            writer.write_event("unended", &SessionEvent::status(SessionStatus::Running, 1));
            writer.registry().flush_session("unended");
            drop(writer);
            // What one recording's decode costs here: the bound below is in
            // proportion to it, and it must be large enough to tell a held
            // worker from scheduling noise.
            let decode = {
                let events = events_ahr_path(&recordings, &ended[0]);
                tokio::task::spawn_blocking(move || {
                    let started = std::time::Instant::now();
                    RecordedLifecycle::read(&events).expect("read a recording");
                    started.elapsed()
                })
                .await
                .expect("the timed decode")
            };
            assert!(
                decode >= Duration::from_millis(60),
                "premise: a recording decodes in {decode:?}, too fast to tell a held worker"
            );

            let restarted = RecordingAggregator::with_disconnect_grace_for_tests(
                recordings.clone(),
                Duration::ZERO,
            );
            let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let probe = tokio::spawn({
                let stop = Arc::clone(&stop);
                async move {
                    let mut worst = Duration::ZERO;
                    while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                        let asked = std::time::Instant::now();
                        tokio::time::sleep(Duration::from_millis(5)).await;
                        worst = worst.max(asked.elapsed().saturating_sub(Duration::from_millis(5)));
                    }
                    worst
                }
            });
            // On the runtime's one worker, beside the probe: `block_on` runs
            // its own future on the test's thread, which no probe shares.
            let marked = tokio::spawn(async move {
                restarted.mark_stale_recordings_interrupted_for_tests().await
            })
            .await
            .expect("the reconciliation task");
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
            let worst = probe.await.expect("the probe");
            assert_eq!(marked, 1, "the recording that had not ended is marked");
            assert!(
                worst < decode / 3,
                "an async worker was held {worst:?} while the reconciliation read the recordings \
                 (one decode takes {decode:?})"
            );
            let last_status = |session_id: &str| {
                reconstruct_session_events(&events_ahr_path(&recordings, session_id))
                    .unwrap()
                    .into_iter()
                    .filter_map(|event| match event {
                        SessionEvent::Status(status) => Some(status.status),
                        _ => None,
                    })
                    .last()
            };
            assert_eq!(last_status("unended"), Some(SessionStatus::Interrupted));
            for session_id in &ended {
                assert_eq!(
                    last_status(session_id),
                    Some(SessionStatus::Completed),
                    "{session_id} is left as it was"
                );
            }
        });
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn startup_reconciliation_rejects_symlinked_recording_candidates() {
        use std::os::unix::fs::symlink;

        let mut log = TestLog::new("startup-reconciliation-rejects-symlink-candidates");
        let tmp = tempfile::tempdir().unwrap();
        let recordings = tmp.path().join("recordings");
        let external = tmp.path().join("external");
        std::fs::create_dir_all(&recordings).unwrap();

        let external_session_id = "external-session";
        let external_aggregator = RecordingAggregator::new(external.clone());
        external_aggregator.write_event(
            external_session_id,
            &SessionEvent::status(SessionStatus::Running, 1_783_752_798_045),
        );
        external_aggregator.registry().flush_session(external_session_id);
        drop(external_aggregator);

        symlink(
            external.join(external_session_id),
            recordings.join("symlinked-session-dir"),
        )
        .unwrap();
        let symlinked_events_dir = recordings.join("symlinked-events-file");
        std::fs::create_dir_all(&symlinked_events_dir).unwrap();
        symlink(
            events_ahr_path(&external, external_session_id),
            symlinked_events_dir.join("events.ahr"),
        )
        .unwrap();

        let restarted =
            RecordingAggregator::with_disconnect_grace_for_tests(recordings, Duration::ZERO);
        let marked = restarted.mark_stale_recordings_interrupted_for_tests().await;
        log.write(format!("marked={marked}"));
        assert_eq!(
            marked, 0,
            "startup reconciliation must not follow symlinked session directories or events files"
        );

        let external_events =
            reconstruct_session_events(&events_ahr_path(&external, external_session_id)).unwrap();
        let statuses = external_events
            .iter()
            .filter_map(|event| match event {
                SessionEvent::Status(status) => Some(status.status.clone()),
                _ => None,
            })
            .collect::<Vec<_>>();
        log.write(format!("external_statuses={statuses:?}"));
        assert_eq!(
            statuses,
            vec![SessionStatus::Running],
            "reconciliation must not mutate a recording reached through a symlink"
        );
    }

    #[tokio::test]
    async fn startup_reconciliation_skips_noisy_non_session_payloads() {
        let mut log = TestLog::new("startup-reconciliation-skips-noisy-non-session-payloads");
        let tmp = tempfile::tempdir().unwrap();
        let session_count = 60usize;
        for idx in 0..session_count {
            write_noisy_running_events_ahr(tmp.path(), &format!("sess-noisy-{idx}"));
        }

        let restarted = RecordingAggregator::with_disconnect_grace_for_tests(
            tmp.path().to_path_buf(),
            Duration::ZERO,
        );
        let started = std::time::Instant::now();
        let marked = tokio::time::timeout(Duration::from_secs(3), async {
            restarted.mark_stale_recordings_interrupted_for_tests().await
        })
        .await
        .expect("startup reconciliation should not replay noisy non-session payloads");
        let elapsed = started.elapsed();
        log.write(format!(
            "marked={marked} elapsed_ms={}",
            elapsed.as_millis()
        ));
        assert_eq!(marked, session_count);

        let path = events_ahr_path(tmp.path(), "sess-noisy-0");
        let events = reconstruct_session_events(&path).unwrap();
        let statuses: Vec<_> = events
            .iter()
            .filter_map(|event| match event {
                SessionEvent::Status(status) => Some(status.status.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(
            statuses,
            vec![SessionStatus::Running, SessionStatus::Interrupted],
            "startup reconciliation should append exactly one interrupted marker"
        );
    }

    /// Issue `issues/2026-11-29-a-session-launched-while-the-daemon-starts-is-marked-interrupted-by-the-startup-grace-even-after-it-failed.org`:
    /// the daemon's REST API answers before its recording aggregator is
    /// built, so a task posted as soon as `/healthz` answers launches a
    /// session whose recording exists when the aggregator takes stock. The
    /// start takes stock before it serves anything
    /// ([`capture_startup_reconciliation_candidates`]), and the grace judges
    /// only those sessions: the one launched during the start is left as it
    /// is. Vacuity guard: a stock taken when the aggregator is built lists
    /// both sessions; control: the previous run's session is still marked.
    ///
    /// @tag ah-server daemon-startup
    /// @spec specs/Auto-Daemonization.md
    #[tokio::test]
    async fn startup_reconciliation_leaves_a_session_launched_during_the_start() {
        let tmp = tempfile::tempdir().unwrap();
        let left = "sess-left-by-the-previous-run";
        let previous = RecordingAggregator::new(tmp.path().to_path_buf());
        previous.write_event(left, &SessionEvent::status(SessionStatus::Running, 1));
        previous.registry().flush_session(left);
        drop(previous);

        // The start takes stock before its REST API answers.
        let candidates = capture_startup_reconciliation_candidates(tmp.path());

        // A task posted as soon as `/healthz` answers: its session records
        // before the aggregator exists.
        let launched = "sess-launched-during-the-start";
        let rest = RecordingAggregator::new(tmp.path().to_path_buf());
        rest.write_event(launched, &SessionEvent::status(SessionStatus::Running, 2));
        rest.registry().flush_session(launched);
        drop(rest);
        assert_eq!(
            capture_startup_reconciliation_candidates(tmp.path()),
            BTreeSet::from([launched.to_string(), left.to_string()]),
            "vacuity guard: a stock taken when the aggregator is built lists both"
        );

        let aggregator = RecordingAggregator::with_disconnect_grace_for_tests(
            tmp.path().to_path_buf(),
            Duration::ZERO,
        )
        .with_startup_reconciliation_candidates(candidates);
        assert_eq!(
            aggregator.mark_stale_recordings_interrupted_for_tests().await,
            1,
            "only the previous run's session is judged"
        );

        let statuses = |session_id: &str| -> Vec<SessionStatus> {
            reconstruct_session_events(&events_ahr_path(tmp.path(), session_id))
                .unwrap()
                .iter()
                .filter_map(|event| match event {
                    SessionEvent::Status(status) => Some(status.status.clone()),
                    _ => None,
                })
                .collect()
        };
        assert_eq!(
            statuses(left),
            vec![SessionStatus::Running, SessionStatus::Interrupted]
        );
        assert_eq!(
            statuses(launched),
            vec![SessionStatus::Running],
            "the session launched during the start was marked interrupted"
        );
    }

    #[tokio::test]
    async fn startup_reconciliation_grace_allows_recorder_reconnect() {
        let tmp = tempfile::tempdir().unwrap();
        let session_id = "sess-startup-reconnect";
        let before_restart = RecordingAggregator::new(tmp.path().to_path_buf());
        before_restart.write_event(session_id, &SessionEvent::status(SessionStatus::Running, 1));
        before_restart.registry().flush_session(session_id);
        drop(before_restart);

        let restarted = RecordingAggregator::with_disconnect_grace_for_tests(
            tmp.path().to_path_buf(),
            Duration::from_millis(80),
        );
        restarted.spawn_startup_stale_recording_reconciliation();

        let sock_path = tmp.path().join("agg.sock");
        let mut listener = IpcListener::bind(&sock_path).unwrap();

        let agg_clone = restarted.clone();
        let server = tokio::spawn(async move {
            let (stream, peer) = listener.accept_with_peer().await.unwrap();
            agg_clone.handle_connection_from(stream, peer).await
        });

        let mut client = ah_ipc::connect(&sock_path).await.unwrap();
        TaskManagerMessage::RegisterSession(RegisterSessionPayload {
            session_id: session_id.as_bytes().to_vec(),
            last_event_seq: 1,
        })
        .write_to(&mut client)
        .await
        .unwrap();
        TaskManagerMessage::SessionEvent(SessionEvent::status(SessionStatus::Running, 2))
            .write_to(&mut client)
            .await
            .unwrap();

        tokio::time::sleep(Duration::from_millis(140)).await;

        TaskManagerMessage::SessionEvent(SessionEvent::status(SessionStatus::Completed, 3))
            .write_to(&mut client)
            .await
            .unwrap();
        client.shutdown().await.ok();
        drop(client);
        server.await.unwrap().unwrap();

        let path = events_ahr_path(tmp.path(), session_id);
        let events = reconstruct_session_events(&path).unwrap();
        let statuses: Vec<_> = events
            .iter()
            .filter_map(|event| match event {
                SessionEvent::Status(status) => Some(status.status.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(
            statuses,
            vec![
                SessionStatus::Running,
                SessionStatus::Running,
                SessionStatus::Completed
            ],
            "startup reconciliation must not inject stopped when the recorder reconnects inside the grace window"
        );
    }

    /// Git-Based-Snapshots.md § Cleanup, "Task session worktrees": the daemon
    /// finishes a predecessor's workspace removals only for the sessions that
    /// did not survive it. The continuation of the startup reconciliation
    /// therefore runs after the reconnect grace period and receives exactly the
    /// sessions whose recorder is connected at that moment: a session whose
    /// recorder reconnected within the grace is reported live; one left
    /// non-terminal by the previous daemon with no recorder is not.
    #[tokio::test]
    async fn startup_reconciliation_reports_the_sessions_whose_recorder_reconnected() {
        let tmp = tempfile::tempdir().unwrap();
        let reconnecting = "sess-startup-live";
        let abandoned = "sess-startup-abandoned";
        let before_restart = RecordingAggregator::new(tmp.path().to_path_buf());
        for session_id in [reconnecting, abandoned] {
            before_restart
                .write_event(session_id, &SessionEvent::status(SessionStatus::Running, 1));
            before_restart.registry().flush_session(session_id);
        }
        drop(before_restart);

        let restarted = RecordingAggregator::with_disconnect_grace_for_tests(
            tmp.path().to_path_buf(),
            Duration::from_millis(80),
        );
        let (live_tx, live_rx) = tokio::sync::oneshot::channel();
        restarted.spawn_startup_stale_recording_reconciliation_then(move |live| async move {
            let _ = live_tx.send(live);
        });

        // The reconnecting session's recorder registers before the grace
        // period ends and stays connected until the decision was reported.
        let sock_path = tmp.path().join("agg.sock");
        let mut listener = IpcListener::bind(&sock_path).unwrap();
        let agg_clone = restarted.clone();
        let server = tokio::spawn(async move {
            let (stream, peer) = listener.accept_with_peer().await.unwrap();
            agg_clone.handle_connection_from(stream, peer).await
        });
        let mut client = ah_ipc::connect(&sock_path).await.unwrap();
        TaskManagerMessage::RegisterSession(RegisterSessionPayload {
            session_id: reconnecting.as_bytes().to_vec(),
            last_event_seq: 1,
        })
        .write_to(&mut client)
        .await
        .unwrap();
        TaskManagerMessage::SessionEvent(SessionEvent::status(SessionStatus::Running, 2))
            .write_to(&mut client)
            .await
            .unwrap();

        let live = tokio::time::timeout(Duration::from_secs(10), live_rx)
            .await
            .expect("the continuation runs once the grace period has passed")
            .expect("the continuation reports the live sessions");
        assert_eq!(
            live,
            HashSet::from([reconnecting.to_string()]),
            "the continuation receives the sessions with a connected recorder and no other"
        );

        // The stale marking itself is unchanged by the continuation: the
        // abandoned session was marked stopped, the live one was not. Read
        // while the recorder is still connected, so no disconnect marking can
        // interleave.
        let statuses_of = |session_id: &str| -> Vec<SessionStatus> {
            reconstruct_session_events(&events_ahr_path(tmp.path(), session_id))
                .unwrap()
                .iter()
                .filter_map(|event| match event {
                    SessionEvent::Status(status) => Some(status.status.clone()),
                    _ => None,
                })
                .collect()
        };
        assert_eq!(
            statuses_of(abandoned),
            vec![SessionStatus::Running, SessionStatus::Interrupted]
        );
        assert_eq!(
            statuses_of(reconnecting),
            vec![SessionStatus::Running, SessionStatus::Running]
        );

        client.shutdown().await.ok();
        drop(client);
        server.await.unwrap().unwrap();
    }

    /// A session the start leaves running because its runner lives has not
    /// ended, so the continuation counts it live with the connected ones: the
    /// task manager must not remove the worktree its agent works in
    /// (Git-Based-Snapshots.md § Cleanup, "Task session worktrees").
    #[tokio::test]
    async fn startup_reconciliation_reports_a_session_whose_runner_lives_as_live() {
        let tmp = tempfile::tempdir().unwrap();
        let runner_lives = "sess-startup-runner-lives";
        let abandoned = "sess-startup-runner-gone";
        let before_restart = RecordingAggregator::new(tmp.path().to_path_buf());
        for session_id in [runner_lives, abandoned] {
            before_restart
                .write_event(session_id, &SessionEvent::status(SessionStatus::Running, 1));
            before_restart.registry().flush_session(session_id);
        }
        drop(before_restart);

        let restarted = RecordingAggregator::with_disconnect_grace_for_tests(
            tmp.path().to_path_buf(),
            Duration::from_millis(80),
        )
        .with_live_runner_probe(Some(Arc::new(move |session_id: &str| {
            session_id == runner_lives
        })));
        let (live_tx, live_rx) = tokio::sync::oneshot::channel();
        restarted.spawn_startup_stale_recording_reconciliation_then(move |live| async move {
            let _ = live_tx.send(live);
        });
        let live = tokio::time::timeout(Duration::from_secs(10), live_rx)
            .await
            .expect("the continuation runs once the grace period has passed")
            .expect("the continuation reports the live sessions");
        assert_eq!(
            live,
            HashSet::from([runner_lives.to_string()]),
            "a session left running for its live runner is live; the abandoned one is not"
        );
    }

    #[tokio::test]
    async fn quick_recorder_reconnect_prevents_stale_stopped_marker() {
        let tmp = tempfile::tempdir().unwrap();
        let agg = RecordingAggregator::with_disconnect_grace_for_tests(
            tmp.path().to_path_buf(),
            Duration::from_millis(80),
        );

        let sock_path = tmp.path().join("agg.sock");
        let mut listener = IpcListener::bind(&sock_path).unwrap();

        let agg_clone = agg.clone();
        let server = tokio::spawn(async move {
            for _ in 0..2 {
                let (stream, peer) = listener.accept_with_peer().await.unwrap();
                agg_clone.handle_connection_from(stream, peer).await.unwrap();
            }
        });

        let mut first = ah_ipc::connect(&sock_path).await.unwrap();
        TaskManagerMessage::RegisterSession(RegisterSessionPayload {
            session_id: b"sess-reconnect".to_vec(),
            last_event_seq: 0,
        })
        .write_to(&mut first)
        .await
        .unwrap();
        TaskManagerMessage::SessionEvent(SessionEvent::status(SessionStatus::Running, 1))
            .write_to(&mut first)
            .await
            .unwrap();
        first.shutdown().await.ok();
        drop(first);

        tokio::time::sleep(Duration::from_millis(10)).await;
        let mut second = ah_ipc::connect(&sock_path).await.unwrap();
        TaskManagerMessage::RegisterSession(RegisterSessionPayload {
            session_id: b"sess-reconnect".to_vec(),
            last_event_seq: 1,
        })
        .write_to(&mut second)
        .await
        .unwrap();
        TaskManagerMessage::SessionEvent(SessionEvent::status(SessionStatus::Running, 2))
            .write_to(&mut second)
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(120)).await;
        TaskManagerMessage::SessionEvent(SessionEvent::status(SessionStatus::Completed, 3))
            .write_to(&mut second)
            .await
            .unwrap();
        second.shutdown().await.ok();
        drop(second);

        server.await.unwrap();

        let path = events_ahr_path(tmp.path(), "sess-reconnect");
        let events = reconstruct_session_events(&path).unwrap();
        let statuses = events
            .iter()
            .filter_map(|event| match event {
                SessionEvent::Status(status) => Some(status.status.clone()),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(
            statuses,
            vec![
                SessionStatus::Running,
                SessionStatus::Running,
                SessionStatus::Completed
            ],
            "a reconnect inside the grace window must not inject a stale stopped status"
        );
    }

    #[tokio::test]
    async fn overlapping_recorder_connections_are_reconciled_after_latest_disconnect() {
        let tmp = tempfile::tempdir().unwrap();
        let agg = RecordingAggregator::with_disconnect_grace_for_tests(
            tmp.path().to_path_buf(),
            Duration::from_millis(10),
        );

        let sock_path = tmp.path().join("agg.sock");
        let mut listener = IpcListener::bind(&sock_path).unwrap();

        let agg_clone = agg.clone();
        let server = tokio::spawn(async move {
            let first = listener.accept().await.unwrap();
            let first_task = {
                let agg = agg_clone.clone();
                tokio::spawn(async move { agg.handle_connection(first).await.unwrap() })
            };
            let second = listener.accept().await.unwrap();
            let second_task = {
                let agg = agg_clone;
                tokio::spawn(async move { agg.handle_connection(second).await.unwrap() })
            };
            first_task.await.unwrap();
            second_task.await.unwrap();
        });

        let mut first = ah_ipc::connect(&sock_path).await.unwrap();
        TaskManagerMessage::RegisterSession(RegisterSessionPayload {
            session_id: b"sess-overlap".to_vec(),
            last_event_seq: 0,
        })
        .write_to(&mut first)
        .await
        .unwrap();
        TaskManagerMessage::SessionEvent(SessionEvent::status(SessionStatus::Running, 1))
            .write_to(&mut first)
            .await
            .unwrap();

        let mut second = ah_ipc::connect(&sock_path).await.unwrap();
        TaskManagerMessage::RegisterSession(RegisterSessionPayload {
            session_id: b"sess-overlap".to_vec(),
            last_event_seq: 1,
        })
        .write_to(&mut second)
        .await
        .unwrap();
        TaskManagerMessage::SessionEvent(SessionEvent::status(SessionStatus::Running, 2))
            .write_to(&mut second)
            .await
            .unwrap();

        first.shutdown().await.ok();
        drop(first);
        tokio::time::sleep(Duration::from_millis(40)).await;

        second.shutdown().await.ok();
        drop(second);
        server.await.unwrap();
        tokio::time::sleep(Duration::from_millis(40)).await;

        let path = events_ahr_path(tmp.path(), "sess-overlap");
        let events = reconstruct_session_events(&path).unwrap();
        let statuses = events
            .iter()
            .filter_map(|event| match event {
                SessionEvent::Status(status) => Some(status.status.clone()),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(
            statuses,
            vec![
                SessionStatus::Running,
                SessionStatus::Running,
                SessionStatus::Interrupted
            ],
            "overlapping connections for one session must be marked interrupted after the latest live connection closes"
        );
    }

    /// On `RegisterSession { last_event_seq: N }`, subsequent
    /// `SessionEventSeq` frames with `seq <= N` are dropped, while
    /// `seq > N` are accepted.
    #[tokio::test]
    async fn dedups_session_event_seq_below_resume_cursor() {
        let tmp = tempfile::tempdir().unwrap();
        let agg = RecordingAggregator::new(tmp.path().to_path_buf());

        let sock_path = tmp.path().join("agg.sock");
        let mut listener = IpcListener::bind(&sock_path).unwrap();

        let agg_clone = agg.clone();
        let server = tokio::spawn(async move {
            let (stream, peer) = listener.accept_with_peer().await.unwrap();
            agg_clone.handle_connection_from(stream, peer).await
        });

        let mut client = ah_ipc::connect(&sock_path).await.unwrap();
        // Resume at seq=3 — the aggregator believes 1..=3 are already
        // durable (even though events.ahr is empty for this session in
        // this test; we're exercising the "trust the producer" branch).
        TaskManagerMessage::RegisterSession(RegisterSessionPayload {
            session_id: b"sess-dedup".to_vec(),
            last_event_seq: 3,
        })
        .write_to(&mut client)
        .await
        .unwrap();
        // Re-send 2..=5; only 4 and 5 should land in events.ahr.
        for seq in 2u64..=5 {
            let event = SessionEvent::status(SessionStatus::Running, seq);
            let frame =
                TaskManagerMessage::SessionEventSeq(SessionEventSeqPayload::new(seq, &event));
            frame.write_to(&mut client).await.unwrap();
        }
        client.shutdown().await.ok();
        drop(client);
        server.await.unwrap().unwrap();
        drop(agg);

        let path = events_ahr_path(tmp.path(), "sess-dedup");
        let events = reconstruct_session_events(&path).unwrap();
        assert_eq!(
            events.len(),
            2,
            "only seq=4,5 should pass de-dup; got {}",
            events.len()
        );
    }

    /// `specs/LLM-Request-Capture.md` LRC-AREQ2 "Spending rate": a usage
    /// record's first-usage time, which the record's shipped SSZ layout
    /// drops, reaches the daemon in a carrier frame numbered 0 sent just
    /// before the record (`SessionEventSeqPayload::usage_timing_carrier`,
    /// what `DaemonSessionClient` writes). The aggregator folds it into the
    /// record, which is stored with the time, and never stores the carrier.
    /// A record without a carrier (a runner that predates it) is stored with
    /// the time unknown. An inner event the aggregator cannot decode (what a
    /// daemon that predates the carrier sees of it) is dropped and the
    /// stream goes on.
    #[tokio::test]
    async fn a_usage_timing_carrier_is_folded_into_its_record_and_never_stored() {
        let tmp = tempfile::tempdir().unwrap();
        let agg = RecordingAggregator::new(tmp.path().to_path_buf());
        let sock_path = tmp.path().join("agg.sock");
        let mut listener = IpcListener::bind(&sock_path).unwrap();
        let agg_clone = agg.clone();
        let server = tokio::spawn(async move {
            let (stream, peer) = listener.accept_with_peer().await.unwrap();
            agg_clone.handle_connection_from(stream, peer).await
        });
        let record = |request_id: &str, first_usage_at_ms: u64| {
            SessionEvent::LlmUsage(ah_rest_api_contract::SessionLlmUsageEvent {
                request_id: request_id.as_bytes().to_vec(),
                role: b"main".to_vec(),
                model: b"claude-opus-5-5".to_vec(),
                source: b"local-proxy".to_vec(),
                started_at_ms: 1_000,
                completed_at_ms: 9_000,
                timestamp: 9,
                first_usage_at_ms,
                ..Default::default()
            })
        };
        let mut client = ah_ipc::connect(&sock_path).await.unwrap();
        TaskManagerMessage::RegisterSession(RegisterSessionPayload {
            session_id: b"sess-timing".to_vec(),
            last_event_seq: 0,
        })
        .write_to(&mut client)
        .await
        .unwrap();
        let timed = record("req-timed", 4_500);
        let frames = vec![
            SessionEventSeqPayload::usage_timing_carrier(&timed).expect("a carrier"),
            SessionEventSeqPayload::new(1, &timed),
            SessionEventSeqPayload::new(2, &record("req-older-runner", 0)),
            SessionEventSeqPayload {
                seq: 3,
                event_bytes: vec![0xff, 0, 0, 0],
            },
            SessionEventSeqPayload::new(4, &SessionEvent::status(SessionStatus::Running, 4)),
        ];
        assert_eq!(
            frames[0].seq, 0,
            "a carrier is numbered 0, never with a number of its own"
        );
        for frame in frames {
            TaskManagerMessage::SessionEventSeq(frame).write_to(&mut client).await.unwrap();
        }
        client.shutdown().await.ok();
        drop(client);
        server.await.unwrap().unwrap();
        drop(agg);

        let events =
            reconstruct_session_events(&events_ahr_path(tmp.path(), "sess-timing")).unwrap();
        let usage: Vec<(String, u64)> = events
            .iter()
            .filter_map(|event| match event {
                SessionEvent::LlmUsage(record) => Some((
                    record.request_id_str().into_owned(),
                    record.first_usage_at_ms,
                )),
                _ => None,
            })
            .collect();
        assert_eq!(
            usage,
            vec![
                ("req-timed".to_string(), 4_500),
                ("req-older-runner".to_string(), 0)
            ]
        );
        assert!(
            !events.iter().any(|event| matches!(event, SessionEvent::LlmUsageTiming(_))),
            "the carrier is never stored: {events:?}"
        );
        assert!(
            events.iter().any(|event| matches!(
                event,
                SessionEvent::Status(status) if status.status == SessionStatus::Running
            )),
            "the stream went on after an undecodable inner event: {events:?}"
        );
    }

    // ---------------------------------------------------------------------
    // Delivery acknowledgements (`specs/Auto-Daemonization.md` § "Delivery
    // acknowledgements"; issues/2026-12-03-live-sessions-lose-structured-
    // events-while-the-daemon-rebuilds-their-index-data-loss.org).
    //
    // Mock justification: tests 1 and 4 put a scripted peer behind the
    // task-manager socket in place of a daemon, because what they exercise is
    // a daemon dying with frames read but unwritten, and a daemon of a build
    // that predates acknowledgements; neither can be produced on demand from
    // a real aggregator. Every other daemon here is the real
    // `RecordingAggregator`, and every recording is a real `events.ahr`.
    // ---------------------------------------------------------------------

    fn numbered(n: u64) -> SessionEvent {
        SessionEvent::status(SessionStatus::Running, n)
    }

    /// The numbers of the status events in a session's recording, in order.
    fn recorded_numbers(recordings: &std::path::Path, session: &str) -> Vec<u64> {
        reconstruct_session_events(&events_ahr_path(recordings, session))
            .unwrap_or_default()
            .into_iter()
            .filter_map(|event| match event {
                SessionEvent::Status(status) => Some(status.timestamp),
                _ => None,
            })
            .collect()
    }

    async fn eventually_within(what: &str, timeout: Duration, mut check: impl FnMut() -> bool) {
        let deadline = std::time::Instant::now() + timeout;
        while !check() {
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for {what}"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Serve one connection of `aggregator` on `socket`, binding it afresh.
    fn serve_once(
        aggregator: &RecordingAggregator,
        socket: &std::path::Path,
    ) -> tokio::task::JoinHandle<Result<()>> {
        let _ = std::fs::remove_file(socket);
        let mut listener = IpcListener::bind(socket).expect("bind the task-manager socket");
        let aggregator = aggregator.clone();
        tokio::spawn(async move {
            let (stream, peer) = listener.accept_with_peer().await?;
            aggregator.handle_connection_from(stream, peer).await
        })
    }

    /// Wait for every written frame to be acknowledged, flushing on each
    /// round as a producer's next event would (which sends the frames again
    /// when the daemon closed the connection).
    async fn wait_until_acknowledged(client: &mut DaemonSessionClient) {
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        loop {
            client.flush_pending().await.unwrap();
            client.absorb_acknowledgements_for_tests();
            if client.unacknowledged_len() == 0 {
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the daemon never acknowledged"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// 1. A daemon that dies with frames read but not written loses none of
    /// them: the producer kept them unacknowledged and sends them again to
    /// the daemon that takes over, which writes every one.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_daemon_killed_with_frames_unwritten_loses_none_of_them() {
        let mut log = TestLog::new("delivery-ack-daemon-killed");
        let tmp = tempfile::tempdir().unwrap();
        let socket = tmp.path().join("tm.sock");
        let recordings = tmp.path().join("recordings");

        // The daemon that dies: it answers the request (it acknowledges up
        // to 0), reads three frames, writes none of them, and goes away.
        let _ = std::fs::remove_file(&socket);
        let mut listener = IpcListener::bind(&socket).unwrap();
        let dying = tokio::spawn(async move {
            let (mut stream, _) = listener.accept_with_peer().await.unwrap();
            let _registration = TaskManagerMessage::read_from(&mut stream).await.unwrap();
            match TaskManagerMessage::read_from(&mut stream).await.unwrap() {
                TaskManagerMessage::SessionEventSeq(request)
                    if request.is_delivery_acknowledgements_request() => {}
                other => panic!("expected the acknowledgements request, got {other:?}"),
            }
            TaskManagerMessage::EventsAcknowledged(EventsAcknowledgedPayload {
                last_written_seq: 0,
            })
            .write_to(&mut stream)
            .await
            .unwrap();
            let mut read = Vec::new();
            while read.len() < 3 {
                if let TaskManagerMessage::SessionEventSeq(frame) =
                    TaskManagerMessage::read_from(&mut stream).await.unwrap()
                {
                    read.push(frame.seq);
                }
            }
            read
        });

        let mut client =
            DaemonSessionClient::connected_to_for_tests("sess-killed".to_string(), socket.clone());
        for n in 1..=3 {
            client.send(numbered(n)).await.unwrap();
        }
        let read = dying.await.unwrap();
        log.write(format!("the dying daemon read {read:?}"));
        assert_eq!(read, vec![1, 2, 3]);
        client.absorb_acknowledgements_for_tests();
        assert_eq!(
            client.unacknowledged_len(),
            3,
            "nothing past 0 was acknowledged"
        );

        // The daemon that takes over.
        let aggregator = RecordingAggregator::new(recordings.clone());
        let server = serve_once(&aggregator, &socket);
        // The first send meets the dead connection; the flush after it
        // reconnects and sends 1..=3 again, then 4.
        client.send(numbered(4)).await.unwrap();
        client.flush_pending().await.unwrap();
        wait_until_acknowledged(&mut client).await;
        assert_eq!(client.confirmed_seq(), 4);
        client.close().await.unwrap();
        server.await.unwrap().unwrap();

        let numbers = recorded_numbers(&recordings, "sess-killed");
        log.write(format!("recorded {numbers:?}"));
        assert_eq!(
            numbers,
            vec![1, 2, 3, 4],
            "no event the dying daemon read is lost"
        );
    }

    /// 2. The repeat case: a frame the daemon wrote but had not acknowledged
    /// when it died is sent again and written again. It appears at most
    /// twice, and the recording's readers take the repeat in their stride.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_frame_written_but_not_acknowledged_is_repeated_at_most_once() {
        let mut log = TestLog::new("delivery-ack-repeat");
        let tmp = tempfile::tempdir().unwrap();
        let socket = tmp.path().join("tm.sock");
        let recordings = tmp.path().join("recordings");

        let first = RecordingAggregator::new(recordings.clone());
        let server = serve_once(&first, &socket);
        let mut client =
            DaemonSessionClient::connected_to_for_tests("sess-repeat".to_string(), socket.clone());
        client.send(numbered(1)).await.unwrap();
        wait_until_acknowledged(&mut client).await;
        log.write("phase 1: 1 acknowledged");

        // 2 and 3 are written; their acknowledgements never leave.
        first.withhold_acknowledgements_for_tests(true);
        client.send(numbered(2)).await.unwrap();
        client.send(numbered(3)).await.unwrap();
        eventually_within("2 and 3 in the file", Duration::from_secs(10), || {
            recorded_numbers(&recordings, "sess-repeat").len() == 3
        })
        .await;
        client.absorb_acknowledgements_for_tests();
        assert_eq!(client.unacknowledged_len(), 2);
        log.write("phase 2: 2 and 3 written, not acknowledged");
        // The daemon dies.
        server.abort();
        let _ = server.await;
        drop(first);
        log.write("phase 3: the first daemon is gone");

        let second = RecordingAggregator::new(recordings.clone());
        let server = serve_once(&second, &socket);
        client.send(numbered(4)).await.unwrap();
        client.flush_pending().await.unwrap();
        log.write(format!(
            "phase 4: resent; unacknowledged={} confirmed={} recorded={:?}",
            client.unacknowledged_len(),
            client.confirmed_seq(),
            recorded_numbers(&recordings, "sess-repeat")
        ));
        wait_until_acknowledged(&mut client).await;
        client.close().await.unwrap();
        server.await.unwrap().unwrap();

        let numbers = recorded_numbers(&recordings, "sess-repeat");
        log.write(format!("recorded {numbers:?}"));
        assert_eq!(
            numbers,
            vec![1, 2, 3, 2, 3, 4],
            "2 and 3 are repeated, nothing is lost"
        );
        for n in 1..=4 {
            let times = numbers.iter().filter(|seen| **seen == n).count();
            assert!((1..=2).contains(&times), "{n} appears {times} times");
        }
        // The readers of the recording read it whole, the repeat included.
        let path = events_ahr_path(&recordings, "sess-repeat");
        assert_eq!(count_agent_events(&path).unwrap(), 6);
    }

    /// 3. A producer that predates acknowledgements (it registers, sends,
    /// and never reads its connection) is served as before: its events are
    /// written, and the daemon writes nothing back to it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_old_producer_gets_its_events_written_and_nothing_back() {
        let tmp = tempfile::tempdir().unwrap();
        let socket = tmp.path().join("tm.sock");
        let recordings = tmp.path().join("recordings");
        let aggregator = RecordingAggregator::new(recordings.clone());
        let server = serve_once(&aggregator, &socket);

        let mut producer = ah_ipc::connect(&socket).await.unwrap();
        TaskManagerMessage::RegisterSession(RegisterSessionPayload {
            session_id: b"sess-old-producer".to_vec(),
            last_event_seq: 0,
        })
        .write_to(&mut producer)
        .await
        .unwrap();
        for n in 1..=3 {
            TaskManagerMessage::SessionEventSeq(SessionEventSeqPayload::new(n, &numbered(n)))
                .write_to(&mut producer)
                .await
                .unwrap();
        }
        eventually_within("the old producer's events", Duration::from_secs(10), || {
            recorded_numbers(&recordings, "sess-old-producer").len() == 3
        })
        .await;
        let mut byte = [0_u8; 1];
        let nothing = tokio::time::timeout(
            Duration::from_millis(300),
            tokio::io::AsyncReadExt::read(&mut producer, &mut byte),
        )
        .await;
        assert!(
            nothing.is_err(),
            "the daemon wrote to a producer that never asked"
        );
        producer.shutdown().await.ok();
        drop(producer);
        server.await.unwrap().unwrap();
        assert_eq!(
            recorded_numbers(&recordings, "sess-old-producer"),
            vec![1, 2, 3]
        );
    }

    /// 4. Against a daemon that predates acknowledgements (it reads every
    /// frame and never answers), the producer keeps what it wrote past the
    /// probe window: it cannot tell such a daemon from a busy one, so nothing
    /// counts as delivered without an acknowledgement, and its next
    /// registration claims nothing it sent. Its close does not wait for
    /// acknowledgements that never come.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn against_an_old_daemon_the_producer_keeps_what_it_wrote() {
        let mut log = TestLog::new("delivery-ack-old-daemon");
        let tmp = tempfile::tempdir().unwrap();
        let socket = tmp.path().join("tm.sock");
        let _ = std::fs::remove_file(&socket);
        let mut listener = IpcListener::bind(&socket).unwrap();
        let old_daemon = tokio::spawn(async move {
            let (mut stream, _) = listener.accept_with_peer().await.unwrap();
            let mut numbers = Vec::new();
            while let Ok(frame) = TaskManagerMessage::read_from(&mut stream).await {
                if let TaskManagerMessage::SessionEventSeq(frame) = frame {
                    numbers.push(frame.seq);
                }
            }
            numbers
        });

        let mut client =
            DaemonSessionClient::connected_to_for_tests("sess-old-daemon".to_string(), socket);
        for n in 1..=3 {
            client.send(numbered(n)).await.unwrap();
        }
        client.absorb_acknowledgements_for_tests();
        assert_eq!(client.unacknowledged_len(), 3, "kept while the probe lasts");
        tokio::time::sleep(ACKNOWLEDGEMENT_PROBE_WINDOW + Duration::from_millis(200)).await;
        client.send(numbered(4)).await.unwrap();
        client.absorb_acknowledgements_for_tests();
        assert_eq!(
            client.unacknowledged_len(),
            4,
            "still kept once the probe ends"
        );
        assert_eq!(
            client.confirmed_seq(),
            0,
            "nothing counts as delivered without an acknowledgement"
        );
        assert_eq!(client.given_up_for_tests(), 0);
        let closing = std::time::Instant::now();
        client.close().await.unwrap();
        assert!(
            closing.elapsed() < CLOSE_FLUSH_TIMEOUT,
            "close waited for acknowledgements from a daemon that never answered"
        );
        let numbers = old_daemon.await.unwrap();
        log.write(format!("the old daemon read {numbers:?}"));
        assert_eq!(
            numbers,
            vec![
                ah_core::task_manager_wire::DELIVERY_ACKNOWLEDGEMENTS_REQUEST_SEQ,
                1,
                2,
                3,
                4
            ],
            "the request reaches an old daemon as a frame numbered 0, which it drops"
        );
    }

    /// 4b. A daemon too busy to answer within the probe window loses
    /// nothing (hub-perf fanout, 2026-12-06: recorders claimed 58.3M events
    /// whose recording held 19.1M). This one reads every frame, answers only
    /// after 5 s, having written none of them, and dies. The producer kept
    /// them all the while and sends them to the daemon that takes over,
    /// which writes every one.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_daemon_that_acknowledges_after_five_seconds_loses_nothing() {
        let mut log = TestLog::new("delivery-ack-slow-daemon");
        let tmp = tempfile::tempdir().unwrap();
        let socket = tmp.path().join("tm.sock");
        let recordings = tmp.path().join("recordings");

        let _ = std::fs::remove_file(&socket);
        let mut listener = IpcListener::bind(&socket).unwrap();
        let (read_all, frames_read) = tokio::sync::oneshot::channel::<Vec<u64>>();
        let (answer, answer_now) = tokio::sync::oneshot::channel::<()>();
        let slow = tokio::spawn(async move {
            let (mut stream, _) = listener.accept_with_peer().await.unwrap();
            let _registration = TaskManagerMessage::read_from(&mut stream).await.unwrap();
            let mut read = Vec::new();
            while read.len() < 3 {
                if let TaskManagerMessage::SessionEventSeq(frame) =
                    TaskManagerMessage::read_from(&mut stream).await.unwrap()
                {
                    if !frame.is_delivery_acknowledgements_request() {
                        read.push(frame.seq);
                    }
                }
            }
            read_all.send(read).unwrap();
            // Busy: the first answer, its cursor, leaves only after 5 s.
            answer_now.await.unwrap();
            TaskManagerMessage::EventsAcknowledged(EventsAcknowledgedPayload {
                last_written_seq: 0,
            })
            .write_to(&mut stream)
            .await
            .unwrap();
            // And it dies with none of them written.
        });

        let mut client =
            DaemonSessionClient::connected_to_for_tests("sess-slow".to_string(), socket.clone());
        for n in 1..=3 {
            client.send(numbered(n)).await.unwrap();
        }
        let read = frames_read.await.unwrap();
        assert_eq!(read, vec![1, 2, 3]);
        // The producer goes on as a recorder does, taking in what the daemon
        // says at every event, while the daemon stays silent for 5 s.
        let silent_until = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < silent_until {
            client.flush_pending().await.unwrap();
            client.absorb_acknowledgements_for_tests();
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert_eq!(client.confirmed_seq(), 0, "nothing was acknowledged");
        assert_eq!(client.unacknowledged_len(), 3, "all three still kept");
        answer.send(()).unwrap();
        slow.await.unwrap();
        log.write("the slow daemon answered 0 and died");

        let aggregator = RecordingAggregator::new(recordings.clone());
        let server = serve_once(&aggregator, &socket);
        client.send(numbered(4)).await.unwrap();
        client.flush_pending().await.unwrap();
        wait_until_acknowledged(&mut client).await;
        assert_eq!(client.confirmed_seq(), 4);
        assert_eq!(client.given_up_for_tests(), 0, "nothing given up");
        client.close().await.unwrap();
        server.await.unwrap().unwrap();

        let numbers = recorded_numbers(&recordings, "sess-slow");
        log.write(format!("recorded {numbers:?}"));
        assert_eq!(
            numbers,
            vec![1, 2, 3, 4],
            "no event the slow daemon read is lost"
        );
    }

    /// 5. A daemon that acknowledges nothing more costs the producer a
    /// bounded memory: past the bound the oldest frames are given up,
    /// counted, and claimed past on the next registration.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn unacknowledged_frames_are_bounded_and_the_oldest_given_up() {
        let tmp = tempfile::tempdir().unwrap();
        let socket = tmp.path().join("tm.sock");
        let _ = std::fs::remove_file(&socket);
        let mut listener = IpcListener::bind(&socket).unwrap();
        let silent = tokio::spawn(async move {
            let (mut stream, _) = listener.accept_with_peer().await.unwrap();
            let _registration = TaskManagerMessage::read_from(&mut stream).await.unwrap();
            let _request = TaskManagerMessage::read_from(&mut stream).await.unwrap();
            TaskManagerMessage::EventsAcknowledged(EventsAcknowledgedPayload {
                last_written_seq: 0,
            })
            .write_to(&mut stream)
            .await
            .unwrap();
            while TaskManagerMessage::read_from(&mut stream).await.is_ok() {}
        });

        let mut client =
            DaemonSessionClient::connected_to_for_tests("sess-bounded".to_string(), socket);
        let frame_size =
            TaskManagerMessage::SessionEventSeq(SessionEventSeqPayload::new(1, &numbered(1)))
                .to_length_prefixed_bytes()
                .len();
        client.set_unacked_limit_for_tests(2 * frame_size);
        client.send(numbered(1)).await.unwrap();
        // Probing keeps frames too, so wait for the daemon's answer itself.
        eventually_within("the first acknowledgement", Duration::from_secs(30), || {
            client.acknowledged_for_tests()
        })
        .await;
        assert_eq!(client.confirmed_seq(), 0);
        assert_eq!(client.unacknowledged_len(), 1);
        for n in 2..=10 {
            client.send(numbered(n)).await.unwrap();
        }
        assert_eq!(client.unacknowledged_len(), 2, "two frames fit the bound");
        assert_eq!(client.given_up_for_tests(), 8);
        assert_eq!(
            client.confirmed_seq(),
            8,
            "the next registration claims past them"
        );
        drop(client);
        silent.await.unwrap();
    }

    /// 5b. Events queued while the daemon cannot be reached share the same
    /// bound (issue 2026-12-04-the-recorders-memory-guard-ends-the-whole-
    /// agent-session-when-its-agent-builds: a daemon restart relinked one
    /// recorder 57 times while it reached its memory cap). Past it the oldest
    /// are given up and counted; the daemon, once back, is asked for what
    /// follows them and gets the newest, in order.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn events_queued_while_the_daemon_is_away_are_bounded_and_the_oldest_given_up() {
        let mut log = TestLog::new("pending-bounded");
        let tmp = tempfile::tempdir().unwrap();
        let socket = tmp.path().join("tm.sock");
        let _ = std::fs::remove_file(&socket);

        // Nothing listens yet: every send leaves its event queued.
        let mut client =
            DaemonSessionClient::connected_to_for_tests("sess-pending".to_string(), socket.clone());
        client.set_overall_timeout_for_tests(Duration::from_millis(200));
        let frame_size =
            TaskManagerMessage::SessionEventSeq(SessionEventSeqPayload::new(1, &numbered(1)))
                .to_length_prefixed_bytes()
                .len();
        client.set_unacked_limit_for_tests(2 * frame_size);
        for n in 1..=10 {
            let sent = client.send(numbered(n)).await;
            assert!(sent.is_err(), "no daemon: event {n} stays queued");
        }
        assert_eq!(client.pending_len(), 2, "two events fit the bound");
        assert_eq!(client.given_up_for_tests(), 8);
        assert_eq!(
            client.confirmed_seq(),
            8,
            "the next registration claims past them"
        );

        // The daemon comes back: it is asked for what follows the given-up
        // events, and gets the two kept, in order.
        let mut listener = IpcListener::bind(&socket).unwrap();
        let daemon = tokio::spawn(async move {
            let (mut stream, _) = listener.accept_with_peer().await.unwrap();
            let mut registration = None;
            let mut numbers = Vec::new();
            while let Ok(frame) = TaskManagerMessage::read_from(&mut stream).await {
                match frame {
                    // A producer registers as a runner, an older one as a
                    // session: both claim the last event it has delivered.
                    TaskManagerMessage::RegisterRunner(payload) => {
                        registration = Some(payload.last_event_seq);
                    }
                    TaskManagerMessage::RegisterSession(payload) => {
                        registration = Some(payload.last_event_seq);
                    }
                    TaskManagerMessage::SessionEventSeq(frame)
                        if frame.seq
                            != ah_core::task_manager_wire::DELIVERY_ACKNOWLEDGEMENTS_REQUEST_SEQ =>
                    {
                        numbers.push(frame.seq);
                    }
                    _ => {}
                }
            }
            (registration, numbers)
        });
        // The client sends only when asked to; past its backoff window the
        // next flush reconnects.
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while client.pending_len() > 0 {
            assert!(
                std::time::Instant::now() < deadline,
                "the queue drains once the daemon is back"
            );
            let _ = client.flush_pending().await;
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        client.close().await.ok();
        let (registration, numbers) = daemon.await.unwrap();
        log.write(format!("registration {registration:?}, frames {numbers:?}"));
        assert_eq!(registration, Some(8));
        assert_eq!(numbers, vec![9, 10]);
    }

    /// 6. A registration's count of a long recording holds no other session
    /// up: while one session's count waits, another session's events are
    /// written.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_registration_count_does_not_hold_up_other_sessions() {
        let tmp = tempfile::tempdir().unwrap();
        let socket = tmp.path().join("tm.sock");
        let recordings = tmp.path().join("recordings");
        let aggregator = RecordingAggregator::new(recordings.clone());
        let _ = std::fs::remove_file(&socket);
        let mut listener = IpcListener::bind(&socket).unwrap();
        let served = aggregator.clone();
        let server = tokio::spawn(async move {
            loop {
                let Ok((stream, peer)) = listener.accept_with_peer().await else {
                    return;
                };
                let aggregator = served.clone();
                tokio::spawn(async move {
                    let _ = aggregator.handle_connection_from(stream, peer).await;
                });
            }
        });

        let register = |session: &'static str| {
            let socket = socket.clone();
            async move {
                let mut producer = ah_ipc::connect(&socket).await.unwrap();
                TaskManagerMessage::RegisterSession(RegisterSessionPayload {
                    session_id: session.as_bytes().to_vec(),
                    last_event_seq: 0,
                })
                .write_to(&mut producer)
                .await
                .unwrap();
                producer
            }
        };
        let send = |n: u64| {
            TaskManagerMessage::SessionEventSeq(SessionEventSeqPayload::new(n, &numbered(n)))
        };

        // The other session registers and writes before any count is held.
        let mut other = register("sess-other").await;
        send(1).write_to(&mut other).await.unwrap();
        eventually_within(
            "the other session's first event",
            Duration::from_secs(10),
            || recorded_numbers(&recordings, "sess-other") == vec![1],
        )
        .await;

        aggregator.hold_registration_counts_for_tests(true);
        let _long = register("sess-long-recording").await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        send(2).write_to(&mut other).await.unwrap();
        eventually_within(
            "the other session's event while a registration counts",
            Duration::from_secs(10),
            || recorded_numbers(&recordings, "sess-other") == vec![1, 2],
        )
        .await;
        aggregator.hold_registration_counts_for_tests(false);
        server.abort();
    }

    /// What a test's thread logged (S4), one line per event: its level, its
    /// message and its fields as `name=value`.
    #[derive(Clone, Default)]
    struct CapturedLogs(Arc<Mutex<Vec<String>>>);

    impl CapturedLogs {
        fn install(&self) -> tracing::subscriber::DefaultGuard {
            use tracing_subscriber::layer::SubscriberExt;
            tracing::subscriber::set_default(tracing_subscriber::registry().with(self.clone()))
        }

        fn matching(&self, needle: &str) -> Vec<String> {
            let lines = self.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            lines.iter().filter(|line| line.contains(needle)).cloned().collect()
        }
    }

    impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for CapturedLogs {
        fn on_event(
            &self,
            event: &tracing::Event<'_>,
            _context: tracing_subscriber::layer::Context<'_, S>,
        ) {
            struct Line(String);
            impl tracing::field::Visit for Line {
                fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
                    if field.name() == "message" {
                        self.0.push_str(&format!(" {value}"));
                    } else {
                        self.0.push_str(&format!(" {}={value}", field.name()));
                    }
                }
                fn record_debug(
                    &mut self,
                    field: &tracing::field::Field,
                    value: &dyn std::fmt::Debug,
                ) {
                    if field.name() == "message" {
                        self.0.push_str(&format!(" {value:?}"));
                    } else {
                        self.0.push_str(&format!(" {}={value:?}", field.name()));
                    }
                }
            }
            let mut line = Line(event.metadata().level().to_string());
            event.record(&mut line);
            self.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).push(line.0);
        }
    }

    const CLAIM_GAP_WARNING: &str = "recorder claims more events than the recording holds";

    /// An aggregator over `dir` serving one connection on `dir/agg.sock`.
    fn claim_gap_server(dir: &std::path::Path) -> (PathBuf, tokio::task::JoinHandle<Result<()>>) {
        let aggregator = RecordingAggregator::new(dir.to_path_buf());
        let socket = dir.join("agg.sock");
        let mut listener = IpcListener::bind(&socket).unwrap();
        let server = tokio::spawn(async move {
            let (stream, peer) = listener.accept_with_peer().await.unwrap();
            aggregator.handle_connection_from(stream, peer).await
        });
        (socket, server)
    }

    /// A runner that registers and asks for acknowledgements in one write, as
    /// `DaemonSessionClient` does, claiming 7 events of a recording that holds
    /// none: one warning names the runner, its protocol version, its
    /// acknowledged delivery and its executable (S4).
    #[tokio::test]
    async fn a_claim_gap_names_a_runner_that_asks_for_acknowledgements() {
        let logs = CapturedLogs::default();
        let _guard = logs.install();
        let tmp = tempfile::tempdir().unwrap();
        let (socket, server) = claim_gap_server(tmp.path());
        let mut client = ah_ipc::connect(&socket).await.unwrap();
        let mut bytes = TaskManagerMessage::RegisterRunner(RegisterRunnerPayload {
            session_id: b"gap-runner".to_vec(),
            runner_protocol_version: RUNNER_PROTOCOL_VERSION_CURRENT,
            last_event_seq: 7,
        })
        .to_length_prefixed_bytes();
        bytes.extend(
            TaskManagerMessage::SessionEventSeq(
                SessionEventSeqPayload::delivery_acknowledgements_request(),
            )
            .to_length_prefixed_bytes(),
        );
        client.write_all(&bytes).await.unwrap();
        eventually_within("the claim gap warning", Duration::from_secs(10), || {
            !logs.matching(CLAIM_GAP_WARNING).is_empty()
        })
        .await;
        client.shutdown().await.ok();
        drop(client);
        let _ = server.await;
        let warnings = logs.matching(CLAIM_GAP_WARNING);
        assert_eq!(warnings.len(), 1, "one warning: {warnings:#?}");
        let warning = &warnings[0];
        for field in [
            "claimed_last_seq=7".to_string(),
            "on_disk_max=0".to_string(),
            "registration=runner".to_string(),
            format!("runner_protocol_version={RUNNER_PROTOCOL_VERSION_CURRENT}"),
        ] {
            assert!(warning.contains(&field), "{field} in {warning}");
        }
        assert!(
            warning.contains("acked_delivery=true"),
            "acked_delivery was not true for a producer that asked for acknowledgements: {warning}"
        );
        // The test binary is no store path: named `other`, never by its path.
        assert!(
            warning.contains("producer_exe=other") || warning.contains("producer_exe=/nix/store/"),
            "{warning}"
        );
        assert!(
            !warning.contains("/home/"),
            "no home path in the warning: {warning}"
        );
    }

    /// The older handshake, then a numbered frame and no request: the warning
    /// says `registration=session` and `acked_delivery=false` (S4).
    #[tokio::test]
    async fn a_claim_gap_of_a_producer_without_acknowledgements_says_so() {
        let logs = CapturedLogs::default();
        let _guard = logs.install();
        let tmp = tempfile::tempdir().unwrap();
        let (socket, server) = claim_gap_server(tmp.path());
        let mut client = ah_ipc::connect(&socket).await.unwrap();
        TaskManagerMessage::RegisterSession(RegisterSessionPayload {
            session_id: b"gap-session".to_vec(),
            last_event_seq: 7,
        })
        .write_to(&mut client)
        .await
        .unwrap();
        let event = SessionEvent::status(SessionStatus::Running, 1);
        TaskManagerMessage::SessionEventSeq(SessionEventSeqPayload::new(8, &event))
            .write_to(&mut client)
            .await
            .unwrap();
        eventually_within("the claim gap warning", Duration::from_secs(10), || {
            !logs.matching(CLAIM_GAP_WARNING).is_empty()
        })
        .await;
        client.shutdown().await.ok();
        drop(client);
        let _ = server.await;
        let warnings = logs.matching(CLAIM_GAP_WARNING);
        assert_eq!(warnings.len(), 1, "one warning: {warnings:#?}");
        for field in [
            "registration=session",
            "runner_protocol_version=none",
            "acked_delivery=false",
        ] {
            assert!(warnings[0].contains(field), "{field} in {}", warnings[0]);
        }
    }

    /// A producer that registers past its recording and closes at once: one
    /// warning, `acked_delivery=unknown` (S4).
    #[tokio::test]
    async fn a_claim_gap_of_a_connection_that_ends_at_once_is_unknown() {
        let logs = CapturedLogs::default();
        let _guard = logs.install();
        let tmp = tempfile::tempdir().unwrap();
        let (socket, server) = claim_gap_server(tmp.path());
        let mut client = ah_ipc::connect(&socket).await.unwrap();
        TaskManagerMessage::RegisterSession(RegisterSessionPayload {
            session_id: b"gap-closed".to_vec(),
            last_event_seq: 7,
        })
        .write_to(&mut client)
        .await
        .unwrap();
        client.shutdown().await.ok();
        drop(client);
        let _ = server.await;
        let warnings = logs.matching(CLAIM_GAP_WARNING);
        assert_eq!(warnings.len(), 1, "one warning: {warnings:#?}");
        assert!(
            warnings[0].contains("acked_delivery=unknown"),
            "{}",
            warnings[0]
        );
    }

    /// No gap, no warning, and the producer's executable is not read (S4).
    #[tokio::test]
    async fn a_registration_without_a_claim_gap_reads_no_executable() {
        let logs = CapturedLogs::default();
        let _guard = logs.install();
        let tmp = tempfile::tempdir().unwrap();
        let reads_before = PRODUCER_EXE_READS.load(Ordering::Relaxed);
        let (socket, server) = claim_gap_server(tmp.path());
        let mut client = ah_ipc::connect(&socket).await.unwrap();
        TaskManagerMessage::RegisterSession(RegisterSessionPayload {
            session_id: b"no-gap".to_vec(),
            last_event_seq: 0,
        })
        .write_to(&mut client)
        .await
        .unwrap();
        client.shutdown().await.ok();
        drop(client);
        let _ = server.await;
        assert!(
            logs.matching(CLAIM_GAP_WARNING).is_empty(),
            "no warning without a gap"
        );
        assert_eq!(
            PRODUCER_EXE_READS.load(Ordering::Relaxed),
            reads_before,
            "an executable was read for a registration with no claim gap"
        );
    }

    /// A producer that registers past its recording and then sends nothing,
    /// its connection open: the warning comes at the bound, `unknown`, and
    /// once only, also when frames follow (S4).
    #[tokio::test]
    async fn a_claim_gap_of_a_silent_connection_is_warned_at_the_bound() {
        CLAIM_GAP_ACK_BOUND_MS.store(200, Ordering::Relaxed);
        let logs = CapturedLogs::default();
        let _guard = logs.install();
        let tmp = tempfile::tempdir().unwrap();
        let (socket, server) = claim_gap_server(tmp.path());
        let mut client = ah_ipc::connect(&socket).await.unwrap();
        TaskManagerMessage::RegisterSession(RegisterSessionPayload {
            session_id: b"gap-silent".to_vec(),
            last_event_seq: 7,
        })
        .write_to(&mut client)
        .await
        .unwrap();
        eventually_within(
            "the claim gap warning at the bound",
            Duration::from_secs(10),
            || !logs.matching(CLAIM_GAP_WARNING).is_empty(),
        )
        .await;
        TaskManagerMessage::SessionEventSeq(
            SessionEventSeqPayload::delivery_acknowledgements_request(),
        )
        .write_to(&mut client)
        .await
        .unwrap();
        client.shutdown().await.ok();
        drop(client);
        let _ = server.await;
        let warnings = logs.matching(CLAIM_GAP_WARNING);
        assert_eq!(warnings.len(), 1, "warned once: {warnings:#?}");
        assert!(
            warnings[0].contains("acked_delivery=unknown"),
            "{}",
            warnings[0]
        );
    }

    /// Only a program of a Nix store entry is named; any other path is not
    /// (it may be a home directory's) (S4).
    #[test]
    fn a_producer_executable_is_named_only_by_its_store_path() {
        use std::path::Path;
        let store = "/nix/store/0a1b2c3d4e5f-agent-harbor-0.6.22/bin/ah";
        assert_eq!(store_exe_path(Path::new(store)).as_deref(), Some(store));
        assert_eq!(
            store_exe_path(Path::new(&format!("{store} (deleted)"))).as_deref(),
            Some(store)
        );
        for other in [
            "/home/someone/.cargo/bin/ah",
            "/home/someone/ah/target/debug/ah",
            "/nix/store/0a1b2c3d4e5f-agent-harbor-0.6.22/libexec/ah",
            "/nix/store/0a1b2c3d4e5f-agent-harbor-0.6.22/bin/ah/more",
            "/nix/store/../bin/ah",
            "/nix/store/0a1b2c3d4e5f-x/bin/",
            "/usr/bin/ah",
        ] {
            assert_eq!(store_exe_path(Path::new(other)), None, "{other}");
        }
    }
}
