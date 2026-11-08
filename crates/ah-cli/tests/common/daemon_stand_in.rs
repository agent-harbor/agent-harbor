// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A stand-in for the per-user daemon that a test's recorder reaches through
//! `AH_DAEMON_PID_FILE`: the daemon's real `RecordingAggregator` on the
//! task-manager socket the pid file advertises (it writes each session's
//! `events.ahr`, the copy the daemon uploads to a hub), and a read-only REST
//! server over the same recordings directory, whose cache-warmth and inbox
//! trackers the aggregator tells of every event as the daemon wires them. Only the daemon's process
//! lifecycle is left out, so no test waits for a debug daemon's cold start;
//! the control socket accepts and does nothing.

#![allow(dead_code)] // each test binary that includes this module uses a subset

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

/// The socket directory of the stand-in under `home`. A launch that sets
/// `AH_SOCKET_DIR` to it finds the stand-in's task-manager socket where it
/// would find the daemon's (`task_manager_socket_path`), so it takes the
/// stand-in for this machine's daemon: a `--no-record` launch under a bare
/// recorder then registers its session row there, as it does with the daemon.
pub fn socket_dir(home: &Path) -> PathBuf {
    home.join("sockets")
}

/// Start the stand-in under `home`. Returns its tasks, the REST server's URL,
/// and the task-manager socket, pid file and control socket paths.
pub async fn services(home: &Path) -> (Services, String, PathBuf, PathBuf, PathBuf) {
    let recordings = home.join("recordings");
    std::fs::create_dir_all(&recordings).unwrap();
    let control = home.join("control.sock");
    // Where the daemon binds it, under `socket_dir` instead of the host's. The
    // directory exists, private, before the path is resolved: a base that is
    // missing or shared resolves to a different, fail-closed path.
    let sockets = socket_dir(home);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&sockets).unwrap();
    }
    #[cfg(not(unix))]
    std::fs::create_dir_all(&sockets).unwrap();
    let task = ah_core::task_manager_wire::portable_socket_path_in(&sockets, "task-manager.sock");
    assert!(
        task.starts_with(&sockets),
        "the task-manager socket {} is under {}",
        task.display(),
        sockets.display()
    );
    std::fs::create_dir_all(task.parent().unwrap()).unwrap();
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
    let config = ah_rest_server::ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: home.join("daemon.sqlite").to_string_lossy().into_owned(),
        recordings_dir: Some(recordings.clone()),
        ..Default::default()
    };
    let deps = ah_rest_server::dependencies::DefaultServerDependencies::new_read_only(config)
        .await
        .unwrap();
    let (state, _abort) = deps.into_state_with_abort_handles();
    // As the daemon does (`daemon/runtime.rs`): a recorded session's events
    // land in its recording, not in the REST store the cache-warmth and inbox
    // trackers observe, so the aggregator tells them directly.
    let aggregator = RecordingAggregator::new(recordings).with_session_observers(vec![
        std::sync::Arc::new(state.cache_warmth.clone())
            as std::sync::Arc<dyn ah_rest_server::models::SessionEventObserver>,
        std::sync::Arc::new(state.inbox.clone()),
    ]);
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
