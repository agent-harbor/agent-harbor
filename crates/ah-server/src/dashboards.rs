// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The daemon's registries of TUI dashboards and session viewers, and the
//! primary dashboard (M11, AUL-AREQ2; M9e; `specs/Handling-AH-URL-Scheme.md`
//! § "The primary dashboard" and § "Intent delivery to session viewers").
//!
//! [`ah_desktop_focus::dashboard_registry`] and
//! [`ah_desktop_focus::viewer_registry`] are the pure state machines. This
//! module gives them what the daemon alone knows:
//!
//! - **who is asking**, from the control connection's kernel peer credentials:
//!   attested, outside every sandbox, signed like the daemon, of the daemon's
//!   uid ([`caller_of`]);
//! - **which process registers**: the peer's own pid, never a value from the
//!   client, with its start time read from the process table, so a recycled
//!   pid is a different registration ([`OsProcessTable`]);
//! - **the clock**: milliseconds since the service started, monotonic;
//! - **the registration's id**, chosen here, so no client can take over another
//!   registration by naming its id.
//!
//! A registration belongs to the connection that made it
//! ([`ConnectionDashboards`]): only that connection renews it, and closing the
//! connection removes it at once, so a process that exits is replaced without
//! waiting for its lease to run out. The registries live in memory only; after
//! a daemon restart the processes register again.
//!
//! Lock order when more than one is held: `registry`, then `viewers`, then
//! `outboxes`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use ah_core::dashboard_wire::{
    CODE_BAD_INTENT, CODE_BAD_REQUEST, CODE_BAD_TARGET, CODE_BUSY, CODE_NOT_AUTHORIZED,
    CODE_NOT_LIVE, CODE_NOT_REGISTERED, CODE_PROCESS_UNKNOWN, Claimed, ClaimedUi, DashboardOp,
    DashboardSessionKind, DeliverOutcome, OpenOutcome, OpenTarget, PrimaryDashboard, Registered,
    SandboxClaim, SandboxIdentity, ViewerIntent, valid_id,
};
use ah_desktop_focus::dashboard_registry::{
    Caller, DashboardRegistry, ProcessTable, Refusal, Registration, SessionKind, admit_user,
};
use ah_desktop_focus::viewer_registry::{ViewerRegistration, ViewerRegistry};

/// A refusal of a `Dashboard` request: a stable code from
/// [`ah_core::dashboard_wire`] and a message for a person.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DashboardRefusal {
    pub code: &'static str,
    pub message: String,
}

impl DashboardRefusal {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    /// A request whose operation does not decode.
    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::new(CODE_BAD_REQUEST, message)
    }
}

impl From<Refusal> for DashboardRefusal {
    fn from(refusal: Refusal) -> Self {
        match refusal {
            Refusal::Unattested => Self::new(
                CODE_NOT_AUTHORIZED,
                "the connection is not attested as an Agent Harbor client",
            ),
            Refusal::Sandboxed => Self::new(
                CODE_NOT_AUTHORIZED,
                "a sandboxed process cannot register or claim a dashboard or a viewer",
            ),
            Refusal::OtherUser => Self::new(
                CODE_NOT_AUTHORIZED,
                "the registries serve only the daemon's own user",
            ),
            Refusal::NotRegistered => Self::new(
                CODE_NOT_REGISTERED,
                "no registration with that id is held by this connection",
            ),
            Refusal::NotLive => Self::new(CODE_NOT_LIVE, "that registration is no longer live"),
            // `Claim` replaces any earlier claim and the daemon never asks to
            // release one (a claim ends with its dashboard), so this refusal is
            // not reachable through the wire. Mapped for completeness.
            Refusal::NotClaimant => Self::new(
                CODE_NOT_AUTHORIZED,
                "another dashboard holds the primary claim",
            ),
        }
    }
}

/// The operating system's process table: the start time of a pid, in a unit
/// of the platform's own, or `None` when there is no such process.
///
/// Linux: the `starttime` field of `/proc/<pid>/stat` (clock ticks since
/// boot; `proc(5)`). macOS: `pbi_start_tvsec`/`pbi_start_tvusec` of
/// `PROC_PIDTBSDINFO`, as microseconds since the epoch. Either changes when the
/// kernel gives the pid to a new process, which is all the registries need.
/// Windows: the process's creation time from `GetProcessTimes`, in 100 ns
/// units since 1601 (a `FILETIME`), read through a handle opened for limited
/// query, which a same-user process grants at any integrity level
/// (<https://learn.microsoft.com/windows/win32/api/processthreadsapi/nf-processthreadsapi-getprocesstimes>;
/// SBP-AREQ7, milestone M9k). Elsewhere every pid is unknown, and
/// registration is refused with [`CODE_PROCESS_UNKNOWN`] rather than admitting
/// a process whose liveness could not be checked.
#[derive(Debug, Default, Clone, Copy)]
pub struct OsProcessTable;

impl ProcessTable for OsProcessTable {
    #[cfg(target_os = "linux")]
    fn start_time(&self, pid: u32) -> Option<u64> {
        ah_proc_inspect::linux::procfs::stat::read_stat(pid)
            .ok()
            .map(|stat| stat.starttime)
    }

    #[cfg(target_os = "macos")]
    fn start_time(&self, pid: u32) -> Option<u64> {
        let started = ah_proc_inspect::macos::libproc::start_time_of(pid).ok()?;
        let since_epoch = started.duration_since(std::time::UNIX_EPOCH).ok()?;
        u64::try_from(since_epoch.as_micros()).ok()
    }

    #[cfg(target_os = "macos")]
    fn parent(&self, pid: u32) -> Option<u32> {
        ah_proc_inspect::macos::libproc::task_snapshot(pid)
            .ok()
            .map(|snapshot| snapshot.ppid)
            .filter(|ppid| *ppid > 0)
    }

    #[cfg(windows)]
    fn start_time(&self, pid: u32) -> Option<u64> {
        windows_start_time(pid)
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    fn start_time(&self, _pid: u32) -> Option<u64> {
        None
    }
}

/// The creation time of process `pid` (see [`OsProcessTable`]), or `None`
/// when it cannot be opened or has exited: a process that has exited keeps
/// its creation time while a handle to it is open, so an exit time after the
/// creation time means the pid no longer names a live process.
#[cfg(windows)]
fn windows_start_time(pid: u32) -> Option<u64> {
    use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle};
    use windows_sys::Win32::Foundation::{FALSE, FILETIME};
    use windows_sys::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    // SAFETY: plain call; a null return is checked.
    let raw = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, FALSE, pid) };
    if raw.is_null() {
        return None;
    }
    // SAFETY: a process handle this function just opened and owns.
    let process = unsafe { OwnedHandle::from_raw_handle(raw) };
    let zero = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
    // SAFETY: an open handle and four valid out pointers.
    let ok = unsafe {
        GetProcessTimes(
            process.as_raw_handle(),
            &mut created,
            &mut exited,
            &mut kernel,
            &mut user,
        )
    };
    if ok == FALSE {
        return None;
    }
    let as_u64 =
        |time: FILETIME| (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime);
    let created = as_u64(created);
    // A live process reports no exit time (zero).
    (created != 0 && as_u64(exited) == 0).then_some(created)
}

/// What the registries need to know about the peer of a control connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerIdentity {
    /// The registries' admission facts.
    pub caller: Caller,
    /// The peer's pid, when the kernel reports one.
    pub pid: Option<u32>,
}

/// The registries' view of a control connection's peer.
///
/// `attested` is whether the connection loop read the peer's kernel
/// credentials at all ([`crate::rpc::server::ControlPeer`]). The peer is
/// admitted as attested only when, in addition, its code signature matches the
/// daemon's (or the platform has none to check), and as unsandboxed only when
/// the kernel attests it runs outside every sandbox: an `Unknown` answer is
/// refused, failing closed as the UI-credential mint does.
pub fn caller_of(peer: &ah_ipc::PeerProcess, attested: bool) -> PeerIdentity {
    let signed_like_us = matches!(
        peer.code_signature_attestation(),
        ah_ipc::CodeSignatureAttestation::SameSigner
            | ah_ipc::CodeSignatureAttestation::NotApplicable
    );
    let unsandboxed = matches!(
        peer.sandbox_attestation(),
        ah_ipc::SandboxAttestation::Unsandboxed
    );
    PeerIdentity {
        caller: Caller {
            // A peer whose uid the kernel did not report cannot be the
            // daemon's user; `u32::MAX` is never a real uid here.
            uid: peer.uid().unwrap_or(u32::MAX),
            attested: attested && signed_like_us,
            sandboxed: !unsandboxed,
        },
        pid: peer.pid().and_then(|pid| u32::try_from(pid).ok()),
    }
}

/// The per-user registries the daemon holds, shared by every control
/// connection.
pub struct DashboardService {
    owner_uid: u32,
    registry: Mutex<DashboardRegistry>,
    /// The session viewers. See the lock order in the module docs.
    viewers: Mutex<ViewerRegistry>,
    /// The sandboxes their launchers claimed (SBP-AREQ7), by claim id. Locked
    /// on its own, never while another lock of this service is held.
    claims: Mutex<HashMap<String, SandboxClaim>>,
    /// Where each registration's payloads go: the outbox of the connection
    /// that registered it ([`ConnectionDashboards`]). Locked last.
    outboxes: Mutex<HashMap<String, Outbox>>,
    procs: Box<dyn ProcessTable + Send + Sync>,
    epoch: Instant,
}

/// How many payloads may wait for a registration to read them. A link handler
/// sends one per click, behind the browser's prompt and the focus throttle;
/// a registration sixteen behind is not reading, and is refused [`CODE_BUSY`]
/// (a session viewer is skipped instead, for the next one to take the intent).
const OUTBOX_DEPTH: usize = 16;

/// The sending side of a connection's outbox: `(registration id, JSON
/// payload)`. The payload is what the daemon has already validated and
/// encoded for the registration's kind.
pub type Outbox = tokio::sync::mpsc::Sender<(String, Vec<u8>)>;

/// The receiving side, which the connection loop forwards onto its socket as
/// `DashboardPush` frames.
pub type OutboxReceiver = tokio::sync::mpsc::Receiver<(String, Vec<u8>)>;

impl std::fmt::Debug for DashboardService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DashboardService").finish_non_exhaustive()
    }
}

impl DashboardService {
    /// The registries of this daemon: its own uid, the real process table.
    pub fn for_this_daemon() -> Arc<Self> {
        Arc::new(Self::with_process_table(
            ah_ipc::PeerProcess::effective_uid(),
            Box::new(OsProcessTable),
        ))
    }

    /// Registries for `owner_uid` reading `procs`. The daemon uses
    /// [`Self::for_this_daemon`]; tests supply the process table.
    pub fn with_process_table(owner_uid: u32, procs: Box<dyn ProcessTable + Send + Sync>) -> Self {
        Self {
            owner_uid,
            registry: Mutex::new(DashboardRegistry::new(owner_uid)),
            viewers: Mutex::new(ViewerRegistry::new(owner_uid)),
            claims: Mutex::new(HashMap::new()),
            outboxes: Mutex::new(HashMap::new()),
            procs,
            epoch: Instant::now(),
        }
    }

    fn now_ms(&self) -> u64 {
        u64::try_from(self.epoch.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    fn registry(&self) -> std::sync::MutexGuard<'_, DashboardRegistry> {
        // A panic while the lock was held leaves a registry that is still a
        // valid table of leases; keep serving it rather than poisoning every
        // later request.
        self.registry.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn viewers(&self) -> std::sync::MutexGuard<'_, ViewerRegistry> {
        self.viewers.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn claims(&self) -> std::sync::MutexGuard<'_, HashMap<String, SandboxClaim>> {
        self.claims.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The registries' view of `peer` ([`caller_of`]), with the sandbox
    /// claims applied (SBP-AREQ7): when the peer is a process of a sandbox a
    /// launcher claimed, the claim's `agent-harbor-ui` decides whether it is
    /// treated as sandboxed; otherwise the kernel's attestation does. A
    /// claimed `refused` therefore refuses even a peer whose token looks like
    /// the user's own (the Windows interpose sandbox).
    pub fn caller(&self, peer: &ah_ipc::PeerProcess, attested: bool) -> PeerIdentity {
        let mut identity = caller_of(peer, attested);
        if let Some(ui) = self.claimed_ui_of(peer, identity.pid) {
            identity.caller.sandboxed = ui == ClaimedUi::Refused;
        }
        identity
    }

    /// The `agent-harbor-ui` of the claim `peer` belongs to, if any. When
    /// claims of both kinds match (nested sandboxes), `refused` wins.
    fn claimed_ui_of(&self, peer: &ah_ipc::PeerProcess, pid: Option<u32>) -> Option<ClaimedUi> {
        let claims: Vec<SandboxClaim> = self.claims().values().cloned().collect();
        let mut matched = None;
        for claim in &claims {
            if self.claim_matches(&claim.identity, peer, pid) {
                if claim.agent_harbor_ui == ClaimedUi::Refused {
                    return Some(ClaimedUi::Refused);
                }
                matched = Some(ClaimedUi::Allowed);
            }
        }
        matched
    }

    /// Whether `peer` is a process of the sandbox `identity` names.
    fn claim_matches(
        &self,
        identity: &SandboxIdentity,
        peer: &ah_ipc::PeerProcess,
        pid: Option<u32>,
    ) -> bool {
        match identity {
            SandboxIdentity::LinuxPidNamespace { inode } => {
                peer.pid_namespace_inode() == Some(*inode)
            }
            SandboxIdentity::WindowsJob { name } => peer.in_job_named(name) == Some(true),
            SandboxIdentity::MacosProcessTree {
                root_pid,
                root_start_time,
            } => {
                // The root must still be the process the launcher claimed;
                // then the peer is it or one of its descendants.
                if self.procs.start_time(*root_pid) != Some(*root_start_time) {
                    return false;
                }
                let Some(mut current) = pid else {
                    return false;
                };
                // A bounded walk: no real process tree is this deep, and a
                // cycle in a racing table cannot loop forever.
                for _ in 0..256 {
                    if current == *root_pid {
                        return true;
                    }
                    match self.procs.parent(current) {
                        Some(parent) if parent != current => current = parent,
                        _ => return false,
                    }
                }
                false
            }
        }
    }

    fn outboxes(&self) -> std::sync::MutexGuard<'_, HashMap<String, Outbox>> {
        // As for the registries: a map of senders stays usable after a panic.
        self.outboxes.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Answers one operation from `peer` on the connection whose
    /// registrations `connection` holds. The reply is the operation's JSON
    /// result, `None` for an operation without one.
    pub fn handle(
        &self,
        peer: &PeerIdentity,
        connection: &mut ConnectionDashboards,
        op: DashboardOp,
    ) -> Result<Option<serde_json::Value>, DashboardRefusal> {
        let now = self.now_ms();
        let mut registry = self.registry();
        let mut viewers = self.viewers();
        // Dead registrations are dropped on every request, so the tables never
        // grow with processes that crashed without closing their connection;
        // `primary` and `route` would skip them anyway.
        let mut gone = registry.reap(now, self.procs.as_ref());
        gone.extend(viewers.reap(now, self.procs.as_ref()));
        self.forget_outboxes(&gone);
        match op {
            DashboardOp::Register { session_kind } => {
                // Admission before anything is read about the process, so a
                // refused peer learns only that it is refused.
                registry.admit(&peer.caller)?;
                let (pid, process_start_time) = self.process_of(peer)?;
                let id = new_registration_id();
                let title_beacon = format!("ah:{id}");
                registry.register(
                    &peer.caller,
                    Registration {
                        id: id.clone(),
                        pid,
                        process_start_time,
                        uid: peer.caller.uid,
                        session_kind: match session_kind {
                            DashboardSessionKind::LocalGui => SessionKind::LocalGui,
                            DashboardSessionKind::Remote => SessionKind::Remote,
                        },
                        title_beacon: title_beacon.clone(),
                    },
                    now,
                )?;
                connection.ids.push(id.clone());
                self.outboxes().insert(id.clone(), connection.outbox());
                tracing::info!(dashboard = %id, pid, "TUI dashboard registered");
                Ok(Some(json(&Registered { id, title_beacon })))
            }
            DashboardOp::Renew { id } => {
                connection.owns(&id)?;
                registry.renew(&peer.caller, &id, now)?;
                Ok(None)
            }
            DashboardOp::Claim { id } => {
                connection.owns(&id)?;
                registry.claim_primary(&peer.caller, &id, now, self.procs.as_ref())?;
                tracing::info!(dashboard = %id, "TUI dashboard claimed primary");
                Ok(None)
            }
            DashboardOp::Primary => {
                // The same admission as a registration: the answer names a
                // process and its window beacon, which only the user's own
                // client is told.
                registry.admit(&peer.caller)?;
                let primary =
                    registry.primary(now, self.procs.as_ref()).map(|r| PrimaryDashboard {
                        id: r.id.clone(),
                        pid: r.pid,
                        session_kind: match r.session_kind {
                            SessionKind::LocalGui => DashboardSessionKind::LocalGui,
                            SessionKind::Remote => DashboardSessionKind::Remote,
                        },
                        title_beacon: r.title_beacon.clone(),
                    });
                Ok(Some(json(&primary)))
            }
            DashboardOp::Open { target } => {
                registry.admit(&peer.caller)?;
                target
                    .validate()
                    .map_err(|reason| DashboardRefusal::new(CODE_BAD_TARGET, reason))?;
                self.deliver(&mut registry, now, target).map(|outcome| Some(json(&outcome)))
            }
            DashboardOp::ViewerRegister { session_id } => {
                admit_user(self.owner_uid, &peer.caller)?;
                check_session_id(&session_id)?;
                let (pid, process_start_time) = self.process_of(peer)?;
                let id = new_registration_id();
                let title_beacon = format!("ah:{id}");
                viewers.register(
                    &peer.caller,
                    ViewerRegistration {
                        id: id.clone(),
                        pid,
                        process_start_time,
                        uid: peer.caller.uid,
                        session_id,
                        title_beacon: title_beacon.clone(),
                    },
                    now,
                )?;
                connection.ids.push(id.clone());
                self.outboxes().insert(id.clone(), connection.outbox());
                tracing::info!(viewer = %id, pid, "session viewer registered");
                Ok(Some(json(&Registered { id, title_beacon })))
            }
            DashboardOp::ViewerRenew { id } => {
                connection.owns(&id)?;
                viewers.renew(&peer.caller, &id, now)?;
                Ok(None)
            }
            DashboardOp::ViewerShow { id, session_id } => {
                connection.owns(&id)?;
                check_session_id(&session_id)?;
                viewers.show_session(&peer.caller, &id, &session_id, now)?;
                Ok(None)
            }
            DashboardOp::ViewerFocus { id } => {
                connection.owns(&id)?;
                viewers.report_focus(&peer.caller, &id, now)?;
                Ok(None)
            }
            DashboardOp::Deliver { session_id, intent } => {
                admit_user(self.owner_uid, &peer.caller)?;
                check_session_id(&session_id)?;
                intent
                    .validate()
                    .map_err(|reason| DashboardRefusal::new(CODE_BAD_INTENT, reason))?;
                self.deliver_to_viewer(&mut viewers, now, &session_id, &intent)
                    .map(|outcome| Some(json(&outcome)))
            }
            DashboardOp::ClaimSandbox { claim } => {
                // Only a launcher the registry would admit as a dashboard
                // (attested, unsandboxed, the owner's) may say what a sandbox
                // is allowed; a sandboxed process cannot claim for itself.
                registry.admit(&peer.caller)?;
                claim.validate().map_err(DashboardRefusal::bad_request)?;
                let id = new_registration_id();
                tracing::info!(
                    claim = %id,
                    session = %claim.session_id,
                    ui = ?claim.agent_harbor_ui,
                    identity = ?claim.identity,
                    "sandbox claimed by its launcher"
                );
                self.claims().insert(id.clone(), claim);
                connection.ids.push(id.clone());
                Ok(Some(json(&Claimed { id })))
            }
        }
    }

    /// The pid and start time of the peer's process, read by the daemon.
    fn process_of(&self, peer: &PeerIdentity) -> Result<(u32, u64), DashboardRefusal> {
        let pid = peer.pid.ok_or_else(|| {
            DashboardRefusal::new(
                CODE_PROCESS_UNKNOWN,
                "the kernel did not report the registering process",
            )
        })?;
        let process_start_time = self.procs.start_time(pid).ok_or_else(|| {
            DashboardRefusal::new(
                CODE_PROCESS_UNKNOWN,
                "the registering process could not be read from the process table \
                 (no reader on this platform yet)",
            )
        })?;
        Ok((pid, process_start_time))
    }

    /// Sends `target` to the primary dashboard. A primary whose connection
    /// has gone (its outbox is closed) is deregistered on the spot and the
    /// next one is tried, so a target is never sent into a dead connection
    /// while a live dashboard exists. The loop ends because each failed
    /// attempt removes one registration.
    fn deliver(
        &self,
        registry: &mut DashboardRegistry,
        now: u64,
        target: OpenTarget,
    ) -> Result<OpenOutcome, DashboardRefusal> {
        let payload = json_bytes(&target);
        let mut outboxes = self.outboxes();
        loop {
            let Some(primary) = registry.primary(now, self.procs.as_ref()) else {
                return Ok(OpenOutcome::NoPrimary);
            };
            let dashboard = PrimaryDashboard {
                id: primary.id.clone(),
                pid: primary.pid,
                session_kind: match primary.session_kind {
                    SessionKind::LocalGui => DashboardSessionKind::LocalGui,
                    SessionKind::Remote => DashboardSessionKind::Remote,
                },
                title_beacon: primary.title_beacon.clone(),
            };
            let sent = outboxes
                .get(&dashboard.id)
                .map(|outbox| outbox.try_send((dashboard.id.clone(), payload.clone())));
            match sent {
                Some(Ok(())) => {
                    tracing::info!(dashboard = %dashboard.id, ?target, "target delivered to the primary dashboard");
                    return Ok(OpenOutcome::Delivered { dashboard });
                }
                Some(Err(tokio::sync::mpsc::error::TrySendError::Full(_))) => {
                    return Err(DashboardRefusal::new(
                        CODE_BUSY,
                        "the primary dashboard has not read the targets already sent to it",
                    ));
                }
                Some(Err(tokio::sync::mpsc::error::TrySendError::Closed(_))) | None => {
                    tracing::info!(dashboard = %dashboard.id, "primary dashboard's outbox is gone; deregistered");
                    registry.deregister(&dashboard.id);
                    outboxes.remove(&dashboard.id);
                }
            }
        }
    }

    /// Delivers `intent` to the live viewers of `session_id`, the most
    /// recently focused first, and stops at the first that takes it. A viewer
    /// whose connection has gone is deregistered on the spot. A viewer whose
    /// outbox is full is skipped, so an intent goes to the next viewer rather
    /// than behind a viewer that is not reading. If every live viewer was
    /// full, the answer is [`CODE_BUSY`], not `no-viewer`: a viewer does show
    /// the session, it has just not read.
    /// Delivers `intent` to the live viewers of `session_id`, as
    /// [`DashboardOp::Deliver`] does, for the server's `viewerIntent` request
    /// (`specs/REST-Service/API.md`, daemon-channel kind `viewerIntent`). The
    /// caller is this daemon, which has already checked that the server may
    /// deliver to the session, so no peer is admitted here.
    pub fn deliver_to_session(
        &self,
        session_id: &str,
        intent: &ViewerIntent,
    ) -> Result<DeliverOutcome, DashboardRefusal> {
        check_session_id(session_id)?;
        intent
            .validate()
            .map_err(|reason| DashboardRefusal::new(CODE_BAD_INTENT, reason))?;
        let now = self.now_ms();
        let mut viewers = self.viewers();
        let gone = viewers.reap(now, self.procs.as_ref());
        self.forget_outboxes(&gone);
        self.deliver_to_viewer(&mut viewers, now, session_id, intent)
    }

    fn deliver_to_viewer(
        &self,
        viewers: &mut ViewerRegistry,
        now: u64,
        session_id: &str,
        intent: &ViewerIntent,
    ) -> Result<DeliverOutcome, DashboardRefusal> {
        let payload = json_bytes(intent);
        let candidates: Vec<String> = viewers
            .route(session_id, now, self.procs.as_ref())
            .into_iter()
            .map(|viewer| viewer.id.clone())
            .collect();
        let mut outboxes = self.outboxes();
        let mut any_full = false;
        for viewer_id in candidates {
            let sent = outboxes
                .get(&viewer_id)
                .map(|outbox| outbox.try_send((viewer_id.clone(), payload.clone())));
            match sent {
                Some(Ok(())) => {
                    tracing::info!(viewer = %viewer_id, "intent delivered to a session viewer");
                    return Ok(DeliverOutcome::Delivered { viewer_id });
                }
                Some(Err(tokio::sync::mpsc::error::TrySendError::Full(_))) => any_full = true,
                Some(Err(tokio::sync::mpsc::error::TrySendError::Closed(_))) | None => {
                    tracing::info!(viewer = %viewer_id, "session viewer's outbox is gone; deregistered");
                    viewers.deregister(&viewer_id);
                    outboxes.remove(&viewer_id);
                }
            }
        }
        if any_full {
            return Err(DashboardRefusal::new(
                CODE_BUSY,
                "every viewer of the session has not read the intents already sent to it",
            ));
        }
        Ok(DeliverOutcome::NoViewer)
    }

    /// Drops the outboxes of registrations that were removed.
    fn forget_outboxes(&self, ids: &[String]) {
        if ids.is_empty() {
            return;
        }
        let mut outboxes = self.outboxes();
        for id in ids {
            outboxes.remove(id);
        }
    }

    /// Removes a connection's registrations, and the sandbox claims it made,
    /// when it closes.
    fn release(&self, ids: &[String]) {
        {
            let mut claims = self.claims();
            for id in ids {
                if claims.remove(id).is_some() {
                    tracing::info!(claim = %id, "claiming launcher's connection closed; claim dropped");
                }
            }
        }
        let mut registry = self.registry();
        let mut viewers = self.viewers();
        let mut outboxes = self.outboxes();
        for id in ids {
            outboxes.remove(id);
            let dashboard = registry.deregister(id);
            let viewer = viewers.deregister(id);
            if dashboard || viewer {
                tracing::info!(registration = %id, "registration's connection closed; deregistered");
            }
        }
    }
}

/// The session a viewer shows, or a session named by an intent: an id from
/// the same closed alphabet as a target's.
fn check_session_id(session_id: &str) -> Result<(), DashboardRefusal> {
    if valid_id(session_id) {
        Ok(())
    } else {
        Err(DashboardRefusal::bad_request(
            "the session id is not a valid id",
        ))
    }
}

fn json<T: serde::Serialize>(value: &T) -> serde_json::Value {
    // The reply types hold only strings, numbers and enums of names.
    serde_json::to_value(value).unwrap_or(serde_json::Value::Null)
}

fn json_bytes<T: serde::Serialize>(value: &T) -> Vec<u8> {
    // A value of these types always encodes: they hold only strings and enums.
    serde_json::to_vec(value).unwrap_or_default()
}

/// A fresh registration id: 16 random bytes from the OS, in hex. Unguessable,
/// so the id in a title beacon names nothing another process can act on.
fn new_registration_id() -> String {
    use rand_core::{OsRng, RngCore};
    let mut bytes = [0u8; 16];
    OsRng.fill_bytes(&mut bytes);
    hex::encode(bytes)
}

/// The registrations (dashboards and session viewers) one control connection
/// made. Dropped with the connection loop, however it ends, which removes them
/// from the registries.
#[derive(Debug, Default)]
pub struct ConnectionDashboards {
    service: Option<Arc<DashboardService>>,
    /// The ids this connection registered, dashboards and viewers alike.
    ids: Vec<String>,
    /// The connection's outbox, made at its first registration.
    outbox: Option<Outbox>,
    /// Its receiving side, until the connection loop takes it
    /// ([`Self::take_outbox_receiver`]).
    outbox_receiver: Option<OutboxReceiver>,
    /// The task that writes the outbox onto the socket; aborted with the
    /// connection.
    forwarder: Option<tokio::task::JoinHandle<()>>,
}

impl ConnectionDashboards {
    /// The registrations of a connection served by `service`.
    pub fn new(service: Option<Arc<DashboardService>>) -> Self {
        Self {
            service,
            ids: Vec::new(),
            outbox: None,
            outbox_receiver: None,
            forwarder: None,
        }
    }

    /// The connection's outbox, made on first use.
    fn outbox(&mut self) -> Outbox {
        if let Some(outbox) = &self.outbox {
            return outbox.clone();
        }
        let (outbox, receiver) = tokio::sync::mpsc::channel(OUTBOX_DEPTH);
        self.outbox = Some(outbox.clone());
        self.outbox_receiver = Some(receiver);
        outbox
    }

    /// The outbox's receiving side, once, after the connection's first
    /// registration: the connection loop forwards it onto the socket.
    pub fn take_outbox_receiver(&mut self) -> Option<OutboxReceiver> {
        self.outbox_receiver.take()
    }

    /// Keeps the forwarding task, so it ends with the connection.
    pub fn set_forwarder(&mut self, forwarder: tokio::task::JoinHandle<()>) {
        if let Some(previous) = self.forwarder.replace(forwarder) {
            previous.abort();
        }
    }

    /// The service, when the daemon keeps registries.
    pub fn service(&self) -> Option<Arc<DashboardService>> {
        self.service.clone()
    }

    fn owns(&self, id: &str) -> Result<(), DashboardRefusal> {
        if self.ids.iter().any(|own| own == id) {
            Ok(())
        } else {
            Err(Refusal::NotRegistered.into())
        }
    }
}

impl Drop for ConnectionDashboards {
    fn drop(&mut self) {
        if let Some(forwarder) = self.forwarder.take() {
            forwarder.abort();
        }
        if let Some(service) = &self.service {
            service.release(&self.ids);
        }
    }
}

#[cfg(test)]
mod tests {
    //! Justified mocks: the process table is a fake, because a test cannot
    //! make the operating system start a process with a chosen start time or
    //! reuse a pid on demand. The peer is plain data here, because a unit test
    //! has no control socket to take kernel credentials from; the admission
    //! and the connection binding under test are the real ones. Everything
    //! else is real: the service, both registries, the outboxes and the
    //! channel that carries the payloads.

    use super::*;
    use ah_core::dashboard_wire::{CODE_NOT_AUTHORIZED, ViewerPopup};

    const UID: u32 = 1004;

    #[derive(Default)]
    struct FakeProcesses(HashMap<u32, u64>);

    impl ProcessTable for FakeProcesses {
        fn start_time(&self, pid: u32) -> Option<u64> {
            self.0.get(&pid).copied()
        }
    }

    fn service(processes: &[(u32, u64)]) -> Arc<DashboardService> {
        let procs = FakeProcesses(processes.iter().copied().collect());
        Arc::new(DashboardService::with_process_table(UID, Box::new(procs)))
    }

    fn peer(pid: u32) -> PeerIdentity {
        PeerIdentity {
            caller: Caller {
                uid: UID,
                attested: true,
                sandboxed: false,
            },
            pid: Some(pid),
        }
    }

    fn register_viewer(
        svc: &DashboardService,
        peer: &PeerIdentity,
        connection: &mut ConnectionDashboards,
        session: &str,
    ) -> String {
        let reply = svc
            .handle(
                peer,
                connection,
                DashboardOp::ViewerRegister {
                    session_id: session.to_string(),
                },
            )
            .unwrap()
            .unwrap();
        reply["id"].as_str().unwrap().to_string()
    }

    fn focus(
        svc: &DashboardService,
        peer: &PeerIdentity,
        connection: &mut ConnectionDashboards,
        id: &str,
    ) {
        svc.handle(
            peer,
            connection,
            DashboardOp::ViewerFocus { id: id.to_string() },
        )
        .unwrap();
    }

    /// The `any` path's delivery reaches the viewer that shows the session and
    /// no other: a session no viewer shows is `no-viewer`, nothing is sent.
    #[test]
    fn a_session_intent_reaches_the_viewer_that_shows_that_session_only() {
        let svc = service(&[(10, 100), (11, 110)]);
        let mut conn_a = ConnectionDashboards::new(Some(svc.clone()));
        let mut conn_b = ConnectionDashboards::new(Some(svc.clone()));
        let a = register_viewer(&svc, &peer(10), &mut conn_a, "S1");
        let _b = register_viewer(&svc, &peer(11), &mut conn_b, "S2");
        let intent = ViewerIntent::Popup {
            popup: ViewerPopup::Cost,
        };
        assert_eq!(
            svc.deliver_to_session("S1", &intent).unwrap(),
            DeliverOutcome::Delivered { viewer_id: a }
        );
        assert_eq!(
            svc.deliver_to_session("S3", &intent).unwrap(),
            DeliverOutcome::NoViewer
        );
    }

    fn deliver_popup(
        svc: &DashboardService,
        peer: &PeerIdentity,
        connection: &mut ConnectionDashboards,
        session: &str,
        popup: ViewerPopup,
    ) -> DeliverOutcome {
        let reply = svc
            .handle(
                peer,
                connection,
                DashboardOp::Deliver {
                    session_id: session.to_string(),
                    intent: ViewerIntent::Popup { popup },
                },
            )
            .unwrap()
            .unwrap();
        serde_json::from_value(reply).unwrap()
    }

    #[test]
    fn an_intent_reaches_the_viewer_of_its_session_on_its_connection() {
        let svc = service(&[(10, 100)]);
        let mut conn = ConnectionDashboards::new(Some(svc.clone()));
        let id = register_viewer(&svc, &peer(10), &mut conn, "S1");
        let mut rx = conn.take_outbox_receiver().unwrap();

        let outcome = deliver_popup(&svc, &peer(10), &mut conn, "S1", ViewerPopup::Cost);

        assert_eq!(
            outcome,
            DeliverOutcome::Delivered {
                viewer_id: id.clone()
            }
        );
        let (to, payload) = rx.try_recv().unwrap();
        assert_eq!(to, id);
        let intent: ViewerIntent = serde_json::from_slice(&payload).unwrap();
        assert_eq!(
            intent,
            ViewerIntent::Popup {
                popup: ViewerPopup::Cost
            }
        );
    }

    #[test]
    fn a_session_with_no_viewer_answers_no_viewer() {
        let svc = service(&[(10, 100)]);
        let mut conn = ConnectionDashboards::new(Some(svc.clone()));
        register_viewer(&svc, &peer(10), &mut conn, "S1");

        assert_eq!(
            deliver_popup(&svc, &peer(10), &mut conn, "S2", ViewerPopup::Account),
            DeliverOutcome::NoViewer
        );
    }

    #[test]
    fn the_most_recently_focused_viewer_takes_the_intent() {
        // Each viewer is its own process, with its own control connection.
        let svc = service(&[(10, 100), (11, 110)]);
        let mut conn_a = ConnectionDashboards::new(Some(svc.clone()));
        let mut conn_b = ConnectionDashboards::new(Some(svc.clone()));
        let a = register_viewer(&svc, &peer(10), &mut conn_a, "S1");
        let b = register_viewer(&svc, &peer(11), &mut conn_b, "S1");

        focus(&svc, &peer(10), &mut conn_a, &a);
        focus(&svc, &peer(11), &mut conn_b, &b);
        assert_eq!(
            deliver_popup(&svc, &peer(10), &mut conn_a, "S1", ViewerPopup::Context),
            DeliverOutcome::Delivered {
                viewer_id: b.clone()
            }
        );

        // Refocusing `a` in the same millisecond still moves it first.
        focus(&svc, &peer(10), &mut conn_a, &a);
        assert_eq!(
            deliver_popup(&svc, &peer(10), &mut conn_a, "S1", ViewerPopup::Context),
            DeliverOutcome::Delivered { viewer_id: a }
        );
    }

    #[test]
    fn a_viewer_that_is_not_reading_is_skipped_for_the_next_one() {
        let svc = service(&[(10, 100), (11, 110)]);
        let mut conn_a = ConnectionDashboards::new(Some(svc.clone()));
        let mut conn_b = ConnectionDashboards::new(Some(svc.clone()));
        let a = register_viewer(&svc, &peer(10), &mut conn_a, "S1");
        let b = register_viewer(&svc, &peer(11), &mut conn_b, "S1");
        focus(&svc, &peer(10), &mut conn_a, &a);
        focus(&svc, &peer(11), &mut conn_b, &b);

        // `b`'s connection takes the outbox's depth without reading; the next
        // intent goes to `a`, whose connection is free, instead of being refused.
        for _ in 0..OUTBOX_DEPTH {
            assert_eq!(
                deliver_popup(&svc, &peer(10), &mut conn_a, "S1", ViewerPopup::Cost),
                DeliverOutcome::Delivered {
                    viewer_id: b.clone()
                }
            );
        }
        assert_eq!(
            deliver_popup(&svc, &peer(10), &mut conn_a, "S1", ViewerPopup::Cost),
            DeliverOutcome::Delivered {
                viewer_id: a.clone()
            }
        );
    }

    #[test]
    fn a_viewer_that_switches_session_moves_its_intents() {
        let svc = service(&[(10, 100)]);
        let mut conn = ConnectionDashboards::new(Some(svc.clone()));
        let id = register_viewer(&svc, &peer(10), &mut conn, "S1");

        svc.handle(
            &peer(10),
            &mut conn,
            DashboardOp::ViewerShow {
                id: id.clone(),
                session_id: "S2".into(),
            },
        )
        .unwrap();

        assert_eq!(
            deliver_popup(&svc, &peer(10), &mut conn, "S1", ViewerPopup::Cost),
            DeliverOutcome::NoViewer
        );
        assert_eq!(
            deliver_popup(&svc, &peer(10), &mut conn, "S2", ViewerPopup::Cost),
            DeliverOutcome::Delivered { viewer_id: id }
        );
    }

    #[test]
    fn closing_the_connection_removes_its_viewers() {
        let svc = service(&[(10, 100)]);
        let mut other = ConnectionDashboards::new(Some(svc.clone()));
        {
            let mut conn = ConnectionDashboards::new(Some(svc.clone()));
            register_viewer(&svc, &peer(10), &mut conn, "S1");
        }
        assert_eq!(
            deliver_popup(&svc, &peer(10), &mut other, "S1", ViewerPopup::Cost),
            DeliverOutcome::NoViewer
        );
    }

    #[test]
    fn a_connection_cannot_renew_or_show_another_connections_viewer() {
        let svc = service(&[(10, 100)]);
        let mut owner = ConnectionDashboards::new(Some(svc.clone()));
        let mut stranger = ConnectionDashboards::new(Some(svc.clone()));
        let id = register_viewer(&svc, &peer(10), &mut owner, "S1");

        let renew = svc.handle(
            &peer(10),
            &mut stranger,
            DashboardOp::ViewerRenew { id: id.clone() },
        );
        assert_eq!(renew.unwrap_err().code, CODE_NOT_REGISTERED);
        let show = svc.handle(
            &peer(10),
            &mut stranger,
            DashboardOp::ViewerShow {
                id,
                session_id: "S2".into(),
            },
        );
        assert_eq!(show.unwrap_err().code, CODE_NOT_REGISTERED);
    }

    #[test]
    fn a_viewer_is_admitted_only_as_the_users_attested_unsandboxed_client() {
        let svc = service(&[(10, 100)]);
        let mut conn = ConnectionDashboards::new(Some(svc.clone()));
        let other_user = PeerIdentity {
            caller: Caller {
                uid: UID + 1,
                attested: true,
                sandboxed: false,
            },
            pid: Some(10),
        };
        let unattested = PeerIdentity {
            caller: Caller {
                uid: UID,
                attested: false,
                sandboxed: false,
            },
            pid: Some(10),
        };
        for refused in [other_user, unattested] {
            let err = svc
                .handle(
                    &refused,
                    &mut conn,
                    DashboardOp::ViewerRegister {
                        session_id: "S1".into(),
                    },
                )
                .unwrap_err();
            assert_eq!(err.code, CODE_NOT_AUTHORIZED);
        }
    }

    #[test]
    fn a_process_the_table_does_not_know_is_not_registered() {
        let svc = service(&[]);
        let mut conn = ConnectionDashboards::new(Some(svc.clone()));
        let err = svc
            .handle(
                &peer(10),
                &mut conn,
                DashboardOp::ViewerRegister {
                    session_id: "S1".into(),
                },
            )
            .unwrap_err();
        assert_eq!(err.code, CODE_PROCESS_UNKNOWN);
    }

    #[test]
    fn an_intent_and_a_session_are_checked_before_anything_is_sent() {
        let svc = service(&[(10, 100)]);
        let mut conn = ConnectionDashboards::new(Some(svc.clone()));
        register_viewer(&svc, &peer(10), &mut conn, "S1");

        let bad_account = svc.handle(
            &peer(10),
            &mut conn,
            DashboardOp::Deliver {
                session_id: "S1".into(),
                intent: ViewerIntent::SwitchAccount {
                    to: Some("a b".into()),
                },
            },
        );
        assert_eq!(bad_account.unwrap_err().code, CODE_BAD_INTENT);
        let bad_session = svc.handle(
            &peer(10),
            &mut conn,
            DashboardOp::Deliver {
                session_id: "a;b".into(),
                intent: ViewerIntent::Popup {
                    popup: ViewerPopup::Cost,
                },
            },
        );
        assert_eq!(bad_session.unwrap_err().code, CODE_BAD_REQUEST);
    }
}

/// SBP-AREQ7 / M9k: the Windows process table reads a creation time that
/// stays the same across reads, for this process and for a child, and none
/// for a child that has exited.
#[cfg(all(test, windows))]
mod windows_process_table_tests {
    use super::*;

    #[test]
    fn the_creation_time_of_a_live_process_is_stable_and_an_exited_one_has_none() {
        let table = OsProcessTable;
        let own = table.start_time(std::process::id()).expect("this process");
        assert_eq!(table.start_time(std::process::id()), Some(own));

        let mut child = std::process::Command::new("cmd")
            .args(["/C", "ping -n 30 127.0.0.1 >NUL"])
            .spawn()
            .expect("a child");
        let started = table.start_time(child.id()).expect("the child");
        assert!(started >= own, "the child started after this process");
        assert_eq!(table.start_time(child.id()), Some(started));
        let pid = child.id();
        child.kill().expect("kill");
        child.wait().expect("reaped");
        assert_eq!(
            table.start_time(pid),
            None,
            "an exited process has no start time"
        );
    }
}

/// SBP-AREQ7 / M9k on Linux, with real processes: the claims of a launcher
/// decide whether a process of a sandbox it started is treated as sandboxed.
/// The sandboxed peer is a real process in a new user and PID namespace (the
/// shape of every Agent Harbor Linux sandbox) connected to a real socket; the
/// launcher is this test process, which is attested and unsandboxed.
#[cfg(all(test, target_os = "linux"))]
mod sandbox_claim_tests {
    use super::*;
    use ah_core::dashboard_wire::{ClaimedUi, SandboxClaim, SandboxIdentity};

    /// Accepts one connection on a fresh socket from a nested-namespace peer
    /// and returns the kernel's account of it, with the peer kept alive.
    async fn nested_peer() -> (
        ah_ipc::PeerProcess,
        ah_ipc::peer::nested_namespace_peer::NestedNamespacePeer,
        tempfile::TempDir,
    ) {
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("control.sock");
        let listener = tokio::net::UnixListener::bind(&path).expect("bind");
        let child = ah_ipc::peer::nested_namespace_peer::spawn(&path, b"hello").expect("fork");
        let (stream, _) = listener.accept().await.expect("accept");
        let peer = ah_ipc::PeerProcess::of_unix_stream(&stream);
        // The stream stays open in the peer's process until it is killed.
        std::mem::forget(stream);
        (peer, child, dir)
    }

    /// This test process as a peer of a socket pair: attested, unsandboxed,
    /// the owner's.
    fn launcher_peer() -> ah_ipc::PeerProcess {
        let (a, _b) = std::os::unix::net::UnixStream::pair().expect("pair");
        a.set_nonblocking(true).expect("nonblocking");
        let stream = tokio::net::UnixStream::from_std(a).expect("tokio stream");
        ah_ipc::PeerProcess::of_unix_stream(&stream)
    }

    fn claim(inode: u64, ui: ClaimedUi) -> DashboardOp {
        DashboardOp::ClaimSandbox {
            claim: SandboxClaim {
                session_id: "sess-m9k".to_string(),
                agent_harbor_ui: ui,
                identity: SandboxIdentity::LinuxPidNamespace { inode },
            },
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_launchers_claim_decides_whether_its_sandboxed_process_registers() {
        let service = DashboardService::for_this_daemon();
        let (peer, _child, _dir) = nested_peer().await;
        let inode = peer.pid_namespace_inode().expect("the peer's PID namespace");
        assert_ne!(
            Some(inode),
            launcher_peer().pid_namespace_inode(),
            "the peer runs in its own PID namespace"
        );

        // Unclaimed: the kernel's attestation stands, and it is sandboxed.
        assert!(
            service.caller(&peer, true).caller.sandboxed,
            "unclaimed is refused"
        );

        // A sandboxed process cannot claim for itself.
        let mut own = ConnectionDashboards::new(Some(service.clone()));
        let refused = service
            .handle(
                &service.caller(&peer, true),
                &mut own,
                claim(inode, ClaimedUi::Allowed),
            )
            .expect_err("a sandboxed claimer is refused");
        assert_eq!(refused.code, CODE_NOT_AUTHORIZED);
        assert!(service.caller(&peer, true).caller.sandboxed);

        // The launcher claims the sandbox with `allowed`: its process is
        // admitted as unsandboxed.
        let mut launcher = ConnectionDashboards::new(Some(service.clone()));
        service
            .handle(
                &service.caller(&launcher_peer(), true),
                &mut launcher,
                claim(inode, ClaimedUi::Allowed),
            )
            .expect("the launcher may claim");
        assert!(
            !service.caller(&peer, true).caller.sandboxed,
            "allowed by its profile"
        );

        // A claim of the same sandbox with `refused` wins over `allowed`.
        let mut second = ConnectionDashboards::new(Some(service.clone()));
        service
            .handle(
                &service.caller(&launcher_peer(), true),
                &mut second,
                claim(inode, ClaimedUi::Refused),
            )
            .expect("the launcher may claim");
        assert!(service.caller(&peer, true).caller.sandboxed, "refused wins");

        // Closing the launchers' connections drops their claims.
        drop(second);
        assert!(!service.caller(&peer, true).caller.sandboxed);
        drop(launcher);
        assert!(
            service.caller(&peer, true).caller.sandboxed,
            "back to unclaimed"
        );
    }

    /// A claimed `refused` also refuses a peer the kernel attests unsandboxed
    /// (the case of the Windows interpose sandbox, whose processes carry the
    /// user's own token): here this very process's namespace is claimed.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_claimed_refusal_overrides_an_unsandboxed_attestation() {
        let service = DashboardService::for_this_daemon();
        let me = launcher_peer();
        let inode = me.pid_namespace_inode().expect("own namespace");
        assert!(
            !service.caller(&me, true).caller.sandboxed,
            "control: unsandboxed"
        );
        let mut launcher = ConnectionDashboards::new(Some(service.clone()));
        service
            .handle(
                &service.caller(&me, true),
                &mut launcher,
                claim(inode, ClaimedUi::Refused),
            )
            .expect("claim");
        assert!(service.caller(&me, true).caller.sandboxed);
    }

    /// A claim's fields are checked: the session id's alphabet, a non-zero
    /// inode, and a Windows job named `ah-sandbox-<id>`.
    #[test]
    fn a_claim_is_validated() {
        let ok = SandboxClaim {
            session_id: "sess-m9k".to_string(),
            agent_harbor_ui: ClaimedUi::Allowed,
            identity: SandboxIdentity::WindowsJob {
                name: "ah-sandbox-sess-m9k".to_string(),
            },
        };
        assert_eq!(ok.validate(), Ok(()));
        for bad in [
            SandboxIdentity::WindowsJob {
                name: "Global\\anything".to_string(),
            },
            SandboxIdentity::LinuxPidNamespace { inode: 0 },
            SandboxIdentity::MacosProcessTree {
                root_pid: 1,
                root_start_time: 5,
            },
        ] {
            let claim = SandboxClaim {
                identity: bad.clone(),
                ..ok.clone()
            };
            assert!(claim.validate().is_err(), "{bad:?}");
        }
        let claim = SandboxClaim {
            session_id: "../etc".to_string(),
            ..ok
        };
        assert!(claim.validate().is_err());
    }
}
