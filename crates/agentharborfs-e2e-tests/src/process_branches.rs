// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Per-process branches on the interpose transport, for the helper's
//! cross-identity command
//! (`agentharborfs_test_helper::shared_open_ops::test_cross_identity_open_not_shared_ops`).
//!
//! The interpose daemon serves each process from the branch it is bound to
//! (`specs/AgentHarborFS/AgentHarborFS-Control-Messages.md`, `branch.bind`).
//! So two processes that open one path, one bound to a branch made from a
//! snapshot and one not, are two caller identities that the session serves
//! different bytes: what the cross-identity command needs to tell one
//! identity's open from another's.
//!
//! The helper runs under the interpose shim, which names the daemon's socket
//! in `AGENTHARBORFS_INTERPOSE_SOCKET`; it reaches the daemon there, as the
//! shim does. Other transports bind branches by path and set no such
//! variable, and [`InterposeProcessBranches::from_env`] returns `None`.

use agentharborfs_client::{AgentHarborFsClient, ClientConfig, ProcessConfig};
use agentharborfs_test_helper::shared_open_ops::ProcessBranches;
use std::path::Path;

/// The variable the interpose transport sets to the daemon's socket.
const SOCKET_ENV: &str = "AGENTHARBORFS_INTERPOSE_SOCKET";

/// The variable that puts the interpose shim in FD-less mode.
const FD_LESS_ENV: &str = "AGENTHARBORFS_INTERPOSE_REMOTE";

/// [`ProcessBranches`] through the interpose daemon's control socket.
pub struct InterposeProcessBranches {
    client: AgentHarborFsClient,
}

impl InterposeProcessBranches {
    /// Connect to the daemon of the interpose session this process runs in.
    ///
    /// `Ok(None)` when the process does not run under the interpose
    /// transport. A session whose daemon cannot be reached is an error, not
    /// an unavailable transport.
    pub fn from_env() -> Result<Option<Self>, String> {
        let Some(socket) = std::env::var_os(SOCKET_ENV) else {
            return Ok(None);
        };
        let process = ProcessConfig::current_process()
            .map_err(|e| format!("describing this process to the daemon: {e:#}"))?;
        let config =
            ClientConfig::builder("agentharborfs-e2e-test-helper", env!("CARGO_PKG_VERSION"))
                .feature("handshake")
                .process(process)
                .build()
                .map_err(|e| format!("building the control client's configuration: {e:#}"))?;
        let client = AgentHarborFsClient::connect(Path::new(&socket), &config).map_err(|e| {
            format!(
                "connecting to the interpose daemon at {}: {e:#}",
                Path::new(&socket).display()
            )
        })?;
        Ok(Some(Self { client }))
    }
}

impl ProcessBranches for InterposeProcessBranches {
    fn branch_from_snapshot(&mut self) -> Result<String, String> {
        let snapshot = self
            .client
            .snapshot_create(Some("cross-identity".to_string()), None)
            .map_err(|e| format!("{e:#}"))?;
        let branch = self
            .client
            .branch_create(&snapshot.id, Some("cross-identity".to_string()))
            .map_err(|e| format!("{e:#}"))?;
        Ok(branch.id)
    }

    fn bind(&mut self, branch: &str, pid: u32) -> Result<(), String> {
        self.client.branch_bind(branch, Some(pid)).map_err(|e| format!("{e:#}"))
    }

    /// FD-less mode: every open is a handle of the daemon's core, opened in
    /// the process's branch and held by the daemon on that process's behalf,
    /// and every read and write is a request naming it
    /// (`specs/SSH-Remote-Sessions.md` § 4.4). That
    /// is the session holding opens for callers, which the command examines.
    ///
    /// A descriptor-passing open instead hands the process a host descriptor
    /// onto the session's path-mirrored upper, which every branch of a daemon
    /// without a persistent store shares
    /// (`specs/AgentHarborFS/AgentHarborFS-Persistence.md` § The interpose
    /// transport), so it cannot serve two branches different bytes of one
    /// path.
    fn peer_env(&self) -> Vec<(String, String)> {
        vec![(FD_LESS_ENV.to_string(), "1".to_string())]
    }
}
