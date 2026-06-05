// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Linear-Channel M3 integration tests.
//!
//! Three verification entries from
//! `specs/Public/Linear-Channel.milestones.org`:
//!
//! - `linear_complexity_budget_throttle` — inject the per-install
//!   complexity-budget tracker at 95 % via the test seam; POST a
//!   webhook; verify it is queued (no dispatch, 200 returned); reset
//!   the tracker (simulate window expiry); call the sweeper; verify
//!   the queued delivery is now processable.
//! - `linear_complexity_budget_alert_at_80` — at 75 %, record a
//!   request worth 10 % so the window crosses 80 %; verify
//!   `install_metadata.last_error == "rate-limit pressure"`.  Reset to
//!   50 %; verify alert clears.
//! - `linear_webhook_retry_idempotent` — POST a webhook with
//!   `webhookId = "abc-123"`; verify the dispatcher records one
//!   inbound + the mock records one `commentCreate`.  POST the SAME
//!   webhook again; verify 200 returned + no second dispatcher call +
//!   no second `commentCreate`.
//!
//! The manual `linear_e2e_real_workspace_canary` verification entry
//! lives in `docs/operations/linear-cutover.md` (operator-driven, no
//! automated coverage in this file).

use ah_bot_manager::adapters::linear::complexity::{LinearComplexityTracker, QueuedLinearDelivery};
use ah_bot_manager::adapters::linear::signature::{LINEAR_SIGNATURE_HEADER, compute_signature};
use ah_bot_manager::{
    ChannelStore, ChatOrgInstallStore, CreateChannelParams, CreateOrgInstallParams,
    LinearCallRecord, MockLinearApiClient,
};
use ah_local_db::{DEFAULT_TENANT_ID, TenantContext};
use ah_rest_server::Server;
use ah_rest_server::config::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::linear_inbound::{
    LinearDispatcherTiming, ScriptedLinearDispatcher, SingleLinearClientResolver,
    apply_complexity_budget_alert, sweep_throttle_queue,
};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

const SIGNING_SECRET: &str = "test-linear-webhook-secret";
const WEBHOOK_SECRET: &str = "wh-secret-linear-m3";
const WORKSPACE_ID: &str = "linear-workspace-uuid-m3";
const ISSUE_UUID: &str = "linear-issue-uuid-m3";
const COMMENT_UUID: &str = "linear-comment-uuid-m3";
const ACTOR_ID: &str = "linear-actor-uuid-m3";

async fn seed_install(
    channel_store: &dyn ChannelStore,
    install_store: &ChatOrgInstallStore,
    webhook_secret: &str,
) -> i64 {
    let tenant = TenantContext::default();
    let channel = channel_store
        .create(
            &tenant,
            &CreateChannelParams {
                channel_type: "linear".to_string(),
                chat_id: None,
                token: Some(String::from_utf8_lossy(b"placeholder").into_owned()),
                agent: None,
                workspace_path: None,
                model: None,
                config: HashMap::new(),
                purpose: None,
                transport: None,
                production: false,
                id: None,
            },
        )
        .await
        .expect("create channels row");

    let install = install_store
        .create(CreateOrgInstallParams {
            channel_id: channel.record.id.clone(),
            channel_type: "linear".to_string(),
            platform_org_id: WORKSPACE_ID.to_string(),
            platform_base_url: None,
            access_token_enc: b"placeholder".to_vec(),
            tenant_id: DEFAULT_TENANT_ID.to_string(),
            installed_by_ah_user_id: "installer".to_string(),
            install_metadata: Some(serde_json::json!({
                "webhook_secret": webhook_secret,
                "signing_secret": SIGNING_SECRET,
                "access_token": "lin-oauth-fixture-token-m3",
                "bot_handle": "ah-bot",
            })),
            enterprise_id: None,
        })
        .await
        .expect("create chat_org_installs row");
    install.id
}

fn sign_for_test(body: &[u8]) -> String {
    compute_signature(SIGNING_SECRET.as_bytes(), body)
}

fn build_envelope(webhook_id: &str) -> serde_json::Value {
    let comment = serde_json::json!({
        "id": COMMENT_UUID,
        "body": "please look — EventDriven dispatch",
        "user": { "id": ACTOR_ID, "name": "Alice Author" },
    });
    serde_json::json!({
        "type": "AppUserNotification",
        "action": "issueMention",
        "createdAt": "2026-06-05T12:00:00Z",
        "organizationId": WORKSPACE_ID,
        "webhookId": webhook_id,
        "webhookTimestamp": chrono::Utc::now().timestamp_millis(),
        "notification": {
            "id": "notif-uuid-1",
            "issueId": ISSUE_UUID,
            "issue": {
                "id": ISSUE_UUID,
                "identifier": "ENG-7",
                "title": "scripted issue",
            },
            "commentId": COMMENT_UUID,
            "comment": comment,
            "actor": { "id": ACTOR_ID, "name": "Alice Author" },
            "mentionedUsers": [{ "id": "bot-uuid" }],
        }
    })
}

// ---------------------------------------------------------------------------
// Test 1: complexity-budget throttle + sweeper
// ---------------------------------------------------------------------------

/// `linear_complexity_budget_throttle` — pre-populate the shared
/// `LinearComplexityTracker` to >= 95 % for the install; verify the
/// next POSTed webhook is queued (200 returned, dispatcher NOT
/// invoked).  Reset the tracker; call the sweeper; verify the queued
/// delivery is surfaced for re-dispatch.
#[tokio::test(flavor = "multi_thread")]
async fn linear_complexity_budget_throttle() {
    let _ = tracing_subscriber::fmt::try_init();

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: ":memory:".to_string(),
        ..ServerConfig::default()
    };
    let mut state =
        DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();

    let install_id = seed_install(
        state.channel_store.as_ref(),
        state.chat_org_installs.as_ref(),
        WEBHOOK_SECRET,
    )
    .await;

    // Replace the default (production-budget) tracker with a small one
    // pre-populated to 96 % so the throttle gate triggers
    // deterministically.  Test seam: directly set the window for the
    // install's stringified row id.
    let tracker = Arc::new(LinearComplexityTracker::with_budget(1_000));
    tracker.set_window(&install_id.to_string(), 960, chrono::Utc::now().timestamp());
    state.linear_complexity_tracker = tracker.clone();
    let throttle_queue = state.linear_throttle_queue.clone();

    // Wire a dispatcher + mock client so we can assert the dispatcher
    // is NOT invoked during the throttle path.
    let mock_client = Arc::new(MockLinearApiClient::new());
    let dispatcher = ScriptedLinearDispatcher::with_timing(
        "should not be called",
        LinearDispatcherTiming {
            heartbeat_interval: Duration::from_secs(60),
        },
    );
    state.linear_dispatcher = Some(dispatcher.clone());
    state.linear_api_per_row = Some(Arc::new(SingleLinearClientResolver {
        client: mock_client.clone(),
    }));

    let server = Server::with_state(config, state.clone()).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let addr = bound.local_addr();
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    // POST a fresh webhook; the throttle gate should queue it.
    let envelope = build_envelope("wh-throttle-1");
    let body = serde_json::to_vec(&envelope).expect("serialize envelope");
    let sig = sign_for_test(&body);
    let url = format!("http://{addr}/api/v1/chat/linear/webhook/{WEBHOOK_SECRET}");
    let http = reqwest::Client::new();
    let resp = http
        .post(&url)
        .header(LINEAR_SIGNATURE_HEADER, &sig)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body)
        .send()
        .await
        .expect("post webhook");
    assert_eq!(
        resp.status().as_u16(),
        200,
        "throttled delivery 200s (Linear suppresses retry)"
    );

    // Give the handler a moment to enqueue and return.
    tokio::time::sleep(Duration::from_millis(100)).await;

    assert!(
        dispatcher.seen().is_empty(),
        "dispatcher NOT invoked while install is throttled; seen={:?}",
        dispatcher.seen().len()
    );
    assert!(
        mock_client.outbox().is_empty(),
        "mock client NOT invoked while install is throttled; outbox={:?}",
        mock_client.outbox()
    );
    assert_eq!(
        throttle_queue.queue_len(&install_id.to_string()),
        1,
        "one delivery queued for the install"
    );

    // Reset the tracker (simulate the rolling-hour window resetting).
    tracker.reset_window(&install_id.to_string());
    assert!(
        !tracker.is_throttled(&install_id.to_string()),
        "post-reset: tracker no longer throttling"
    );

    // Call the sweeper; assert the queued delivery is surfaced for
    // re-dispatch.
    let swept = sweep_throttle_queue(tracker.as_ref(), throttle_queue.as_ref());
    assert_eq!(swept.len(), 1, "sweeper returned exactly one install");
    assert_eq!(swept[0].0, install_id.to_string());
    assert_eq!(swept[0].1.len(), 1, "exactly one queued delivery surfaced");
    assert_eq!(swept[0].1[0].delivery_id, "wh-throttle-1");
    assert_eq!(
        throttle_queue.queue_len(&install_id.to_string()),
        0,
        "sweeper drained the queue"
    );

    serve.abort();
}

// ---------------------------------------------------------------------------
// Test 2: budget-alert at 80 %, clears at 60 %
// ---------------------------------------------------------------------------

/// `linear_complexity_budget_alert_at_80` — drive the tracker from
/// 75 % to 85 % via one `record_request` call; assert the install row's
/// `install_metadata.last_error` reads `"rate-limit pressure"`.  Reset
/// the window to 50 %; re-run the alert helper; assert the alert is
/// cleared.
#[tokio::test(flavor = "multi_thread")]
async fn linear_complexity_budget_alert_at_80() {
    let _ = tracing_subscriber::fmt::try_init();

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: ":memory:".to_string(),
        ..ServerConfig::default()
    };
    let state = DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();

    let install_id = seed_install(
        state.channel_store.as_ref(),
        state.chat_org_installs.as_ref(),
        WEBHOOK_SECRET,
    )
    .await;

    // Use a small budget tracker (1000 points) so percentages map
    // 1:1 onto points.  Open the window at t=0 with 750 points.
    let tracker = LinearComplexityTracker::with_budget(1_000);
    let now = chrono::Utc::now().timestamp();
    tracker.set_window(&install_id.to_string(), 750, now);
    let initial_pct = tracker.current_pct_at(&install_id.to_string(), now);
    assert!(
        (74.5..=75.5).contains(&initial_pct),
        "tracker seeded at ~75 %; got {initial_pct:.1}"
    );

    // Record a request worth 100 points; window now reads 85 % > 80 %.
    let new_pct = tracker.record_request_at(&install_id.to_string(), 100, now + 1);
    assert!(
        (84.5..=85.5).contains(&new_pct),
        "post-record: ~85 %; got {new_pct:.1}"
    );
    // Apply the alert helper.
    apply_complexity_budget_alert(state.chat_org_installs.as_ref(), install_id, new_pct)
        .await
        .expect("apply alert");

    let row = state
        .chat_org_installs
        .get_by_id(install_id)
        .await
        .expect("get_by_id")
        .expect("install row");
    let metadata = row.metadata_json();
    assert_eq!(
        metadata.get("last_error").and_then(|v| v.as_str()),
        Some("rate-limit pressure"),
        "after crossing 80 %, last_error = 'rate-limit pressure'; got metadata={metadata}"
    );

    // Reset the tracker window (simulate the rolling-hour boundary
    // firing).  current_pct_at after the reset returns 0; we want the
    // 50 % case, so re-seed at 500 points to demonstrate alert
    // clearing.
    tracker.set_window(&install_id.to_string(), 500, now + 3700);
    let drop_pct = tracker.current_pct_at(&install_id.to_string(), now + 3701);
    assert!(
        (49.5..=50.5).contains(&drop_pct),
        "post-reset window at ~50 %; got {drop_pct:.1}"
    );
    apply_complexity_budget_alert(state.chat_org_installs.as_ref(), install_id, drop_pct)
        .await
        .expect("apply alert clear");

    let row = state
        .chat_org_installs
        .get_by_id(install_id)
        .await
        .expect("get_by_id")
        .expect("install row");
    let metadata = row.metadata_json();
    assert!(
        metadata.get("last_error").is_none()
            || metadata.get("last_error").and_then(|v| v.as_str()) != Some("rate-limit pressure"),
        "after dropping below 60 %, the 'rate-limit pressure' alert clears; got metadata={metadata}"
    );
}

// ---------------------------------------------------------------------------
// Test 3: webhook retry is idempotent (dedup by webhookId)
// ---------------------------------------------------------------------------

/// `linear_webhook_retry_idempotent` — POST a webhook with
/// `webhookId = "abc-123"`; verify it dispatches (one dispatcher call +
/// one `commentCreate`).  POST the SAME webhook again; verify 200 +
/// no second dispatcher call + no second `commentCreate`.
///
/// Linear's idempotency key lives in the body (`webhookId`), not in a
/// header — the M1 webhook handler dedups via `webhookId` (the same
/// `chat_webhook_deliveries.delivery_id` lookup as GitHub +
/// GitLab).  M3 verifies the contract holds end-to-end.
#[tokio::test(flavor = "multi_thread")]
async fn linear_webhook_retry_idempotent() {
    let _ = tracing_subscriber::fmt::try_init();

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: ":memory:".to_string(),
        ..ServerConfig::default()
    };
    let mut state =
        DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();

    seed_install(
        state.channel_store.as_ref(),
        state.chat_org_installs.as_ref(),
        WEBHOOK_SECRET,
    )
    .await;

    let mock_client = Arc::new(MockLinearApiClient::new());
    let dispatcher = ScriptedLinearDispatcher::with_timing(
        "idempotent-reply",
        LinearDispatcherTiming {
            heartbeat_interval: Duration::from_secs(60),
        },
    );
    state.linear_dispatcher = Some(dispatcher.clone());
    state.linear_api_per_row = Some(Arc::new(SingleLinearClientResolver {
        client: mock_client.clone(),
    }));

    let server = Server::with_state(config, state.clone()).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let addr = bound.local_addr();
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    let envelope = build_envelope("abc-123");
    let body = serde_json::to_vec(&envelope).expect("serialize envelope");
    let sig = sign_for_test(&body);
    let url = format!("http://{addr}/api/v1/chat/linear/webhook/{WEBHOOK_SECRET}");
    let http = reqwest::Client::new();

    // First POST: fresh delivery — dispatched, agent invoked.
    let resp = http
        .post(&url)
        .header(LINEAR_SIGNATURE_HEADER, &sig)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body.clone())
        .send()
        .await
        .expect("post webhook #1");
    assert_eq!(
        resp.status().as_u16(),
        200,
        "fresh delivery returns 200; got {}",
        resp.status()
    );

    // Wait for the dispatcher + mock to record their first round-trip.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        let dispatch_done = !dispatcher.seen().is_empty();
        let mock_done = mock_client
            .outbox()
            .iter()
            .any(|r| matches!(r, LinearCallRecord::PostComment { .. }));
        if dispatch_done && mock_done {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let first_seen_len = dispatcher.seen().len();
    let first_comments_len = mock_client
        .outbox()
        .iter()
        .filter(|r| matches!(r, LinearCallRecord::PostComment { .. }))
        .count();
    assert_eq!(first_seen_len, 1, "first delivery dispatched exactly once");
    assert_eq!(
        first_comments_len, 1,
        "first delivery produced exactly one commentCreate"
    );
    assert!(
        state.chat_webhook_deliveries.exists("abc-123").await.expect("exists check"),
        "webhookId recorded in chat_webhook_deliveries on the first POST"
    );

    // Second POST with the SAME envelope (webhookId = abc-123).
    // Linear's at-least-once retry semantics: AH must 200 immediately
    // and NOT dispatch again.
    let resp_retry = http
        .post(&url)
        .header(LINEAR_SIGNATURE_HEADER, &sig)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body)
        .send()
        .await
        .expect("post webhook #2");
    assert_eq!(
        resp_retry.status().as_u16(),
        200,
        "duplicate delivery returns 200; got {}",
        resp_retry.status()
    );

    // Give the (would-be) dispatcher path a moment.  Nothing should
    // change.
    tokio::time::sleep(Duration::from_millis(200)).await;

    let second_seen_len = dispatcher.seen().len();
    let second_comments_len = mock_client
        .outbox()
        .iter()
        .filter(|r| matches!(r, LinearCallRecord::PostComment { .. }))
        .count();
    assert_eq!(
        second_seen_len, 1,
        "retry MUST NOT trigger a second dispatcher invocation; seen={second_seen_len}"
    );
    assert_eq!(
        second_comments_len, 1,
        "retry MUST NOT trigger a second commentCreate; comments={second_comments_len}"
    );

    serve.abort();
}

// ---------------------------------------------------------------------------
// Test (helper): queue mechanics smoke-check
// ---------------------------------------------------------------------------

/// Direct smoke-check that the queue surface drains FIFO under the
/// sweeper.  This complements `linear_complexity_budget_throttle` —
/// the throttle test exercises the webhook path; this exercises the
/// queue + sweeper plumbing without the REST surface so a future
/// refactor of either piece surfaces a focused failure.
#[tokio::test]
async fn linear_throttle_queue_sweeper_drains_only_unthrottled() {
    let tracker = LinearComplexityTracker::with_budget(1_000);
    let queue = ah_bot_manager::LinearThrottleQueue::new();

    // Two installs queued: install A throttled, install B not.
    let now = chrono::Utc::now().timestamp();
    tracker.set_window("A", 960, now);
    tracker.set_window("B", 100, now);
    queue.enqueue(
        "A",
        QueuedLinearDelivery {
            delivery_id: "d-A-1".to_string(),
            body: b"{}".to_vec(),
        },
    );
    queue.enqueue(
        "B",
        QueuedLinearDelivery {
            delivery_id: "d-B-1".to_string(),
            body: b"{}".to_vec(),
        },
    );

    let swept = sweep_throttle_queue(&tracker, &queue);
    assert_eq!(swept.len(), 1, "only install B (unthrottled) drains");
    assert_eq!(swept[0].0, "B");
    assert_eq!(
        queue.queue_len("A"),
        1,
        "throttled install A remains queued"
    );
    assert_eq!(queue.queue_len("B"), 0, "unthrottled install B was drained");
}
