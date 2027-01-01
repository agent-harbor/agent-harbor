// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Direct (no-agent) sandbox jobs — AH2.
//!
//! Normative spec: `specs/REST-Service/Direct-Sandbox-Launch.md`. This module
//! owns the job lifecycle (ledger, TTL/idle sweeper, idempotency, destroy,
//! startup reconcile, cleanup tokens, capability manifest); the HTTP surface
//! is `crate::handlers::sandbox_jobs`.
//!
//! Substrates are pluggable through [`SubstrateBackend`] — the same pattern as
//! [`crate::vm_session_launcher::VmSessionLauncher`]: the daemon (the `ah`
//! binary) installs the real `local-sandbox` backend, whose argv builder wraps
//! every job in `ah sandbox`. Substrates without a backend answer
//! `501 substrate-unavailable` before anything is recorded.
//!
//! Leak-safety rules R1–R7 of `specs/Using-Agent-Harbor-for-CI-Purposes.md`
//! map onto this code as follows:
//! - R1 record-before-create: [`SandboxJobManager::create`] writes the
//!   `pending` ledger record before calling the backend.
//! - R2 free on completion: the exit watcher frees the job's owned directory.
//! - R3 TTL / idle: the sweeper ([`SandboxJobManager::sweep`]).
//! - R4 resume-or-free: [`SandboxJobManager::open`] always FREEs.
//! - R5/R7 orphan + idempotent teardown: [`SandboxJobManager::cleanup_token`].
//!
//! AH5: a launch may name a starting point; the job's workspace is then a
//! writable branch of it (see [`starting_points`]). The branch is an owned
//! resource of the job exactly like the empty per-job directory: created after
//! the ledger entry, dropped on exit, destroy, TTL, startup reconcile and
//! cleanup-token teardown.

pub mod capabilities;
pub mod ledger;
pub mod process_backend;
pub mod starting_points;

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::workspace_files::{Links, WorkspaceFiles};
use ah_rest_api_contract::sandbox_jobs::{
    CAPABILITY_MANIFEST_SCHEMA, CapabilityLimits, CapabilityManifest, CreateSandboxJobRequest,
    ResolvedStartingPoint, SANDBOX_JOB_ID_PREFIX, SandboxCleanupOutcome, SandboxHostInfo,
    SandboxJob, SandboxJobLinks, SandboxJobOptions, SandboxJobState, SandboxSubstrate,
    SandboxTerminationReason, SignedCapabilityManifest, StartingPointCapability,
    StartingPointRequest, SubstrateCapability, derive_capability_labels,
};
use anyhow::{Context, Result};
use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use chrono::Utc;

pub use capabilities::{CapabilitySigner, verify_signed_manifest};
pub use ledger::starting_points_in_use;
use ledger::{Ledger, LedgerRecord, remove_dir_all_if_exists};
pub use process_backend::{JOB_ID_ENV, JOB_NAME_ENV, ProcessSubstrateBackend};
pub use starting_points::{
    JobBranch, ProviderStartingPointSource, ResolveError, StartingPointSource,
    provider_kind_can_branch,
};

/// Cleanup-payload member carrying the job's workspace branch, so a cleanup
/// token alone can drop it (spec § cleanupToken, "Self-sufficient").
const WORKSPACE_BRANCH_PAYLOAD_KEY: &str = "workspaceBranch";

/// How often a branch that failed to drop is retried by the sweeper.
const BRANCH_DROP_RETRY: Duration = Duration::from_secs(60);

/// Whether, and through what, jobs may start from a starting point.
#[derive(Clone)]
pub enum JobStartingPoints {
    /// Launches may name a starting point; branches are made by this source.
    Supported(Arc<dyn StartingPointSource>),
    /// They may not; the reason is advertised in the capability manifest.
    Unsupported(String),
}

impl JobStartingPoints {
    fn source(&self) -> Option<&Arc<dyn StartingPointSource>> {
        match self {
            Self::Supported(source) => Some(source),
            Self::Unsupported(_) => None,
        }
    }
}

/// A request's `workingDirectory` as the server's gate checked and opened it
/// (Direct-Sandbox-Launch.md, `workingDirectory`).
#[derive(Debug, Clone)]
pub struct OpenedWorkingDirectory {
    /// The directory, opened component by component without following a
    /// link when it was checked. The launcher starts in it, not at its path,
    /// and itself refuses to start when that path no longer names it.
    #[cfg(unix)]
    pub fd: Arc<std::os::fd::OwnedFd>,
    /// Its resolved path, as recorded for the job.
    pub path: PathBuf,
}

/// What a [`WorkingDirectoryGate`] runs: the path a request names in, the
/// directory opened or the reason of the refusal out.
pub type WorkingDirectoryCheck =
    dyn Fn(&std::path::Path) -> Result<OpenedWorkingDirectory, String> + Send + Sync;

/// The check a `local-sandbox` job's `workingDirectory` must pass: given the
/// path a request names, the directory opened, or why it is refused (the
/// detail of a `400 invalid-request` naming `workingDirectory`).
#[derive(Clone)]
pub struct WorkingDirectoryGate(pub Arc<WorkingDirectoryCheck>);

impl std::fmt::Debug for WorkingDirectoryGate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("WorkingDirectoryGate(..)")
    }
}

/// Everything a backend needs to start one job.
#[derive(Debug, Clone)]
pub struct SpawnSpec {
    pub job_id: String,
    pub name: String,
    pub command: Vec<String>,
    pub stdin: Option<String>,
    /// The launcher's environment: the server's allow-listed base, the job
    /// identification variables and the pinned daemon-identity variables,
    /// with no request variable: the launcher is a host process of the
    /// daemon's account and runs with the daemon's settings, while the
    /// request's variables are the workload's ([`Self::workload_env`];
    /// Direct-Sandbox-Launch.md § The launcher's environment).
    pub env: BTreeMap<String, String>,
    /// What the workload's environment gets over the launcher's: the request's
    /// variables and the job identification variables, without the pinned
    /// names, whose daemon values win for the workload too. A host-process
    /// backend hands it to its launcher in the private file at
    /// [`Self::workload_env_path`].
    pub workload_env: BTreeMap<String, String>,
    /// Where a host-process backend writes [`Self::workload_env`] for its
    /// launcher (in the job's directory; mode 0600, created new).
    pub workload_env_path: PathBuf,
    /// The caller's environment plus the job identification variables, WITHOUT
    /// the server's allow-listed base. Substrates that run the job on another
    /// machine (`cloud-vm`) export this, never the host's `PATH`/`HOME`.
    pub request_env: BTreeMap<String, String>,
    /// Owning tenant (org id).
    pub tenant: String,
    /// The issuing server's id (owner tag `ah-server-id`).
    pub server_id: String,
    /// When the job's TTL expires (`expiresAt`).
    pub expires_at: chrono::DateTime<Utc>,
    /// Substrate image (`vm`/`cloud-vm`); `None` = the substrate's default.
    pub image: Option<String>,
    /// Substrate instance type (`vm`/`cloud-vm`); `None` = the default.
    pub flavor: Option<String>,
    pub working_directory: PathBuf,
    /// The `workingDirectory` the request named, as the server's gate opened
    /// it ([`SandboxJobConfig::working_directory_gate`]). A host-process
    /// backend starts the launcher in this open directory, not by
    /// [`Self::working_directory`]'s path. `None` for a directory the server
    /// made (no `workingDirectory`, or a starting point's branch).
    pub opened_working_directory: Option<OpenedWorkingDirectory>,
    pub options: SandboxJobOptions,
    pub labels: BTreeMap<String, String>,
    pub stdout_path: PathBuf,
    pub stderr_path: PathBuf,
    /// Where the launcher records how the job command itself ended
    /// (`{"exitCode":N}` / `{"signal":S}`), see [`CommandStatus`].
    pub command_status_path: PathBuf,
}

/// How the job command itself ended, as recorded by its launcher, as opposed
/// to the launcher's own status ([`JobExit::exit_code`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandStatus {
    #[serde(default)]
    pub exit_code: Option<i32>,
    #[serde(default)]
    pub signal: Option<i32>,
}

impl CommandStatus {
    /// The most a status record may hold.
    const LIMIT_BYTES: u64 = 4 * 1024;

    /// Read a launcher's status record. A missing or malformed record means
    /// the command's status is unknown (it never ran, or the launcher died);
    /// so does anything at that name but a regular file of at most
    /// [`Self::LIMIT_BYTES`], which the launcher never leaves there, and any
    /// record on a platform whose launcher writes none. The file is opened
    /// without following a link, and what is judged and read is the file
    /// that was opened.
    pub fn read(path: &std::path::Path) -> Option<Self> {
        // Only the Linux launcher records one.
        if !cfg!(target_os = "linux") {
            return None;
        }
        let name = std::path::Path::new(path.file_name()?);
        let bytes = WorkspaceFiles::open(path.parent()?)
            .and_then(|folder| folder.read(name, Self::LIMIT_BYTES, Links::Refused, |_| true))
            .ok()?;
        serde_json::from_slice(&bytes).ok()
    }

    /// The record at `path`, when it agrees with the launcher's own exit
    /// status: the launcher succeeds only when its command did, so a record of
    /// a success beside a failed launcher, or of a failure beside a successful
    /// one, is not the command's.
    pub fn read_beside(path: &std::path::Path, launcher: std::process::ExitStatus) -> Option<Self> {
        Self::read(path).filter(|status| status.succeeded() == launcher.success())
    }

    fn succeeded(&self) -> bool {
        self.exit_code == Some(0) && self.signal.is_none()
    }
}

/// How a job's process ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobExit {
    /// Exit code; `128 + signal` for signal deaths (shell convention).
    pub exit_code: Option<i32>,
    pub detail: Option<String>,
    /// The job command's own status, when the launcher recorded it.
    pub command: Option<CommandStatus>,
}

impl JobExit {
    /// Convert an OS exit status.
    pub fn from_status(status: std::process::ExitStatus) -> Self {
        if let Some(code) = status.code() {
            return Self {
                exit_code: Some(code),
                detail: None,
                command: None,
            };
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::ExitStatusExt as _;
            if let Some(sig) = status.signal() {
                return Self {
                    exit_code: Some(128 + sig),
                    detail: Some(format!("terminated by signal {sig}")),
                    command: None,
                };
            }
        }
        Self {
            exit_code: None,
            detail: Some(format!("unknown exit status {status:?}")),
            command: None,
        }
    }
}

/// Live control over a spawned job.
#[async_trait]
pub trait JobControl: Send + Sync {
    /// Terminate gracefully, force after `grace`; returns once the job's
    /// process tree is gone (bounded).
    async fn terminate(&self, grace: Duration);
}

/// Result of a successful spawn.
pub struct SpawnedJob {
    /// Substrate-specific teardown payload; becomes the cleanup-token body.
    pub cleanup_payload: serde_json::Value,
    pub control: Arc<dyn JobControl>,
    /// Resolves when the process exits.
    pub exit: tokio::sync::oneshot::Receiver<JobExit>,
}

/// A substrate implementation (spec § Concepts "Substrate").
#[async_trait]
pub trait SubstrateBackend: Send + Sync {
    fn substrate(&self) -> SandboxSubstrate;
    /// Isolation features advertised in the capability manifest.
    fn isolation(&self) -> Vec<String>;
    async fn spawn(&self, spec: SpawnSpec) -> Result<SpawnedJob>;
    /// Tear down from a cleanup payload alone (no ledger, no handle).
    async fn cleanup_from_token(
        &self,
        payload: &serde_json::Value,
        grace: Duration,
    ) -> Result<SandboxCleanupOutcome>;
}

/// Tunables (spec defaults).
#[derive(Debug, Clone)]
pub struct SandboxJobConfig {
    pub ledger_dir: PathBuf,
    pub default_ttl_seconds: u64,
    pub max_ttl_seconds: u64,
    pub tombstone_retention: Duration,
    pub destroy_grace: Duration,
    pub max_concurrent_jobs: u32,
    pub manifest_validity: Duration,
    pub sweep_interval: Duration,
    pub idempotency_window: Duration,
    /// Operator-configured labels appended to the derived ones.
    pub extra_labels: Vec<String>,
    /// Server environment variables passed to every job's launcher.
    pub base_env: BTreeMap<String, String>,
    /// Variables the server owns outright, applied to the launcher's
    /// environment **after** the request's, so a caller can neither drop nor
    /// replace them: `Some` sets the server's value, `None` removes the
    /// variable. The per-user daemon pins its own identity here (its
    /// database, its home, the snapshot daemon it uses), because a job's
    /// launcher is another `ah` process that would otherwise resolve those
    /// from defaults and reach the user's real daemon database and the
    /// machine-wide snapshot daemon.
    pub pinned_env: BTreeMap<String, Option<String>>,
    /// The check a `local-sandbox` job's `workingDirectory` must pass. `None`
    /// refuses every `workingDirectory`: a server without a workspace root
    /// policy starts no job in a directory a caller names.
    pub working_directory_gate: Option<WorkingDirectoryGate>,
}

impl SandboxJobConfig {
    /// Spec defaults rooted at `ledger_dir`.
    pub fn new(ledger_dir: impl Into<PathBuf>) -> Self {
        Self {
            ledger_dir: ledger_dir.into(),
            default_ttl_seconds: 6 * 3600,
            max_ttl_seconds: 24 * 3600,
            tombstone_retention: Duration::from_secs(3600),
            destroy_grace: Duration::from_secs(10),
            max_concurrent_jobs: 64,
            manifest_validity: Duration::from_secs(600),
            sweep_interval: Duration::from_secs(1),
            idempotency_window: Duration::from_secs(24 * 3600),
            extra_labels: Vec::new(),
            base_env: base_env_from_process(),
            pinned_env: BTreeMap::new(),
            working_directory_gate: None,
        }
    }
}

/// The allow-listed subset of the server's environment a job launcher
/// inherits (spec § Launch `env`). Nothing else from the server leaks in.
pub const BASE_ENV_ALLOWLIST: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "LANG",
    "TMPDIR",
    // Needed by the Linux launcher to create its delegated cgroup scope
    // through the user's systemd manager.
    "XDG_RUNTIME_DIR",
    "DBUS_SESSION_BUS_ADDRESS",
    // Windows equivalents of the above.
    "SystemRoot",
    "USERPROFILE",
    "TEMP",
    "TMP",
];

/// Apply [`SandboxJobConfig::pinned_env`] to a launcher environment: the
/// server's values win over the request's, and a `None` removes the variable.
pub fn apply_pinned_env(
    env: &mut BTreeMap<String, String>,
    pinned: &BTreeMap<String, Option<String>>,
) {
    for (key, value) in pinned {
        match value {
            Some(value) => {
                env.insert(key.clone(), value.clone());
            }
            None => {
                env.remove(key);
            }
        }
    }
}

/// File name, in a job's directory, of the workload environment a host-process
/// launcher reads ([`SpawnSpec::workload_env_path`]).
pub const WORKLOAD_ENV_FILE_NAME: &str = "workload-env.json";

/// The launcher's environment and the workload's, from the server's base, the
/// request's variables (with the job identification variables) and the pinned
/// daemon-identity variables.
///
/// The launcher's is `base` with the job identification variables and the
/// pinned values: no request variable reaches the host-side process that
/// builds the sandbox. The workload's is `request` without the pinned names,
/// laid over the launcher's by the launcher itself, so the workload sees
/// what it would see if the request had been the launcher's.
pub fn launch_environments(
    base: &BTreeMap<String, String>,
    request: &BTreeMap<String, String>,
    pinned: &BTreeMap<String, Option<String>>,
) -> (BTreeMap<String, String>, BTreeMap<String, String>) {
    let mut launcher = base.clone();
    for key in [JOB_ID_ENV, JOB_NAME_ENV] {
        if let Some(value) = request.get(key) {
            launcher.insert(key.to_string(), value.clone());
        }
    }
    apply_pinned_env(&mut launcher, pinned);
    let workload = request
        .iter()
        .filter(|(key, _)| !pinned.contains_key(key.as_str()))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    (launcher, workload)
}

/// Collect [`BASE_ENV_ALLOWLIST`] from this process.
pub fn base_env_from_process() -> BTreeMap<String, String> {
    BASE_ENV_ALLOWLIST
        .iter()
        .filter_map(|k| std::env::var(k).ok().map(|v| (k.to_string(), v)))
        .collect()
}

/// Errors with a stable `code` (spec § Error model).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SandboxJobError {
    InvalidRequest {
        field: String,
        detail: String,
    },
    Forbidden(String),
    NotFound(String),
    NameConflict {
        existing_job_id: String,
    },
    InvalidSandboxOption {
        field: String,
        detail: String,
    },
    /// `startingPoint` resolved to nothing usable; `key` is what was looked up.
    StartingPointUnavailable {
        key: String,
        detail: String,
    },
    SubstrateUnavailable {
        substrate: SandboxSubstrate,
        reason: String,
    },
    CapacityExhausted(String),
    AdmissionShed,
    Internal(String),
}

impl SandboxJobError {
    /// HTTP status.
    pub fn status(&self) -> u16 {
        match self {
            Self::InvalidRequest { .. } => 400,
            Self::Forbidden(_) => 403,
            Self::NotFound(_) => 404,
            Self::NameConflict { .. } => 409,
            Self::InvalidSandboxOption { .. } | Self::StartingPointUnavailable { .. } => 422,
            Self::SubstrateUnavailable { .. } => 501,
            Self::CapacityExhausted(_) | Self::AdmissionShed => 503,
            Self::Internal(_) => 500,
        }
    }

    /// Stable machine-readable code.
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidRequest { .. } => "invalid-request",
            Self::Forbidden(_) => "forbidden",
            Self::NotFound(_) => "not-found",
            Self::NameConflict { .. } => "name-conflict",
            Self::InvalidSandboxOption { .. } => "invalid-sandbox-option",
            Self::StartingPointUnavailable { .. } => "starting-point-unavailable",
            Self::SubstrateUnavailable { .. } => "substrate-unavailable",
            Self::CapacityExhausted(_) => "capacity-exhausted",
            Self::AdmissionShed => "admission-shed",
            Self::Internal(_) => "internal",
        }
    }

    /// Human-readable detail.
    pub fn detail(&self) -> String {
        match self {
            Self::InvalidRequest { field, detail }
            | Self::InvalidSandboxOption { field, detail } => format!("{field}: {detail}"),
            Self::Forbidden(d) | Self::NotFound(d) | Self::CapacityExhausted(d) => d.clone(),
            Self::Internal(_) => "internal error".into(),
            Self::AdmissionShed => {
                "control plane is saturated; new sandbox jobs are temporarily shed (retry later)"
                    .into()
            }
            Self::StartingPointUnavailable { key, detail } => {
                format!("no usable starting point for {key}: {detail}")
            }
            Self::NameConflict { existing_job_id } => {
                format!("name is in use by live job {existing_job_id}")
            }
            Self::SubstrateUnavailable { substrate, reason } => {
                format!("substrate '{substrate}' is not available on this server: {reason}")
            }
        }
    }
}

/// Outcome of [`SandboxJobManager::create`].
#[derive(Debug, Clone)]
pub struct CreateOutcome {
    pub job: SandboxJob,
    /// `true` when an `Idempotency-Key` replay returned an existing job.
    pub replayed: bool,
}

struct JobEntry {
    record: LedgerRecord,
    control: Option<Arc<dyn JobControl>>,
    /// Combined stdout+stderr size at the last observed change, and when.
    last_output: (u64, Instant),
    /// Signals teardown completion to concurrent destroyers.
    done: tokio::sync::watch::Sender<bool>,
    /// Last failed attempt to drop the job's workspace branch.
    branch_drop_failed_at: Option<Instant>,
}

#[derive(Default)]
struct Inner {
    jobs: HashMap<String, JobEntry>,
    /// (tenant, key) → (job id, first seen).
    idempotency: HashMap<(String, String), (String, Instant)>,
}

/// See module docs.
pub struct SandboxJobManager {
    config: SandboxJobConfig,
    ledger: Ledger,
    backends: HashMap<SandboxSubstrate, Arc<dyn SubstrateBackend>>,
    unavailable: HashMap<SandboxSubstrate, String>,
    signer: CapabilitySigner,
    starting_points: JobStartingPoints,
    inner: Mutex<Inner>,
}

impl std::fmt::Debug for SandboxJobManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SandboxJobManager")
            .field("ledger_dir", &self.config.ledger_dir)
            .field("substrates", &self.backends.keys().collect::<Vec<_>>())
            .finish()
    }
}

fn new_job_id() -> String {
    format!("{SANDBOX_JOB_ID_PREFIX}{}", uuid::Uuid::new_v4().simple())
}

fn token_for(substrate: SandboxSubstrate, payload: &serde_json::Value) -> String {
    format!(
        "{}.v1.{}",
        substrate.as_str(),
        B64.encode(serde_json::to_vec(payload).unwrap_or_default())
    )
}

/// Parse `<substrate>.v1.<base64url(JSON)>`.
fn parse_token(token: &str) -> Option<(SandboxSubstrate, serde_json::Value)> {
    let mut parts = token.splitn(3, '.');
    let substrate = parts.next()?.parse().ok()?;
    if parts.next()? != "v1" {
        return None;
    }
    let bytes = B64.decode(parts.next()?).ok()?;
    let value: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    value.is_object().then_some((substrate, value))
}

impl SandboxJobManager {
    /// Open the ledger, run the startup reconcile (R4: FREE every job that was
    /// live when the previous server instance stopped), and return the
    /// manager. `unavailable` gives the manifest reason for substrates without
    /// a backend.
    pub async fn open(
        config: SandboxJobConfig,
        backends: Vec<Arc<dyn SubstrateBackend>>,
        unavailable: HashMap<SandboxSubstrate, String>,
        signer: CapabilitySigner,
    ) -> Result<Arc<Self>> {
        Self::open_with_starting_points(
            config,
            backends,
            unavailable,
            signer,
            JobStartingPoints::Unsupported("no starting-point source is configured".into()),
        )
        .await
    }

    /// [`Self::open`] with starting-point support (AH5).
    pub async fn open_with_starting_points(
        config: SandboxJobConfig,
        backends: Vec<Arc<dyn SubstrateBackend>>,
        unavailable: HashMap<SandboxSubstrate, String>,
        signer: CapabilitySigner,
        starting_points: JobStartingPoints,
    ) -> Result<Arc<Self>> {
        let ledger = Ledger::open(&config.ledger_dir)?;
        let backends: HashMap<_, _> = backends.into_iter().map(|b| (b.substrate(), b)).collect();
        let manager = Arc::new(Self {
            config,
            ledger,
            backends,
            unavailable,
            signer,
            starting_points,
            inner: Mutex::new(Inner::default()),
        });
        manager.reconcile_on_startup().await?;
        Ok(manager)
    }

    /// Spawn the periodic sweeper; it stops when the manager is dropped.
    pub fn spawn_sweeper(self: &Arc<Self>) -> tokio::task::JoinHandle<()> {
        let weak = Arc::downgrade(self);
        let interval = self.config.sweep_interval;
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(interval);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tick.tick().await;
                let Some(manager) = weak.upgrade() else {
                    return;
                };
                manager.sweep().await;
            }
        })
    }

    /// Server id (stable, derived from the capability key).
    pub fn server_id(&self) -> String {
        self.signer.server_id()
    }

    /// The capability signer (for verification in tests / clients).
    pub fn signer(&self) -> &CapabilitySigner {
        &self.signer
    }

    fn host_info(&self) -> SandboxHostInfo {
        SandboxHostInfo {
            server_id: self.server_id(),
            os: std::env::consts::OS.into(),
            arch: std::env::consts::ARCH.into(),
        }
    }

    fn persist(&self, record: &LedgerRecord) {
        if let Err(e) = self.ledger.write(record) {
            tracing::error!(job_id = %record.job.id, error = %e, "failed to persist sandbox-job ledger record");
        }
    }

    async fn reconcile_on_startup(&self) -> Result<()> {
        let mut records = self.ledger.load_all()?;
        let now = Utc::now();
        for record in records.iter_mut().filter(|r| !r.job.state.is_terminal()) {
            // R4: no substrate can RESUME in v1 → FREE. Under uncertainty (no
            // backend for the substrate any more) the record is still marked
            // destroyed so it stops counting as live; the resource itself can
            // only be freed by a server that has the backend.
            match self.backends.get(&record.job.substrate) {
                Some(backend) => {
                    if let Err(e) = backend
                        .cleanup_from_token(&record.cleanup_payload, self.config.destroy_grace)
                        .await
                    {
                        tracing::warn!(job_id = %record.job.id, error = %e, "startup reconcile teardown failed");
                    }
                }
                None => tracing::warn!(
                    job_id = %record.job.id,
                    substrate = %record.job.substrate,
                    "startup reconcile found a live job for a substrate this server has no backend for"
                ),
            }
            if record.owns_working_directory {
                let _ = remove_dir_all_if_exists(&record.working_directory);
            }
            if let Some(branch) = record.workspace_branch.take() {
                if let Err(e) = self.drop_branch_now(&branch).await {
                    tracing::warn!(job_id = %record.job.id, error = %format!("{e:#}"), "startup reconcile could not drop the job's workspace branch; the sweeper retries");
                    record.workspace_branch = Some(branch);
                }
            }
            record.job.state = SandboxJobState::Destroyed;
            record.job.termination_reason = Some(SandboxTerminationReason::ServerRestart);
            record.job.ended_at.get_or_insert(now);
            record.job.tombstone_expires_at = Some(now + self.tombstone_retention_chrono());
            self.persist(record);
        }
        let mut inner = self.inner.lock().expect("sandbox job lock poisoned");
        for record in records {
            if let Some(key) = record.idempotency_key.clone() {
                inner.idempotency.insert(
                    (record.tenant.clone(), key),
                    (record.job.id.clone(), Instant::now()),
                );
            }
            let (done, _) = tokio::sync::watch::channel(record.job.state.is_terminal());
            inner.jobs.insert(
                record.job.id.clone(),
                JobEntry {
                    record,
                    control: None,
                    last_output: (0, Instant::now()),
                    done,
                    branch_drop_failed_at: None,
                },
            );
        }
        Ok(())
    }

    /// Drop a workspace branch through the configured source.
    async fn drop_branch_now(&self, branch: &JobBranch) -> Result<()> {
        match self.starting_points.source() {
            Some(source) => source.drop_branch(branch).await,
            None => anyhow::bail!(
                "a workspace branch is recorded but this server has no starting-point source to drop it"
            ),
        }
    }

    /// Free a job's owned workspace (R2): its per-job directory or its
    /// starting-point branch. A branch that cannot be dropped stays recorded
    /// (so the starting point stays in use) and the sweeper retries it.
    async fn free_workspace(&self, job_id: &str) {
        let (dir, branch) = {
            let inner = self.inner.lock().expect("sandbox job lock poisoned");
            match inner.jobs.get(job_id) {
                Some(e) => (
                    e.record.owns_working_directory.then(|| e.record.working_directory.clone()),
                    e.record.workspace_branch.clone(),
                ),
                None => return,
            }
        };
        if let Some(dir) = dir {
            let _ = remove_dir_all_if_exists(&dir);
        }
        let Some(branch) = branch else {
            return;
        };
        let dropped = self.drop_branch_now(&branch).await;
        let mut inner = self.inner.lock().expect("sandbox job lock poisoned");
        let Some(entry) = inner.jobs.get_mut(job_id) else {
            return;
        };
        match dropped {
            Ok(()) => {
                entry.record.workspace_branch = None;
                entry.branch_drop_failed_at = None;
                self.persist(&entry.record);
            }
            Err(e) => {
                entry.branch_drop_failed_at = Some(Instant::now());
                tracing::warn!(job_id, error = %format!("{e:#}"), "failed to drop the job's workspace branch; the sweeper retries");
            }
        }
    }

    /// Whether a starting point is in use by a job of this server: a live job
    /// starts (or runs) from it, or a branch of it has not been dropped yet.
    /// Such a starting point must never be evicted (spec § Starting a job
    /// from a starting point, "Cleanup").
    pub fn starting_point_in_use(&self, starting_point_id: &str) -> bool {
        let inner = self.inner.lock().expect("sandbox job lock poisoned");
        inner
            .jobs
            .values()
            .any(|e| ledger::holds_starting_point(&e.record, starting_point_id))
    }

    /// Resolve a launch's `startingPoint` (nothing is created here).
    async fn resolve_starting_point(
        &self,
        tenant: &str,
        substrate: SandboxSubstrate,
        request: &StartingPointRequest,
    ) -> Result<ResolvedStartingPoint, SandboxJobError> {
        if substrate != SandboxSubstrate::LocalSandbox {
            return Err(SandboxJobError::InvalidSandboxOption {
                field: "startingPoint".into(),
                detail: format!("not supported by the {substrate} substrate"),
            });
        }
        let source = match &self.starting_points {
            JobStartingPoints::Supported(source) => source,
            JobStartingPoints::Unsupported(reason) => {
                return Err(SandboxJobError::InvalidSandboxOption {
                    field: "startingPoint".into(),
                    detail: format!("this server cannot start jobs from starting points: {reason}"),
                });
            }
        };
        let unavailable = |detail: String| SandboxJobError::StartingPointUnavailable {
            key: request.key(),
            detail,
        };
        let resolved = source.resolve(tenant, request).await.map_err(|e| match e {
            ResolveError::Unavailable(detail) => unavailable(detail),
            ResolveError::Internal(e) => {
                SandboxJobError::Internal(format!("resolving starting point: {e:#}"))
            }
        })?;
        if let Some(max_age) = request.max_age_seconds {
            let age = (Utc::now() - resolved.created_at).num_seconds().max(0) as u64;
            if age > max_age {
                return Err(unavailable(format!(
                    "the newest match ({}) is {age}s old, older than maxAgeSeconds",
                    resolved.snapshot_id
                )));
            }
        }
        Ok(resolved)
    }

    fn tombstone_retention_chrono(&self) -> chrono::Duration {
        chrono::Duration::from_std(self.config.tombstone_retention)
            .unwrap_or_else(|_| chrono::Duration::hours(1))
    }

    /// Resolve `{job}` (id or name) within a tenant. Names resolve to the live
    /// job first, then to the most recent tombstone.
    fn resolve<'a>(inner: &'a Inner, tenant: &str, key: &str) -> Option<&'a JobEntry> {
        if key.starts_with(SANDBOX_JOB_ID_PREFIX) {
            return inner.jobs.get(key).filter(|e| e.record.tenant == tenant);
        }
        inner
            .jobs
            .values()
            .filter(|e| e.record.tenant == tenant && e.record.job.name == key)
            .max_by_key(|e| (!e.record.job.state.is_tombstone(), e.record.job.created_at))
    }

    /// Whether a job is still live (non-terminal) in this server's ledger:
    /// `Some(true)` live, `Some(false)` ended (exited/failed/destroyed), `None`
    /// unknown to this ledger (never created here, tombstone expired, or the
    /// ledger was lost). Resource reconcilers treat anything but `Some(true)`
    /// as "no live owner" (spec § The `cloud-vm` substrate, Reconcile).
    pub fn job_liveness(&self, job_id: &str) -> Option<bool> {
        let inner = self.inner.lock().expect("sandbox job lock poisoned");
        inner.jobs.get(job_id).map(|e| !e.record.job.state.is_terminal())
    }

    /// `GET /sandbox-jobs/{job}`.
    pub fn get(&self, tenant: &str, key: &str) -> Result<SandboxJob, SandboxJobError> {
        let inner = self.inner.lock().expect("sandbox job lock poisoned");
        Self::resolve(&inner, tenant, key)
            .map(|e| e.record.job.clone())
            .ok_or_else(|| SandboxJobError::NotFound(format!("no sandbox job '{key}'")))
    }

    /// `GET /sandbox-jobs`.
    pub fn list(
        &self,
        tenant: &str,
        labels: &[(String, String)],
        state: Option<SandboxJobState>,
        substrate: Option<SandboxSubstrate>,
        include_tombstones: bool,
    ) -> Vec<SandboxJob> {
        let inner = self.inner.lock().expect("sandbox job lock poisoned");
        let mut out: Vec<SandboxJob> = inner
            .jobs
            .values()
            .map(|e| &e.record)
            .filter(|r| r.tenant == tenant)
            .map(|r| &r.job)
            .filter(|j| include_tombstones || !j.state.is_tombstone())
            .filter(|j| state.is_none_or(|s| j.state == s))
            .filter(|j| substrate.is_none_or(|s| j.substrate == s))
            .filter(|j| labels.iter().all(|(k, v)| j.labels.get(k) == Some(v)))
            .cloned()
            .collect();
        out.sort_by(|a, b| a.created_at.cmp(&b.created_at).then_with(|| a.id.cmp(&b.id)));
        out
    }

    /// Path of a job's log stream, after tenant resolution.
    pub fn log_path(
        &self,
        tenant: &str,
        key: &str,
        stream: &str,
    ) -> Result<PathBuf, SandboxJobError> {
        let inner = self.inner.lock().expect("sandbox job lock poisoned");
        let entry = Self::resolve(&inner, tenant, key)
            .ok_or_else(|| SandboxJobError::NotFound(format!("no sandbox job '{key}'")))?;
        let file = match stream {
            "stdout" => "stdout.log",
            "stderr" => "stderr.log",
            other => {
                return Err(SandboxJobError::InvalidRequest {
                    field: "stream".into(),
                    detail: format!("must be stdout or stderr, got '{other}'"),
                });
            }
        };
        Ok(self.ledger.job_dir(&entry.record.job.id).join(file))
    }

    /// `POST /sandbox-jobs`.
    pub async fn create(
        self: &Arc<Self>,
        tenant: &str,
        idempotency_key: Option<String>,
        req: CreateSandboxJobRequest,
    ) -> Result<CreateOutcome, SandboxJobError> {
        req.validate()
            .map_err(|(field, detail)| SandboxJobError::InvalidRequest { field, detail })?;
        req.sandbox
            .validate()
            .map_err(|(field, detail)| SandboxJobError::InvalidSandboxOption { field, detail })?;
        req.validate_option_combinations()
            .map_err(|(field, detail)| SandboxJobError::InvalidSandboxOption { field, detail })?;
        let ttl = req.ttl_seconds.unwrap_or(self.config.default_ttl_seconds);
        if ttl > self.config.max_ttl_seconds {
            return Err(SandboxJobError::InvalidSandboxOption {
                field: "ttlSeconds".into(),
                detail: format!(
                    "exceeds this server's maximum of {}",
                    self.config.max_ttl_seconds
                ),
            });
        }
        // Before anything is recorded, as for a missing backend.
        if let Some(reason) = crate::server_places::launch_refusal() {
            return Err(SandboxJobError::SubstrateUnavailable {
                substrate: req.substrate,
                reason,
            });
        }
        let Some(backend) = self.backends.get(&req.substrate).cloned() else {
            // Nothing recorded: a 501 can never leak a resource.
            return Err(SandboxJobError::SubstrateUnavailable {
                substrate: req.substrate,
                reason: self
                    .unavailable
                    .get(&req.substrate)
                    .cloned()
                    .unwrap_or_else(|| "no backend is configured".into()),
            });
        };
        if req.substrate == SandboxSubstrate::LocalSandbox
            && (req.image.is_some() || req.flavor.is_some())
        {
            return Err(SandboxJobError::InvalidSandboxOption {
                field: if req.image.is_some() {
                    "image"
                } else {
                    "flavor"
                }
                .into(),
                detail: "not applicable to the local-sandbox substrate".into(),
            });
        }
        // A replayed Idempotency-Key returns the original job even when its
        // starting point or its working directory has since become
        // unavailable.
        if let Some(job) = idempotency_key.as_ref().and_then(|key| {
            let inner = self.inner.lock().expect("sandbox job lock poisoned");
            let (existing, _) = inner.idempotency.get(&(tenant.to_string(), key.clone()))?;
            inner.jobs.get(existing).map(|e| e.record.job.clone())
        }) {
            return Ok(CreateOutcome {
                job,
                replayed: true,
            });
        }
        // No job runs where this server keeps its jobs, whatever its
        // substrate.
        if let Some(dir) = &req.working_directory {
            if !std::path::Path::new(dir).is_dir() {
                return Err(SandboxJobError::InvalidRequest {
                    field: "workingDirectory".into(),
                    detail: "is not an existing directory".into(),
                });
            }
            if self.ledger.holds(std::path::Path::new(dir)) {
                return Err(SandboxJobError::InvalidRequest {
                    field: "workingDirectory".into(),
                    detail: "is where this server keeps its sandbox jobs".into(),
                });
            }
        }
        // A local-sandbox job starts on this host, in the directory a caller
        // names: only one the gate admits, opened once here.
        let opened_working_directory = match (&req.working_directory, req.substrate) {
            (Some(dir), SandboxSubstrate::LocalSandbox) => {
                let refused = |detail: String| SandboxJobError::InvalidRequest {
                    field: "workingDirectory".into(),
                    detail,
                };
                let Some(gate) = &self.config.working_directory_gate else {
                    return Err(refused(
                        "this server admits no workingDirectory (it has no workspace roots)".into(),
                    ));
                };
                Some((gate.0)(std::path::Path::new(dir)).map_err(refused)?)
            }
            _ => None,
        };
        // AH5: resolve before anything is recorded. A launch never builds a
        // starting point, and an unresolvable one leaves no trace (like 501).
        let starting_point = match &req.starting_point {
            Some(sp) => Some(self.resolve_starting_point(tenant, req.substrate, sp).await?),
            None => None,
        };

        let job_id = new_job_id();
        let now = Utc::now();
        let job_dir = self.ledger.job_dir(&job_id);
        // A starting-point job's workspace is its branch, known once created.
        let (owns_wd, mut working_directory) = match (&req.working_directory, &starting_point) {
            (Some(_), _) if opened_working_directory.is_some() => (
                false,
                opened_working_directory
                    .as_ref()
                    .map(|opened| opened.path.clone())
                    .unwrap_or_default(),
            ),
            (Some(dir), _) => (false, PathBuf::from(dir)),
            (None, Some(_)) => (false, PathBuf::new()),
            (None, None) => (true, job_dir.join("work")),
        };

        // ---- R1: admission + record, atomically w.r.t. other creates ----
        let record = {
            let mut inner = self.inner.lock().expect("sandbox job lock poisoned");
            if let Some(key) = &idempotency_key {
                if let Some((existing, _)) =
                    inner.idempotency.get(&(tenant.to_string(), key.clone()))
                {
                    if let Some(entry) = inner.jobs.get(existing) {
                        return Ok(CreateOutcome {
                            job: entry.record.job.clone(),
                            replayed: true,
                        });
                    }
                }
            }
            if let Some(live) = inner.jobs.values().find(|e| {
                e.record.tenant == tenant
                    && e.record.job.name == req.name
                    && !e.record.job.state.is_tombstone()
            }) {
                return Err(SandboxJobError::NameConflict {
                    existing_job_id: live.record.job.id.clone(),
                });
            }
            let live = inner
                .jobs
                .values()
                .filter(|e| {
                    e.record.job.substrate == req.substrate && !e.record.job.state.is_terminal()
                })
                .count();
            if live >= self.config.max_concurrent_jobs as usize {
                return Err(SandboxJobError::CapacityExhausted(format!(
                    "{} of {} concurrent {} jobs are running",
                    live, self.config.max_concurrent_jobs, req.substrate
                )));
            }
            let pre_spawn_payload = serde_json::json!({ "jobId": job_id, "tenant": tenant, "serverId": self.server_id() });
            let record = LedgerRecord {
                version: ledger::LEDGER_RECORD_VERSION,
                tenant: tenant.to_string(),
                idempotency_key: idempotency_key.clone(),
                owns_working_directory: owns_wd,
                working_directory: working_directory.clone(),
                workspace_branch: None,
                cleanup_payload: pre_spawn_payload.clone(),
                job: SandboxJob {
                    id: job_id.clone(),
                    name: req.name.clone(),
                    substrate: req.substrate,
                    state: SandboxJobState::Pending,
                    termination_reason: None,
                    exit_code: None,
                    command_exit_code: None,
                    command_signal: None,
                    error: None,
                    labels: req.labels.clone(),
                    command: req.command.clone(),
                    created_at: now,
                    started_at: None,
                    ended_at: None,
                    expires_at: now + chrono::Duration::seconds(ttl as i64),
                    tombstone_expires_at: None,
                    ttl_seconds: ttl,
                    idle_timeout_seconds: req.idle_timeout_seconds,
                    cleanup_token: token_for(req.substrate, &pre_spawn_payload),
                    host: self.host_info(),
                    addresses: Vec::new(),
                    links: SandboxJobLinks {
                        self_link: format!("/api/v1/sandbox-jobs/{job_id}"),
                        logs: format!("/api/v1/sandbox-jobs/{job_id}/logs"),
                    },
                    starting_point: starting_point.clone(),
                },
            };
            // Durable BEFORE the resource exists. If this fails, nothing was
            // created and the request fails cleanly.
            self.ledger
                .write(&record)
                .map_err(|e| SandboxJobError::Internal(format!("ledger write failed: {e:#}")))?;
            if let Some(key) = &idempotency_key {
                inner.idempotency.insert(
                    (tenant.to_string(), key.clone()),
                    (job_id.clone(), Instant::now()),
                );
            }
            let (done, _) = tokio::sync::watch::channel(false);
            inner.jobs.insert(
                job_id.clone(),
                JobEntry {
                    record: record.clone(),
                    control: None,
                    last_output: (0, Instant::now()),
                    done,
                    branch_drop_failed_at: None,
                },
            );
            record
        };

        // ---- create the substrate resource ----
        self.update(&job_id, |r| {
            if r.job.state == SandboxJobState::Pending {
                r.job.state = SandboxJobState::Starting;
            }
        });
        // AH5: the job's branch, created after the ledger entry (R1) and
        // recorded (with the cleanup token) as soon as it exists.
        let branched = match (&starting_point, self.starting_points.source()) {
            (Some(sp), Some(source)) => match source.branch(tenant, sp).await {
                Ok(branch) => {
                    working_directory = branch.exec_path.clone();
                    self.update(&job_id, |r| {
                        r.working_directory = branch.exec_path.clone();
                        if let Some(obj) = r.cleanup_payload.as_object_mut() {
                            obj.insert(
                                WORKSPACE_BRANCH_PAYLOAD_KEY.into(),
                                serde_json::to_value(&branch).unwrap_or_default(),
                            );
                        }
                        r.job.cleanup_token = token_for(r.job.substrate, &r.cleanup_payload);
                        r.workspace_branch = Some(branch.clone());
                    });
                    Ok(())
                }
                Err(e) => Err(e.context("creating the job's starting-point branch")),
            },
            (Some(_), None) => Err(anyhow::anyhow!("starting points are not supported")),
            (None, _) => Ok(()),
        };
        let prepared = branched.and_then(|()| -> Result<SpawnSpec> {
            std::fs::create_dir_all(&job_dir)?;
            if owns_wd {
                std::fs::create_dir_all(&working_directory)?;
            }
            let mut request_env = req.env.clone();
            request_env.insert(JOB_ID_ENV.into(), job_id.clone());
            request_env.insert(JOB_NAME_ENV.into(), req.name.clone());
            let (env, workload_env) =
                launch_environments(&self.config.base_env, &request_env, &self.config.pinned_env);
            Ok(SpawnSpec {
                job_id: job_id.clone(),
                name: req.name.clone(),
                command: req.command.clone(),
                stdin: req.stdin.clone(),
                env,
                workload_env,
                workload_env_path: job_dir.join(WORKLOAD_ENV_FILE_NAME),
                request_env,
                tenant: tenant.to_string(),
                server_id: self.server_id(),
                expires_at: record.job.expires_at,
                image: req.image.clone(),
                flavor: req.flavor.clone(),
                working_directory: working_directory.clone(),
                opened_working_directory: opened_working_directory.clone(),
                options: req.sandbox.clone(),
                labels: req.labels.clone(),
                stdout_path: job_dir.join("stdout.log"),
                stderr_path: job_dir.join("stderr.log"),
                command_status_path: job_dir.join("command-status.json"),
            })
        });
        let spawned = match prepared {
            Ok(spec) => backend.spawn(spec).await,
            Err(e) => Err(e),
        };
        let spawned = match spawned {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!(job_id = %job_id, error = %format!("{e:#}"), "sandbox job launch failed");
                self.free_workspace(&job_id).await;
                let job = self.finish(&job_id, |r| {
                    r.job.state = SandboxJobState::Failed;
                    r.job.termination_reason = Some(SandboxTerminationReason::LaunchFailed);
                    r.job.error = Some(format!("{e:#}"));
                    r.job.ended_at = Some(Utc::now());
                });
                return Ok(CreateOutcome {
                    job: job.ok_or_else(|| SandboxJobError::Internal("job vanished".into()))?,
                    replayed: false,
                });
            }
        };

        // Bind the substrate payload to this tenant and server so a token can
        // only be redeemed where it was issued.
        let mut cleanup_payload = spawned.cleanup_payload;
        if let Some(obj) = cleanup_payload.as_object_mut() {
            obj.insert("tenant".into(), tenant.into());
            obj.insert("serverId".into(), self.server_id().into());
        }
        let branch = {
            let inner = self.inner.lock().expect("sandbox job lock poisoned");
            inner.jobs.get(&job_id).and_then(|e| e.record.workspace_branch.clone())
        };
        if let (Some(branch), Some(obj)) = (branch, cleanup_payload.as_object_mut()) {
            obj.insert(
                WORKSPACE_BRANCH_PAYLOAD_KEY.into(),
                serde_json::to_value(&branch).unwrap_or_default(),
            );
        }
        let token = token_for(req.substrate, &cleanup_payload);
        let destroy_raced = {
            let mut inner = self.inner.lock().expect("sandbox job lock poisoned");
            let entry = inner.jobs.get_mut(&job_id).expect("job recorded above");
            entry.control = Some(spawned.control.clone());
            entry.record.cleanup_payload = cleanup_payload;
            entry.record.job.cleanup_token = token;
            let raced = entry.record.job.state == SandboxJobState::Destroying;
            if !raced {
                entry.record.job.state = SandboxJobState::Running;
                entry.record.job.started_at = Some(Utc::now());
            }
            self.persist(&entry.record);
            raced
        };
        self.spawn_exit_watcher(job_id.clone(), spawned.exit);
        if destroy_raced {
            // A DELETE arrived while we were spawning; honour it now.
            let _ = self.teardown(&job_id, SandboxTerminationReason::Destroyed).await;
        }
        let job = self.get(tenant, &job_id)?;
        Ok(CreateOutcome {
            job,
            replayed: false,
        })
    }

    /// Mutate a record under the lock and persist it.
    fn update(&self, job_id: &str, f: impl FnOnce(&mut LedgerRecord)) -> Option<SandboxJob> {
        let mut inner = self.inner.lock().expect("sandbox job lock poisoned");
        let entry = inner.jobs.get_mut(job_id)?;
        f(&mut entry.record);
        self.persist(&entry.record);
        Some(entry.record.job.clone())
    }

    /// Like [`Self::update`] for a transition into a terminal state: also
    /// releases waiters.
    fn finish(&self, job_id: &str, f: impl FnOnce(&mut LedgerRecord)) -> Option<SandboxJob> {
        let mut inner = self.inner.lock().expect("sandbox job lock poisoned");
        let entry = inner.jobs.get_mut(job_id)?;
        f(&mut entry.record);
        entry.control = None;
        self.persist(&entry.record);
        let _ = entry.done.send(true);
        Some(entry.record.job.clone())
    }

    fn spawn_exit_watcher(
        self: &Arc<Self>,
        job_id: String,
        exit: tokio::sync::oneshot::Receiver<JobExit>,
    ) {
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            let exit = exit.await.unwrap_or(JobExit {
                exit_code: None,
                detail: Some("job watcher lost".into()),
                command: None,
            });
            let Some(manager) = weak.upgrade() else {
                return;
            };
            let exited_by_itself = {
                let inner = manager.inner.lock().expect("sandbox job lock poisoned");
                // A job being destroyed is finished by the teardown path.
                inner.jobs.get(&job_id).is_some_and(|e| {
                    e.record.job.state == SandboxJobState::Running
                        || e.record.job.state == SandboxJobState::Starting
                })
            };
            if !exited_by_itself {
                return;
            }
            // R2: free the substrate on completion.
            manager.free_workspace(&job_id).await;
            manager.finish(&job_id, |r| {
                r.job.state = SandboxJobState::Exited;
                r.job.termination_reason = Some(SandboxTerminationReason::Completed);
                r.job.exit_code = exit.exit_code;
                let command = exit.command.unwrap_or_default();
                r.job.command_exit_code = command.exit_code;
                r.job.command_signal = command.signal;
                r.job.error = exit.detail;
                r.job.ended_at = Some(Utc::now());
            });
        });
    }

    /// Tear down a job (idempotent). Returns the final record.
    async fn teardown(
        self: &Arc<Self>,
        job_id: &str,
        reason: SandboxTerminationReason,
    ) -> Result<SandboxJob, SandboxJobError> {
        enum Plan {
            AlreadyDone(Box<SandboxJob>),
            Tombstone,
            Wait(tokio::sync::watch::Receiver<bool>),
            Kill(
                Option<Arc<dyn JobControl>>,
                tokio::sync::watch::Receiver<bool>,
            ),
        }
        let plan = {
            let mut inner = self.inner.lock().expect("sandbox job lock poisoned");
            let entry = inner
                .jobs
                .get_mut(job_id)
                .ok_or_else(|| SandboxJobError::NotFound(format!("no sandbox job '{job_id}'")))?;
            match entry.record.job.state {
                SandboxJobState::Destroyed => Plan::AlreadyDone(Box::new(entry.record.job.clone())),
                SandboxJobState::Exited | SandboxJobState::Failed => Plan::Tombstone,
                SandboxJobState::Destroying => Plan::Wait(entry.done.subscribe()),
                SandboxJobState::Pending | SandboxJobState::Starting => {
                    // `create` is mid-spawn; it will observe Destroying and
                    // call back into teardown once it holds the handle.
                    entry.record.job.state = SandboxJobState::Destroying;
                    entry.record.job.termination_reason = Some(reason);
                    self.persist(&entry.record);
                    Plan::Wait(entry.done.subscribe())
                }
                SandboxJobState::Running => {
                    entry.record.job.state = SandboxJobState::Destroying;
                    entry.record.job.termination_reason = Some(reason);
                    self.persist(&entry.record);
                    Plan::Kill(entry.control.clone(), entry.done.subscribe())
                }
            }
        };
        let retention = self.tombstone_retention_chrono();
        match plan {
            Plan::AlreadyDone(job) => Ok(*job),
            Plan::Tombstone => self
                .update(job_id, |r| {
                    r.job.state = SandboxJobState::Destroyed;
                    r.job.tombstone_expires_at = Some(Utc::now() + retention);
                })
                .ok_or_else(|| SandboxJobError::NotFound(job_id.into())),
            Plan::Wait(mut done) => {
                // The `create` path may still hold no handle (Pending/Starting)
                // — if it is us who must finish (handle now present), do so.
                let control = {
                    let inner = self.inner.lock().expect("sandbox job lock poisoned");
                    inner.jobs.get(job_id).and_then(|e| e.control.clone())
                };
                if let Some(control) = control {
                    self.kill_and_finish(job_id, control).await;
                } else {
                    let _ = done.wait_for(|d| *d).await;
                }
                self.get_by_id(job_id)
            }
            Plan::Kill(control, _done) => {
                match control {
                    Some(control) => self.kill_and_finish(job_id, control).await,
                    None => {
                        self.finish_destroyed(job_id).await;
                    }
                }
                self.get_by_id(job_id)
            }
        }
    }

    async fn kill_and_finish(&self, job_id: &str, control: Arc<dyn JobControl>) {
        control.terminate(self.config.destroy_grace).await;
        self.finish_destroyed(job_id).await;
    }

    async fn finish_destroyed(&self, job_id: &str) {
        let retention = self.tombstone_retention_chrono();
        self.free_workspace(job_id).await;
        self.finish(job_id, |r| {
            if r.job.state != SandboxJobState::Destroyed {
                r.job.state = SandboxJobState::Destroyed;
                r.job.ended_at.get_or_insert(Utc::now());
                r.job.tombstone_expires_at = Some(Utc::now() + retention);
            }
        });
    }

    fn get_by_id(&self, job_id: &str) -> Result<SandboxJob, SandboxJobError> {
        let inner = self.inner.lock().expect("sandbox job lock poisoned");
        inner
            .jobs
            .get(job_id)
            .map(|e| e.record.job.clone())
            .ok_or_else(|| SandboxJobError::NotFound(job_id.into()))
    }

    /// `DELETE /sandbox-jobs/{job}`. With `wait == false` the teardown runs in
    /// the background and the `destroying` record is returned.
    pub async fn destroy(
        self: &Arc<Self>,
        tenant: &str,
        key: &str,
        wait: bool,
    ) -> Result<SandboxJob, SandboxJobError> {
        let job_id = {
            let inner = self.inner.lock().expect("sandbox job lock poisoned");
            Self::resolve(&inner, tenant, key)
                .map(|e| e.record.job.id.clone())
                .ok_or_else(|| SandboxJobError::NotFound(format!("no sandbox job '{key}'")))?
        };
        if wait {
            return self.teardown(&job_id, SandboxTerminationReason::Destroyed).await;
        }
        let me = Arc::clone(self);
        let id = job_id.clone();
        tokio::spawn(async move {
            let _ = me.teardown(&id, SandboxTerminationReason::Destroyed).await;
        });
        // Give the teardown task a chance to flip the state before replying.
        tokio::task::yield_now().await;
        self.get_by_id(&job_id)
    }

    /// `POST /sandbox-jobs/cleanup`.
    pub async fn cleanup_token(
        self: &Arc<Self>,
        tenant: &str,
        token: &str,
    ) -> Result<SandboxCleanupOutcome, SandboxJobError> {
        let (substrate, payload) =
            parse_token(token).ok_or_else(|| SandboxJobError::InvalidRequest {
                field: "cleanupToken".into(),
                detail: "malformed cleanup token".into(),
            })?;
        let job_id = payload.get("jobId").and_then(|v| v.as_str()).unwrap_or_default().to_string();
        let foreign = || {
            SandboxJobError::NotFound(
                "cleanup token was not issued to this tenant by this server".into(),
            )
        };
        // Tokens minted before spawn carry tenant/server; the substrate
        // payload minted after spawn is resolved through the ledger entry.
        if let Some(t) = payload.get("tenant").and_then(|v| v.as_str()) {
            if t != tenant {
                return Err(foreign());
            }
        }
        if let Some(s) = payload.get("serverId").and_then(|v| v.as_str()) {
            if s != self.server_id() {
                return Err(foreign());
            }
        }
        let known = {
            let inner = self.inner.lock().expect("sandbox job lock poisoned");
            inner.jobs.get(&job_id).map(|e| (e.record.tenant.clone(), e.record.job.state))
        };
        match known {
            Some((owner, _)) if owner != tenant => Err(foreign()),
            Some((_, state)) => {
                let already = state.is_terminal();
                self.teardown(&job_id, SandboxTerminationReason::Reaped).await?;
                Ok(if already {
                    SandboxCleanupOutcome::AlreadyFreed
                } else {
                    SandboxCleanupOutcome::Freed
                })
            }
            None => {
                // No ledger entry (tombstone expired, or ledger lost): the
                // substrate tears down from the token alone.
                let backend = self.backends.get(&substrate).cloned().ok_or_else(|| {
                    SandboxJobError::SubstrateUnavailable {
                        substrate,
                        reason: "no backend is configured".into(),
                    }
                })?;
                let outcome = backend
                    .cleanup_from_token(&payload, self.config.destroy_grace)
                    .await
                    .map_err(|e| SandboxJobError::Internal(format!("{e:#}")))?;
                // The job's starting-point branch, when it had one.
                let Some(branch) = payload.get(WORKSPACE_BRANCH_PAYLOAD_KEY) else {
                    return Ok(outcome);
                };
                let branch: JobBranch = serde_json::from_value(branch.clone()).map_err(|_| {
                    SandboxJobError::InvalidRequest {
                        field: "cleanupToken".into(),
                        detail: "malformed workspace branch in cleanup token".into(),
                    }
                })?;
                match self.drop_branch_now(&branch).await {
                    Ok(()) => Ok(SandboxCleanupOutcome::Freed),
                    Err(e) => {
                        // An already-dropped branch is the idempotent case.
                        tracing::info!(job_id = %job_id, error = %format!("{e:#}"), "cleanup token's workspace branch was not dropped (already gone?)");
                        Ok(outcome)
                    }
                }
            }
        }
    }

    /// One sweeper pass: TTL, idle timeout, tombstone expiry, idempotency GC.
    pub async fn sweep(self: &Arc<Self>) {
        let now = Utc::now();
        let mut expire = Vec::new();
        let mut idle = Vec::new();
        let mut drop_tombstones = Vec::new();
        let mut tombstone_expired_exits = Vec::new();
        let mut retry_branches = Vec::new();
        {
            let mut inner = self.inner.lock().expect("sandbox job lock poisoned");
            let window = self.config.idempotency_window;
            inner.idempotency.retain(|_, (_, seen)| seen.elapsed() < window);
            for (id, entry) in inner.jobs.iter_mut() {
                let job = &entry.record.job;
                // A terminal job whose branch could not be dropped yet.
                if job.state.is_terminal()
                    && entry.record.workspace_branch.is_some()
                    && entry.branch_drop_failed_at.is_none_or(|t| t.elapsed() >= BRANCH_DROP_RETRY)
                {
                    entry.branch_drop_failed_at = Some(Instant::now());
                    retry_branches.push(id.clone());
                }
                match job.state {
                    SandboxJobState::Running => {
                        if now >= job.expires_at {
                            expire.push(id.clone());
                            continue;
                        }
                        if let Some(idle_s) = job.idle_timeout_seconds {
                            let dir = self.ledger.job_dir(id);
                            let size = ["stdout.log", "stderr.log"]
                                .iter()
                                .filter_map(|f| std::fs::metadata(dir.join(f)).ok())
                                .map(|m| m.len())
                                .sum::<u64>();
                            if size != entry.last_output.0 {
                                entry.last_output = (size, Instant::now());
                            } else if entry.last_output.1.elapsed() >= Duration::from_secs(idle_s) {
                                idle.push(id.clone());
                            }
                        }
                    }
                    SandboxJobState::Exited | SandboxJobState::Failed => {
                        if now >= job.expires_at {
                            tombstone_expired_exits.push(id.clone());
                        }
                    }
                    SandboxJobState::Destroyed => {
                        // A tombstone keeps recording a branch not yet dropped.
                        if job.tombstone_expires_at.is_some_and(|t| now >= t)
                            && entry.record.workspace_branch.is_none()
                        {
                            drop_tombstones.push(id.clone());
                        }
                    }
                    _ => {}
                }
            }
            for id in &drop_tombstones {
                if let Some(entry) = inner.jobs.remove(id) {
                    if let Some(key) = entry.record.idempotency_key {
                        inner.idempotency.remove(&(entry.record.tenant, key));
                    }
                }
            }
        }
        for id in retry_branches {
            self.free_workspace(&id).await;
        }
        for id in drop_tombstones {
            if let Err(e) = self.ledger.remove(&id) {
                tracing::warn!(job_id = %id, error = %e, "failed to remove expired sandbox-job tombstone");
            }
        }
        for id in tombstone_expired_exits {
            let _ = self.teardown(&id, SandboxTerminationReason::TtlExpired).await;
        }
        for (ids, reason) in [
            (expire, SandboxTerminationReason::TtlExpired),
            (idle, SandboxTerminationReason::IdleTimeout),
        ] {
            for id in ids {
                let me = Arc::clone(self);
                tokio::spawn(async move {
                    let _ = me.teardown(&id, reason).await;
                });
            }
        }
    }

    /// Build and sign the capability manifest.
    pub fn capabilities(&self) -> Result<SignedCapabilityManifest> {
        let now = Utc::now();
        let substrates: Vec<SubstrateCapability> = SandboxSubstrate::ALL
            .into_iter()
            .map(|name| match self.backends.get(&name) {
                Some(b) => SubstrateCapability {
                    name,
                    available: true,
                    isolation: b.isolation(),
                    max_concurrent_jobs: Some(self.config.max_concurrent_jobs),
                    reason: None,
                },
                None => SubstrateCapability {
                    name,
                    available: false,
                    isolation: Vec::new(),
                    max_concurrent_jobs: None,
                    reason: Some(
                        self.unavailable
                            .get(&name)
                            .cloned()
                            .unwrap_or_else(|| "no backend is configured".into()),
                    ),
                },
            })
            .collect();
        let os = std::env::consts::OS.to_string();
        let arch = std::env::consts::ARCH.to_string();
        let labels = derive_capability_labels(&os, &arch, &substrates, &self.config.extra_labels);
        let starting_points = match (
            self.backends.contains_key(&SandboxSubstrate::LocalSandbox),
            &self.starting_points,
        ) {
            (true, JobStartingPoints::Supported(source)) => source.capability(),
            (true, JobStartingPoints::Unsupported(reason)) => StartingPointCapability {
                supported: false,
                kinds: Vec::new(),
                reason: Some(reason.clone()),
            },
            (false, _) => StartingPointCapability {
                supported: false,
                kinds: Vec::new(),
                reason: Some("the local-sandbox substrate is not available".into()),
            },
        };
        let manifest = CapabilityManifest {
            schema: CAPABILITY_MANIFEST_SCHEMA.into(),
            server_id: self.server_id(),
            issued_at: now,
            expires_at: now
                + chrono::Duration::from_std(self.config.manifest_validity)
                    .unwrap_or_else(|_| chrono::Duration::minutes(10)),
            os,
            arch,
            substrates,
            limits: CapabilityLimits {
                max_ttl_seconds: self.config.max_ttl_seconds,
                default_ttl_seconds: self.config.default_ttl_seconds,
            },
            labels,
            starting_points,
        };
        self.signer.sign(&manifest).context("signing capability manifest")
    }
}

#[cfg(test)]
mod tests;
