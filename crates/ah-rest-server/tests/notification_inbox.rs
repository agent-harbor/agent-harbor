// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for Notification-Routing Milestone A.2.
//!
//! Exercises the publish / list / acknowledge REST surface end-to-end
//! through a real `ah-rest-server` boot.  Verification entries from
//! `milestones/Notification-Routing.milestones.org` §A.2:
//!
//!   1. webui_inbox_publish_and_list
//!   2. webui_inbox_acknowledge_state_machine
//!   3. webui_inbox_default_routing_when_no_routes
//!   4. notification_listing_filters
//!
//! Pattern reused from `notification_routes_crud.rs`: per-test sqlite
//! file in a tempdir (NOT `:memory:`) per the WhatsApp M2 aliasing-bug
//! rule.

use ah_local_db::DEFAULT_TENANT_ID;
use ah_rest_server::Server;
use ah_rest_server::config::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicU64, Ordering};

static DB_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Per-test fresh sqlite file path.  Same pattern as
/// `notification_routes_crud.rs` — never `:memory:`.
fn fresh_db_path() -> String {
    let pid = std::process::id();
    let n = DB_COUNTER.fetch_add(1, Ordering::SeqCst);
    let p = std::env::temp_dir().join(format!("ah_notif_inbox_{pid}_{n}.sqlite"));
    let _ = std::fs::remove_file(&p);
    format!("sqlite:{}", p.display())
}

/// Boot a server with a fresh DB and return `(addr, abort_handle)`.
async fn boot_server() -> (String, tokio::task::JoinHandle<()>) {
    let _ = tracing_subscriber::fmt::try_init();
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: fresh_db_path(),
        ..ServerConfig::default()
    };
    let state = DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();
    assert!(
        state.notification_routes.is_some(),
        "notification-routing store should be wired for SQLite tests"
    );
    assert!(
        !state.notification_sinks.is_empty(),
        "WebUI inbox sink should be registered at boot when the store is wired"
    );
    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let addr = bound.local_addr().to_string();
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });
    (addr, serve)
}

/// Build a sample `NewNotification` body destined for `user-1`.
fn sample_notification_body(kind: &str, urgency: &str) -> Value {
    json!({
        "recipient": {"kind": "user", "id": "user-1"},
        "kind": kind,
        "urgency": urgency,
        "source": {"kind": "infrastructure", "component": "tests"},
        "payload": {
            "title": format!("hello {kind}"),
            "body": "world",
            "body_format": "markdown",
            "attachments": [],
            "extras": {}
        },
        "expect_response": false
    })
}

// ---------------------------------------------------------------------------
// 1. webui_inbox_publish_and_list
// ---------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread")]
async fn webui_inbox_publish_and_list() {
    let (addr, _serve) = boot_server().await;
    let http = reqwest::Client::new();
    let base = format!("http://{addr}/api/v1/notifications");

    // POST a notification.
    let body = sample_notification_body("TaskCompletion", "Medium");
    let resp = http.post(&base).json(&body).send().await.expect("post");
    let status = resp.status();
    let bytes = resp.bytes().await.expect("bytes");
    assert_eq!(
        status,
        reqwest::StatusCode::CREATED,
        "POST should return 201; body={}",
        String::from_utf8_lossy(&bytes),
    );
    let created: Value = serde_json::from_slice(&bytes).expect("POST response body should be JSON");
    let id = created.get("id").and_then(|v| v.as_str()).expect("id present").to_string();
    assert_eq!(
        created.get("org_id").and_then(|v| v.as_str()),
        Some(DEFAULT_TENANT_ID),
    );
    // Synchronous happy path: parent transitioned all the way to completed.
    assert_eq!(
        created.get("state").and_then(|v| v.as_str()),
        Some("completed"),
        "expect_response=false should land in completed; got body {created}",
    );

    // GET the list with explicit recipient.
    let list_url = format!("{base}?recipient_user=user-1");
    let resp = http.get(&list_url).send().await.expect("list");
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let list: Value = resp.json().await.expect("json");
    let rows = list.as_array().expect("array");
    assert_eq!(rows.len(), 1, "expected exactly one row, got {list}");
    assert_eq!(
        rows[0].get("id").and_then(|v| v.as_str()),
        Some(id.as_str())
    );

    // GET the single notification with deliveries embedded.
    let resp = http.get(format!("{base}/{id}")).send().await.expect("get");
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let v: Value = resp.json().await.expect("json");
    let deliveries = v.get("deliveries").and_then(|d| d.as_array()).expect("deliveries array");
    assert_eq!(deliveries.len(), 1);
    assert_eq!(
        deliveries[0].get("state").and_then(|v| v.as_str()),
        Some("delivered"),
        "delivery should be in delivered state; got {v}",
    );
    assert_eq!(
        deliveries[0].get("sink_id").and_then(|v| v.as_str()),
        Some("webui_inbox"),
    );

    // GET the deliveries-only endpoint and confirm parity.
    let resp = http.get(format!("{base}/{id}/deliveries")).send().await.expect("deliveries");
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let dlist: Value = resp.json().await.expect("json");
    let drows = dlist.as_array().expect("array");
    assert_eq!(drows.len(), 1);
    assert_eq!(
        drows[0].get("state").and_then(|v| v.as_str()),
        Some("delivered"),
    );
}

// ---------------------------------------------------------------------------
// 2. webui_inbox_acknowledge_state_machine
// ---------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread")]
async fn webui_inbox_acknowledge_state_machine() {
    let (addr, _serve) = boot_server().await;
    let http = reqwest::Client::new();
    let base = format!("http://{addr}/api/v1/notifications");

    // Publish.
    let body = sample_notification_body("DraftApproval", "High");
    let resp = http.post(&base).json(&body).send().await.expect("post");
    assert_eq!(resp.status(), reqwest::StatusCode::CREATED);
    let created: Value = resp.json().await.expect("json");
    let id = created.get("id").and_then(|v| v.as_str()).expect("id").to_string();

    // Acknowledge (empty body).
    let resp = http
        .post(format!("{base}/{id}/acknowledge"))
        .json(&json!({}))
        .send()
        .await
        .expect("ack");
    assert_eq!(
        resp.status(),
        reqwest::StatusCode::NO_CONTENT,
        "acknowledge should return 204; body={:?}",
        resp.text().await,
    );

    // GET single → notification state Completed, delivery Acknowledged.
    let resp = http.get(format!("{base}/{id}")).send().await.expect("get");
    let v: Value = resp.json().await.expect("json");
    assert_eq!(
        v.get("state").and_then(|s| s.as_str()),
        Some("completed"),
        "notification must transition to completed after ack; got {v}",
    );
    let deliveries = v.get("deliveries").and_then(|d| d.as_array()).expect("deliveries");
    assert_eq!(deliveries.len(), 1);
    assert_eq!(
        deliveries[0].get("state").and_then(|s| s.as_str()),
        Some("acknowledged"),
        "delivery must transition to acknowledged after ack; got {v}",
    );
    // delivered_at + responded_at should both be populated.
    assert!(
        deliveries[0].get("delivered_at").map(|v| !v.is_null()).unwrap_or(false),
        "delivered_at populated"
    );
    assert!(
        deliveries[0].get("responded_at").map(|v| !v.is_null()).unwrap_or(false),
        "responded_at populated on ack"
    );
}

// ---------------------------------------------------------------------------
// 3. webui_inbox_default_routing_when_no_routes
// ---------------------------------------------------------------------------
//
// With zero notification_routes rows configured, publishing must still
// land in the webui inbox via the A.2 default-sink shortcut.  The
// previous test already runs without explicit routes, but this test
// asserts the route table is empty BEFORE the publish so we know the
// success isn't an accident of test ordering.
#[tokio::test(flavor = "multi_thread")]
async fn webui_inbox_default_routing_when_no_routes() {
    let (addr, _serve) = boot_server().await;
    let http = reqwest::Client::new();
    let base = format!("http://{addr}/api/v1/notifications");
    let routes_base = format!("http://{addr}/api/v1/notification-routes");

    // Sanity: routes table is empty.
    let resp = http.get(&routes_base).send().await.expect("list-routes");
    let routes_list: Value = resp.json().await.expect("json");
    assert_eq!(
        routes_list.as_array().map(|a| a.len()),
        Some(0),
        "routes table should be empty at fresh boot; got {routes_list}",
    );

    // Publish.
    let body = sample_notification_body("General", "Low");
    let resp = http.post(&base).json(&body).send().await.expect("post");
    assert_eq!(resp.status(), reqwest::StatusCode::CREATED);
    let created: Value = resp.json().await.expect("json");
    let id = created.get("id").and_then(|v| v.as_str()).expect("id").to_string();
    assert_eq!(
        created.get("state").and_then(|v| v.as_str()),
        Some("completed"),
        "default-route publish should still complete; got {created}",
    );

    // The delivery must have landed in webui_inbox specifically.
    let resp = http.get(format!("{base}/{id}/deliveries")).send().await.expect("deliveries");
    let dlist: Value = resp.json().await.expect("json");
    let drows = dlist.as_array().expect("array");
    assert_eq!(drows.len(), 1);
    assert_eq!(
        drows[0].get("sink_id").and_then(|v| v.as_str()),
        Some("webui_inbox"),
        "default sink must be webui_inbox; got {dlist}",
    );
}

// ---------------------------------------------------------------------------
// 4. notification_listing_filters
// ---------------------------------------------------------------------------
//
// Exercises each list filter independently: ?state=, ?kind=, ?since=,
// ?until=, ?limit=.
#[tokio::test(flavor = "multi_thread")]
async fn notification_listing_filters() {
    let (addr, _serve) = boot_server().await;
    let http = reqwest::Client::new();
    let base = format!("http://{addr}/api/v1/notifications");

    // Mix of kinds.
    let kinds = [
        "TaskCompletion",
        "DraftApproval",
        "BuildComplete",
        "TaskCompletion",
        "PrReviewRequested",
    ];
    let mut posted_ids = Vec::new();
    for k in kinds {
        let body = sample_notification_body(k, "Medium");
        let resp = http.post(&base).json(&body).send().await.expect("post");
        assert_eq!(resp.status(), reqwest::StatusCode::CREATED, "kind={k}");
        let v: Value = resp.json().await.expect("json");
        let id = v.get("id").and_then(|v| v.as_str()).expect("id").to_string();
        posted_ids.push(id);
        // Brief sleep so created_at values diverge enough for since/until.
        tokio::time::sleep(std::time::Duration::from_millis(15)).await;
    }

    // ---- unfiltered → all 5 rows.
    let resp = http.get(format!("{base}?recipient_user=user-1")).send().await.expect("list");
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let list: Value = resp.json().await.expect("json");
    assert_eq!(list.as_array().map(|a| a.len()), Some(5));

    // ---- ?kind=TaskCompletion → 2 rows.
    let resp = http
        .get(format!("{base}?recipient_user=user-1&kind=TaskCompletion"))
        .send()
        .await
        .expect("list");
    let list: Value = resp.json().await.expect("json");
    let rows = list.as_array().expect("array");
    assert_eq!(rows.len(), 2, "TaskCompletion count; got {list}");
    for r in rows {
        assert_eq!(
            r.get("kind").and_then(|v| v.as_str()),
            Some("TaskCompletion")
        );
    }

    // ---- ?kind=DraftApproval → 1 row.
    let resp = http
        .get(format!("{base}?recipient_user=user-1&kind=DraftApproval"))
        .send()
        .await
        .expect("list");
    let list: Value = resp.json().await.expect("json");
    assert_eq!(list.as_array().map(|a| a.len()), Some(1));

    // ---- ?state=completed → 5 rows (all completed at A.2's happy path).
    let resp = http
        .get(format!("{base}?recipient_user=user-1&state=completed"))
        .send()
        .await
        .expect("list");
    let list: Value = resp.json().await.expect("json");
    assert_eq!(list.as_array().map(|a| a.len()), Some(5));

    // ---- ?state=pending → 0 rows.
    let resp = http
        .get(format!("{base}?recipient_user=user-1&state=pending"))
        .send()
        .await
        .expect("list");
    let list: Value = resp.json().await.expect("json");
    assert_eq!(list.as_array().map(|a| a.len()), Some(0));

    // ---- ?limit=2 → 2 rows (newest first).
    let resp = http
        .get(format!("{base}?recipient_user=user-1&limit=2"))
        .send()
        .await
        .expect("list");
    let list: Value = resp.json().await.expect("json");
    assert_eq!(list.as_array().map(|a| a.len()), Some(2));

    // ---- ?since= bracket: pick the middle row's created_at and assert
    // we get strictly the rows posted at-or-after.
    let resp = http.get(format!("{base}/{}", posted_ids[2])).send().await.expect("get-middle");
    let middle: Value = resp.json().await.expect("json");
    let middle_ts = middle.get("created_at").and_then(|v| v.as_str()).expect("ts").to_string();
    let resp = http
        .get(format!(
            "{base}?recipient_user=user-1&since={}",
            urlencoding::encode(&middle_ts)
        ))
        .send()
        .await
        .expect("list-since");
    let list: Value = resp.json().await.expect("json");
    // Inclusive lower bound on `created_at` → at least the middle row itself.
    let n = list.as_array().expect("arr").len();
    assert!((1..=3).contains(&n), "since={middle_ts} filter; got {list}");

    // ---- ?until= upper bound: posting before middle_ts should yield ≤ 2.
    let resp = http
        .get(format!(
            "{base}?recipient_user=user-1&until={}",
            urlencoding::encode(&middle_ts)
        ))
        .send()
        .await
        .expect("list-until");
    let list: Value = resp.json().await.expect("json");
    let n_until = list.as_array().expect("arr").len();
    assert!(n_until <= 2, "until={middle_ts} filter; got {list}");

    // ---- bad ?state= → 400.
    let resp = http
        .get(format!("{base}?recipient_user=user-1&state=nonsense"))
        .send()
        .await
        .expect("list-bad");
    assert_eq!(
        resp.status(),
        reqwest::StatusCode::BAD_REQUEST,
        "unknown state must surface 400",
    );

    // ---- bad ?kind= → 400.
    let resp = http
        .get(format!("{base}?recipient_user=user-1&kind=NotAKind"))
        .send()
        .await
        .expect("list-bad-kind");
    assert_eq!(
        resp.status(),
        reqwest::StatusCode::BAD_REQUEST,
        "unknown kind must surface 400",
    );

    // ---- no recipient → 400 (we don't surface a tenant-wide inbox in A.2).
    let resp = http.get(&base).send().await.expect("list-no-recipient");
    assert_eq!(
        resp.status(),
        reqwest::StatusCode::BAD_REQUEST,
        "list without recipient must surface 400 in A.2",
    );
}

// ---------------------------------------------------------------------------
// Inbox Prioritization M4: SessionCacheExpiring
// ---------------------------------------------------------------------------
//
// The production dependencies and server boot as above, with
// `inbox.notify-before` set. A session is driven by pushing the events a
// recorder reports through the session store (a captured LLM request that
// wrote a 150,000-token prefix on a 5-minute cache, then the agent parking
// for the user). The only stand-in is the server's injectable clock, a
// `ManualWarmthClock`, so the cache approaches its deadline without waiting
// for it.

mod cache_expiring {
    use std::sync::Arc;
    use std::time::Duration;

    use ah_domain_types::AgentSoftware;
    use ah_local_db::DEFAULT_TENANT_ID;
    use ah_notification_routing::{
        ListNotificationsFilters, NotificationKind, NotificationKindMatcher, NotificationRecipient,
    };
    use ah_rest_api_contract::{
        SessionEvent, SessionLlmRequestCapture, SessionLlmRequestEvent, TokenUsage,
        TokenUsageSource,
    };
    use ah_rest_server::Server;
    use ah_rest_server::cache_warmth::ManualWarmthClock;
    use ah_rest_server::config::ServerConfig;
    use ah_rest_server::dependencies::DefaultServerDependencies;
    use ah_rest_server::inbox::InboxSettings;
    use ah_rest_server::state::AppState;
    use ah_rest_server::test_harness::rest_harness::RestHarness;
    use chrono::{DateTime, Duration as ChronoDuration, Utc};

    /// How long the notifier may take to act on a change.
    const WAIT: Duration = Duration::from_secs(20);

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

    struct Booted {
        state: AppState,
        clock: Arc<ManualWarmthClock>,
        now: DateTime<Utc>,
        addr: String,
        _serve: tokio::task::JoinHandle<()>,
    }

    async fn boot(notify_before: Option<Duration>) -> Booted {
        let inbox = InboxSettings {
            notify_before,
            ..InboxSettings::default()
        };
        let config = ServerConfig {
            bind_addr: "127.0.0.1:0".parse().unwrap(),
            database_path: super::fresh_db_path(),
            inbox,
            ..ServerConfig::default()
        };
        let state =
            DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();
        // The clock is installed before the server starts its tasks, so the
        // notifier sleeps on it.
        let now = DateTime::from_timestamp(Utc::now().timestamp(), 0).expect("now");
        let clock = Arc::new(ManualWarmthClock::new(now));
        state.cache_warmth.use_clock(clock.clone());
        let server = Server::with_state(config, state.clone()).await.expect("server");
        let bound = server.bind().await.expect("bind");
        let addr = bound.local_addr().to_string();
        let serve = tokio::spawn(async move {
            let _ = bound.serve().await;
        });
        Booted {
            state,
            clock,
            now,
            addr,
            _serve: serve,
        }
    }

    impl Booted {
        /// A warm OpenCode session on the Claude API: the request at `at`,
        /// the agent parked 5 s later.
        async fn warm_session(&self, at: DateTime<Utc>) -> String {
            let mut request = RestHarness::sample_task_request();
            request.agents[0].agent.software = AgentSoftware::Opencode;
            request.agents[0].model = "claude-sonnet-4-5".to_string();
            let session_id = self
                .state
                .session_store
                .create_session(&request)
                .await
                .expect("create session")
                .into_iter()
                .next()
                .expect("one session");
            for event in [
                captured_request(at),
                SessionEvent::session_awaiting_input(
                    "claude-stop-hook",
                    millis(at + ChronoDuration::seconds(5)),
                ),
            ] {
                self.state
                    .session_store
                    .add_session_event(&session_id, event)
                    .await
                    .expect("store the event");
            }
            session_id
        }

        /// The `SessionCacheExpiring` notifications raised for `session_id`.
        async fn notices(&self, session_id: &str) -> usize {
            let store = self.state.notification_routes.clone().expect("notification store");
            let filters = ListNotificationsFilters {
                kind: Some(NotificationKindMatcher::AnyOf(vec![
                    NotificationKind::SessionCacheExpiring,
                ])),
                limit: Some(100),
                ..ListNotificationsFilters::default()
            };
            let recipient = NotificationRecipient::Role {
                org_id: DEFAULT_TENANT_ID.to_string(),
                role: "operator".to_string(),
            };
            store
                .list_notifications(DEFAULT_TENANT_ID, &recipient, &filters)
                .await
                .expect("list notifications")
                .into_iter()
                .filter(|notification| notification.payload.extras["session_id"] == session_id)
                .count()
        }

        /// Wait until `session_id` has a notice (the notifier works on its
        /// own task; this waits for its effect, it times nothing).
        async fn await_notice(&self, session_id: &str) {
            tokio::time::timeout(WAIT, async {
                while self.notices(session_id).await == 0 {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            })
            .await
            .unwrap_or_else(|_| panic!("a SessionCacheExpiring notice for {session_id}"));
        }

        async fn inbox(&self) -> serde_json::Value {
            reqwest::get(format!("http://{}/api/v1/inbox", self.addr))
                .await
                .expect("GET /api/v1/inbox")
                .json()
                .await
                .expect("JSON")
        }
    }

    /// With `inbox.notify-before` set, a boosted session approaching its
    /// cache deadline produces exactly one `SessionCacheExpiring`.
    ///
    /// @tag inbox-prioritization
    /// @tag rest
    /// @spec specs/Inbox-Prioritization.md#notifications
    #[tokio::test(flavor = "multi_thread")]
    async fn e2e_rest_inbox_raises_session_cache_expiring() {
        // The cache boost ends at the deadline (anchor + 300 s) minus the
        // 60 s reach margin, anchor + 240 s; two minutes before that is
        // anchor + 120 s.
        let booted = boot(Some(Duration::from_secs(120))).await;
        let first = booted.warm_session(booted.now).await;
        booted.state.cache_warmth.settled().await;
        assert_eq!(booted.notices(&first).await, 0, "not yet due at the anchor");

        booted.clock.set(booted.now + ChronoDuration::seconds(121));
        booted.await_notice(&first).await;

        // A later pass of the notifier (proven by a second session's notice,
        // raised after it) raises nothing more for the first.
        booted.clock.set(booted.now + ChronoDuration::seconds(150));
        let second = booted.warm_session(booted.now + ChronoDuration::seconds(10)).await;
        booted.await_notice(&second).await;
        assert_eq!(
            booted.notices(&first).await,
            1,
            "exactly one notice for the first session"
        );
        assert_eq!(booted.notices(&second).await, 1);
    }

    /// The same session with `inbox.notify-before` off (the default): it is
    /// boosted in the inbox past the point a notice would be due, and none
    /// is raised.
    ///
    /// @tag inbox-prioritization
    /// @tag rest
    /// @spec specs/Inbox-Prioritization.md#notifications
    #[tokio::test(flavor = "multi_thread")]
    async fn e2e_rest_inbox_raises_no_session_cache_expiring_when_off() {
        let booted = boot(None).await;
        let session = booted.warm_session(booted.now).await;
        booted.clock.set(booted.now + ChronoDuration::seconds(121));
        booted.state.cache_warmth.settled().await;
        let inbox = booted.inbox().await;
        let item = inbox["items"]
            .as_array()
            .expect("items")
            .iter()
            .find(|item| item["session"]["id"] == session.as_str())
            .cloned()
            .expect("the session waits");
        assert!(
            item["boost"]["reasons"]
                .as_array()
                .is_some_and(|reasons| reasons.iter().any(|r| r == "cache_warm")),
            "vacuity: the session is cache-boosted when a notice would be due: {item}"
        );
        assert_eq!(
            booted.notices(&session).await,
            0,
            "notify-before off: no notice"
        );
    }
}
