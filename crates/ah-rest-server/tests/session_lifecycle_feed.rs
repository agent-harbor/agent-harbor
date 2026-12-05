// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Federated-Remote-Daemon M2: `GET /api/v1/session-lifecycle/events`, the
//! coarse session lifecycle feed, against the real server (database session
//! store, authentication middleware): the resync it asks for without a
//! usable cursor, the live changes, the exact replay after a cursor, and the
//! refusal of an unauthenticated caller. Tenant scoping is covered with the
//! other tenant-isolation tests (`tenant_isolation.rs`).

use std::sync::Arc;
use std::time::Duration;

use ah_rest_api_contract::{
    SessionLifecycleCaughtUp, SessionLifecycleEvent, SessionLifecycleKind, SessionLifecycleResync,
    SessionLifecycleResyncReason, SessionStatus,
};
use ah_rest_client::event_stream::{EventStream, SseEvent, SseItem};
use ah_rest_client::{AuthConfig, RestClient, RestClientError};
use ah_rest_server::test_harness::rest_harness::RestHarness;
use ah_rest_server::test_harness::test_controller::TestTaskController;
use futures::StreamExt;

const API_KEY: &str = "lifecycle-feed-fixture-key";
const FEED: &str = "/api/v1/session-lifecycle/events";

async fn harness() -> RestHarness {
    let config = ah_rest_server::ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("bind addr"),
        api_key: Some(API_KEY.to_string()),
        enable_cors: true,
        acp: ah_rest_server::config::AcpConfig {
            enabled: false,
            bind_addr: "127.0.0.1:0".parse().expect("acp addr"),
            ..ah_rest_server::config::AcpConfig::default()
        },
        ..ah_rest_server::ServerConfig::default()
    };
    RestHarness::start_with_config(Arc::new(TestTaskController::new()), config).await
}

fn client(harness: &RestHarness, auth: AuthConfig) -> RestClient {
    RestClient::from_url(&harness.rest_url, auth).expect("client")
}

/// The next event (keep-alives skipped), within five seconds.
async fn next_event(stream: &mut EventStream) -> SseEvent {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match stream.next().await {
                Some(Ok(SseItem::Event(event))) => return event,
                Some(Ok(SseItem::Comment(_))) => {}
                other => panic!("the feed ended: {other:?}"),
            }
        }
    })
    .await
    .expect("a feed frame within 5 s")
}

fn lifecycle(event: &SseEvent) -> SessionLifecycleEvent {
    assert_eq!(event.event.as_deref(), Some("lifecycle"), "{event:?}");
    serde_json::from_str(&event.data).expect("a lifecycle frame")
}

fn resync(event: &SseEvent) -> SessionLifecycleResync {
    assert_eq!(event.event.as_deref(), Some("resync"), "{event:?}");
    serde_json::from_str(&event.data).expect("a resync frame")
}

#[tokio::test]
async fn the_feed_resyncs_without_a_cursor_streams_live_and_replays_exactly_after_one() {
    let harness = harness().await;
    let api = client(&harness, AuthConfig::with_api_key(API_KEY));

    let mut feed = api.open_event_stream(FEED).await.expect("open the feed");
    let first = resync(&next_event(&mut feed).await);
    assert_eq!(first.reason, SessionLifecycleResyncReason::NoCursor);

    let id = harness.create_session().await;
    let created_frame = next_event(&mut feed).await;
    let created = lifecycle(&created_frame);
    assert_eq!(created.kind, SessionLifecycleKind::SessionCreated);
    assert_eq!(created.session_id, id);
    assert_eq!(created.status, SessionStatus::Queued);
    assert_eq!(created.agent.as_deref(), Some("claude"));
    harness.set_session_status(&id, SessionStatus::Running).await;
    let running_frame = next_event(&mut feed).await;
    let running = lifecycle(&running_frame);
    assert_eq!(running.kind, SessionLifecycleKind::SessionStatusChanged);
    assert_eq!(running.previous_status, Some(SessionStatus::Queued));
    let cursor = running_frame.id.clone().expect("lifecycle frames carry a cursor");
    drop(feed);

    // Changes while nobody listens are replayed exactly, then `caught_up`.
    let other = harness.create_session().await;
    harness.set_session_status(&id, SessionStatus::Failed).await;
    let mut resumed =
        api.open_event_stream(&format!("{FEED}?after={cursor}")).await.expect("resume");
    let replayed: Vec<_> = vec![
        lifecycle(&next_event(&mut resumed).await),
        lifecycle(&next_event(&mut resumed).await),
    ];
    assert_eq!(
        replayed.iter().map(|e| (e.session_id.clone(), e.kind)).collect::<Vec<_>>(),
        vec![
            (other.clone(), SessionLifecycleKind::SessionCreated),
            (id.clone(), SessionLifecycleKind::SessionCompleted),
        ]
    );
    let caught_up = next_event(&mut resumed).await;
    assert_eq!(caught_up.event.as_deref(), Some("caught_up"));
    let caught_up: SessionLifecycleCaughtUp =
        serde_json::from_str(&caught_up.data).expect("caught_up frame");
    assert_eq!(caught_up.replayed, 2);
    // And live after it.
    harness.set_session_status(&other, SessionStatus::Running).await;
    assert_eq!(lifecycle(&next_event(&mut resumed).await).session_id, other);
    drop(resumed);

    // The standard reconnect header works as the query does.
    let by_header = reqwest::Client::new()
        .get(format!("{}{FEED}", harness.rest_url))
        .header("Authorization", format!("ApiKey {API_KEY}"))
        .header("Last-Event-ID", &caught_up.cursor)
        .send()
        .await
        .expect("request");
    assert!(by_header.status().is_success());
    let mut body = by_header.bytes_stream();
    let first_chunk = tokio::time::timeout(Duration::from_secs(5), body.next())
        .await
        .expect("a chunk")
        .expect("a chunk")
        .expect("bytes");
    let text = String::from_utf8_lossy(&first_chunk);
    assert!(
        text.contains("event: lifecycle") || text.contains("event: caught_up"),
        "{text}"
    );
    assert!(
        !text.contains("event: resync"),
        "a valid header cursor resumes: {text}"
    );
    drop(body);

    // A cursor of another epoch (a restarted server) or a malformed one asks
    // for a resync instead of a replay.
    for (after, reason) in [
        (
            "0123456789abcdef-1",
            SessionLifecycleResyncReason::UnknownEpoch,
        ),
        ("not-a-cursor!", SessionLifecycleResyncReason::InvalidCursor),
    ] {
        let mut stream = api
            .open_event_stream(&format!("{FEED}?after={}", urlencode(after)))
            .await
            .expect("open");
        assert_eq!(
            resync(&next_event(&mut stream).await).reason,
            reason,
            "{after}"
        );
    }
    harness.shutdown();
}

fn urlencode(value: &str) -> String {
    value
        .bytes()
        .map(|byte| match byte {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' => (byte as char).to_string(),
            other => format!("%{other:02X}"),
        })
        .collect()
}

#[tokio::test]
async fn the_feed_refuses_an_unauthenticated_caller() {
    let harness = harness().await;
    for auth in [AuthConfig::default(), AuthConfig::with_api_key("wrong-key")] {
        match client(&harness, auth).open_event_stream(FEED).await {
            Err(RestClientError::ServerError { status, .. }) => {
                assert_eq!(status.as_u16(), 401)
            }
            Err(RestClientError::Auth(_)) => {}
            Err(other) => panic!("unexpected error: {other:?}"),
            Ok(_) => panic!("an unauthenticated caller must not get the feed"),
        }
    }
    harness.shutdown();
}

/// Register `id` as a direct session of the machine `lifecycle-feed-origin`
/// on the server at `rest_url` (`PUT /api/v1/sessions/{id}/direct`).
async fn register_direct(rest_url: &str, id: &str, status: SessionStatus) {
    use ah_rest_api_contract::{DIRECT_SESSION_ORIGIN_HEADER, DirectSessionRegistration};

    let response = reqwest::Client::new()
        .put(format!("{rest_url}/api/v1/sessions/{id}/direct"))
        .header("Authorization", format!("ApiKey {API_KEY}"))
        .header(DIRECT_SESSION_ORIGIN_HEADER, "lifecycle-feed-origin")
        .json(&DirectSessionRegistration {
            agent: Some("claude-code".to_string()),
            ..DirectSessionRegistration::bare(status)
        })
        .send()
        .await
        .expect("register");
    assert!(response.status().is_success(), "{response:?}");
}

/// A session another machine's daemon registers (`PUT /api/v1/sessions/{id}/direct`)
/// reaches the feed like any other: its first registration as a creation,
/// a re-registration that changes its status as that change, and one that
/// changes nothing as nothing. The registration writes the session's row
/// itself, not through the session store's writes that record every other
/// change; before it reached the journal, a daemon following this server
/// learned of a direct session only at its next resync, while this server's
/// inbox already served it, so the daemon's merged inbox held items whose
/// session the daemon answered 404 for.
///
/// @tag rest
/// @spec specs/Remote-Mode.md#32-adaptive-traffic-throttling-smart-subscriptions
#[tokio::test]
async fn a_direct_session_registration_reaches_the_feed() {
    let harness = harness().await;
    let api = client(&harness, AuthConfig::with_api_key(API_KEY));
    let mut feed = api.open_event_stream(FEED).await.expect("open the feed");
    assert_eq!(
        resync(&next_event(&mut feed).await).reason,
        SessionLifecycleResyncReason::NoCursor
    );

    let id = uuid::Uuid::new_v4().to_string();
    register_direct(&harness.rest_url, &id, SessionStatus::Running).await;
    let created = lifecycle(&next_event(&mut feed).await);
    assert_eq!(created.kind, SessionLifecycleKind::SessionCreated);
    assert_eq!(created.session_id, id);
    assert_eq!(created.status, SessionStatus::Running);

    // An unchanged re-registration (a daemon re-registers every session on
    // each new connection) publishes nothing; the completion that follows is
    // the next frame.
    register_direct(&harness.rest_url, &id, SessionStatus::Running).await;
    register_direct(&harness.rest_url, &id, SessionStatus::Completed).await;
    let completed = lifecycle(&next_event(&mut feed).await);
    assert_eq!(completed.kind, SessionLifecycleKind::SessionCompleted);
    assert_eq!(completed.session_id, id);
    assert_eq!(completed.previous_status, Some(SessionStatus::Running));
    harness.shutdown();
}

/// After a server restart its journal has published nothing, so a
/// re-registration is compared with the status the row held: the daemons
/// re-registering every session as they reconnect publish nothing for an
/// unchanged one (they resync from the session list anyway), and a status
/// that changed while the server was down is published as that change, never
/// as a second creation.
///
/// @tag rest
/// @spec specs/Remote-Mode.md#32-adaptive-traffic-throttling-smart-subscriptions
#[tokio::test]
async fn a_re_registration_after_a_restart_publishes_only_a_changed_status() {
    let first = harness().await;
    let unchanged = uuid::Uuid::new_v4().to_string();
    let changed = uuid::Uuid::new_v4().to_string();
    register_direct(&first.rest_url, &unchanged, SessionStatus::Running).await;
    register_direct(&first.rest_url, &changed, SessionStatus::Running).await;
    let database = Arc::clone(&first.db);
    first.shutdown();

    let config = ah_rest_server::ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("bind addr"),
        api_key: Some(API_KEY.to_string()),
        enable_cors: true,
        acp: ah_rest_server::config::AcpConfig {
            enabled: false,
            bind_addr: "127.0.0.1:0".parse().expect("acp addr"),
            ..ah_rest_server::config::AcpConfig::default()
        },
        ..ah_rest_server::ServerConfig::default()
    };
    let second = RestHarness::start_with_config_and_database(
        Arc::new(TestTaskController::new()),
        config,
        database,
    )
    .await;
    let api = client(&second, AuthConfig::with_api_key(API_KEY));
    let mut feed = api.open_event_stream(FEED).await.expect("open the feed");
    assert_eq!(
        resync(&next_event(&mut feed).await).reason,
        SessionLifecycleResyncReason::NoCursor
    );

    register_direct(&second.rest_url, &unchanged, SessionStatus::Running).await;
    register_direct(&second.rest_url, &changed, SessionStatus::Completed).await;
    let frame = lifecycle(&next_event(&mut feed).await);
    assert_eq!(
        frame.session_id, changed,
        "the unchanged one published: {frame:?}"
    );
    assert_eq!(frame.kind, SessionLifecycleKind::SessionCompleted);
    assert_eq!(frame.previous_status, Some(SessionStatus::Running));
    second.shutdown();
}

/// The resyncs sent so far for `reason` (`ah_hub_lifecycle_feed_resyncs_total`).
fn resyncs_sent(reason: &str) -> u64 {
    ah_hub_metrics::hub().lifecycle_feed_resyncs_total.with(&[reason]).get()
}

/// REST-Service/API.md HPA-AREQ4: each resync frame the feed sends is
/// counted by its reason, as it is sent. Each one makes a daemon read the
/// whole session list, so the count tells a resync storm from a quiet feed.
///
/// Revert check: no count in `resync_frame`: both counts stay where they
/// were.
#[tokio::test]
async fn test_each_lifecycle_resync_sent_is_counted_by_its_reason() {
    let harness = harness().await;
    let api = client(&harness, AuthConfig::with_api_key(API_KEY));
    let (no_cursor, invalid) = (resyncs_sent("no_cursor"), resyncs_sent("invalid_cursor"));

    let mut feed = api.open_event_stream(FEED).await.expect("open the feed");
    assert_eq!(
        resync(&next_event(&mut feed).await).reason,
        SessionLifecycleResyncReason::NoCursor
    );
    let mut malformed = api
        .open_event_stream(&format!("{FEED}?after={}", urlencode("not-a-cursor!")))
        .await
        .expect("open");
    assert_eq!(
        resync(&next_event(&mut malformed).await).reason,
        SessionLifecycleResyncReason::InvalidCursor
    );

    assert_eq!(
        (
            resyncs_sent("no_cursor") - no_cursor,
            resyncs_sent("invalid_cursor") - invalid
        ),
        (1, 1),
        "each resync frame sent is counted once, by its reason"
    );
    harness.shutdown();
}
