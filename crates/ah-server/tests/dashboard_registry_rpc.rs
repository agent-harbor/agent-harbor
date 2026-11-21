// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M11 (AUL-AREQ2): the daemon's primary-dashboard registry over the real
//! control socket (`specs/Handling-AH-URL-Scheme.md` § "The primary
//! dashboard").
//!
//! # What is real
//!
//! Everything: the control socket, the connection loop
//! (`ah_server::rpc::server::serve_daemon_control_socket`), the wire codec, the
//! client helper, the kernel peer credentials of each connection, the
//! operating system's process table ([`OsProcessTable`]) and the registry. The
//! user-path connections come from this test process, which the kernel
//! attests as unsandboxed and of this user; the sandboxed cell connects from a
//! real sandboxed process (`ah_ipc::peer::sandboxed_peer`), as the desktop
//! authorization tests do.
//!
//! No fakes: every dashboard here is this test process, registered over a
//! connection of its own, which is the shape the TUI uses. The lease expiry,
//! a recycled pid and another uid need a clock and a process table a test can
//! steer, and are covered by the pure tests of the registry
//! (`crates/ah-desktop-focus/tests/dashboard_registry.rs`).
#![cfg(any(target_os = "linux", target_os = "macos"))]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ah_core::control_plane_wire::{ControlRequest, ControlResponse, DashboardRequest};
use ah_core::dashboard_wire::{
    CODE_NOT_AUTHORIZED, CODE_NOT_REGISTERED, CODE_UNCONFIGURED, DashboardOp, DashboardSessionKind,
    PrimaryDashboard, Registered,
};
use ah_ipc::BoxedIpcStream;
use ah_server::dashboards::{DashboardService, OsProcessTable};
use ah_server::rpc::client::dashboard_on_stream;
use ah_server::rpc::server::{ControlPeer, serve_daemon_control_socket};
use ah_server::test_support::NullTaskManager;

/// Serve one connection per accepted client on `socket`, as the daemon does,
/// all sharing `dashboards`. `attested` false serves every connection as a
/// peer whose credentials were never read.
async fn serve(socket: PathBuf, dashboards: Option<Arc<DashboardService>>, attested: bool) {
    let listener = tokio::net::UnixListener::bind(&socket).expect("bind the control socket");
    loop {
        let Ok((stream, _)) = listener.accept().await else {
            return;
        };
        let peer = ah_ipc::PeerProcess::of_unix_stream(&stream);
        let control = if attested {
            ControlPeer::new(peer, None)
        } else {
            ControlPeer::anonymous()
        };
        let dashboards = dashboards.clone();
        tokio::spawn(async move {
            let _ = serve_daemon_control_socket(
                Arc::new(NullTaskManager),
                stream,
                None,
                None,
                None,
                control.with_dashboards(dashboards),
                None,
            )
            .await;
        });
    }
}

/// A daemon with the production registry (this user, the real process table),
/// listening in a fresh directory.
async fn daemon(attested: bool) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("a socket directory");
    let socket = dir.path().join("control.sock");
    let service = Arc::new(DashboardService::with_process_table(
        ah_ipc::PeerProcess::effective_uid(),
        Box::new(OsProcessTable),
    ));
    tokio::spawn(serve(socket.clone(), Some(service), attested));
    wait_for(&socket).await;
    (dir, socket)
}

async fn wait_for(socket: &Path) {
    for _ in 0..200 {
        if socket.exists() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the control socket was never bound: {}", socket.display());
}

async fn connect(socket: &Path) -> BoxedIpcStream {
    Box::new(
        tokio::net::UnixStream::connect(socket)
            .await
            .expect("connect to the control socket"),
    )
}

async fn op(
    stream: &mut BoxedIpcStream,
    op: DashboardOp,
) -> ah_core::control_plane_wire::DashboardResponse {
    dashboard_on_stream(stream, 9, &op)
        .await
        .expect("the daemon answers a dashboard request")
}

async fn register(stream: &mut BoxedIpcStream, session_kind: DashboardSessionKind) -> Registered {
    let reply = op(stream, DashboardOp::Register { session_kind }).await;
    assert!(reply.ok, "registration refused: {}", text(&reply.message));
    serde_json::from_slice(&reply.result_json).expect("a Registered reply")
}

async fn primary(stream: &mut BoxedIpcStream) -> Option<PrimaryDashboard> {
    let reply = op(stream, DashboardOp::Primary).await;
    assert!(reply.ok, "primary refused: {}", text(&reply.message));
    serde_json::from_slice(&reply.result_json).expect("an Option<PrimaryDashboard> reply")
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// Polls until the daemon has noticed a closed connection (its loop ends
/// asynchronously) and the primary is `expected`.
async fn eventually_primary(socket: &Path, expected: Option<&str>) {
    let mut query = connect(socket).await;
    for _ in 0..200 {
        if primary(&mut query).await.map(|p| p.id).as_deref() == expected {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the primary never became {expected:?}");
}

#[tokio::test]
async fn the_first_registered_local_dashboard_is_primary_with_the_kernel_pid() {
    let (_dir, socket) = daemon(true).await;
    let mut query = connect(&socket).await;
    assert_eq!(primary(&mut query).await, None, "no dashboard yet");

    let mut first = connect(&socket).await;
    let first_id = register(&mut first, DashboardSessionKind::LocalGui).await;
    let mut second = connect(&socket).await;
    let second_id = register(&mut second, DashboardSessionKind::LocalGui).await;
    assert_ne!(
        first_id.id, second_id.id,
        "the daemon gives each dashboard its own id"
    );
    assert_eq!(first_id.title_beacon, format!("ah:{}", first_id.id));

    let chosen = primary(&mut query).await.expect("a primary dashboard");
    assert_eq!(chosen.id, first_id.id);
    // The pid is the connecting process's, from the kernel.
    assert_eq!(chosen.pid, std::process::id());
    assert_eq!(chosen.session_kind, DashboardSessionKind::LocalGui);
}

#[tokio::test]
async fn a_local_dashboard_is_preferred_over_an_earlier_remote_one() {
    let (_dir, socket) = daemon(true).await;
    let mut remote = connect(&socket).await;
    register(&mut remote, DashboardSessionKind::Remote).await;
    let mut local = connect(&socket).await;
    let local_id = register(&mut local, DashboardSessionKind::LocalGui).await;
    let mut query = connect(&socket).await;
    assert_eq!(primary(&mut query).await.map(|p| p.id), Some(local_id.id));
}

#[tokio::test]
async fn a_claim_makes_a_later_dashboard_primary_until_its_connection_closes() {
    let (_dir, socket) = daemon(true).await;
    let mut first = connect(&socket).await;
    let first_id = register(&mut first, DashboardSessionKind::LocalGui).await;
    let mut claimant = connect(&socket).await;
    let claimant_id = register(&mut claimant, DashboardSessionKind::LocalGui).await;
    let reply = op(
        &mut claimant,
        DashboardOp::Claim {
            id: claimant_id.id.clone(),
        },
    )
    .await;
    assert!(reply.ok, "claim refused: {}", text(&reply.message));
    let renewed = op(
        &mut claimant,
        DashboardOp::Renew {
            id: claimant_id.id.clone(),
        },
    )
    .await;
    assert!(renewed.ok, "renewal refused: {}", text(&renewed.message));
    eventually_primary(&socket, Some(&claimant_id.id)).await;

    // The claimant exits: its connection closes, and the earliest live
    // dashboard is primary again at once, long before a lease would run out.
    drop(claimant);
    eventually_primary(&socket, Some(&first_id.id)).await;
    drop(first);
    eventually_primary(&socket, None).await;
}

#[tokio::test]
async fn a_connection_cannot_renew_or_claim_a_dashboard_it_did_not_register() {
    let (_dir, socket) = daemon(true).await;
    let mut owner = connect(&socket).await;
    let owned = register(&mut owner, DashboardSessionKind::LocalGui).await;
    let mut other = connect(&socket).await;
    for attempt in [
        DashboardOp::Claim {
            id: owned.id.clone(),
        },
        DashboardOp::Renew {
            id: owned.id.clone(),
        },
    ] {
        let reply = op(&mut other, attempt).await;
        assert!(!reply.ok);
        assert_eq!(text(&reply.code), CODE_NOT_REGISTERED);
    }
}

#[tokio::test]
async fn an_unattested_connection_cannot_register_or_learn_the_primary() {
    let (_dir, socket) = daemon(false).await;
    let mut stream = connect(&socket).await;
    for attempt in [
        DashboardOp::Register {
            session_kind: DashboardSessionKind::LocalGui,
        },
        DashboardOp::Primary,
    ] {
        let reply = op(&mut stream, attempt).await;
        assert!(!reply.ok);
        assert_eq!(text(&reply.code), CODE_NOT_AUTHORIZED);
    }
}

#[tokio::test]
async fn a_daemon_without_a_registry_answers_unconfigured() {
    let dir = tempfile::tempdir().expect("a socket directory");
    let socket = dir.path().join("control.sock");
    tokio::spawn(serve(socket.clone(), None, true));
    wait_for(&socket).await;
    let mut stream = connect(&socket).await;
    let reply = op(&mut stream, DashboardOp::Primary).await;
    assert!(!reply.ok);
    assert_eq!(text(&reply.code), CODE_UNCONFIGURED);
}

#[tokio::test]
async fn an_operation_that_does_not_decode_is_a_bad_request() {
    let (_dir, socket) = daemon(true).await;
    let mut stream = connect(&socket).await;
    ControlRequest::Dashboard(DashboardRequest {
        request_id: 3,
        op_json: br#"{"op":"raise-any-window"}"#.to_vec(),
    })
    .write_to(&mut stream)
    .await
    .expect("write");
    match ControlResponse::read_from(&mut stream).await.expect("read") {
        ControlResponse::Dashboard(reply) => {
            assert!(!reply.ok);
            assert_eq!(text(&reply.code), ah_core::dashboard_wire::CODE_BAD_REQUEST);
        }
        other => panic!("unexpected reply {other:?}"),
    }
}

/// A sandboxed agent reaches the control socket, but may not register a window
/// for the link handler to raise (spec: "Who may claim or register").
#[tokio::test]
async fn a_sandboxed_process_cannot_register_a_dashboard() {
    let (_dir, socket) = daemon(true).await;
    let socket_for_peer = socket.clone();
    let framed = tokio::task::spawn_blocking(move || {
        let mut opener = ControlRequest::Dashboard(DashboardRequest {
            request_id: 5,
            op_json: DashboardOp::Register {
                session_kind: DashboardSessionKind::LocalGui,
            }
            .to_json(),
        })
        .to_length_prefixed_bytes();
        // A trailing malformed frame makes the daemon close the connection,
        // which the peer waits for.
        opener.extend_from_slice(&[1, 0, 0, 0, 0xFF]);
        let mut peer = ah_ipc::peer::sandboxed_peer::spawn(&socket_for_peer, &opener)
            .expect("start a sandboxed peer");
        let reply = peer.read_until_closed().expect("the daemon answers");
        assert_eq!(peer.wait().expect("reap the peer"), 0, "the peer connected");
        reply
    })
    .await
    .expect("the sandboxed peer ran");
    match ControlResponse::read_from(&mut &framed[..]).await.expect("a reply") {
        ControlResponse::Dashboard(reply) => {
            assert!(!reply.ok, "a sandboxed registration was accepted");
            assert_eq!(text(&reply.code), CODE_NOT_AUTHORIZED);
        }
        other => panic!("unexpected reply {other:?}"),
    }
    let mut query = connect(&socket).await;
    assert_eq!(primary(&mut query).await, None);
}
