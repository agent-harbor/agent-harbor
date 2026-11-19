// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The session hold: one FS connection a [`crate::RemoteSession`] keeps open
//! for as long as it owns the session (`specs/SSH-Remote-Sessions.md` §7,
//! "Session hold").
//!
//! The remote daemon pauses its idle clock while any FS or command-exec
//! connection is open. Without a hold, a managed session that is alive but
//! between commands — an agent still starting, or thinking before its first
//! routed command — has no connection at all, so on a loaded host the daemon
//! idled out while its owner was still using it and the next routed command
//! met `Connection refused`. The hold makes the idle clock measure what the
//! managed policy is meant to bound: the time since the owner went away
//! (closed, dropped, crashed, or lost its transport), not the time since the
//! last command.
//!
//! The hold is a normal FD-less remote FS client: it completes the remote
//! handshake, which also proves the forward reaches a live daemon end to end,
//! and then sends nothing. The daemon serves it like any other FS connection,
//! so no daemon-side protocol is involved. Closing the socket (by dropping the
//! [`SessionHold`], or by the kernel when the owning process dies, SIGKILL
//! included) releases it; so does the SSH channel closing, which is why a
//! transport loss still lets the idle timeout reclaim an abandoned daemon.
//!
//! Unix clients only: the forwarded socket is AF_UNIX, and a Windows client has
//! no AF_UNIX client in `std` (`AgentHarborFsClient::connect` speaks named
//! pipes there). On other platforms the hold is a no-op, which leaves the
//! pre-hold behaviour (the idle clock runs between commands) until the Windows
//! client milestone (M6) gives the forward a reachable local endpoint.

use std::path::Path;
use std::time::Duration;

#[cfg(unix)]
use agentharborfs_client::{AgentHarborFsClient, ClientConfig, ProcessConfig};
use anyhow::Result;
#[cfg(unix)]
use anyhow::{Context, anyhow};

/// Shim name the hold advertises in its handshake, so a daemon log that
/// records client names can tell the hold apart from an agent's shim.
#[cfg(unix)]
const HOLD_CLIENT_NAME: &str = "ah-remote-session-hold";

/// The process id the hold reports in its handshake.
///
/// The overlay (AgentHarborFS) backend registers every connection's
/// handshake pid with its `FsCore` and, on disconnect, closes the core handles
/// of that pid. Those pids name *remote* processes, while this one runs on the
/// local host, so its real pid could equal a live remote process's: the hold
/// would then pre-register that process (it would skip branch inheritance when
/// it connected) and closing the hold would close that process's handles. No
/// kernel hands out this value — Linux caps pids at 2^22, macOS and the BSDs
/// below 100 000 — and it stays positive as an `i32`, so nothing that signals
/// a registered pid could turn it into a process-group or broadcast target.
#[cfg(unix)]
const HOLD_PID: u32 = 0x7FFF_FFF0;

/// How long the hold's connect + handshake may take through the forward. The
/// daemon counts the connection as active from the moment it accepts it, so
/// this bounds only how long `open()` waits for an unresponsive forward.
pub(crate) const HOLD_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);

/// An open, handshaken FS connection that pauses the remote daemon's idle
/// clock until it is dropped.
pub(crate) struct SessionHold {
    #[cfg(unix)]
    stream: std::os::unix::net::UnixStream,
}

impl SessionHold {
    /// Connect to the (forwarded) FS socket and complete the remote handshake.
    ///
    /// Blocking, bounded by `timeout` per read and write: call it from
    /// `spawn_blocking` in async code.
    #[cfg(unix)]
    pub(crate) fn open(local_fs_socket: &Path, timeout: Duration) -> Result<Self> {
        let mut process = ProcessConfig::current_process()
            .context("failed to gather the session hold's process metadata")?;
        process.pid = HOLD_PID;
        // No parent: a parent pid would be looked up for branch inheritance
        // among the remote processes, and 0 is never one of them.
        process.ppid = 0;
        let config = ClientConfig::builder(HOLD_CLIENT_NAME, env!("CARGO_PKG_VERSION"))
            // The daemon refuses any client that does not speak the FD-less
            // remote protocol (agentharborfs_daemon::handshake::REMOTE_FEATURE).
            .feature("remote")
            .process(process)
            .read_timeout(timeout)
            .write_timeout(timeout)
            .build()?;
        let client = AgentHarborFsClient::connect(local_fs_socket, &config).with_context(|| {
            format!(
                "failed to open the session hold on {}",
                local_fs_socket.display()
            )
        })?;
        let ack = String::from_utf8_lossy(client.handshake_ack()).to_string();
        if !ack.starts_with("OK") {
            // An empty ack is the forward closing the connection: `ssh` accepts
            // locally and then fails to reach the remote socket.
            return Err(anyhow!(
                "remote daemon refused the session hold handshake: {:?}",
                ack.trim()
            ));
        }

        let stream = client.into_stream();
        // The hold never reads in normal operation; non-blocking mode lets
        // `is_alive` poll for EOF without ever stalling the caller.
        stream
            .set_nonblocking(true)
            .context("failed to make the session hold non-blocking")?;
        Ok(Self { stream })
    }

    /// No-op hold for clients without an AF_UNIX client (see the module docs).
    #[cfg(not(unix))]
    pub(crate) fn open(_local_fs_socket: &Path, _timeout: Duration) -> Result<Self> {
        Ok(Self {})
    }

    /// Whether the daemon side of the hold is still connected.
    ///
    /// A closed SSH channel or a dead daemon shows up as EOF (or a socket
    /// error). The daemon never writes to an idle FS client, so readable bytes
    /// are unexpected but do not mean the connection is gone.
    pub(crate) fn is_alive(&self) -> bool {
        #[cfg(unix)]
        {
            use std::io::Read as _;
            let mut probe = [0u8; 64];
            match (&self.stream).read(&mut probe) {
                Ok(0) => false,
                Ok(_) => true,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => true,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => true,
                Err(_) => false,
            }
        }
        #[cfg(not(unix))]
        {
            // The no-op hold: callers fall back to their transport checks.
            true
        }
    }
}
