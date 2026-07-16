// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Unix-domain-socket transport for the per-session sudo broker.
//!
//! This is the Rust port of the `~/dotfiles/bin/ai-sudo-broker` wire protocol.
//! The shim (client) connects to the broker's socket, sends a one-line JSON
//! request (`argv` + `cwd`) and attaches its stdin/stdout/stderr file
//! descriptors via `SCM_RIGHTS`. The broker captures the peer's credentials
//! (`SO_PEERCRED` on Linux, `getpeereid(2)` on macOS), runs policy, executes
//! the command with the passed FDs, and replies with a one-line JSON response
//! carrying the exit status (and an optional error string).
//!
//! The FD-passing technique mirrors `ah-fs-snapshots-daemon`'s client/server
//! (`sendmsg`/`recvmsg` + `ControlMessage::ScmRights`).

// The wire types (`BrokerRequest`, `BrokerResponse`, `FD_COUNT`) are pure
// serde structs shared between the Unix-socket transport (this module's
// unix-only helpers below) and the Windows named-pipe transport
// (`crate::win_transport`). The unix-only imports/helpers are gated per-item
// so the type surface stays cross-platform.
use serde::{Deserialize, Serialize};
#[cfg(unix)]
use std::io::{IoSlice, IoSliceMut, Read, Write};
#[cfg(unix)]
use std::os::unix::io::{AsRawFd, RawFd};
#[cfg(unix)]
use std::os::unix::net::UnixStream;

#[cfg(unix)]
use crate::PeerIdentity;

/// Upper bound on a request line (defends against an unbounded peer).
#[cfg(unix)]
const MAX_REQUEST_BYTES: usize = 256 * 1024;
/// Upper bound on a response line.
#[cfg(unix)]
const MAX_RESPONSE_BYTES: usize = 64 * 1024;
/// The shim always passes exactly stdin/stdout/stderr.
pub const FD_COUNT: usize = 3;

/// A request from the shim: the raw front-end argv plus the requester's cwd.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrokerRequest {
    /// The full front-end argv as the agent wrote it (argv[0] == "sudo").
    pub args: Vec<String>,
    /// The requester's working directory.
    pub cwd: String,
    /// Optional human-supplied reason, set by `ah agent request-sudo --reason`
    /// (M3). The PATH shim leaves this `None`; it is surfaced in the approval
    /// request when present. Defaulted so older shims remain wire-compatible.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// When `true`, the broker evaluates policy + approval but does NOT run the
    /// command: an approval merely *grants* permission (recorded as a
    /// session-scoped allow) so a subsequent `sudo <cmd>` via the PATH shim runs
    /// without prompting. This is the `ah agent request-sudo` path (M3). The
    /// PATH shim leaves this `false` (the default), so it both checks policy and
    /// runs the command. Defaulted so older shims remain wire-compatible.
    #[serde(default, skip_serializing_if = "is_false")]
    pub grant_only: bool,
}

/// Serde helper: skip serializing `grant_only` when it is the default (`false`),
/// keeping the wire shape identical to the M1/M2 PATH-shim request.
fn is_false(b: &bool) -> bool {
    !*b
}

/// A request to open egress to a network **domain**, carried over the SAME
/// broker socket as sudo requests (distinguished by [`RequestKind`]). Unlike a
/// sudo request it passes **no** file descriptors: it grants egress, it never
/// runs a command.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DomainRequest {
    /// The fully-qualified hostname (or `*.suffix` wildcard) to request.
    pub host: String,
    /// A specific human-facing justification shown in the approval prompt.
    pub reason: String,
    /// The requester's working directory.
    pub cwd: String,
}

/// The tagged request the shim/client sends over the one broker socket. The
/// discriminant lets a single socket carry both the sudo vertical (which passes
/// stdio FDs and runs a command) and the egress/domain vertical (which passes no
/// FDs and grants egress). This is the consolidation that replaced the separate
/// `AH_NET_REQUEST_SOCKET` egress socket: one guest↔host request channel.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RequestKind {
    /// A privileged-command request (the M1..M7 sudo path). Carries stdio FDs.
    Sudo(BrokerRequest),
    /// A network-domain egress request (`ah agent request-domain`). No FDs.
    Domain(DomainRequest),
}

/// The broker's reply: the resulting exit status and an optional message that
/// the shim prints on stderr (used for policy denials and broker errors). The
/// optional `granted` field is set for domain responses (whether egress opened);
/// it stays `None` for sudo responses so the sudo wire shape is unchanged.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct BrokerResponse {
    /// Process exit status to propagate to the agent.
    pub status: i32,
    /// Optional human-readable message printed to the agent's stderr.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// For a domain (egress) response: whether egress was granted. `None` for a
    /// sudo response (the shim reads `status`/`error` there).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub granted: Option<bool>,
}

impl BrokerResponse {
    /// A denial response: POSIX 126 ("command found but not executable as
    /// requested") with a one-line policy message.
    pub fn denied(message: impl Into<String>) -> Self {
        Self {
            status: 126,
            error: Some(message.into()),
            granted: None,
        }
    }

    /// A broker-internal-failure response (fail-closed: never run on error).
    pub fn broker_error(message: impl Into<String>) -> Self {
        Self {
            status: 1,
            error: Some(message.into()),
            granted: None,
        }
    }

    /// A domain-egress GRANT response: exit 0, `granted = true`, with a
    /// human-readable note on the message channel.
    pub fn domain_granted(message: impl Into<String>) -> Self {
        Self {
            status: 0,
            error: Some(message.into()),
            granted: Some(true),
        }
    }

    /// A domain-egress DENY response (fail-closed default for any error): exit 1,
    /// `granted = false`, with a human-readable reason.
    pub fn domain_denied(message: impl Into<String>) -> Self {
        Self {
            status: 1,
            error: Some(message.into()),
            granted: Some(false),
        }
    }
}

// Everything below here uses `UnixStream` / `SCM_RIGHTS` / `nix::sys` and is
// therefore unix-only. The wire types (`BrokerRequest`, `BrokerResponse`,
// `FD_COUNT`) above stay cross-platform because `win_transport` reuses them.

/// Send a one-line JSON [`RequestKind`] and attach `fds` via `SCM_RIGHTS`.
///
/// A sudo request passes exactly stdin/stdout/stderr; a domain request passes
/// `&[]` (no control message is sent when `fds` is empty).
#[cfg(unix)]
pub fn send_request_with_fds(
    stream: &UnixStream,
    req: &RequestKind,
    fds: &[RawFd],
) -> std::io::Result<()> {
    use nix::sys::socket::{ControlMessage, MsgFlags, sendmsg};

    let mut line = serde_json::to_vec(req)?;
    line.push(b'\n');
    let iov = [IoSlice::new(&line)];
    if fds.is_empty() {
        // Domain requests carry no FDs — send without an SCM_RIGHTS cmsg.
        retry_transient_sendmsg(|| {
            sendmsg::<()>(stream.as_raw_fd(), &iov, &[], MsgFlags::empty(), None)
        })
    } else {
        let cmsg = ControlMessage::ScmRights(fds);
        retry_transient_sendmsg(|| {
            sendmsg::<()>(stream.as_raw_fd(), &iov, &[cmsg], MsgFlags::empty(), None)
        })
    }
}

#[cfg(unix)]
fn retry_transient_sendmsg(
    mut send_once: impl FnMut() -> Result<usize, nix::errno::Errno>,
) -> std::io::Result<()> {
    use nix::errno::Errno;

    for attempt in 0..50 {
        match send_once() {
            Ok(_) => return Ok(()),
            Err(Errno::EINTR | Errno::EAGAIN) => {
                if attempt == 49 {
                    return Err(std::io::Error::from(Errno::EAGAIN));
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(err) => return Err(std::io::Error::from(err)),
        }
    }
    unreachable!("bounded retry loop always returns")
}

/// Receive a one-line JSON request together with any `SCM_RIGHTS` FDs.
///
/// Returns the parsed request and the received raw FDs (caller owns and must
/// close them). FDs are returned as raw integers so the caller can dup/use them
/// for the child's stdio and close them deterministically.
#[cfg(unix)]
pub fn recv_request_with_fds(stream: &UnixStream) -> std::io::Result<(RequestKind, Vec<RawFd>)> {
    use nix::sys::socket::{ControlMessageOwned, MsgFlags, recvmsg};

    let mut collected: Vec<u8> = Vec::new();
    let mut fds: Vec<RawFd> = Vec::new();

    loop {
        let mut buf = [0u8; 4096];
        let mut cmsg_space = nix::cmsg_space!([RawFd; FD_COUNT]);
        let mut iov = [IoSliceMut::new(&mut buf)];
        let msg = recvmsg::<()>(
            stream.as_raw_fd(),
            &mut iov,
            Some(&mut cmsg_space),
            MsgFlags::empty(),
        )
        .map_err(std::io::Error::from)?;

        if let Ok(cmsgs) = msg.cmsgs() {
            for cmsg in cmsgs {
                if let ControlMessageOwned::ScmRights(received) = cmsg {
                    fds.extend(received);
                }
            }
        }

        let n = msg.bytes;
        if n == 0 {
            break;
        }
        collected.extend_from_slice(&buf[..n]);
        if collected.len() > MAX_REQUEST_BYTES {
            // Close anything we received before bailing.
            close_fds(&fds);
            return Err(std::io::Error::other("request too large"));
        }
        if collected.contains(&b'\n') {
            break;
        }
    }

    let line_end = collected.iter().position(|&b| b == b'\n').unwrap_or(collected.len());
    let line = &collected[..line_end];
    if line.is_empty() {
        close_fds(&fds);
        return Err(std::io::Error::other("empty request"));
    }
    match serde_json::from_slice::<RequestKind>(line) {
        Ok(req) => Ok((req, fds)),
        Err(e) => {
            close_fds(&fds);
            Err(std::io::Error::other(format!("invalid request: {e}")))
        }
    }
}

/// Send a one-line JSON response (no FDs).
#[cfg(unix)]
pub fn send_response(stream: &mut UnixStream, resp: &BrokerResponse) -> std::io::Result<()> {
    let mut line = serde_json::to_vec(resp)?;
    line.push(b'\n');
    stream.write_all(&line)
}

/// Receive a one-line JSON response (no FDs).
#[cfg(unix)]
pub fn recv_response(stream: &mut UnixStream) -> std::io::Result<BrokerResponse> {
    let mut collected: Vec<u8> = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        let n = stream.read(&mut buf)?;
        if n == 0 {
            break;
        }
        collected.extend_from_slice(&buf[..n]);
        if collected.len() > MAX_RESPONSE_BYTES {
            return Err(std::io::Error::other("response too large"));
        }
        if collected.contains(&b'\n') {
            break;
        }
    }
    let line_end = collected.iter().position(|&b| b == b'\n').unwrap_or(collected.len());
    let line = &collected[..line_end];
    if line.is_empty() {
        return Err(std::io::Error::other("empty response"));
    }
    serde_json::from_slice::<BrokerResponse>(line)
        .map_err(|e| std::io::Error::other(format!("invalid response: {e}")))
}

/// Capture the verified peer credentials of a connected stream.
///
/// On Linux this uses `SO_PEERCRED`; on macOS, `getpeereid(2)`. On other
/// platforms (or on failure) it returns an unverified [`PeerIdentity`], which
/// the policy engine denies. Mirrors the `ah-fs-snapshots-daemon` server
/// peer-cred capture.
#[cfg(unix)]
pub fn peer_identity(stream: &UnixStream) -> PeerIdentity {
    peer_identity_impl(stream)
}

#[cfg(target_os = "linux")]
fn peer_identity_impl(stream: &UnixStream) -> PeerIdentity {
    use nix::sys::socket::{getsockopt, sockopt};
    match getsockopt(stream, sockopt::PeerCredentials) {
        Ok(cred) => PeerIdentity {
            uid: Some(cred.uid()),
            gid: Some(cred.gid()),
            sid: None,
        },
        Err(_) => PeerIdentity {
            uid: None,
            gid: None,
            sid: None,
        },
    }
}

#[cfg(target_os = "macos")]
fn peer_identity_impl(stream: &UnixStream) -> PeerIdentity {
    let fd = stream.as_raw_fd();
    let mut uid: libc::uid_t = libc::uid_t::MAX;
    let mut gid: libc::gid_t = libc::gid_t::MAX;
    // SAFETY: `fd` is owned by `stream` and valid for this call. The kernel
    // writes the peer credentials into the out-params; we read them only when
    // the call succeeds (rc == 0).
    #[allow(unsafe_code)]
    let rc = unsafe { libc::getpeereid(fd, &mut uid as *mut _, &mut gid as *mut _) };
    if rc == 0 {
        PeerIdentity {
            uid: Some(uid),
            gid: Some(gid),
            sid: None,
        }
    } else {
        PeerIdentity {
            uid: None,
            gid: None,
            sid: None,
        }
    }
}

// This catch-all serves unix targets that are neither Linux nor macOS (e.g.
// the BSDs). The whole `peer_identity` family is unix-only.
#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
fn peer_identity_impl(_stream: &UnixStream) -> PeerIdentity {
    PeerIdentity {
        uid: None,
        gid: None,
        sid: None,
    }
}

/// Close a set of raw FDs, ignoring errors (best-effort cleanup).
#[cfg(unix)]
pub fn close_fds(fds: &[RawFd]) {
    for &fd in fds {
        // SAFETY: each fd was received via SCM_RIGHTS and is owned here; we
        // close it exactly once. Errors (e.g. EBADF) are intentionally ignored.
        #[allow(unsafe_code)]
        unsafe {
            libc::close(fd);
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use nix::errno::Errno;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn sendmsg_retry_tolerates_transient_eagain_before_success() {
        let attempts = AtomicUsize::new(0);

        retry_transient_sendmsg(|| {
            let attempt = attempts.fetch_add(1, Ordering::SeqCst);
            if attempt < 2 {
                Err(Errno::EAGAIN)
            } else {
                Ok(1)
            }
        })
        .expect("transient EAGAIN should be retried");

        assert_eq!(
            attempts.load(Ordering::SeqCst),
            3,
            "two transient failures should be retried before success"
        );
    }
}
