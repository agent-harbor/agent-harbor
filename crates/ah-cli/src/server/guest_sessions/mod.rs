// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The host half of a guest session on a managed host (Batch K2c-1,
//! `specs/Executor-Enrollment.md` §3.1.1, decisions D2, D3 and D7–D10).
//!
//! A host configured with `enrollment.session-runtime = "guest"`
//! ([`config`]) serves its pull-RPCs with [`GuestSessionServices`] instead of
//! `InVmLocalServices`. It keeps everything that is the executor's own on the
//! host (the SVID connection, the epoch fence, the command journal, credential
//! redemption, result retention: it is still wrapped by
//! `RetainingLocalServices` and served by the fenced dispatcher) and forwards
//! every session-scoped request into that session's guest:
//!
//! - **`ExecuteAgent`** provisions the session's guest from its starting point
//!   ([`provisioner`], D10), checks the guest's protocol version, installs the
//!   session bundle (the credentials the host redeemed, the recording-upload
//!   token, the Extras bundle) through the SSH session's standard input,
//!   starts the persistent runner, and forwards the request without its
//!   credentials. A fresh recording-upload token is pushed into the guest
//!   before each one expires.
//! - **Every other session-scoped verb** (the diffs, file reads, logs,
//!   recording reads, the `Workspace` verb with its snapshots and forks) is
//!   forwarded to the session's guest, and only there. A session with no
//!   guest is refused (`guest_session_not_found`); nothing is ever served on,
//!   or written to, the host in its place (D3).
//! - **Refused until Batch K2c-4** (`guest_session_unsupported`): the branch
//!   verbs (they name no session), `ExecuteOperation`, `CancelOperation` and
//!   `ResumeAgent`. A guest-mode host withdraws `operations.program` and
//!   `sessions.resume` from its `Hello`, so the server does not send them.
//! - **Host verbs**: `Heartbeat`, `Goodbye` (and `AwaitAgentResult`, which the
//!   retention wrapper answers on the host).
//!
//! [`guest_route`] classifies every verb with an exhaustive match, so a new
//! verb does not compile until someone decides where a guest-mode host serves
//! it.
//!
//! **Fail closed.** A guest-mode host whose runtime is not usable (no
//! provisioner, a failed probe, a misconfigured key) refuses every session
//! (`guest_runtime_unavailable`) and reports `bare`. It never falls back to
//! running a session on the host.
//!
//! **A guest ends** when the server says its session ended (`EndSession`, D8:
//! the router tears it down), or, as a backstop, once its deadline passes
//! (D5, [`GuestSessionServices::sweep_deadlines_once`]). An idle-linger timer
//! is not the mechanism.
//!
//! **A finished session's guest can be suspended** (Batch K2c-2): once its
//! run has ended and it has had no call for `suspend-idle-secs`, or when the
//! host is at its maximum and a new session needs the room, it is suspended
//! to disk ([`provisioner::GuestProvisioner::suspend`]) and stops counting
//! toward `max-guests`; the next call for its session resumes it. Its
//! session is not ended: only `EndSession` or the deadline ends it.
//!
//! **No shared filesystem between guests (D9).** Each guest is its own
//! machine: nothing here assumes two sessions on one host see each other's
//! files. The server's task-state sync (`hosted_task_state_sync`) still
//! assumes that two sessions on one executor share one replica; making each
//! guest session a replica of its own is Batch K2c-3.

pub mod config;
pub mod provisioner;
#[cfg(target_os = "linux")]
pub mod qemu;
pub mod sealed_memory;
pub mod transport;

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use ah_executor_control_proto::guest::{
    GUEST_PROTOCOL_VERSION, GuestReply, GuestRequest, SessionBundle, check_protocol,
    guest_runtime_unavailable, guest_session_not_found, guest_session_unsupported,
};
use ah_executor_control_proto::{
    AgentExitPayload, BranchDiffPayload, BranchFilePayload, BranchFileWrittenPayload,
    BranchStatusPayload, BranchesPayload, PullRpcError, PullRpcRequest, PullRpcResponse,
    SessionDiffPathPayload, SessionDiffPayload, SessionFilePayload, SessionLogsPayload,
};
use async_trait::async_trait;
use tracing::{info, warn};

use self::config::GuestRuntimeConfig;
use self::provisioner::{
    GuestHandle, GuestProvisioner, GuestSpec, StartingPoint, StartingPointImage, StartingPointLayer,
};
use self::transport::{GUEST_CALL_TIMEOUT, GuestTransport};
use crate::server::pull_rpc_dispatcher::{ExecuteAgentRequest, LocalServices};
use crate::server::recording_credentials::GuestRecordingTokenIssuer;

/// How soon a recording-token push that failed (the hub unreachable, the
/// guest busy) is tried again.
const REFRESH_RETRY: Duration = Duration::from_secs(60);

/// Where a guest-mode host serves a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuestRoute {
    /// In the request's session's guest, and only there.
    Forward,
    /// On the host: the executor's own verbs.
    Host,
    /// Refused with `guest_session_unsupported` (or, for the deferred stream,
    /// `not_implemented`): nothing serves it on a guest-mode host yet.
    Refuse,
}

/// Where a guest-mode host serves `request`. Exhaustive: a new verb does not
/// compile until it is routed here (and in [`GuestSessionServices`]).
pub fn guest_route(request: &PullRpcRequest) -> GuestRoute {
    match request {
        PullRpcRequest::GetSessionDiff { .. }
        | PullRpcRequest::GetSessionDiffPath { .. }
        | PullRpcRequest::ReadSessionFile { .. }
        | PullRpcRequest::GetSessionLogs { .. }
        | PullRpcRequest::GetRecordingMoments { .. }
        | PullRpcRequest::RecordingSeek { .. }
        | PullRpcRequest::GetRecordingHistory { .. }
        | PullRpcRequest::ExecuteAgent { .. }
        | PullRpcRequest::Workspace { .. } => GuestRoute::Forward,
        PullRpcRequest::Heartbeat { .. }
        | PullRpcRequest::Goodbye { .. }
        // The host tears the session's guest down (D8).
        | PullRpcRequest::EndSession { .. }
        // Answered by the retention wrapper on the host; the router forwards
        // it to the guest only to rejoin a launch whose SSH session dropped.
        | PullRpcRequest::AwaitAgentResult { .. } => GuestRoute::Host,
        PullRpcRequest::ListBranches { .. }
        | PullRpcRequest::BranchStatus { .. }
        | PullRpcRequest::BranchDiff { .. }
        | PullRpcRequest::ReadBranchFile { .. }
        | PullRpcRequest::WriteBranchFile { .. }
        | PullRpcRequest::StreamSessionEvents { .. }
        | PullRpcRequest::ExecuteOperation(_)
        | PullRpcRequest::CancelOperation { .. }
        | PullRpcRequest::ResumeAgent(_) => GuestRoute::Refuse,
    }
}

/// Whether this host's guest runtime can run sessions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuestReadiness {
    Ready,
    /// Not usable; the reason.
    Unavailable(String),
}

/// The `session.shape` a host advertises (§6.8, Batch K2c-2): `guest` only
/// when the host is configured to run its sessions in guests
/// (`enrollment.session-runtime = "guest"`) **and** its guest runtime is ready
/// (its provisioner's probe passed: for QEMU/KVM, `/dev/kvm`, the image,
/// `qemu`, `pasta` and a cloud-init seed tool are all there). Everything else
/// is `bare`: a host-mode host, a misconfigured one, and a guest-mode host
/// whose runtime is unavailable or was never probed (`None`). A guest-mode
/// host that reports `bare` also refuses every session, so placement never
/// counts on a guest it cannot boot.
pub fn advertised_session_shape(
    runtime: &config::SessionRuntime,
    readiness: Option<&GuestReadiness>,
) -> ah_domain_types::executor_features::session_shape::SessionShape {
    use ah_domain_types::executor_features::session_shape::SessionShape;
    match (runtime, readiness) {
        (config::SessionRuntime::Guest, Some(GuestReadiness::Ready)) => SessionShape::Guest,
        _ => SessionShape::Bare,
    }
}

/// Remove from a guest-mode host's `Hello` what it does not serve until Batch
/// K2c-4: `operations.program` (a task operation's program would run on the
/// host) and `sessions.resume`.
pub fn withdraw_guest_unsupported_features(
    features: &mut Vec<ah_domain_types::executor_features::FeatureDescriptor>,
) {
    features.retain(|feature| {
        feature.name.as_str() != ah_executor_control_proto::OPERATION_PROGRAM_FEATURE
            && feature.name.as_str() != ah_executor_control_proto::SESSION_RESUME_FEATURE
    });
}

/// Apply this host's session runtime to the features its `Hello` advertises
/// (Executor-Enrollment §6.8), after the manifest merge so a manifest cannot
/// override any of it:
///
/// - a guest-mode host (configured or misconfigured) withdraws what it does
///   not serve yet ([`withdraw_guest_unsupported_features`]);
/// - `session.shape` is [`advertised_session_shape`] of the runtime and its
///   readiness (`guest` only for a configured, ready guest runtime), whatever
///   a manifest said;
/// - `sessions.end`: every daemon understands `EndSession` (D8), so a
///   guest-mode host is always told when its sessions end.
pub fn apply_session_runtime_to_hello(
    features: &mut Vec<ah_domain_types::executor_features::FeatureDescriptor>,
    runtime: &config::SessionRuntime,
    readiness: Option<&GuestReadiness>,
) {
    if runtime.is_guest() {
        withdraw_guest_unsupported_features(features);
    }
    let session_shape = advertised_session_shape(runtime, readiness).to_feature();
    features.retain(|f| f.name != session_shape.name);
    features.push(session_shape);
    let session_end = crate::server::enrollment_pool::session_end_feature();
    features.retain(|f| f.name != session_end.name);
    features.push(session_end);
}

/// This host's guest runtime: its provisioner and whether it is ready
/// (Batch K2c-2), decided once per daemon process like the runtime itself
/// ([`config::configured`]), so every connection's `Hello` and the router
/// agree.
///
/// - A host-mode host has none (`None`, unprobed).
/// - A misconfigured host has no provisioner and is not ready.
/// - A guest-mode Linux host uses the QEMU/KVM provisioner (`qemu`) with
///   its VM directories under `[enrollment.guest] guests-dir` (default
///   `guests/` beside the daemon's database), probed now: `/dev/kvm`, the
///   image, `qemu`, `pasta` and a cloud-init seed tool.
/// - Any other host has no guest runtime yet.
pub async fn production_runtime(
    runtime: &config::SessionRuntime,
    config: &GuestRuntimeConfig,
) -> (Option<Arc<dyn GuestProvisioner>>, Option<GuestReadiness>) {
    type Decided = (Option<Arc<dyn GuestProvisioner>>, Option<GuestReadiness>);
    static DECIDED: tokio::sync::OnceCell<Decided> = tokio::sync::OnceCell::const_new();
    DECIDED
        .get_or_init(|| async { decide_runtime(runtime, config).await })
        .await
        .clone()
}

/// [`production_runtime`]'s one decision, uncached.
pub async fn decide_runtime(
    runtime: &config::SessionRuntime,
    config: &GuestRuntimeConfig,
) -> (Option<Arc<dyn GuestProvisioner>>, Option<GuestReadiness>) {
    match runtime {
        config::SessionRuntime::Host => (None, None),
        config::SessionRuntime::Misconfigured(reason) => {
            (None, Some(GuestReadiness::Unavailable(reason.clone())))
        }
        config::SessionRuntime::Guest => {
            #[cfg(target_os = "linux")]
            {
                let default_guests_dir = ah_server::recorder::default_daemon_db_path()
                    .parent()
                    .map(|parent| parent.join("guests"))
                    .unwrap_or_else(|| std::path::PathBuf::from("guests"));
                let provisioner: Arc<dyn GuestProvisioner> =
                    Arc::new(qemu::QemuGuestProvisioner::new(
                        qemu::QemuGuestOptions::from_config(config, default_guests_dir),
                    ));
                let readiness = match provisioner.probe().await {
                    Ok(()) => GuestReadiness::Ready,
                    Err(reason) => GuestReadiness::Unavailable(reason),
                };
                (Some(provisioner), Some(readiness))
            }
            #[cfg(not(target_os = "linux"))]
            {
                let _ = config;
                (
                    None,
                    Some(GuestReadiness::Unavailable(
                        "this host's operating system has no guest runtime (QEMU/KVM guests run \
                         on Linux)"
                            .to_string(),
                    )),
                )
            }
        }
    }
}

/// Where a session's guest starts from.
pub trait StartingPointSource: Send + Sync {
    /// The starting point of `session_id`, whose agent runs in `cwd`.
    fn starting_point(
        &self,
        session_id: &str,
        cwd: Option<&str>,
    ) -> Result<StartingPoint, PullRpcError>;
}

/// The starting point every session gets until the server names one (K2c-2,
/// K2d): the configured image as Layer 2, the `ExecuteAgent` `cwd` as the
/// workspace path inside the guest, and no delta.
pub struct ConfiguredStartingPoints {
    pub image: Option<String>,
}

impl StartingPointSource for ConfiguredStartingPoints {
    fn starting_point(
        &self,
        _session_id: &str,
        cwd: Option<&str>,
    ) -> Result<StartingPoint, PullRpcError> {
        let cwd = cwd.ok_or_else(|| {
            PullRpcError::bad_request("a guest session needs the workspace path its agent runs in")
        })?;
        Ok(StartingPoint {
            image: StartingPointImage {
                layer: StartingPointLayer::AhBase,
                reference: self.image.clone().unwrap_or_default(),
            },
            workspace_path: cwd.into(),
            delta: None,
        })
    }
}

/// Turns a guest's handle into a transport (the handle's own by default; a
/// test substitutes a recording one).
pub trait GuestTransportFactory: Send + Sync {
    fn transport_for(&self, handle: &GuestHandle) -> Arc<dyn GuestTransport>;
}

/// The handle's own transport.
pub struct HandleTransports;

impl GuestTransportFactory for HandleTransports {
    fn transport_for(&self, handle: &GuestHandle) -> Arc<dyn GuestTransport> {
        handle.transport()
    }
}

/// The host's own services on a guest-mode host: only the executor's own
/// verbs. Production uses one that does nothing ([`NoHostServices`]).
pub struct NoHostServices;

#[async_trait]
impl LocalServices for NoHostServices {
    async fn get_session_diff(
        &self,
        _session_id: &str,
    ) -> Result<SessionDiffPayload, PullRpcError> {
        Err(guest_session_unsupported(
            "a guest-mode host serves no session itself",
        ))
    }
    async fn read_branch_file(&self, _: &str, _: &str) -> Result<BranchFilePayload, PullRpcError> {
        Err(guest_session_unsupported(
            "a guest-mode host serves no branch itself",
        ))
    }
    async fn write_branch_file(
        &self,
        _: &str,
        _: &str,
        _: Vec<u8>,
    ) -> Result<BranchFileWrittenPayload, PullRpcError> {
        Err(guest_session_unsupported(
            "a guest-mode host serves no branch itself",
        ))
    }
}

/// One live guest.
struct GuestEntry {
    handle: GuestHandle,
    transport: Arc<dyn GuestTransport>,
    refresher: std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// When a call for its session last started or ended (Unix seconds).
    last_activity: AtomicI64,
    /// Whether the session's agent run has ended (its `ExecuteAgent` was
    /// answered): only a finished session's guest is ever suspended, so a
    /// running agent never loses its connections.
    finished: AtomicBool,
}

impl GuestEntry {
    fn new(handle: GuestHandle, transport: Arc<dyn GuestTransport>, finished: bool) -> Self {
        Self {
            handle,
            transport,
            refresher: std::sync::Mutex::new(None),
            last_activity: AtomicI64::new(chrono::Utc::now().timestamp()),
            finished: AtomicBool::new(finished),
        }
    }

    fn touch(&self) {
        self.last_activity.store(chrono::Utc::now().timestamp(), Ordering::Relaxed);
    }
}

impl Drop for GuestEntry {
    fn drop(&mut self) {
        if let Some(task) = self.refresher.lock().unwrap_or_else(|p| p.into_inner()).take() {
            task.abort();
        }
    }
}

/// How the router is built.
pub struct GuestSessionOptions {
    pub provisioner: Option<Arc<dyn GuestProvisioner>>,
    /// Why there is no usable runtime, when the configuration already says
    /// (a misconfigured key).
    pub misconfigured: Option<String>,
    pub config: GuestRuntimeConfig,
    pub server_url: Option<String>,
    pub recording_tokens: Option<Arc<dyn GuestRecordingTokenIssuer>>,
    pub starting_points: Arc<dyn StartingPointSource>,
    pub transports: Arc<dyn GuestTransportFactory>,
    /// The host's own services, for the executor's own verbs only.
    pub host: Arc<dyn LocalServices>,
    /// The Extras bundle the host daemon would give an agent it ran itself.
    pub extras_bundle_base64: Option<String>,
    /// How often guests past their deadline (and finished guests idle past
    /// `suspend-idle-secs`) are looked for.
    pub deadline_sweep_interval: Duration,
}

impl GuestSessionOptions {
    /// Options with no provisioner, which refuse every session until one is
    /// set (production sets the QEMU/KVM one, [`production_runtime`]).
    pub fn without_runtime(config: GuestRuntimeConfig) -> Self {
        Self {
            provisioner: None,
            misconfigured: None,
            starting_points: Arc::new(ConfiguredStartingPoints {
                image: config.image.clone(),
            }),
            config,
            server_url: None,
            recording_tokens: None,
            transports: Arc::new(HandleTransports),
            host: Arc::new(NoHostServices),
            extras_bundle_base64: None,
            deadline_sweep_interval: Duration::from_secs(30),
        }
    }
}

/// The guest-mode `LocalServices` (see the module documentation).
pub struct GuestSessionServices {
    options: GuestSessionOptions,
    readiness: GuestReadiness,
    /// The live guests. Lock order: `guests` before `suspended`.
    guests: tokio::sync::Mutex<HashMap<String, Arc<GuestEntry>>>,
    /// The guests suspended to disk (Batch K2c-2), by session; a call for one
    /// resumes it.
    suspended: tokio::sync::Mutex<HashMap<String, GuestHandle>>,
    /// Per-session launch locks ([`Self::launch_lock`]).
    launches: std::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

impl GuestSessionServices {
    /// Build the router, probe its runtime, adopt or reap the guests a
    /// previous daemon left, and start the deadline sweep. Must run on a
    /// Tokio runtime.
    pub async fn start(options: GuestSessionOptions) -> Arc<Self> {
        let readiness = match (&options.misconfigured, &options.provisioner) {
            (Some(reason), _) => GuestReadiness::Unavailable(reason.clone()),
            (None, None) => GuestReadiness::Unavailable(
                "no guest provisioner is available on this host".to_string(),
            ),
            (None, Some(provisioner)) => match provisioner.probe().await {
                Ok(()) => GuestReadiness::Ready,
                Err(reason) => GuestReadiness::Unavailable(reason),
            },
        };
        if let GuestReadiness::Unavailable(reason) = &readiness {
            warn!(
                component = "guest-sessions",
                reason = %reason,
                "this host runs every session in a guest, and its guest runtime is not usable: \
                 it refuses every session and reports `bare`"
            );
        }
        let router = Arc::new(Self {
            options,
            readiness,
            guests: tokio::sync::Mutex::new(HashMap::new()),
            suspended: tokio::sync::Mutex::new(HashMap::new()),
            launches: std::sync::Mutex::new(HashMap::new()),
        });
        router.adopt_or_reap().await;
        let weak = Arc::downgrade(&router);
        let interval = router.options.deadline_sweep_interval;
        tokio::spawn(sweep_deadlines(weak, interval));
        router
    }

    /// Whether this host can run guest sessions.
    pub fn readiness(&self) -> &GuestReadiness {
        &self.readiness
    }

    /// The sessions whose guests are live.
    pub async fn live_sessions(&self) -> Vec<String> {
        let mut sessions: Vec<String> = self.guests.lock().await.keys().cloned().collect();
        sessions.sort();
        sessions
    }

    /// The sessions whose guests are suspended to disk.
    pub async fn suspended_sessions(&self) -> Vec<String> {
        let mut sessions: Vec<String> = self.suspended.lock().await.keys().cloned().collect();
        sessions.sort();
        sessions
    }

    fn provisioner(&self) -> Result<&Arc<dyn GuestProvisioner>, PullRpcError> {
        match (&self.readiness, self.options.provisioner.as_ref()) {
            (GuestReadiness::Ready, Some(provisioner)) => Ok(provisioner),
            (GuestReadiness::Unavailable(reason), _) => Err(guest_runtime_unavailable(format!(
                "this host runs every session in a guest, and its guest runtime is not usable: \
                 {reason}"
            ))),
            (GuestReadiness::Ready, None) => Err(guest_runtime_unavailable(
                "no guest provisioner".to_string(),
            )),
        }
    }

    /// Re-adopt the guests a previous daemon left that are still within their
    /// deadline and still serve their session; destroy every other one.
    async fn adopt_or_reap(self: &Arc<Self>) {
        let Some(provisioner) = self.options.provisioner.clone() else {
            return;
        };
        let now = chrono::Utc::now().timestamp();
        for handle in provisioner.list().await {
            if handle.suspended {
                if handle.deadline_unix > now {
                    info!(component = "guest-sessions", session_id = %handle.session_id, "re-adopted a session's suspended guest after a restart");
                    self.suspended.lock().await.insert(handle.session_id.clone(), handle);
                } else if let Err(error) = provisioner.teardown(&handle).await {
                    warn!(component = "guest-sessions", session_id = %handle.session_id, %error, "could not destroy a leftover suspended guest");
                }
                continue;
            }
            let transport = self.options.transports.transport_for(&handle);
            let serving = if handle.deadline_unix > now {
                matches!(
                    transport.call(&GuestRequest::Status, Duration::from_secs(30)).await,
                    Ok(GuestReply::Status(status))
                        if status.serving && status.session_id.as_deref() == Some(handle.session_id.as_str())
                )
            } else {
                false
            };
            if serving {
                info!(component = "guest-sessions", session_id = %handle.session_id, "re-adopted a session's guest after a restart");
                // Whether its run ended, the previous daemon knew: it is
                // never suspended for idleness (conservative), only ended.
                let entry = Arc::new(GuestEntry::new(handle, transport, false));
                // How old the guest's token is, the previous daemon knew: a
                // fresh one goes in now rather than an interval from now.
                self.start_refresher(&entry, true);
                self.guests.lock().await.insert(entry.handle.session_id.clone(), entry);
            } else {
                info!(component = "guest-sessions", session_id = %handle.session_id, "destroying a guest left by a previous daemon");
                transport.close().await;
                if let Err(error) = provisioner.teardown(&handle).await {
                    warn!(component = "guest-sessions", session_id = %handle.session_id, %error, "could not destroy a leftover guest");
                }
            }
        }
    }

    /// Destroy `session_id`'s guest (its session ended, or its deadline
    /// passed). Idempotent: a session with no guest is no error.
    pub async fn teardown_session(
        &self,
        session_id: &str,
        reason: &str,
    ) -> Result<(), PullRpcError> {
        // A launch of this session's guest still in progress finishes first,
        // so its guest is not left behind the teardown.
        let launch = self.launch_lock(session_id);
        let _launching = launch.lock().await;
        // Taken out of the map first, so no lock is held while it is destroyed.
        let live = self.guests.lock().await.remove(session_id);
        let Some(entry) = live else {
            let suspended = self.suspended.lock().await.remove(session_id);
            let Some(handle) = suspended else {
                return Ok(());
            };
            info!(
                component = "guest-sessions",
                session_id, reason, "tearing down the session's suspended guest"
            );
            if let Some(provisioner) = self.options.provisioner.as_ref() {
                if let Err(error) = provisioner.teardown(&handle).await {
                    self.suspended.lock().await.entry(session_id.to_string()).or_insert(handle);
                    return Err(PullRpcError::internal(format!(
                        "destroying the suspended guest: {error}"
                    )));
                }
            }
            return Ok(());
        };
        info!(
            component = "guest-sessions",
            session_id, reason, "tearing down the session's guest"
        );
        if let Some(task) = entry.refresher.lock().unwrap_or_else(|p| p.into_inner()).take() {
            task.abort();
        }
        let _ = entry.transport.call(&GuestRequest::Shutdown, Duration::from_secs(10)).await;
        entry.transport.close().await;
        if let Some(provisioner) = self.options.provisioner.as_ref() {
            if let Err(error) = provisioner.teardown(&entry.handle).await {
                // Keep the guest on the books: a redelivered `EndSession` or
                // the deadline sweep tries again. Dropping it here would leave
                // a VM nothing ever destroys before the daemon restarts.
                self.guests.lock().await.entry(session_id.to_string()).or_insert(entry);
                return Err(PullRpcError::internal(format!(
                    "destroying the guest: {error}"
                )));
            }
        }
        Ok(())
    }

    /// The lock that serializes the launch and the teardown of
    /// `session_id`'s guest. Two launches of one session must never both
    /// provision: they would share one VM directory, and the loser's cleanup
    /// would destroy the winner's guest. A lock is kept for the life of the
    /// router (a few bytes per session): dropping one while a caller still
    /// waits on it would let the next caller take a fresh one beside it.
    fn launch_lock(&self, session_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.launches
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .entry(session_id.to_string())
            .or_default()
            .clone()
    }

    /// Destroy every guest past its deadline (D5, the backstop of D8), live or
    /// suspended.
    pub async fn sweep_deadlines_once(&self) -> usize {
        let now = chrono::Utc::now().timestamp();
        let mut expired: Vec<String> = self
            .guests
            .lock()
            .await
            .values()
            .filter(|entry| entry.handle.deadline_unix <= now)
            .map(|entry| entry.handle.session_id.clone())
            .collect();
        expired.extend(
            self.suspended
                .lock()
                .await
                .values()
                .filter(|handle| handle.deadline_unix <= now)
                .map(|handle| handle.session_id.clone()),
        );
        for session_id in &expired {
            if let Err(error) = self.teardown_session(session_id, "its deadline passed").await {
                warn!(component = "guest-sessions", session_id = %session_id, error = %error.message, "could not destroy a guest past its deadline");
            }
        }
        expired.len()
    }

    /// Suspend every finished session's guest that has had no call for
    /// `suspend-idle-secs` (Batch K2c-2). Answers how many were suspended.
    pub async fn suspend_idle_once(&self) -> usize {
        let Some(idle) = self.options.config.suspend_idle else {
            return 0;
        };
        let idle = i64::try_from(idle.as_secs()).unwrap_or(i64::MAX);
        let now = chrono::Utc::now().timestamp();
        let candidates: Vec<String> = self
            .guests
            .lock()
            .await
            .values()
            .filter(|entry| {
                entry.finished.load(Ordering::Relaxed)
                    && now.saturating_sub(entry.last_activity.load(Ordering::Relaxed)) >= idle
            })
            .map(|entry| entry.handle.session_id.clone())
            .collect();
        let mut suspended = 0;
        for session_id in candidates {
            match self.suspend_guest(&session_id).await {
                Ok(true) => suspended += 1,
                Ok(false) => {}
                Err(error) => {
                    warn!(component = "guest-sessions", session_id = %session_id, %error, "could not suspend an idle finished guest; it stays live");
                }
            }
        }
        suspended
    }

    /// Suspend `session_id`'s guest to disk if it is live, its run has
    /// ended, and no call is using it. `Ok(false)` when it is not eligible
    /// (or its launch lock is busy); `Err` when the provisioner failed, in
    /// which case the guest stays live.
    pub async fn suspend_guest(&self, session_id: &str) -> Result<bool, String> {
        let Some(provisioner) = self.options.provisioner.clone() else {
            return Ok(false);
        };
        let launch = self.launch_lock(session_id);
        let Ok(_launching) = launch.try_lock() else {
            return Ok(false);
        };
        let entry = {
            let mut guests = self.guests.lock().await;
            let Some(entry) = guests.get(session_id) else {
                return Ok(false);
            };
            // Only the map holds a guest no call is using (a call holds its
            // own reference for as long as it runs).
            if !entry.finished.load(Ordering::Relaxed) || Arc::strong_count(entry) > 1 {
                return Ok(false);
            }
            let Some(entry) = guests.remove(session_id) else {
                return Ok(false);
            };
            // Seen as suspended from now on: a call that arrives meanwhile
            // waits on the launch lock, then resumes it.
            self.suspended.lock().await.insert(session_id.to_string(), entry.handle.clone());
            entry
        };
        if let Some(task) = entry.refresher.lock().unwrap_or_else(|p| p.into_inner()).take() {
            task.abort();
        }
        entry.transport.close().await;
        info!(
            component = "guest-sessions",
            session_id, "suspending a finished session's guest to disk"
        );
        match provisioner.suspend(&entry.handle).await {
            Ok(handle) => {
                self.suspended.lock().await.insert(session_id.to_string(), handle);
                Ok(true)
            }
            Err(error) => {
                self.suspended.lock().await.remove(session_id);
                self.start_refresher(&entry, true);
                self.guests.lock().await.insert(session_id.to_string(), entry);
                Err(error)
            }
        }
    }

    /// Make room for one more live guest beside `for_session`: when the host
    /// is at its maximum, suspend its least recently used finished guest.
    /// Answers whether there is room.
    async fn make_room(&self, for_session: &str) -> bool {
        loop {
            let (live, candidates) = {
                let guests = self.guests.lock().await;
                let mut candidates: Vec<(i64, String)> = guests
                    .values()
                    .filter(|entry| {
                        entry.handle.session_id != for_session
                            && entry.finished.load(Ordering::Relaxed)
                    })
                    .map(|entry| {
                        (
                            entry.last_activity.load(Ordering::Relaxed),
                            entry.handle.session_id.clone(),
                        )
                    })
                    .collect();
                candidates.sort();
                (guests.len(), candidates)
            };
            if live < self.options.config.max_guests {
                return true;
            }
            let mut freed = false;
            for (_, candidate) in candidates {
                match self.suspend_guest(&candidate).await {
                    Ok(true) => {
                        freed = true;
                        break;
                    }
                    Ok(false) => {}
                    Err(error) => {
                        warn!(component = "guest-sessions", session_id = %candidate, %error, "could not suspend a finished guest to make room");
                    }
                }
            }
            if !freed {
                return false;
            }
        }
    }

    /// Resume `session_id`'s suspended guest and put it back on the books.
    async fn resume_guest(&self, session_id: &str) -> Result<Arc<GuestEntry>, PullRpcError> {
        let provisioner = self.provisioner()?.clone();
        let launch = self.launch_lock(session_id);
        let _launching = launch.lock().await;
        if let Some(existing) = self.guests.lock().await.get(session_id).cloned() {
            return Ok(existing);
        }
        let Some(handle) = self.suspended.lock().await.get(session_id).cloned() else {
            return Err(not_found(session_id));
        };
        if !self.make_room(session_id).await {
            return Err(guest_runtime_unavailable(format!(
                "this host already runs its maximum of {} guests, none of them a finished \
                 session's, and cannot resume the guest of session '{session_id}'",
                self.options.config.max_guests
            )));
        }
        info!(
            component = "guest-sessions",
            session_id, "resuming a session's suspended guest"
        );
        let handle = provisioner.resume(&handle).await?;
        let transport = self.options.transports.transport_for(&handle);
        let entry = Arc::new(GuestEntry::new(handle, transport, true));
        // A guest resumed from its saved memory still runs its runner; one
        // that had to boot again (a provisioner that cannot keep memory) gets
        // a bundle without credentials (its run is over) and a new runner.
        let serving = matches!(
            entry.transport.call(&GuestRequest::Status, GUEST_CALL_TIMEOUT).await,
            Ok(GuestReply::Status(status))
                if status.serving && status.session_id.as_deref() == Some(session_id)
        );
        if !serving {
            if let Err(refused) = self.prime_resumed(&entry, session_id).await {
                // Back to suspended: its disk is all it has.
                entry.transport.close().await;
                match provisioner.suspend(&entry.handle).await {
                    Ok(handle) => {
                        self.suspended.lock().await.insert(session_id.to_string(), handle);
                    }
                    Err(error) => {
                        warn!(component = "guest-sessions", session_id, %error, "a resumed guest that could not be primed could not be suspended again");
                    }
                }
                return Err(refused);
            }
        }
        self.suspended.lock().await.remove(session_id);
        self.start_refresher(&entry, true);
        self.guests.lock().await.insert(session_id.to_string(), entry.clone());
        Ok(entry)
    }

    /// Push a fresh recording-upload token into `entry`'s guest every
    /// interval (D7): the guest holds no identity to ask with, and a token
    /// lives an hour. The first push is an interval after a launch (the
    /// bundle carried a fresh token), and immediately (`push_now`) for a guest
    /// re-adopted after a restart, whose token's age is unknown.
    fn start_refresher(&self, entry: &Arc<GuestEntry>, push_now: bool) {
        let Some(issuer) = self.options.recording_tokens.clone() else {
            return;
        };
        let interval = self.options.config.recording_refresh_interval;
        let weak_entry = Arc::downgrade(entry);
        let task = tokio::spawn(async move {
            let first = if push_now {
                tokio::time::Instant::now()
            } else {
                tokio::time::Instant::now() + interval
            };
            let mut ticker = tokio::time::interval_at(first, interval);
            loop {
                ticker.tick().await;
                let Some(entry) = weak_entry.upgrade() else {
                    return;
                };
                let session_id = entry.handle.session_id.clone();
                let pushed = match issuer.issue(&session_id).await {
                    Ok(token) => match entry
                        .transport
                        .call(
                            &GuestRequest::RefreshRecordingToken(token),
                            GUEST_CALL_TIMEOUT,
                        )
                        .await
                    {
                        Ok(GuestReply::Ack) => true,
                        other => {
                            warn!(component = "guest-sessions", session_id = %session_id, outcome = ?other, "the guest did not take a refreshed recording token");
                            false
                        }
                    },
                    Err(error) => {
                        warn!(component = "guest-sessions", session_id = %session_id, %error, "the hub issued no refreshed recording token for the guest");
                        false
                    }
                };
                // A failed push is retried soon, not an interval later: by
                // then the guest's token (an hour's) would have expired.
                if !pushed {
                    ticker.reset_after(REFRESH_RETRY.min(interval));
                }
            }
        });
        *entry.refresher.lock().unwrap_or_else(|p| p.into_inner()) = Some(task);
    }

    /// The session's live guest, resuming it when it is suspended.
    async fn entry(&self, session_id: &str) -> Result<Arc<GuestEntry>, PullRpcError> {
        self.provisioner()?;
        if let Some(entry) = self.guests.lock().await.get(session_id).cloned() {
            entry.touch();
            return Ok(entry);
        }
        if self.suspended.lock().await.contains_key(session_id) {
            return self.resume_guest(session_id).await;
        }
        Err(not_found(session_id))
    }

    /// Forward one session-scoped request to its session's guest.
    async fn forward(
        &self,
        session_id: &str,
        request: PullRpcRequest,
    ) -> Result<PullRpcResponse, PullRpcError> {
        let entry = self.entry(session_id).await?;
        let outcome = call_rpc(&entry, request, GUEST_CALL_TIMEOUT).await;
        entry.touch();
        outcome
    }

    /// Create, check and prime `session_id`'s guest.
    async fn launch_guest(
        &self,
        session_id: &str,
        request: &ExecuteAgentRequest<'_>,
    ) -> Result<Arc<GuestEntry>, PullRpcError> {
        let provisioner = self.provisioner()?.clone();
        if self.suspended.lock().await.contains_key(session_id) {
            return self.resume_guest(session_id).await;
        }
        let launch = self.launch_lock(session_id);
        let _launching = launch.lock().await;
        if let Some(existing) = self.guests.lock().await.get(session_id).cloned() {
            return Ok(existing);
        }
        // A host at its maximum first suspends its least recently used
        // finished guest; with none, the launch is refused.
        if !self.make_room(session_id).await {
            return Err(guest_runtime_unavailable(format!(
                "this host already runs its maximum of {} guests, none of them a finished \
                 session's that could be suspended",
                self.options.config.max_guests
            )));
        }
        let starting_point =
            self.options.starting_points.starting_point(session_id, request.cwd)?;
        let deadline_unix = guest_deadline(
            request.session_deadline_unix,
            chrono::Utc::now().timestamp(),
            self.options.config.max_session_lifetime,
        )?;
        let handle = provisioner
            .provision(&GuestSpec {
                session_id: session_id.to_string(),
                starting_point,
                deadline_unix,
            })
            .await?;
        let transport = self.options.transports.transport_for(&handle);
        let entry = Arc::new(GuestEntry::new(handle, transport, false));
        match self.prime(&entry, session_id, request).await {
            Ok(()) => {}
            Err(refused) => {
                entry.transport.close().await;
                let _ = provisioner.teardown(&entry.handle).await;
                return Err(refused);
            }
        }
        self.start_refresher(&entry, false);
        self.guests.lock().await.insert(session_id.to_string(), entry.clone());
        Ok(entry)
    }

    /// The protocol-version handshake: the first exchange with a new (or
    /// re-booted) guest, before any credential goes in.
    async fn handshake(&self, entry: &GuestEntry) -> Result<(), PullRpcError> {
        match entry
            .transport
            .call(
                &GuestRequest::Hello {
                    protocol: GUEST_PROTOCOL_VERSION,
                },
                GUEST_CALL_TIMEOUT,
            )
            .await
            .map_err(transport::GuestTransportError::into_pull_rpc_error)?
        {
            GuestReply::Hello { protocol, .. } => check_protocol(protocol),
            GuestReply::Refused(refused) => Err(refused),
            other => Err(PullRpcError::internal(format!(
                "the guest answered the handshake with {other:?}"
            ))),
        }
    }

    /// The handshake, the bundle and the runner.
    async fn prime(
        &self,
        entry: &GuestEntry,
        session_id: &str,
        request: &ExecuteAgentRequest<'_>,
    ) -> Result<(), PullRpcError> {
        self.handshake(entry).await?;
        let mut bundle = self.bundle(entry, session_id).await;
        bundle.credential_env = request.credential_env.to_vec();
        bundle.credential_files = request.credential_files.to_vec();
        self.install_and_start(entry, &bundle).await
    }

    /// Prime a resumed guest whose runner does not serve (it booted again):
    /// the handshake, a bundle without credentials (its run is over: only
    /// its post-run surfaces are served), and a new runner.
    async fn prime_resumed(
        &self,
        entry: &GuestEntry,
        session_id: &str,
    ) -> Result<(), PullRpcError> {
        self.handshake(entry).await?;
        let bundle = self.bundle(entry, session_id).await;
        self.install_and_start(entry, &bundle).await
    }

    /// The session's bundle with no credentials: the deadline, the hub's URL,
    /// a fresh recording-upload token, and the Extras bundle.
    async fn bundle(&self, entry: &GuestEntry, session_id: &str) -> SessionBundle {
        let recording_token = match self.options.recording_tokens.as_ref() {
            Some(issuer) => match issuer.issue(session_id).await {
                Ok(token) => Some(token),
                Err(error) => {
                    warn!(component = "guest-sessions", session_id, %error, "the hub issued no recording-upload token for the guest; its recording may stay in the guest");
                    None
                }
            },
            None => None,
        };
        SessionBundle {
            protocol: GUEST_PROTOCOL_VERSION,
            session_id: session_id.to_string(),
            deadline_unix: entry.handle.deadline_unix,
            server_url: self.options.server_url.clone(),
            recording_token,
            credential_env: Vec::new(),
            credential_files: Vec::new(),
            extras_bundle_base64: self.options.extras_bundle_base64.clone(),
        }
    }

    /// Install `bundle` and start the runner.
    async fn install_and_start(
        &self,
        entry: &GuestEntry,
        bundle: &SessionBundle,
    ) -> Result<(), PullRpcError> {
        expect_ack(
            entry
                .transport
                .install_bundle(bundle)
                .await
                .map_err(transport::GuestTransportError::into_pull_rpc_error)?,
            "installing the session bundle",
        )?;
        expect_ack(
            entry
                .transport
                .start_runner()
                .await
                .map_err(transport::GuestTransportError::into_pull_rpc_error)?,
            "starting the guest's runner",
        )
    }
}

/// When a session's guest is torn down at the latest (D5, the backstop of D8),
/// in Unix seconds: the session's deadline as the server sent it
/// (`ExecuteAgent.session_deadline_unix`), never later than `now` plus the
/// host's own `max_lifetime` (`[enrollment.guest] max-session-lifetime-secs`);
/// with no deadline from the server, `now` plus `max_lifetime`. A session
/// whose deadline has already passed is refused: its guest would be torn
/// down as soon as it booted.
pub fn guest_deadline(
    server_deadline: Option<i64>,
    now: i64,
    max_lifetime: Duration,
) -> Result<i64, PullRpcError> {
    let lifetime = i64::try_from(max_lifetime.as_secs()).unwrap_or(i64::MAX);
    let ceiling = now.saturating_add(lifetime);
    match server_deadline {
        None => Ok(ceiling),
        Some(deadline) if deadline <= now => Err(PullRpcError::bad_request(format!(
            "the session's deadline ({deadline}) has already passed; no guest is started for it"
        ))),
        Some(deadline) => Ok(deadline.min(ceiling)),
    }
}

fn expect_ack(reply: GuestReply, what: &str) -> Result<(), PullRpcError> {
    match reply {
        GuestReply::Ack => Ok(()),
        GuestReply::Refused(refused) => Err(refused),
        other => Err(PullRpcError::internal(format!(
            "{what}: unexpected reply {other:?}"
        ))),
    }
}

async fn call_rpc(
    entry: &GuestEntry,
    request: PullRpcRequest,
    timeout: Duration,
) -> Result<PullRpcResponse, PullRpcError> {
    match entry
        .transport
        .call(&GuestRequest::Rpc(Box::new(request)), timeout)
        .await
        .map_err(transport::GuestTransportError::into_pull_rpc_error)?
    {
        GuestReply::Rpc(PullRpcResponse::Error(error)) | GuestReply::Refused(error) => Err(error),
        GuestReply::Rpc(response) => Ok(response),
        other => Err(PullRpcError::internal(format!(
            "the guest answered a pull-RPC with {other:?}"
        ))),
    }
}

async fn sweep_deadlines(router: Weak<GuestSessionServices>, interval: Duration) {
    let mut ticker = tokio::time::interval(interval);
    ticker.tick().await;
    loop {
        ticker.tick().await;
        let Some(router) = router.upgrade() else {
            return;
        };
        router.sweep_deadlines_once().await;
        router.suspend_idle_once().await;
    }
}

/// The response variant a forwarded request must come back as.
macro_rules! expect_response {
    ($response:expr, $variant:ident) => {
        match $response? {
            PullRpcResponse::$variant(payload) => Ok(payload),
            other => Err(PullRpcError::internal(format!(
                "the guest answered with {:?} where {} was expected",
                std::mem::discriminant(&other),
                stringify!($variant)
            ))),
        }
    };
}

/// The refusal for a session with no guest here.
fn not_found(session_id: &str) -> PullRpcError {
    guest_session_not_found(format!(
        "session '{session_id}' has no guest on this host (never launched here, ended, or past \
         its deadline); nothing is served on the host in its place"
    ))
}

fn unsupported(verb: &str) -> PullRpcError {
    guest_session_unsupported(format!(
        "{verb} is not served on a guest-mode host yet (Batch K2c-4)"
    ))
}

#[async_trait]
impl LocalServices for GuestSessionServices {
    async fn get_session_diff(&self, session_id: &str) -> Result<SessionDiffPayload, PullRpcError> {
        expect_response!(
            self.forward(
                session_id,
                PullRpcRequest::GetSessionDiff {
                    session_id: session_id.to_string()
                }
            )
            .await,
            SessionDiff
        )
    }

    async fn get_session_diff_path(
        &self,
        session_id: &str,
        path: &str,
    ) -> Result<SessionDiffPathPayload, PullRpcError> {
        expect_response!(
            self.forward(
                session_id,
                PullRpcRequest::GetSessionDiffPath {
                    session_id: session_id.to_string(),
                    path: path.to_string(),
                }
            )
            .await,
            SessionDiffPath
        )
    }

    async fn read_session_file(
        &self,
        session_id: &str,
        path: &str,
    ) -> Result<SessionFilePayload, PullRpcError> {
        expect_response!(
            self.forward(
                session_id,
                PullRpcRequest::ReadSessionFile {
                    session_id: session_id.to_string(),
                    path: path.to_string(),
                }
            )
            .await,
            SessionFile
        )
    }

    async fn list_branches(
        &self,
        _workspace_path: Option<&str>,
    ) -> Result<BranchesPayload, PullRpcError> {
        Err(unsupported("list_branches"))
    }

    async fn branch_status(&self, _branch_id: &str) -> Result<BranchStatusPayload, PullRpcError> {
        Err(unsupported("branch_status"))
    }

    async fn branch_diff(
        &self,
        _branch_id: &str,
        _against: Option<&str>,
    ) -> Result<BranchDiffPayload, PullRpcError> {
        Err(unsupported("branch_diff"))
    }

    async fn read_branch_file(
        &self,
        _branch_id: &str,
        _path: &str,
    ) -> Result<BranchFilePayload, PullRpcError> {
        Err(unsupported("read_branch_file"))
    }

    async fn write_branch_file(
        &self,
        _branch_id: &str,
        _path: &str,
        _bytes: Vec<u8>,
    ) -> Result<BranchFileWrittenPayload, PullRpcError> {
        Err(unsupported("write_branch_file"))
    }

    async fn get_session_logs(
        &self,
        session_id: &str,
        since: Option<u64>,
        until: Option<u64>,
        limit: Option<u32>,
    ) -> Result<SessionLogsPayload, PullRpcError> {
        expect_response!(
            self.forward(
                session_id,
                PullRpcRequest::GetSessionLogs {
                    session_id: session_id.to_string(),
                    since,
                    until,
                    limit,
                }
            )
            .await,
            SessionLogs
        )
    }

    async fn get_recording_moments(
        &self,
        session_id: &str,
    ) -> Result<ah_executor_control_proto::RecordingRpcPayload, PullRpcError> {
        expect_response!(
            self.forward(
                session_id,
                PullRpcRequest::GetRecordingMoments {
                    session_id: session_id.to_string()
                }
            )
            .await,
            RecordingMoments
        )
    }

    async fn recording_seek(
        &self,
        session_id: &str,
        request_json: &str,
    ) -> Result<ah_executor_control_proto::RecordingRpcPayload, PullRpcError> {
        expect_response!(
            self.forward(
                session_id,
                PullRpcRequest::RecordingSeek {
                    session_id: session_id.to_string(),
                    request_json: request_json.to_string(),
                }
            )
            .await,
            RecordingSeek
        )
    }

    async fn get_recording_history(
        &self,
        session_id: &str,
        query_json: &str,
    ) -> Result<ah_executor_control_proto::RecordingRpcPayload, PullRpcError> {
        expect_response!(
            self.forward(
                session_id,
                PullRpcRequest::GetRecordingHistory {
                    session_id: session_id.to_string(),
                    query_json: query_json.to_string(),
                }
            )
            .await,
            RecordingHistory
        )
    }

    async fn on_heartbeat(&self, executor_id: &str) {
        self.options.host.on_heartbeat(executor_id).await;
    }

    async fn on_goodbye(&self, executor_id: &str, reason: &str) {
        self.options.host.on_goodbye(executor_id, reason).await;
    }

    async fn execute_agent(
        &self,
        request: ExecuteAgentRequest<'_>,
    ) -> Result<AgentExitPayload, PullRpcError> {
        let session_id = request
            .session_id
            .ok_or_else(|| PullRpcError::bad_request("a guest session needs its session id"))?
            .to_string();
        let entry = self.launch_guest(&session_id, &request).await?;
        entry.touch();
        // The credentials are in the bundle; the request carries none.
        let forwarded = PullRpcRequest::ExecuteAgent {
            session_id: Some(session_id.clone()),
            agent: request.agent.to_string(),
            prompt: request.prompt.map(str::to_string),
            cwd: request.cwd.map(str::to_string),
            model: request.model.map(str::to_string),
            acp_agent_cmd: request.acp_agent_cmd.map(str::to_string),
            non_interactive: request.non_interactive,
            fs_snapshots: request.fs_snapshots.map(str::to_string),
            credential_files: Vec::new(),
            credential_env: Vec::new(),
            credential_reference: None,
            credential_projection: None,
            output_files: request.output_files.to_vec(),
            prompt_snapshot: request.prompt_snapshot.map(str::to_string),
            // The guest's own deadline, which is the session's (or the
            // host's fallback, never later than its configured maximum).
            session_deadline_unix: Some(entry.handle.deadline_unix),
        };
        let remaining = |entry: &GuestEntry| {
            let left = entry.handle.deadline_unix.saturating_sub(chrono::Utc::now().timestamp());
            Duration::from_secs(u64::try_from(left).unwrap_or(0).max(1))
        };
        let mut outcome = entry
            .transport
            .call(&GuestRequest::Rpc(Box::new(forwarded)), remaining(&entry))
            .await;
        // The SSH session may drop while the agent keeps running in the guest:
        // rejoin the run (the runner retains its result), never re-send it.
        let mut attempt = 0u32;
        while let Err(transport::GuestTransportError::Unreachable(reason)) = &outcome {
            attempt += 1;
            if attempt > 10 || !self.guests.lock().await.contains_key(&session_id) {
                return Err(PullRpcError::internal(format!(
                    "lost the session's guest during its run: {reason}"
                )));
            }
            warn!(component = "guest-sessions", session_id = %session_id, %reason, attempt, "rejoining a guest run after its SSH session dropped");
            tokio::time::sleep(Duration::from_secs(u64::from(attempt.min(6)) * 5)).await;
            outcome = entry
                .transport
                .call(
                    &GuestRequest::Rpc(Box::new(PullRpcRequest::AwaitAgentResult {
                        session_id: session_id.clone(),
                    })),
                    remaining(&entry),
                )
                .await;
        }
        entry.touch();
        // The guest answered: the run is over (it exited, or was refused), so
        // the guest may now be suspended once idle. An unanswered run is not.
        if outcome.is_ok() {
            entry.finished.store(true, Ordering::Relaxed);
        }
        match outcome.map_err(transport::GuestTransportError::into_pull_rpc_error)? {
            GuestReply::Rpc(PullRpcResponse::AgentExited(exit)) => Ok(exit),
            GuestReply::Rpc(PullRpcResponse::Error(error)) | GuestReply::Refused(error) => {
                Err(error)
            }
            other => Err(PullRpcError::internal(format!(
                "the guest answered execute_agent with {other:?}"
            ))),
        }
    }

    async fn await_agent_result(&self, session_id: &str) -> Result<AgentExitPayload, PullRpcError> {
        expect_response!(
            self.forward(
                session_id,
                PullRpcRequest::AwaitAgentResult {
                    session_id: session_id.to_string()
                }
            )
            .await,
            AgentExited
        )
    }

    async fn workspace(
        &self,
        session_id: &str,
        root: &str,
        op: ah_executor_control_proto::WorkspaceOp,
    ) -> Result<ah_executor_control_proto::WorkspaceResult, PullRpcError> {
        match self
            .forward(
                session_id,
                PullRpcRequest::Workspace {
                    session_id: session_id.to_string(),
                    root: root.to_string(),
                    op,
                },
            )
            .await?
        {
            PullRpcResponse::Workspace { result } => Ok(result),
            other => Err(PullRpcError::internal(format!(
                "the guest answered a workspace operation with {:?}",
                std::mem::discriminant(&other)
            ))),
        }
    }

    async fn execute_operation(
        &self,
        _request: ah_executor_control_proto::OperationExecutionRequest,
    ) -> Result<ah_executor_control_proto::OperationExitPayload, PullRpcError> {
        Err(unsupported("execute_operation"))
    }

    async fn cancel_operation(&self, _session_id: &str) -> Result<(), PullRpcError> {
        Err(unsupported("cancel_operation"))
    }

    async fn resume_agent(
        &self,
        _request: ah_executor_control_proto::ResumeAgentRequest,
    ) -> Result<ah_executor_control_proto::ResumeAgentPayload, PullRpcError> {
        Err(unsupported("resume_agent"))
    }

    /// The session ended on the server (D8): destroy its guest.
    async fn end_session(&self, session_id: &str) -> Result<(), PullRpcError> {
        self.teardown_session(session_id, "the server ended the session").await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_domain_types::executor_features::{
        FeatureDescriptor, FeatureHealth, FeatureName, FeatureScope,
    };
    use config::SessionRuntime;

    fn feature(name: &str, attributes: &[(&str, &str)]) -> FeatureDescriptor {
        FeatureDescriptor {
            name: FeatureName::new(name).expect("a feature name"),
            version: "1.0.0".to_string(),
            attributes: attributes
                .iter()
                .map(|(key, value)| ((*key).to_string(), serde_json::json!(value)))
                .collect(),
            scope: FeatureScope::SystemWide,
            health: FeatureHealth::Available,
        }
    }

    fn names(features: &[FeatureDescriptor]) -> Vec<&str> {
        let mut names: Vec<&str> = features.iter().map(|f| f.name.as_str()).collect();
        names.sort_unstable();
        names
    }

    /// What a manifest-merged inventory looks like before the runtime is
    /// applied, including a manifest that claims a guest shape.
    fn merged() -> Vec<FeatureDescriptor> {
        vec![
            feature(ah_executor_control_proto::OPERATION_PROGRAM_FEATURE, &[]),
            feature(ah_executor_control_proto::SESSION_RESUME_FEATURE, &[]),
            feature(ah_executor_control_proto::PROMPT_SNAPSHOT_FEATURE, &[]),
            feature("session.shape", &[("shape", "guest")]),
        ]
    }

    fn shape(features: &[FeatureDescriptor]) -> FeatureDescriptor {
        let shapes: Vec<&FeatureDescriptor> =
            features.iter().filter(|f| f.name.as_str() == "session.shape").collect();
        assert_eq!(shapes.len(), 1, "exactly one session.shape");
        shapes[0].clone()
    }

    /// Batch K2c-2 (D5): a guest lives until the session's deadline as the
    /// server sent it, capped by the host's own maximum lifetime; the
    /// host-computed deadline is only the fallback when the server sent none,
    /// and a session already past its deadline gets no guest.
    #[test]
    fn the_guest_deadline_is_the_servers_capped_by_the_hosts_maximum() {
        let day = Duration::from_secs(24 * 60 * 60);
        let now = 1_000_000;
        assert_eq!(
            guest_deadline(Some(now + 600), now, day).unwrap(),
            now + 600
        );
        assert_eq!(
            guest_deadline(Some(now + 10 * 86_400), now, day).unwrap(),
            now + 86_400,
            "never later than the host's maximum"
        );
        assert_eq!(guest_deadline(None, now, day).unwrap(), now + 86_400);
        assert_eq!(
            guest_deadline(Some(now), now, day).unwrap_err().code,
            "bad_request"
        );
        assert!(guest_deadline(Some(now - 1), now, day).is_err());
    }

    /// Batch K2c-1: a host-mode `Hello` keeps everything it advertised and
    /// gains only `sessions.end`; a guest-mode one (configured or
    /// misconfigured) withdraws what it cannot serve yet. Both report `bare`
    /// whatever a manifest claims, and both advertise `sessions.end`, so a
    /// guest-mode host is always told when its sessions end.
    #[test]
    fn the_session_runtime_shapes_the_hello() {
        let bare = advertised_session_shape(&SessionRuntime::Host, None).to_feature();

        let mut host = merged();
        apply_session_runtime_to_hello(&mut host, &SessionRuntime::Host, None);
        assert_eq!(
            names(&host),
            vec![
                ah_executor_control_proto::OPERATION_PROGRAM_FEATURE,
                ah_executor_control_proto::PROMPT_SNAPSHOT_FEATURE,
                "session.shape",
                ah_executor_control_proto::SESSION_RESUME_FEATURE,
                ah_executor_control_proto::SESSION_END_FEATURE,
            ]
            .into_iter()
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>()
        );
        assert_eq!(shape(&host), bare);

        for runtime in [
            SessionRuntime::Guest,
            SessionRuntime::Misconfigured("enrollment.session-runtime is \"gues\"".to_string()),
        ] {
            let mut guest = merged();
            apply_session_runtime_to_hello(&mut guest, &runtime, None);
            let mut expected = vec![
                ah_executor_control_proto::PROMPT_SNAPSHOT_FEATURE,
                "session.shape",
                ah_executor_control_proto::SESSION_END_FEATURE,
            ];
            expected.sort_unstable();
            assert_eq!(names(&guest), expected, "{runtime:?}");
            assert_eq!(shape(&guest), bare, "{runtime:?}: reports bare");
        }
    }

    /// Batch K2c-2: a host reports `session.shape = guest` only when it is
    /// configured for guest sessions **and** its guest runtime is ready (its
    /// provisioner's probe passed). A host-mode host, a misconfigured one, and
    /// a guest-mode host whose runtime is unavailable or unprobed all report
    /// `bare`, whatever the manifest claims; the readiness of a host-mode
    /// host's (unused) runtime changes nothing.
    #[test]
    fn hello_reports_guest_only_when_the_guest_runtime_is_ready() {
        use ah_domain_types::executor_features::session_shape::SessionShape;
        let ready = GuestReadiness::Ready;
        let unavailable = GuestReadiness::Unavailable("no /dev/kvm".to_string());
        let misconfigured = SessionRuntime::Misconfigured("gues".to_string());
        let cases: [(&SessionRuntime, Option<&GuestReadiness>, SessionShape); 7] = [
            (&SessionRuntime::Guest, Some(&ready), SessionShape::Guest),
            (
                &SessionRuntime::Guest,
                Some(&unavailable),
                SessionShape::Bare,
            ),
            (&SessionRuntime::Guest, None, SessionShape::Bare),
            (&SessionRuntime::Host, Some(&ready), SessionShape::Bare),
            (&SessionRuntime::Host, None, SessionShape::Bare),
            (&misconfigured, Some(&ready), SessionShape::Bare),
            (&misconfigured, Some(&unavailable), SessionShape::Bare),
        ];
        for (runtime, readiness, expected) in cases {
            let mut features = merged();
            apply_session_runtime_to_hello(&mut features, runtime, readiness);
            assert_eq!(
                shape(&features),
                expected.to_feature(),
                "{runtime:?} with {readiness:?}"
            );
        }
    }
}
