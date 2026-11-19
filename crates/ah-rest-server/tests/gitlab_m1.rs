// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! GitLab-Channel M1 integration tests.
//!
//! These tests boot the AH REST server in-process against an in-memory
//! SQLite DB seeded with a `chat_org_installs` row + a
//! `chat_project_bindings` row, then exercise the GitLab webhook
//! endpoint end-to-end:
//!
//! - `gitlab_m1_note_hook_roundtrip` — a Note Hook webhook → modern
//!   signature verify → delivery dedup → project-binding lookup →
//!   scripted dispatcher → outbound `post_note` round-trip.
//! - `gitlab_m1_discussion_reply_threading` — Note Hook fires inside
//!   an existing discussion (`object_attributes.discussion_id` set);
//!   outbound routes to `post_discussion_note`, not `post_note`.
//! - `gitlab_m1_self_hosted_base_url` — two installs, two
//!   `platform_base_url` values, two scripted dispatchers; each
//!   install's outbound goes to its own configured base URL.

use ah_bot_manager::adapters::gitlab::signature::{
    GITLAB_DELIVERY_HEADER, GITLAB_SIGNATURE_HEADER, compute_signature,
};
use ah_bot_manager::{
    ChannelStore, ChatOrgInstallStore, ChatProjectBindingStore, CreateChannelParams,
    CreateOrgInstallParams, CreateProjectBindingParams, GitLabIssuableKind, MockGitLabApiClient,
};
use ah_local_db::{DEFAULT_TENANT_ID, TenantContext};
use ah_rest_server::Server;
use ah_rest_server::config::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::gitlab_inbound::{ScriptedGitLabDispatcher, SingleGitLabClientResolver};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

const SIGNING_SECRET: &str = "test-gitlab-webhook-secret";
const WEBHOOK_SECRET: &str = "wh-secret-gitlab-m1";
const ORG_PATH: &str = "acme";
const PROJECT_ID: u64 = 12345;
const ISSUE_IID: u32 = 7;
const HUMAN_COMMENTER: &str = "alice";
const HUMAN_COMMENTER_ID: u64 = 42_001;
const TRIGGERING_NOTE_ID: u64 = 999_001;
const WORKSPACE_ID: &str = "W-test";
const DEFAULT_BASE_URL: &str = "https://gitlab.example.com";
const EXISTING_DISCUSSION_ID: &str = "discussion-abc-123";

async fn seed_install_and_binding(
    channel_store: &dyn ChannelStore,
    install_store: &ChatOrgInstallStore,
    project_store: &ChatProjectBindingStore,
    webhook_secret: &str,
    platform_base_url: &str,
    project_id: u64,
    workspace_id: &str,
) -> i64 {
    seed_install_and_binding_with_org(
        channel_store,
        install_store,
        project_store,
        webhook_secret,
        platform_base_url,
        project_id,
        workspace_id,
        ORG_PATH,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn seed_install_and_binding_with_org(
    channel_store: &dyn ChannelStore,
    install_store: &ChatOrgInstallStore,
    project_store: &ChatProjectBindingStore,
    webhook_secret: &str,
    platform_base_url: &str,
    project_id: u64,
    workspace_id: &str,
    platform_org_id: &str,
) -> i64 {
    let tenant = TenantContext::default();
    let channel = channel_store
        .create(
            &tenant,
            &CreateChannelParams {
                channel_type: "gitlab".to_string(),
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
            channel_type: "gitlab".to_string(),
            platform_org_id: platform_org_id.to_string(),
            platform_base_url: Some(platform_base_url.to_string()),
            access_token_enc: b"placeholder".to_vec(),
            org_id: DEFAULT_TENANT_ID.to_string(),
            installed_by_ah_user_id: "installer".to_string(),
            install_metadata: Some(serde_json::json!({
                "webhook_secret": webhook_secret,
                "signing_secret": SIGNING_SECRET,
                "group_access_token": "glpat-test-fixture",
                "bot_handle": "ah-bot",
                "signature_scheme": "modern",
            })),
            enterprise_id: None,
        })
        .await
        .expect("create chat_org_installs row");

    project_store
        .create(CreateProjectBindingParams {
            channel_type: "gitlab".to_string(),
            platform_project_id: project_id.to_string(),
            platform_project_path: Some(format!("{platform_org_id}/demo")),
            org_id: DEFAULT_TENANT_ID.to_string(),
            workspace_id: workspace_id.to_string(),
            bound_by_ah_user_id: "installer".to_string(),
        })
        .await
        .expect("create chat_project_bindings row");
    install.id
}

/// The install's hook URL as the server registers it (and the only GitLab
/// hook URL it serves): `/api/v1/chat/gitlab/webhook/{install_id}/{secret}`.
fn hook_url(addr: std::net::SocketAddr, install_id: i64, webhook_secret: &str) -> String {
    format!("http://{addr}/api/v1/chat/gitlab/webhook/{install_id}/{webhook_secret}")
}

fn sign_for_test(body: &[u8], now: i64) -> String {
    compute_signature(SIGNING_SECRET.as_bytes(), body, now)
}

fn note_hook_envelope(discussion_id: Option<&str>) -> serde_json::Value {
    let mut object_attributes = serde_json::json!({
        "id": TRIGGERING_NOTE_ID,
        "noteable_type": "Issue",
        "noteable_id": ISSUE_IID,
        "note": "@ah-bot please review this issue",
        "created_at": "2026-06-04 00:00:00 UTC",
    });
    if let Some(did) = discussion_id {
        object_attributes.as_object_mut().unwrap().insert(
            "discussion_id".to_string(),
            serde_json::Value::String(did.to_string()),
        );
    }
    serde_json::json!({
        "object_kind": "note",
        "event_type": "note",
        "user": {
            "id": HUMAN_COMMENTER_ID,
            "username": HUMAN_COMMENTER,
            "name": "Alice Author",
        },
        "project": {
            "id": PROJECT_ID,
            "path_with_namespace": format!("{ORG_PATH}/demo"),
        },
        "object_attributes": object_attributes,
        "issue": {
            "id": 900_001,
            "iid": ISSUE_IID,
            "title": "scripted issue",
            "state": "opened",
        },
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn gitlab_m1_note_hook_roundtrip() {
    let _ = tracing_subscriber::fmt::try_init();

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: ":memory:".to_string(),
        ..ServerConfig::default()
    };
    let mut state =
        DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();

    let install_id = seed_install_and_binding(
        state.channel_store.as_ref(),
        state.chat_org_installs.as_ref(),
        state.chat_project_bindings.as_ref(),
        WEBHOOK_SECRET,
        DEFAULT_BASE_URL,
        PROJECT_ID,
        WORKSPACE_ID,
    )
    .await;

    let mock_client = Arc::new(MockGitLabApiClient::new());
    // Seed a thread for completeness (the scripted dispatcher does not
    // fetch in M1, but seeding keeps the test forward-compatible).
    mock_client.set_thread(
        PROJECT_ID,
        ISSUE_IID,
        GitLabIssuableKind::Issue,
        ah_bot_manager::conversational_channel::BoundedThread {
            title: "scripted issue".to_string(),
            body: "the body".to_string(),
            comments: vec![],
            metadata: std::collections::HashMap::new(),
            latest_message: None,
        },
    );

    let dispatcher = ScriptedGitLabDispatcher::new("Acknowledged — scripted M1 reply.");
    state.gitlab_dispatcher = Some(dispatcher.clone());
    state.gitlab_api_per_row = Some(Arc::new(SingleGitLabClientResolver {
        client: mock_client.clone(),
    }));

    let server = Server::with_state(config, state.clone()).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let addr = bound.local_addr();
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    let body = serde_json::to_vec(&note_hook_envelope(None)).expect("serialize note envelope");
    let now = chrono::Utc::now().timestamp();
    let sig = sign_for_test(&body, now);
    let delivery_id = "11111111-aaaa-4111-8111-111111111111";

    let url = hook_url(addr, install_id, WEBHOOK_SECRET);
    let client = reqwest::Client::new();
    let resp = client
        .post(&url)
        .header(GITLAB_SIGNATURE_HEADER, &sig)
        .header(GITLAB_DELIVERY_HEADER, delivery_id)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body)
        .send()
        .await
        .expect("post webhook");
    assert_eq!(
        resp.status().as_u16(),
        200,
        "fresh delivery returns 200 on successful dispatch"
    );

    // Poll for the dispatcher + mock outbox to record.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        if !dispatcher.seen().is_empty() && !mock_client.outbox().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }

    let seen = dispatcher.seen();
    assert_eq!(
        seen.len(),
        1,
        "dispatcher observed exactly one inbound event"
    );
    let (install, parsed) = &seen[0];
    assert_eq!(install.channel_type, "gitlab");
    assert_eq!(install.platform_org_id, ORG_PATH);
    assert_eq!(parsed.project_id, PROJECT_ID);
    assert_eq!(parsed.thread_iid, ISSUE_IID);
    assert_eq!(parsed.note_id, TRIGGERING_NOTE_ID);
    assert_eq!(parsed.commenter, HUMAN_COMMENTER);
    assert_eq!(parsed.commenter_id, HUMAN_COMMENTER_ID);
    assert_eq!(parsed.delivery_id, delivery_id);
    assert!(
        parsed.discussion_id.is_none(),
        "top-level note carries no discussion_id"
    );

    let outbox = mock_client.outbox();
    assert_eq!(
        outbox.len(),
        1,
        "mock client received exactly one post_note"
    );
    let call = &outbox[0];
    assert_eq!(call.project_id, PROJECT_ID);
    assert_eq!(call.issuable_iid, ISSUE_IID);
    assert_eq!(call.kind, GitLabIssuableKind::Issue);
    assert!(
        call.discussion_id.is_none(),
        "top-level reply must go to post_note, not post_discussion_note"
    );
    assert_eq!(call.body, "Acknowledged — scripted M1 reply.");
    assert_eq!(call.base_url, DEFAULT_BASE_URL);

    // chat_webhook_deliveries was populated.
    assert!(
        state.chat_webhook_deliveries.exists(delivery_id).await.expect("exists check"),
        "delivery_id recorded in chat_webhook_deliveries"
    );

    serve.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn gitlab_m1_discussion_reply_threading() {
    let _ = tracing_subscriber::fmt::try_init();

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: ":memory:".to_string(),
        ..ServerConfig::default()
    };
    let mut state =
        DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();

    let install_id = seed_install_and_binding(
        state.channel_store.as_ref(),
        state.chat_org_installs.as_ref(),
        state.chat_project_bindings.as_ref(),
        WEBHOOK_SECRET,
        DEFAULT_BASE_URL,
        PROJECT_ID,
        WORKSPACE_ID,
    )
    .await;

    let mock_client = Arc::new(MockGitLabApiClient::new());
    let dispatcher = ScriptedGitLabDispatcher::new("scripted reply inside discussion");
    state.gitlab_dispatcher = Some(dispatcher.clone());
    state.gitlab_api_per_row = Some(Arc::new(SingleGitLabClientResolver {
        client: mock_client.clone(),
    }));

    let server = Server::with_state(config, state.clone()).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let addr = bound.local_addr();
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    let body = serde_json::to_vec(&note_hook_envelope(Some(EXISTING_DISCUSSION_ID)))
        .expect("serialize note envelope");
    let now = chrono::Utc::now().timestamp();
    let sig = sign_for_test(&body, now);
    let delivery_id = "22222222-bbbb-4222-8222-222222222222";

    let url = hook_url(addr, install_id, WEBHOOK_SECRET);
    let client = reqwest::Client::new();
    let resp = client
        .post(&url)
        .header(GITLAB_SIGNATURE_HEADER, &sig)
        .header(GITLAB_DELIVERY_HEADER, delivery_id)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body)
        .send()
        .await
        .expect("post webhook");
    assert_eq!(resp.status().as_u16(), 200);

    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        if !dispatcher.seen().is_empty() && !mock_client.outbox().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }

    let seen = dispatcher.seen();
    assert_eq!(seen.len(), 1);
    let (_, parsed) = &seen[0];
    assert_eq!(
        parsed.discussion_id.as_deref(),
        Some(EXISTING_DISCUSSION_ID),
        "discussion_id captured from envelope"
    );

    let outbox = mock_client.outbox();
    assert_eq!(outbox.len(), 1);
    let call = &outbox[0];
    assert_eq!(
        call.discussion_id.as_deref(),
        Some(EXISTING_DISCUSSION_ID),
        "outbound MUST route to /discussions/{{discussion_id}}/notes — preserving threaded UX"
    );
    assert_eq!(call.project_id, PROJECT_ID);
    assert_eq!(call.issuable_iid, ISSUE_IID);
    assert_eq!(call.kind, GitLabIssuableKind::Issue);
    assert_eq!(call.body, "scripted reply inside discussion");

    serve.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn gitlab_m1_self_hosted_base_url() {
    let _ = tracing_subscriber::fmt::try_init();

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: ":memory:".to_string(),
        ..ServerConfig::default()
    };
    let mut state =
        DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();

    // Two installs, two webhook secrets, two base URLs, two project
    // ids (distinct so the binding lookup doesn't collide).
    const WEBHOOK_A: &str = "wh-tenant-a";
    const WEBHOOK_B: &str = "wh-tenant-b";
    const BASE_URL_A: &str = "https://gitlab.com";
    const BASE_URL_B: &str = "https://gitlab.acme.internal";
    const PROJECT_A: u64 = 11_111;
    const PROJECT_B: u64 = 22_222;
    const WORKSPACE_A: &str = "W-tenant-a";
    const WORKSPACE_B: &str = "W-tenant-b";

    let install_a = seed_install_and_binding_with_org(
        state.channel_store.as_ref(),
        state.chat_org_installs.as_ref(),
        state.chat_project_bindings.as_ref(),
        WEBHOOK_A,
        BASE_URL_A,
        PROJECT_A,
        WORKSPACE_A,
        "tenant-a",
    )
    .await;
    let install_b = seed_install_and_binding_with_org(
        state.channel_store.as_ref(),
        state.chat_org_installs.as_ref(),
        state.chat_project_bindings.as_ref(),
        WEBHOOK_B,
        BASE_URL_B,
        PROJECT_B,
        WORKSPACE_B,
        "tenant-b",
    )
    .await;

    let mock_client = Arc::new(MockGitLabApiClient::new());
    let dispatcher = ScriptedGitLabDispatcher::new("multi-base-url reply");
    state.gitlab_dispatcher = Some(dispatcher.clone());
    state.gitlab_api_per_row = Some(Arc::new(SingleGitLabClientResolver {
        client: mock_client.clone(),
    }));

    let server = Server::with_state(config, state.clone()).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let addr = bound.local_addr();
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    // Build a note hook envelope for project A.
    let envelope_a = serde_json::json!({
        "object_kind": "note",
        "event_type": "note",
        "user": {
            "id": HUMAN_COMMENTER_ID,
            "username": HUMAN_COMMENTER,
            "name": "Alice Author",
        },
        "project": {
            "id": PROJECT_A,
            "path_with_namespace": "tenant-a/repo",
        },
        "object_attributes": {
            "id": 800_001,
            "noteable_type": "Issue",
            "noteable_id": 7,
            "note": "@ah-bot tenant A ping",
            "created_at": "2026-06-04 00:00:00 UTC",
        },
        "issue": {
            "id": 900_010,
            "iid": 7,
            "title": "tenant A issue",
            "state": "opened",
        },
    });
    let body_a = serde_json::to_vec(&envelope_a).expect("serialize A");
    let now = chrono::Utc::now().timestamp();
    let sig_a = sign_for_test(&body_a, now);
    let delivery_a = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";

    let envelope_b = serde_json::json!({
        "object_kind": "note",
        "event_type": "note",
        "user": {
            "id": HUMAN_COMMENTER_ID,
            "username": HUMAN_COMMENTER,
            "name": "Alice Author",
        },
        "project": {
            "id": PROJECT_B,
            "path_with_namespace": "tenant-b/repo",
        },
        "object_attributes": {
            "id": 800_002,
            "noteable_type": "Issue",
            "noteable_id": 11,
            "note": "@ah-bot tenant B ping",
            "created_at": "2026-06-04 00:00:00 UTC",
        },
        "issue": {
            "id": 900_020,
            "iid": 11,
            "title": "tenant B issue",
            "state": "opened",
        },
    });
    let body_b = serde_json::to_vec(&envelope_b).expect("serialize B");
    let sig_b = sign_for_test(&body_b, now);
    let delivery_b = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb";

    let client = reqwest::Client::new();
    let url_a = hook_url(addr, install_a, WEBHOOK_A);
    let url_b = hook_url(addr, install_b, WEBHOOK_B);

    let resp_a = client
        .post(&url_a)
        .header(GITLAB_SIGNATURE_HEADER, &sig_a)
        .header(GITLAB_DELIVERY_HEADER, delivery_a)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body_a)
        .send()
        .await
        .expect("post A");
    assert_eq!(resp_a.status().as_u16(), 200);

    let resp_b = client
        .post(&url_b)
        .header(GITLAB_SIGNATURE_HEADER, &sig_b)
        .header(GITLAB_DELIVERY_HEADER, delivery_b)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body_b)
        .send()
        .await
        .expect("post B");
    assert_eq!(resp_b.status().as_u16(), 200);

    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        if mock_client.outbox().len() >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }

    let outbox = mock_client.outbox();
    assert_eq!(outbox.len(), 2, "both installs routed their inbound note");

    // Find the call for project A and assert its base URL matches.
    let call_a = outbox.iter().find(|c| c.project_id == PROJECT_A).expect("call for project A");
    assert_eq!(
        call_a.base_url, BASE_URL_A,
        "install A's outbound MUST use install A's platform_base_url"
    );
    assert_eq!(call_a.issuable_iid, 7);

    let call_b = outbox.iter().find(|c| c.project_id == PROJECT_B).expect("call for project B");
    assert_eq!(
        call_b.base_url, BASE_URL_B,
        "install B's outbound MUST use install B's platform_base_url"
    );
    assert_eq!(call_b.issuable_iid, 11);

    serve.abort();
}
