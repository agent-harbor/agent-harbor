// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Reading the session registry through the running daemon, for the
//! processes below `ah-cli` (the recorder's account handoff, the TUI's cost
//! lineage) on a hub whose state is in PostgreSQL, where `daemon.sqlite`
//! holds no registry (`specs/Auto-Daemonization.md` § "Work that runs once
//! per host"). Reads only: one that no daemon answers fails at once.

use std::path::{Path, PathBuf};
use std::time::Duration;

use ah_core::session_registry_wire::{RegistryOp, registry_reply_value, registry_request_payload};

/// Reads the session registry: the running daemon's in production, another
/// in a test.
#[async_trait::async_trait]
pub trait RegistryReader: Send + Sync + std::fmt::Debug {
    /// The value of registry operation `op`, or why it was not performed.
    async fn read(&self, op: &RegistryOp) -> Result<serde_json::Value, String>;
}

/// The running daemon's registry, by its control socket.
#[derive(Debug, Clone)]
pub struct DaemonRegistryReader {
    database: PathBuf,
    pid_file: PathBuf,
    deadline: Duration,
}

impl DaemonRegistryReader {
    /// The daemon that owns `database`, as this process's environment names
    /// it (`AH_DAEMON_PID_FILE`, then the default pid file), answering within
    /// `deadline`.
    #[must_use]
    pub fn for_database(database: &Path, deadline: Duration) -> Self {
        Self {
            database: std::path::absolute(database).unwrap_or_else(|_| database.to_path_buf()),
            pid_file: crate::paths::resolve_active_pid_file_path(),
            deadline,
        }
    }
}

#[async_trait::async_trait]
impl RegistryReader for DaemonRegistryReader {
    async fn read(&self, op: &RegistryOp) -> Result<serde_json::Value, String> {
        let socket = match crate::pidfile::read_pid_file_opt(&self.pid_file) {
            Ok(Some(pid_file)) if crate::pidfile::is_pid_alive(pid_file.pid) => {
                pid_file.control_sock
            }
            Ok(_) => {
                return Err(format!(
                    "no daemon is running (pid file {})",
                    self.pid_file.display()
                ));
            }
            Err(error) => {
                return Err(format!(
                    "the daemon's pid file {} cannot be read: {error:#}",
                    self.pid_file.display()
                ));
            }
        };
        let payload = registry_request_payload(&self.database, "registry-read", op)
            .map_err(|error| format!("encode the registry read: {error}"))?;
        let stream = ah_ipc::connect(&socket).await.map_err(|error| {
            format!(
                "the daemon's control socket {} cannot be dialled: {error}",
                socket.display()
            )
        })?;
        let mut stream: ah_ipc::BoxedIpcStream = Box::new(stream);
        let reply = tokio::time::timeout(
            self.deadline,
            crate::rpc::client::session_write_on_stream(&mut stream, payload),
        )
        .await
        .map_err(|_| format!("the daemon did not answer within {:?}", self.deadline))??;
        registry_reply_value(reply)
    }
}

/// Whether the daemon database at `database` holds no registry: a hub whose
/// state is in PostgreSQL, or where the queue-location marker cannot be used
/// (`ah_notification_routing::queue_location::writer_hub_reason`, the rule
/// the registry's writers follow).
#[must_use]
pub fn registry_is_the_daemons(database: &Path) -> bool {
    ah_notification_routing::queue_location::writer_hub_reason(database, |name| {
        std::env::var(name).ok()
    })
    .is_some()
}
