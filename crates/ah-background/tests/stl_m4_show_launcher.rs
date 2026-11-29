// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! STL-M4: `ah server show-launcher` shows the resident launcher, and fails
//! clearly when no Background Process is running
//! (specs/Slint-Tier1-Launcher-PRD.md "Quick-launch mode").
//!
//! Mocks: the windowing system only. The launcher is a real
//! `LauncherController` on Slint's testing backend (no compositor), as in
//! `stl_m1_launcher.rs`. The control endpoint, its server and the client the
//! `ah` command calls are the real ones over a real Unix socket in a
//! temporary directory. The testing backend has no running event loop, so the
//! server's handler hands the request to the test thread, which shows the
//! window; production queues the same show on Slint's event loop
//! (`launcher_show_handler`). That queueing needs a real loop and is covered
//! by the live pass (STL-M17).
#![cfg(unix)]

use std::{
    path::PathBuf,
    sync::{Arc, Mutex, mpsc},
};

use ah_background::LauncherController;
use ah_core::resident::launcher_control::{
    LauncherControlServer, ShowLauncherError, request_show_launcher,
};

fn socket_in(dir: &tempfile::TempDir) -> PathBuf {
    dir.path().join("ah-background.sock")
}

#[test]
fn e2e_show_launcher_command_shows_the_resident_launcher() {
    i_slint_backend_testing::init_no_event_loop();
    let controller = LauncherController::new_for_test().expect("create launcher");
    assert!(
        !controller.is_visible(),
        "the resident launcher starts hidden"
    );

    let dir = tempfile::tempdir().expect("tempdir");
    let path = socket_in(&dir);
    let (request_tx, request_rx) = mpsc::channel::<mpsc::Sender<Result<(), String>>>();
    let request_tx = Mutex::new(request_tx);
    let server = LauncherControlServer::start(
        &path,
        Arc::new(move || {
            let (reply_tx, reply_rx) = mpsc::channel();
            request_tx.lock().unwrap().send(reply_tx).map_err(|e| e.to_string())?;
            reply_rx.recv().map_err(|e| e.to_string())?
        }),
    )
    .expect("start the control server");

    // The command: what `ah server show-launcher` runs.
    let client_path = path.clone();
    let command = std::thread::spawn(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(request_show_launcher(&client_path))
    });

    let reply = request_rx
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("the process receives the request");
    let shown = controller.show().map_err(|err| err.to_string());
    reply.send(shown).unwrap();

    command.join().unwrap().expect("the command succeeds");
    assert!(controller.is_visible(), "the launcher window is shown");
    drop(server);
    assert!(!path.exists(), "the endpoint goes away with the process");
}

#[tokio::test]
async fn show_launcher_fails_clearly_when_none_is_running() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = socket_in(&dir);

    // No endpoint at all.
    let err = request_show_launcher(&path).await.expect_err("nothing is running");
    assert!(
        matches!(err, ShowLauncherError::NotRunning { .. }),
        "{err:?}"
    );
    let text = err.to_string();
    assert!(text.contains("not running"), "{text}");
    assert!(
        text.contains(&path.display().to_string()),
        "names where it looked: {text}"
    );

    // A socket file left by a process that died.
    drop(std::os::unix::net::UnixListener::bind(&path).expect("bind"));
    assert!(path.exists(), "the stale endpoint is still on disk");
    let err = request_show_launcher(&path).await.expect_err("the listener is gone");
    assert!(
        matches!(err, ShowLauncherError::NotRunning { .. }),
        "{err:?}"
    );
}

#[tokio::test]
async fn a_process_that_cannot_show_the_launcher_says_why() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = socket_in(&dir);
    let _server = LauncherControlServer::start(
        &path,
        Arc::new(|| Err("the launcher window was dropped".to_owned())),
    )
    .expect("start");
    let err = request_show_launcher(&path).await.expect_err("refused");
    assert!(
        err.to_string().contains("the launcher window was dropped"),
        "{err}"
    );
}
