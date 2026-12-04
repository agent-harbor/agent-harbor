// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Starting, watching and restarting engines (Inference-Node.md IN-AREQ1,
//! IN-AREQ2, IN-AREQ6 to IN-AREQ8).
//!
//! Every engine start goes through [`prepare`], the same steps whoever runs
//! the engine:
//!
//! 1. The model is pulled if it is absent (when the configuration allows),
//!    then leased: with `verify-on-start`, every file is re-hashed first, so a
//!    corrupted model never serves (IN-AREQ2).
//! 2. The engine's GPUs are checked against its memory budget, querying only
//!    its own cards (IN-AREQ7).
//! 3. The launch command is built ([`crate::engines`]).
//!
//! Two runners use it:
//!
//! - [`Supervisor`], for `ah-inference-node serve` (the Docker image): it
//!   spawns each engine, sets its nice value, polls its health, and restarts
//!   it with backoff when it exits.
//! - `ah-inference-node run-engine <name>`, for the NixOS module: systemd
//!   runs one unit per engine, so `CPUWeight=` and `Nice=` apply per engine
//!   (IN-AREQ8), and the command execs the engine in place after
//!   [`prepare`], keeping the model lease open across the exec.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use sha2::{Digest, Sha256};
use tokio::sync::{RwLock, watch};

use crate::catalog::{Catalog, ModelEntry};
use crate::config::{EngineConfig, LicenseGateVerdict, NodeConfig};
use crate::engines::{self, Launch};
use crate::gpu::{GpuTool, check_engine_gpus};
use crate::models::{ModelError, ModelLease, ModelManager, ModelState};

/// What one engine is doing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "kebab-case")]
pub enum EngineState {
    /// Not started yet.
    Pending,
    /// Waiting for something outside the node: its model, or its GPUs.
    Waiting { reason: String },
    /// Refused to start under `exposure = "public"` because the model requires
    /// an active commercial license attestation (IN-AREQ13).
    LicenseRequired { reason: String },
    /// Started; its health endpoint has not answered yet.
    Starting,
    /// Its health endpoint answers.
    Ready,
    /// It exited or cannot start; `restarts` says how often it was retried.
    Failed { reason: String },
    /// Stopped on purpose.
    Stopped,
}

/// One engine's status, as `/health` reports it (IN-AREQ6).
#[derive(Debug, Clone, Serialize)]
pub struct EngineStatus {
    pub name: String,
    pub capability: String,
    pub engine: String,
    pub model: String,
    pub port: u16,
    #[serde(flatten)]
    pub state: EngineState,
    /// The model's digest: sha256 over its files' catalog digests.
    pub model_digest: String,
    /// sha256 (12 hex) of the engine's configuration and launch command: a
    /// change of any setting changes it.
    pub settings_digest: String,
    /// The program the engine runs.
    pub program: String,
    pub pid: Option<u32>,
    pub restarts: u32,
    /// When the engine last became ready, in seconds since the Unix epoch.
    pub ready_since: Option<u64>,
}

/// The name an engine goes by: `name` when set, else its capability.
pub fn engine_name(cfg: &EngineConfig) -> String {
    cfg.name.clone().unwrap_or_else(|| cfg.capability.as_str().to_string())
}

/// sha256 over a model's file digests, in catalog order: one id for the
/// exact set of bytes an engine loads.
pub fn model_digest(model: &ModelEntry) -> String {
    let mut h = Sha256::new();
    for f in &model.files {
        h.update(f.path.as_bytes());
        h.update([0]);
        h.update(f.sha256.as_bytes());
        h.update([0]);
    }
    hex::encode(h.finalize())
}

/// sha256 (first 12 hex digits) of the engine's configuration and launch.
pub fn settings_digest(cfg: &EngineConfig, launch: &Launch) -> String {
    let body = serde_json::to_vec(&(cfg, launch)).expect("configuration serialises");
    hex::encode(Sha256::digest(body))[..12].to_string()
}

/// Why an engine cannot start now.
#[derive(Debug, thiserror::Error)]
pub enum PrepareError {
    #[error("model {0:?} is not in the catalog")]
    UnknownModel(String),
    #[error("commercial license required for model {model:?}: {reason}")]
    LicenseRequired { model: String, reason: String },
    #[error(transparent)]
    Model(#[from] ModelError),
    #[error(transparent)]
    Gpu(#[from] crate::gpu::GpuError),
    #[error(transparent)]
    GpuCheck(#[from] crate::gpu::GpuCheckError),
    #[error(transparent)]
    Launch(#[from] engines::LaunchError),
    #[error("cannot lay out the engine's files: {0}")]
    Plan(#[from] std::io::Error),
}

/// An engine ready to start: the lease that keeps its model from being
/// pruned, and its command.
#[derive(Debug)]
pub struct Prepared {
    pub lease: ModelLease,
    /// The leases on the engine's `extra-models`, held as long as `lease`.
    pub extra_leases: Vec<ModelLease>,
    pub launch: Launch,
    pub settings_digest: String,
    /// The port the engine itself listens on: its configured port, or the
    /// internal one when the node fronts it.
    pub engine_port: u16,
    /// The node's key, when the engine enforces it on its own port; the
    /// node's own requests to the engine (its warm-up) must carry it.
    pub engine_key: Option<String>,
}

/// Steps 1-3 of an engine start (see the module documentation).
pub async fn prepare(
    node: &NodeConfig,
    catalog: &Catalog,
    manager: &ModelManager,
    gpu_tool: &GpuTool,
    cfg: &EngineConfig,
    own_pids: &[u32],
) -> Result<Prepared, PrepareError> {
    let model = catalog
        .get(&cfg.model)
        .ok_or_else(|| PrepareError::UnknownModel(cfg.model.clone()))?;
    // Fail-closed commercial license gate (IN-AREQ13): refuse to pull or start
    // any model blocked under the node's exposure posture.
    let now = chrono::Utc::now();
    if let LicenseGateVerdict::Blocked { reason } = node.evaluate_license_gate(model, now) {
        return Err(PrepareError::LicenseRequired {
            model: model.id.clone(),
            reason,
        });
    }
    for id in &cfg.extra_models {
        let extra = catalog.get(id).ok_or_else(|| PrepareError::UnknownModel(id.clone()))?;
        if let LicenseGateVerdict::Blocked { reason } = node.evaluate_license_gate(extra, now) {
            return Err(PrepareError::LicenseRequired {
                model: extra.id.clone(),
                reason,
            });
        }
    }
    if node.pull_on_start && matches!(manager.state(model)?, ModelState::Absent) {
        manager.pull(model, &|_, _| {}).await?;
    }
    let lease = manager.lease(model, node.verify_on_start)?;
    let mut extra_entries = Vec::new();
    let mut extra_leases = Vec::new();
    for id in &cfg.extra_models {
        let extra = catalog.get(id).ok_or_else(|| PrepareError::UnknownModel(id.clone()))?;
        if node.pull_on_start && matches!(manager.state(extra)?, ModelState::Absent) {
            manager.pull(extra, &|_, _| {}).await?;
        }
        extra_leases.push(manager.lease(extra, node.verify_on_start)?);
        extra_entries.push(extra);
    }
    if !cfg.gpus.is_empty() {
        let gpus = gpu_tool.gpus(&cfg.gpus).await?;
        let processes = gpu_tool.processes(&cfg.gpus).await?;
        let budget = cfg.gpu_memory_budget_mib.unwrap_or(node.default_foreign_gpu_mib);
        check_engine_gpus(&cfg.gpus, budget, &gpus, &processes, own_pids)?;
    }
    let program = node.programs.get(&cfg.engine).map(PathBuf::as_path);
    // A fronted engine (one with no key support of its own) binds to
    // loopback on its internal port; the node's front owns its public port.
    let (effective, listen) = crate::front::effective(node, cfg);
    let extras: Vec<(&crate::catalog::ModelEntry, &std::path::Path)> =
        extra_entries.iter().zip(&extra_leases).map(|(m, l)| (*m, l.dir())).collect();
    let mut launch =
        engines::launch_with_extras(&effective, model, lease.dir(), &extras, &listen, program)?;
    let mut engine_key = None;
    if let Some(key_file) = &node.api_key_file {
        let key = std::fs::read_to_string(key_file)?;
        engines::apply_key(&mut launch, &cfg.engine, key_file, key.trim());
        if launch.key_enforced {
            engine_key = Some(key.trim().to_string());
        }
        if !launch.key_enforced && !node.is_loopback_only() && !crate::front::needs_front(node, cfg)
        {
            tracing::warn!(
                engine = %cfg.engine,
                port = cfg.port,
                "this engine's port is not authenticated (IN-AREQ9)"
            );
        }
    }
    engines::apply_plan(&launch)?;
    let settings_digest = settings_digest(cfg, &launch);
    Ok(Prepared {
        lease,
        extra_leases,
        launch,
        settings_digest,
        engine_port: effective.port,
        engine_key,
    })
}

/// The shared view of every engine's status.
pub type Statuses = Arc<RwLock<BTreeMap<String, EngineStatus>>>;

/// Builds the initial status table from the configuration.
pub fn initial_statuses(node: &NodeConfig, catalog: &Catalog) -> BTreeMap<String, EngineStatus> {
    let now = chrono::Utc::now();
    node.engines
        .iter()
        .map(|cfg| {
            let model = catalog.get(&cfg.model);
            let model_digest = model.map(model_digest).unwrap_or_default();
            let initial_state = match model.map(|m| node.evaluate_license_gate(m, now)) {
                Some(LicenseGateVerdict::Blocked { reason }) => {
                    EngineState::LicenseRequired { reason }
                }
                _ => EngineState::Pending,
            };
            let program = node
                .programs
                .get(&cfg.engine)
                .map(|p| p.display().to_string())
                .or_else(|| engines::default_program(&cfg.engine).map(str::to_string))
                .unwrap_or_default();
            (
                engine_name(cfg),
                EngineStatus {
                    name: engine_name(cfg),
                    capability: cfg.capability.as_str().into(),
                    engine: cfg.engine.clone(),
                    model: cfg.model.clone(),
                    port: cfg.port,
                    state: initial_state,
                    model_digest,
                    settings_digest: String::new(),
                    program,
                    pid: None,
                    restarts: 0,
                    ready_since: None,
                },
            )
        })
        .collect()
}

/// Supervises every configured engine as a child process (`serve`).
pub struct Supervisor {
    node: Arc<NodeConfig>,
    catalog: Arc<Catalog>,
    manager: ModelManager,
    gpu_tool: GpuTool,
    statuses: Statuses,
    http: reqwest::Client,
    /// Warm-up loads a model, which can take minutes.
    warmup_http: reqwest::Client,
    /// How long a started engine may take to answer its health endpoint for
    /// the first time ([`READY_TIMEOUT`] unless overridden).
    ready_timeout: Duration,
}

/// How long a started engine may take to answer its health endpoint for the
/// first time before it is declared failed. Loading a 22 GB GGUF took 62 s;
/// SGLang's first start, CUDA-graph capture included, took 1396 s on two
/// 24 GB Ampere cards (IN11, 2026-11-30). Once an engine has been ready, a
/// failed health check never counts against this limit: see `watch`.
pub const READY_TIMEOUT: Duration = Duration::from_secs(1800);
/// The longest wait between restarts.
const MAX_BACKOFF: Duration = Duration::from_secs(300);
/// How long an engine gets to exit after SIGTERM.
const STOP_GRACE: Duration = Duration::from_secs(30);

impl Supervisor {
    pub fn new(
        node: Arc<NodeConfig>,
        catalog: Arc<Catalog>,
        manager: ModelManager,
        gpu_tool: GpuTool,
    ) -> Self {
        let statuses = Arc::new(RwLock::new(initial_statuses(&node, &catalog)));
        Self {
            node,
            catalog,
            manager,
            gpu_tool,
            statuses,
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(5))
                .build()
                .expect("a plain HTTP client builds"),
            warmup_http: reqwest::Client::builder()
                .timeout(Duration::from_secs(1800))
                .build()
                .expect("a plain HTTP client builds"),
            ready_timeout: READY_TIMEOUT,
        }
    }

    /// Overrides how long a started engine may take to become ready for the
    /// first time (default [`READY_TIMEOUT`]). Tests use a short limit; a
    /// library consumer may need a longer one for a slow engine.
    pub fn with_ready_timeout(mut self, timeout: Duration) -> Self {
        self.ready_timeout = timeout;
        self
    }

    /// The shared status table the control API reads.
    pub fn statuses(&self) -> Statuses {
        self.statuses.clone()
    }

    /// Runs every engine until `shutdown` turns true, then stops them.
    pub async fn run(self: Arc<Self>, shutdown: watch::Receiver<bool>) {
        let mut tasks = Vec::new();
        for cfg in self.node.engines.clone() {
            let me = self.clone();
            let rx = shutdown.clone();
            tasks.push(tokio::spawn(async move { me.run_engine(cfg, rx).await }));
        }
        for t in tasks {
            let _ = t.await;
        }
    }

    async fn set(&self, name: &str, f: impl FnOnce(&mut EngineStatus)) {
        if let Some(s) = self.statuses.write().await.get_mut(name) {
            f(s);
        }
    }

    async fn run_engine(&self, cfg: EngineConfig, mut shutdown: watch::Receiver<bool>) {
        let name = engine_name(&cfg);
        let mut failures: u32 = 0;
        let mut last_pid: Option<u32> = None;
        loop {
            if *shutdown.borrow() {
                break;
            }
            let own: Vec<u32> = last_pid.into_iter().collect();
            let prepared = match prepare(
                &self.node,
                &self.catalog,
                &self.manager,
                &self.gpu_tool,
                &cfg,
                &own,
            )
            .await
            {
                Ok(p) => p,
                Err(PrepareError::LicenseRequired { reason, .. }) => {
                    tracing::warn!(
                        engine = %name,
                        %reason,
                        "engine blocked by commercial license gate (IN-AREQ13)"
                    );
                    self.set(&name, |s| s.state = EngineState::LicenseRequired { reason }).await;
                    if wait_or_shutdown(&mut shutdown, Duration::from_secs(30)).await {
                        break;
                    }
                    continue;
                }
                Err(e) => {
                    let reason = e.to_string();
                    tracing::warn!(engine = %name, %reason, "engine cannot start yet");
                    self.set(&name, |s| s.state = EngineState::Waiting { reason }).await;
                    if wait_or_shutdown(&mut shutdown, Duration::from_secs(30)).await {
                        break;
                    }
                    continue;
                }
            };
            let digest = prepared.settings_digest.clone();
            let mut child = match spawn(&prepared.launch, cfg.nice) {
                Ok(c) => c,
                Err(e) => {
                    let reason = format!("cannot start {}: {e}", prepared.launch.program.display());
                    tracing::error!(engine = %name, %reason);
                    self.set(&name, |s| s.state = EngineState::Failed { reason }).await;
                    failures += 1;
                    if wait_or_shutdown(&mut shutdown, backoff(failures)).await {
                        break;
                    }
                    continue;
                }
            };
            let pid = child.id();
            last_pid = pid;
            self.set(&name, |s| {
                s.state = EngineState::Starting;
                s.pid = pid;
                s.settings_digest = digest;
            })
            .await;
            // Probed on the engine's own port: for a fronted engine the
            // public port is the key-checking front (IN-AREQ9).
            let health = format!(
                "http://127.0.0.1:{}{}",
                prepared.engine_port, prepared.launch.health_path
            );
            let warmup = prepared
                .launch
                .warmup_post
                .as_ref()
                .map(|p| format!("http://127.0.0.1:{}{p}", prepared.engine_port));
            let outcome = self
                .watch(
                    &name,
                    &mut child,
                    &health,
                    warmup.as_deref(),
                    prepared.engine_key.as_deref(),
                    &mut shutdown,
                )
                .await;
            drop(prepared.lease);
            drop(prepared.extra_leases);
            match outcome {
                Watched::Shutdown => {
                    stop(&mut child).await;
                    self.set(&name, |s| {
                        s.state = EngineState::Stopped;
                        s.pid = None;
                    })
                    .await;
                    break;
                }
                Watched::Exited(reason) | Watched::NeverReady(reason) => {
                    stop(&mut child).await;
                    failures += 1;
                    tracing::error!(engine = %name, %reason, failures, "engine stopped; restarting after a pause");
                    self.set(&name, |s| {
                        s.state = EngineState::Failed { reason };
                        s.pid = None;
                        s.restarts += 1;
                        s.ready_since = None;
                    })
                    .await;
                    if wait_or_shutdown(&mut shutdown, backoff(failures)).await {
                        break;
                    }
                }
            }
        }
    }

    /// Polls the engine's health until it is ready, then waits for it to
    /// exit or for shutdown.
    async fn watch(
        &self,
        name: &str,
        child: &mut tokio::process::Child,
        health: &str,
        warmup: Option<&str>,
        engine_key: Option<&str>,
        shutdown: &mut watch::Receiver<bool>,
    ) -> Watched {
        let started = tokio::time::Instant::now();
        let mut ready = false;
        // Whether the engine has answered its health check at least once.
        // The readiness limit applies only until then: a serving engine
        // whose health check fails (SGLang's /health queues behind a long
        // prefill and misses the 5 s client timeout) is reported, never
        // killed for "not becoming ready" (IN11 window, 2026-11-30).
        let mut ever_ready = false;
        let mut warmed = false;
        loop {
            tokio::select! {
                status = child.wait() => {
                    let s = status.map(|s| s.to_string()).unwrap_or_else(|e| e.to_string());
                    return Watched::Exited(format!("the engine exited ({s})"));
                }
                _ = shutdown.changed() => {
                    if *shutdown.borrow() { return Watched::Shutdown; }
                }
                _ = tokio::time::sleep(Duration::from_secs(if ready { 10 } else { 1 })) => {
                    let ok = self.http.get(health).send().await.is_ok_and(|r| r.status().is_success());
                    if let (true, false, false, Some(url)) = (ok, ready, warmed, warmup) {
                        // Load the model before declaring the engine ready, so
                        // the first real request does not pay for it. A failed
                        // warm-up is logged; the engine still serves.
                        warmed = true;
                        // An engine that enforces the key (Speaches) refuses
                        // the warm-up without it (RFC 6750 §2.1).
                        let mut req = self.warmup_http.post(url);
                        if let Some(key) = engine_key {
                            req = req.bearer_auth(key);
                        }
                        let res = req.send().await;
                        if let Err(e) = res.and_then(|r| r.error_for_status()) {
                            tracing::warn!(engine = %name, %url, error = %e, "warm-up failed");
                        }
                    }
                    if ok && !ready {
                        ready = true;
                        ever_ready = true;
                        let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).ok();
                        self.set(name, |s| { s.state = EngineState::Ready; s.ready_since = now; }).await;
                        tracing::info!(engine = %name, "engine ready");
                    } else if !ok && ready {
                        // A ready engine that stops answering is reported,
                        // not killed: a long request may block it briefly.
                        self.set(name, |s| s.state = EngineState::Starting).await;
                        ready = false;
                    } else if ok {
                        self.set(name, |s| if s.state != EngineState::Ready { s.state = EngineState::Ready }).await;
                        ready = true;
                    } else if !ever_ready && started.elapsed() > self.ready_timeout {
                        return Watched::NeverReady(format!("no healthy answer from {health} within {}s", self.ready_timeout.as_secs()));
                    }
                }
            }
        }
    }
}

enum Watched {
    Shutdown,
    Exited(String),
    NeverReady(String),
}

fn backoff(failures: u32) -> Duration {
    let secs = 2u64.saturating_pow(failures.min(9));
    Duration::from_secs(secs).min(MAX_BACKOFF)
}

/// Waits `d`; true when shutdown was requested meanwhile.
async fn wait_or_shutdown(shutdown: &mut watch::Receiver<bool>, d: Duration) -> bool {
    tokio::select! {
        _ = tokio::time::sleep(d) => *shutdown.borrow(),
        _ = shutdown.changed() => *shutdown.borrow(),
    }
}

/// Spawns the engine with its environment and nice value. The child gets
/// its own process group, so stopping it also stops what it started.
fn spawn(launch: &Launch, nice: i32) -> std::io::Result<tokio::process::Child> {
    let mut cmd = tokio::process::Command::new(&launch.program);
    cmd.args(&launch.args).envs(&launch.env).kill_on_drop(true);
    cmd.process_group(0);
    // SAFETY: the closure runs in the forked child before exec and calls only
    // async-signal-safe functions (setpriority(2)).
    unsafe {
        cmd.pre_exec(move || {
            if nice != 0 && libc::setpriority(libc::PRIO_PROCESS, 0, nice) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    cmd.spawn()
}

/// SIGTERM to the engine's process group, then SIGKILL after a grace period.
async fn stop(child: &mut tokio::process::Child) {
    if let Some(pid) = child.id() {
        // SAFETY: kill(2) on our own child's process group.
        unsafe {
            libc::kill(-(pid as i32), libc::SIGTERM);
        }
        if tokio::time::timeout(STOP_GRACE, child.wait()).await.is_ok() {
            return;
        }
        unsafe {
            libc::kill(-(pid as i32), libc::SIGKILL);
        }
    }
    let _ = child.wait().await;
}

/// For a node whose engines systemd runs (the NixOS module): polls each
/// engine's health endpoint and keeps the status table current, until
/// `shutdown` turns true. Every engine's health path is `/health`.
pub async fn watch_external(
    node: Arc<NodeConfig>,
    catalog: Arc<Catalog>,
    statuses: Statuses,
    mut shutdown: watch::Receiver<bool>,
) {
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .expect("a plain HTTP client builds");
    loop {
        let now = chrono::Utc::now();
        for cfg in &node.engines {
            let name = engine_name(cfg);
            if let Some(model) = catalog.get(&cfg.model) {
                if let LicenseGateVerdict::Blocked { reason } =
                    node.evaluate_license_gate(model, now)
                {
                    if let Some(s) = statuses.write().await.get_mut(&name) {
                        s.state = EngineState::LicenseRequired { reason };
                        s.ready_since = None;
                    }
                    continue;
                }
            }
            let (effective, _) = crate::front::effective(&node, cfg);
            let url = format!("http://127.0.0.1:{}/health", effective.port);
            let ok = http.get(&url).send().await.is_ok_and(|r| r.status().is_success());
            if let Some(s) = statuses.write().await.get_mut(&name) {
                if ok && s.state != EngineState::Ready {
                    s.state = EngineState::Ready;
                    s.ready_since =
                        SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).ok();
                } else if !ok {
                    s.state = EngineState::Waiting {
                        reason: format!("no healthy answer from {url} (systemd runs this engine)"),
                    };
                    s.ready_since = None;
                }
            }
        }
        if wait_or_shutdown(&mut shutdown, Duration::from_secs(10)).await {
            return;
        }
    }
}
