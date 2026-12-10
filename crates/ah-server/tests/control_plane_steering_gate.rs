// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A sandboxed process cannot steer a session over the daemon's control
//! socket.
//!
//! `specs/Halt-Discovery.md` § "Investigation of silent sessions" requires
//! that the investigating agent session "cannot send input to the stalled
//! session, resume it or end it". That was already true of the recorder's
//! follower socket (`ah_core::recorder_control::authorize_steering`) and
//! **false** of the daemon's control plane, which is the route a sandboxed
//! agent actually has: every agent is handed `AH_TASK_MANAGER_SOCKET` so it
//! can report its own events and subscribe to prompts, and `StopTask`,
//! `ClearTask` and `SendPrompt` travelled down it ungated.
//!
//! The peer here is a real sandboxed process of this platform's own shape —
//! on Linux a new user and PID namespace (`sandbox-core`: `NamespaceConfig {
//! user_ns: true, pid_ns: true, .. }`), on macOS a Seatbelt profile
//! (`ah_sandbox_macos`, which `sandbox_init`s a compiled SBPL profile) —
//! taken from `ah_ipc::peer::sandboxed_peer`, connecting to a real
//! Unix-domain socket served by the real `serve_daemon_control_socket` with
//! the real `ControlPeer::new`, so the attestation under test is the
//! kernel's own.
//!
//! Windows has no peer attestation at all
//! (`issues/2026-10-13-windows-cannot-attest-a-recorder-control-peer.org`),
//! which is why the file names the two platforms that do rather than running
//! everywhere.
//!
//! Without `authorize_session_steering` every cell here fails: the peer runs
//! as the same user, and nothing else on this path looked at it.
//!
//! The reading half is asserted in the same run on purpose. A gate that
//! refused everything would also pass a refusal-only test, and refusing
//! reads would break the agents that depend on this socket.
#![cfg(any(target_os = "linux", target_os = "macos"))]

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ah_core::control_plane_wire::{
    AttachSessionTerminalRequest, CleanupArenaWorkspaceRequest, CleanupWorkspaceRequest,
    ClearTaskRequest, ControlRequest, ControlResponse, OpenSessionSocketTunnelRequest,
    PrepareSessionRequest, QueueWriteWireRequest, RegisterExternalSessionRequest,
    SendPromptRequest, SendSessionPromptRequest, StopSessionRequest, StopTaskRequest,
};
use ah_core::task_manager::TaskStopResult;
use ah_server::rpc::server::{
    ControlPeer, QueueWriter, SessionSocketResolver, serve_daemon_control_socket,
};
use ah_server::test_support::NullTaskManager;

/// Serve one connection per accepted client on `socket`, with the peer the
/// kernel reports — the production daemon's own wiring
/// (`ah_cli::daemon::runtime`).
///
/// `resolver` is the session-socket tunnel resolver the daemon consults for
/// an `OpenSessionSocketTunnel`. The tunnel cell passes a real one, because
/// the exposure it proves closed is *reachability*: without a resolver every
/// tunnel request fails anyway, and a test that passed `None` would pass
/// with the gate removed.
async fn serve(socket: PathBuf, resolver: Option<SessionSocketResolver>) {
    serve_with(socket, resolver, None).await;
}

/// [`serve`], with the queue writer the production daemon wires in for a
/// viewer's `QueueWrite` (daemon-as-single-writer).
async fn serve_with(
    socket: PathBuf,
    resolver: Option<SessionSocketResolver>,
    queue_writer: Option<QueueWriter>,
) {
    let listener = tokio::net::UnixListener::bind(&socket).expect("bind the control socket");
    loop {
        let Ok((stream, _)) = listener.accept().await else {
            return;
        };
        let peer = ah_ipc::PeerProcess::of_unix_stream(&stream);
        let resolver = resolver.clone();
        let queue_writer = queue_writer.clone();
        tokio::spawn(async move {
            let _ = serve_daemon_control_socket(
                Arc::new(NullTaskManager),
                stream,
                None,
                resolver,
                None,
                ControlPeer::new(peer, None).with_queue_writer(queue_writer),
                None,
            )
            .await;
        });
    }
}

/// Wait for `socket` to be bound. The peer's own connect would otherwise
/// race the listener.
async fn wait_for(socket: &Path) {
    for _ in 0..200 {
        if socket.exists() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("the control socket was never bound: {}", socket.display());
}

/// A decodable `TaskLaunchParams` naming `ses-victim` as its `task_id`.
///
/// Built rather than hand-written as JSON for one reason: a payload the
/// handler cannot decode makes the `PrepareSession` cell fail on the decode
/// error with or without the gate, which would prove nothing. With this one,
/// removing the gate reaches `prepare_session` — whose arena-map insert under
/// this very `task_id` is the mutation being refused — and the cell fails on
/// its own assertion.
fn victim_launch_params(repository: &Path) -> Vec<u8> {
    use ah_core::WorkingCopyMode;
    use ah_core::task_manager::{StartingPoint, TaskLaunchParams};
    use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild, SplitMode};

    let params = TaskLaunchParams::builder()
        .starting_point(StartingPoint::RepositoryBranch {
            repository: repository.to_string_lossy().into_owned(),
            branch: "main".to_string(),
        })
        .working_copy_mode(WorkingCopyMode::InPlace)
        .description("the steering gate's prepare-session probe".to_string())
        .agents(vec![AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Codex,
                version: "latest".to_string(),
            },
            model: String::new(),
            count: 1,
            settings: std::collections::HashMap::new(),
            display_name: None,
            acp_stdio_launch_command: None,
            tier: None,
        }])
        .agent_type(AgentSoftware::Codex)
        .split_mode(SplitMode::None)
        .focus(false)
        .record(false)
        .task_id("ses-victim".to_string())
        .build()
        .expect("build the launch params");
    serde_json::to_vec(&params).expect("encode TaskLaunchParams")
}

/// The error a routed `SessionRouteResponse` carries.
fn route_failure(result_json: &[u8]) -> String {
    serde_json::from_slice::<Result<serde_json::Value, String>>(result_json)
        .expect("a routed session result")
        .expect_err("a refused routed operation is an error")
}

/// Send `request` from a sandboxed process of this platform's shape and
/// return the framed bytes the daemon answered with.
///
/// The peer is a separate process (a `fork` on Linux, a `posix_spawn` of
/// `sandbox-exec` on macOS), so this runs off the runtime's worker threads;
/// the frame is decoded by the caller with the wire's own reader.
fn from_a_sandbox(socket: &Path, request: ControlRequest) -> Vec<u8> {
    // The connection loop keeps the socket open after it answers, and the
    // peer reads until EOF, so a deliberately malformed trailing frame ends
    // it: the daemon closes on a frame it cannot decode, which is what
    // `crates/ah-cli/tests/daemon_rest.rs` does for the same reason.
    let mut opener = request.to_length_prefixed_bytes();
    opener.extend_from_slice(&[1, 0, 0, 0, 0xFF]);
    let mut peer =
        ah_ipc::peer::sandboxed_peer::spawn(socket, &opener).expect("start a sandboxed peer");
    let reply = peer.read_until_closed().expect("the daemon answers");
    assert_eq!(peer.wait().expect("reap the peer"), 0, "the peer connected");
    assert!(
        reply.len() > 4,
        "the daemon sent no framed response: {reply:?}"
    );
    reply
}

/// Decode one framed `ControlResponse`.
async fn decode(framed: &[u8]) -> ControlResponse {
    ControlResponse::read_from(&mut &framed[..]).await.expect("a control response")
}

/// The failure a refused `StopTask`/`ClearTask` carries.
fn stop_failure(result_json: &[u8]) -> String {
    match serde_json::from_slice::<TaskStopResult>(result_json).expect("a TaskStopResult") {
        TaskStopResult::Failure { error } => error,
        TaskStopResult::Success => panic!("a refused stop must not report success"),
    }
}

#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel(env)]
async fn a_sandboxed_peer_cannot_stop_clear_prompt_or_attach_a_session() {
    let dir = tempfile::tempdir().expect("scratch");
    let socket = dir.path().join("tm.sock");
    tokio::spawn(serve(socket.clone(), None));
    wait_for(&socket).await;

    let socket_for_blocking = socket.clone();
    let frames = tokio::task::spawn_blocking(move || {
        let socket = socket_for_blocking.as_path();
        [
            from_a_sandbox(
                socket,
                ControlRequest::StopTask(StopTaskRequest {
                    request_id: 1,
                    task_id: b"ses-victim".to_vec(),
                }),
            ),
            from_a_sandbox(
                socket,
                ControlRequest::ClearTask(ClearTaskRequest {
                    request_id: 2,
                    task_id: b"ses-victim".to_vec(),
                }),
            ),
            from_a_sandbox(
                socket,
                ControlRequest::SendPrompt(SendPromptRequest {
                    request_id: 3,
                    task_id: b"ses-victim".to_vec(),
                    text: b"carry on".to_vec(),
                }),
            ),
            // Self-Hosted-Fleet M13's routed terminal attach. Handing a
            // sandboxed peer the session's terminal would be a way to type
            // into the session, so the gate covers it too.
            from_a_sandbox(
                socket,
                ControlRequest::AttachSessionTerminal(AttachSessionTerminalRequest {
                    request_id: 4,
                    session_id: b"ses-victim".to_vec(),
                    server: Vec::new(),
                    options_json: b"{}".to_vec(),
                }),
            ),
            // A non-steering request over the same connection shape: not
            // refused, because the boundary is about acting on a session.
            // The gate is applied per request, so a connection a sandboxed
            // agent needs — for its own events and its prompt subscription
            // — keeps working.
            from_a_sandbox(socket, ControlRequest::Ping(5)),
        ]
    })
    .await
    .expect("the sandboxed peers ran");

    let stop = match decode(&frames[0]).await {
        ControlResponse::StopTask(r) => stop_failure(&r.result_json),
        other => panic!("expected a StopTask response, got {other:?}"),
    };
    let clear = match decode(&frames[1]).await {
        ControlResponse::ClearTask(r) => stop_failure(&r.result_json),
        other => panic!("expected a ClearTask response, got {other:?}"),
    };
    let prompt = match decode(&frames[2]).await {
        ControlResponse::SendPrompt(r) => {
            serde_json::from_slice::<Result<(), String>>(&r.result_json)
                .expect("a SendPrompt result")
                .expect_err("a refused prompt is an error")
        }
        other => panic!("expected a SendPrompt response, got {other:?}"),
    };
    let attach = match decode(&frames[3]).await {
        ControlResponse::AttachSessionTerminal(r) => {
            serde_json::from_slice::<Result<serde_json::Value, String>>(&r.result_json)
                .expect("a routed attach result")
                .expect_err("a refused attach is an error")
        }
        other => panic!("expected an AttachSessionTerminal response, got {other:?}"),
    };
    let answered = decode(&frames[4]).await;

    for (what, refusal) in [
        ("StopTask", &stop),
        ("ClearTask", &clear),
        ("SendPrompt", &prompt),
        ("AttachSessionTerminal", &attach),
    ] {
        assert!(
            refusal.contains("a sandboxed process cannot steer a session"),
            "{what} must be refused by the steering gate, got {refusal:?}"
        );
    }
    assert_eq!(
        answered,
        ControlResponse::Pong(5),
        "a non-steering request from the same sandboxed peer is answered"
    );

    let _ = std::io::stdout().flush();
}

/// The session-socket tunnel, which is the most powerful of the routes and
/// was the one the gate did not cover.
///
/// `OpenSessionSocketTunnel` does not act on the session through the task
/// manager: the **daemon** connects to the stalled session's recorder
/// follower socket and bridges raw bytes both ways. So the recorder attests
/// the connecting process — the unsandboxed daemon — and
/// `ah_core::recorder_control::authorize_steering` sees nothing wrong. A
/// sandboxed peer that holds the bridged stream writes a
/// `TaskManagerMessage::InjectInput` down it and has typed into the session,
/// through a path that also survives `--home-isolation isolated` remapping
/// the sandbox's `XDG_RUNTIME_DIR`, because the daemon resolves the socket
/// path with its own environment.
///
/// The cell is built so it **cannot pass without the gate**, in two
/// independent ways:
///
/// 1. A real resolver is configured, pointing at a socket this test owns and
///    accepts on. A `None` resolver would make every tunnel request fail on
///    its own, gate or no gate.
/// 2. The assertion is not only on the reply. It is that the target socket
///    received **no connection at all** — the daemon never reached the
///    session. Ungated, the handler connects first and acks second, so the
///    connection would be there even if the reply were somehow the same.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel(env)]
async fn a_sandboxed_peer_cannot_open_a_tunnel_into_a_session() {
    let dir = tempfile::tempdir().expect("scratch");
    let control = dir.path().join("tm.sock");
    let session = dir.path().join("session.sock");

    // The stalled session's follower socket, as far as the daemon is
    // concerned: a real listener that records whether anybody connected.
    let session_listener =
        tokio::net::UnixListener::bind(&session).expect("bind the session socket");
    let connected = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = connected.clone();
    tokio::spawn(async move {
        while let Ok((stream, _)) = session_listener.accept().await {
            counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            // Hold it open: a bridged tunnel that closed instantly would
            // look like a refusal to the peer.
            std::mem::forget(stream);
        }
    });

    let target = session.clone();
    let resolver: SessionSocketResolver = Arc::new(move |_session_id, _execution_id| {
        let target = target.clone();
        Box::pin(async move { Ok(target) })
    });
    tokio::spawn(serve(control.clone(), Some(resolver)));
    wait_for(&control).await;
    wait_for(&session).await;

    // The peer runs on a thread of its own and its reply arrives through a
    // channel with a deadline, rather than being awaited outright.
    //
    // That is about the **failure mode**, which a regression test owes its
    // reader as much as the outcome. `read_until_closed` blocks until the
    // daemon closes; ungated, the daemon acks `ok: true` and bridges the
    // stream, so it never closes and the peer never returns. Awaited
    // directly, this cell's answer to a reintroduced hole is a ten-minute
    // harness timeout with no message. With the deadline it is a named
    // assertion in twenty seconds, and the refused path answers in
    // milliseconds so the margin costs a passing run nothing.
    let (sent, reply) = tokio::sync::oneshot::channel();
    let control_for_peer = control.clone();
    std::thread::spawn(move || {
        let _ = sent.send(from_a_sandbox(
            control_for_peer.as_path(),
            ControlRequest::OpenSessionSocketTunnel(OpenSessionSocketTunnelRequest {
                request_id: 7,
                session_id: b"ses-victim".to_vec(),
                execution_id: b"exec-1".to_vec(),
            }),
        ));
    });
    let framed = match tokio::time::timeout(std::time::Duration::from_secs(20), reply).await {
        Ok(Ok(framed)) => framed,
        Ok(Err(_)) => panic!("the sandboxed peer could not connect to the control socket"),
        Err(_) => panic!(
            "the daemon never closed the connection, so it opened the tunnel for a sandboxed \
             peer and bridged the stream ({} connection(s) reached the session socket)",
            connected.load(std::sync::atomic::Ordering::SeqCst)
        ),
    };

    match decode(&framed).await {
        ControlResponse::OpenSessionSocketTunnel(r) => {
            assert!(!r.ok, "the tunnel must not be opened for a sandboxed peer");
            let error = String::from_utf8_lossy(&r.error).to_string();
            assert!(
                error.contains("a sandboxed process cannot steer a session"),
                "the refusal must come from the steering gate rather than from a \
                 resolver failure, got {error:?}"
            );
        }
        other => panic!("expected an OpenSessionSocketTunnel response, got {other:?}"),
    }
    assert_eq!(
        connected.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "the daemon connected to the session's socket on behalf of a sandboxed peer"
    );

    let _ = std::io::stdout().flush();
}

/// The four workspace-lifecycle requests, which do not type into a session
/// but do mutate state belonging to one that already exists.
///
/// `CleanupArenaWorkspace` is the sharpest: `LocalTaskManager` looks the
/// caller's id up in `arena_workspaces` and runs the real
/// `ah agent workspace cleanup` against it, which for a *running* session is
/// its ZFS clone, overlay or worktree torn down underneath the agent — and
/// then drops the map entry, so the genuine teardown never happens.
/// `PrepareSession` overwrites a live session's arena entry.
/// `RegisterExternalSession` overwrites the victim's record with a
/// caller-chosen pid and pane and publishes `Status { Running }` on that
/// session's own event channel, i.e. forges the signal that silence
/// detection and the incident reader consume. `CleanupWorkspace` is that
/// same teardown reached by `cleanup_token` instead of by session id — an
/// unverified, derivable key — which is why gating only the arena spelling
/// gated nothing.
///
/// Each is refused in its own response shape, which is what the cell checks:
/// a client that cannot decode the refusal would hang instead of reading it.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel(env)]
async fn a_sandboxed_peer_cannot_register_prepare_or_tear_down_a_session() {
    let dir = tempfile::tempdir().expect("scratch");
    let socket = dir.path().join("tm.sock");
    tokio::spawn(serve(socket.clone(), None));
    wait_for(&socket).await;

    // `TaskLaunchParams`'s builder validates that the repository resolves to
    // a URL or an existing path, so the probe below names a real directory.
    let repository = dir.path().to_path_buf();
    let socket_for_blocking = socket.clone();
    let frames = tokio::task::spawn_blocking(move || {
        let socket = socket_for_blocking.as_path();
        [
            from_a_sandbox(
                socket,
                ControlRequest::RegisterExternalSession(RegisterExternalSessionRequest {
                    request_id: 10,
                    session_id: b"ses-victim".to_vec(),
                    agent_pid: 4242,
                    mux_kind: b"tmux".to_vec(),
                    window_ref: b"w0".to_vec(),
                    pane_ref: b"%0".to_vec(),
                    // A **decodable** `AgentChoice` (its `TypeScript`
                    // helper shape), deliberately: with a payload the
                    // handler cannot parse, this cell would fail on the
                    // decode error whether or not the gate existed, and
                    // would prove nothing. With this one, removing the gate
                    // reaches `register_external_session` and the cell
                    // fails on its own assertion instead.
                    agent_choice_json: br#"{"type":"claude","version":"latest"}"#.to_vec(),
                }),
            ),
            from_a_sandbox(
                socket,
                ControlRequest::PrepareSession(PrepareSessionRequest {
                    request_id: 11,
                    // Likewise decodable, and naming the victim as its
                    // `task_id` — which is the key `prepare_session` would
                    // overwrite in `arena_workspaces`.
                    params_json: victim_launch_params(&repository),
                }),
            ),
            from_a_sandbox(
                socket,
                ControlRequest::CleanupArenaWorkspace(CleanupArenaWorkspaceRequest {
                    request_id: 12,
                    session_id: b"ses-victim".to_vec(),
                }),
            ),
        ]
    })
    .await
    .expect("the sandboxed peers ran");

    let register = match decode(&frames[0]).await {
        ControlResponse::RegisterExternalSession(r) => {
            String::from_utf8_lossy(&r.error).to_string()
        }
        other => panic!("expected a RegisterExternalSession response, got {other:?}"),
    };
    let prepare = match decode(&frames[1]).await {
        ControlResponse::PrepareSession(r) => {
            serde_json::from_slice::<Result<serde_json::Value, String>>(&r.result_json)
                .expect("a PrepareSession result")
                .expect_err("a refused prepare is an error")
        }
        other => panic!("expected a PrepareSession response, got {other:?}"),
    };
    let cleanup = match decode(&frames[2]).await {
        ControlResponse::CleanupArenaWorkspace(r) => {
            serde_json::from_slice::<Result<(), String>>(&r.result_json)
                .expect("a CleanupArenaWorkspace result")
                .expect_err("a refused cleanup is an error")
        }
        other => panic!("expected a CleanupArenaWorkspace response, got {other:?}"),
    };
    // `CleanupWorkspace` is the same teardown reached through a different
    // key: a `cleanup_token` that nothing verifies (`cleanup_workspace_local`
    // checks only `is_empty()` before shelling out `ah agent workspace
    // cleanup`) and that a ZFS workspace derives deterministically from its
    // base dataset and branch id — both readable off this very socket. The
    // token below is a well-formed `zfs:branch:` one, so with the gate
    // removed the daemon spawns the real cleanup rather than refusing on the
    // shape.
    let socket_for_blocking = socket.clone();
    let token_frame = tokio::task::spawn_blocking(move || {
        from_a_sandbox(
            socket_for_blocking.as_path(),
            ControlRequest::CleanupWorkspace(CleanupWorkspaceRequest {
                request_id: 13,
                cleanup_token: b"zfs:branch:tank/ah/ses-victim".to_vec(),
                exec_path: b"/tmp/ses-victim".to_vec(),
            }),
        )
    })
    .await
    .expect("the sandboxed peer ran");
    let cleanup_token = match decode(&token_frame).await {
        ControlResponse::CleanupWorkspace(r) => {
            serde_json::from_slice::<Result<(), String>>(&r.result_json)
                .expect("a CleanupWorkspace result")
                .expect_err("a refused token cleanup is an error")
        }
        other => panic!("expected a CleanupWorkspace response, got {other:?}"),
    };

    for (what, refusal) in [
        ("RegisterExternalSession", &register),
        ("PrepareSession", &prepare),
        ("CleanupArenaWorkspace", &cleanup),
        ("CleanupWorkspace", &cleanup_token),
    ] {
        assert!(
            refusal.contains("a sandboxed process cannot steer a session"),
            "{what} must be refused by the gate rather than by its handler, got {refusal:?}"
        );
    }

    let _ = std::io::stdout().flush();
}

/// A viewer's `QueueWrite` reaches the daemon's queue writer only from a peer
/// that attests unsandboxed.
///
/// The write names a session and an organization and appends to that session's
/// queue, which its agent reads as instructions from Agent Harbor. A sandboxed
/// agent that could send it could address another session's input. The writer
/// here counts its calls, so the cell proves what matters: the sandboxed
/// peer's request was refused **before** the writer ran, not merely answered
/// with an error. The unsandboxed peer (this test process) reaches it.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel(env)]
async fn a_sandboxed_peer_cannot_write_a_session_queue_through_the_daemon() {
    let dir = tempfile::tempdir().expect("scratch");
    let socket = dir.path().join("tm.sock");
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = calls.clone();
    let writer: QueueWriter = Arc::new(move |payload: Vec<u8>, _peer: Option<i32>| {
        let counted = counted.clone();
        Box::pin(async move {
            counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(payload)
        })
    });
    tokio::spawn(serve_with(socket.clone(), None, Some(writer)));
    wait_for(&socket).await;

    let payload = br#"{"outcome":"mirrored"}"#.to_vec();
    let socket_for_blocking = socket.clone();
    let sandboxed_payload = payload.clone();
    let frame = tokio::task::spawn_blocking(move || {
        from_a_sandbox(
            socket_for_blocking.as_path(),
            ControlRequest::QueueWrite(QueueWriteWireRequest {
                request_id: 20,
                payload_json: sandboxed_payload,
            }),
        )
    })
    .await
    .expect("the sandboxed peer ran");
    // RA-M1b S4: the refusal is a typed `Failed` reply (not "write it
    // yourself"), carrying the gate's reason; an `Err(string)` was read by a
    // viewer as an absent daemon (`control_plane_write_gate.rs`).
    let refusal = match decode(&frame).await {
        ControlResponse::QueueWrite(r) => {
            let value = serde_json::from_slice::<Result<serde_json::Value, String>>(&r.result_json)
                .expect("a QueueWrite result")
                .expect("a refused queue write is a typed reply, not an error string");
            match serde_json::from_value::<ah_notification_routing::queue_forward::QueueWriteReply>(
                value,
            )
            .expect("a queue write reply")
            {
                ah_notification_routing::queue_forward::QueueWriteReply::Refused {
                    kind,
                    message,
                    ..
                } => {
                    assert!(!kind.falls_back_to_direct_write(), "{kind:?}");
                    message
                }
                other => panic!("expected a refusal, got {other:?}"),
            }
        }
        other => panic!("expected a QueueWrite response, got {other:?}"),
    };
    assert!(
        refusal.contains("a sandboxed process cannot steer a session"),
        "the queue write must be refused by the gate, got {refusal:?}"
    );
    assert_eq!(
        calls.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "the daemon performed a queue write on behalf of a sandboxed peer"
    );

    // The same request from an unsandboxed process (this one) is performed.
    let mut stream: ah_ipc::BoxedIpcStream =
        Box::new(ah_ipc::connect(&socket).await.expect("connect to the control socket"));
    let reply = ah_server::rpc::client::queue_write_on_stream(&mut stream, payload)
        .await
        .expect("an unsandboxed peer's queue write is performed");
    assert_eq!(reply, serde_json::json!({"outcome": "mirrored"}));
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);

    let _ = std::io::stdout().flush();
}

/// FHA-M4's forwarded read (`specs/Agent-Notification-Channel.md` § "The
/// forwarded read"): open to exactly the peers that can open `daemon.sqlite`
/// today. A sandboxed peer's `read` is refused by the same gate as a write,
/// before the writer runs, and an unsandboxed peer's reaches the writer with
/// its process id, which the writer bounds its held waits by.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel(env)]
async fn a_sandboxed_peer_cannot_read_a_session_queue_through_the_daemon() {
    use ah_notification_routing::queue_forward::{QueueWrite, QueueWriteReply, QueueWriteRequest};
    let dir = tempfile::tempdir().expect("scratch");
    let socket = dir.path().join("tm.sock");
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let peers = Arc::new(std::sync::Mutex::new(Vec::new()));
    let (counted, seen) = (calls.clone(), peers.clone());
    let writer: QueueWriter = Arc::new(move |_payload: Vec<u8>, peer: Option<i32>| {
        let (counted, seen) = (counted.clone(), seen.clone());
        Box::pin(async move {
            counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            seen.lock().expect("peers").push(peer);
            Ok(br#"{"outcome":"read","lifecycle":"live","events":[],"more":false}"#.to_vec())
        })
    });
    tokio::spawn(serve_with(socket.clone(), None, Some(writer)));
    wait_for(&socket).await;

    let payload = serde_json::to_vec(&QueueWriteRequest::new(
        dir.path().join("daemon.sqlite"),
        QueueWrite::Read {
            org_id: "default".to_string(),
            session_id: "another-session".to_string(),
            after: 0,
            wait_ms: 0,
            since_version: None,
        },
    ))
    .expect("encode the read");
    let socket_for_blocking = socket.clone();
    let sandboxed_payload = payload.clone();
    let frame = tokio::task::spawn_blocking(move || {
        from_a_sandbox(
            socket_for_blocking.as_path(),
            ControlRequest::QueueWrite(QueueWriteWireRequest {
                request_id: 21,
                payload_json: sandboxed_payload,
            }),
        )
    })
    .await
    .expect("the sandboxed peer ran");
    let refusal = match decode(&frame).await {
        ControlResponse::QueueWrite(r) => {
            let value = serde_json::from_slice::<Result<serde_json::Value, String>>(&r.result_json)
                .expect("a QueueWrite result")
                .expect("a refused read is a typed reply, not an error string");
            match serde_json::from_value::<QueueWriteReply>(value).expect("a queue write reply") {
                QueueWriteReply::Refused { kind, message, .. } => {
                    assert!(!kind.falls_back_to_direct_write(), "{kind:?}");
                    message
                }
                other => panic!("expected a refusal, got {other:?}"),
            }
        }
        other => panic!("expected a QueueWrite response, got {other:?}"),
    };
    assert!(
        refusal.contains("a sandboxed process cannot steer a session"),
        "the read must be refused by the gate, got {refusal:?}"
    );
    assert_eq!(
        calls.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "the daemon read a session queue on behalf of a sandboxed peer"
    );

    // The same read from an unsandboxed process (this one) reaches the writer,
    // with this process's id.
    let mut stream: ah_ipc::BoxedIpcStream =
        Box::new(ah_ipc::connect(&socket).await.expect("connect to the control socket"));
    ah_server::rpc::client::queue_write_on_stream(&mut stream, payload)
        .await
        .expect("an unsandboxed peer's read is served");
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    let own_pid = i32::try_from(std::process::id()).expect("a pid fits i32");
    assert_eq!(*peers.lock().expect("peers"), vec![Some(own_pid)]);

    let _ = std::io::stdout().flush();
}

/// Federated-Remote-Daemon M3's routed siblings of the attach: `StopSession`
/// means "end it" and `SendSessionPrompt` means "type into it", by exactly
/// the reading that put `AttachSessionTerminal` behind the gate.
///
/// Both reach a session only with an upstream configured, and none is here,
/// so the control that makes this cell meaningful is the **reason** in the
/// refusal: ungated, `route_session` reports that there is no upstream, and
/// the assertion below would fail on that text. The gate answers first, so
/// the peer is told it may not steer — which is the invariant, independently
/// of whether this particular daemon happens to be federated.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel(env)]
async fn a_sandboxed_peer_cannot_stop_or_prompt_a_routed_session() {
    let dir = tempfile::tempdir().expect("scratch");
    let socket = dir.path().join("tm.sock");
    tokio::spawn(serve(socket.clone(), None));
    wait_for(&socket).await;

    let socket_for_blocking = socket.clone();
    let frames = tokio::task::spawn_blocking(move || {
        let socket = socket_for_blocking.as_path();
        [
            from_a_sandbox(
                socket,
                ControlRequest::StopSession(StopSessionRequest {
                    request_id: 8,
                    session_id: b"ses-victim".to_vec(),
                    server: Vec::new(),
                    reason: b"because".to_vec(),
                }),
            ),
            from_a_sandbox(
                socket,
                ControlRequest::SendSessionPrompt(SendSessionPromptRequest {
                    request_id: 9,
                    session_id: b"ses-victim".to_vec(),
                    server: Vec::new(),
                    prompt_json: b"{}".to_vec(),
                }),
            ),
        ]
    })
    .await
    .expect("the sandboxed peers ran");

    let stop = match decode(&frames[0]).await {
        ControlResponse::StopSession(r) => route_failure(&r.result_json),
        other => panic!("expected a StopSession response, got {other:?}"),
    };
    let prompt = match decode(&frames[1]).await {
        ControlResponse::SendSessionPrompt(r) => route_failure(&r.result_json),
        other => panic!("expected a SendSessionPrompt response, got {other:?}"),
    };
    for (what, refusal) in [("StopSession", &stop), ("SendSessionPrompt", &prompt)] {
        assert!(
            refusal.contains("a sandboxed process cannot steer a session"),
            "{what} must be refused by the steering gate rather than by routing, got {refusal:?}"
        );
    }

    let _ = std::io::stdout().flush();
}
