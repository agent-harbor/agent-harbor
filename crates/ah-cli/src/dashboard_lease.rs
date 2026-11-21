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
//! Registration is a convenience for `surface=tui` links, not something the
//! dashboard needs to work: when the daemon cannot be reached or refuses, the
//! dashboard runs unregistered and the reason is logged.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_core::dashboard_wire::{
    DashboardOp, DashboardSessionKind, LEASE_RENEW_INTERVAL_MS, Registered,
};
use ah_ipc::BoxedIpcStream;

/// A live registration. Dropping it stops the renewals and closes the
/// connection, which deregisters the dashboard.
#[derive(Debug)]
pub struct DashboardLease {
    /// What the daemon assigned. A daemon restart assigns a new id when the
    /// dashboard registers again, so this is read through [`Self::current`].
    registered: Arc<Mutex<Registered>>,
    renewals: tokio::task::JoinHandle<()>,
}

impl DashboardLease {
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
    /// Connects, registers and (when asked) claims, on a new connection.
    async fn register(&self) -> Result<(BoxedIpcStream, Registered), String> {
        // `connect_trusted` checks that the listener is owned by this user, so
        // a registration is never handed to another user's socket.
        let mut stream = ah_ipc::connect_trusted(&self.control_sock)
            .await
            .map_err(|error| format!("cannot connect to the daemon: {error}"))?;
        let reply = send(
            &mut stream,
            1,
            &DashboardOp::Register {
                session_kind: self.session_kind,
            },
        )
        .await?;
        let registered: Registered = serde_json::from_slice(&reply)
            .map_err(|error| format!("the registration reply does not decode: {error}"))?;
        if self.claim_primary {
            send(
                &mut stream,
                2,
                &DashboardOp::Claim {
                    id: registered.id.clone(),
                },
            )
            .await?;
        }
        Ok((stream, registered))
    }
}

/// Registers this process as a dashboard with the daemon on `control_sock`,
/// claims primary when `claim_primary`, and keeps the registration alive:
/// it renews the lease every [`LEASE_RENEW_INTERVAL_MS`], and when a renewal
/// fails (the daemon restarted, and its registry with it) it registers again
/// on a new connection, retrying at the same interval.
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
    let (stream, registered) = request.register().await?;
    let registered = Arc::new(Mutex::new(registered));
    let renewals = tokio::spawn(keep_alive(request, stream, Arc::clone(&registered)));
    Ok(DashboardLease {
        registered,
        renewals,
    })
}

/// Renews on `stream` until a renewal fails, then registers again.
async fn keep_alive(
    request: Request,
    mut stream: BoxedIpcStream,
    registered: Arc<Mutex<Registered>>,
) {
    let interval = Duration::from_millis(LEASE_RENEW_INTERVAL_MS);
    let mut request_id = 3;
    loop {
        tokio::time::sleep(interval).await;
        let id = registered.lock().unwrap_or_else(std::sync::PoisonError::into_inner).id.clone();
        let renewed = send(
            &mut stream,
            request_id,
            &DashboardOp::Renew { id: id.clone() },
        )
        .await;
        request_id += 1;
        let Err(reason) = renewed else {
            continue;
        };
        tracing::warn!(dashboard = %id, %reason, "dashboard lease renewal failed; registering again");
        // Re-register until the daemon is back. Each attempt is a new
        // connection; the old one is dropped, which deregisters whatever the
        // daemon still held under it.
        loop {
            match request.register().await {
                Ok((fresh, now_registered)) => {
                    tracing::info!(dashboard = %now_registered.id, "dashboard registered again");
                    stream = fresh;
                    request_id = 3;
                    *registered.lock().unwrap_or_else(std::sync::PoisonError::into_inner) =
                        now_registered;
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

/// Sends one operation and returns its result JSON, or the refusal.
async fn send(
    stream: &mut BoxedIpcStream,
    request_id: u64,
    op: &DashboardOp,
) -> Result<Vec<u8>, String> {
    let reply = ah_server::rpc::client::dashboard_on_stream(stream, request_id, op).await?;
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
