// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The daemon's registry of TUI dashboards and its primary one (M11,
//! AUL-AREQ2; `specs/Handling-AH-URL-Scheme.md` § "The primary dashboard",
//! decisions L5 and L6).
//!
//! [`ah_desktop_focus::dashboard_registry`] is the pure state machine. This
//! module gives it what the daemon alone knows:
//!
//! - **who is asking**, from the control connection's kernel peer credentials:
//!   attested, outside every sandbox, signed like the daemon, of the daemon's
//!   uid ([`caller_of`]);
//! - **which process registers**: the peer's own pid, never a value from the
//!   client, with its start time read from the process table, so a recycled
//!   pid is a different dashboard ([`OsProcessTable`]);
//! - **the clock**: milliseconds since the service started, monotonic;
//! - **the dashboard's id**, chosen here, so no client can take over another
//!   dashboard's registration by naming its id.
//!
//! A registration belongs to the connection that made it
//! ([`ConnectionDashboards`]): only that connection renews it or claims for
//! it, and closing it removes the dashboard at once, so a dashboard that exits
//! is replaced without waiting for its lease to run out. The registry lives in
//! memory only; after a daemon restart the dashboards register again.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use ah_core::dashboard_wire::{
    CODE_BAD_REQUEST, CODE_BAD_TARGET, CODE_BUSY, CODE_NOT_AUTHORIZED, CODE_NOT_LIVE,
    CODE_NOT_REGISTERED, CODE_PROCESS_UNKNOWN, DashboardOp, DashboardSessionKind, OpenOutcome,
    OpenTarget, PrimaryDashboard, Registered,
};
use ah_desktop_focus::dashboard_registry::{
    Caller, DashboardRegistry, ProcessTable, Refusal, Registration, SessionKind,
};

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
                "a sandboxed process cannot register or claim a dashboard",
            ),
            Refusal::OtherUser => Self::new(
                CODE_NOT_AUTHORIZED,
                "the dashboard registry serves only the daemon's own user",
            ),
            Refusal::NotRegistered => Self::new(
                CODE_NOT_REGISTERED,
                "no dashboard with that id is registered on this connection",
            ),
            Refusal::NotLive => Self::new(CODE_NOT_LIVE, "that dashboard is no longer live"),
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
/// kernel gives the pid to a new process, which is all the registry needs.
/// Elsewhere (Windows) there is no reader yet, every pid is unknown, and
/// registration is refused with [`CODE_PROCESS_UNKNOWN`] rather than admitting
/// a dashboard whose liveness could not be checked.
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

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    fn start_time(&self, _pid: u32) -> Option<u64> {
        None
    }
}

/// What the registry needs to know about the peer of a control connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerIdentity {
    /// The registry's admission facts.
    pub caller: Caller,
    /// The peer's pid, when the kernel reports one.
    pub pid: Option<u32>,
}

/// The registry's view of a control connection's peer.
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

/// The per-user registry the daemon holds, shared by every control
/// connection.
pub struct DashboardService {
    registry: Mutex<DashboardRegistry>,
    /// Where each registered dashboard's targets go: the outbox of the
    /// connection that registered it ([`ConnectionDashboards`]). Locked after
    /// `registry` whenever both are held.
    outboxes: Mutex<HashMap<String, Outbox>>,
    procs: Box<dyn ProcessTable + Send + Sync>,
    epoch: Instant,
}

/// How many targets may wait for a dashboard to read them. A link handler
/// sends one per click, behind the browser's prompt and the focus throttle;
/// a dashboard sixteen behind is not reading, and is refused [`CODE_BUSY`].
const OUTBOX_DEPTH: usize = 16;

/// The sending side of a connection's outbox: `(dashboard id, target)`.
pub type Outbox = tokio::sync::mpsc::Sender<(String, OpenTarget)>;

/// The receiving side, which the connection loop forwards onto its socket as
/// `DashboardPush` frames.
pub type OutboxReceiver = tokio::sync::mpsc::Receiver<(String, OpenTarget)>;

impl std::fmt::Debug for DashboardService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DashboardService").finish_non_exhaustive()
    }
}

impl DashboardService {
    /// The registry of this daemon: its own uid, the real process table.
    pub fn for_this_daemon() -> Arc<Self> {
        Arc::new(Self::with_process_table(
            ah_ipc::PeerProcess::effective_uid(),
            Box::new(OsProcessTable),
        ))
    }

    /// A registry for `owner_uid` reading `procs`. The daemon uses
    /// [`Self::for_this_daemon`]; tests supply the process table.
    pub fn with_process_table(owner_uid: u32, procs: Box<dyn ProcessTable + Send + Sync>) -> Self {
        Self {
            registry: Mutex::new(DashboardRegistry::new(owner_uid)),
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
        // later dashboard request.
        self.registry.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn outboxes(&self) -> std::sync::MutexGuard<'_, HashMap<String, Outbox>> {
        // As for the registry: a map of senders stays usable after a panic.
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
        // Dead registrations are dropped on every request, so the table never
        // grows with dashboards that crashed without closing their
        // connection; `primary` would skip them anyway.
        registry.reap(now, self.procs.as_ref());
        match op {
            DashboardOp::Register { session_kind } => {
                // Admission before anything is read about the process, so a
                // refused peer learns only that it is refused.
                registry.admit(&peer.caller)?;
                let pid = peer.pid.ok_or_else(|| {
                    DashboardRefusal::new(
                        CODE_PROCESS_UNKNOWN,
                        "the kernel did not report the dashboard's process",
                    )
                })?;
                let process_start_time = self.procs.start_time(pid).ok_or_else(|| {
                    DashboardRefusal::new(
                        CODE_PROCESS_UNKNOWN,
                        "the dashboard's process could not be read from the process table \
                         (no reader on this platform yet)",
                    )
                })?;
                let id = new_dashboard_id();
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
        }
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
                .map(|outbox| outbox.try_send((dashboard.id.clone(), target.clone())));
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

    /// Removes a connection's dashboards when it closes.
    fn release(&self, ids: &[String]) {
        let mut registry = self.registry();
        let mut outboxes = self.outboxes();
        for id in ids {
            outboxes.remove(id);
            if registry.deregister(id) {
                tracing::info!(dashboard = %id, "TUI dashboard's connection closed; deregistered");
            }
        }
    }
}

fn json<T: serde::Serialize>(value: &T) -> serde_json::Value {
    // The reply types hold only strings, numbers and enums of names.
    serde_json::to_value(value).unwrap_or(serde_json::Value::Null)
}

/// A fresh dashboard id: 16 random bytes from the OS, in hex. Unguessable, so
/// the id in a title beacon names nothing another process can act on.
fn new_dashboard_id() -> String {
    use rand_core::{OsRng, RngCore};
    let mut bytes = [0u8; 16];
    OsRng.fill_bytes(&mut bytes);
    hex::encode(bytes)
}

/// The dashboards one control connection registered. Dropped with the
/// connection loop, however it ends, which removes them from the registry.
#[derive(Debug, Default)]
pub struct ConnectionDashboards {
    service: Option<Arc<DashboardService>>,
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

    /// The service, when the daemon keeps a registry.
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
