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
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::Duration;

use ah_core::EventStoragePolicy;
use ah_core::task_manager_wire::{
    RUNNER_PROTOCOL_VERSION_CURRENT, RUNNER_PROTOCOL_VERSION_MIN_SUPPORTED, RegisterRunnerPayload,
    RegisterSessionPayload, SessionEventSeqPayload, TaskManagerMessage,
    runner_protocol_version_supported,
};
use ah_local_db::{AnyPool, RecordingsIndexStore};
use ah_recorder::format::{EVENT_TAG_AGENT_MESSAGE, RecAgentEvent, Record};
use ah_recorder::writer::now_ns;
use ah_rest_api_contract::{SessionEvent, SessionLogLevel, SessionStatus};
use ah_rest_server::ahr_events::{
    AhrEventWriterRegistry, count_agent_events, events_ahr_path, visit_session_info_events,
};
use ah_rest_server::tray_metrics::TokenRateAggregator;
use anyhow::{Context, Result, bail};

use crate::uploader::{AhrUploader, EncodedFrame};
use ah_ipc::BoxedIpcStream;
use std::sync::Mutex;
use tokio::io::AsyncWriteExt;
use tracing::{debug, warn};

const DEFAULT_DISCONNECTED_RECORDER_GRACE: Duration = Duration::from_secs(2);

/// Wall-clock bound on [`DaemonSessionClient::close`]'s final best-effort
/// flush.
///
/// This is deliberately NOT `overall_timeout`
/// (= `client::DEFAULT_DAEMON_DISCOVERY_TIMEOUT`, 120 s). That budget belongs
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
}

struct RecordingAggregatorInner {
    registry: AhrEventWriterRegistry,
    recordings_dir: PathBuf,
    next_event_idx: AtomicU32,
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
    next_connection_generation: AtomicU64,
    session_connections: Mutex<HashMap<String, SessionConnectionState>>,
    disconnected_recorder_grace: Duration,
    /// Session recordings present when this aggregator instance was created.
    /// Startup reconciliation is delayed for reconnect grace, so scanning the
    /// directory at execution time would also capture sessions launched by the
    /// new daemon and incorrectly classify them as leftovers from a crash.
    startup_reconciliation_candidates: BTreeSet<String>,
}

#[derive(Clone)]
struct RecordingIndexUpdater {
    pool: AnyPool,
    recordings_dir: PathBuf,
}

impl RecordingIndexUpdater {
    async fn update(&self, session_id: String, acknowledged_seq: u64) -> Result<()> {
        let events_path = events_ahr_path(&self.recordings_dir, &session_id);
        let store = RecordingsIndexStore::new(&self.pool);
        store
            .ensure_row(&session_id, &events_path.to_string_lossy())
            .await
            .with_context(|| format!("ensuring recordings_index row for {session_id}"))?;
        if acknowledged_seq > 0 {
            store
                .bump_acknowledged_seq(&session_id, acknowledged_seq as i64)
                .await
                .with_context(|| {
                    format!(
                        "bumping recordings_index acknowledged_seq for {session_id} to {acknowledged_seq}"
                    )
                })?;
        }
        Ok(())
    }

    fn spawn_update(&self, session_id: String, acknowledged_seq: u64) {
        let this = self.clone();
        tokio::spawn(async move {
            if let Err(err) = this.update(session_id.clone(), acknowledged_seq).await {
                warn!(
                    session_id = %session_id,
                    acknowledged_seq,
                    error = %err,
                    "failed to update daemon-local recordings_index row"
                );
            }
        });
    }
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
        recordings_index_pool: Option<AnyPool>,
    ) -> Self {
        Self::with_uploader_and_disconnect_grace(
            recordings_dir,
            tray_metrics,
            uploader,
            recordings_index_pool,
            DEFAULT_DISCONNECTED_RECORDER_GRACE,
        )
    }

    fn with_uploader_and_disconnect_grace(
        recordings_dir: PathBuf,
        tray_metrics: Option<Arc<TokenRateAggregator>>,
        uploader: Option<AhrUploader>,
        recordings_index_pool: Option<AnyPool>,
        disconnected_recorder_grace: Duration,
    ) -> Self {
        let startup_reconciliation_candidates =
            capture_startup_reconciliation_candidates(&recordings_dir);
        let registry =
            AhrEventWriterRegistry::new(recordings_dir.clone(), EventStoragePolicy::AhrOnly);
        let recordings_index = recordings_index_pool.map(|pool| RecordingIndexUpdater {
            pool,
            recordings_dir: recordings_dir.clone(),
        });
        Self {
            inner: Arc::new(RecordingAggregatorInner {
                registry,
                recordings_dir,
                next_event_idx: AtomicU32::new(0),
                tray_metrics,
                last_seen_seq: Mutex::new(HashMap::new()),
                event_counts: Mutex::new(HashMap::new()),
                uploader,
                recordings_index,
                next_connection_generation: AtomicU64::new(0),
                session_connections: Mutex::new(HashMap::new()),
                disconnected_recorder_grace,
                startup_reconciliation_candidates,
            }),
            prompt_controller: None,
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
    /// (`issues/2026-10-07-a-detached-empty-start-hands-back-an-id-no-agent-listens-on.md`).
    #[must_use]
    pub fn with_prompt_subscriber_controller(
        mut self,
        controller: Option<Arc<dyn ah_rest_server::dependencies::TaskController>>,
    ) -> Self {
        self.prompt_controller = controller;
        self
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
        )
    }

    /// Borrow the underlying registry. Useful for callers that want to
    /// finalize sessions explicitly; not used by `handle_connection`.
    pub fn registry(&self) -> &AhrEventWriterRegistry {
        &self.inner.registry
    }

    /// Reconcile AHR sessions that were left non-terminal before this daemon
    /// process started, for example because the previous daemon died before it
    /// could observe recorder disconnects.
    ///
    /// This task waits for the disconnected-recorder grace period before
    /// scanning so a recorder that survived a transient daemon restart can
    /// reconnect and keep the session running. Sessions with no active
    /// recorder after the grace period are marked stopped.
    pub fn spawn_startup_stale_recording_reconciliation(&self) {
        let this = self.clone();
        tokio::spawn(async move {
            let grace = this.inner.disconnected_recorder_grace;
            if !grace.is_zero() {
                tokio::time::sleep(grace).await;
            }
            let marked = this.reconcile_stale_recordings_on_startup();
            if marked > 0 {
                tracing::info!(
                    marked,
                    "marked stale non-terminal recording sessions as stopped on daemon startup"
                );
            }
        });
    }

    #[doc(hidden)]
    pub fn mark_stale_recordings_stopped_for_tests(&self) -> usize {
        self.reconcile_stale_recordings_on_startup()
    }

    /// Immediately reconcile non-terminal recordings left by a previous daemon.
    /// Production daemon startup normally uses
    /// [`Self::spawn_startup_stale_recording_reconciliation`] so live recorders
    /// have a reconnect grace period.
    pub fn reconcile_stale_recordings_on_startup(&self) -> usize {
        self.mark_stale_recordings_stopped()
    }

    /// Read frames from `stream` until EOF, writing each one to the
    /// session's `events.ahr` file. The first frame MUST be
    /// `TaskManagerMessage::RegisterSession`; otherwise the function
    /// returns an error and the caller is expected to drop the stream.
    pub async fn handle_connection(&self, mut stream: BoxedIpcStream) -> Result<()> {
        let first = TaskManagerMessage::read_from(&mut stream)
            .await
            .context("reading RegisterSession handshake from recorder")?;

        let (session_id, claimed_last_seq, runner_protocol_version) = match first {
            TaskManagerMessage::RegisterSession(payload) => {
                let session_id = String::from_utf8(payload.session_id)
                    .context("session id is not valid UTF-8")?;
                (
                    session_id,
                    payload.last_event_seq,
                    RUNNER_PROTOCOL_VERSION_MIN_SUPPORTED,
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
            TaskManagerMessage::RegisterRecorderControl(payload) => {
                let session_socket = payload.session_socket_path();
                let session_id = String::from_utf8(payload.session_id)
                    .context("recorder control session id is not valid UTF-8")?;
                // Same path-safety rule as RegisterSession: the controller keys
                // its terminal backlog and input routes by this id.
                if !ah_rest_server::ahr_events::is_safe_session_id_component(&session_id) {
                    bail!(
                        "RegisterRecorderControl rejected: session_id {session_id:?} is not a \
                         safe path component"
                    );
                }
                return self.serve_recorder_control(stream, session_id, session_socket).await;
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

        // Initialize / update the per-session de-dup cursor based on the
        // claim from the recorder and what's already on disk. We prefer
        // an existing in-memory cursor (set by an earlier connection
        // within this daemon's lifetime) since it's strictly more
        // up-to-date than disk.
        self.initialize_session_cursor(&session_id, claimed_last_seq);
        self.sync_recordings_index(&session_id).await;
        let connection_generation = self.register_session_connection(&session_id);

        debug!(
            session_id = %session_id,
            claimed_last_seq,
            runner_protocol_version,
            "RecordingAggregator: session registered (M9 resume)"
        );

        let disconnected_status = loop {
            match TaskManagerMessage::read_from(&mut stream).await {
                Ok(msg) => self.dispatch(&session_id, msg).await,
                Err(err) if is_eof(&err) => {
                    debug!(session_id = %session_id, "recorder closed task_manager_sock connection");
                    break SessionStatus::Stopped;
                }
                Err(err) => {
                    warn!(
                        session_id = %session_id,
                        error = %err,
                        "task_manager_sock read failed; closing connection"
                    );
                    break SessionStatus::Failed;
                }
            }
        };

        // Flush any buffered events without finalizing — the recorder may
        // reconnect (M9) and continue streaming for the same session.
        self.inner.registry.flush_session(&session_id);
        self.sync_recordings_index(&session_id).await;
        self.schedule_disconnected_recorder_marker(
            &session_id,
            connection_generation,
            disconnected_status,
        );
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
    /// This connection is deliberately NOT a session-event connection: it does
    /// not take part in the disconnected-recorder status bookkeeping, which
    /// belongs to the recorder's `DaemonSessionClient` connection. Without a
    /// controller (a daemon serving no REST) the frames have nowhere to go, but
    /// the connection is still held open and drained rather than dropped, so
    /// the recorder does not see a dead channel.
    async fn serve_recorder_control(
        &self,
        stream: BoxedIpcStream,
        session_id: String,
        session_socket: Option<PathBuf>,
    ) -> Result<()> {
        let (mut reader, mut writer) = tokio::io::split(stream);
        let (sender, mut outbound) = tokio::sync::mpsc::unbounded_channel::<TaskManagerMessage>();

        let attached = match self.prompt_controller.as_ref() {
            Some(controller) => match controller
                .attach_recorder_control(&session_id, sender.clone(), session_socket)
                .await
            {
                Ok(()) => true,
                Err(err) => {
                    warn!(
                        session_id = %session_id,
                        error = %err,
                        "task controller refused the recorder's control connection; \
                         its PTY cannot be steered from this daemon"
                    );
                    false
                }
            },
            None => {
                debug!(
                    session_id = %session_id,
                    "no task controller in this daemon; recorder control frames are drained"
                );
                false
            }
        };

        let writer_task = tokio::spawn(async move {
            while let Some(frame) = outbound.recv().await {
                if frame.write_to(&mut writer).await.is_err() {
                    break;
                }
            }
        });

        debug!(session_id = %session_id, attached, "RecordingAggregator: recorder control registered");
        loop {
            match TaskManagerMessage::read_from(&mut reader).await {
                Ok(msg) => self.dispatch(&session_id, msg).await,
                Err(err) if is_eof(&err) => {
                    debug!(session_id = %session_id, "recorder closed its control connection");
                    break;
                }
                Err(err) => {
                    warn!(
                        session_id = %session_id,
                        error = %err,
                        "recorder control connection read failed; closing it"
                    );
                    break;
                }
            }
        }

        if attached {
            if let Some(controller) = self.prompt_controller.as_ref() {
                controller.detach_recorder_control(&session_id, &sender).await;
            }
        }
        // The peer is gone; nothing queued for it can be delivered.
        writer_task.abort();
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
        generation
    }

    fn schedule_disconnected_recorder_marker(
        &self,
        session_id: &str,
        connection_generation: u64,
        disconnected_status: SessionStatus,
    ) {
        let should_schedule = {
            let mut guard = match self.inner.session_connections.lock() {
                Ok(g) => g,
                Err(poisoned) => poisoned.into_inner(),
            };
            let Some(state) = guard.get_mut(session_id) else {
                return;
            };
            state.active_generations.remove(&connection_generation);
            state.generation == connection_generation
                && state.active_generations.is_empty()
                && state.last_status.as_ref().is_some_and(|status| !is_terminal_status(status))
        };

        if !should_schedule {
            return;
        }

        let this = self.clone();
        let session_id = session_id.to_string();
        let grace = self.inner.disconnected_recorder_grace;
        tokio::spawn(async move {
            if !grace.is_zero() {
                tokio::time::sleep(grace).await;
            }
            this.mark_disconnected_recorder_if_stale(
                &session_id,
                connection_generation,
                disconnected_status,
            )
            .await;
        });
    }

    async fn mark_disconnected_recorder_if_stale(
        &self,
        session_id: &str,
        connection_generation: u64,
        disconnected_status: SessionStatus,
    ) {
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

        let ts = chrono::Utc::now().timestamp_millis() as u64;
        let event = SessionEvent::status(disconnected_status, ts);
        self.write_event(session_id, &event);
        self.inner.registry.flush_session(session_id);
        self.sync_recordings_index(session_id).await;
    }

    fn mark_stale_recordings_stopped(&self) -> usize {
        let mut marked = 0;
        for session_id in &self.inner.startup_reconciliation_candidates {
            if self.session_has_active_connection(session_id) {
                continue;
            }

            let events_path = events_ahr_path(&self.inner.recordings_dir, session_id);
            if !is_regular_recording_candidate(&self.inner.recordings_dir, session_id) {
                continue;
            }
            let Ok(status) = latest_status_from_events_file(&events_path) else {
                continue;
            };
            let Some(status) = status else {
                continue;
            };
            if is_terminal_status(&status) {
                continue;
            }

            let ts = chrono::Utc::now().timestamp_millis() as u64;
            let event = SessionEvent::status(SessionStatus::Stopped, ts);
            self.write_event(session_id, &event);
            self.inner.registry.flush_session(session_id);
            self.spawn_recordings_index_sync(session_id);
            marked += 1;
        }
        marked
    }

    fn session_has_active_connection(&self, session_id: &str) -> bool {
        let guard = match self.inner.session_connections.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.get(session_id).is_some_and(|state| !state.active_generations.is_empty())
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
        state.last_status = Some(status);
    }

    /// On `RegisterSession`, reconcile the recorder's claimed `last_event_seq`
    /// with what the daemon has already persisted on disk for this session.
    ///
    /// Behavior:
    /// - If we already have an in-memory cursor (this daemon has seen this
    ///   session before during its current lifetime), keep it. It is
    ///   monotonic and authoritative.
    /// - Otherwise: open `events.ahr` (if any), count records, set the
    ///   cursor to the max seq present.
    /// - If the recorder claims it has confirmed more than what's on
    ///   disk, log a warning and trust the file's max — the recorder
    ///   will replay the missing events and dedup will keep them.
    fn initialize_session_cursor(&self, session_id: &str, claimed_last_seq: u64) {
        let mut guard = match self.inner.last_seen_seq.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        if guard.contains_key(session_id) {
            return;
        }
        let path = events_ahr_path(&self.inner.recordings_dir, session_id);
        let on_disk_max = if path.exists() {
            // We persist `event_idx` in the AHR record. For sessions that
            // wrote via the legacy globally-incrementing index (M7 pre-M9
            // events), the durable count is the number of agent events; the
            // highest seq we expose to the producer is the count itself,
            // since M9 recorders assign seq starting from 1. This conflates
            // seq with arrival order, which is fine — the producer's
            // sequencing is private.
            match count_agent_events(&path) {
                Ok(events) => events as u64,
                Err(err) => {
                    warn!(
                        session_id = %session_id,
                        error = %err,
                        "failed to count events.ahr for resume; assuming empty"
                    );
                    0
                }
            }
        } else {
            0
        };

        let cursor = if claimed_last_seq <= on_disk_max {
            on_disk_max
        } else {
            // Producer claims more durable than the daemon actually has.
            // Trust the producer's view and let it re-send: setting the
            // cursor to claimed_last_seq prevents older events from
            // sneaking in but accepts everything > claimed.
            warn!(
                session_id = %session_id,
                claimed_last_seq,
                on_disk_max,
                "recorder claims more durable than daemon has; trusting producer view"
            );
            claimed_last_seq
        };

        guard.insert(session_id.to_string(), cursor);
        drop(guard);

        let mut counts = match self.inner.event_counts.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        counts.entry(session_id.to_string()).or_insert(on_disk_max);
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

    fn spawn_recordings_index_ack_update(&self, session_id: &str, acknowledged_seq: u64) {
        let Some(index) = self.inner.recordings_index.as_ref() else {
            return;
        };
        index.spawn_update(session_id.to_string(), acknowledged_seq);
    }

    fn spawn_recordings_index_sync(&self, session_id: &str) {
        if self.inner.recordings_index.is_none() {
            return;
        }
        let this = self.clone();
        let session_id = session_id.to_string();
        tokio::spawn(async move {
            this.sync_recordings_index(&session_id).await;
        });
    }

    async fn sync_recordings_index(&self, session_id: &str) {
        let Some(index) = self.inner.recordings_index.as_ref() else {
            return;
        };
        let acknowledged_seq = self.current_session_event_count(session_id);
        if let Err(err) = index.update(session_id.to_string(), acknowledged_seq).await {
            warn!(
                session_id = %session_id,
                acknowledged_seq,
                error = %err,
                "failed to synchronize daemon-local recordings_index row"
            );
        }
    }

    /// Returns true if the event was newly accepted (and the cursor was
    /// advanced); false if it's a duplicate that should be dropped.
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
        // The runner names only its session; the row names the owning tenant.
        let tenant =
            match ah_local_db::SessionStore::tenant_id_for_session(&index.pool, session_id).await {
                Ok(Some(org_id)) => match ah_local_db::TenantId::new(org_id) {
                    Ok(org_id) => ah_local_db::TenantContext::new(org_id),
                    Err(error) => {
                        warn!(%session_id, %error, "Session row names an invalid tenant");
                        return;
                    }
                },
                Ok(None) => return,
                Err(error) => {
                    warn!(%session_id, %error, "Could not resolve the session's tenant");
                    return;
                }
            };
        let store = ah_local_db::SessionStore::new(&index.pool, &tenant);
        if let Err(error) = store.update_selected_model(session_id, model).await {
            warn!(%session_id, %error, "Could not persist acknowledged session model");
        }
    }

    /// Hand a recorder's terminal frame to the controller's follower hub.
    async fn publish_terminal_frame(&self, session_id: &str, frame: TaskManagerMessage) {
        if let Some(controller) = self.prompt_controller.as_ref() {
            controller.publish_terminal_frame(session_id, frame).await;
        }
    }

    async fn dispatch(&self, session_id: &str, msg: TaskManagerMessage) {
        match msg {
            TaskManagerMessage::SessionEvent(event) => {
                self.write_event(session_id, &event);
                self.persist_selected_model(session_id, &event).await;
            }
            TaskManagerMessage::SessionEventSeq(payload) => {
                if !self.try_accept_seq(session_id, payload.seq) {
                    debug!(
                        session_id = %session_id,
                        seq = payload.seq,
                        "Dropping duplicate SessionEventSeq frame"
                    );
                    return;
                }
                let seq = payload.seq;
                match payload.decode_event() {
                    Ok(event) => {
                        self.write_event(session_id, &event);
                        self.persist_selected_model(session_id, &event).await;
                        self.enqueue_upstream(session_id, seq, &event);
                    }
                    Err(err) => {
                        warn!(
                            session_id = %session_id,
                            ?err,
                            "Failed to decode inner SessionEvent from SessionEventSeq"
                        );
                    }
                }
            }
            // PtyData / PtyResize / PtyExit / CommandChunk / ExitStatus /
            // SessionFileEvent are recorder→aggregator informational
            // frames. AhrEventWriterRegistry only persists SessionEvent
            // payloads today.
            TaskManagerMessage::CommandChunk(chunk) => {
                self.publish_terminal_frame(session_id, TaskManagerMessage::CommandChunk(chunk.clone()))
                    .await;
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
                self.publish_terminal_frame(session_id, TaskManagerMessage::PtyExit(code)).await;
                let ts = chrono::Utc::now().timestamp_millis() as u64;
                let event = SessionEvent::log(
                    SessionLogLevel::Info,
                    format!("[pty:exit] code={code}"),
                    None,
                    ts,
                );
                self.write_event(session_id, &event);
            }
            TaskManagerMessage::ExitStatus(code) => {
                let ts = chrono::Utc::now().timestamp_millis() as u64;
                let event = SessionEvent::log(
                    SessionLogLevel::Info,
                    format!("[exit] status={code}"),
                    None,
                    ts,
                );
                self.write_event(session_id, &event);
            }
            // The terminal stream itself. The recorder persists it to its own
            // `recording.ahr`; here it only has to reach terminal followers.
            frame @ (TaskManagerMessage::PtyData(_) | TaskManagerMessage::PtyResize(_)) => {
                self.publish_terminal_frame(session_id, frame).await;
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
            | TaskManagerMessage::ProducerDrained(_) => {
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
            | TaskManagerMessage::DeliverQuestionAnswer(_) => {
                warn!(
                    session_id = %session_id,
                    "Discarding server-to-recorder frame received on task_manager_sock"
                );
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
        }
    }

    fn write_event(&self, session_id: &str, event: &SessionEvent) {
        if let SessionEvent::Status(status) = event {
            self.record_session_status(session_id, status.status.clone());
        }
        if let Some(tray) = self.inner.tray_metrics.as_ref() {
            tray.record_event(session_id, event);
        }
        self.ensure_session_event_count_entry(session_id);
        let idx = self.inner.next_event_idx.fetch_add(1, Ordering::Relaxed);
        match self.inner.registry.write_event(session_id, event, idx) {
            Ok(()) => {
                let acknowledged_seq = self.increment_session_event_count(session_id);
                self.spawn_recordings_index_ack_update(session_id, acknowledged_seq);
            }
            Err(err) => {
                warn!(
                    session_id = %session_id,
                    error = %err,
                    "RecordingAggregator: AHR write failed"
                );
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

fn capture_startup_reconciliation_candidates(recordings_dir: &std::path::Path) -> BTreeSet<String> {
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

fn latest_status_from_events_file(path: &std::path::Path) -> Result<Option<SessionStatus>> {
    let mut latest = None;
    visit_session_info_events(path, |event| {
        if let SessionEvent::Status(status) = event {
            latest = Some(status.status);
        }
    })?;
    Ok(latest)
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
        TaskManagerMessage::BacklogFloor(_) => "BacklogFloor",
        TaskManagerMessage::RegisterPromptSubscriber(_) => "RegisterPromptSubscriber",
        TaskManagerMessage::RegisterRecorderControl(_) => "RegisterRecorderControl",
        TaskManagerMessage::SendPromptOperation(_) => "SendPromptOperation",
        TaskManagerMessage::PromptDeliveryAck(_) => "PromptDeliveryAck",
        TaskManagerMessage::PromptSubscriberReady(_) => "PromptSubscriberReady",
        TaskManagerMessage::TerminalStatusPublished(_) => "TerminalStatusPublished",
        TaskManagerMessage::ProducerDrained(_) => "ProducerDrained",
    }
}

fn is_eof(err: &std::io::Error) -> bool {
    matches!(
        err.kind(),
        std::io::ErrorKind::UnexpectedEof | std::io::ErrorKind::ConnectionAborted
    )
}

/// Default recordings root: honors `AH_RECORDINGS_DIR`, otherwise
/// `${data_dir}/agent-harbor/recordings/`.
pub fn default_recordings_dir() -> PathBuf {
    if let Ok(p) = std::env::var("AH_RECORDINGS_DIR") {
        return PathBuf::from(p);
    }
    // An EMPTY `AH_HOME` is not a home: `PathBuf::from("").join("recordings")`
    // is the relative path `recordings`, which silently roots every recording at
    // the process cwd. Treat it as unset, matching `ah_core::user_home`.
    if let Some(ah_home) =
        std::env::var_os("AH_HOME").filter(|value| !value.is_empty()).map(PathBuf::from)
    {
        return ah_home.join("recordings");
    }
    // Recordings are state Agent Harbor writes, so the fallback must stay inside
    // the home this process was told to use. `dirs::data_dir()` does follow a
    // `USERPROFILE` override, but it returns `None` when `AppData\Roaming` is
    // absent beneath the resolved profile — which is exactly what a freshly
    // created isolated home looks like — and the old fallback then went through
    // `dirs::home_dir()`, i.e. `SHGetKnownFolderPath(FOLDERID_Profile)`, which
    // ignores `HOME`/`USERPROFILE` and hands back the developer's real profile.
    // So on Windows the fallback fired precisely when isolation was in effect,
    // and defeated it.
    let base = dirs::data_dir()
        .or_else(|| {
            ah_core::resolve_effective_user_home().map(|home| home.join(".local").join("share"))
        })
        .unwrap_or_else(|| PathBuf::from("."));
    crate::paths::with_worktree_isolation(base.join("agent-harbor")).join("recordings")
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
/// Confirmation model: "bytes flushed = durable enough". We bump
/// `confirmed_seq` after each successful `flush()`. Per-event acks are
/// a future optimization.
pub struct DaemonSessionClient {
    session_id: String,
    pid_file_path: PathBuf,
    control_sock_path: PathBuf,
    spawn_policy: SpawnPolicy,
    next_seq: u64,
    confirmed_seq: u64,
    pending: std::collections::VecDeque<(u64, SessionEvent)>,
    stream: Option<BoxedIpcStream>,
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
            stream: None,
            backoff_ms: 0,
            retry_not_before: None,
            // Generous: a cold daemon start under heavy host load is CPU/IO
            // starved and can take tens of seconds, and it may even lose an
            // init race and need a respawn (both handled inside
            // `ensure_daemon_running`). The previous 5s budget was the
            // documented cause of per-command recording failing to reach its
            // own healthy daemon under concurrent load.
            overall_timeout: crate::client::DEFAULT_DAEMON_DISCOVERY_TIMEOUT,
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
            stream: None,
            backoff_ms: 0,
            retry_not_before: None,
            overall_timeout: Duration::from_secs(5),
            runner_protocol_version: runner_protocol_version_from_env(),
        }
    }

    /// Highest seq we believe is durable on the daemon side. Survives
    /// reconnects.
    pub fn confirmed_seq(&self) -> u64 {
        self.confirmed_seq
    }

    /// Append an event. Assigns the next monotonic seq, queues it, and
    /// attempts to flush. Reconnects on transport failure.
    pub async fn send(&mut self, event: SessionEvent) -> Result<()> {
        self.next_seq += 1;
        let seq = self.next_seq;
        self.pending.push_back((seq, event));
        self.flush_pending().await
    }

    /// Drain `pending` over the current connection. Reconnects on
    /// transport failure. Bounded by `overall_timeout` per reconnect
    /// attempt, with exponential backoff between retries.
    pub async fn flush_pending(&mut self) -> Result<()> {
        if self.pending.is_empty() {
            return Ok(());
        }
        if self.stream.is_none() {
            self.reconnect().await?;
        }
        // Best-effort drain: any write failure aborts the loop and the
        // remaining items stay in `pending`.
        while let Some((seq, event)) = self.pending.front().cloned() {
            let stream = match self.stream.as_mut() {
                Some(s) => s,
                None => return Ok(()),
            };
            let frame =
                TaskManagerMessage::SessionEventSeq(SessionEventSeqPayload::new(seq, &event));
            let bytes = frame.to_length_prefixed_bytes();
            if let Err(err) = stream.write_all(&bytes).await {
                warn!(
                    session_id = %self.session_id,
                    seq,
                    ?err,
                    "DaemonSessionClient: write failed; will reconnect on next send"
                );
                self.stream = None;
                return Ok(());
            }
            // Treat a successful write as durable enough — see module
            // docs. Per-event ack is a future optimization.
            self.confirmed_seq = seq;
            self.pending.pop_front();
        }
        if let Some(stream) = self.stream.as_mut() {
            let _ = stream.flush().await;
        }
        Ok(())
    }

    /// Discover or spawn the daemon, connect to its `task_manager_sock`,
    /// and send the opening `RegisterSession { last_event_seq:
    /// confirmed_seq }`. Returns Ok(()) when the stream is ready.
    async fn reconnect(&mut self) -> Result<()> {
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
                SpawnPolicy::InProc(_) => vec!["unused-by-tests".into()],
            },
            spawn_env: match &self.spawn_policy {
                SpawnPolicy::Production { spawn_env, .. } => spawn_env.clone(),
                SpawnPolicy::InProc(_) => Vec::new(),
            },
            expected_version: None,
            version_match: crate::client::PayloadVersionMatch::Exact,
            overall_timeout: self.overall_timeout,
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
        };
        if let Err(err) = result {
            self.bump_backoff(attempt_started.elapsed());
            return Err(err);
        }

        // Read PID file to learn task_manager_sock, with a bounded poll
        // for the in-process daemon to publish it.
        let deadline = std::time::Instant::now() + self.overall_timeout;
        let tm_sock = loop {
            if let Ok(pid) = crate::pidfile::read_pid_file(&self.pid_file_path) {
                if let Some(p) = pid.task_manager_sock.clone() {
                    if p.exists() {
                        break p;
                    }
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

        let mut stream = match ah_ipc::connect(&tm_sock).await {
            Ok(s) => s,
            Err(err) => {
                self.bump_backoff(attempt_started.elapsed());
                return Err(err).with_context(|| {
                    format!(
                        "connecting to daemon task_manager_sock at {}",
                        tm_sock.display()
                    )
                });
            }
        };
        let frame = TaskManagerMessage::RegisterRunner(RegisterRunnerPayload {
            session_id: self.session_id.as_bytes().to_vec(),
            runner_protocol_version: self.runner_protocol_version,
            last_event_seq: self.confirmed_seq,
        });
        let bytes = frame.to_length_prefixed_bytes();
        if let Err(err) = stream.write_all(&bytes).await {
            self.bump_backoff(attempt_started.elapsed());
            return Err(err).context("sending RegisterSession handshake");
        }
        self.stream = Some(stream);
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
        if let Some(mut s) = self.stream.take() {
            let _ = s.shutdown().await;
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
        // Generous cold-start budget (see DEFAULT_DAEMON_DISCOVERY_TIMEOUT): a
        // busy host starves the daemon's init, and a transient init crash is
        // respawned inside `ensure_daemon_running`. 5s was too short under load.
        overall_timeout: crate::client::DEFAULT_DAEMON_DISCOVERY_TIMEOUT,
    };
    let control = crate::client::ensure_daemon_running(opts).await?;
    drop(control);

    let pid = crate::pidfile::read_pid_file(&pid_file_path)
        .with_context(|| format!("reading PID file {}", pid_file_path.display()))?;
    let tm_sock = pid.task_manager_sock.ok_or_else(|| {
        anyhow::anyhow!(
            "daemon at {} did not advertise task_manager_sock; was --no-recording set?",
            pid_file_path.display()
        )
    })?;

    let mut stream = ah_ipc::connect(&tm_sock).await.with_context(|| {
        format!(
            "connecting to daemon task_manager_sock at {}",
            tm_sock.display()
        )
    })?;
    let frame = TaskManagerMessage::RegisterSession(RegisterSessionPayload {
        session_id: session_id.as_bytes().to_vec(),
        last_event_seq: 0,
    });
    let bytes = frame.to_length_prefixed_bytes();
    stream.write_all(&bytes).await.context("sending RegisterSession handshake")?;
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
    };
    let control = crate::client::ensure_daemon_running_for_tests(opts, inproc_daemon).await?;
    drop(control);

    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    let tm_sock = loop {
        if let Ok(pid) = crate::pidfile::read_pid_file(&pid_file_path) {
            if let Some(p) = pid.task_manager_sock.clone() {
                if p.exists() {
                    break p;
                }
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

    let mut stream = ah_ipc::connect(&tm_sock).await.with_context(|| {
        format!(
            "connecting to daemon task_manager_sock at {}",
            tm_sock.display()
        )
    })?;
    let frame = TaskManagerMessage::RegisterSession(RegisterSessionPayload {
        session_id: session_id.as_bytes().to_vec(),
        last_event_seq: 0,
    });
    let bytes = frame.to_length_prefixed_bytes();
    stream.write_all(&bytes).await.context("sending RegisterSession handshake")?;
    Ok(stream)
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
            let stream = listener.accept().await.unwrap();
            agg_clone.handle_connection(stream).await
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
        detached: tokio::sync::Mutex<Vec<String>>,
    }

    #[async_trait::async_trait]
    impl ah_rest_server::dependencies::TaskController for RecorderControlProbe {
        async fn stop_task(&self, _session_id: &str) -> anyhow::Result<()> {
            Ok(())
        }

        async fn attach_recorder_control(
            &self,
            session_id: &str,
            sender: tokio::sync::mpsc::UnboundedSender<TaskManagerMessage>,
            session_socket: Option<PathBuf>,
        ) -> anyhow::Result<()> {
            self.senders.lock().await.push((session_id.to_string(), sender, session_socket));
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
            let stream = listener.accept().await.unwrap();
            agg_clone.handle_connection(stream).await
        });

        let client = ah_ipc::connect(&sock_path).await.unwrap();
        let (mut client_reader, mut client_writer) = tokio::io::split(client);
        let follower_socket = tmp.path().join("follower.sock");
        TaskManagerMessage::RegisterRecorderControl(
            ah_core::task_manager_wire::RegisterRecorderControlPayload::new(
                "ses-control",
                Some(&follower_socket),
            ),
        )
        .write_to(&mut client_writer)
        .await
        .unwrap();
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
            let stream = listener.accept().await.unwrap();
            agg.handle_connection(stream).await
        });
        let mut client = ah_ipc::connect(&sock_path).await.unwrap();
        TaskManagerMessage::RegisterRecorderControl(
            ah_core::task_manager_wire::RegisterRecorderControlPayload::new("../escape", None),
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
                let stream = listener.accept().await.unwrap();
                agg_clone.handle_connection(stream).await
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
            let stream = listener.accept().await.unwrap();
            agg_clone.handle_connection(stream).await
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
            Some(db.pool().clone()),
        );

        let sock_path = tmp.path().join("agg.sock");
        let mut listener = IpcListener::bind(&sock_path).unwrap();

        let agg_clone = agg.clone();
        let server = tokio::spawn(async move {
            let stream = listener.accept().await.unwrap();
            agg_clone.handle_connection(stream).await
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

    #[tokio::test]
    async fn closed_running_recorder_is_marked_stopped_after_grace() {
        let tmp = tempfile::tempdir().unwrap();
        let agg = RecordingAggregator::with_disconnect_grace_for_tests(
            tmp.path().to_path_buf(),
            Duration::from_millis(10),
        );

        let sock_path = tmp.path().join("agg.sock");
        let mut listener = IpcListener::bind(&sock_path).unwrap();

        let agg_clone = agg.clone();
        let server = tokio::spawn(async move {
            let stream = listener.accept().await.unwrap();
            agg_clone.handle_connection(stream).await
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
            vec![SessionStatus::Running, SessionStatus::Stopped],
            "closing a recorder with no terminal status must not leave a forever-running legacy session"
        );
    }

    #[tokio::test]
    async fn startup_reconciliation_marks_previous_daemon_running_sessions_stopped() {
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
            restarted.mark_stale_recordings_stopped_for_tests(),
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
            vec![SessionStatus::Running, SessionStatus::Stopped],
            "startup reconciliation should append a stopped marker without removing history"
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
        let marked = restarted.mark_stale_recordings_stopped_for_tests();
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
            restarted.mark_stale_recordings_stopped_for_tests()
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
            vec![SessionStatus::Running, SessionStatus::Stopped],
            "startup reconciliation should append exactly one stopped marker"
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
            let stream = listener.accept().await.unwrap();
            agg_clone.handle_connection(stream).await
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
                let stream = listener.accept().await.unwrap();
                agg_clone.handle_connection(stream).await.unwrap();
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
                SessionStatus::Stopped
            ],
            "overlapping connections for one session must be marked stopped after the latest live connection closes"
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
            let stream = listener.accept().await.unwrap();
            agg_clone.handle_connection(stream).await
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
}
