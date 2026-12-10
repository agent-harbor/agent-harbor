// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! FHA-M9 (G2): a direct session's relayed prompt, on a hub of several
//! replicas (`specs/REST-Service/API.md`, the async prompt route; the
//! replicated-hub paragraph there).
//!
//! - A prompt a caller sends to replica A, for a daemon whose reverse stream
//!   replica B holds, is relayed by B under B's own relay window: past it, A
//!   answers `Relayed` as B would, instead of holding the caller for the
//!   origin's answer.
//! - Each `prompt_delivery` frame the relaying replica publishes reaches the
//!   session's event streams on every live peer. A peer publishes the frames it
//!   is sent on its own streams only and never sends them on. A subscriber to
//!   another session sees none of them, and a dead peer delays neither the
//!   caller's answer nor the other peers' frames.
//!
//! Replicas A, B and C run in this process, each with its own server state,
//! and each serves its internal endpoint on a real mutual-TLS listener with
//! certificates from a CA the test generates. They share one real database
//! for their node leases and the daemon streams' presence rows, as the
//! replicas of a hub share PostgreSQL.
//!
//! **The one stand-in, and why:** the daemon. The test holds B's end of the
//! daemon's reverse stream (`DaemonChannels::open`), reads the prompt B sends
//! down it, and answers when the test says so, as the daemon's channel
//! answers. A real daemon cannot be made to answer after the relay window on
//! cue, and that timing is what is tested.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use ah_local_db::{DaemonChannelStore, Database, ServerNodeStore, TenantContext};
use ah_rest_api_contract::{
    DIRECT_SESSION_ORIGIN_HEADER, DaemonDiffAnswer, DirectSessionRegistration,
    SessionPromptRequest, SessionStatus,
};
use ah_rest_server::ServerConfig;
use ah_rest_server::daemon_channel::{
    DaemonChannelRequest, OpenedChannel, PROMPT_RELAY_WAIT, PromptRelay, PublishedPromptDelivery,
};
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::handlers::{direct_sessions, sessions};
use ah_rest_server::replica_forward::{
    InternalTls, PROMPT_DELIVERY_PEER_TIMEOUT, ReplicaPeers, internal_router,
};
use ah_rest_server::state::AppState;
use ah_rest_server::tls_serve::{FixedServerTls, serve_tls};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::{Extension, Json};
use futures::StreamExt as _;
use tokio::sync::broadcast;

const SESSION: &str = "relayed-session";
const OTHER_SESSION: &str = "another-session";
const ORIGIN: &str = "origin-device";

fn org() -> String {
    TenantContext::default().org_id().as_str().to_string()
}

fn issue(ca: &(rcgen::Certificate, rcgen::KeyPair), node: &str) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    let mut params = rcgen::CertificateParams::new(vec!["localhost".to_string()]).unwrap();
    params.distinguished_name.push(rcgen::DnType::CommonName, node);
    params.subject_alt_names.push(rcgen::SanType::IpAddress(std::net::IpAddr::from([
        127, 0, 0, 1,
    ])));
    params.extended_key_usages = vec![
        rcgen::ExtendedKeyUsagePurpose::ServerAuth,
        rcgen::ExtendedKeyUsagePurpose::ClientAuth,
    ];
    let key = rcgen::KeyPair::generate().unwrap();
    let cert = params.signed_by(&key, &ca.0, &ca.1).unwrap();
    (
        cert.pem().into_bytes(),
        key.serialize_pem().into_bytes(),
        ca.0.pem().into_bytes(),
    )
}

fn internal_ca() -> (rcgen::Certificate, rcgen::KeyPair) {
    let mut params = rcgen::CertificateParams::default();
    params.distinguished_name.push(rcgen::DnType::CommonName, "test internal CA");
    params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    params.key_usages = vec![rcgen::KeyUsagePurpose::KeyCertSign];
    let key = rcgen::KeyPair::generate().unwrap();
    let cert = params.self_signed(&key).unwrap();
    (cert, key)
}

/// One replica: its server state, with its peers installed, serving its
/// internal endpoint.
struct Replica {
    state: AppState,
    _abort: Box<dyn std::any::Any + Send>,
}

async fn replica(
    dir: &std::path::Path,
    node: &str,
    pool: &ah_local_db::AnyPool,
    ca: &(rcgen::Certificate, rcgen::KeyPair),
    peer_timeout: Duration,
) -> Replica {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: dir.join(format!("{node}.sqlite")).to_string_lossy().to_string(),
        recordings_dir: Some(dir.join(format!("{node}-recordings"))),
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config).await.expect("the state");
    let (state, abort) = deps.into_state_with_abort_handles();
    for session in [SESSION, OTHER_SESSION] {
        register(&state, session).await;
    }
    let (chain, key, ca_pem) = issue(ca, node);
    let tls = InternalTls::from_pem(&chain, &key, &ca_pem).expect("the replica's TLS");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!(
        "https://127.0.0.1:{}",
        listener.local_addr().unwrap().port()
    );
    tokio::spawn(serve_tls(
        listener,
        internal_router(state.clone(), None),
        Arc::new(FixedServerTls(tls.server)),
        true,
        std::future::pending::<()>(),
    ));
    ServerNodeStore::new(pool).register(node, "v", &url).await.unwrap();
    let peers = ReplicaPeers::with_prompt_delivery_peer_timeout(
        node.to_string(),
        pool.clone(),
        tls.client,
        30,
        peer_timeout,
    );
    state.daemon_channels.install_peers(peers);
    Replica {
        state,
        _abort: Box::new(abort),
    }
}

/// The origin's direct session `session_id`, registered in `state`'s database.
async fn register(state: &AppState, session_id: &str) {
    let mut headers = HeaderMap::new();
    headers.insert(
        DIRECT_SESSION_ORIGIN_HEADER,
        HeaderValue::from_static(ORIGIN),
    );
    let registered = direct_sessions::register_direct_session(
        Extension(TenantContext::default()),
        None,
        State(state.clone()),
        Path(session_id.to_string()),
        headers,
        Json(DirectSessionRegistration {
            agent: Some("claude-code".to_string()),
            ..DirectSessionRegistration::bare(SessionStatus::Running)
        }),
    )
    .await
    .unwrap_or_else(|refusal| panic!("registration refused: {}", refusal.status()));
    assert_eq!(registered.status(), StatusCode::CREATED);
}

/// Replicas A, B and (when `with_c`) C on one database, and the origin's
/// reverse stream, held by B and recorded as B's.
struct Hub {
    _dir: tempfile::TempDir,
    db: Database,
    a: Replica,
    b: Replica,
    c: Option<Replica>,
    stream: OpenedChannel,
}

async fn hub(with_c: bool) -> Hub {
    hub_with_peer_timeout(with_c, PROMPT_DELIVERY_PEER_TIMEOUT).await
}

async fn hub_with_peer_timeout(with_c: bool, peer_timeout: Duration) -> Hub {
    let dir = tempfile::tempdir().unwrap();
    let db = Database::open_in_memory().await.expect("the database");
    let pool = db.pool().clone();
    let ca = internal_ca();
    let a = replica(dir.path(), "a", &pool, &ca, peer_timeout).await;
    let b = replica(dir.path(), "b", &pool, &ca, peer_timeout).await;
    let c = if with_c {
        Some(replica(dir.path(), "c", &pool, &ca, peer_timeout).await)
    } else {
        None
    };
    let stream = b.state.daemon_channels.open(&org(), ORIGIN);
    let presence = DaemonChannelStore::new(&pool);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let owner = presence.live_owner(&org(), ORIGIN).await.unwrap();
        if owner.is_some_and(|owner| owner.owner_node == "b") {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "b never recorded the origin's stream as its own"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    Hub {
        _dir: dir,
        db,
        a,
        b,
        c,
        stream,
    }
}

fn prompt(operation_id: &str) -> SessionPromptRequest {
    SessionPromptRequest {
        prompt: "please rebase".to_string(),
        from: None,
        operation_id: Some(operation_id.to_string()),
    }
}

fn origin_answer(operation_id: &str) -> serde_json::Value {
    serde_json::json!({
        "sessionId": SESSION,
        "accepted": true,
        "operationId": operation_id,
        "deliveryState": "delivered",
        "promptStatus": "delivered",
    })
}

/// Send `operation_id`'s prompt through A and wait for A's answer, with B
/// taking the prompt off the origin's stream and not answering it. Returns
/// A's outcome, how long A took, and the id B sent the prompt under.
async fn relay_through_a(
    hub: &mut Hub,
    operation_id: &str,
) -> (Result<PromptRelay, String>, Duration, String) {
    let started = tokio::time::Instant::now();
    let channels = hub.a.state.daemon_channels.clone();
    let operation = operation_id.to_string();
    let asking = tokio::spawn(async move {
        channels
            .request_prompt_relayed(&org(), ORIGIN, SESSION, prompt(&operation))
            .await
            .map_err(|error| format!("{error:?}"))
    });
    let sent = tokio::time::timeout(Duration::from_secs(10), hub.stream.requests.recv())
        .await
        .expect("b asks the origin")
        .expect("the stream stays open");
    let DaemonChannelRequest::Prompt { id, session_id, .. } = sent else {
        panic!("expected a prompt, got {sent:?}");
    };
    assert_eq!(session_id, SESSION);
    // Bounded: a forward that waits for the origin's answer never returns
    // while the origin does not answer.
    let outcome = tokio::time::timeout(PROMPT_RELAY_WAIT + Duration::from_secs(8), asking)
        .await
        .map(|joined| joined.expect("the caller's task"))
        .unwrap_or_else(|_| Err("a did not answer within the relay window".to_string()));
    (outcome, started.elapsed(), id)
}

/// The next frame of `receiver` for `operation_id`, within `wait`.
async fn next_frame(
    receiver: &mut broadcast::Receiver<PublishedPromptDelivery>,
    operation_id: &str,
    wait: Duration,
) -> Option<PublishedPromptDelivery> {
    tokio::time::timeout(wait, async {
        loop {
            match receiver.recv().await {
                Ok(frame) if frame.delivery.operation_id == operation_id => return frame,
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => std::future::pending().await,
            }
        }
    })
    .await
    .ok()
}

/// How many frames for `operation_id` `receiver` holds now.
fn frames_now(
    receiver: &mut broadcast::Receiver<PublishedPromptDelivery>,
    operation_id: &str,
) -> usize {
    let mut count = 0;
    while let Ok(frame) = receiver.try_recv() {
        if frame.delivery.operation_id == operation_id {
            count += 1;
        }
    }
    count
}

/// The origin answers the prompt B sent under `id`, late.
fn answer_late(hub: &Hub, id: &str, operation_id: &str) {
    assert!(
        hub.b.state.daemon_channels.answer_json(
            &org(),
            ORIGIN,
            id,
            DaemonDiffAnswer {
                status: 200,
                body: origin_answer(operation_id),
            },
        ),
        "b keeps the relayed prompt's late answer"
    );
}

/// A prompt sent to A for the stream B holds, unanswered within the relay
/// window, is answered `Relayed` on A as it would be on B, and in about the
/// window's time. Fails when the forward waits for the origin's answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_prompt_relayed_through_a_peer_is_answered_relayed_within_the_window() {
    let mut hub = hub(false).await;
    let (outcome, took, _id) = relay_through_a(&mut hub, "op-window").await;
    assert_eq!(outcome, Ok(PromptRelay::Relayed), "took {took:?}");
    assert!(
        took < PROMPT_RELAY_WAIT + Duration::from_secs(3),
        "a answered after {took:?}, past b's relay window"
    );
}

/// The origin's late answer to a prompt relayed through A reaches the
/// session's subscribers on A, and a retry through A is answered with the
/// answer B keeps, without asking the origin again. Fails when the frame
/// stays on B.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_late_answer_of_a_prompt_relayed_through_a_peer_reaches_the_session_on_it() {
    let mut hub = hub(false).await;
    let mut on_a = hub.a.state.daemon_channels.subscribe_prompt_deliveries();
    let (outcome, _, id) = relay_through_a(&mut hub, "op-late").await;
    assert_eq!(outcome, Ok(PromptRelay::Relayed));
    answer_late(&hub, &id, "op-late");
    let frame = next_frame(&mut on_a, "op-late", Duration::from_secs(5))
        .await
        .expect("the late answer's frame reaches a");
    assert_eq!(frame.org_id, org());
    assert_eq!(frame.delivery.session_id, SESSION);
    assert_eq!(frame.delivery.status, 200);
    assert_eq!(frame.delivery.answer, Some(origin_answer("op-late")));

    let retried = hub
        .a
        .state
        .daemon_channels
        .request_prompt_relayed(&org(), ORIGIN, SESSION, prompt("op-late"))
        .await;
    assert_eq!(
        retried,
        Ok(PromptRelay::Answered(DaemonDiffAnswer {
            status: 200,
            body: origin_answer("op-late"),
        }))
    );
    assert!(
        hub.stream.requests.try_recv().is_err(),
        "the origin is not asked again"
    );
}

/// A peer publishes a frame it is sent on its own streams only: with three
/// replicas, each of A and C gets B's frame exactly once, and B publishes it
/// once. Fails when a peer sends a received frame on (A to C, and back to B).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_peer_never_sends_a_received_frame_on() {
    let mut hub = hub(true).await;
    let mut on_a = hub.a.state.daemon_channels.subscribe_prompt_deliveries();
    let mut on_b = hub.b.state.daemon_channels.subscribe_prompt_deliveries();
    let mut on_c = hub.c.as_ref().expect("c").state.daemon_channels.subscribe_prompt_deliveries();
    let (outcome, _, id) = relay_through_a(&mut hub, "op-once").await;
    assert_eq!(outcome, Ok(PromptRelay::Relayed));
    answer_late(&hub, &id, "op-once");
    assert!(next_frame(&mut on_c, "op-once", Duration::from_secs(5)).await.is_some());
    assert!(next_frame(&mut on_a, "op-once", Duration::from_secs(5)).await.is_some());
    // Long enough for a re-sent copy to arrive.
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(frames_now(&mut on_a, "op-once"), 0, "a got the frame once");
    assert_eq!(frames_now(&mut on_c, "op-once"), 0, "c got the frame once");
    assert_eq!(frames_now(&mut on_b, "op-once"), 1, "b published it once");
}

/// The text a session's event stream on `state` carries within `wait`.
async fn event_stream_text(state: &AppState, session_id: &str, wait: Duration) -> String {
    let sse = sessions::stream_session_events(
        Extension(TenantContext::default()),
        State(state.clone()),
        Path(session_id.to_string()),
        Query(HashMap::new()),
        HeaderMap::new(),
        axum::http::Extensions::new(),
    )
    .await
    .unwrap_or_else(|_| panic!("the event stream of {session_id}"));
    let mut body = axum::response::IntoResponse::into_response(sse).into_body().into_data_stream();
    let mut text = String::new();
    let _ = tokio::time::timeout(wait, async {
        while let Some(Ok(chunk)) = body.next().await {
            text.push_str(&String::from_utf8_lossy(&chunk));
        }
    })
    .await;
    text
}

/// A peer's frame reaches only the subscribers of its session: on A, the
/// relayed session's event stream carries the late answer's
/// `prompt_delivery`, and another session's carries none.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_peers_frame_reaches_only_the_subscribers_of_its_session() {
    let mut hub = hub(false).await;
    let watch = Duration::from_secs(8);
    let state_a = hub.a.state.clone();
    let relayed = tokio::spawn({
        let state = state_a.clone();
        async move { event_stream_text(&state, SESSION, watch).await }
    });
    let other =
        tokio::spawn(async move { event_stream_text(&state_a, OTHER_SESSION, watch).await });
    tokio::time::sleep(Duration::from_millis(500)).await;
    let (outcome, _, id) = relay_through_a(&mut hub, "op-scope").await;
    assert_eq!(outcome, Ok(PromptRelay::Relayed));
    answer_late(&hub, &id, "op-scope");
    let relayed = relayed.await.unwrap();
    let other = other.await.unwrap();
    assert!(
        relayed.contains("prompt_delivery") && relayed.contains("op-scope"),
        "the relayed session's stream on a carries the frame: {relayed}"
    );
    assert!(
        !other.contains("op-scope"),
        "another session's stream on a carries nothing of it: {other}"
    );
}

/// A peer that never answers costs only its own copy: with a hung replica
/// among B's live peers (sorted first), A still gets the frame well before
/// that peer's send times out, B publishes it locally at once, and A's caller
/// is answered within the relay window. The peer timeout is 20 s here and the
/// bounds are wide, so scheduler delay on a loaded host cannot pass for, or
/// hide, a wait for the hung peer. Fails when the fan-out waits for one peer
/// before the next (A's frame then comes after the full 20 s).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_dead_peer_delays_neither_the_answer_nor_the_other_peers_frames() {
    let mut hub = hub_with_peer_timeout(false, Duration::from_secs(20)).await;
    // A listener that takes connections and never answers: a hung replica
    // whose node lease still reads live.
    let dead = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dead_url = format!("https://127.0.0.1:{}", dead.local_addr().unwrap().port());
    tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((socket, _)) = dead.accept().await {
            held.push(socket);
        }
    });
    ServerNodeStore::new(hub.db.pool())
        .register("0-dead", "v", &dead_url)
        .await
        .unwrap();

    let mut on_a = hub.a.state.daemon_channels.subscribe_prompt_deliveries();
    let mut on_b = hub.b.state.daemon_channels.subscribe_prompt_deliveries();
    let (outcome, took, id) = relay_through_a(&mut hub, "op-dead").await;
    assert_eq!(outcome, Ok(PromptRelay::Relayed));
    assert!(
        took < PROMPT_RELAY_WAIT + Duration::from_secs(5),
        "a answered after {took:?}"
    );

    answer_late(&hub, &id, "op-dead");
    assert!(
        next_frame(&mut on_b, "op-dead", Duration::from_secs(5)).await.is_some(),
        "b publishes the frame locally at once"
    );
    assert!(
        next_frame(&mut on_a, "op-dead", Duration::from_secs(10)).await.is_some(),
        "a gets the frame within 10 s of the answer, before the hung peer's 20 s run out"
    );
}
