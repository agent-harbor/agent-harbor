// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A TUI dashboard's registration with the user's daemon (M11, AUL-AREQ2;
//! `specs/Handling-AH-URL-Scheme.md` § "The primary dashboard").
//!
//! The dashboard opens a control connection of its own, registers on it, and
//! keeps it open while it runs, renewing its ten-second lease every
//! [`LEASE_RENEW_INTERVAL_MS`]. The daemon takes the dashboard's pid from that
//! connection and removes the registration when it closes, so this process
//! exiting, however it exits, ends its registration. With `ah tui --primary`
//! the dashboard also claims primary. After a daemon restart (whose registry
//! starts empty) the dashboard registers again, and claims again.
//!
//! The daemon sends the targets of `surface=tui` links on the same
//! connection, between its replies; [`DashboardLease::take_targets`] yields
//! them, already validated.
//!
//! Registration is a convenience for `surface=tui` links, not something the
//! dashboard needs to work: when the daemon cannot be reached or refuses, the
//! dashboard runs unregistered and the reason is logged.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_core::control_plane_wire::{
    ControlRequest, ControlResponse, DashboardRequest, DashboardResponse,
};
use ah_core::dashboard_wire::{
    DashboardOp, DashboardSessionKind, LEASE_RENEW_INTERVAL_MS, OpenOutcome, OpenTarget, Registered,
};
use ah_ipc::BoxedIpcStream;
use tokio::sync::{mpsc, oneshot};

/// A live registration. Dropping it stops the renewals and closes the
/// connection, which deregisters the dashboard.
#[derive(Debug)]
pub struct DashboardLease {
    /// What the daemon assigned. A daemon restart assigns a new id when the
    /// dashboard registers again, so this is read through [`Self::current`].
    registered: Arc<Mutex<Registered>>,
    renewals: tokio::task::JoinHandle<()>,
    /// The targets the daemon sends, until the dashboard takes them.
    targets: Mutex<Option<mpsc::UnboundedReceiver<OpenTarget>>>,
}

impl DashboardLease {
    /// The targets the daemon sends this dashboard (`agent-harbor://` links
    /// with `surface=tui`), across re-registrations. `None` after the first
    /// call.
    pub fn take_targets(&self) -> Option<mpsc::UnboundedReceiver<OpenTarget>> {
        lock(&self.targets).take()
    }

    /// The id and title beacon of the current registration.
    pub fn current(&self) -> Registered {
        self.registered
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

impl Drop for DashboardLease {
    fn drop(&mut self) {
        self.renewals.abort();
    }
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

/// What a dashboard asks of the daemon, kept so it can ask again after a
/// daemon restart.
#[derive(Debug, Clone)]
struct Request {
    control_sock: PathBuf,
    session_kind: DashboardSessionKind,
    claim_primary: bool,
}

impl Request {
    /// Connects, registers and (when asked) claims, on a new connection whose
    /// pushes go to `targets`.
    async fn register(
        &self,
        targets: &mpsc::UnboundedSender<OpenTarget>,
    ) -> Result<(LeaseConnection, Registered), String> {
        // `connect_trusted` checks that the listener is owned by this user, so
        // a registration is never handed to another user's socket.
        let stream = ah_ipc::connect_trusted(&self.control_sock)
            .await
            .map_err(|error| format!("cannot connect to the daemon: {error}"))?;
        let mut connection = LeaseConnection::open(stream, targets.clone());
        let reply = connection
            .request(&DashboardOp::Register {
                session_kind: self.session_kind,
            })
            .await?;
        let registered: Registered = serde_json::from_slice(&reply)
            .map_err(|error| format!("the registration reply does not decode: {error}"))?;
        if self.claim_primary {
            connection
                .request(&DashboardOp::Claim {
                    id: registered.id.clone(),
                })
                .await?;
        }
        Ok((connection, registered))
    }
}

/// How long a renewal or registration may wait for its reply.
const REPLY_TIMEOUT: Duration = Duration::from_secs(10);

/// Replies the reader has not matched to a request yet, by request id.
type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<DashboardResponse>>>>;

/// A dashboard's registration connection. The daemon writes two kinds of
/// frame on it: replies to this dashboard's requests, and `DashboardPush`
/// frames (targets to show) at any time in between. One reader task reads
/// every frame, hands each reply to the request waiting for it and each
/// target to the dashboard.
struct LeaseConnection {
    writer: tokio::io::WriteHalf<BoxedIpcStream>,
    pending: Pending,
    reader: tokio::task::JoinHandle<()>,
    next_request_id: u64,
}

impl LeaseConnection {
    fn open(stream: BoxedIpcStream, targets: mpsc::UnboundedSender<OpenTarget>) -> Self {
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
                        // This connection registered one dashboard, so every
                        // push on it is for this dashboard. The daemon already
                        // validated the target; it is checked again here,
                        // because the dashboard acts on it.
                        match serde_json::from_slice::<OpenTarget>(&push.target_json) {
                            Ok(target) if target.validate().is_ok() => {
                                if targets.send(target).is_err() {
                                    // The dashboard stopped listening; keep
                                    // reading replies so the lease lives on.
                                    tracing::debug!("dashboard target dropped: nobody listens");
                                }
                            }
                            Ok(target) => {
                                tracing::warn!(
                                    ?target,
                                    "dashboard push with an invalid target ignored"
                                );
                            }
                            Err(error) => {
                                tracing::warn!(%error, "dashboard push does not decode; ignored");
                            }
                        }
                    }
                    other => {
                        tracing::debug!(?other, "unexpected frame on the dashboard connection");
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
            return Err("the daemon closed the dashboard connection".to_string());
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
            Ok(Err(_)) => return Err("the daemon closed the dashboard connection".to_string()),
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

impl Drop for LeaseConnection {
    fn drop(&mut self) {
        self.reader.abort();
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Registers this process as a dashboard with the daemon on `control_sock`,
/// claims primary when `claim_primary`, and keeps the registration alive:
/// it renews the lease every [`LEASE_RENEW_INTERVAL_MS`], and when a renewal
/// fails (the daemon restarted, and its registry with it) it registers again
/// on a new connection, retrying at the same interval. The targets the daemon
/// sends this dashboard are read from [`DashboardLease::take_targets`].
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
    let request = Request {
        control_sock: control_sock.to_path_buf(),
        session_kind,
        claim_primary,
    };
    let (targets_tx, targets_rx) = mpsc::unbounded_channel();
    let (connection, registered) = request.register(&targets_tx).await?;
    let registered = Arc::new(Mutex::new(registered));
    let renewals = tokio::spawn(keep_alive(
        request,
        connection,
        targets_tx,
        Arc::clone(&registered),
    ));
    Ok(DashboardLease {
        registered,
        renewals,
        targets: Mutex::new(Some(targets_rx)),
    })
}

/// Renews on `connection` until a renewal fails, then registers again.
async fn keep_alive(
    request: Request,
    mut connection: LeaseConnection,
    targets: mpsc::UnboundedSender<OpenTarget>,
    registered: Arc<Mutex<Registered>>,
) {
    let interval = Duration::from_millis(LEASE_RENEW_INTERVAL_MS);
    loop {
        tokio::time::sleep(interval).await;
        let id = lock(&registered).id.clone();
        let Err(reason) = connection.request(&DashboardOp::Renew { id: id.clone() }).await else {
            continue;
        };
        tracing::warn!(dashboard = %id, %reason, "dashboard lease renewal failed; registering again");
        // Re-register until the daemon is back. Each attempt is a new
        // connection; the old one is dropped, which deregisters whatever the
        // daemon still held under it.
        loop {
            match request.register(&targets).await {
                Ok((fresh, now_registered)) => {
                    tracing::info!(dashboard = %now_registered.id, "dashboard registered again");
                    connection = fresh;
                    *lock(&registered) = now_registered;
                    break;
                }
                Err(reason) => {
                    tracing::debug!(%reason, "dashboard registration retry failed");
                    tokio::time::sleep(interval).await;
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
}
