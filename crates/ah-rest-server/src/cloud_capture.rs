// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The daemon half of cloud session event capture
//! (`specs/Cloud-Session-Event-Capture.md` § Single Observer & Attach
//! Registry, § Cursor & Deduplication; CACP-AREQ1, CACP-AREQ2, CACP-AREQ5,
//! CACP-D2, CACP-D3).
//!
//! [`CloudCaptureRegistry`] maps each remote session, keyed
//! `(ServiceId, external_session_id)`, to at most one running capture loop
//! and the Agent Harbor session it feeds. Attaching twice to the same remote
//! session joins the running loop; every viewer (WebUI SSE clients, TUI,
//! ACP subscribers) fans out from the session's one event stream, so no
//! viewer ever opens a second upstream observer.
//!
//! Each captured event goes through one pipeline, in this order:
//!
//! 1. credential scrubbing (`ah_cloud_sessions::capture::scrub_event`);
//! 2. idempotent deduplication by
//!    `(service, external_session_id, provider_event_id)` against the
//!    session's cursor ([`CursorState`]);
//! 3. normalization into canonical `SessionEvent`s
//!    (`CloudEventNormalizer`, append-only union);
//! 4. persistence and live publication through the session store
//!    ([`CloudCaptureSink`]): the store writes `events.ahr` through its
//!    `AhrEventWriterRegistry` and broadcasts to
//!    `GET /api/v1/sessions/{id}/events` (CACP-D2: no separate endpoint);
//! 5. the cursor's atomic `0600` rewrite of
//!    `{recordings_dir}/{session_id}/cloud-cursor.json`.
//!
//! The cursor is written after the event is persisted: a crash between the
//! two can repeat that one event on restart (at-least-once), never lose it.
//! A graceful detach or a restarted observer resumes from the cursor and
//! drops every event it already recorded.
//!
//! Detaching stops the local observer only; it never cancels, closes or
//! otherwise touches the remote session (CACP-AREQ2).

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_cloud_sessions::ServiceId;
use ah_cloud_sessions::capture::{
    CaptureCursor, CaptureItem, CaptureTarget, CaptureTransportTier, CapturedCloudEvent,
    CloudCaptureDriver, CloudEventCapture, CloudEventNormalizer, scrub_event,
};
use ah_rest_api_contract::SessionEvent;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::{OnceCell, broadcast, watch};
use tracing::{debug, info, warn};

/// The cursor file's name beside a session's `events.ahr`.
pub const CURSOR_FILE_NAME: &str = "cloud-cursor.json";

/// The most provider event ids a cursor remembers (oldest dropped first).
/// Well above any page a provider replays on reconnect.
pub const MAX_SEEN_EVENT_IDS: usize = 8192;

/// How long a detach waits for the capture loop to stop.
const DETACH_JOIN_TIMEOUT: Duration = Duration::from_secs(10);

/// The capacity of a session's in-process broadcast.
const BROADCAST_CAPACITY: usize = 1024;

/// The Agent Harbor session id of a remote session: stable across daemon
/// restarts and re-attaches, so a re-attach finds the session's recording
/// and cursor again. `cloud-<service>-<first 20 hex of sha256(service:id)>`.
pub fn session_id_for(service: ServiceId, external_session_id: &str) -> String {
    let digest = Sha256::digest(format!("{service}:{external_session_id}").as_bytes());
    format!("cloud-{service}-{}", &hex::encode(digest)[..20])
}

/// Where captured events go: the session store in production. Behind a
/// trait so the registry is independent of the store's construction.
#[async_trait]
pub trait CloudCaptureSink: Send + Sync {
    /// Make sure the Agent Harbor session `session_id` exists for `target`
    /// (created on first attach; a re-attach finds it).
    async fn ensure_session(&self, session_id: &str, target: &CaptureTarget) -> anyhow::Result<()>;

    /// Persist one canonical event into the session's history (`events.ahr`)
    /// and publish it to the session's live subscribers.
    async fn emit(&self, session_id: &str, event: SessionEvent) -> anyhow::Result<()>;

    /// The directory holding the session's recording, where its
    /// `cloud-cursor.json` lives; `None` when the server keeps no recordings
    /// (the cursor is then kept in memory only).
    fn session_dir(&self, session_id: &str) -> Option<PathBuf>;
}

/// The persisted form of a session's capture cursor
/// (`cloud-cursor.json`, version 1).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CursorFileV1 {
    version: u32,
    service: ServiceId,
    external_session_id: String,
    cursor: CaptureCursor,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    transport_tier: Option<CaptureTransportTier>,
    /// Provider event ids already recorded, oldest first.
    seen: Vec<String>,
}

/// A session's resume cursor and the bounded set of provider event ids it
/// already recorded (CACP-AREQ5).
#[derive(Clone, Debug)]
pub struct CursorState {
    service: ServiceId,
    external_session_id: String,
    cursor: CaptureCursor,
    transport_tier: Option<CaptureTransportTier>,
    order: VecDeque<String>,
    seen: HashSet<String>,
}

impl CursorState {
    /// A fresh cursor: nothing recorded.
    pub fn new(target: &CaptureTarget) -> Self {
        Self {
            service: target.service,
            external_session_id: target.external_session_id.clone(),
            cursor: CaptureCursor::default(),
            transport_tier: None,
            order: VecDeque::new(),
            seen: HashSet::new(),
        }
    }

    /// The cursor stored in `dir`, or a fresh one when there is none. A file
    /// that belongs to another remote session, or does not parse, is
    /// reported and replaced by a fresh cursor (the session's recording is
    /// still deduplicated against nothing rather than against the wrong
    /// session).
    pub fn load(dir: &Path, target: &CaptureTarget) -> Self {
        let path = dir.join(CURSOR_FILE_NAME);
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Self::new(target);
            }
            Err(error) => {
                warn!(path = %path.display(), %error, "cannot read the cloud capture cursor");
                return Self::new(target);
            }
        };
        match serde_json::from_str::<CursorFileV1>(&text) {
            Ok(file)
                if file.version == 1
                    && file.service == target.service
                    && file.external_session_id == target.external_session_id =>
            {
                let mut state = Self::new(target);
                state.cursor = file.cursor;
                state.transport_tier = file.transport_tier;
                for id in file.seen {
                    state.remember(id);
                }
                state
            }
            Ok(_) => {
                warn!(path = %path.display(), "the cloud capture cursor names another session");
                Self::new(target)
            }
            Err(error) => {
                warn!(path = %path.display(), %error, "the cloud capture cursor does not parse");
                Self::new(target)
            }
        }
    }

    /// The resume cursor a new capture starts from.
    pub fn cursor(&self) -> &CaptureCursor {
        &self.cursor
    }

    /// Whether `event` was recorded already (CACP-AREQ5's idempotence key).
    pub fn has_recorded(&self, event: &CapturedCloudEvent) -> bool {
        event.service == self.service
            && event.external_session_id == self.external_session_id
            && self.seen.contains(&event.provider_event_id)
    }

    /// How many provider event ids are remembered.
    pub fn remembered(&self) -> usize {
        self.seen.len()
    }

    /// Record `event` as persisted.
    pub fn record(&mut self, event: &CapturedCloudEvent) {
        self.remember(event.provider_event_id.clone());
        self.cursor.high_water_seq =
            Some(self.cursor.high_water_seq.map_or(event.seq, |high| high.max(event.seq)));
        self.transport_tier = Some(event.transport_tier);
    }

    fn remember(&mut self, id: String) {
        if self.seen.insert(id.clone()) {
            self.order.push_back(id);
            while self.order.len() > MAX_SEEN_EVENT_IDS {
                if let Some(oldest) = self.order.pop_front() {
                    self.seen.remove(&oldest);
                }
            }
        }
    }

    /// Write the cursor to `dir/cloud-cursor.json` atomically: a `0600`
    /// temporary file in the same directory, flushed to disk, then renamed
    /// over the old one, so a reader (or a crash) sees the old cursor or the
    /// new one, never a torn file.
    pub fn persist(&self, dir: &Path) -> std::io::Result<()> {
        std::fs::create_dir_all(dir)?;
        let file = CursorFileV1 {
            version: 1,
            service: self.service,
            external_session_id: self.external_session_id.clone(),
            cursor: self.cursor.clone(),
            transport_tier: self.transport_tier,
            seen: self.order.iter().cloned().collect(),
        };
        let bytes = serde_json::to_vec(&file).map_err(std::io::Error::other)?;
        let target = dir.join(CURSOR_FILE_NAME);
        let temporary = dir.join(format!(
            ".{CURSOR_FILE_NAME}.{}.{}.tmp",
            std::process::id(),
            uuid::Uuid::new_v4().simple()
        ));
        let result = (|| {
            use std::io::Write as _;
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt as _;
                options.mode(0o600);
            }
            let mut out = options.open(&temporary)?;
            out.write_all(&bytes)?;
            out.sync_all()?;
            drop(out);
            std::fs::rename(&temporary, &target)
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(&temporary);
        }
        result
    }
}

/// Why an attach was refused.
#[derive(Debug, thiserror::Error)]
pub enum AttachError {
    /// No capture driver is installed for the service.
    #[error("no live capture is available for {0} yet")]
    Unsupported(ServiceId),
    /// The Agent Harbor session could not be created.
    #[error("cannot create the session for the attached capture: {0:#}")]
    Session(anyhow::Error),
}

/// What an attach answers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AttachOutcome {
    /// The Agent Harbor session whose event stream carries the capture.
    pub session_id: String,
    pub service: ServiceId,
    pub external_session_id: String,
    /// Whether a capture of this remote session was running already (the
    /// caller joined it; no second observer started).
    pub joined_existing: bool,
}

/// One remote session's running (or finished) capture.
struct CaptureEntry {
    session_id: String,
    tx: broadcast::Sender<SessionEvent>,
    /// The session exists in the sink: initialized once, awaited by every
    /// concurrent attach of the same remote session.
    ready: OnceCell<()>,
    stop: watch::Sender<bool>,
    task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// Set by the loop when it ends on its own (remote session finished).
    finished: Arc<std::sync::atomic::AtomicBool>,
}

impl CaptureEntry {
    fn is_live(&self) -> bool {
        !self.finished.load(std::sync::atomic::Ordering::SeqCst)
    }
}

type CaptureKey = (ServiceId, String);

/// One capture loop per remote session, with fan-out (CACP-D3).
#[derive(Default)]
pub struct CloudCaptureRegistry {
    drivers: Mutex<HashMap<ServiceId, Arc<dyn CloudCaptureDriver>>>,
    entries: Mutex<HashMap<CaptureKey, Arc<CaptureEntry>>>,
    /// The last cursor of each remote session, for a server that keeps no
    /// recordings directory (and so no cursor file).
    cursors: Arc<Mutex<HashMap<CaptureKey, CursorState>>>,
}

impl std::fmt::Debug for CloudCaptureRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CloudCaptureRegistry")
            .field("active_observers", &self.active_observers())
            .finish_non_exhaustive()
    }
}

impl CloudCaptureRegistry {
    /// Install (or replace) the capture driver of its service.
    pub fn install_driver(&self, driver: Arc<dyn CloudCaptureDriver>) {
        if let Ok(mut drivers) = self.drivers.lock() {
            drivers.insert(driver.service(), driver);
        }
    }

    /// The installed driver of `service`.
    pub fn driver(&self, service: ServiceId) -> Option<Arc<dyn CloudCaptureDriver>> {
        self.drivers.lock().ok()?.get(&service).cloned()
    }

    /// How many capture loops are running now.
    pub fn active_observers(&self) -> usize {
        self.entries
            .lock()
            .map(|entries| entries.values().filter(|entry| entry.is_live()).count())
            .unwrap_or(0)
    }

    /// The Agent Harbor session a capture of `(service, external_id)` feeds,
    /// when one is attached.
    pub fn session_of(&self, service: ServiceId, external_session_id: &str) -> Option<String> {
        self.entries
            .lock()
            .ok()?
            .get(&(service, external_session_id.to_string()))
            .map(|entry| entry.session_id.clone())
    }

    /// A live in-process subscription to the canonical events of the
    /// capture feeding `session_id` (ACP subscribers; SSE clients read the
    /// session store's stream instead).
    pub fn subscribe(&self, session_id: &str) -> Option<broadcast::Receiver<SessionEvent>> {
        self.entries
            .lock()
            .ok()?
            .values()
            .find(|entry| entry.session_id == session_id)
            .map(|entry| entry.tx.subscribe())
    }

    /// Start capturing `target` into its Agent Harbor session, or join the
    /// capture already running for it (CACP-AREQ2, CACP-AREQ5).
    pub async fn attach(
        &self,
        target: CaptureTarget,
        sink: Arc<dyn CloudCaptureSink>,
    ) -> Result<AttachOutcome, AttachError> {
        let driver = self.driver(target.service).ok_or(AttachError::Unsupported(target.service))?;
        let key: CaptureKey = (target.service, target.external_session_id.clone());
        let session_id = session_id_for(target.service, &target.external_session_id);

        // Find a live entry or claim the slot, under one lock: two attaches
        // of the same remote session never both start a loop.
        let (entry, claimed) = {
            let mut entries = self
                .entries
                .lock()
                .map_err(|_| AttachError::Session(anyhow::anyhow!("registry lock poisoned")))?;
            match entries.get(&key) {
                Some(entry) if entry.is_live() => (entry.clone(), false),
                _ => {
                    let (tx, _) = broadcast::channel(BROADCAST_CAPACITY);
                    let (stop, _) = watch::channel(false);
                    let entry = Arc::new(CaptureEntry {
                        session_id: session_id.clone(),
                        tx,
                        ready: OnceCell::new(),
                        stop,
                        task: Mutex::new(None),
                        finished: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                    });
                    entries.insert(key.clone(), entry.clone());
                    (entry, true)
                }
            }
        };

        // Every caller waits for the one session creation.
        if let Err(error) = entry
            .ready
            .get_or_try_init(|| async { sink.ensure_session(&session_id, &target).await })
            .await
        {
            if claimed {
                self.remove_if_same(&key, &entry);
            }
            return Err(AttachError::Session(error));
        }

        if claimed {
            let cursor = self.cursor_for(&key, &target, sink.as_ref(), &session_id);
            let task = tokio::spawn(run_capture(CaptureRun {
                driver,
                target: target.clone(),
                session_id: session_id.clone(),
                sink,
                tx: entry.tx.clone(),
                stop: entry.stop.subscribe(),
                cursor,
                cursors: self.cursors.clone(),
                key: key.clone(),
                finished: entry.finished.clone(),
            }));
            if let Ok(mut slot) = entry.task.lock() {
                *slot = Some(task);
            }
            info!(
                service = %target.service,
                external_session_id = %target.external_session_id,
                session_id = %session_id,
                "cloud capture started"
            );
        } else {
            debug!(session_id = %session_id, "cloud capture joined");
        }

        Ok(AttachOutcome {
            session_id,
            service: target.service,
            external_session_id: target.external_session_id,
            joined_existing: !claimed,
        })
    }

    /// Stop observing `(service, external_session_id)` locally. The remote
    /// session is not touched. Returns whether a capture was attached.
    pub async fn detach(&self, service: ServiceId, external_session_id: &str) -> bool {
        let key: CaptureKey = (service, external_session_id.to_string());
        let entry = match self.entries.lock() {
            Ok(mut entries) => entries.remove(&key),
            Err(_) => None,
        };
        let Some(entry) = entry else {
            return false;
        };
        let _ = entry.stop.send(true);
        let task = entry.task.lock().ok().and_then(|mut slot| slot.take());
        if let Some(task) = task {
            if tokio::time::timeout(DETACH_JOIN_TIMEOUT, task).await.is_err() {
                warn!(session_id = %entry.session_id, "cloud capture did not stop in time");
            }
        }
        info!(session_id = %entry.session_id, "cloud capture detached");
        true
    }

    fn remove_if_same(&self, key: &CaptureKey, entry: &Arc<CaptureEntry>) {
        if let Ok(mut entries) = self.entries.lock() {
            if entries.get(key).is_some_and(|current| Arc::ptr_eq(current, entry)) {
                entries.remove(key);
            }
        }
    }

    /// The cursor a new loop starts from: the session directory's
    /// `cloud-cursor.json` when the server keeps recordings (the file is the
    /// authority, as after a daemon restart), else this process' last cursor
    /// of the remote session, else a fresh one.
    fn cursor_for(
        &self,
        key: &CaptureKey,
        target: &CaptureTarget,
        sink: &dyn CloudCaptureSink,
        session_id: &str,
    ) -> CursorState {
        match sink.session_dir(session_id) {
            Some(dir) => CursorState::load(&dir, target),
            None => self
                .cursors
                .lock()
                .ok()
                .and_then(|cursors| cursors.get(key).cloned())
                .unwrap_or_else(|| CursorState::new(target)),
        }
    }
}

struct CaptureRun {
    driver: Arc<dyn CloudCaptureDriver>,
    target: CaptureTarget,
    session_id: String,
    sink: Arc<dyn CloudCaptureSink>,
    tx: broadcast::Sender<SessionEvent>,
    stop: watch::Receiver<bool>,
    cursor: CursorState,
    cursors: Arc<Mutex<HashMap<CaptureKey, CursorState>>>,
    key: CaptureKey,
    finished: Arc<std::sync::atomic::AtomicBool>,
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// One capture loop: scrub, deduplicate, normalize, persist and publish,
/// then advance the cursor, until the remote session ends, capture fails on
/// every tier, or the registry detaches it.
async fn run_capture(mut run: CaptureRun) {
    let normalizer = CloudEventNormalizer::new(&run.session_id);
    let session_dir = run.sink.session_dir(&run.session_id);
    let mut capture = CloudEventCapture::new(
        run.driver.clone(),
        run.target.clone(),
        run.cursor.cursor().clone(),
    );
    loop {
        let item = tokio::select! {
            biased;
            changed = run.stop.changed() => {
                if changed.is_err() || *run.stop.borrow() {
                    break;
                }
                continue;
            }
            item = capture.next() => item,
        };
        match item {
            CaptureItem::Event(mut event) => {
                if event.service != run.target.service
                    || event.external_session_id != run.target.external_session_id
                {
                    warn!(
                        session_id = %run.session_id,
                        "a capture driver yielded an event of another session; dropped"
                    );
                    continue;
                }
                if let Err(error) = scrub_event(&mut event) {
                    // Never pass an event on unscrubbed.
                    warn!(session_id = %run.session_id, %error, "dropped an unscrubbable event");
                    continue;
                }
                if run.cursor.has_recorded(&event) {
                    debug!(
                        session_id = %run.session_id,
                        provider_event_id = %event.provider_event_id,
                        "duplicate provider event dropped"
                    );
                    continue;
                }
                for canonical in normalizer.normalize(&event) {
                    if let Err(error) = run.sink.emit(&run.session_id, canonical.clone()).await {
                        warn!(session_id = %run.session_id, error = %format!("{error:#}"),
                              "persisting a captured cloud event failed");
                    }
                    let _ = run.tx.send(canonical);
                }
                run.cursor.record(&event);
                match &session_dir {
                    Some(dir) => {
                        if let Err(error) = run.cursor.persist(dir) {
                            warn!(session_id = %run.session_id, %error,
                                  "writing the cloud capture cursor failed");
                        }
                    }
                    None => {
                        if let Ok(mut cursors) = run.cursors.lock() {
                            cursors.insert(run.key.clone(), run.cursor.clone());
                        }
                    }
                }
            }
            CaptureItem::End(error) => {
                if let Some(error) = error {
                    let event = SessionEvent::Error(ah_rest_api_contract::SessionErrorEvent {
                        message: format!(
                            "cloud capture of {} {} stopped: {}",
                            run.target.service, run.target.external_session_id, error.message
                        )
                        .into_bytes(),
                        timestamp: now_ms(),
                    });
                    let _ = run.sink.emit(&run.session_id, event.clone()).await;
                    let _ = run.tx.send(event);
                }
                break;
            }
        }
    }
    run.finished.store(true, std::sync::atomic::Ordering::SeqCst);
    debug!(session_id = %run.session_id, "cloud capture loop ended");
}

/// The production sink: the server's session store, which persists each
/// event into the session's `events.ahr` (through its
/// `AhrEventWriterRegistry`) and its database rows, and broadcasts it to the
/// session's SSE subscribers.
pub struct StoreSink {
    store: Arc<dyn crate::models::SessionStore>,
    recordings_dir: Option<PathBuf>,
    org_id: String,
}

impl StoreSink {
    pub fn new(
        store: Arc<dyn crate::models::SessionStore>,
        recordings_dir: Option<PathBuf>,
        org_id: impl Into<String>,
    ) -> Self {
        Self {
            store,
            recordings_dir,
            org_id: org_id.into(),
        }
    }
}

/// The agent a cloud service's sessions are shown as.
fn agent_software_of(service: ServiceId) -> ah_domain_types::AgentSoftware {
    use ah_domain_types::AgentSoftware;
    match service {
        ServiceId::Claude => AgentSoftware::Claude,
        ServiceId::Codex => AgentSoftware::Codex,
        ServiceId::Cursor => AgentSoftware::Cursor,
        ServiceId::Copilot => AgentSoftware::Copilot,
        ServiceId::Antigravity => AgentSoftware::AntiGravity,
    }
}

/// The label every attached cloud session carries, naming its provider.
pub const CLOUD_SERVICE_LABEL: &str = "cloud.service";
/// The label naming the remote session's own id.
pub const CLOUD_EXTERNAL_ID_LABEL: &str = "cloud.externalSessionId";

#[async_trait]
impl CloudCaptureSink for StoreSink {
    async fn ensure_session(&self, session_id: &str, target: &CaptureTarget) -> anyhow::Result<()> {
        use ah_domain_types::{AgentChoice, AgentSoftwareBuild};
        use ah_rest_api_contract::{
            RuntimeConfig, RuntimeType, Session, SessionLinks, SessionStatus, TaskInfo, VcsInfo,
            WorkspaceInfo,
        };
        if self.store.get_session(session_id).await?.is_some() {
            return Ok(());
        }
        let now = chrono::Utc::now();
        let labels = HashMap::from([
            (CLOUD_SERVICE_LABEL.to_string(), target.service.to_string()),
            (
                CLOUD_EXTERNAL_ID_LABEL.to_string(),
                target.external_session_id.clone(),
            ),
        ]);
        let session = crate::models::InternalSession {
            created_from_request: false,
            session: Session {
                id: session_id.to_string(),
                org_id: Some(self.org_id.clone()),
                project_id: None,
                cost: None,
                task: TaskInfo {
                    // The remote session's prompt is not known at attach; its
                    // `UserInput` events carry it.
                    prompt: format!(
                        "{} cloud session {}",
                        target.service, target.external_session_id
                    ),
                    attachments: HashMap::new(),
                    labels,
                },
                agent: AgentChoice {
                    agent: AgentSoftwareBuild {
                        software: agent_software_of(target.service),
                        version: "cloud".to_string(),
                    },
                    model: String::new(),
                    count: 1,
                    settings: HashMap::new(),
                    display_name: None,
                    acp_stdio_launch_command: None,
                    tier: None,
                },
                runtime: RuntimeConfig {
                    runtime_type: RuntimeType::Disabled,
                    devcontainer_path: None,
                    resources: None,
                },
                workspace: WorkspaceInfo {
                    branch_id: None,
                    continuous_snapshots: None,
                    transport: None,
                    snapshot_provider: "in_place".to_string(),
                    snapshot_preference: Vec::new(),
                    // The workspace is the provider's, remote.
                    mount_path: String::new(),
                    host: None,
                    devcontainer_details: None,
                    bound_clone: None,
                },
                vcs: VcsInfo {
                    repo_url: None,
                    branch: None,
                    commit: None,
                },
                sandbox: None,
                llm_provider: None,
                allowed_tools: None,
                status: SessionStatus::Running,
                created_at: now,
                updated_at: now,
                started_at: Some(now),
                ended_at: None,
                parent_session_ids: Vec::new(),
                continues_from: None,
                forked_from: None,
                agentharborfs_branch_id: None,
                base_snapshot: None,
                starting_point_selection: None,
                starting_point_fallback_reason: None,
                head_snapshot: None,
                activity: Default::default(),
                priority: Default::default(),
                origin_front_end: Default::default(),
                description: None,
                handle: None,
                withheld: Vec::new(),
                manager: None,
                links: SessionLinks {
                    self_link: format!("/api/v1/sessions/{session_id}"),
                    events: format!("/api/v1/sessions/{session_id}/events"),
                    logs: format!("/api/v1/sessions/{session_id}/logs"),
                },
            },
            output: None,
            logs: Vec::new(),
            events: Vec::new(),
            observed_timeline: None,
            fleet_assignment: None,
            extensions_request: None,
            manager_request: None,
            provisioned_workspace_cleanup: None,
            completion_criteria: None,
        };
        self.store.insert_session_for_team(session, None, None, None).await
    }

    async fn emit(&self, session_id: &str, event: SessionEvent) -> anyhow::Result<()> {
        self.store.add_session_event(session_id, event).await
    }

    fn session_dir(&self, session_id: &str) -> Option<PathBuf> {
        self.recordings_dir.as_ref().map(|dir| dir.join(session_id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_cloud_sessions::capture::{CaptureOrigin, CapturedPayload};

    fn target() -> CaptureTarget {
        CaptureTarget {
            service: ServiceId::Cursor,
            external_session_id: "bc-1".into(),
            account: None,
            origin: CaptureOrigin::Attached,
        }
    }

    fn event(id: &str, seq: u64) -> CapturedCloudEvent {
        CapturedCloudEvent {
            service: ServiceId::Cursor,
            external_session_id: "bc-1".into(),
            provider_event_id: id.into(),
            seq,
            timestamp_ms: 1,
            transport_tier: CaptureTransportTier::NativeApi,
            payload: CapturedPayload::Thought { text: "t".into() },
        }
    }

    #[test]
    fn session_ids_are_stable_and_safe() {
        let a = session_id_for(ServiceId::Cursor, "bc-1");
        assert_eq!(a, session_id_for(ServiceId::Cursor, "bc-1"));
        assert_ne!(a, session_id_for(ServiceId::Claude, "bc-1"));
        assert!(crate::ahr_events::is_safe_session_id_component(&a), "{a}");
    }

    #[test]
    fn the_cursor_round_trips_with_mode_0600_and_dedups() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = CursorState::new(&target());
        state.record(&event("e1", 4));
        state.record(&event("e2", 2));
        state.persist(dir.path()).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(dir.path().join(CURSOR_FILE_NAME))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let back = CursorState::load(dir.path(), &target());
        assert!(back.has_recorded(&event("e1", 4)));
        assert!(back.has_recorded(&event("e2", 2)));
        assert!(!back.has_recorded(&event("e3", 5)));
        assert_eq!(back.cursor().high_water_seq, Some(4));
        // No temporary file is left behind.
        let names: Vec<_> =
            std::fs::read_dir(dir.path()).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(names, vec![std::ffi::OsString::from(CURSOR_FILE_NAME)]);
        // A cursor of another session is not used.
        let other = CaptureTarget {
            external_session_id: "bc-2".into(),
            ..target()
        };
        assert_eq!(CursorState::load(dir.path(), &other).remembered(), 0);
    }

    #[test]
    fn the_seen_set_is_bounded() {
        let mut state = CursorState::new(&target());
        for i in 0..(MAX_SEEN_EVENT_IDS + 10) {
            state.record(&event(&format!("e{i}"), i as u64));
        }
        assert_eq!(state.remembered(), MAX_SEEN_EVENT_IDS);
        assert!(!state.has_recorded(&event("e0", 0)));
        assert!(state.has_recorded(&event(&format!("e{}", MAX_SEEN_EVENT_IDS + 9), 0)));
    }
}
