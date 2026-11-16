// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The ordered inbox over REST, `GET /api/v1/inbox`
//! (`specs/Inbox-Prioritization.md` § "Next-Item Selector"; milestone M4 of
//! `milestones/2026-10-14-Inbox-Prioritization.milestones.org`).
//!
//! The real server runs on a loopback port over the real (in-memory SQLite)
//! database through [`RestHarness`], with its inbox and cache-warmth trackers
//! wired to the session store as in production. Sessions are driven by
//! pushing the events a recorder reports (an agent parking for the user, a
//! question, a resume, a captured LLM request) through the session store, as
//! the executor stores them. The only stand-in is the server's injectable
//! clock, a [`ManualWarmthClock`], so a 5-minute cache and a 10-minute
//! recency window pass without waiting.

mod common;

use std::io::Write as _;
use std::sync::Arc;

use ah_domain_types::{AgentSoftware, SessionPriority};
use ah_rest_api_contract::{
    SessionDeliverer, SessionEvent, SessionLlmRequestCapture, SessionLlmRequestEvent,
    SessionStatus, TokenUsage, TokenUsageSource,
};
use ah_rest_server::cache_warmth::ManualWarmthClock;
use ah_rest_server::models::SessionStore as _;
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use common::rest_harness::RestHarness;
use common::test_controller::TestTaskController;
use reqwest::{Client, StatusCode};
use serde_json::Value;

/// A per-test log file whose path is printed only when the test fails.
struct TestLog {
    path: std::path::PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "ah-inbox-order-rest-{name}-{}.log",
            uuid::Uuid::new_v4()
        ));
        let file = std::fs::File::create(&path).expect("create test log");
        Self { path, file }
    }

    fn record(&mut self, line: impl AsRef<str>) {
        writeln!(self.file, "{}", line.as_ref()).expect("write test log");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|meta| meta.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr(),
                "test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

fn millis(at: DateTime<Utc>) -> u64 {
    u64::try_from(at.timestamp_millis()).expect("positive time")
}

/// A captured, session-tied Claude API request at `at` that wrote a
/// 150,000-token prefix with the API's 5-minute default.
fn captured_request(at: DateTime<Utc>) -> SessionEvent {
    SessionEvent::LlmRequest(SessionLlmRequestEvent {
        model: b"claude-sonnet-4-5".to_vec(),
        message_count: 3,
        response_summary: b"done".to_vec(),
        has_tool_calls: false,
        usage: Some(Arc::new(TokenUsage {
            source: TokenUsageSource::ProxyResponse,
            input_tokens: Some(20),
            output_tokens: Some(400),
            cache_read_input_tokens: Some(0),
            cache_creation_input_tokens: Some(150_000),
            ..TokenUsage::default()
        })),
        serving_credential_account: None,
        is_session_tied: true,
        timestamp: millis(at),
        capture: Some(Arc::new(SessionLlmRequestCapture {
            session_id: None,
            task_id: None,
            provider_host: Some(b"api.anthropic.com".to_vec()),
            cache_observation: None,
            exchange_id: None,
        })),
    })
}

/// The agent's turn ended at `at` and it parked for the user (the stop
/// hook's report).
fn parked(at: DateTime<Utc>) -> SessionEvent {
    SessionEvent::session_awaiting_input("claude-stop-hook", millis(at))
}

/// Every object key in `value`, recursively, lower-cased.
fn keys(value: &Value, into: &mut Vec<String>) {
    match value {
        Value::Object(map) => {
            for (key, child) in map {
                into.push(key.to_ascii_lowercase());
                keys(child, into);
            }
        }
        Value::Array(items) => items.iter().for_each(|item| keys(item, into)),
        _ => {}
    }
}

struct Fixture {
    harness: RestHarness,
    clock: Arc<ManualWarmthClock>,
    now: DateTime<Utc>,
    http: Client,
}

impl Fixture {
    async fn start() -> Self {
        let harness = RestHarness::start(Arc::new(TestTaskController::new())).await;
        let now = DateTime::from_timestamp(Utc::now().timestamp(), 0).expect("now");
        let clock = Arc::new(ManualWarmthClock::new(now));
        harness.cache_warmth.use_clock(clock.clone());
        Self {
            harness,
            clock,
            now,
            http: Client::new(),
        }
    }

    /// An OpenCode session on the Claude API (a priced, token-billed
    /// surface) at `priority`, with `events` stored in order.
    async fn session(&self, priority: SessionPriority, events: Vec<SessionEvent>) -> String {
        self.labelled_session(priority, &[], events).await
    }

    /// [`Self::session`], its task carrying `labels`.
    async fn labelled_session(
        &self,
        priority: SessionPriority,
        labels: &[(&str, &str)],
        events: Vec<SessionEvent>,
    ) -> String {
        let mut request = RestHarness::sample_task_request();
        for (name, value) in labels {
            request.labels.insert((*name).to_string(), (*value).to_string());
        }
        request.agents[0].agent.software = AgentSoftware::Opencode;
        request.agents[0].model = "claude-sonnet-4-5".to_string();
        request.priority = Some(priority);
        let session_id = self
            .harness
            .session_store
            .create_session(&request)
            .await
            .expect("create session")
            .into_iter()
            .next()
            .expect("one session");
        for event in events {
            self.harness
                .session_store
                .add_session_event(&session_id, event)
                .await
                .expect("store the event");
        }
        session_id
    }

    fn ago(&self, secs: i64) -> DateTime<Utc> {
        self.now - ChronoDuration::seconds(secs)
    }

    async fn inbox(&self, log: &mut TestLog) -> Value {
        self.harness.cache_warmth.settled().await;
        let response = self
            .http
            .get(format!("{}/api/v1/inbox", self.harness.rest_url))
            .send()
            .await
            .expect("GET /api/v1/inbox");
        assert_eq!(response.status(), StatusCode::OK, "the inbox is served");
        let inbox: Value = response.json().await.expect("JSON");
        log.record(format!("inbox: {inbox}"));
        inbox
    }
}

/// The items' session ids, in the served order.
fn order(inbox: &Value) -> Vec<String> {
    inbox["items"]
        .as_array()
        .expect("items")
        .iter()
        .map(|item| item["session"]["id"].as_str().expect("session id").to_string())
        .collect()
}

fn item<'a>(inbox: &'a Value, session_id: &str) -> &'a Value {
    inbox["items"]
        .as_array()
        .expect("items")
        .iter()
        .find(|item| item["session"]["id"] == session_id)
        .unwrap_or_else(|| panic!("{session_id} is in the inbox: {inbox}"))
}

/// Sessions of mixed priority, warmth and stop time come back from
/// `GET /api/v1/inbox` in the specified order with explanations, sessions
/// that do not wait are left out, and advancing the server clock past a
/// cache deadline and the recency windows reorders them.
///
/// @tag inbox-prioritization
/// @tag rest
/// @spec specs/Inbox-Prioritization.md#next-item-selector
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_rest_inbox_orders_sessions() {
    let mut log = TestLog::new("orders-sessions");
    let fixture = Fixture::start().await;
    log.record(format!(
        "server {} now {}",
        fixture.harness.rest_url, fixture.now
    ));

    let urgent_old = fixture
        .session(SessionPriority::Urgent, vec![parked(fixture.ago(3 * 3600))])
        .await;
    let high_cold =
        fixture.session(SessionPriority::High, vec![parked(fixture.ago(30 * 60))]).await;
    // Warm: a 5-minute cache written 20 s ago (deadline in 4:40), parked 15 s ago.
    let warm = fixture
        .session(
            SessionPriority::Normal,
            vec![captured_request(fixture.ago(20)), parked(fixture.ago(15))],
        )
        .await;
    let recent = fixture.session(SessionPriority::Low, vec![parked(fixture.ago(60))]).await;
    let old = fixture
        .session(SessionPriority::Normal, vec![parked(fixture.ago(2 * 3600))])
        .await;
    let question = fixture
        .session(
            SessionPriority::Normal,
            vec![
                SessionEvent::agent_question(
                    "q-7",
                    ah_rest_api_contract::SessionAgentQuestionKind::FreeForm,
                    "Which branch should I rebase onto?",
                    &[],
                    millis(fixture.ago(40 * 60)),
                ),
                SessionEvent::session_awaiting_input("q-7", millis(fixture.ago(40 * 60))),
            ],
        )
        .await;
    // Not waiting: still working; answered (resumed); finished.
    let _working = fixture.session(SessionPriority::Urgent, vec![]).await;
    let _resumed = fixture
        .session(
            SessionPriority::Urgent,
            vec![
                parked(fixture.ago(50)),
                SessionEvent::session_resumed(SessionDeliverer::Human, millis(fixture.ago(40))),
            ],
        )
        .await;
    let completed = fixture.session(SessionPriority::Urgent, vec![parked(fixture.ago(50))]).await;
    fixture.harness.set_session_status(&completed, SessionStatus::Completed).await;

    let inbox = fixture.inbox(&mut log).await;
    assert_eq!(
        order(&inbox),
        [
            urgent_old.as_str(),
            warm.as_str(),
            high_cold.as_str(),
            recent.as_str(),
            old.as_str(),
            question.as_str()
        ],
        "urgent; high: the boosted warm session before the cold high one; normal: the \
         raised low session, then the oldest; nothing that does not wait"
    );
    for (index, served) in inbox["items"].as_array().expect("items").iter().enumerate() {
        assert_eq!(served["position"], index + 1, "positions follow the order");
    }

    let warm_item = item(&inbox, &warm);
    // The server names the session for every client: a local session with a
    // prompt is labelled by its handle and its title (`<display> · <title>`,
    // REST-Service/API.md, the inbox item's `label`).
    let title = warm_item["session"]["title"].as_str().expect("a title");
    let handle = warm_item["session"]["handle"]["display"].as_str().expect("a handle");
    assert_eq!(
        warm_item["session"]["label"].as_str(),
        Some(format!("{handle} · {title}").as_str()),
        "{warm_item}"
    );
    assert_eq!(warm_item["kind"], "ended_turn");
    assert_eq!(warm_item["priority"], "normal");
    assert_eq!(warm_item["effectivePriority"], "high");
    assert_eq!(
        warm_item["boost"]["reasons"],
        serde_json::json!(["cache_warm", "recent"])
    );
    // The later of the two ends: the stop plus the 10-minute window.
    assert_eq!(
        warm_item["boost"]["deadline"],
        (fixture.ago(15) + ChronoDuration::seconds(600))
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
    );
    assert_eq!(
        warm_item["explanation"],
        "Normal priority, raised · cache warm, 4:40 left · stopped just now"
    );
    assert_eq!(warm_item["cacheWarmth"]["state"], "warm");
    assert_eq!(
        warm_item["enteredAt"],
        fixture.ago(15).to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
    );

    let recent_item = item(&inbox, &recent);
    assert_eq!(recent_item["effectivePriority"], "normal");
    assert_eq!(
        recent_item["boost"]["reasons"],
        serde_json::json!(["recent"])
    );
    assert!(
        recent_item["explanation"]
            .as_str()
            .expect("explanation")
            .starts_with("Low priority, raised · "),
        "{recent_item}"
    );

    let question_item = item(&inbox, &question);
    assert_eq!(question_item["kind"], "blocked_question");
    assert_eq!(
        question_item["question"],
        "Which branch should I rebase onto?"
    );
    assert!(
        question_item["boost"].is_null(),
        "an unboosted item has no boost: {question_item}"
    );

    let high_item = item(&inbox, &high_cold);
    assert_eq!(high_item["effectivePriority"], "high");
    assert!(high_item["boost"].is_null());

    // The order is served without any stake, cost or price.
    let mut found = Vec::new();
    keys(&inbox, &mut found);
    for forbidden in ["stake", "cost", "price", "usd", "equivalent", "prefill"] {
        assert!(
            !found.iter().any(|key| key.contains(forbidden)),
            "the inbox carries a {forbidden} field: {inbox}"
        );
    }

    // Ten minutes on: the warm cache is cold and every recency window has
    // ended, so the warm session drops to normal (first there by its
    // stake) and the recent one back to low.
    fixture.clock.set(fixture.now + ChronoDuration::seconds(600));
    let later = fixture.inbox(&mut log).await;
    assert_eq!(
        order(&later),
        [
            urgent_old.as_str(),
            high_cold.as_str(),
            warm.as_str(),
            old.as_str(),
            question.as_str(),
            recent.as_str()
        ],
        "reordered once the boosts ended"
    );
    let warm_item = item(&later, &warm);
    assert_eq!(warm_item["effectivePriority"], "normal");
    assert!(warm_item["boost"].is_null());
    assert_eq!(warm_item["explanation"], "Normal priority · cache cold");
    assert_eq!(item(&later, &recent)["effectivePriority"], "low");
}

/// A proxy-fed baseline's start and feed sessions (`ah.manager.role =
/// feed`) are the Manager's machinery, answered by the proxy and ended by
/// their host: their ended turn is never an inbox item. An evaluation
/// session's ended turn still is, like any other's.
///
/// @tag inbox-prioritization
/// @tag rest
/// @spec specs/Manager-Agent.md#the-seed-fixed-order-append-only-fm-areq22
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_rest_inbox_leaves_out_manager_feed_sessions() {
    let mut log = TestLog::new("leaves-out-feed-sessions");
    let fixture = Fixture::start().await;
    let role = ah_rest_server::manager_session::MANAGER_ROLE_LABEL;
    let feed = fixture
        .labelled_session(
            SessionPriority::Urgent,
            &[(role, ah_rest_server::manager_session::FEED_ROLE)],
            vec![parked(fixture.ago(60))],
        )
        .await;
    let evaluation = fixture
        .labelled_session(
            SessionPriority::Normal,
            &[(role, ah_rest_server::manager_session::EVALUATION_ROLE)],
            vec![parked(fixture.ago(60))],
        )
        .await;
    let inbox = fixture.inbox(&mut log).await;
    let served = order(&inbox);
    assert!(
        !served.contains(&feed),
        "a feed session is not an inbox item: {inbox}"
    );
    assert_eq!(served, [evaluation.as_str()]);
}
