// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! GitHub-Channel M2 integration tests.
//!
//! Six verification entries from `milestones/GitHub-Channel.milestones.org`:
//!
//! - `github_app_install_callback` — install flow records the
//!   `chat_org_installs` row + cached repo allowlist.
//! - `github_sign_in_with_github_oidc` — Sign-in-with-GitHub OAuth
//!   inserts a `chat_user_bindings` row.
//! - `github_project_flow_a_token_bind` — `/connect <token>` in an
//!   issue comment writes a project binding.
//! - `github_project_flow_b_workspace_picker` — bare `/connect` opens
//!   a workspace picker; numeric reply binds the repo.
//! - `github_repository_renamed` — repo-rename webhook updates the
//!   binding's display path.
//! - `github_installation_repositories_removed` — install-repos-removed
//!   webhook revokes the binding.

use ah_bot_manager::adapters::github::signature::{
    GITHUB_DELIVERY_HEADER, GITHUB_EVENT_HEADER, GITHUB_SIGNATURE_HEADER, compute_signature,
};
use ah_bot_manager::{
    ChannelStore, ChatOrgInstallStore, ChatProjectBindingStore, CreateChannelParams,
    CreateOrgInstallParams, CreateProjectBindingParams, GitHubApiClient,
    GitHubInstallationMetadata, GitHubInstallationRepo, MockGitHubApiClient,
};
use ah_local_db::{DEFAULT_TENANT_ID, TenantContext};
use ah_rest_server::Server;
use ah_rest_server::channel_inbound::{WorkspaceChoice, WorkspaceListLookup};
use ah_rest_server::config::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::github_inbound::{ScriptedGitHubDispatcher, SingleGitHubClientResolver};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const SIGNING_SECRET: &str = "test-github-webhook-secret";
/// The last segment of the App's webhook URL, fixed at App registration. The
/// server does not read it: a delivery is verified with the App-level secret
/// and resolved by its `installation.id`.
const WEBHOOK_SECRET: &str = "wh-secret-github-m2";
const ORG_LOGIN: &str = "acme";
const REPO_NAME: &str = "demo";
const REPO_ID: &str = "12345";
const INSTALLATION_ID: u64 = 99;
const WORKSPACE_ID: &str = "W-test";
const HUMAN_LOGIN: &str = "alice";
const ISSUE_NUMBER: u32 = 7;
const TRIGGERING_COMMENT_ID: u64 = 555_001;

const GH_OAUTH_CLIENT_ID: &str = "test-gh-client-id";
const GH_OAUTH_CLIENT_SECRET: &str = "test-gh-client-secret";
const GH_APP_SLUG: &str = "agent-harbor-test";

fn make_config_with_mocks(github_oauth_base: &str, github_api_base: &str) -> ServerConfig {
    ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: ":memory:".to_string(),
        github_app_slug: Some(GH_APP_SLUG.to_string()),
        github_oauth_client_id: Some(GH_OAUTH_CLIENT_ID.to_string()),
        github_oauth_client_secret: Some(GH_OAUTH_CLIENT_SECRET.to_string()),
        github_oauth_base_url: github_oauth_base.to_string(),
        github_api_base_url: github_api_base.to_string(),
        github_webhook_secret: Some(SIGNING_SECRET.to_string()),
        github_oauth_redirect_uri: "https://example.test/api/v1/chat/github/user-oauth-callback"
            .to_string(),
        ..ServerConfig::default()
    }
}

fn sign_for_test(body: &[u8]) -> String {
    compute_signature(SIGNING_SECRET.as_bytes(), body)
}

/// Seed a `channels` + matching `chat_org_installs` row.  Used by the
/// non-OAuth tests (the OAuth install test creates its own row).
async fn seed_github_install(
    channel_store: &dyn ChannelStore,
    install_store: &ChatOrgInstallStore,
) -> String {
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
                "repos": [
                    { "id": REPO_ID.parse::<u64>().unwrap(), "name": REPO_NAME, "full_name": format!("{ORG_LOGIN}/{REPO_NAME}") }
                ],
            })),
            enterprise_id: None,
        })
        .await
        .expect("create chat_org_installs row");
    channel.record.id
}

async fn seed_project_binding(project_store: &ChatProjectBindingStore) {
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

fn issue_comment_envelope(body: &str, commenter: &str) -> serde_json::Value {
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
            "body": body,
            "user": { "login": commenter },
            "created_at": "2026-06-04T00:00:00Z",
        },
        "installation": { "id": INSTALLATION_ID },
        "sender": { "login": commenter },
    })
}

// ---------------------------------------------------------------------------
// Test 1: GitHub App install callback
// ---------------------------------------------------------------------------

/// `github_app_install_callback` — wiremock stubs
/// `/app/installations/{id}` + `/installation/repositories`.  The
/// install callback inserts a `chat_org_installs` row carrying the
/// installation metadata + accessible repo list.
#[tokio::test(flavor = "multi_thread")]
async fn github_app_install_callback() {
    let _ = tracing_subscriber::fmt::try_init();

    // We use the MockGitHubApiClient (injected via state.github_api_client)
    // for the install callback rather than wiremock — the mock is the
    // canonical seam M1 documented for this surface, and gives us the
    // same scripted control wiremock would.
    let config = make_config_with_mocks("https://github.example.test", "https://api.github.test");
    let mut state =
        DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();

    let mock_client = Arc::new(MockGitHubApiClient::new());
    // Seed the installation metadata.
    mock_client.set_installation(GitHubInstallationMetadata {
        installation_id: INSTALLATION_ID,
        account_login: ORG_LOGIN.to_string(),
        account_id: 1001,
        account_type: "Organization".to_string(),
        repository_selection: "selected".to_string(),
    });
    // Seed the repo list keyed on the mock installation token
    // (`ghs_mock_<installation_id>`).
    mock_client.set_installation_repositories(
        format!("ghs_mock_{INSTALLATION_ID}"),
        vec![
            GitHubInstallationRepo {
                id: REPO_ID.parse::<u64>().unwrap(),
                name: REPO_NAME.to_string(),
                full_name: format!("{ORG_LOGIN}/{REPO_NAME}"),
            },
            GitHubInstallationRepo {
                id: 67890,
                name: "infra".to_string(),
                full_name: format!("{ORG_LOGIN}/infra"),
            },
        ],
    );
    state.github_api_client = Some(mock_client.clone() as Arc<dyn GitHubApiClient>);

    let installs = state.chat_org_installs.clone();

    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let addr = bound.local_addr();
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    let http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();

    // (1) GET /install — extract the state parameter.
    let resp = http
        .get(format!(
            "http://{addr}/api/v1/chat/github/install?org_id={DEFAULT_TENANT_ID}"
        ))
        .send()
        .await
        .expect("GET install");
    assert!(
        matches!(resp.status().as_u16(), 303 | 302 | 307),
        "install returns a redirect; got {}",
        resp.status()
    );
    let location = resp
        .headers()
        .get(reqwest::header::LOCATION)
        .expect("Location")
        .to_str()
        .unwrap()
        .to_string();
    assert!(
        location.contains(&format!("/apps/{GH_APP_SLUG}/installations/new")),
        "Location must point at the App install page; got {location}"
    );
    let state_param = location
        .split("state=")
        .nth(1)
        .and_then(|tail| tail.split('&').next())
        .expect("state in redirect URL");
    let state_decoded = urlencoding::decode(state_param).expect("decode state").into_owned();

    // (2) GET /install-callback with the captured state.
    let resp = http
        .get(format!(
            "http://{addr}/api/v1/chat/github/install-callback?installation_id={INSTALLATION_ID}&setup_action=install&state={}",
            urlencoding::encode(&state_decoded),
        ))
        .send()
        .await
        .expect("GET install-callback");
    assert_eq!(
        resp.status().as_u16(),
        200,
        "install-callback returns 200 on success; got {}",
        resp.status()
    );

    // (3) Verify the chat_org_installs row.
    let rows = installs
        .list_active_for_tenant("github", DEFAULT_TENANT_ID)
        .await
        .expect("list installs");
    assert_eq!(rows.len(), 1, "exactly one install row inserted");
    let row = &rows[0];
    assert_eq!(row.channel_type, "github");
    assert_eq!(row.platform_org_id, ORG_LOGIN);
    let metadata = row.metadata_json();
    assert_eq!(
        metadata.get("installation_id").and_then(|v| v.as_u64()),
        Some(INSTALLATION_ID),
        "metadata carries installation_id"
    );
    assert_eq!(
        metadata.get("account_type").and_then(|v| v.as_str()),
        Some("Organization"),
        "metadata carries account_type"
    );
    assert_eq!(
        (
            metadata.get("webhook_secret"),
            metadata.get("signing_secret")
        ),
        (None, None),
        "no per-install routing or signing secret is minted for a GitHub install \
         (the App-level secret verifies every delivery)"
    );
    let repos = metadata.get("repos").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    assert_eq!(repos.len(), 2, "install metadata caches the repo list");
    let repo_ids: Vec<u64> = repos
        .iter()
        .map(|r| r.get("id").and_then(|v| v.as_u64()).unwrap_or(0))
        .collect();
    assert!(repo_ids.contains(&12345));
    assert!(repo_ids.contains(&67890));

    serve.abort();
}

// ---------------------------------------------------------------------------
// Test 2: Sign-in-with-GitHub OAuth
// ---------------------------------------------------------------------------

/// `github_sign_in_with_github_oidc` — wiremock stubs
/// `/login/oauth/access_token` and `/user`.  The user-bind flow
/// inserts a `chat_user_bindings` row keyed on the numeric GitHub
/// user id.
#[tokio::test(flavor = "multi_thread")]
async fn github_sign_in_with_github_oidc() {
    let _ = tracing_subscriber::fmt::try_init();

    let oauth_mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/login/oauth/access_token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "access_token": "gho_test_user_token",
            "token_type": "bearer",
            "scope": "read:user,user:email",
        })))
        .mount(&oauth_mock)
        .await;

    let api_mock = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/user"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": 7777,
            "login": "alice",
            "email": "a@x.com",
        })))
        .mount(&api_mock)
        .await;

    let config = make_config_with_mocks(&oauth_mock.uri(), &api_mock.uri());
    let state = DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();
    let chat_bindings = state.chat_bindings.clone();

    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let addr = bound.local_addr();
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    let http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();

    // (1) POST /chat/start-tokens with network=github.
    let resp = http
        .post(format!("http://{addr}/api/v1/chat/start-tokens"))
        .json(&serde_json::json!({"network": "github"}))
        .send()
        .await
        .expect("POST start-tokens");
    assert_eq!(
        resp.status().as_u16(),
        200,
        "POST /chat/start-tokens(github) returns 200; got {}",
        resp.status()
    );
    let body: serde_json::Value = resp.json().await.expect("json");
    let authorize_url = body
        .get("authorize_url")
        .and_then(|v| v.as_str())
        .expect("response carries authorize_url")
        .to_string();
    let callback_state = body
        .get("callback_state")
        .and_then(|v| v.as_str())
        .expect("response carries callback_state")
        .to_string();
    assert!(
        authorize_url.contains("login/oauth/authorize"),
        "authorize_url points at GitHub OAuth; got {authorize_url}"
    );
    assert!(authorize_url.contains(&format!("client_id={GH_OAUTH_CLIENT_ID}")));

    // (2) GET /user-oauth-callback with the captured state.
    let resp = http
        .get(format!(
            "http://{addr}/api/v1/chat/github/user-oauth-callback?code=tc&state={}",
            urlencoding::encode(&callback_state),
        ))
        .send()
        .await
        .expect("GET user-oauth-callback");
    assert_eq!(
        resp.status().as_u16(),
        200,
        "user-oauth-callback returns 200 on success; got {}",
        resp.status()
    );

    // (3) Verify the binding row.
    let bindings = chat_bindings
        .list_for_user(DEFAULT_TENANT_ID, Some("github"), None)
        .await
        .expect("list bindings");
    assert_eq!(bindings.len(), 1, "exactly one binding inserted");
    let b = &bindings[0];
    assert_eq!(b.channel_type, "github");
    assert_eq!(b.platform_user_id, "7777");
    assert_eq!(
        b.platform_chat_id, "alice",
        "platform_chat_id is the GitHub login (no DM channel concept)"
    );
    assert_eq!(b.ah_user_id, DEFAULT_TENANT_ID);

    serve.abort();
}

// ---------------------------------------------------------------------------
// Test 3: Project Flow A (token-bind)
// ---------------------------------------------------------------------------

/// `github_project_flow_a_token_bind` — `/connect <token>` in an issue
/// comment writes a `chat_project_bindings` row; a subsequent comment
/// routes through the dispatcher's outbound path.
#[tokio::test(flavor = "multi_thread")]
async fn github_project_flow_a_token_bind() {
    let _ = tracing_subscriber::fmt::try_init();

    let config = make_config_with_mocks("https://github.example.test", "https://api.github.test");
    let mut state =
        DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();

    // Seed install + user binding (the binding isn't strictly required
    // for Flow A — the token carries ah_user_id/org_id — but seeding
    // mirrors the production state).
    seed_github_install(
        state.channel_store.as_ref(),
        state.chat_org_installs.as_ref(),
    )
    .await;
    state
        .chat_bindings
        .upsert(
            "github",
            "7777",
            HUMAN_LOGIN,
            DEFAULT_TENANT_ID,
            DEFAULT_TENANT_ID,
        )
        .await
        .expect("user binding");

    // Inject a scripted dispatcher + mock client so we can observe the
    // subsequent post-binding routing.
    let mock_client = Arc::new(MockGitHubApiClient::new());
    let dispatcher = ScriptedGitHubDispatcher::new("agent reply");
    state.github_dispatcher = Some(dispatcher.clone());
    state.github_api_per_row = Some(Arc::new(SingleGitHubClientResolver {
        client: mock_client.clone(),
    }));
    let project_store = state.chat_project_bindings.clone();

    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let addr = bound.local_addr();
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    let http = reqwest::Client::new();

    // (1) Mint a project-bind token.
    let resp = http
        .post(format!("http://{addr}/api/v1/chat/project-tokens"))
        .json(&serde_json::json!({
            "network": "github",
            "workspace_id": WORKSPACE_ID,
            "platform_project_id": REPO_ID,
        }))
        .send()
        .await
        .expect("POST project-tokens");
    assert_eq!(
        resp.status().as_u16(),
        200,
        "POST /chat/project-tokens returns 200; got {}",
        resp.status()
    );
    let body: serde_json::Value = resp.json().await.expect("json");
    let token = body
        .get("token")
        .and_then(|v| v.as_str())
        .expect("token in response")
        .to_string();
    let instructions =
        body.get("instructions").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    assert!(
        !instructions.is_empty(),
        "instructions are populated for github network"
    );

    // (2) POST an issue_comment with /connect <token> to the webhook.
    let connect_envelope = issue_comment_envelope(&format!("/connect {token}"), HUMAN_LOGIN);
    let body_bytes = serde_json::to_vec(&connect_envelope).expect("serialize");
    let sig = sign_for_test(&body_bytes);
    let delivery_id = "30000000-0000-4000-8000-000000000001";

    let url = format!("http://{addr}/api/v1/chat/github/webhook/{WEBHOOK_SECRET}");
    let resp = http
        .post(&url)
        .header(GITHUB_SIGNATURE_HEADER, &sig)
        .header(GITHUB_DELIVERY_HEADER, delivery_id)
        .header(GITHUB_EVENT_HEADER, "issue_comment")
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body_bytes)
        .send()
        .await
        .expect("post webhook");
    assert_eq!(resp.status().as_u16(), 200, "/connect webhook returns 200");

    // Poll for the binding to appear.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let mut binding = None;
    while std::time::Instant::now() < deadline {
        if let Some(b) = project_store.get_active("github", REPO_ID).await.expect("query") {
            binding = Some(b);
            break;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    let binding = binding.expect("project binding inserted");
    assert_eq!(binding.workspace_id, WORKSPACE_ID);
    assert_eq!(binding.org_id, DEFAULT_TENANT_ID);
    assert_eq!(binding.platform_project_id, REPO_ID);

    // (3) A subsequent inbound from any user routes through the
    // dispatcher (now that the binding is in place).
    let follow_envelope = issue_comment_envelope("@agent-harbor[bot] follow-up", "bob");
    let body_bytes = serde_json::to_vec(&follow_envelope).expect("serialize");
    let sig = sign_for_test(&body_bytes);
    let delivery_id = "30000000-0000-4000-8000-000000000002";

    let resp = http
        .post(&url)
        .header(GITHUB_SIGNATURE_HEADER, &sig)
        .header(GITHUB_DELIVERY_HEADER, delivery_id)
        .header(GITHUB_EVENT_HEADER, "issue_comment")
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body_bytes)
        .send()
        .await
        .expect("post follow-up webhook");
    assert_eq!(resp.status().as_u16(), 200);

    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        if !dispatcher.seen().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    assert!(
        !dispatcher.seen().is_empty(),
        "dispatcher invoked for the follow-up comment"
    );
    let outbox = mock_client.outbox();
    assert!(
        !outbox.is_empty(),
        "mock client received the agent's outbound comment"
    );

    serve.abort();
}

// ---------------------------------------------------------------------------
// Test 4: Project Flow B (workspace picker)
// ---------------------------------------------------------------------------

struct FixedWorkspaceList {
    choices: Vec<WorkspaceChoice>,
}

impl WorkspaceListLookup for FixedWorkspaceList {
    fn list_workspaces<'a>(
        &'a self,
        _ah_user_id: &'a str,
        _channel_type: &'a str,
        _platform_user_id: &'a str,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<Output = Result<Vec<WorkspaceChoice>, anyhow::Error>>
                + Send
                + 'a,
        >,
    > {
        let choices = self.choices.clone();
        Box::pin(async move { Ok(choices) })
    }
}

/// `github_project_flow_b_workspace_picker` — bare `/connect` opens a
/// workspace picker; a follow-up numeric reply binds the repo.
#[tokio::test(flavor = "multi_thread")]
async fn github_project_flow_b_workspace_picker() {
    let _ = tracing_subscriber::fmt::try_init();

    let config = make_config_with_mocks("https://github.example.test", "https://api.github.test");
    let mut state =
        DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();

    seed_github_install(
        state.channel_store.as_ref(),
        state.chat_org_installs.as_ref(),
    )
    .await;
    // Seed the commenter's binding so the Flow B path identifies them.
    state
        .chat_bindings
        .upsert(
            "github",
            HUMAN_LOGIN, // M2 binds by login as platform_user_id when
            HUMAN_LOGIN, // the OAuth callback runs with login (we also
            DEFAULT_TENANT_ID,
            DEFAULT_TENANT_ID,
        )
        .await
        .expect("user binding");

    let choices = vec![
        WorkspaceChoice {
            org_id: DEFAULT_TENANT_ID.to_string(),
            workspace_id: "ws-1".to_string(),
            display_name: "acme/web".to_string(),
        },
        WorkspaceChoice {
            org_id: DEFAULT_TENANT_ID.to_string(),
            workspace_id: "ws-2".to_string(),
            display_name: "acme/infra".to_string(),
        },
    ];
    state.chat_workspace_list = Some(Arc::new(FixedWorkspaceList {
        choices: choices.clone(),
    }) as Arc<dyn WorkspaceListLookup>);

    let mock_client = Arc::new(MockGitHubApiClient::new());
    state.github_api_per_row = Some(Arc::new(SingleGitHubClientResolver {
        client: mock_client.clone(),
    }));
    let project_store = state.chat_project_bindings.clone();

    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let addr = bound.local_addr();
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    let http = reqwest::Client::new();
    let url = format!("http://{addr}/api/v1/chat/github/webhook/{WEBHOOK_SECRET}");

    // (1) Post a bare `@bot /connect` comment.
    let envelope = issue_comment_envelope("@agent-harbor[bot] /connect", HUMAN_LOGIN);
    let body_bytes = serde_json::to_vec(&envelope).expect("serialize");
    let sig = sign_for_test(&body_bytes);
    let delivery_id = "40000000-0000-4000-8000-000000000001";

    let resp = http
        .post(&url)
        .header(GITHUB_SIGNATURE_HEADER, &sig)
        .header(GITHUB_DELIVERY_HEADER, delivery_id)
        .header(GITHUB_EVENT_HEADER, "issue_comment")
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body_bytes)
        .send()
        .await
        .expect("post webhook");
    assert_eq!(resp.status().as_u16(), 200, "bare /connect webhook 200s");

    // Poll for the mock client outbox to receive the picker.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        if !mock_client.outbox().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    let outbox = mock_client.outbox();
    assert_eq!(outbox.len(), 1, "picker reply posted");
    let call = &outbox[0];
    assert!(
        call.body.contains("acme/web") && call.body.contains("acme/infra"),
        "picker body lists both workspaces; got: {}",
        call.body
    );
    assert!(
        call.body.contains("1.") && call.body.contains("2."),
        "picker body is numbered; got: {}",
        call.body
    );

    // (2) Reply with `/connect 1`.
    let envelope = issue_comment_envelope("/connect 1", HUMAN_LOGIN);
    let body_bytes = serde_json::to_vec(&envelope).expect("serialize");
    let sig = sign_for_test(&body_bytes);
    let delivery_id = "40000000-0000-4000-8000-000000000002";

    let resp = http
        .post(&url)
        .header(GITHUB_SIGNATURE_HEADER, &sig)
        .header(GITHUB_DELIVERY_HEADER, delivery_id)
        .header(GITHUB_EVENT_HEADER, "issue_comment")
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body_bytes)
        .send()
        .await
        .expect("post pick webhook");
    assert_eq!(resp.status().as_u16(), 200, "picker selection 200s");

    // Verify the binding lands for workspace 1.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let mut binding = None;
    while std::time::Instant::now() < deadline {
        if let Some(b) = project_store.get_active("github", REPO_ID).await.expect("query") {
            binding = Some(b);
            break;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    let binding = binding.expect("binding inserted after picker selection");
    assert_eq!(binding.workspace_id, "ws-1");
    assert_eq!(binding.org_id, DEFAULT_TENANT_ID);

    serve.abort();
}

// ---------------------------------------------------------------------------
// Test 5: Repository.renamed
// ---------------------------------------------------------------------------

/// `github_repository_renamed` — repo-rename webhook updates the
/// binding's display path; the numeric id is unchanged.
#[tokio::test(flavor = "multi_thread")]
async fn github_repository_renamed() {
    let _ = tracing_subscriber::fmt::try_init();

    let config = make_config_with_mocks("https://github.example.test", "https://api.github.test");
    let state = DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();

    seed_github_install(
        state.channel_store.as_ref(),
        state.chat_org_installs.as_ref(),
    )
    .await;
    seed_project_binding(state.chat_project_bindings.as_ref()).await;

    let project_store = state.chat_project_bindings.clone();

    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let addr = bound.local_addr();
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    let http = reqwest::Client::new();

    let envelope = serde_json::json!({
        "action": "renamed",
        "changes": {
            "repository": {
                "name": { "from": "old-name" },
                "full_name": { "from": format!("{ORG_LOGIN}/old-name") },
            }
        },
        "repository": {
            "id": REPO_ID.parse::<u64>().unwrap(),
            "name": "new-name",
            "full_name": format!("{ORG_LOGIN}/new-name"),
            "owner": { "login": ORG_LOGIN },
        },
        "installation": { "id": INSTALLATION_ID },
        "sender": { "login": HUMAN_LOGIN },
    });
    let body_bytes = serde_json::to_vec(&envelope).expect("serialize");
    let sig = sign_for_test(&body_bytes);
    let delivery_id = "50000000-0000-4000-8000-000000000001";

    let url = format!("http://{addr}/api/v1/chat/github/webhook/{WEBHOOK_SECRET}");
    let resp = http
        .post(&url)
        .header(GITHUB_SIGNATURE_HEADER, &sig)
        .header(GITHUB_DELIVERY_HEADER, delivery_id)
        .header(GITHUB_EVENT_HEADER, "repository")
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body_bytes)
        .send()
        .await
        .expect("post rename webhook");
    assert_eq!(resp.status().as_u16(), 200);

    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let mut updated = false;
    while std::time::Instant::now() < deadline {
        let binding = project_store
            .get_active("github", REPO_ID)
            .await
            .expect("query")
            .expect("binding");
        if binding.platform_project_path.as_deref() == Some(&format!("{ORG_LOGIN}/new-name")) {
            updated = true;
            // The platform_project_id is unchanged.
            assert_eq!(binding.platform_project_id, REPO_ID);
            break;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    assert!(updated, "binding path updated to acme/new-name");

    serve.abort();
}

// ---------------------------------------------------------------------------
// Test 6: installation_repositories.removed
// ---------------------------------------------------------------------------

/// `github_installation_repositories_removed` — the
/// `installation_repositories.removed` event for a bound repo:
/// `chat_project_bindings.revoked_at` is set; subsequent webhooks for
/// that repo are silently dropped.
#[tokio::test(flavor = "multi_thread")]
async fn github_installation_repositories_removed() {
    let _ = tracing_subscriber::fmt::try_init();

    let config = make_config_with_mocks("https://github.example.test", "https://api.github.test");
    let mut state =
        DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();

    seed_github_install(
        state.channel_store.as_ref(),
        state.chat_org_installs.as_ref(),
    )
    .await;
    seed_project_binding(state.chat_project_bindings.as_ref()).await;

    let mock_client = Arc::new(MockGitHubApiClient::new());
    let dispatcher = ScriptedGitHubDispatcher::new("agent reply (should not be invoked)");
    state.github_dispatcher = Some(dispatcher.clone());
    state.github_api_per_row = Some(Arc::new(SingleGitHubClientResolver {
        client: mock_client.clone(),
    }));
    let project_store = state.chat_project_bindings.clone();

    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let addr = bound.local_addr();
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    let http = reqwest::Client::new();
    let url = format!("http://{addr}/api/v1/chat/github/webhook/{WEBHOOK_SECRET}");

    // (1) Post the installation_repositories.removed event.
    let envelope = serde_json::json!({
        "action": "removed",
        "installation": { "id": INSTALLATION_ID, "account": { "login": ORG_LOGIN } },
        "repository_selection": "selected",
        "repositories_removed": [
            { "id": REPO_ID.parse::<u64>().unwrap(), "name": REPO_NAME, "full_name": format!("{ORG_LOGIN}/{REPO_NAME}") }
        ],
        "sender": { "login": HUMAN_LOGIN },
    });
    let body_bytes = serde_json::to_vec(&envelope).expect("serialize");
    let sig = sign_for_test(&body_bytes);
    let delivery_id = "60000000-0000-4000-8000-000000000001";

    let resp = http
        .post(&url)
        .header(GITHUB_SIGNATURE_HEADER, &sig)
        .header(GITHUB_DELIVERY_HEADER, delivery_id)
        .header(GITHUB_EVENT_HEADER, "installation_repositories")
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body_bytes)
        .send()
        .await
        .expect("post removed webhook");
    assert_eq!(resp.status().as_u16(), 200);

    // Wait for the revocation to land.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let mut revoked = false;
    while std::time::Instant::now() < deadline {
        let active = project_store.get_active("github", REPO_ID).await.expect("query");
        if active.is_none() {
            revoked = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    assert!(
        revoked,
        "binding revoked after installation_repositories.removed"
    );

    // (2) A subsequent issue comment for that repo is silently dropped.
    let envelope = issue_comment_envelope("@agent-harbor[bot] please review", HUMAN_LOGIN);
    let body_bytes = serde_json::to_vec(&envelope).expect("serialize");
    let sig = sign_for_test(&body_bytes);
    let delivery_id = "60000000-0000-4000-8000-000000000002";

    let resp = http
        .post(&url)
        .header(GITHUB_SIGNATURE_HEADER, &sig)
        .header(GITHUB_DELIVERY_HEADER, delivery_id)
        .header(GITHUB_EVENT_HEADER, "issue_comment")
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body_bytes)
        .send()
        .await
        .expect("post follow-up webhook");
    assert_eq!(
        resp.status().as_u16(),
        200,
        "post-revocation comment 200s (silently dropped)"
    );

    // Give the runtime a moment; no dispatcher invocation, no outbound.
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        dispatcher.seen().is_empty(),
        "no agent invocation for revoked binding"
    );
    assert!(
        mock_client.outbox().is_empty(),
        "no outbound comment for revoked binding"
    );

    serve.abort();
}
