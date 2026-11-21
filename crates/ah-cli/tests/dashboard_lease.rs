// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M11 (AUL-AREQ2): a dashboard's lease with the daemon, end to end
//! (`specs/Handling-AH-URL-Scheme.md` § "The primary dashboard").
//!
//! # What is real
//!
//! Everything: `ah_cli::dashboard_lease` (the dashboard's side), the daemon's
//! control-socket connection loop and its registry with the real process
//! table (`ah_server::dashboards`), the socket and its peer credentials. The
//! "daemon" is that connection loop served from this process, as the
//! daemon's own runtime serves it; nothing is faked.
//!
//! The restart case stops the listener and every connection, then serves a
//! **new** registry on the same socket path, which is what a daemon restart
//! looks like to a dashboard. It waits for the lease's renewal interval
//! (3 s), so this file takes a few seconds.
#![cfg(any(target_os = "linux", target_os = "macos"))]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ah_core::dashboard_wire::{DashboardOp, DashboardSessionKind, PrimaryDashboard};
use ah_server::dashboards::{DashboardService, OsProcessTable};
use ah_server::rpc::server::{ControlPeer, serve_daemon_control_socket};
use ah_server::test_support::NullTaskManager;

/// Serves a fresh registry on `socket` until the returned task is aborted.
/// Aborting it drops the listener and every connection task with it.
fn start_daemon(socket: PathBuf) -> tokio::task::JoinHandle<()> {
    let _ = std::fs::remove_file(&socket);
    let listener = tokio::net::UnixListener::bind(&socket).expect("bind the control socket");
    let service = Arc::new(DashboardService::with_process_table(
        ah_ipc::PeerProcess::effective_uid(),
        Box::new(OsProcessTable),
    ));
    tokio::spawn(async move {
        let mut connections = tokio::task::JoinSet::new();
        while let Ok((stream, _)) = listener.accept().await {
            let peer = ah_ipc::PeerProcess::of_unix_stream(&stream);
            let control = ControlPeer::new(peer, None).with_dashboards(Some(service.clone()));
            connections.spawn(async move {
                let _ = serve_daemon_control_socket(
                    Arc::new(NullTaskManager),
                    stream,
                    None,
                    None,
                    None,
                    control,
                    None,
                )
                .await;
            });
        }
    })
}

async fn primary(socket: &Path) -> Option<PrimaryDashboard> {
    let mut stream = ah_ipc::connect_trusted(socket).await.expect("connect");
    let reply = ah_server::rpc::client::dashboard_on_stream(&mut stream, 1, &DashboardOp::Primary)
        .await
        .expect("a reply");
    assert!(reply.ok, "{}", String::from_utf8_lossy(&reply.message));
    serde_json::from_slice(&reply.result_json).expect("decode")
}

#[tokio::test]
async fn a_claiming_dashboard_is_primary_and_registers_again_after_a_daemon_restart() {
    let dir = tempfile::tempdir().expect("a socket directory");
    let socket = dir.path().join("control.sock");
    let daemon = start_daemon(socket.clone());

    // An earlier dashboard, held open on a connection of its own.
    let earlier = ah_cli::dashboard_lease::register(&socket, DashboardSessionKind::LocalGui, false)
        .await
        .expect("the earlier dashboard registers");
    let claimant = ah_cli::dashboard_lease::register(&socket, DashboardSessionKind::LocalGui, true)
        .await
        .expect("the claiming dashboard registers");
    assert_ne!(earlier.current().id, claimant.current().id);
    assert_eq!(
        primary(&socket).await.map(|p| p.id),
        Some(claimant.current().id),
        "`--primary` beats the earlier dashboard"
    );

    // The daemon restarts with an empty registry.
    let before = claimant.current().id;
    daemon.abort();
    let _ = daemon.await;
    let _restarted = start_daemon(socket.clone());
    assert_eq!(
        primary(&socket).await,
        None,
        "the new registry starts empty"
    );

    // Both leases notice at their next renewal and register again; the
    // claimant claims again, so it is primary once more, under a new id.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        let now_primary = primary(&socket).await.map(|p| p.id);
        if now_primary.is_some() && now_primary == Some(claimant.current().id) {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the claimant never registered again (primary: {now_primary:?})"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_ne!(
        claimant.current().id,
        before,
        "the new daemon chose a new id"
    );

    // Dropping the claimant's lease closes its connection: the earlier
    // dashboard (registered again too) is primary at once.
    drop(claimant);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    while primary(&socket).await.map(|p| p.id) != Some(earlier.current().id) {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the earlier dashboard did not become primary"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}
