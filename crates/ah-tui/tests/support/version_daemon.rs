// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A real daemon control socket for the version popup's tests
//! (`specs/Session-Viewer-Status-Bar.md` § Version popup): the daemon's own
//! connection loop (`ah_server::rpc::server::serve_daemon_control_socket`)
//! on a Unix socket, answering `GetServerConnections` from a real upstream
//! connection pool (`ServerConnectionPool`, `UpstreamBroker`) that holds the
//! catalog the test gives it, and a PID file naming this process and that
//! socket, as `ah daemon serve` writes one. The viewer finds the daemon
//! through the PID file exactly as it finds the real one.
//!
//! Included with `#[path]` by the binaries that need it.

#![allow(dead_code)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ah_config_types::server::{ServerAuthMode, ServerEntry};
use ah_server::pidfile::{DaemonPidFile, write_pid_file_atomic};
use ah_server::rpc::server::{ControlPeer, serve_daemon_control_socket};
use ah_server::server_pool::{
    BackoffPolicy, CatalogOnlyResolver, ServerConnectionPool, ServerPoolConfig,
};
use ah_server::test_support::NullTaskManager;
use ah_server::upstream::UpstreamBroker;

/// The API key the catalog's entries carry; the hubs under test need none.
const API_KEY: &str = "version-popup-fixture-key-7c1d";

/// One catalog entry: a hub at `url`.
pub fn hub_entry(url: &str) -> ServerEntry {
    ServerEntry {
        fallback_urls: Vec::new(),
        url: url.to_string(),
        auth_mode: ServerAuthMode::ApiKey,
        api_key: Some(API_KEY.to_string()),
        api_key_file: None,
        user_id: None,
        enabled: true,
    }
}

/// A running daemon control socket and the PID file that names it.
pub struct TestDaemon {
    /// The PID file the viewer is pointed at.
    pub pid_file: PathBuf,
    accept: tokio::task::JoinHandle<()>,
    _dir: tempfile::TempDir,
}

impl TestDaemon {
    /// Serve the control socket with a pool holding `hubs` (name, URL), in a
    /// directory of its own. Must be called within a Tokio runtime.
    pub fn start(hubs: &[(&str, &str)]) -> Self {
        let dir = tempfile::tempdir().expect("daemon dir");
        let control_sock = dir.path().join("control.sock");
        let pool = ServerConnectionPool::new(
            ServerPoolConfig {
                backoff: BackoffPolicy {
                    initial: Duration::from_millis(200),
                    max: Duration::from_secs(2),
                    jitter: 0.2,
                },
                ..ServerPoolConfig::default()
            },
            Arc::new(CatalogOnlyResolver),
        );
        let catalog: BTreeMap<String, ServerEntry> =
            hubs.iter().map(|(name, url)| (name.to_string(), hub_entry(url))).collect();
        pool.reconcile(&catalog);
        let broker = UpstreamBroker::start(pool);
        let listener = tokio::net::UnixListener::bind(&control_sock).expect("bind control socket");
        let accept = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    return;
                };
                let broker = broker.clone();
                tokio::spawn(async move {
                    let _ = serve_daemon_control_socket(
                        Arc::new(NullTaskManager),
                        stream,
                        None,
                        None,
                        None,
                        ControlPeer::anonymous(),
                        Some(broker),
                    )
                    .await;
                });
            }
        });
        let pid_file = dir.path().join("server.pid");
        write_pid_file(&pid_file, &control_sock);
        Self {
            pid_file,
            accept,
            _dir: dir,
        }
    }
}

impl Drop for TestDaemon {
    fn drop(&mut self) {
        self.accept.abort();
    }
}

/// Write a PID file naming this (live) process and `control_sock`, as the
/// daemon writes its own.
pub fn write_pid_file(path: &Path, control_sock: &Path) {
    write_pid_file_atomic(
        path,
        &DaemonPidFile {
            pid: std::process::id(),
            version: "0.0.0-test".to_string(),
            started_at: "2026-11-17T00:00:00Z".to_string(),
            control_sock: control_sock.to_path_buf(),
            rest: None,
            fleet: None,
            acp_sock: None,
            task_manager_sock: None,
            commit: None,
            log_file: None,
            database: None,
            build: None,
        },
    )
    .expect("write the PID file");
}
