// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! GitHub-Channel M3 integration tests.
//!
//! Four verification entries from `milestones/GitHub-Channel.milestones.org`:
//!
//! - `github_secondary_rate_limit_pause_and_resume` — the adapter
//!   pauses dispatch for a single install on a 403 + X-RateLimit-Remaining:
//!   0 response; subsequent webhook deliveries are queued; the
//!   background sweeper resumes once the pause window expires.
//! - `github_concurrency_limiter_enforced` — the per-installation
//!   limiter caps `post_issue_comment` to N parallel calls.
//! - `github_enterprise_server_routing` — an install carrying a
//!   `platform_base_url` routes outbound calls to that base URL
//!   instead of `api.github.com`.
//! - `github_fetch_thread_long_pagination` — `fetch_thread` paginates
//!   GraphQL via `endCursor` until the truncation budget kicks in.

use ah_bot_manager::adapters::github::signature::{
    GITHUB_DELIVERY_HEADER, GITHUB_EVENT_HEADER, GITHUB_SIGNATURE_HEADER, compute_signature,
};
use ah_bot_manager::adapters::github::{GitHubThreadKind, RealGitHubApiClient};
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
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const SIGNING_SECRET: &str = "test-github-webhook-secret";
/// The last segment of the App's webhook URL, fixed at App registration. The
/// server does not read it: a delivery is verified with the App-level secret
/// and resolved by its `installation.id`.
const WEBHOOK_SECRET: &str = "wh-secret-github-m3";
const ORG_LOGIN: &str = "acme";
const REPO_NAME: &str = "demo";
const REPO_ID: &str = "12345";
const INSTALLATION_ID: u64 = 99;
const WORKSPACE_ID: &str = "W-test";
const HUMAN_LOGIN: &str = "alice";
const ISSUE_NUMBER: u32 = 7;

fn sign_for_test(body: &[u8]) -> String {
    compute_signature(SIGNING_SECRET.as_bytes(), body)
}

async fn seed_github_install_and_binding(
    channel_store: &dyn ChannelStore,
    install_store: &ChatOrgInstallStore,
    project_store: &ChatProjectBindingStore,
    platform_base_url: Option<String>,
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
            platform_base_url,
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

fn issue_comment_envelope(issue_number: u32, delivery_seed: u64) -> serde_json::Value {
    serde_json::json!({
        "action": "created",
        "repository": {
            "id": REPO_ID.parse::<u64>().unwrap(),
            "name": REPO_NAME,
            "owner": { "login": ORG_LOGIN },
            "full_name": format!("{ORG_LOGIN}/{REPO_NAME}"),
        },
        "issue": {
            "number": issue_number,
            "title": format!("scripted issue {issue_number}/{delivery_seed}"),
        },
        "comment": {
            "id": 555_000 + delivery_seed,
            "body": "@agent-harbor[bot] please review",
            "user": { "login": HUMAN_LOGIN },
            "created_at": "2026-06-04T00:00:00Z",
        },
        "installation": { "id": INSTALLATION_ID },
        "sender": { "login": HUMAN_LOGIN },
    })
}

// ---------------------------------------------------------------------------
// Test 1: secondary rate limit — pause and resume
// ---------------------------------------------------------------------------

/// `github_secondary_rate_limit_pause_and_resume` —
///
/// 1. POST one webhook delivery: dispatcher calls `post_issue_comment`,
///    which returns a synthetic 403 + records the install's pause-until.
/// 2. Webhook returns 200 (the delivery was queued for retry).
/// 3. POST a SECOND webhook delivery: the handler observes the install
///    is paused and queues this one too (no dispatcher invocation).
/// 4. End the pause window (driven, not slept on).
/// 5. Trigger the sweeper: both queued deliveries are drained and
///    re-dispatched, and the outbox grows to 2 calls.
#[tokio::test(flavor = "multi_thread")]
async fn github_secondary_rate_limit_pause_and_resume() {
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
        None,
    )
    .await;

    // Mock client wired with the shared pause-state.  The first
    // `post_issue_comment` returns a synthetic 403 and records a
    // pause-until ~1 second from now; subsequent calls succeed.
    let mock_client =
        Arc::new(MockGitHubApiClient::new().with_pause_state(state.github_pause_state.clone()));
    mock_client.fail_post_issue_comment_next_n(1);

    let dispatcher = ScriptedGitHubDispatcher::new("Acknowledged.");
    state.github_dispatcher = Some(dispatcher.clone());
    state.github_api_per_row = Some(Arc::new(SingleGitHubClientResolver {
        client: mock_client.clone(),
    }));
    let pause_state = state.github_pause_state.clone();

    let server = Server::with_state(config, state.clone()).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let addr = bound.local_addr();
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    let http = reqwest::Client::new();
    let url = format!("http://{addr}/api/v1/chat/github/webhook/{WEBHOOK_SECRET}");

    // --- First delivery: dispatcher trips the 403; install paused;
    //     delivery queued; webhook returns 200. ---
    let body1 = serde_json::to_vec(&issue_comment_envelope(ISSUE_NUMBER, 1)).expect("serialize");
    let sig1 = sign_for_test(&body1);
    let resp1 = http
        .post(&url)
        .header(GITHUB_SIGNATURE_HEADER, &sig1)
        .header(
            GITHUB_DELIVERY_HEADER,
            "30000000-0000-4000-8000-000000000001",
        )
        .header(GITHUB_EVENT_HEADER, "issue_comment")
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body1)
        .send()
        .await
        .expect("post 1");
    assert_eq!(
        resp1.status().as_u16(),
        200,
        "first delivery 200s even though dispatch hit secondary rate limit"
    );

    // Poll for the pause record + queue depth.
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    let mut paused = false;
    while std::time::Instant::now() < deadline {
        if pause_state.paused_until(INSTALLATION_ID).is_some() {
            paused = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(paused, "install paused after 403");
    assert_eq!(
        pause_state.queue_len(INSTALLATION_ID),
        1,
        "first delivery queued for retry"
    );

    // --- Second delivery: handler observes the pause; queues; 200. ---
    let body2 = serde_json::to_vec(&issue_comment_envelope(ISSUE_NUMBER, 2)).expect("serialize");
    let sig2 = sign_for_test(&body2);
    let resp2 = http
        .post(&url)
        .header(GITHUB_SIGNATURE_HEADER, &sig2)
        .header(
            GITHUB_DELIVERY_HEADER,
            "30000000-0000-4000-8000-000000000002",
        )
        .header(GITHUB_EVENT_HEADER, "issue_comment")
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body2)
        .send()
        .await
        .expect("post 2");
    assert_eq!(
        resp2.status().as_u16(),
        200,
        "second delivery 200s and is queued"
    );
    assert_eq!(
        pause_state.queue_len(INSTALLATION_ID),
        2,
        "second delivery joins the queue"
    );

    // No outbox entries yet (the mock returned 403 for the first call
    // and the second call was queued without ever invoking the
    // dispatcher).
    assert!(
        mock_client.outbox().is_empty(),
        "no successful post_issue_comment before pause expires"
    );

    // --- End the pause window. ---
    // Expiry is driven, not waited for. The recorded deadline is whole-second
    // Unix time, so a fixed sleep is either shorter than the window (the
    // sweeper then finds nothing to do) or longer than it needs to be, and in
    // between the background sweeper can drain the queue this test is about to
    // inspect. `expire_pause_now` moves the deadline into the past and leaves
    // the queue alone; the sweeper below still reaches it through its own
    // expiry check.
    pause_state.expire_pause_now(INSTALLATION_ID);

    // Drive one sweeper tick deterministically.  The production
    // sweeper also runs in the background, but we trigger it here so
    // the test doesn't have to race the 5-second interval.
    sweep_pause_state_once(&state).await;

    // Both queued deliveries should now have re-dispatched.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        if mock_client.outbox().len() >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    let outbox = mock_client.outbox();
    assert_eq!(
        outbox.len(),
        2,
        "both queued deliveries re-dispatched; outbox has 2 calls (got {})",
        outbox.len()
    );
    assert_eq!(
        pause_state.queue_len(INSTALLATION_ID),
        0,
        "pause queue drained"
    );
    assert!(
        pause_state.paused_until(INSTALLATION_ID).is_none(),
        "pause record cleared"
    );

    serve.abort();
}

// ---------------------------------------------------------------------------
// Test 2: concurrency limiter enforced
// ---------------------------------------------------------------------------

/// `github_concurrency_limiter_enforced` —
///
/// 1. Configure `github_per_install_concurrency = 5` via ServerConfig.
/// 2. POST 20 webhook deliveries (each with a unique delivery_id and
///    issue number) in rapid succession.
/// 3. The mock client inserts a ~150ms sleep inside `post_issue_comment`
///    so the test can observe the in-flight counter at full saturation.
/// 4. Assert the max-observed concurrency is <= 5.
/// 5. Assert all 20 deliveries eventually landed in the outbox.
#[tokio::test(flavor = "multi_thread")]
async fn github_concurrency_limiter_enforced() {
    let _ = tracing_subscriber::fmt::try_init();

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: ":memory:".to_string(),
        // The App-level webhook secret every delivery is signed with.
        github_webhook_secret: Some(SIGNING_SECRET.to_string()),
        github_per_install_concurrency: 5,
        ..ServerConfig::default()
    };
    let mut state =
        DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();

    seed_github_install_and_binding(
        state.channel_store.as_ref(),
        state.chat_org_installs.as_ref(),
        state.chat_project_bindings.as_ref(),
        None,
    )
    .await;

    // Mock client wired with the shared limiter registry + a 150 ms
    // sleep inside `post_issue_comment` so concurrent callers all
    // hold their permit through the sleep window.
    let mock_client = Arc::new(
        MockGitHubApiClient::new().with_limiter_registry(state.github_limiter_registry.clone()),
    );
    mock_client.set_post_issue_comment_delay(Some(Duration::from_millis(150)));

    let dispatcher = ScriptedGitHubDispatcher::new("Acknowledged.");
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

    let http = reqwest::Client::new();
    let url = format!("http://{addr}/api/v1/chat/github/webhook/{WEBHOOK_SECRET}");

    // Fire 20 webhook deliveries.  We can't truly fire them all at
    // the same instant (the request itself has latency), but spawning
    // each as a tokio task gives all of them a chance to land in the
    // dispatcher's queue concurrently.
    let mut joined: Vec<tokio::task::JoinHandle<()>> = Vec::with_capacity(20);
    for i in 0..20u64 {
        let url_clone = url.clone();
        let http_clone = http.clone();
        let envelope = issue_comment_envelope(ISSUE_NUMBER + i as u32, i);
        let body = serde_json::to_vec(&envelope).expect("serialize");
        let sig = sign_for_test(&body);
        let delivery_id = format!("40000000-0000-4000-8000-{:012}", i);
        joined.push(tokio::spawn(async move {
            let resp = http_clone
                .post(&url_clone)
                .header(GITHUB_SIGNATURE_HEADER, &sig)
                .header(GITHUB_DELIVERY_HEADER, &delivery_id)
                .header(GITHUB_EVENT_HEADER, "issue_comment")
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(body)
                .send()
                .await
                .expect("post");
            assert_eq!(resp.status().as_u16(), 200);
        }));
    }
    for h in joined {
        let _ = h.await;
    }

    // Poll for all 20 to land.
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    while std::time::Instant::now() < deadline {
        if mock_client.outbox().len() >= 20 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(
        mock_client.outbox().len(),
        20,
        "all 20 deliveries reached the outbox"
    );

    let max_in_flight = mock_client.max_in_flight_issue_post();
    assert!(
        max_in_flight <= 5,
        "concurrency limiter capped in-flight to 5 (saw {})",
        max_in_flight
    );

    serve.abort();
}

// ---------------------------------------------------------------------------
// Test 3: GHES routing
// ---------------------------------------------------------------------------

/// `github_enterprise_server_routing` — two installs:
/// - install A's `platform_base_url` is `None` (so it would hit
///   `api.github.com` if it were dispatched);
/// - install B's `platform_base_url` is the wiremock GHES URI.
///
/// We send a webhook to install B and assert the outbound
/// `post_issue_comment` lands on the GHES mock (not on the github.com
/// mock).  Both mocks count requests so a mistake would be visible.
#[tokio::test(flavor = "multi_thread")]
async fn github_enterprise_server_routing() {
    let _ = tracing_subscriber::fmt::try_init();

    // Spin up two wiremock servers: one represents github.com, the
    // other represents a GHES instance.
    let github_com_mock = MockServer::start().await;
    let ghes_mock = MockServer::start().await;

    // Stub /repos/.../issues/{n}/comments on BOTH mocks.  The GHES one
    // is what the install B should hit; the github.com one is a
    // canary — if our routing is wrong it will register a hit.
    Mock::given(method("POST"))
        .and(path(format!(
            "/repos/{ORG_LOGIN}/{REPO_NAME}/issues/{ISSUE_NUMBER}/comments"
        )))
        .respond_with(
            ResponseTemplate::new(201).set_body_json(serde_json::json!({ "id": 901_001 })),
        )
        .mount(&github_com_mock)
        .await;

    // GHES exposes its REST API under `/api/v3/...`.
    Mock::given(method("POST"))
        .and(path(format!(
            "/api/v3/repos/{ORG_LOGIN}/{REPO_NAME}/issues/{ISSUE_NUMBER}/comments"
        )))
        .respond_with(
            ResponseTemplate::new(201).set_body_json(serde_json::json!({ "id": 901_002 })),
        )
        .mount(&ghes_mock)
        .await;

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: ":memory:".to_string(),
        // The App-level webhook secret every delivery is signed with.
        github_webhook_secret: Some(SIGNING_SECRET.to_string()),
        ..ServerConfig::default()
    };
    let mut state =
        DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();

    // Install B with platform_base_url = <ghes_uri>/api/v3.
    let ghes_base_url = format!("{}/api/v3", ghes_mock.uri());
    seed_github_install_and_binding(
        state.channel_store.as_ref(),
        state.chat_org_installs.as_ref(),
        state.chat_project_bindings.as_ref(),
        Some(ghes_base_url.clone()),
    )
    .await;

    // Wire a Real GitHub API client whose default base URL is the
    // github.com mock.  The install's `platform_base_url` MUST take
    // precedence.
    let real_client = Arc::new(
        RealGitHubApiClient::new()
            .with_base_url(github_com_mock.uri())
            .with_user_agent("agent-harbor-m3-test/1"),
    );

    let dispatcher = ScriptedGitHubDispatcher::new("Acknowledged.");
    state.github_dispatcher = Some(dispatcher.clone());
    state.github_api_per_row = Some(Arc::new(SingleGitHubClientResolver {
        client: real_client.clone(),
    }));

    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let addr = bound.local_addr();
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    // POST the webhook.
    let body = serde_json::to_vec(&issue_comment_envelope(ISSUE_NUMBER, 1)).expect("serialize");
    let sig = sign_for_test(&body);
    let http = reqwest::Client::new();
    let url = format!("http://{addr}/api/v1/chat/github/webhook/{WEBHOOK_SECRET}");
    let resp = http
        .post(&url)
        .header(GITHUB_SIGNATURE_HEADER, &sig)
        .header(
            GITHUB_DELIVERY_HEADER,
            "50000000-0000-4000-8000-000000000001",
        )
        .header(GITHUB_EVENT_HEADER, "issue_comment")
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body)
        .send()
        .await
        .expect("post");
    assert_eq!(resp.status().as_u16(), 200);

    // Poll for the GHES mock to record the call.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let mut ghes_hits = 0u64;
    while std::time::Instant::now() < deadline {
        ghes_hits = ghes_mock.received_requests().await.unwrap_or_default().len() as u64;
        if ghes_hits >= 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert!(
        ghes_hits >= 1,
        "GHES wiremock observed the outbound post_issue_comment (got {} hits)",
        ghes_hits
    );

    // The github.com mock MUST NOT have been touched.
    let github_com_hits = github_com_mock.received_requests().await.unwrap_or_default().len();
    assert_eq!(
        github_com_hits, 0,
        "github.com wiremock untouched (got {} hits)",
        github_com_hits
    );

    serve.abort();
}

// ---------------------------------------------------------------------------
// Test 4: long-thread pagination
// ---------------------------------------------------------------------------

/// `github_fetch_thread_long_pagination` — the GraphQL mock serves
/// three pages of 100 comments each.  `fetch_thread_paginated`
/// follows the cursors, accumulates all 300 comments, and the
/// truncation policy keeps body + last `budget` comments.
#[tokio::test(flavor = "multi_thread")]
async fn github_fetch_thread_long_pagination() {
    let _ = tracing_subscriber::fmt::try_init();

    let graphql_mock = MockServer::start().await;
    let total_pages = 3usize;
    let comments_per_page = 100usize;

    // Build 3 stubs, each keyed on whether the request body contains
    // the cursor for the previous page.  wiremock's matchers don't
    // expose body-substring trivially, so we use a request counter
    // pattern: rotate through responses by serving them in order.
    // wiremock-rs's `respond_with` is stateless per-mock; we register
    // three separate Mocks with `expect(1)` that respond in turn —
    // but `MockBuilder::respond_with_streaming` is needed for that.
    // Simpler approach: use a single stub whose response is dynamic
    // via wiremock's `ResponderExt`.  But wiremock 0.6 supports
    // `respond_with` only with a `Respond` trait impl.  Let's go that
    // route.
    use std::sync::atomic::{AtomicUsize, Ordering};
    use wiremock::{Request, Respond};

    struct PaginatedResponder {
        counter: AtomicUsize,
        pages: Vec<serde_json::Value>,
    }
    impl Respond for PaginatedResponder {
        fn respond(&self, _req: &Request) -> ResponseTemplate {
            let idx = self.counter.fetch_add(1, Ordering::SeqCst);
            let page = self.pages.get(idx).cloned().unwrap_or_else(|| {
                serde_json::json!({
                    "data": {
                        "repository": {
                            "issueOrPullRequest": {
                                "title": "exhausted",
                                "body": "",
                                "state": "open",
                                "url": "",
                                "createdAt": "2026-06-04T00:00:00Z",
                                "author": { "login": "x" },
                                "comments": {
                                    "nodes": [],
                                    "pageInfo": { "hasNextPage": false, "endCursor": null }
                                }
                            }
                        }
                    }
                })
            });
            ResponseTemplate::new(200).set_body_json(page)
        }
    }

    // Build the three pages.  Each page returns `comments_per_page`
    // comments with monotonic `databaseId` values 1..=300.
    let mut pages = Vec::with_capacity(total_pages);
    for page_idx in 0..total_pages {
        let base = page_idx * comments_per_page;
        let nodes: Vec<serde_json::Value> = (0..comments_per_page)
            .map(|i| {
                let id = base + i + 1;
                serde_json::json!({
                    "body": format!("comment {id}"),
                    "author": { "login": HUMAN_LOGIN },
                    "createdAt": format!("2026-06-04T00:{:02}:00Z", id % 60),
                    "databaseId": id,
                })
            })
            .collect();
        let has_next = page_idx + 1 < total_pages;
        let end_cursor = if has_next {
            serde_json::Value::String(format!("cursor-page-{}", page_idx + 1))
        } else {
            serde_json::Value::Null
        };
        pages.push(serde_json::json!({
            "data": {
                "repository": {
                    "issueOrPullRequest": {
                        "title": "test thread",
                        "body": "issue body",
                        "state": "open",
                        "url": format!("https://github.com/{ORG_LOGIN}/{REPO_NAME}/issues/{ISSUE_NUMBER}"),
                        "createdAt": "2026-06-04T00:00:00Z",
                        "author": { "login": HUMAN_LOGIN },
                        "comments": {
                            "nodes": nodes,
                            "pageInfo": {
                                "hasNextPage": has_next,
                                "endCursor": end_cursor,
                            }
                        }
                    }
                }
            }
        }));
    }

    Mock::given(method("POST"))
        .and(path("/graphql"))
        .respond_with(PaginatedResponder {
            counter: AtomicUsize::new(0),
            pages: pages.clone(),
        })
        .mount(&graphql_mock)
        .await;

    let client = RealGitHubApiClient::new()
        .with_base_url(graphql_mock.uri())
        .with_user_agent("agent-harbor-m3-test/1");

    // Build a synthetic install: the `access_token` short-circuits the
    // App-JWT mint path entirely (the mock has no /access_tokens
    // endpoint).
    let mut extra = HashMap::new();
    extra.insert(
        "access_token".to_string(),
        serde_json::Value::String("ghs_test_token".to_string()),
    );
    extra.insert(
        "installation_id".to_string(),
        serde_json::Value::Number(INSTALLATION_ID.into()),
    );
    let install = ah_bot_manager::OrgInstall {
        id: "1".to_string(),
        channel_type: "github".to_string(),
        bot_handle: "agent-harbor[bot]".to_string(),
        org_id: DEFAULT_TENANT_ID.to_string(),
        extra,
    };

    let budget = 50usize;
    let thread = client
        .fetch_thread_paginated_with_budget(
            &install,
            ORG_LOGIN,
            REPO_NAME,
            ISSUE_NUMBER,
            GitHubThreadKind::Issue,
            None,
            budget,
        )
        .await
        .expect("fetch_thread_paginated");

    // The truncation policy keeps the latest `budget` comments out of
    // the 300 returned.
    assert_eq!(
        thread.comments.len(),
        budget,
        "truncation kept exactly {budget} comments (got {})",
        thread.comments.len()
    );
    assert_eq!(thread.body, "issue body");

    // The latest kept comment should be #300 (`databaseId` 300).
    let last = thread.comments.last().expect("non-empty");
    assert_eq!(last.platform_message_id, "300");

    // The earliest kept comment is #(300 - budget + 1) = 251.
    let first = thread.comments.first().expect("non-empty");
    assert_eq!(first.platform_message_id, "251");

    // wiremock observed exactly 3 GraphQL calls (the pagination loop).
    let hits = graphql_mock.received_requests().await.unwrap_or_default();
    assert_eq!(
        hits.len(),
        3,
        "fetch_thread_paginated made exactly 3 GraphQL calls (got {})",
        hits.len()
    );
}
