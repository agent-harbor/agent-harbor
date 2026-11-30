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
//! (3 s), so this file takes a few seconds. The delivery case checks that a
//! target `open_on_primary` sends arrives on the dashboard's target channel.
#![cfg(any(target_os = "linux", target_os = "macos"))]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ah_core::dashboard_wire::{
    DashboardOp, DashboardSessionKind, DeliverOutcome, PrimaryDashboard, ViewerIntent, ViewerPopup,
};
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

/// M11 land 2: what `ah tui open` sends reaches the primary dashboard's target
/// channel, validated, and replies on the same connection keep working.
#[tokio::test]
async fn a_target_sent_by_the_handler_reaches_the_primary_dashboards_channel() {
    use ah_core::dashboard_wire::{OpenOutcome, OpenTarget};
    let dir = tempfile::tempdir().expect("a socket directory");
    let socket = dir.path().join("control.sock");
    let _daemon = start_daemon(socket.clone());
    let lease = ah_cli::dashboard_lease::register(&socket, DashboardSessionKind::LocalGui, true)
        .await
        .expect("the dashboard registers");
    let mut targets = lease.take_targets().expect("the target channel");
    assert!(
        lease.take_targets().is_none(),
        "the channel is handed out once"
    );

    let shared = OpenTarget::Shared {
        session_id: "s-1".into(),
        share_token: "tok.en".into(),
        host: Some("https://ah.example.com".into()),
    };
    for target in [
        OpenTarget::Task {
            task_id: "01JTASK".into(),
        },
        shared.clone(),
    ] {
        match ah_cli::dashboard_lease::open_on_primary(&socket, target.clone())
            .await
            .expect("the daemon answers")
        {
            OpenOutcome::Delivered { dashboard } => assert_eq!(dashboard.id, lease.current().id),
            OpenOutcome::NoPrimary => panic!("the dashboard is primary"),
        }
        let received = tokio::time::timeout(Duration::from_secs(5), targets.recv())
            .await
            .expect("a target within 5 s")
            .expect("the channel is open");
        assert_eq!(received, target);
    }

    // An invalid target is refused at the sender, before the daemon.
    let refused = ah_cli::dashboard_lease::open_on_primary(
        &socket,
        OpenTarget::Task {
            task_id: "../etc".into(),
        },
    )
    .await;
    assert!(refused.is_err());

    // The lease still renews over the connection the pushes arrived on: after
    // two renewal intervals the dashboard is still the primary, under the
    // same id.
    let id = lease.current().id;
    tokio::time::sleep(Duration::from_millis(
        2 * ah_core::dashboard_wire::LEASE_RENEW_INTERVAL_MS + 500,
    ))
    .await;
    assert_eq!(primary(&socket).await.map(|p| p.id), Some(id.clone()));
    assert_eq!(lease.current().id, id, "no re-registration was needed");
}

/// No daemon means no dashboard: the handler is told there is none, and no
/// daemon is started to find that out.
#[tokio::test]
async fn with_no_daemon_the_handler_hears_no_primary() {
    use ah_core::dashboard_wire::{OpenOutcome, OpenTarget};
    let dir = tempfile::tempdir().expect("a directory");
    let outcome = ah_cli::dashboard_lease::open_on_primary(
        &dir.path().join("absent.sock"),
        OpenTarget::Portal {
            page: "account-limits".into(),
        },
    )
    .await
    .expect("an absent daemon is not an error");
    assert_eq!(outcome, OpenOutcome::NoPrimary);
}

/// Delivers `intent` for `session_id` from a connection of its own, as the
/// app does when a popup or an account switch is decided.
async fn deliver(socket: &Path, session_id: &str, intent: ViewerIntent) -> DeliverOutcome {
    let mut stream = ah_ipc::connect_trusted(socket).await.expect("connect");
    let reply = ah_server::rpc::client::dashboard_on_stream(
        &mut stream,
        1,
        &DashboardOp::Deliver {
            session_id: session_id.to_string(),
            intent,
        },
    )
    .await
    .expect("a reply");
    assert!(reply.ok, "{}", String::from_utf8_lossy(&reply.message));
    serde_json::from_slice(&reply.result_json).expect("decode")
}

async fn next_intent(
    intents: &mut tokio::sync::mpsc::UnboundedReceiver<ViewerIntent>,
) -> ViewerIntent {
    tokio::time::timeout(Duration::from_secs(5), intents.recv())
        .await
        .expect("the intent arrives")
        .expect("the intent channel stays open")
}

#[tokio::test]
async fn a_viewer_receives_the_intents_of_the_session_it_shows_and_follows_a_change() {
    let dir = tempfile::tempdir().expect("a socket directory");
    let socket = dir.path().join("control.sock");
    let daemon = start_daemon(socket.clone());

    let viewer = ah_cli::dashboard_lease::register_viewer(&socket, "S1")
        .await
        .expect("the viewer registers");
    let mut intents = viewer.take_intents().expect("the intent channel");
    let id = viewer.current().id;

    // No viewer shows S2 yet, so the intent has nowhere to go.
    let cost = ViewerIntent::Popup {
        popup: ViewerPopup::Cost,
    };
    assert_eq!(
        deliver(&socket, "S2", cost.clone()).await,
        DeliverOutcome::NoViewer
    );
    assert_eq!(
        deliver(&socket, "S1", cost.clone()).await,
        DeliverOutcome::Delivered {
            viewer_id: id.clone()
        }
    );
    assert_eq!(next_intent(&mut intents).await, cost);

    // Once the viewer shows S2, the intents for S2 reach it and S1's stop.
    viewer.show_session("S2").await.expect("the viewer shows S2");
    viewer.report_focus().await.expect("the focus is reported");
    let switch = ViewerIntent::SwitchAccount {
        to: Some("acct-2".to_string()),
    };
    assert_eq!(
        deliver(&socket, "S2", switch.clone()).await,
        DeliverOutcome::Delivered { viewer_id: id }
    );
    assert_eq!(next_intent(&mut intents).await, switch);
    assert_eq!(deliver(&socket, "S1", cost).await, DeliverOutcome::NoViewer);

    daemon.abort();
}

#[tokio::test]
async fn a_viewer_refuses_a_session_id_outside_the_alphabet() {
    let dir = tempfile::tempdir().expect("a socket directory");
    let socket = dir.path().join("control.sock");
    let daemon = start_daemon(socket.clone());

    let refused = ah_cli::dashboard_lease::register_viewer(&socket, "S 1").await;
    assert!(refused.is_err());

    let viewer = ah_cli::dashboard_lease::register_viewer(&socket, "S1")
        .await
        .expect("the viewer registers");
    assert!(viewer.show_session("bad id").await.is_err());
    daemon.abort();
}
