// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! FES-M2 (`milestones/2026-11-03-Front-End-Surfaces.milestones.org`): every
//! session on the lifecycle feed, direct sessions included, with the
//! front-end it was started from (`specs/Session-Lifecycle.md` § Every
//! Session on the Lifecycle Feed, FES-AREQ9 and FES-AREQ10;
//! `specs/REST-Service/API.md` § Session Lifecycle Feed).
//!
//! Against the real server (database session store, authentication, the
//! recording upload routes): a direct session's registrations reach
//! `GET /api/v1/session-lifecycle/events` without adding anything to the
//! recording its origin uploads, its deletion is announced, and every frame
//! and every row of `GET /api/v1/sessions` carries `originFrontEnd`.

// A failing test prints its log's path and size on stderr (AGENTS.md § Test
// writing guidelines), which the workspace's `eprintln!` ban would refuse.
#![allow(clippy::disallowed_methods)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ah_domain_types::OriginFrontEnd;
use ah_recorder::format::{EVENT_TAG_AGENT_MESSAGE, RecAgentEvent, Record};
use ah_rest_api_contract::{
    CreateTaskRequest, DIRECT_SESSION_ORIGIN_HEADER, DirectSessionRegistration,
    RecordingAppendResponse, SessionLifecycleEvent, SessionLifecycleKind, SessionLifecycleResync,
    SessionLifecycleResyncReason, SessionListResponse, SessionStatus,
};
use ah_rest_client::event_stream::{EventStream, SseEvent, SseItem};
use ah_rest_client::{AuthConfig, RestClient};
use ah_rest_server::models::SessionStore as _;
use ah_rest_server::test_harness::rest_harness::RestHarness;
use ah_rest_server::test_harness::test_controller::TestTaskController;
use futures::StreamExt;

const API_KEY: &str = "direct-session-lifecycle-key";
const FEED: &str = "/api/v1/session-lifecycle/events";
const ORIGIN: &str = "direct-lifecycle-origin";
const AHR_FRAMES_CONTENT_TYPE: &str = "application/vnd.ah.ahr-frames";

/// The test's log: every step goes to its own file, printed (path and size)
/// only when the test fails (AGENTS.md § Test writing guidelines).
struct TestLog {
    path: PathBuf,
    lines: Vec<String>,
}

impl TestLog {
    fn new(test: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-direct-session-lifecycle");
        std::fs::create_dir_all(&dir).expect("log dir");
        let path = dir.join(format!("{test}-{}.log", uuid::Uuid::new_v4().simple()));
        Self {
            path,
            lines: Vec::new(),
        }
    }

    fn record(&mut self, line: impl Into<String>) {
        self.lines.push(line.into());
        let _ = std::fs::write(&self.path, self.lines.join("\n"));
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            eprintln!("test log: {} ({size} bytes)", self.path.display());
        }
    }
}

fn config(recordings: &Path) -> ah_rest_server::ServerConfig {
    ah_rest_server::ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("bind addr"),
        api_key: Some(API_KEY.to_string()),
        enable_cors: true,
        recordings_dir: Some(recordings.to_path_buf()),
        acp: ah_rest_server::config::AcpConfig {
            enabled: false,
            bind_addr: "127.0.0.1:0".parse().expect("acp addr"),
            ..ah_rest_server::config::AcpConfig::default()
        },
        ..ah_rest_server::ServerConfig::default()
    }
}

/// A server built from the production dependencies, as `ah serve` builds
/// one: unlike [`RestHarness`], it writes the recordings direct sessions
/// upload (its AHR event writers follow `recordings_dir`). Returns its base
/// URL and the task serving it.
async fn uploading_server(recordings: &Path) -> (String, tokio::task::JoinHandle<()>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("local addr");
    drop(listener);
    let config = ah_rest_server::ServerConfig {
        bind_addr: addr,
        ..config(recordings)
    };
    let deps =
        ah_rest_server::dependencies::DefaultServerDependencies::new_read_only(config.clone())
            .await
            .expect("server dependencies");
    let (state, mut abort_handles) = deps.into_state_with_abort_handles();
    let server = ah_rest_server::Server::with_state(config, state).await.expect("server");
    let handle = tokio::spawn(async move {
        server.run().await.expect("server run");
        for abort in abort_handles.drain(..) {
            abort.abort();
        }
    });
    let base_url = format!("http://{addr}");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while reqwest::get(format!("{base_url}/api/v1/healthz"))
        .await
        .map_or(true, |response| !response.status().is_success())
    {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the server did not come up"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    (base_url, handle)
}

async fn harness(recordings: &Path) -> RestHarness {
    RestHarness::start_with_config(Arc::new(TestTaskController::new()), config(recordings)).await
}

/// The feed of the server at `rest_url`, past the `resync` a cursor-less
/// subscription starts with.
async fn open_feed_at(rest_url: &str) -> EventStream {
    let api = RestClient::from_url(rest_url, AuthConfig::with_api_key(API_KEY)).expect("client");
    let mut feed = api.open_event_stream(FEED).await.expect("open the feed");
    let first = next_event(&mut feed).await;
    assert_eq!(first.event.as_deref(), Some("resync"), "{first:?}");
    let resync: SessionLifecycleResync = serde_json::from_str(&first.data).expect("resync");
    assert_eq!(resync.reason, SessionLifecycleResyncReason::NoCursor);
    feed
}

/// [`open_feed_at`] the harness's server.
async fn open_feed(harness: &RestHarness) -> EventStream {
    open_feed_at(&harness.rest_url).await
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

/// The next `lifecycle` frame, its raw JSON checked for `originFrontEnd`
/// (the wire carries it on every frame, never omitted).
async fn next_lifecycle(stream: &mut EventStream, log: &mut TestLog) -> SessionLifecycleEvent {
    let event = next_event(stream).await;
    log.record(format!("frame {:?}: {}", event.event, event.data));
    assert_eq!(event.event.as_deref(), Some("lifecycle"), "{event:?}");
    let raw: serde_json::Value = serde_json::from_str(&event.data).expect("json");
    assert!(
        raw.get("originFrontEnd").is_some_and(serde_json::Value::is_string),
        "a lifecycle frame without originFrontEnd: {}",
        event.data
    );
    serde_json::from_value(raw).expect("a lifecycle frame")
}

/// `PUT /api/v1/sessions/{id}/direct` as the machine [`ORIGIN`].
async fn register(
    rest_url: &str,
    id: &str,
    status: SessionStatus,
    origin_front_end: Option<OriginFrontEnd>,
) {
    let response = reqwest::Client::new()
        .put(format!("{rest_url}/api/v1/sessions/{id}/direct"))
        .header("Authorization", format!("ApiKey {API_KEY}"))
        .header(DIRECT_SESSION_ORIGIN_HEADER, ORIGIN)
        .json(&DirectSessionRegistration {
            agent: Some("claude-code".to_string()),
            origin_front_end,
            ..DirectSessionRegistration::bare(status)
        })
        .send()
        .await
        .expect("register");
    assert!(response.status().is_success(), "{response:?}");
}

fn agent_record(seq: u32) -> Record {
    Record::AgentEvent(RecAgentEvent::new(
        1_000_000 + u64::from(seq),
        seq,
        EVENT_TAG_AGENT_MESSAGE,
        format!("uploaded frame {seq}").into_bytes(),
    ))
}

/// Upload the origin's records `seqs` (`POST .../recording/append`), returning
/// the sequence number the server acknowledges.
async fn upload(rest_url: &str, id: &str, seqs: std::ops::RangeInclusive<u32>) -> u64 {
    let mut body = Vec::new();
    for seq in seqs.clone() {
        let mut encoded = Vec::new();
        agent_record(seq).write_to(&mut encoded).expect("encode");
        body.extend_from_slice(&(encoded.len() as u32).to_le_bytes());
        body.extend_from_slice(&encoded);
    }
    let count = seqs.clone().count().to_string();
    let last = seqs.end().to_string();
    let response = reqwest::Client::new()
        .post(format!("{rest_url}/api/v1/sessions/{id}/recording/append"))
        .header("Authorization", format!("ApiKey {API_KEY}"))
        .header(DIRECT_SESSION_ORIGIN_HEADER, ORIGIN)
        .header("Content-Type", AHR_FRAMES_CONTENT_TYPE)
        .header("X-AH-Last-Event-Seq", last)
        .header("X-AH-Frame-Count", count)
        .body(body)
        .send()
        .await
        .expect("upload");
    assert!(response.status().is_success(), "{response:?}");
    response
        .json::<RecordingAppendResponse>()
        .await
        .expect("append answer")
        .acknowledged_seq
}

fn recording_len(recordings: &Path, id: &str) -> u64 {
    let path = ah_rest_server::ahr_events::events_ahr_path(recordings, id);
    std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0)
}

/// The `originFrontEnd` of `id`'s row in `GET /api/v1/sessions`, as the wire
/// spells it.
async fn listed_origin(rest_url: &str, id: &str) -> String {
    let body: serde_json::Value = reqwest::Client::new()
        .get(format!("{rest_url}/api/v1/sessions"))
        .header("Authorization", format!("ApiKey {API_KEY}"))
        .send()
        .await
        .expect("list")
        .json()
        .await
        .expect("list json");
    // Every row carries it, not only this one.
    let items = body["items"].as_array().expect("items");
    for item in items {
        assert!(
            item["originFrontEnd"].is_string(),
            "a row without originFrontEnd: {item}"
        );
    }
    let _: SessionListResponse = serde_json::from_value(body.clone()).expect("typed list");
    items
        .iter()
        .find(|item| item["id"] == id)
        .map(|item| item["originFrontEnd"].as_str().expect("string").to_string())
        .unwrap_or_else(|| panic!("{id} is not listed: {body}"))
}

async fn delete(rest_url: &str, id: &str) {
    let response = reqwest::Client::new()
        .delete(format!("{rest_url}/api/v1/sessions/{id}"))
        .header("Authorization", format!("ApiKey {API_KEY}"))
        .send()
        .await
        .expect("delete");
    assert!(response.status().is_success(), "{response:?}");
}

/// A direct session's first registration is `session_created` on the feed and
/// a re-registration that changes its status is `session_status_changed`,
/// each with the front-end the first registration named; a re-registration
/// with an unchanged status publishes nothing (negative control), and none of
/// them adds a record to the recording its origin uploads: the recording's
/// length is unchanged and the origin's next upload is acknowledged at its
/// own next sequence number. A re-registration naming another front-end does
/// not change the recorded one.
///
/// Falsifying mutation: routing the registration's write through the store's
/// lifecycle write (`SessionStore::insert_session` / `update_session`) records
/// a status event of the server's own, which grows the recording and takes
/// the sequence number the third upload needs.
///
/// @tag front-end-surfaces
/// @spec specs/Session-Lifecycle.md#every-session-on-the-lifecycle-feed-fes-m0
#[tokio::test(flavor = "multi_thread")]
async fn test_direct_session_registration_emits_lifecycle_created_without_recording_event() {
    let mut log = TestLog::new("registration_emits_created");
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let recordings = tmp.path().join("recordings");
    let (rest_url, server) = uploading_server(&recordings).await;
    let mut feed = open_feed_at(&rest_url).await;
    let id = uuid::Uuid::new_v4().to_string();

    register(
        &rest_url,
        &id,
        SessionStatus::Running,
        Some(OriginFrontEnd::AhLite),
    )
    .await;
    let created = next_lifecycle(&mut feed, &mut log).await;
    assert_eq!(created.kind, SessionLifecycleKind::SessionCreated);
    assert_eq!(created.session_id, id);
    assert_eq!(created.status, SessionStatus::Running);
    assert_eq!(created.origin_front_end, OriginFrontEnd::AhLite);

    assert_eq!(upload(&rest_url, &id, 1..=2).await, 2);
    let uploaded = recording_len(&recordings, &id);
    log.record(format!("recording after two uploads: {uploaded} bytes"));
    assert!(uploaded > 0, "the uploads were not recorded");

    // Unchanged: nothing. Changed (and naming another front-end): the change,
    // with the origin the first registration recorded.
    register(
        &rest_url,
        &id,
        SessionStatus::Running,
        Some(OriginFrontEnd::AhLite),
    )
    .await;
    register(
        &rest_url,
        &id,
        SessionStatus::Paused,
        Some(OriginFrontEnd::WebUi),
    )
    .await;
    let changed = next_lifecycle(&mut feed, &mut log).await;
    assert_eq!(
        changed.kind,
        SessionLifecycleKind::SessionStatusChanged,
        "{changed:?}"
    );
    assert_eq!(changed.session_id, id);
    assert_eq!(changed.status, SessionStatus::Paused);
    assert_eq!(changed.previous_status, Some(SessionStatus::Running));
    assert_eq!(changed.origin_front_end, OriginFrontEnd::AhLite);

    assert_eq!(
        recording_len(&recordings, &id),
        uploaded,
        "a registration added to the origin's recording"
    );
    assert_eq!(
        upload(&rest_url, &id, 3..=3).await,
        3,
        "the origin's next upload was not taken at its own sequence number"
    );
    assert_eq!(listed_origin(&rest_url, &id).await, "ah-lite");
    server.abort();
}

/// Deleting a direct session emits `session_removed` with its id and origin,
/// when the server deletes the row (operator decision 1, 2026-11-26).
///
/// @tag front-end-surfaces
/// @spec specs/Session-Lifecycle.md#every-session-on-the-lifecycle-feed-fes-m0
#[tokio::test(flavor = "multi_thread")]
async fn test_direct_session_removal_emits_lifecycle_removed() {
    let mut log = TestLog::new("removal_emits_removed");
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let harness = harness(&tmp.path().join("recordings")).await;
    let mut feed = open_feed(&harness).await;
    let id = uuid::Uuid::new_v4().to_string();

    register(
        &harness.rest_url,
        &id,
        SessionStatus::Running,
        Some(OriginFrontEnd::Cli),
    )
    .await;
    assert_eq!(
        next_lifecycle(&mut feed, &mut log).await.kind,
        SessionLifecycleKind::SessionCreated
    );
    delete(&harness.rest_url, &id).await;
    // Deleting a running session cancels it first.
    let removed = loop {
        let frame = next_lifecycle(&mut feed, &mut log).await;
        if frame.kind == SessionLifecycleKind::SessionRemoved {
            break frame;
        }
        assert_eq!(frame.session_id, id, "{frame:?}");
    };
    assert_eq!(removed.session_id, id);
    assert_eq!(removed.origin_front_end, OriginFrontEnd::Cli);
    harness.shutdown();
}

/// A direct session this server process never published (registered,
/// completed, then the server restarted) is still announced when it is
/// deleted, with its origin: the removal reads the row it deletes rather than
/// relying on what the journal published.
///
/// @tag front-end-surfaces
/// @spec specs/Session-Lifecycle.md#every-session-on-the-lifecycle-feed-fes-m0
#[tokio::test(flavor = "multi_thread")]
async fn a_direct_session_deleted_after_a_restart_is_announced_with_its_origin() {
    let mut log = TestLog::new("removal_after_restart");
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let recordings = tmp.path().join("recordings");
    let first = harness(&recordings).await;
    let id = uuid::Uuid::new_v4().to_string();
    register(
        &first.rest_url,
        &id,
        SessionStatus::Completed,
        Some(OriginFrontEnd::AhLite),
    )
    .await;
    let database = Arc::clone(&first.db);
    first.shutdown();

    let second = RestHarness::start_with_config_and_database(
        Arc::new(TestTaskController::new()),
        config(&recordings),
        database,
    )
    .await;
    let mut feed = open_feed(&second).await;
    delete(&second.rest_url, &id).await;
    let removed = next_lifecycle(&mut feed, &mut log).await;
    assert_eq!(
        removed.kind,
        SessionLifecycleKind::SessionRemoved,
        "{removed:?}"
    );
    assert_eq!(removed.session_id, id);
    assert_eq!(removed.status, SessionStatus::Completed);
    assert_eq!(removed.origin_front_end, OriginFrontEnd::AhLite);
    second.shutdown();
}

/// A session the server creates records the front-end its request names, on
/// its first frame and its row; a child that names none records its
/// parent's; a direct session whose daemon predates the field reads
/// `unknown`.
///
/// @tag front-end-surfaces
/// @spec specs/Session-Lifecycle.md#every-session-on-the-lifecycle-feed-fes-m0
#[tokio::test(flavor = "multi_thread")]
async fn every_session_carries_the_front_end_it_was_started_from() {
    let mut log = TestLog::new("origin_on_every_session");
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let harness = harness(&tmp.path().join("recordings")).await;
    let mut feed = open_feed(&harness).await;

    let parent = harness
        .session_store
        .create_session(&CreateTaskRequest {
            origin_front_end: Some(OriginFrontEnd::WebUi),
            ..RestHarness::sample_task_request()
        })
        .await
        .expect("create")
        .remove(0);
    let created = next_lifecycle(&mut feed, &mut log).await;
    assert_eq!(
        (created.session_id.as_str(), created.kind),
        (parent.as_str(), SessionLifecycleKind::SessionCreated)
    );
    assert_eq!(created.origin_front_end, OriginFrontEnd::WebUi);

    let child = harness
        .session_store
        .create_session(&CreateTaskRequest {
            parent_session_id: Some(parent.clone()),
            ..RestHarness::sample_task_request()
        })
        .await
        .expect("create child")
        .remove(0);
    let child_frame = next_lifecycle(&mut feed, &mut log).await;
    assert_eq!(child_frame.session_id, child);
    assert_eq!(
        child_frame.origin_front_end,
        OriginFrontEnd::WebUi,
        "the child did not inherit"
    );

    let legacy = uuid::Uuid::new_v4().to_string();
    register(&harness.rest_url, &legacy, SessionStatus::Running, None).await;
    let legacy_frame = next_lifecycle(&mut feed, &mut log).await;
    assert_eq!(legacy_frame.session_id, legacy);
    assert_eq!(legacy_frame.origin_front_end, OriginFrontEnd::Unknown);

    assert_eq!(listed_origin(&harness.rest_url, &parent).await, "webui");
    assert_eq!(listed_origin(&harness.rest_url, &child).await, "webui");
    assert_eq!(listed_origin(&harness.rest_url, &legacy).await, "unknown");
    harness.shutdown();
}

/// `PUT /api/v1/sessions/{id}/direct` as [`ORIGIN`], running, started at
/// `started_at`.
async fn register_started_at(rest_url: &str, id: &str, started_at: chrono::DateTime<chrono::Utc>) {
    let response = reqwest::Client::new()
        .put(format!("{rest_url}/api/v1/sessions/{id}/direct"))
        .header("Authorization", format!("ApiKey {API_KEY}"))
        .header(DIRECT_SESSION_ORIGIN_HEADER, ORIGIN)
        .json(&DirectSessionRegistration {
            agent: Some("claude-code".to_string()),
            started_at: Some(started_at),
            ..DirectSessionRegistration::bare(SessionStatus::Running)
        })
        .send()
        .await
        .expect("register");
    assert!(response.status().is_success(), "{response:?}");
}

/// `createdAt` and `started_at` of `id`, from `GET /api/v1/sessions/{id}`
/// and from the list of running sessions.
async fn shown_and_listed_start(rest_url: &str, id: &str) -> [(String, String); 2] {
    let client = reqwest::Client::new();
    let get = |path: String| {
        let request = client
            .get(format!("{rest_url}{path}"))
            .header("Authorization", format!("ApiKey {API_KEY}"));
        async move {
            request
                .send()
                .await
                .expect("request")
                .json::<serde_json::Value>()
                .await
                .expect("JSON")
        }
    };
    let show = get(format!("/api/v1/sessions/{id}")).await;
    let list = get("/api/v1/sessions?status=running".to_string()).await;
    let listed = list["items"]
        .as_array()
        .and_then(|items| items.iter().find(|item| item["id"] == id))
        .cloned()
        .unwrap_or_else(|| panic!("{id} is listed: {list}"));
    let start = |session: &serde_json::Value| {
        let millis = |field: &str| {
            session[field]
                .as_str()
                .and_then(|text| chrono::DateTime::parse_from_rfc3339(text).ok())
                .map(|at| at.with_timezone(&chrono::Utc).to_rfc3339())
                .unwrap_or_else(|| format!("{field} missing in {session}"))
        };
        let updated = millis("updatedAt");
        assert!(
            !updated.starts_with("1970"),
            "updatedAt is not the epoch: {session}"
        );
        (millis("createdAt"), millis("started_at"))
    };
    [start(&show), start(&listed)]
}

/// A daemon before b575600a3b3b registered a session holding a usage gap
/// marker (an event with timestamp 0) as started at 1970-01-01, and a
/// re-registration never writes the start, so the hub kept 1970 for good:
/// 46 of the 294 active sessions on the fleet's hub on 2026-12-08, listed
/// 20794 days old by the fleet's harvest. An epoch start is no start: the
/// first re-registration that knows the session's start replaces it. A start
/// the hub already holds is kept, whatever a later registration says.
///
/// @tag direct-session
/// @spec specs/REST-Service/API.md#list-sessions
#[tokio::test(flavor = "multi_thread")]
async fn a_re_registration_replaces_an_epoch_start_and_keeps_a_known_one() {
    let mut log = TestLog::new("epoch_start_replaced");
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let harness = harness(&tmp.path().join("recordings")).await;
    let epoch = chrono::DateTime::<chrono::Utc>::UNIX_EPOCH;
    let real = chrono::DateTime::parse_from_rfc3339("2026-11-29T04:53:44Z")
        .unwrap()
        .with_timezone(&chrono::Utc);
    let later = real + chrono::Duration::hours(5);
    let real_text = real.to_rfc3339();

    // Registered with an epoch start, then again with the real one.
    let repaired = uuid::Uuid::new_v4().to_string();
    register_started_at(&harness.rest_url, &repaired, epoch).await;
    register_started_at(&harness.rest_url, &repaired, real).await;
    let repaired_start = shown_and_listed_start(&harness.rest_url, &repaired).await;
    log.record(format!("repaired: {repaired_start:?}"));

    // Registered with its real start, then with another time.
    let kept = uuid::Uuid::new_v4().to_string();
    register_started_at(&harness.rest_url, &kept, real).await;
    register_started_at(&harness.rest_url, &kept, later).await;
    let kept_start = shown_and_listed_start(&harness.rest_url, &kept).await;
    log.record(format!("kept: {kept_start:?}"));

    for (view, start) in ["show", "list"].iter().zip(repaired_start) {
        assert_eq!(
            start,
            (real_text.clone(), real_text.clone()),
            "{view}: the re-registration's known start replaces the epoch one"
        );
    }
    for (view, start) in ["show", "list"].iter().zip(kept_start) {
        assert_eq!(
            start,
            (real_text.clone(), real_text.clone()),
            "{view}: a known start is kept"
        );
    }
    harness.shutdown();
}
