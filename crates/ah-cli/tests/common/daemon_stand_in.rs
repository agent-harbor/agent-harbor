// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A stand-in for the per-user daemon that a test's recorder reaches through
//! `AH_DAEMON_PID_FILE`: the daemon's real `RecordingAggregator` on the
//! task-manager socket the pid file advertises (it writes each session's
//! `events.ahr`, the copy the daemon uploads to a hub), and a read-only REST
//! server over the same recordings directory. Only the daemon's process
//! lifecycle is left out, so no test waits for a debug daemon's cold start;
//! the control socket accepts and does nothing.

use std::path::{Path, PathBuf};

use ah_server::recorder::RecordingAggregator;

/// The stand-in's tasks; dropping it stops them.
pub struct Services(Vec<tokio::task::JoinHandle<()>>);

impl Drop for Services {
    fn drop(&mut self) {
        for handle in &self.0 {
            handle.abort();
        }
    }
}

/// Start the stand-in under `home`. Returns its tasks, the REST server's URL,
/// and the task-manager socket, pid file and control socket paths.
pub async fn services(home: &Path) -> (Services, String, PathBuf, PathBuf, PathBuf) {
    let recordings = home.join("recordings");
    std::fs::create_dir_all(&recordings).unwrap();
    let control = home.join("control.sock");
    let task = home.join("task.sock");
    let pid = home.join("daemon.pid");
    let mut control_listener = ah_ipc::IpcListener::bind(&control).unwrap();
    let mut listener = ah_ipc::IpcListener::bind(&task).unwrap();
    ah_server::pidfile::write_pid_file_atomic(
        &pid,
        &ah_server::pidfile::DaemonPidFile {
            pid: std::process::id(),
            version: env!("CARGO_PKG_VERSION").into(),
            started_at: chrono::Utc::now().to_rfc3339(),
            control_sock: control.clone(),
            rest: None,
            fleet: None,
            acp_sock: None,
            task_manager_sock: Some(task.clone()),
            database: None,
            build: None,
            commit: None,
            log_file: None,
        },
    )
    .unwrap();
    let aggregator = RecordingAggregator::new(recordings.clone());
    let control_handle =
        tokio::spawn(async move { while control_listener.accept().await.is_ok() {} });
    let recorder_handle = tokio::spawn(async move {
        let mut connections = tokio::task::JoinSet::new();
        while let Ok(stream) = listener.accept().await {
            let aggregator = aggregator.clone();
            connections.spawn(async move {
                let _ = aggregator.handle_connection(stream).await;
            });
        }
    });
    let config = ah_rest_server::ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: home.join("daemon.sqlite").to_string_lossy().into_owned(),
        recordings_dir: Some(recordings),
        ..Default::default()
    };
    let deps = ah_rest_server::dependencies::DefaultServerDependencies::new_read_only(config)
        .await
        .unwrap();
    let (state, _abort) = deps.into_state_with_abort_handles();
    let server = ah_rest_server::Server::with_state(state.config.clone(), state).await.unwrap();
    let bound = server.bind().await.unwrap();
    let url = format!("http://{}", bound.local_addr());
    let rest_handle = tokio::spawn(async move {
        bound.serve().await.unwrap();
    });
    (
        Services(vec![control_handle, recorder_handle, rest_handle]),
        url,
        task,
        pid,
        control,
    )
}
