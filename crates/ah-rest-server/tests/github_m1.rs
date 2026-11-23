// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! GitHub-Channel M1 integration tests.
//!
//! These tests boot the AH REST server in-process against an in-memory
//! SQLite DB seeded with a `chat_org_installs` row + a
//! `chat_project_bindings` row, then exercise the GitHub webhook
//! endpoint end-to-end:
//!
//! - `github_m1_issue_comment_roundtrip` — an `issue_comment.created`
//!   webhook → signature verify → delivery dedup → project-binding
//!   lookup → scripted dispatcher → outbound `post_issue_comment`.
//! - `github_m1_delivery_idempotency` — the same delivery POSTed twice;
//!   second is 200-OKed without a second dispatch.
//! - `github_m1_pr_review_comment_roundtrip` — a
//!   `pull_request_review_comment.created` event routes to
//!   `post_pull_request_review_comment` (not `post_issue_comment`); the
//!   file_path + line round-trip.
//! - `github_m1_shared_installation_dispatches_through_the_binding_owner` —
//!   with a second organization's install linking the same forge
//!   installation, a comment on the bound repository is dispatched once,
//!   through the install of the organization holding the binding, inline and
//!   from the pause sweeper.

use ah_bot_manager::adapters::github::signature::{
    GITHUB_DELIVERY_HEADER, GITHUB_EVENT_HEADER, GITHUB_SIGNATURE_HEADER, compute_signature,
};
use ah_bot_manager::{
    ChannelStore, ChatOrgInstallStore, ChatProjectBindingStore, CreateChannelParams,
    CreateOrgInstallParams, CreateProjectBindingParams, MockGitHubApiClient,
};
use ah_local_db::{DEFAULT_TENANT_ID, TenantContext};
use ah_rest_server::Server;
use ah_rest_server::config::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::github_inbound::{
    ScriptedGitHubDispatcher, SingleGitHubClientResolver, sweep_pause_state_once,
};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

const SIGNING_SECRET: &str = "test-github-webhook-secret";
/// The last segment of the App's webhook URL, fixed at App registration. The
/// server does not read it: a delivery is verified with the App-level secret
/// and resolved by its `installation.id`.
const WEBHOOK_SECRET: &str = "wh-secret-github-m1";
const ORG_LOGIN: &str = "acme";
const REPO_NAME: &str = "demo";
const REPO_ID: &str = "12345";
const INSTALLATION_ID: u64 = 99;
const ISSUE_NUMBER: u32 = 7;
const PR_NUMBER: u32 = 11;
const HUMAN_COMMENTER: &str = "alice";
const TRIGGERING_COMMENT_ID: u64 = 555_001;
const TRIGGERING_PR_COMMENT_ID: u64 = 555_002;
const WORKSPACE_ID: &str = "W-test";

/// Seed a `channels` row + matching GitHub `chat_org_installs` row +
/// matching `chat_project_bindings` row.  Mirrors the Slack M1 seed
/// helper but with the BoundedThread binding kind.
async fn seed_github_install_and_binding(
    channel_store: &dyn ChannelStore,
    install_store: &ChatOrgInstallStore,
    project_store: &ChatProjectBindingStore,
) {
    let tenant = TenantContext::default();
    let channel = channel_store
        .create(
            &tenant,
            &CreateChannelParams {
                channel_type: "github".to_string(),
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
            channel_type: "github".to_string(),
            platform_org_id: ORG_LOGIN.to_string(),
            platform_base_url: None,
            access_token_enc: b"placeholder".to_vec(),
            org_id: DEFAULT_TENANT_ID.to_string(),
            installed_by_ah_user_id: "installer".to_string(),
            install_metadata: Some(serde_json::json!({
                // No per-install routing or signing secret: deliveries are
                // verified with the App-level secret and resolved by
                // `installation_id` (operator decision 2026-11-18).
                "installation_id": INSTALLATION_ID,
                "bot_handle": "agent-harbor[bot]",
            })),
            enterprise_id: None,
        })
        .await
        .expect("create chat_org_installs row");

    project_store
        .create(CreateProjectBindingParams {
            channel_type: "github".to_string(),
            platform_project_id: REPO_ID.to_string(),
            platform_project_path: Some(format!("{ORG_LOGIN}/{REPO_NAME}")),
            org_id: DEFAULT_TENANT_ID.to_string(),
            workspace_id: WORKSPACE_ID.to_string(),
            bound_by_ah_user_id: "installer".to_string(),
        })
        .await
        .expect("create chat_project_bindings row");
}

fn sign_for_test(body: &[u8]) -> String {
    compute_signature(SIGNING_SECRET.as_bytes(), body)
}

fn issue_comment_envelope() -> serde_json::Value {
    serde_json::json!({
        "action": "created",
        "repository": {
            "id": REPO_ID.parse::<u64>().unwrap(),
            "name": REPO_NAME,
            "owner": { "login": ORG_LOGIN },
            "full_name": format!("{ORG_LOGIN}/{REPO_NAME}"),
        },
        "issue": {
            "number": ISSUE_NUMBER,
            "title": "scripted issue",
        },
        "comment": {
            "id": TRIGGERING_COMMENT_ID,
            "body": "@agent-harbor[bot] please review",
            "user": { "login": HUMAN_COMMENTER },
            "created_at": "2026-06-04T00:00:00Z",
        },
        "installation": { "id": INSTALLATION_ID },
        "sender": { "login": HUMAN_COMMENTER },
    })
}

fn pr_review_comment_envelope() -> serde_json::Value {
    serde_json::json!({
        "action": "created",
        "repository": {
            "id": REPO_ID.parse::<u64>().unwrap(),
            "name": REPO_NAME,
            "owner": { "login": ORG_LOGIN },
            "full_name": format!("{ORG_LOGIN}/{REPO_NAME}"),
        },
        "pull_request": {
            "number": PR_NUMBER,
            "title": "scripted PR",
        },
        "comment": {
            "id": TRIGGERING_PR_COMMENT_ID,
            "body": "@agent-harbor[bot] check this line",
            "user": { "login": HUMAN_COMMENTER },
            "commit_id": "deadbeef0123456789abcdef0123456789abcdef",
            "path": "src/lib.rs",
            "line": 42,
            "created_at": "2026-06-04T00:00:00Z",
        },
        "installation": { "id": INSTALLATION_ID },
        "sender": { "login": HUMAN_COMMENTER },
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn github_m1_issue_comment_roundtrip() {
    let _ = tracing_subscriber::fmt::try_init();

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: ":memory:".to_string(),
        // The App-level webhook secret every delivery is signed with.
        github_webhook_secret: Some(SIGNING_SECRET.to_string()),
        ..ServerConfig::default()
    };
    let mut state =
        DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();

    seed_github_install_and_binding(
        state.channel_store.as_ref(),
        state.chat_org_installs.as_ref(),
        state.chat_project_bindings.as_ref(),
    )
    .await;

    let mock_client = Arc::new(MockGitHubApiClient::new());
    // Seed a thread so the production dispatcher path (M2) could fetch
    // it; the scripted M1 dispatcher doesn't fetch, but seeding here
    // keeps the test agnostic to the dispatcher implementation choice.
    mock_client.set_thread(
        ORG_LOGIN,
        REPO_NAME,
        ISSUE_NUMBER,
        ah_bot_manager::conversational_channel::BoundedThread {
            title: "scripted issue".to_string(),
            body: "the body".to_string(),
            comments: vec![],
            metadata: std::collections::HashMap::new(),
            latest_message: None,
        },
    );

    let dispatcher = ScriptedGitHubDispatcher::new("Acknowledged — scripted M1 reply.");
    state.github_dispatcher = Some(dispatcher.clone());
    state.github_api_per_row = Some(Arc::new(SingleGitHubClientResolver {
        client: mock_client.clone(),
    }));

    let server = Server::with_state(config, state.clone()).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let addr = bound.local_addr();
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    let body = serde_json::to_vec(&issue_comment_envelope()).expect("serialize event envelope");
    let sig = sign_for_test(&body);
    let delivery_id = "00000000-0000-4000-8000-000000000001";

    let url = format!("http://{addr}/api/v1/chat/github/webhook/{WEBHOOK_SECRET}");
    let client = reqwest::Client::new();
    let resp = client
        .post(&url)
        .header(GITHUB_SIGNATURE_HEADER, &sig)
        .header(GITHUB_DELIVERY_HEADER, delivery_id)
        .header(GITHUB_EVENT_HEADER, "issue_comment")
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
    assert_eq!(install.channel_type, "github");
    assert_eq!(install.platform_org_id, ORG_LOGIN);
    assert_eq!(parsed.repo_id, REPO_ID);
    assert_eq!(parsed.repo_owner, ORG_LOGIN);
    assert_eq!(parsed.repo_name, REPO_NAME);
    assert_eq!(parsed.thread_number, ISSUE_NUMBER);
    assert_eq!(parsed.comment_id, TRIGGERING_COMMENT_ID);
    assert_eq!(parsed.commenter, HUMAN_COMMENTER);
    assert_eq!(parsed.installation_id, INSTALLATION_ID);
    assert_eq!(parsed.delivery_id, delivery_id);

    let outbox = mock_client.outbox();
    assert_eq!(
        outbox.len(),
        1,
        "mock client received exactly one post_issue_comment"
    );
    let call = &outbox[0];
    assert_eq!(call.owner, ORG_LOGIN);
    assert_eq!(call.repo, REPO_NAME);
    assert_eq!(call.issue, ISSUE_NUMBER);
    assert_eq!(call.body, "Acknowledged — scripted M1 reply.");

    // The pr-review outbox MUST NOT have been touched for an issue.
    assert!(
        mock_client.pr_review_outbox().is_empty(),
        "no PR-review comment for an issue inbound"
    );

    // The dedup row landed in the deliveries table.
    assert!(
        state.chat_webhook_deliveries.exists(delivery_id).await.expect("exists check"),
        "delivery_id recorded in chat_webhook_deliveries"
    );

    serve.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn github_m1_delivery_idempotency() {
    let _ = tracing_subscriber::fmt::try_init();

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: ":memory:".to_string(),
        // The App-level webhook secret every delivery is signed with.
        github_webhook_secret: Some(SIGNING_SECRET.to_string()),
        ..ServerConfig::default()
    };
    let mut state =
        DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();

    seed_github_install_and_binding(
        state.channel_store.as_ref(),
        state.chat_org_installs.as_ref(),
        state.chat_project_bindings.as_ref(),
    )
    .await;

    let mock_client = Arc::new(MockGitHubApiClient::new());
    let dispatcher = ScriptedGitHubDispatcher::new("scripted reply");
    state.github_dispatcher = Some(dispatcher.clone());
    state.github_api_per_row = Some(Arc::new(SingleGitHubClientResolver {
        client: mock_client.clone(),
    }));

    let server = Server::with_state(config, state.clone()).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let addr = bound.local_addr();
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    let body = serde_json::to_vec(&issue_comment_envelope()).expect("serialize");
    let sig = sign_for_test(&body);
    let delivery_id = "11111111-1111-4111-8111-111111111111";

    let url = format!("http://{addr}/api/v1/chat/github/webhook/{WEBHOOK_SECRET}");
    let client = reqwest::Client::new();

    // First delivery: should dispatch.
    let resp1 = client
        .post(&url)
        .header(GITHUB_SIGNATURE_HEADER, &sig)
        .header(GITHUB_DELIVERY_HEADER, delivery_id)
        .header(GITHUB_EVENT_HEADER, "issue_comment")
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body.clone())
        .send()
        .await
        .expect("post 1");
    assert_eq!(resp1.status().as_u16(), 200);

    // Wait for the first dispatch to complete.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        if !dispatcher.seen().is_empty() && !mock_client.outbox().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    assert_eq!(dispatcher.seen().len(), 1);
    assert_eq!(mock_client.outbox().len(), 1);

    // Second delivery (same delivery_id): should 200 immediately
    // without a second dispatch.
    let resp2 = client
        .post(&url)
        .header(GITHUB_SIGNATURE_HEADER, &sig)
        .header(GITHUB_DELIVERY_HEADER, delivery_id)
        .header(GITHUB_EVENT_HEADER, "issue_comment")
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body)
        .send()
        .await
        .expect("post 2");
    assert_eq!(
        resp2.status().as_u16(),
        200,
        "duplicate delivery still 200-OKs"
    );

    // Give the runtime a moment to potentially mis-fire a duplicate
    // dispatch — none should land.
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(
        dispatcher.seen().len(),
        1,
        "second delivery did NOT trigger a second dispatch"
    );
    assert_eq!(
        mock_client.outbox().len(),
        1,
        "second delivery did NOT trigger a second outbound comment"
    );

    serve.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn github_m1_pr_review_comment_roundtrip() {
    let _ = tracing_subscriber::fmt::try_init();

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: ":memory:".to_string(),
        // The App-level webhook secret every delivery is signed with.
        github_webhook_secret: Some(SIGNING_SECRET.to_string()),
        ..ServerConfig::default()
    };
    let mut state =
        DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();

    seed_github_install_and_binding(
        state.channel_store.as_ref(),
        state.chat_org_installs.as_ref(),
        state.chat_project_bindings.as_ref(),
    )
    .await;

    let mock_client = Arc::new(MockGitHubApiClient::new());
    let dispatcher = ScriptedGitHubDispatcher::new("review reply");
    state.github_dispatcher = Some(dispatcher.clone());
    state.github_api_per_row = Some(Arc::new(SingleGitHubClientResolver {
        client: mock_client.clone(),
    }));

    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let addr = bound.local_addr();
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    let body = serde_json::to_vec(&pr_review_comment_envelope()).expect("serialize");
    let sig = sign_for_test(&body);
    let delivery_id = "22222222-2222-4222-8222-222222222222";

    let url = format!("http://{addr}/api/v1/chat/github/webhook/{WEBHOOK_SECRET}");
    let client = reqwest::Client::new();
    let resp = client
        .post(&url)
        .header(GITHUB_SIGNATURE_HEADER, &sig)
        .header(GITHUB_DELIVERY_HEADER, delivery_id)
        .header(GITHUB_EVENT_HEADER, "pull_request_review_comment")
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body)
        .send()
        .await
        .expect("post");
    assert_eq!(resp.status().as_u16(), 200);

    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        if !dispatcher.seen().is_empty() && !mock_client.pr_review_outbox().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }

    let seen = dispatcher.seen();
    assert_eq!(seen.len(), 1);
    let (_, parsed) = &seen[0];
    assert_eq!(parsed.thread_number, PR_NUMBER);
    assert_eq!(
        parsed.commit_sha.as_deref(),
        Some("deadbeef0123456789abcdef0123456789abcdef")
    );
    assert_eq!(parsed.file_path.as_deref(), Some("src/lib.rs"));
    assert_eq!(parsed.line, Some(42));

    // The outbound went to post_pull_request_review_comment, NOT
    // post_issue_comment.
    assert!(
        mock_client.outbox().is_empty(),
        "no issue-comment post for a PR review inbound"
    );
    let pr_outbox = mock_client.pr_review_outbox();
    assert_eq!(pr_outbox.len(), 1);
    let call = &pr_outbox[0];
    assert_eq!(call.owner, ORG_LOGIN);
    assert_eq!(call.repo, REPO_NAME);
    assert_eq!(call.pr, PR_NUMBER);
    assert_eq!(call.commit_sha, "deadbeef0123456789abcdef0123456789abcdef");
    assert_eq!(call.file_path, "src/lib.rs");
    assert_eq!(call.line, 42);
    assert_eq!(call.body, "review reply");

    serve.abort();
}

/// Operator decision 2026-11-18, "apply in each, rows decide"
/// (External-Conversation-Routing.md "Webhook receivers"): when a second
/// organization's install links the same forge installation, every install
/// receives its own share of the delivery, but the project binding is a row
/// of one organization, so only that organization's install dispatches the
/// conversation. Each share records its own delivery key, a redelivery
/// dispatches nothing more, and the copies queued while the installation is
/// paused follow the same rule when the sweeper re-dispatches them.
#[tokio::test(flavor = "multi_thread")]
async fn github_m1_shared_installation_dispatches_through_the_binding_owner() {
    const OTHER_ORG: &str = "another-organization";
    let _ = tracing_subscriber::fmt::try_init();

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: ":memory:".to_string(),
        github_webhook_secret: Some(SIGNING_SECRET.to_string()),
        ..ServerConfig::default()
    };
    let mut state =
        DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();

    // The binding's organization (the default tenant) and its install.
    seed_github_install_and_binding(
        state.channel_store.as_ref(),
        state.chat_org_installs.as_ref(),
        state.chat_project_bindings.as_ref(),
    )
    .await;
    // Another organization links the same forge installation.
    let channel = state
        .channel_store
        .create(
            &TenantContext::default(),
            &CreateChannelParams {
                channel_type: "github".to_string(),
                chat_id: None,
                token: Some("placeholder".to_string()),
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
        .expect("create the second channels row");
    let other = state
        .chat_org_installs
        .create(CreateOrgInstallParams {
            channel_id: channel.record.id.clone(),
            channel_type: "github".to_string(),
            platform_org_id: ORG_LOGIN.to_string(),
            platform_base_url: None,
            access_token_enc: b"placeholder".to_vec(),
            org_id: OTHER_ORG.to_string(),
            installed_by_ah_user_id: "other-installer".to_string(),
            install_metadata: Some(serde_json::json!({
                "installation_id": INSTALLATION_ID,
                "bot_handle": "agent-harbor[bot]",
            })),
            enterprise_id: None,
        })
        .await
        .expect("create the second organization's install");
    let linked = state
        .chat_org_installs
        .find_for_github_delivery(INSTALLATION_ID)
        .await
        .expect("resolve the installation");
    assert_eq!(linked.len(), 2, "both organizations link the installation");
    let owner = linked
        .iter()
        .find(|install| install.org_id == DEFAULT_TENANT_ID)
        .expect("the binding organization's install")
        .id;

    let mock_client = Arc::new(MockGitHubApiClient::new());
    let dispatcher = ScriptedGitHubDispatcher::new("scripted reply");
    state.github_dispatcher = Some(dispatcher.clone());
    state.github_api_per_row = Some(Arc::new(SingleGitHubClientResolver {
        client: mock_client.clone(),
    }));

    let server = Server::with_state(config, state.clone()).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let addr = bound.local_addr();
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });
    let url = format!("http://{addr}/api/v1/chat/github/webhook/{WEBHOOK_SECRET}");
    let client = reqwest::Client::new();
    let post = |delivery_id: &'static str| {
        let client = client.clone();
        let url = url.clone();
        async move {
            let body = serde_json::to_vec(&issue_comment_envelope()).expect("serialize");
            client
                .post(&url)
                .header(GITHUB_SIGNATURE_HEADER, sign_for_test(&body))
                .header(GITHUB_DELIVERY_HEADER, delivery_id)
                .header(GITHUB_EVENT_HEADER, "issue_comment")
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(body)
                .send()
                .await
                .expect("post webhook")
                .status()
                .as_u16()
        }
    };
    // The installs the dispatcher has been handed, as (install id, org).
    let dispatched = || {
        dispatcher
            .seen()
            .iter()
            .map(|(install, _)| (install.id, install.org_id.clone()))
            .collect::<Vec<_>>()
    };

    let delivery_id = "22222222-2222-4222-8222-222222222222";
    assert_eq!(post(delivery_id).await, 200);
    assert_eq!(
        dispatched(),
        vec![(owner, DEFAULT_TENANT_ID.to_string())],
        "dispatched once, through the binding organization's install"
    );
    for install_id in [owner, other.id] {
        let key = format!("{delivery_id}/install/{install_id}");
        assert!(
            state.chat_webhook_deliveries.exists(&key).await.expect("exists check"),
            "each install records its own delivery key: {key}"
        );
    }

    assert_eq!(post(delivery_id).await, 200, "a redelivery");
    assert_eq!(
        dispatched().len(),
        1,
        "a redelivery dispatches nothing more"
    );

    // While the installation is paused, each install's share queues a copy;
    // the sweeper re-dispatches only the binding organization's.
    let pause_state = state.github_pause_state.clone();
    pause_state.pause_until(INSTALLATION_ID, chrono::Utc::now().timestamp() + 3600);
    assert_eq!(post("33333333-3333-4333-8333-333333333333").await, 200);
    assert_eq!(
        pause_state.queue_len(INSTALLATION_ID),
        2,
        "one queued copy per install"
    );
    pause_state.expire_pause_now(INSTALLATION_ID);
    sweep_pause_state_once(&state).await;
    // The server's own sweeper may drain the queue first; wait for either to
    // finish, then leave time for a wrong second dispatch to show.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline
        && (pause_state.queue_len(INSTALLATION_ID) > 0 || dispatched().len() < 2)
    {
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(pause_state.queue_len(INSTALLATION_ID), 0, "queue drained");
    assert_eq!(
        dispatched(),
        vec![
            (owner, DEFAULT_TENANT_ID.to_string()),
            (owner, DEFAULT_TENANT_ID.to_string())
        ],
        "the sweeper re-dispatches only the binding organization's copy"
    );

    serve.abort();
}
