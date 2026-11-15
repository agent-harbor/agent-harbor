// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A direct session's captured LLM requests, uploaded by its origin's daemon,
//! feed the hub's cache-warmth estimate (`specs/Inbox-Prioritization.md`
//! § "Where it lives"; `specs/Auto-Daemonization.md` § AHR streaming
//! upstream; `specs/Self-Hosted-Fleet.md` M20).
//!
//! This is the hub half of the fleet path: a fleet host's daemon registers a
//! session launched on it (`PUT /api/v1/sessions/{id}/direct`) and streams
//! its AHR frames (`POST /api/v1/sessions/{id}/recording/append`). When those
//! frames hold the recorder's `LlmRequest` events (request start, model,
//! provider host, cache read and write tokens — metadata, never a body or a
//! credential), the hub's tracker must estimate from them.
//!
//! The handlers run against a real single-user server state over a real
//! SQLite database and recordings directory; the daemon is played by the
//! test, which uploads the frames the daemon's direct-session upstream
//! (`crates/ah-server/src/direct_upstream.rs`) forwards: the recorder's
//! `AgentEvent` records, numbered from 1. No
//! mock objects.

use std::io::Write as _;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use ah_local_db::TenantContext;
use ah_recorder::format::{RecAgentEvent, Record, session_event_kind_tag};
use ah_rest_api_contract::{
    DIRECT_SESSION_ORIGIN_HEADER, DirectSessionRegistration, SessionEvent,
    SessionLlmRequestCapture, SessionLlmRequestEvent, SessionStatus, TokenUsage, TokenUsageSource,
};
use ah_rest_server::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::handlers::{direct_sessions, recording};
use ah_rest_server::state::AppState;
use axum::Extension;
use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};

const SESSION: &str = "direct-warmth-session";
const ORIGIN: &str = "fleet-host-device";
const AHR_FRAMES_CONTENT_TYPE: &str = "application/vnd.ah.ahr-frames";

struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "ah-rest-direct-session-cache-warmth-{name}-{}.log",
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

fn origin_headers() -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(
        DIRECT_SESSION_ORIGIN_HEADER,
        HeaderValue::from_static(ORIGIN),
    );
    headers
}

/// A single-user hub holding [`SESSION`] as a direct Claude Code session
/// registered from [`ORIGIN`], as a fleet host's daemon registers it.
async fn hub_with_direct_session(dir: &std::path::Path) -> AppState {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("bind address"),
        database_path: dir.join("rest.sqlite").to_string_lossy().to_string(),
        recordings_dir: Some(dir.join("recordings")),
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config).await.expect("server state");
    let (state, _abort) = deps.into_state_with_abort_handles();
    let registered = direct_sessions::register_direct_session(
        Extension(TenantContext::default()),
        None,
        State(state.clone()),
        Path(SESSION.to_string()),
        origin_headers(),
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

/// The recorder's `LlmRequest` for a session-tied Claude API request that
/// started at `at_secs` (the recorder stamps whole seconds), read 120,000
/// tokens from the prompt cache and wrote 2,000. Metadata only.
fn captured_request(at_secs: u64) -> SessionEvent {
    SessionEvent::LlmRequest(SessionLlmRequestEvent {
        model: b"claude-sonnet-4-5".to_vec(),
        message_count: 12,
        response_summary: Vec::new(),
        has_tool_calls: true,
        usage: Some(Arc::new(TokenUsage {
            source: TokenUsageSource::ProxyResponse,
            input_tokens: Some(40),
            output_tokens: Some(300),
            cache_read_input_tokens: Some(120_000),
            cache_creation_input_tokens: Some(2_000),
            ..TokenUsage::default()
        })),
        serving_credential_account: None,
        is_session_tied: true,
        timestamp: at_secs,
        capture: Some(Arc::new(SessionLlmRequestCapture {
            session_id: Some(SESSION.as_bytes().to_vec()),
            provider_host: Some(b"api.anthropic.com".to_vec()),
            ..SessionLlmRequestCapture::default()
        })),
    })
}

/// One length-prefixed AHR frame holding `event`, as the daemon's uploader
/// forwards the recorder's `AgentEvent` records.
fn frame(seq: u32, event: &SessionEvent) -> Vec<u8> {
    let record = Record::AgentEvent(RecAgentEvent::new(
        1_000_000 + u64::from(seq),
        seq,
        session_event_kind_tag(event),
        serde_json::to_vec(event).expect("event JSON"),
    ));
    let mut body = Vec::new();
    record.write_to(&mut body).expect("serialize record");
    let mut out = (body.len() as u32).to_le_bytes().to_vec();
    out.extend_from_slice(&body);
    out
}

/// A captured request uploaded by the direct session's origin becomes the
/// hub's capture-sourced warmth anchor, with its prefix size.
///
/// @tag inbox-prioritization
/// @tag fleet
/// @spec specs/Inbox-Prioritization.md#where-it-lives
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn direct_session_uploaded_llm_requests_feed_the_hub_cache_warmth() {
    let mut log = TestLog::new("uploaded-request");
    let dir = tempfile::tempdir().expect("temp dir");
    let state = hub_with_direct_session(dir.path()).await;
    let started = chrono::Utc::now().timestamp() as u64 - 30;

    let mut headers = origin_headers();
    headers.insert(
        "content-type",
        HeaderValue::from_static(AHR_FRAMES_CONTENT_TYPE),
    );
    let appended = recording::append_recording(
        Extension(TenantContext::default()),
        State(state.clone()),
        Path(SESSION.to_string()),
        None,
        headers,
        Bytes::from(frame(1, &captured_request(started))),
    )
    .await;
    match &appended {
        Ok(Json(response)) => log.record(format!("append: {response:?}")),
        Err(refusal) => panic!("append refused: {}", refusal.status()),
    }

    // The tracker recomputes on its own task; give it a bounded moment.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let estimate = loop {
        let estimate = state.cache_warmth.estimate(SESSION);
        log.record(format!("estimate: {estimate:?}"));
        if estimate.as_ref().is_some_and(|warmth| warmth.anchor.is_some()) {
            break estimate.expect("estimate");
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the uploaded LlmRequest never reached the hub's estimate: {estimate:?}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert_eq!(
        estimate.anchor.map(|anchor| anchor.timestamp() as u64),
        Some(started),
        "the anchor is the captured request's start: {estimate:?}"
    );
    assert_eq!(
        estimate.prefix_tokens,
        Some(122_040),
        "the prefix is the whole prompt (cache reads, writes and uncached input): {estimate:?}"
    );
    // Without a serving account the hub cannot tell a subscription from an
    // API key, so the surface (and the `capture` source) waits for one: the
    // next test gives the request the proxy host's account.
}

/// What a remote proxy host's serve-remote pushes for its Claude
/// subscription account `fleet-max`: a 5-hour window, well within its limit.
fn pushed_window(now_ms: i64) -> ah_account_limits::WindowObservation {
    use ah_account_limits::{
        LimitProvider, LimitSource, ObservationId, ResetBasis, WindowKind, WindowObservation,
        WindowStatus, WindowValues,
    };
    WindowObservation {
        values: WindowValues {
            account_id: "claude:fleet-max".into(),
            agent: "claude".into(),
            limit_provider: LimitProvider::Anthropic,
            window_kind: WindowKind::Rolling5h,
            scope: String::new(),
            label: Some("5-hour window".into()),
            used_percent: Some(12.0),
            used: None,
            limit_value: None,
            unit: None,
            status: WindowStatus::Ok,
            reset_at_ms: Some(now_ms + 3 * 3_600_000),
            window_seconds: None,
            observed_at_ms: now_ms,
            source: LimitSource::ProxyHeader,
            source_detail: Some("anthropic-ratelimit-unified".into()),
            device_id: "proxy-host-device".into(),
            observation_id: ObservationId::generate(now_ms),
        },
        observed_at_raw_ms: now_ms,
        reset_basis: ResetBasis::Absolute,
    }
}

/// Record the pushed window as the hub's push route does: through the
/// store that announces account-limit changes.
async fn push_window(state: &AppState) {
    let org = TenantContext::default().org_id().as_str().to_string();
    let now_ms = chrono::Utc::now().timestamp_millis();
    ah_local_db::AccountLimitStore::for_database(&state.db)
        .record_observation(&org, &pushed_window(now_ms), Some(1), now_ms)
        .await
        .expect("record the pushed window");
}

/// Upload one request served by the proxy host's `fleet-max`.
async fn upload_request_on_proxy_host_account(state: &AppState) {
    let started = chrono::Utc::now().timestamp() as u64 - 30;
    let mut request = captured_request(started);
    if let SessionEvent::LlmRequest(event) = &mut request {
        event.serving_credential_account = Some(b"fleet-max".to_vec());
    }
    let mut headers = origin_headers();
    headers.insert(
        "content-type",
        HeaderValue::from_static(AHR_FRAMES_CONTENT_TYPE),
    );
    if let Err(refusal) = recording::append_recording(
        Extension(TenantContext::default()),
        State(state.clone()),
        Path(SESSION.to_string()),
        None,
        headers,
        Bytes::from(frame(1, &request)),
    )
    .await
    {
        panic!("append refused: {}", refusal.status());
    }
}

/// Wait for the hub's estimate to identify a surface, then check it comes
/// from the captured traffic.
async fn expect_capture_estimate(state: &AppState, log: &mut TestLog) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let estimate = loop {
        let estimate = state.cache_warmth.estimate(SESSION);
        log.record(format!("estimate: {estimate:?}"));
        if estimate.as_ref().is_some_and(|warmth| warmth.surface.is_some()) {
            break estimate.expect("estimate");
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the hub never identified the surface of a proxy-host account: {estimate:?}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert_eq!(
        estimate.source,
        Some(ah_llm_cost::warmth::WarmthSource::Capture),
        "{estimate:?}"
    );
    assert_ne!(
        estimate.state,
        ah_llm_cost::warmth::WarmthState::Unknown,
        "{estimate:?}"
    );
    assert!(estimate.deadline.is_some(), "{estimate:?}");
}

/// A remote-mode session's requests name an account the remote proxy host
/// holds, not one of the hub's own registry. The proxy host pushes that
/// account's limit windows to the hub (`specs/Account-Limits-Dashboard.md`,
/// AL17, sink (c)), and the windows name its limit provider: the hub reads
/// the account's auth mode from them, so the surface is identified and the
/// estimate comes from the captured traffic.
///
/// @tag inbox-prioritization
/// @tag fleet
/// @spec specs/Inbox-Prioritization.md#surface-identification
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn direct_session_requests_on_a_proxy_host_account_get_a_capture_estimate() {
    let mut log = TestLog::new("proxy-host-account");
    let dir = tempfile::tempdir().expect("temp dir");
    let state = hub_with_direct_session(dir.path()).await;
    push_window(&state).await;
    upload_request_on_proxy_host_account(&state).await;
    expect_capture_estimate(&state, &mut log).await;
}

/// The windows and the requests reach the hub on their own schedules, so
/// the request can come first: the auth mode is read again when the
/// account's limits arrive.
///
/// @tag inbox-prioritization
/// @tag fleet
/// @spec specs/Inbox-Prioritization.md#surface-identification
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn direct_session_request_before_its_account_windows_gets_a_capture_estimate_later() {
    let mut log = TestLog::new("request-first");
    let dir = tempfile::tempdir().expect("temp dir");
    let state = hub_with_direct_session(dir.path()).await;
    upload_request_on_proxy_host_account(&state).await;
    // The request is in, with no surface yet.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let estimate = state.cache_warmth.estimate(SESSION);
        log.record(format!("before the window: {estimate:?}"));
        if estimate.as_ref().is_some_and(|warmth| warmth.anchor.is_some()) {
            assert_eq!(estimate.and_then(|warmth| warmth.surface), None);
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the request never arrived"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    push_window(&state).await;
    expect_capture_estimate(&state, &mut log).await;
}
