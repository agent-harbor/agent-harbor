// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A prompt for a direct session is delivered by the session's origin, over
//! the origin's reverse stream, and the hub relays the origin's answer
//! (`specs/REST-Service/API.md` § Send Prompt to Existing Session, "A direct
//! session"; `GET /api/v1/daemon-channel`, request kind `prompt`).
//!
//! The handler runs against a real single-user server state; the daemon is
//! played by the test, which holds the origin's reverse stream through
//! `DaemonChannels::open` and answers each request the way the daemon's
//! `prompt_session_here` would. That stand-in is what lets these tests pin the
//! hub's half — what it sends, what it keeps, what it answers — without a
//! second process. The whole path (a real hub, a real host daemon and agent,
//! the CLI through `--server`) is measured in
//! `crates/ah-cli/tests/direct_sessions_reach_hub_m20.rs`.
//!
//! Each test writes one log and prints its path and size only on failure.

use std::io::Write as _;
use std::path::PathBuf;

use ah_local_db::TenantContext;
use ah_rest_api_contract::{
    DIRECT_SESSION_ORIGIN_HEADER, DaemonDiffAnswer, DirectSessionRegistration, PromptFrom,
    SessionPromptRequest, SessionStatus,
};
use ah_rest_server::ServerConfig;
use ah_rest_server::daemon_channel::{DaemonChannelRequest, OpenedChannel};
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::handlers::{direct_sessions, sessions};
use ah_rest_server::middleware::tenant::RequestPrincipal;
use ah_rest_server::state::AppState;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::Response;
use axum::{Extension, Json};

const SESSION: &str = "direct-prompt-session";
const ORIGIN: &str = "origin-device";

struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "ah-rest-direct-session-prompt-{name}-{}.log",
            uuid::Uuid::new_v4()
        ));
        let file = std::fs::File::create(&path).expect("create the test log");
        Self { path, file }
    }

    fn record(&mut self, line: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", line.as_ref());
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

/// A single-user server state holding [`SESSION`] as a running direct
/// session registered from [`ORIGIN`].
async fn state_with_direct_session(dir: &std::path::Path) -> AppState {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: dir.join("rest.sqlite").to_string_lossy().to_string(),
        recordings_dir: Some(dir.join("recordings")),
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config).await.expect("server state");
    let (state, _abort) = deps.into_state_with_abort_handles();
    let mut headers = HeaderMap::new();
    headers.insert(
        DIRECT_SESSION_ORIGIN_HEADER,
        HeaderValue::from_static(ORIGIN),
    );
    let registered = direct_sessions::register_direct_session(
        Extension(TenantContext::default()),
        None,
        State(state.clone()),
        Path(SESSION.to_string()),
        headers,
        Json(DirectSessionRegistration {
            agent: Some("claude-code".to_string()),
            ..DirectSessionRegistration::bare(SessionStatus::Running)
        }),
    )
    .await
    .unwrap_or_else(|refusal| panic!("registration refused: {}", refusal.status()));
    assert_eq!(registered.status(), StatusCode::CREATED);
    state
}

fn org() -> String {
    TenantContext::default().org_id().as_str().to_string()
}

fn request(prompt: &str, operation_id: Option<&str>) -> SessionPromptRequest {
    SessionPromptRequest {
        prompt: prompt.to_string(),
        from: None,
        operation_id: operation_id.map(str::to_string),
    }
}

/// `POST /api/v1/sessions/{SESSION}/prompt` with `payload`, as a caller with
/// no credential.
async fn prompt(state: AppState, payload: SessionPromptRequest) -> Response {
    sessions::prompt_session(
        Extension(TenantContext::default()),
        Extension(RequestPrincipal(None)),
        None,
        State(state),
        Path(SESSION.to_string()),
        Json(payload),
    )
    .await
    .unwrap_or_else(axum::response::IntoResponse::into_response)
}

/// Take the next request off the origin's stream, which must be a `prompt`,
/// answer it `status` with `body`, and hand back its session and request.
async fn answer_prompt(
    state: &AppState,
    opened: &mut OpenedChannel,
    status: u16,
    body: serde_json::Value,
) -> (String, SessionPromptRequest) {
    let request = tokio::time::timeout(std::time::Duration::from_secs(10), opened.requests.recv())
        .await
        .expect("the hub asks the origin")
        .expect("the stream stays open");
    let DaemonChannelRequest::Prompt {
        id,
        session_id,
        request,
        ..
    } = request
    else {
        panic!("expected a prompt request, got {request:?}");
    };
    assert!(state.daemon_channels.answer_json(
        &org(),
        ORIGIN,
        &id,
        DaemonDiffAnswer { status, body }
    ));
    (session_id, request)
}

async fn body_json(response: Response) -> serde_json::Value {
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read the response body");
    serde_json::from_slice(&bytes).expect("a JSON body")
}

/// Whether this server's own delivery journal holds `operation_id` for
/// [`SESSION`]. A relayed prompt must leave none: the origin owns it.
async fn hub_journal_holds(state: &AppState, operation_id: &str) -> bool {
    let Some(store) = state.session_store.session_delivery_store(&org()) else {
        return false;
    };
    store
        .get_for_session(operation_id, SESSION, &org())
        .await
        .expect("read the hub's delivery journal")
        .is_some()
}

#[tokio::test]
async fn a_direct_sessions_prompt_is_delivered_by_its_origin_under_an_operation_id() {
    let mut log = TestLog::new("relayed");
    let dir = tempfile::tempdir().unwrap();
    let state = state_with_direct_session(dir.path()).await;
    let mut opened = state.daemon_channels.open(&org(), ORIGIN);

    // No operation id from the caller: the hub names one, so a retry after
    // no answer can repeat the same operation.
    let pending = tokio::spawn(prompt(state.clone(), request("hello from the hub", None)));
    let origin_answer = serde_json::json!({
        "sessionId": SESSION,
        "accepted": true,
        "operationId": "named-by-the-origin-echo",
        "deliveryState": "delivered",
        "aFieldThisHubDoesNotKnow": {"kept": true},
    });
    let (session_id, sent) = answer_prompt(&state, &mut opened, 200, origin_answer.clone()).await;
    log.record(format!("sent: {sent:?}"));
    assert_eq!(session_id, SESSION);
    assert_eq!(sent.prompt, "hello from the hub");
    let operation_id = sent.operation_id.clone().expect("the hub always names the operation");
    assert!(!operation_id.is_empty());

    let response = pending.await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = body_json(response).await;
    log.record(format!("answered: {body}"));
    assert_eq!(
        body, origin_answer,
        "the origin's answer is relayed as it is, unknown fields included"
    );
    assert!(
        !hub_journal_holds(&state, &operation_id).await,
        "the hub must not commit a relayed prompt to its own inbox"
    );
}

#[tokio::test]
async fn the_callers_operation_id_is_sent_and_the_origins_refusal_relayed() {
    let mut log = TestLog::new("refusal");
    let dir = tempfile::tempdir().unwrap();
    let state = state_with_direct_session(dir.path()).await;
    let mut opened = state.daemon_channels.open(&org(), ORIGIN);

    let pending = tokio::spawn(prompt(
        state.clone(),
        request("changed text", Some("caller-op-1")),
    ));
    let refusal = serde_json::json!({
        "code": "conflict",
        "message": "stable operation id caller-op-1 was reused with different input",
    });
    let (_, sent) = answer_prompt(&state, &mut opened, 409, refusal.clone()).await;
    assert_eq!(sent.operation_id.as_deref(), Some("caller-op-1"));

    let response = pending.await.unwrap();
    assert_eq!(response.status(), StatusCode::CONFLICT);
    let body = body_json(response).await;
    log.record(format!("answered: {body}"));
    assert_eq!(body, refusal);
}

#[tokio::test]
async fn without_the_origins_stream_the_answer_names_the_operation_to_retry() {
    let mut log = TestLog::new("unreachable");
    let dir = tempfile::tempdir().unwrap();
    let state = state_with_direct_session(dir.path()).await;

    for operation_id in [Some("caller-op-2"), None] {
        let response = prompt(state.clone(), request("hello", operation_id)).await;
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let body = body_json(response).await;
        log.record(format!("answered: {body}"));
        assert_eq!(body["code"], "origin_unreachable");
        let named = body["operationId"].as_str().expect("the 503 names the operation");
        if let Some(operation_id) = operation_id {
            assert_eq!(named, operation_id);
        }
        assert!(
            !hub_journal_holds(&state, named).await,
            "nothing is committed on the hub when the origin cannot be asked"
        );
    }
}

#[tokio::test]
async fn an_empty_prompt_is_refused_without_asking_the_origin() {
    let dir = tempfile::tempdir().unwrap();
    let state = state_with_direct_session(dir.path()).await;
    let mut opened = state.daemon_channels.open(&org(), ORIGIN);

    let response = prompt(state.clone(), request("   ", None)).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert!(
        opened.requests.try_recv().is_err(),
        "a prompt the hub refuses is never sent to the origin"
    );
}

#[tokio::test]
async fn an_origin_answer_that_is_not_a_prompt_response_names_the_operation_to_retry() {
    let mut log = TestLog::new("malformed");
    let dir = tempfile::tempdir().unwrap();
    let state = state_with_direct_session(dir.path()).await;
    let mut opened = state.daemon_channels.open(&org(), ORIGIN);

    let pending = tokio::spawn(prompt(state.clone(), request("hello", Some("caller-op-3"))));
    answer_prompt(&state, &mut opened, 200, serde_json::Value::Null).await;
    let response = pending.await.unwrap();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    let body = body_json(response).await;
    log.record(format!("answered: {body}"));
    assert_eq!(body["code"], "origin_malformed_answer");
    assert_eq!(body["operationId"], "caller-op-3");
}

/// What a daemon calls for a relayed prompt never relays it again, whatever
/// this server's own direct-session table holds: here the session is a
/// direct one and its origin's stream is open, and nothing is sent down it.
#[tokio::test]
async fn delivering_here_never_relays() {
    let mut log = TestLog::new("here");
    let dir = tempfile::tempdir().unwrap();
    let state = state_with_direct_session(dir.path()).await;
    let mut opened = state.daemon_channels.open(&org(), ORIGIN);

    let outcome = sessions::prompt_session_here(
        &TenantContext::default(),
        &RequestPrincipal(None),
        &state,
        SESSION.to_string(),
        request("delivered here", Some("here-op-1")),
    )
    .await;
    log.record(format!(
        "outcome: {:?}",
        outcome.as_ref().map(|json| &json.0)
    ));
    assert!(
        opened.requests.try_recv().is_err(),
        "delivering here must not send the prompt down the origin's stream"
    );
}

/// The origin authorizes `from` as a local caller with no credential: an
/// attribution only a privileged caller may assert is refused, not trusted
/// because a server relayed it.
#[tokio::test]
async fn delivering_here_refuses_an_attribution_a_local_caller_may_not_assert() {
    let dir = tempfile::tempdir().unwrap();
    let state = state_with_direct_session(dir.path()).await;
    let mut opened = state.daemon_channels.open(&org(), ORIGIN);

    let mut payload = request("on behalf of someone", Some("here-op-2"));
    payload.from = Some(PromptFrom {
        kind: Some("manager".to_string()),
        on_behalf_of: Some("someone-else".to_string()),
        display_name: None,
    });
    let refused = sessions::prompt_session_here(
        &TenantContext::default(),
        &RequestPrincipal(None),
        &state,
        SESSION.to_string(),
        payload,
    )
    .await
    .map(axum::response::IntoResponse::into_response)
    .unwrap_or_else(axum::response::IntoResponse::into_response);
    assert_eq!(refused.status(), StatusCode::FORBIDDEN);
    assert!(opened.requests.try_recv().is_err());
}

/// FM25 S7 (B35): the origin takes a relayed prompt as the user's send, since
/// neither the reverse stream nor the fleet connection says who sent it
/// (`specs/REST-Service/API.md` § Claim an inbox item, "The user's send
/// wins"). Before it is delivered, the Manager's claim on the session's item
/// at the origin ends and the session's evaluations there are cancelled,
/// whatever the delivery then comes to (review of FM25 S7).
#[tokio::test]
async fn delivering_here_ends_the_managers_claim_as_the_users_send() {
    let mut log = TestLog::new("here-user-wins");
    let dir = tempfile::tempdir().unwrap();
    let state = state_with_direct_session(dir.path()).await;
    let claims = state.config.inbox_claims.clone();
    let item = format!("{SESSION}@1793826000000");
    let now_ms = u64::try_from(chrono::Utc::now().timestamp_millis()).unwrap();
    claims
        .claim(&item, "evaluation-scheduler:hub", now_ms)
        .expect("the Manager claims the item");
    let mut cancelled = claims.cancellations();

    let outcome = sessions::prompt_session_here(
        &TenantContext::default(),
        &RequestPrincipal(None),
        &state,
        SESSION.to_string(),
        request("the user's answer", Some("here-op-3")),
    )
    .await;
    log.record(format!(
        "outcome: {:?}",
        outcome.as_ref().map(|json| &json.0)
    ));
    let holder = claims.holder(&item, now_ms).map(|claim| claim.claimant);
    log.record(format!("holder after the relayed prompt: {holder:?}"));
    assert_ne!(
        holder.as_deref(),
        Some("evaluation-scheduler:hub"),
        "the relayed prompt ends the Manager's claim at the origin; log: {}",
        log.path.display()
    );
    assert_eq!(
        cancelled.try_recv().as_deref(),
        Ok(SESSION),
        "the session's evaluations at the origin are cancelled"
    );
}

/// The value of `ah_hub_direct_prompt_relays_total{outcome}` (G1 f4).
fn relays_counted(outcome: &str) -> u64 {
    let wanted = format!("ah_hub_direct_prompt_relays_total{{outcome=\"{outcome}\"}} ");
    ah_hub_metrics::hub()
        .render()
        .lines()
        .find_map(|line| line.strip_prefix(&wanted).and_then(|value| value.trim().parse().ok()))
        .unwrap_or(0)
}

/// G1 f4: an origin's `429 origin_busy` (its cap on relayed prompts in
/// flight) passes through as `429` with its `Retry-After`, and counts as a
/// busy origin, not as an error of this hub.
#[tokio::test]
async fn an_origins_busy_refusal_passes_through_as_429_with_its_retry_time() {
    let mut log = TestLog::new("busy");
    let dir = tempfile::tempdir().unwrap();
    let state = state_with_direct_session(dir.path()).await;
    let mut opened = state.daemon_channels.open(&org(), ORIGIN);
    let (busy_before, error_before) = (relays_counted("busy"), relays_counted("error"));

    let pending = tokio::spawn(prompt(
        state.clone(),
        request("while busy", Some("busy-op")),
    ));
    let refusal = serde_json::json!({
        "code": "origin_busy",
        "message": "the machine running this session is delivering as many relayed prompts as it takes",
        "retryAfterSeconds": 5,
        "operationId": "busy-op",
    });
    answer_prompt(&state, &mut opened, 429, refusal.clone()).await;

    let response = pending.await.unwrap();
    assert_eq!(
        response.status(),
        StatusCode::TOO_MANY_REQUESTS,
        "a load-shed, not a 5xx"
    );
    assert_eq!(
        response.headers().get(axum::http::header::RETRY_AFTER),
        Some(&HeaderValue::from_static("5")),
        "the origin's retry time is the Retry-After"
    );
    let body = body_json(response).await;
    log.record(format!("answered: {body}"));
    assert_eq!(body["code"], "origin_busy");
    assert_eq!(
        relays_counted("busy"),
        busy_before + 1,
        "counted as a busy origin"
    );
    assert_eq!(
        relays_counted("error"),
        error_before,
        "not counted as an error"
    );
}

/// G1 f4: each way an origin answers a relayed prompt is counted under its
/// outcome: accepted (`answered`), still being delivered (`queued`), not
/// accepted (`refused`), and no stream to ask (`error`).
#[tokio::test]
async fn each_relayed_prompts_outcome_is_counted() {
    let dir = tempfile::tempdir().unwrap();
    let state = state_with_direct_session(dir.path()).await;
    let before: Vec<u64> = ["answered", "queued", "refused", "error"]
        .iter()
        .map(|outcome| relays_counted(outcome))
        .collect();
    {
        let mut opened = state.daemon_channels.open(&org(), ORIGIN);
        for (operation, body) in [
            (
                "op-a",
                serde_json::json!({"sessionId": SESSION, "accepted": true, "operationId": "op-a"}),
            ),
            (
                "op-q",
                serde_json::json!({"sessionId": SESSION, "accepted": false, "operationId": "op-q",
                    "stopReason": "delivery_uncertain", "originQueued": true}),
            ),
            (
                "op-r",
                serde_json::json!({"sessionId": SESSION, "accepted": false, "operationId": "op-r",
                    "stopReason": "delivery_rejected"}),
            ),
        ] {
            let pending = tokio::spawn(prompt(state.clone(), request("p", Some(operation))));
            answer_prompt(&state, &mut opened, 200, body).await;
            assert_eq!(pending.await.unwrap().status(), StatusCode::OK);
        }
    }
    // The origin's stream is gone: no answer.
    let unanswered = prompt(state.clone(), request("p", Some("op-e"))).await;
    assert_eq!(unanswered.status(), StatusCode::SERVICE_UNAVAILABLE);
    let after: Vec<u64> = ["answered", "queued", "refused", "error"]
        .iter()
        .map(|outcome| relays_counted(outcome))
        .collect();
    assert_eq!(
        after.iter().zip(&before).map(|(a, b)| a - b).collect::<Vec<_>>(),
        vec![1, 1, 1, 1],
        "answered, queued, refused, error: one each"
    );
}

/// G1 f4: a relayed prompt from a hub that predates the send time
/// (`sentAtMs`) still reads, without it.
#[test]
fn a_relayed_prompt_without_its_send_time_still_reads() {
    let request: DaemonChannelRequest = serde_json::from_value(serde_json::json!({
        "kind": "prompt",
        "id": "r1",
        "sessionId": SESSION,
        "request": {"prompt": "p"},
    }))
    .expect("a prompt request without sentAtMs reads");
    let DaemonChannelRequest::Prompt { sent_at_ms, .. } = request else {
        panic!("expected a prompt request");
    };
    assert_eq!(sent_at_ms, None);
}

/// hub-perf-ingest's issue (2026-12-08, build B): a busy origin answered
/// 3–19 s after the hub's 30 s wait, and its caller had already been told
/// `503 origin_no_answer` for a prompt the origin delivered. Under the async
/// route (approved 2026-12-09) the hub answers `202 relayed` once its short
/// window passes, keeps waiting, and keeps the origin's answer, even one that
/// comes after the old 30 s wait, so a retry under the same operation id is
/// answered with it, and the origin is not asked again. Real time: about 32 s.
///
/// @tag slow
#[tokio::test]
async fn a_prompt_its_origin_answers_after_the_old_wait_is_relayed_and_its_answer_kept() {
    let mut log = TestLog::new("late-answer");
    let dir = tempfile::tempdir().unwrap();
    let state = state_with_direct_session(dir.path()).await;
    let mut opened = state.daemon_channels.open(&org(), ORIGIN);
    let relayed_before = relays_counted("relayed");
    let started = tokio::time::Instant::now();

    let pending = tokio::spawn(prompt(
        state.clone(),
        request("please rebase", Some("op-late")),
    ));
    let asked = tokio::time::timeout(std::time::Duration::from_secs(10), opened.requests.recv())
        .await
        .expect("the hub asks the origin")
        .expect("the stream stays open");
    let DaemonChannelRequest::Prompt { id, .. } = asked else {
        panic!("expected a prompt request, got {asked:?}");
    };

    let response = pending.await.unwrap();
    let waited = started.elapsed();
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    assert!(
        waited < std::time::Duration::from_secs(10),
        "the caller waited {waited:?}"
    );
    let body = body_json(response).await;
    log.record(format!("relayed: {body}"));
    assert_eq!(body["operationId"], "op-late");
    assert_eq!(body["sessionId"], SESSION);
    assert_eq!(body["relayed"], true);
    assert_eq!(body["deliveryState"], "relayed");
    assert!(
        body.get("promptStatus").is_none() && body.get("accepted").is_none(),
        "nothing is committed yet, and nothing reads as a refusal: {body}"
    );
    assert_eq!(relays_counted("relayed"), relayed_before + 1);

    // The origin answers after the old 30 s wait.
    tokio::time::sleep_until(started + std::time::Duration::from_secs(31)).await;
    let origin_answer = serde_json::json!({
        "sessionId": SESSION,
        "accepted": true,
        "operationId": "op-late",
        "deliveryState": "delivered",
        "promptStatus": "delivered",
    });
    assert!(
        state.daemon_channels.answer_json(
            &org(),
            ORIGIN,
            &id,
            DaemonDiffAnswer {
                status: 200,
                body: origin_answer.clone(),
            }
        ),
        "the late answer is kept"
    );

    // A retry is answered with it, without asking the origin again.
    let retried = prompt(state.clone(), request("please rebase", Some("op-late"))).await;
    assert_eq!(retried.status(), StatusCode::OK);
    let retried = body_json(retried).await;
    log.record(format!("retried: {retried}"));
    assert_eq!(retried, origin_answer);
    assert!(
        opened.requests.try_recv().is_err(),
        "the origin is not asked again"
    );
}

/// A direct session whose origin's stream drops while the hub waits is
/// answered `503 origin_no_answer` at once, naming the operation to retry,
/// rather than after the full wait.
#[tokio::test]
async fn a_prompt_whose_origin_stream_drops_is_answered_at_once() {
    let mut log = TestLog::new("dropped");
    let dir = tempfile::tempdir().unwrap();
    let state = state_with_direct_session(dir.path()).await;
    let mut opened = state.daemon_channels.open(&org(), ORIGIN);
    let started = tokio::time::Instant::now();
    let pending = tokio::spawn(prompt(state.clone(), request("hello", Some("op-dropped"))));
    let _ = tokio::time::timeout(std::time::Duration::from_secs(10), opened.requests.recv())
        .await
        .expect("the hub asks the origin");
    drop(opened);
    let response = pending.await.unwrap();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert!(started.elapsed() < std::time::Duration::from_secs(3));
    let body = body_json(response).await;
    log.record(format!("answered: {body}"));
    assert_eq!(body["code"], "origin_no_answer");
    assert_eq!(body["operationId"], "op-dropped");
}

/// `POST /api/v1/daemon-channel/prompt-status` as the device `origin`.
async fn push_status(
    state: &AppState,
    origin: &'static str,
    operation_id: &str,
    prompt_status: &str,
) -> Response {
    let mut headers = HeaderMap::new();
    headers.insert(
        DIRECT_SESSION_ORIGIN_HEADER,
        HeaderValue::from_static(origin),
    );
    direct_sessions::daemon_channel_prompt_status(
        Extension(TenantContext::default()),
        State(state.clone()),
        headers,
        Json(ah_rest_api_contract::PromptStatusPush {
            session_id: SESSION.to_string(),
            operation_id: operation_id.to_string(),
            prompt_status: prompt_status.to_string(),
        }),
    )
    .await
    .unwrap_or_else(|refusal| refusal)
}

/// Part 2 of the async route (approved 2026-12-09): a relayed prompt's later
/// progress at its origin (here, its agent started the turn) reaches the hub
/// as the origin's push, is published on the session's event stream as a
/// `prompt_delivery` carrying the status, and is written into the answer
/// kept for a retry. Only the machine that registered the session may push,
/// and only a status further than `accepted`. Real time: about 6 s.
#[tokio::test]
async fn an_origins_later_prompt_status_is_republished_and_kept() {
    let mut log = TestLog::new("later-status");
    let dir = tempfile::tempdir().unwrap();
    let state = state_with_direct_session(dir.path()).await;
    let mut opened = state.daemon_channels.open(&org(), ORIGIN);
    let mut deliveries = state.daemon_channels.subscribe_prompt_deliveries();

    // Relayed, then answered late: kept as delivered.
    let pending = tokio::spawn(prompt(state.clone(), request("go", Some("op-status"))));
    let asked = tokio::time::timeout(std::time::Duration::from_secs(10), opened.requests.recv())
        .await
        .expect("the hub asks the origin")
        .expect("the stream stays open");
    let DaemonChannelRequest::Prompt { id, .. } = asked else {
        panic!("expected a prompt request");
    };
    assert_eq!(pending.await.unwrap().status(), StatusCode::ACCEPTED);
    assert!(state.daemon_channels.answer_json(
        &org(),
        ORIGIN,
        &id,
        DaemonDiffAnswer {
            status: 200,
            body: serde_json::json!({
                "sessionId": SESSION, "accepted": true, "operationId": "op-status",
                "promptStatus": "delivered",
            }),
        }
    ));
    let answered = deliveries.recv().await.expect("the late answer is published");
    assert!(answered.delivery.answer.is_some());

    // The origin reports the turn started.
    let pushed = push_status(&state, ORIGIN, "op-status", "processed").await;
    assert_eq!(pushed.status(), StatusCode::OK);
    let published = tokio::time::timeout(std::time::Duration::from_secs(2), deliveries.recv())
        .await
        .expect("published")
        .expect("a delivery");
    log.record(format!("published: {published:?}"));
    assert_eq!(published.delivery.operation_id, "op-status");
    assert_eq!(
        published.delivery.prompt_status.as_deref(),
        Some("processed")
    );
    assert_eq!(published.delivery.answer, None);
    assert_eq!(published.delivery.code, None);
    let retried = body_json(prompt(state.clone(), request("go", Some("op-status"))).await).await;
    assert_eq!(retried["promptStatus"], "processed", "{retried}");

    // Another machine cannot report for this session, nor anyone report a
    // status that is not progress.
    let foreign = push_status(&state, "another-device", "op-status", "processed").await;
    assert_eq!(foreign.status(), StatusCode::FORBIDDEN);
    let bogus = push_status(&state, ORIGIN, "op-status", "accepted").await;
    assert_eq!(bogus.status(), StatusCode::BAD_REQUEST);
    assert!(
        deliveries.try_recv().is_err(),
        "a refused push publishes nothing"
    );
}
