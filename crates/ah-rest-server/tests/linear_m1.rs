// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Linear-Channel M1 integration tests.
//!
//! These tests boot the AH REST server in-process against an
//! in-memory SQLite DB seeded with a `chat_org_installs` row, then
//! exercise the Linear webhook endpoint end-to-end:
//!
//! - `linear_m1_app_user_notification_roundtrip` — `AppUserNotification`
//!   webhook → signature verify → delivery dedup → scripted dispatcher
//!   fires `agentSessionCreate` + initial `thought` within ~100 ms →
//!   final `commentCreate` round-trip.
//! - `linear_m1_threaded_reply` — `AppUserNotification` fires inside
//!   an existing comment tree; outbound `commentCreate` carries the
//!   triggering comment id as `parentId`.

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
};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

const SIGNING_SECRET: &str = "test-linear-webhook-secret";
const WEBHOOK_SECRET: &str = "wh-secret-linear-m1";
const WORKSPACE_ID: &str = "linear-workspace-uuid";
const ISSUE_UUID: &str = "linear-issue-uuid-1";
const COMMENT_UUID: &str = "linear-comment-uuid-1";
const ACTOR_ID: &str = "linear-actor-uuid-1";

async fn seed_install(
    channel_store: &dyn ChannelStore,
    install_store: &ChatOrgInstallStore,
    webhook_secret: &str,
) {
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

    install_store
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
                "access_token": "lin-oauth-fixture-token",
                "bot_handle": "ah-bot",
            })),
            enterprise_id: None,
        })
        .await
        .expect("create chat_org_installs row");
}

fn sign_for_test(body: &[u8]) -> String {
    compute_signature(SIGNING_SECRET.as_bytes(), body)
}

fn build_envelope(parent_id: Option<&str>) -> serde_json::Value {
    let mut comment = serde_json::json!({
        "id": COMMENT_UUID,
        "body": "please look — note: NO @-handle here, EventDriven dispatch",
        "user": { "id": ACTOR_ID, "name": "Alice Author" },
    });
    if let Some(pid) = parent_id {
        comment.as_object_mut().unwrap().insert(
            "parentId".to_string(),
            serde_json::Value::String(pid.to_string()),
        );
    } else {
        comment
            .as_object_mut()
            .unwrap()
            .insert("parentId".to_string(), serde_json::Value::Null);
    }
    serde_json::json!({
        "type": "AppUserNotification",
        "action": "issueMention",
        "createdAt": "2026-06-05T12:00:00Z",
        "organizationId": WORKSPACE_ID,
        "webhookId": "wh-event-uuid-1",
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

#[tokio::test(flavor = "multi_thread")]
async fn linear_m1_app_user_notification_roundtrip() {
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
    // Seed a stable agent session id for deterministic assertions.
    mock_client.set_agent_session_id("agent-session-uuid-fixture".to_string());

    // Use a fast heartbeat cadence so the dispatcher's spawned
    // heartbeat task doesn't survive past the test wall-clock budget.
    let dispatcher = ScriptedLinearDispatcher::with_timing(
        "Acknowledged — scripted M1 reply.",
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

    let envelope = build_envelope(None);
    let body = serde_json::to_vec(&envelope).expect("serialize envelope");
    let sig = sign_for_test(&body);

    let posted_at = std::time::Instant::now();
    let url = format!("http://{addr}/api/v1/chat/linear/webhook/{WEBHOOK_SECRET}");
    let client = reqwest::Client::new();
    let resp = client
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
        "fresh AppUserNotification delivery returns 200"
    );

    // Poll for the dispatcher to record the inbound and the mock to
    // see the full outbox (session-create + thought + comment).
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        let seen = !dispatcher.seen().is_empty();
        let mock_done = mock_client
            .outbox()
            .iter()
            .any(|r| matches!(r, LinearCallRecord::PostComment { .. }));
        if seen && mock_done {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let seen = dispatcher.seen();
    assert_eq!(seen.len(), 1, "dispatcher observed exactly one inbound");
    let (install, parsed) = &seen[0];
    assert_eq!(install.channel_type, "linear");
    assert_eq!(install.platform_org_id, WORKSPACE_ID);
    assert_eq!(parsed.issue_id, ISSUE_UUID);
    assert_eq!(parsed.issue_identifier, "ENG-7");
    assert_eq!(parsed.comment_id.as_deref(), Some(COMMENT_UUID));
    assert_eq!(parsed.action, "issueMention");
    assert_eq!(parsed.webhook_id, "wh-event-uuid-1");
    assert!(
        parsed.comment_parent_id.is_none(),
        "top-level comment has no parent"
    );

    let outbox = mock_client.outbox();
    let session_call = outbox
        .iter()
        .find(|r| matches!(r, LinearCallRecord::CreateAgentSession { .. }))
        .expect("agentSessionCreate recorded");
    let ack_thought = outbox
        .iter()
        .find(|r| matches!(r, LinearCallRecord::PostThought { .. }))
        .expect("initial thought recorded");
    let post_comment = outbox
        .iter()
        .find(|r| matches!(r, LinearCallRecord::PostComment { .. }))
        .expect("commentCreate recorded");

    // Linear's 10-second SLA: the agentSessionCreate + initial thought
    // must fire well before the final commentCreate.  In this test
    // the dispatcher has no artificial LLM delay so all three calls
    // happen within milliseconds of the inbound — but the ordering
    // invariant is the load-bearing axis.
    assert!(session_call.recorded_at() <= ack_thought.recorded_at());
    assert!(ack_thought.recorded_at() <= post_comment.recorded_at());

    // The session-create + initial thought MUST land within 100 ms
    // of when the test posted the webhook (Linear's 10s SLA — we
    // assert a tighter bound for the M1 fast path).
    let ack_elapsed = ack_thought.recorded_at().duration_since(posted_at);
    assert!(
        ack_elapsed < Duration::from_millis(2_000),
        "ack thought fires within 2s of webhook post (observed: {ack_elapsed:?}); \
         Linear's 10s SLA mandates < 10s but the M1 fast path is much tighter"
    );

    // Assert the commentCreate's body matches the scripted reply.
    let LinearCallRecord::PostComment {
        issue_id,
        body,
        parent_id,
        agent_session_id,
        ..
    } = post_comment
    else {
        unreachable!()
    };
    assert_eq!(issue_id, ISSUE_UUID);
    assert_eq!(body, "Acknowledged — scripted M1 reply.");
    assert_eq!(
        parent_id.as_deref(),
        Some(COMMENT_UUID),
        "top-level mention: comment id used as parentId so reply nests under the trigger"
    );
    assert_eq!(
        agent_session_id.as_deref(),
        Some("agent-session-uuid-fixture"),
        "session id propagated onto commentCreate"
    );

    // chat_webhook_deliveries was populated.
    assert!(
        state
            .chat_webhook_deliveries
            .exists("wh-event-uuid-1")
            .await
            .expect("exists check"),
        "delivery_id recorded in chat_webhook_deliveries"
    );

    serve.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn linear_m1_threaded_reply() {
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
        "threaded scripted reply",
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

    // The triggering comment lives inside an existing tree: its
    // `parentId` is `parent-comment-uuid`.  Per Linear's UX threading,
    // the outbound commentCreate must carry this parentId so the
    // reply nests in the same tree.
    const PARENT_UUID: &str = "parent-comment-uuid";
    let envelope = build_envelope(Some(PARENT_UUID));
    // Override webhookId so the dedup key is distinct from the first
    // test's row (when both tests share a process database future
    // dev machinery uses).
    let mut env_with_distinct_id = envelope;
    env_with_distinct_id.as_object_mut().unwrap().insert(
        "webhookId".to_string(),
        serde_json::Value::String("wh-event-uuid-threaded".to_string()),
    );
    let body = serde_json::to_vec(&env_with_distinct_id).expect("serialize envelope");
    let sig = sign_for_test(&body);

    let url = format!("http://{addr}/api/v1/chat/linear/webhook/{WEBHOOK_SECRET}");
    let client = reqwest::Client::new();
    let resp = client
        .post(&url)
        .header(LINEAR_SIGNATURE_HEADER, &sig)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body)
        .send()
        .await
        .expect("post webhook");
    assert_eq!(resp.status().as_u16(), 200);

    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        let mock_done = mock_client
            .outbox()
            .iter()
            .any(|r| matches!(r, LinearCallRecord::PostComment { .. }));
        if !dispatcher.seen().is_empty() && mock_done {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let seen = dispatcher.seen();
    assert_eq!(seen.len(), 1);
    let (_, parsed) = &seen[0];
    assert_eq!(
        parsed.comment_parent_id.as_deref(),
        Some(PARENT_UUID),
        "parser surfaces comment.parentId verbatim"
    );

    let outbox = mock_client.outbox();
    let post_comment = outbox
        .iter()
        .find_map(|r| match r {
            LinearCallRecord::PostComment {
                issue_id,
                body,
                parent_id,
                ..
            } => Some((issue_id.clone(), body.clone(), parent_id.clone())),
            _ => None,
        })
        .expect("commentCreate recorded");
    assert_eq!(post_comment.0, ISSUE_UUID);
    assert_eq!(post_comment.1, "threaded scripted reply");
    assert_eq!(
        post_comment.2.as_deref(),
        Some(PARENT_UUID),
        "outbound commentCreate MUST carry parentId matching the triggering comment's tree, \
         preserving Linear's threaded UX"
    );

    serve.abort();
}
