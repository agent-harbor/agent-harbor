// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A process's registration with the user's daemon, kept alive on a control
//! connection of its own: a TUI dashboard (M11, AUL-AREQ2;
//! `specs/Handling-AH-URL-Scheme.md` § "The primary dashboard") or a session
//! viewer (M9e; `specs/Intents.md` § "Open a session popup").
//!
//! The process opens the connection, registers on it and keeps it open while
//! it runs, renewing its lease every [`LEASE_RENEW_INTERVAL_MS`]. The daemon
//! takes the process's pid from that connection and removes the registration
//! when it closes, so the process exiting, however it exits, ends its
//! registration. After a daemon restart (whose registry starts empty) the
//! process registers again on a new connection.
//!
//! The daemon writes frames on the connection between the replies: pushes
//! carry what the process must act on, an [`OpenTarget`] for a dashboard
//! (`surface=tui` links) or a [`ViewerIntent`] for a viewer. Each push is
//! validated before the holder sees it.
//!
//! Registration is a convenience, not something the process needs to run:
//! when the daemon cannot be reached or refuses, the process runs
//! unregistered and the reason is logged. A viewer then gets no intents, and
//! the app falls back to the task page.
//!
//! One actor task owns the connection. It renews on a timer and serves the
//! requests the handle makes (focus reports, session changes), so each
//! request goes out on the connection the daemon holds the registration on.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_core::control_plane_wire::{
    ControlRequest, ControlResponse, DashboardRequest, DashboardResponse,
};
use ah_core::dashboard_wire::{
    DashboardOp, DashboardSessionKind, DeliverOutcome, LEASE_RENEW_INTERVAL_MS, OpenOutcome,
    OpenTarget, Registered, ViewerIntent, valid_id,
};
use ah_ipc::BoxedIpcStream;
use serde::de::DeserializeOwned;
use tokio::sync::{mpsc, oneshot};

/// How long a renewal or registration may wait for its reply.
const REPLY_TIMEOUT: Duration = Duration::from_secs(10);

/// The reason a request gives once its lease has ended.
const LEASE_ENDED: &str = "the registration has ended";

/// A frame the daemon pushes on a lease connection.
pub trait Push: DeserializeOwned + Send + 'static {
    /// Checks the frame again, because the holder acts on it.
    fn check(&self) -> Result<(), String>;
}

impl Push for OpenTarget {
    fn check(&self) -> Result<(), String> {
        self.validate()
    }
}

impl Push for ViewerIntent {
    fn check(&self) -> Result<(), String> {
        self.validate()
    }
}

/// What a lease registers as, and the operations that keep it registered.
pub trait Role: Clone + Send + Sync + 'static {
    /// The frames the daemon pushes to this role.
    type Push: Push;
    /// The word for this role in logs.
    const NAME: &'static str;
    /// The operation that registers a fresh connection.
    fn register_op(&self) -> DashboardOp;
    /// The operations sent once the registration is confirmed.
    fn after_register(&self, registered: &Registered) -> Vec<DashboardOp>;
    /// The operation that renews the lease of `id`.
    fn renew_op(&self, id: &str) -> DashboardOp;
}

/// A TUI dashboard's registration.
#[derive(Debug, Clone)]
pub struct DashboardRole {
    session_kind: DashboardSessionKind,
    claim_primary: bool,
}

impl Role for DashboardRole {
    type Push = OpenTarget;
    const NAME: &'static str = "dashboard";

    fn register_op(&self) -> DashboardOp {
        DashboardOp::Register {
            session_kind: self.session_kind,
        }
    }

    fn after_register(&self, registered: &Registered) -> Vec<DashboardOp> {
        if self.claim_primary {
            vec![DashboardOp::Claim {
                id: registered.id.clone(),
            }]
        } else {
            Vec::new()
        }
    }

    fn renew_op(&self, id: &str) -> DashboardOp {
        DashboardOp::Renew { id: id.to_string() }
    }
}

/// A session viewer's registration. It names the session the viewer shows,
/// and the daemon delivers the intents decided for that session to it.
#[derive(Debug, Clone)]
pub struct ViewerRole {
    /// Shared with the lease handle, which changes it when the viewer shows
    /// another session, so a re-registration registers the session shown now.
    session_id: Arc<Mutex<String>>,
}

impl ViewerRole {
    fn new(session_id: &str) -> Self {
        Self {
            session_id: Arc::new(Mutex::new(session_id.to_string())),
        }
    }

    fn session_id(&self) -> String {
        lock(&self.session_id).clone()
    }
}

impl Role for ViewerRole {
    type Push = ViewerIntent;
    const NAME: &'static str = "viewer";

    fn register_op(&self) -> DashboardOp {
        DashboardOp::ViewerRegister {
            session_id: self.session_id(),
        }
    }

    fn after_register(&self, _registered: &Registered) -> Vec<DashboardOp> {
        Vec::new()
    }

    fn renew_op(&self, id: &str) -> DashboardOp {
        DashboardOp::ViewerRenew { id: id.to_string() }
    }
}

/// A live registration. Dropping it stops the renewals and closes the
/// connection, which deregisters the process.
pub struct Lease<R: Role> {
    /// What the daemon assigned. A daemon restart assigns a new id when the
    /// process registers again, so this is read through [`Self::current`].
    registered: Arc<Mutex<Registered>>,
    commands: mpsc::UnboundedSender<Command>,
    renewals: tokio::task::JoinHandle<()>,
    /// The pushes the daemon sends, until the holder takes them.
    pushes: Mutex<Option<mpsc::UnboundedReceiver<R::Push>>>,
    role: R,
}

/// A dashboard's registration.
pub type DashboardLease = Lease<DashboardRole>;

/// A session viewer's registration.
pub type ViewerLease = Lease<ViewerRole>;

impl<R: Role> Lease<R> {
    /// The id and title beacon of the current registration.
    pub fn current(&self) -> Registered {
        lock(&self.registered).clone()
    }

    /// The pushes the daemon sends this registration, across
    /// re-registrations. `None` after the first call.
    pub fn take_pushes(&self) -> Option<mpsc::UnboundedReceiver<R::Push>> {
        lock(&self.pushes).take()
    }

    /// Runs one operation on the connection the registration is held on. The
    /// closure receives the current id, because a re-registration changes it.
    async fn send(
        &self,
        build: impl FnOnce(&str) -> DashboardOp + Send + 'static,
    ) -> Result<Vec<u8>, String> {
        let (reply, answer) = oneshot::channel();
        self.commands
            .send(Command {
                build: Box::new(build),
                reply,
            })
            .map_err(|_| LEASE_ENDED.to_string())?;
        answer.await.unwrap_or_else(|_| Err(LEASE_ENDED.to_string()))
    }
}

impl<R: Role> std::fmt::Debug for Lease<R> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Lease")
            .field("registered", &self.current())
            .finish_non_exhaustive()
    }
}

impl<R: Role> Drop for Lease<R> {
    fn drop(&mut self) {
        self.renewals.abort();
    }
}

impl DashboardLease {
    /// The targets the daemon sends this dashboard (`agent-harbor://` links
    /// with `surface=tui`), across re-registrations.
    pub fn take_targets(&self) -> Option<mpsc::UnboundedReceiver<OpenTarget>> {
        self.take_pushes()
    }
}

impl ViewerLease {
    /// The intents decided for the session this viewer shows, across
    /// re-registrations and session changes.
    pub fn take_intents(&self) -> Option<mpsc::UnboundedReceiver<ViewerIntent>> {
        self.take_pushes()
    }

    /// Tells the daemon this viewer now shows `session_id`, so the intents for
    /// that session reach it.
    ///
    /// # Errors
    ///
    /// An invalid session id, a refusal, or a registration that has ended.
    pub async fn show_session(&self, session_id: &str) -> Result<(), String> {
        if !valid_id(session_id) {
            return Err(format!("the session id {session_id:?} is not valid"));
        }
        let shown = session_id.to_string();
        self.send(move |id| DashboardOp::ViewerShow {
            id: id.to_string(),
            session_id: shown,
        })
        .await?;
        // Only a shown session is remembered: a re-registration after this
        // point registers the session the daemon was told about.
        *lock(&self.role.session_id) = session_id.to_string();
        Ok(())
    }

    /// Reports that this viewer has the focus, so it takes the next intent
    /// ahead of the other viewers of its session.
    ///
    /// # Errors
    ///
    /// A refusal, or a registration that has ended.
    pub async fn report_focus(&self) -> Result<(), String> {
        self.send(|id| DashboardOp::ViewerFocus { id: id.to_string() })
            .await
            .map(|_| ())
    }
}

/// A request the handle makes of the actor: build the operation from the
/// current id, send it, and report the reply.
struct Command {
    build: Box<dyn FnOnce(&str) -> DashboardOp + Send>,
    reply: oneshot::Sender<Result<Vec<u8>, String>>,
}

/// The control socket and the role a lease registers with.
struct Session<R: Role> {
    control_sock: PathBuf,
    role: R,
}

impl<R: Role> Session<R> {
    /// Connects, registers and runs the role's follow-up operations, on a new
    /// connection whose pushes go to `pushes`.
    async fn establish(
        &self,
        pushes: &mpsc::UnboundedSender<R::Push>,
    ) -> Result<(LeaseConnection<R::Push>, Registered), String> {
        // `connect_trusted` checks that the listener is owned by this user, so
        // a registration is never handed to another user's socket.
        let stream = ah_ipc::connect_trusted(&self.control_sock)
            .await
            .map_err(|error| format!("cannot connect to the daemon: {error}"))?;
        let mut connection = LeaseConnection::open(stream, pushes.clone());
        let reply = connection.request(&self.role.register_op()).await?;
        let registered: Registered = serde_json::from_slice(&reply)
            .map_err(|error| format!("the registration reply does not decode: {error}"))?;
        for op in self.role.after_register(&registered) {
            connection.request(&op).await?;
        }
        Ok((connection, registered))
    }
}

/// Replies the reader has not matched to a request yet, by request id.
type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<DashboardResponse>>>>;

/// A lease's connection. The daemon writes two kinds of frame on it: replies
/// to this process's requests, and `DashboardPush` frames at any time in
/// between. One reader task reads every frame, hands each reply to the request
/// waiting for it and each push to the holder.
struct LeaseConnection<P> {
    writer: tokio::io::WriteHalf<BoxedIpcStream>,
    pending: Pending,
    reader: tokio::task::JoinHandle<()>,
    next_request_id: u64,
    _pushes: std::marker::PhantomData<fn() -> P>,
}

impl<P: Push> LeaseConnection<P> {
    fn open(stream: BoxedIpcStream, pushes: mpsc::UnboundedSender<P>) -> Self {
        let (mut read_half, writer) = tokio::io::split(stream);
        let pending: Pending = Arc::default();
        let reader_pending = Arc::clone(&pending);
        let reader = tokio::spawn(async move {
            loop {
                let frame = match ControlResponse::read_from(&mut read_half).await {
                    Ok(frame) => frame,
                    // The daemon closed the connection (or went away).
                    Err(_) => break,
                };
                match frame {
                    ControlResponse::Dashboard(reply) => {
                        let waiter = lock(&reader_pending).remove(&reply.request_id);
                        if let Some(waiter) = waiter {
                            let _ = waiter.send(reply);
                        }
                    }
                    ControlResponse::DashboardPush(push) => {
                        // This connection registered one holder, so every push
                        // on it is for that holder. The daemon validated it;
                        // it is checked again here, because the holder acts on it.
                        match serde_json::from_slice::<P>(&push.target_json) {
                            Ok(value) => match value.check() {
                                Ok(()) => {
                                    if pushes.send(value).is_err() {
                                        // The holder stopped listening; keep
                                        // reading replies so the lease lives on.
                                        tracing::debug!("lease push dropped: nobody listens");
                                    }
                                }
                                Err(reason) => {
                                    tracing::warn!(%reason, "lease push with an invalid payload ignored");
                                }
                            },
                            Err(error) => {
                                tracing::warn!(%error, "lease push does not decode; ignored");
                            }
                        }
                    }
                    other => {
                        tracing::debug!(?other, "unexpected frame on the lease connection");
                    }
                }
            }
            // Dropping the waiters wakes every request still waiting, with an
            // error.
            lock(&reader_pending).clear();
        });
        Self {
            writer,
            pending,
            reader,
            next_request_id: 1,
            _pushes: std::marker::PhantomData,
        }
    }

    /// Sends one operation and returns its result JSON, or the refusal.
    async fn request(&mut self, op: &DashboardOp) -> Result<Vec<u8>, String> {
        let request_id = self.next_request_id;
        self.next_request_id += 1;
        let (waiter, reply) = oneshot::channel();
        lock(&self.pending).insert(request_id, waiter);
        if self.reader.is_finished() {
            lock(&self.pending).remove(&request_id);
            return Err("the daemon closed the connection".to_string());
        }
        let written = ControlRequest::Dashboard(DashboardRequest {
            request_id,
            op_json: op.to_json(),
        })
        .write_to(&mut self.writer)
        .await;
        if let Err(error) = written {
            lock(&self.pending).remove(&request_id);
            return Err(format!("write Dashboard: {error}"));
        }
        let reply = match tokio::time::timeout(REPLY_TIMEOUT, reply).await {
            Ok(Ok(reply)) => reply,
            Ok(Err(_)) => return Err("the daemon closed the connection".to_string()),
            Err(_) => {
                lock(&self.pending).remove(&request_id);
                return Err("the daemon did not answer in time".to_string());
            }
        };
        if reply.ok {
            Ok(reply.result_json)
        } else {
            Err(format!(
                "the daemon refused ({}): {}",
                String::from_utf8_lossy(&reply.code),
                String::from_utf8_lossy(&reply.message)
            ))
        }
    }
}

impl<P> Drop for LeaseConnection<P> {
    fn drop(&mut self) {
        self.reader.abort();
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Registers this process as a dashboard with the daemon on `control_sock`,
/// claims primary when `claim_primary`, and keeps the registration alive.
///
/// # Errors
///
/// The reason the first registration failed, for the log. Later failures are
/// logged by the renewal task.
pub async fn register(
    control_sock: &Path,
    session_kind: DashboardSessionKind,
    claim_primary: bool,
) -> Result<DashboardLease, String> {
    spawn_lease(
        control_sock,
        DashboardRole {
            session_kind,
            claim_primary,
        },
    )
    .await
}

/// Registers this process as a session viewer of `session_id` with the daemon
/// on `control_sock`, and keeps the registration alive. The intents decided
/// for the session reach it through [`ViewerLease::take_intents`].
///
/// # Errors
///
/// An invalid session id, or the reason the first registration failed.
pub async fn register_viewer(control_sock: &Path, session_id: &str) -> Result<ViewerLease, String> {
    if !valid_id(session_id) {
        return Err(format!("the session id {session_id:?} is not valid"));
    }
    spawn_lease(control_sock, ViewerRole::new(session_id)).await
}

/// Whether this dashboard has a window on this machine, from its environment:
/// a session reached over SSH (`SSH_CONNECTION`, `SSH_TTY`) is remote, and so
/// is a Linux session with no display server (`DISPLAY`, `WAYLAND_DISPLAY`).
/// `env` reads one variable; the dashboard passes the process environment.
pub fn session_kind_from_env(env: impl Fn(&str) -> Option<String>) -> DashboardSessionKind {
    let set = |key: &str| env(key).is_some_and(|value| !value.is_empty());
    if set("SSH_CONNECTION") || set("SSH_TTY") {
        return DashboardSessionKind::Remote;
    }
    if cfg!(all(unix, not(target_os = "macos"))) && !set("DISPLAY") && !set("WAYLAND_DISPLAY") {
        return DashboardSessionKind::Remote;
    }
    DashboardSessionKind::LocalGui
}

/// Registers with the role's first connection, then starts the actor that
/// keeps it alive.
async fn spawn_lease<R: Role>(control_sock: &Path, role: R) -> Result<Lease<R>, String> {
    let session = Session {
        control_sock: control_sock.to_path_buf(),
        role: role.clone(),
    };
    let (pushes_tx, pushes_rx) = mpsc::unbounded_channel();
    let (connection, registered) = session.establish(&pushes_tx).await?;
    let registered = Arc::new(Mutex::new(registered));
    let (commands_tx, commands_rx) = mpsc::unbounded_channel();
    let renewals = tokio::spawn(keep_alive(
        session,
        connection,
        pushes_tx,
        Arc::clone(&registered),
        commands_rx,
    ));
    Ok(Lease {
        registered,
        commands: commands_tx,
        renewals,
        pushes: Mutex::new(Some(pushes_rx)),
        role,
    })
}

/// Serves the lease until the handle is dropped: renews on the timer, runs
/// the handle's requests, and registers again when a renewal fails.
async fn keep_alive<R: Role>(
    session: Session<R>,
    mut connection: LeaseConnection<R::Push>,
    pushes: mpsc::UnboundedSender<R::Push>,
    registered: Arc<Mutex<Registered>>,
    mut commands: mpsc::UnboundedReceiver<Command>,
) {
    let interval = Duration::from_millis(LEASE_RENEW_INTERVAL_MS);
    let mut renew = tokio::time::interval_at(tokio::time::Instant::now() + interval, interval);
    loop {
        tokio::select! {
            _ = renew.tick() => {
                let id = lock(&registered).id.clone();
                if let Err(reason) = connection.request(&session.role.renew_op(&id)).await {
                    tracing::warn!(dashboard = %id, %reason, "{} lease renewal failed; registering again", R::NAME);
                    connection = reregister(&session, &pushes, &registered, &mut commands).await;
                }
            }
            Some(command) = commands.recv() => {
                let Command { build, reply } = command;
                let id = lock(&registered).id.clone();
                let answer = connection.request(&build(&id)).await;
                let _ = reply.send(answer);
            }
        }
    }
}

/// Registers again on a new connection, retrying at the lease's renewal
/// interval until the daemon is back. Requests that arrive meanwhile are
/// refused, since no connection holds the registration.
async fn reregister<R: Role>(
    session: &Session<R>,
    pushes: &mpsc::UnboundedSender<R::Push>,
    registered: &Mutex<Registered>,
    commands: &mut mpsc::UnboundedReceiver<Command>,
) -> LeaseConnection<R::Push> {
    let interval = Duration::from_millis(LEASE_RENEW_INTERVAL_MS);
    loop {
        match session.establish(pushes).await {
            Ok((fresh, now_registered)) => {
                tracing::info!(dashboard = %now_registered.id, "{} registered again", R::NAME);
                *lock(registered) = now_registered;
                return fresh;
            }
            Err(reason) => {
                tracing::debug!(%reason, "{} registration retry failed", R::NAME);
                tokio::select! {
                    () = tokio::time::sleep(interval) => {}
                    Some(command) = commands.recv() => {
                        let _ = command.reply.send(Err("the daemon is not reachable".to_string()));
                    }
                }
            }
        }
    }
}

/// Asks the daemon on `control_sock` to deliver `target` to the user's primary
/// dashboard (the sending side: `ah tui open`, which the link handler runs).
///
/// No daemon running means no dashboard is registered, so an unreachable
/// socket is [`OpenOutcome::NoPrimary`], not an error: the handler never starts
/// a daemon just to learn that no dashboard exists.
///
/// # Errors
///
/// A refusal (an invalid target, a busy dashboard, an unattested caller) or a
/// broken connection, as a message.
pub async fn open_on_primary(
    control_sock: &Path,
    target: OpenTarget,
) -> Result<OpenOutcome, String> {
    target.validate()?;
    let mut stream = match ah_ipc::connect_trusted(control_sock).await {
        Ok(stream) => stream,
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
            ) =>
        {
            return Ok(OpenOutcome::NoPrimary);
        }
        Err(error) => return Err(format!("cannot connect to the daemon: {error}")),
    };
    let reply =
        ah_server::rpc::client::dashboard_on_stream(&mut stream, 1, &DashboardOp::Open { target })
            .await?;
    if !reply.ok {
        return Err(format!(
            "the daemon refused ({}): {}",
            String::from_utf8_lossy(&reply.code),
            String::from_utf8_lossy(&reply.message)
        ));
    }
    serde_json::from_slice(&reply.result_json)
        .map_err(|error| format!("the daemon's answer does not decode: {error}"))
}

/// Asks the daemon on `control_sock` to deliver a decided `intent` for
/// `session_id` to its live viewers (the sending side: the link handler, after
/// the intent is decided).
///
/// The answer is [`DeliverOutcome::Delivered`] when a viewer took it, and
/// [`DeliverOutcome::NoViewer`] when none did, including when no daemon runs.
/// The caller then opens the task page with the popup in the app (the defined
/// fallback, `specs/Intents.md` § "Open a session popup").
///
/// # Errors
///
/// An invalid intent, a refusal (an unattested caller, a busy viewer set) or a
/// broken connection, as a message.
pub async fn deliver_to_viewers(
    control_sock: &Path,
    session_id: &str,
    intent: ViewerIntent,
) -> Result<DeliverOutcome, String> {
    intent.validate()?;
    if !valid_id(session_id) {
        return Err(format!("the session id {session_id:?} is not valid"));
    }
    let mut stream = match ah_ipc::connect_trusted(control_sock).await {
        Ok(stream) => stream,
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
            ) =>
        {
            return Ok(DeliverOutcome::NoViewer);
        }
        Err(error) => return Err(format!("cannot connect to the daemon: {error}")),
    };
    let reply = ah_server::rpc::client::dashboard_on_stream(
        &mut stream,
        1,
        &DashboardOp::Deliver {
            session_id: session_id.to_string(),
            intent,
        },
    )
    .await?;
    if !reply.ok {
        return Err(format!(
            "the daemon refused ({}): {}",
            String::from_utf8_lossy(&reply.code),
            String::from_utf8_lossy(&reply.message)
        ));
    }
    serde_json::from_slice(&reply.result_json)
        .map_err(|error| format!("the daemon's answer does not decode: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env_of<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |key| pairs.iter().find(|(name, _)| *name == key).map(|(_, value)| value.to_string())
    }

    #[test]
    fn an_ssh_session_is_remote() {
        assert_eq!(
            session_kind_from_env(env_of(&[
                ("SSH_CONNECTION", "10.0.0.1 5000 10.0.0.2 22"),
                ("DISPLAY", ":0"),
            ])),
            DashboardSessionKind::Remote
        );
        assert_eq!(
            session_kind_from_env(env_of(&[("SSH_TTY", "/dev/pts/3")])),
            DashboardSessionKind::Remote
        );
    }

    #[test]
    fn an_empty_ssh_variable_does_not_count() {
        assert_eq!(
            session_kind_from_env(env_of(&[("SSH_CONNECTION", ""), ("DISPLAY", ":0")])),
            DashboardSessionKind::LocalGui
        );
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn a_linux_session_needs_a_display_server_to_be_local() {
        assert_eq!(
            session_kind_from_env(env_of(&[])),
            DashboardSessionKind::Remote
        );
        assert_eq!(
            session_kind_from_env(env_of(&[("WAYLAND_DISPLAY", "wayland-1")])),
            DashboardSessionKind::LocalGui
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_mac_session_without_ssh_is_local() {
        assert_eq!(
            session_kind_from_env(env_of(&[])),
            DashboardSessionKind::LocalGui
        );
    }

    #[test]
    fn a_viewer_registers_the_session_it_shows() {
        let role = ViewerRole::new("S1");
        assert_eq!(
            role.register_op(),
            DashboardOp::ViewerRegister {
                session_id: "S1".to_string()
            }
        );
        *lock(&role.session_id) = "S2".to_string();
        assert_eq!(
            role.register_op(),
            DashboardOp::ViewerRegister {
                session_id: "S2".to_string()
            }
        );
    }

    #[test]
    fn only_a_claiming_dashboard_claims() {
        let registered = Registered {
            id: "d1".to_string(),
            title_beacon: "ah:d1".to_string(),
        };
        let claiming = DashboardRole {
            session_kind: DashboardSessionKind::LocalGui,
            claim_primary: true,
        };
        let plain = DashboardRole {
            claim_primary: false,
            ..claiming.clone()
        };
        assert_eq!(
            claiming.after_register(&registered),
            vec![DashboardOp::Claim {
                id: "d1".to_string()
            }]
        );
        assert!(plain.after_register(&registered).is_empty());
    }

    #[tokio::test]
    async fn with_no_daemon_the_intent_has_no_viewer() {
        let dir = tempfile::tempdir().expect("a socket directory");
        let outcome = deliver_to_viewers(
            &dir.path().join("absent.sock"),
            "S1",
            ViewerIntent::Popup {
                popup: ah_core::dashboard_wire::ViewerPopup::Cost,
            },
        )
        .await;
        assert_eq!(outcome, Ok(DeliverOutcome::NoViewer));
    }

    #[test]
    fn a_viewer_registration_refuses_an_invalid_session_id() {
        let runtime = tokio::runtime::Builder::new_current_thread().build().expect("a runtime");
        let refused = runtime.block_on(register_viewer(Path::new("/nonexistent"), "bad id"));
        assert!(refused.is_err());
    }
}
