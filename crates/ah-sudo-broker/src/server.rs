// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The broker server: listen on a Unix socket, verify each peer, evaluate the
//! M0 policy engine, and run allowlisted commands under `sudo -n` with the
//! client's passed stdio FDs.
//!
//! M1 scope: allowlist fast-path (no prompt) and deny (exit 126) for
//! non-allowlisted commands when dynamic requests are disabled. Dynamic
//! approval-bus escalation is M2.

use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::arming::{self, Keepalive};
use crate::transport::{
    BrokerRequest, BrokerResponse, FD_COUNT, close_fds, peer_identity, recv_request_with_fds,
    send_response,
};
use crate::{ElevationKind, PolicyEngine, PolicyOutcome};

/// Configuration for a broker server instance.
pub struct BrokerConfig {
    /// Path to bind the Unix listening socket (mode forced to 0600).
    pub socket_path: PathBuf,
    /// Optional ready-file written with the broker pid once listening.
    pub ready_file: Option<PathBuf>,
    /// Comma-separated allowlist (M0 `PolicyEngine` semantics).
    pub allowed_commands: String,
    /// Whether dynamic requests are enabled (M1: only affects deny vs. the
    /// not-yet-implemented escalate path; escalate is treated as deny here).
    pub allow_dynamic: bool,
    /// Keepalive interval for `sudo -n -v`.
    pub keepalive_secs: u64,
}

impl BrokerConfig {
    /// Build with the default keepalive interval.
    pub fn new(socket_path: PathBuf, allowed_commands: String, allow_dynamic: bool) -> Self {
        Self {
            socket_path,
            ready_file: None,
            allowed_commands,
            allow_dynamic,
            keepalive_secs: arming::DEFAULT_KEEPALIVE_SECS,
        }
    }
}

/// A running broker. Owns the listener, the policy engine, and the keepalive
/// task. Disarms (`sudo -k`) and removes the socket on drop.
pub struct Broker {
    listener: UnixListener,
    socket_path: PathBuf,
    ready_file: Option<PathBuf>,
    engine: Arc<PolicyEngine>,
    stop: Arc<AtomicBool>,
    expired: Arc<AtomicBool>,
    keepalive: Option<Keepalive>,
}

impl Broker {
    /// Bind the socket, validate the sudo credential (`sudo -v`), start the
    /// keepalive task, and write the ready-file. Fails closed: if `sudo -v`
    /// fails, the broker does not start.
    pub fn bind(config: BrokerConfig) -> std::io::Result<Self> {
        let engine = PolicyEngine::new(&config.allowed_commands, config.allow_dynamic)
            .map_err(|e| std::io::Error::other(format!("invalid allowlist: {e}")))?;

        // Prepare the socket path: ensure parent dir (0700) and remove stale.
        if let Some(parent) = config.socket_path.parent() {
            std::fs::create_dir_all(parent)?;
            let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
        }
        if config.socket_path.exists() {
            std::fs::remove_file(&config.socket_path)?;
        }

        // Validate/cache the session credential before accepting any client.
        arming::validate_sudo()?;

        let listener = UnixListener::bind(&config.socket_path)?;
        std::fs::set_permissions(&config.socket_path, std::fs::Permissions::from_mode(0o600))?;

        let stop = Arc::new(AtomicBool::new(false));
        let expired = Arc::new(AtomicBool::new(false));
        let keepalive = Keepalive::spawn(
            Duration::from_secs(config.keepalive_secs.max(1)),
            Arc::clone(&expired),
            arming::refresh_sudo,
        );

        if let Some(ready) = &config.ready_file {
            std::fs::write(ready, format!("{}\n", std::process::id()))?;
        }

        Ok(Self {
            listener,
            socket_path: config.socket_path,
            ready_file: config.ready_file,
            engine: Arc::new(engine),
            stop,
            expired,
            keepalive: Some(keepalive),
        })
    }

    /// The bound socket path (useful for tests / env export).
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    /// A shareable stop flag; set it from a signal handler to end `serve`.
    pub fn stop_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.stop)
    }

    /// Serve connections until the stop flag is set or the credential expires.
    /// Each connection is handled on its own thread.
    pub fn serve(&self) -> std::io::Result<()> {
        self.listener.set_nonblocking(true)?;
        while !self.stop.load(Ordering::Relaxed) && !self.expired.load(Ordering::Relaxed) {
            match self.listener.accept() {
                Ok((stream, _addr)) => {
                    let engine = Arc::clone(&self.engine);
                    std::thread::spawn(move || {
                        handle_connection(stream, &engine);
                    });
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }
}

impl Drop for Broker {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(ka) = self.keepalive.take() {
            ka.stop();
        }
        // Disarm: drop the cached sudo timestamp.
        arming::invalidate_sudo();
        let _ = std::fs::remove_file(&self.socket_path);
        if let Some(ready) = &self.ready_file {
            let _ = std::fs::remove_file(ready);
        }
    }
}

/// Handle a single shim connection: capture peer creds, receive the request +
/// FDs, evaluate policy, and run-or-deny. Always sends exactly one response.
pub fn handle_connection(mut stream: UnixStream, engine: &PolicyEngine) {
    // Capture verified peer credentials BEFORE any read.
    let peer = peer_identity(&stream);

    let (request, fds) = match recv_request_with_fds(&stream) {
        Ok(v) => v,
        Err(e) => {
            let _ = send_response(&mut stream, &BrokerResponse::broker_error(e.to_string()));
            return;
        }
    };

    let resp = evaluate_and_run(engine, &request, &peer, &fds);
    close_fds(&fds);
    let _ = send_response(&mut stream, &resp);
}

/// Core decision + execution path, factored out so tests can drive it directly.
fn evaluate_and_run(
    engine: &PolicyEngine,
    request: &BrokerRequest,
    peer: &crate::PeerIdentity,
    fds: &[std::os::unix::io::RawFd],
) -> BrokerResponse {
    if fds.len() < FD_COUNT {
        return BrokerResponse::broker_error("client did not pass stdin/stdout/stderr");
    }
    if request.args.is_empty() {
        return BrokerResponse::denied("no command supplied to sudo");
    }

    // Normalize + evaluate against the M0 policy engine.
    let cwd = PathBuf::from(&request.cwd);
    let (inv, outcome) = match engine.check(ElevationKind::Sudo, &request.args, cwd, peer.clone()) {
        Ok(v) => v,
        Err(e) => {
            // Parse errors (rejected front-end flags, no command) are denials.
            return BrokerResponse::denied(format!("sudo denied by policy: {e}"));
        }
    };

    match outcome {
        PolicyOutcome::Allow { .. } => {
            // Allowlist fast-path: run with no prompt under `sudo -n`.
            match arming::run_approved(
                &inv.program,
                &inv.argv,
                &inv.run_as,
                Some(&request.cwd),
                fds,
            ) {
                Ok(code) => BrokerResponse {
                    status: code,
                    error: None,
                },
                Err(e) => BrokerResponse::broker_error(format!("broker failed to run sudo: {e}")),
            }
        }
        PolicyOutcome::Escalate { reason } => {
            // M1: dynamic escalation (approval bus) is M2. Until then a
            // would-be-escalated command is denied with the policy message.
            BrokerResponse::denied(format!(
                "sudo denied by policy: {}",
                reason.deny_message(engine.allow_dynamic())
            ))
        }
        PolicyOutcome::Deny { reason } => BrokerResponse::denied(format!(
            "sudo denied by policy: {}",
            reason.deny_message(engine.allow_dynamic())
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::PeerIdentity;

    fn verified_peer() -> PeerIdentity {
        PeerIdentity {
            uid: Some(1000),
            gid: Some(1000),
            sid: None,
        }
    }

    fn unverified_peer() -> PeerIdentity {
        PeerIdentity {
            uid: None,
            gid: None,
            sid: None,
        }
    }

    fn req(args: &[&str]) -> BrokerRequest {
        BrokerRequest {
            args: args.iter().map(|s| s.to_string()).collect(),
            cwd: "/tmp".to_string(),
        }
    }

    // A request from a peer whose credentials could not be verified must be
    // denied — we exercise the real evaluate path (no faking of is_verified).
    #[test]
    fn test_broker_rejects_unverified_peer() {
        let engine = PolicyEngine::new("echo *", false).unwrap();
        // Three dummy FDs so we don't trip the "missing stdio" guard first;
        // /dev/null opened three times.
        let fds = open_devnull_fds();
        let resp = evaluate_and_run(
            &engine,
            &req(&["sudo", "echo", "hi"]),
            &unverified_peer(),
            &fds,
        );
        close_fds(&fds);
        assert_eq!(resp.status, 126, "unverified peer must be denied with 126");
        let msg = resp.error.unwrap_or_default();
        assert!(
            msg.contains("identity could not be verified"),
            "deny message should cite peer verification, got: {msg}"
        );
    }

    #[test]
    fn test_missing_stdio_is_broker_error() {
        let engine = PolicyEngine::new("echo *", false).unwrap();
        let resp = evaluate_and_run(
            &engine,
            &req(&["sudo", "echo", "hi"]),
            &verified_peer(),
            &[],
        );
        assert_eq!(resp.status, 1);
        assert!(resp.error.unwrap().contains("stdin/stdout/stderr"));
    }

    #[test]
    fn test_unlisted_denied_with_126_when_no_dynamic() {
        let engine = PolicyEngine::new("echo *", false).unwrap();
        let fds = open_devnull_fds();
        let resp = evaluate_and_run(
            &engine,
            &req(&["sudo", "rm", "-rf", "/"]),
            &verified_peer(),
            &fds,
        );
        close_fds(&fds);
        assert_eq!(resp.status, 126);
        assert!(resp.error.unwrap().contains("denied by policy"));
    }

    fn open_devnull_fds() -> Vec<std::os::unix::io::RawFd> {
        (0..3)
            .map(|_| {
                let f = std::fs::File::open("/dev/null").unwrap();
                use std::os::unix::io::IntoRawFd;
                f.into_raw_fd()
            })
            .collect()
    }
}
