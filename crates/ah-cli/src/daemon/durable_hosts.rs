// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The daemon's durable-snapshot host supervisor
//! (`specs/AgentHarborFS/AgentHarborFS-Backing-Storage-Lifecycle.md` § 4,
//! "Durable-snapshot hosts").
//!
//! Started before the daemon serves work, so whatever a previous daemon left
//! (orphaned hosts, stale mounts, session backstores, interrupted freezes)
//! is cleaned up first. Idle hosts are reaped periodically and every host is
//! stopped when the daemon exits. Linux only (FUSE); the WinFsp and FSKit
//! halves are separate milestones.

use ah_fs_snapshots::durable_hosts::{DurableHostConfig, DurableHostSupervisor};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tracing::{info, warn};

const DEFAULT_IDLE_SECS: u64 = 300;
const REAP_INTERVAL: Duration = Duration::from_secs(30);
const HOST_BIN: &str = "agentharborfs-fuse-host";

/// Owns the supervisor for the daemon's lifetime. Dropping it stops the
/// reaper and every host.
pub struct DurableHostsHandle {
    supervisor: Arc<DurableHostSupervisor>,
    reaper: tokio::task::JoinHandle<()>,
}

impl DurableHostsHandle {
    /// The supervisor, for the daemon surfaces that serve branches of
    /// durable snapshots.
    #[allow(dead_code)] // consumed by the starting-point launch path (Direct-Sandbox-Launch.md)
    pub fn supervisor(&self) -> Arc<DurableHostSupervisor> {
        self.supervisor.clone()
    }
}

impl Drop for DurableHostsHandle {
    fn drop(&mut self) {
        self.reaper.abort();
        self.supervisor.shutdown();
    }
}

/// Start the supervisor if a FUSE host binary is available. Opt out with
/// `AH_DURABLE_HOSTS_ENABLED=0`. Never fails daemon startup.
pub async fn start(state_root: &Path) -> Option<DurableHostsHandle> {
    let enabled = std::env::var("AH_DURABLE_HOSTS_ENABLED")
        .ok()
        .map(|v| !matches!(v.trim(), "0" | "false" | "no" | "off"))
        .unwrap_or(true);
    if !enabled {
        info!("durable-snapshot hosts disabled via AH_DURABLE_HOSTS_ENABLED");
        return None;
    }
    let Some(host_binary) = resolve_host_binary() else {
        info!("durable-snapshot hosts unavailable: {HOST_BIN} not found");
        return None;
    };
    let idle_timeout = Duration::from_secs(
        std::env::var("AH_DURABLE_HOST_IDLE_SECS")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(DEFAULT_IDLE_SECS),
    );
    let config = DurableHostConfig {
        store_root: state_root.join("agentharborfs").join("durable-snapshots"),
        state_dir: state_root.join("agentharborfs").join("durable-hosts"),
        host_binary,
        idle_timeout,
    };
    let started = tokio::task::spawn_blocking(move || DurableHostSupervisor::start(config)).await;
    let (supervisor, report) = match started {
        Ok(Ok(started)) => started,
        Ok(Err(err)) => {
            warn!(error = %err, "durable-snapshot host supervisor did not start");
            return None;
        }
        Err(err) => {
            warn!(error = %err, "durable-snapshot host supervisor start panicked");
            return None;
        }
    };
    info!(?report, "durable-snapshot host supervisor started");
    let supervisor = Arc::new(supervisor);
    let reaping = supervisor.clone();
    let reaper = tokio::spawn(async move {
        let mut tick = tokio::time::interval(REAP_INTERVAL);
        loop {
            tick.tick().await;
            let supervisor = reaping.clone();
            let _ = tokio::task::spawn_blocking(move || supervisor.reap_idle()).await;
        }
    });
    Some(DurableHostsHandle { supervisor, reaper })
}

/// `AGENTHARBORFS_FUSE_HOST_BIN`, then next to the running `ah`, then `PATH`.
fn resolve_host_binary() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("AGENTHARBORFS_FUSE_HOST_BIN") {
        let path = PathBuf::from(path);
        return path.is_file().then_some(path);
    }
    if let Some(dir) =
        std::env::current_exe().ok().and_then(|exe| exe.parent().map(Path::to_path_buf))
    {
        let candidate = dir.join(HOST_BIN);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths)
            .map(|dir| dir.join(HOST_BIN))
            .find(|c| c.is_file())
    })
}
