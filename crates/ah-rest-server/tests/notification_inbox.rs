// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for Notification-Routing Milestone A.2.
//!
//! Exercises the publish / list / acknowledge REST surface end-to-end
//! through a real `ah-rest-server` boot.  Verification entries from
//! `specs/Public/Notification-Routing.milestones.org` §A.2:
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
        created.get("tenant_id").and_then(|v| v.as_str()),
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
