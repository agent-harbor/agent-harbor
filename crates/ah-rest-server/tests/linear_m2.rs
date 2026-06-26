// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Linear-Channel M2 integration tests.
//!
//! Six verification entries from
//! `specs/Public/Linear-Channel.milestones.org`:
//!
//! - `linear_oauth_install_with_actor_app` — install flow exchanges a
//!   scripted code; the returned `scope` includes `actor=app`; a
//!   `chat_org_installs` row is inserted.
//! - `linear_oauth_install_without_actor_app_rejected` — same setup,
//!   but the returned `scope` lacks `actor=app`; install handler
//!   returns 400 with the documented error; no row inserted.
//! - `linear_team_flow_a_token_bind` — `/connect <token>` in an
//!   AppUserNotification webhook → `chat_project_bindings` row inserted
//!   with `platform_project_id = team.id`.
//! - `linear_team_flow_b_workspace_picker` — bare `/connect` opens a
//!   picker; numeric selection inserts the binding.
//! - `linear_cycle_project_context_in_fetch_thread` — wiremock
//!   returns an issue with project + cycle fields; `fetch_thread`
//!   returns `BoundedThread.metadata` populated with both.
//! - `linear_app_webhook_subscription_on_install` — install
//!   completes; wiremock observed the `webhookCreate` mutation with
//!   `resourceTypes=["AppUserNotification"]`.

use ah_bot_manager::adapters::linear::signature::{LINEAR_SIGNATURE_HEADER, compute_signature};
use ah_bot_manager::{
    ChannelStore, ChatOrgInstallStore, CreateChannelParams, CreateOrgInstallParams,
    LinearApiClient, LinearCallRecord, MockLinearApiClient, OrgInstall,
    adapters::linear::graphql::{build_issue_query, parse_thread_response},
};
use ah_local_db::{DEFAULT_TENANT_ID, TenantContext};
use ah_rest_server::Server;
use ah_rest_server::channel_inbound::{WorkspaceChoice, WorkspaceListLookup};
use ah_rest_server::config::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::linear_inbound::SingleLinearClientResolver;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use wiremock::matchers::{body_string_contains, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const SIGNING_SECRET: &str = "test-linear-webhook-secret";
const WEBHOOK_SECRET: &str = "wh-secret-linear-m2";
const WORKSPACE_ID: &str = "linear-workspace-uuid-m2";
const ISSUE_UUID: &str = "linear-issue-uuid-m2";
const COMMENT_UUID: &str = "linear-comment-uuid-m2";
const ACTOR_ID: &str = "linear-actor-uuid-m2";
const ACTOR_NAME: &str = "Alice Author";
const TEAM_ID: &str = "linear-team-uuid-m2";

fn sign_for_test(body: &[u8]) -> String {
    compute_signature(SIGNING_SECRET.as_bytes(), body)
}

async fn seed_linear_install(
    channel_store: &dyn ChannelStore,
    install_store: &ChatOrgInstallStore,
    webhook_secret: &str,
    workspace_id: &str,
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
            platform_org_id: workspace_id.to_string(),
            platform_base_url: None,
            access_token_enc: b"placeholder".to_vec(),
            tenant_id: DEFAULT_TENANT_ID.to_string(),
            installed_by_ah_user_id: "installer".to_string(),
            install_metadata: Some(serde_json::json!({
                "webhook_secret": webhook_secret,
                "signing_secret": SIGNING_SECRET,
                "access_token": "lin-oauth-fixture-token",
                "bot_handle": "ah-bot",
                "organization_id": workspace_id,
            })),
            enterprise_id: None,
        })
        .await
        .expect("create chat_org_installs row");
}

fn build_envelope_with_team(comment_body: &str) -> serde_json::Value {
    serde_json::json!({
        "type": "AppUserNotification",
        "action": "issueMention",
        "createdAt": "2026-06-05T12:00:00Z",
        "organizationId": WORKSPACE_ID,
        "webhookId": format!("wh-event-uuid-{}", uuid_like()),
        "webhookTimestamp": chrono::Utc::now().timestamp_millis(),
        "notification": {
            "id": "notif-uuid-1",
            "issueId": ISSUE_UUID,
            "issue": {
                "id": ISSUE_UUID,
                "identifier": "ENG-9",
                "title": "scripted issue m2",
                "team": { "id": TEAM_ID, "key": "ENG", "name": "Engineering" },
            },
            "commentId": COMMENT_UUID,
            "comment": {
                "id": COMMENT_UUID,
                "body": comment_body,
                "user": { "id": ACTOR_ID, "name": ACTOR_NAME },
            },
            "actor": { "id": ACTOR_ID, "name": ACTOR_NAME },
            "mentionedUsers": [{ "id": "bot-uuid" }],
        }
    })
}

fn uuid_like() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{:016x}", now)
}

// ---------------------------------------------------------------------------
// Test 1: OAuth install with actor=app
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn linear_oauth_install_with_actor_app() {
    let _ = tracing_subscriber::fmt::try_init();

    let linear_mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/oauth/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "access_token": "lin_oauth_access_with_actor_app",
            "refresh_token": "lin_oauth_refresh",
            "expires_in": 3600,
            "token_type": "Bearer",
            "scope": "read write app:assignable app:mentionable actor=app",
        })))
        .mount(&linear_mock)
        .await;
    // GraphQL viewer query.  Wiremock stubs `/graphql` for ALL POSTs;
    // we differentiate by request body content for the webhookCreate
    // observation in test 6.
    Mock::given(method("POST"))
        .and(path("/graphql"))
        .and(body_string_contains("viewer"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "data": {
                "viewer": {
                    "id": "viewer-uuid-1",
                    "name": "Acme Admin",
                    "organization": {
                        "id": WORKSPACE_ID,
                        "urlKey": "acme",
                        "teams": {
                            "nodes": [
                                { "id": TEAM_ID, "key": "ENG", "name": "Engineering" },
                                { "id": "team-2", "key": "OPS", "name": "Operations" },
                            ]
                        }
                    }
                }
            }
        })))
        .mount(&linear_mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/graphql"))
        .and(body_string_contains("webhookCreate"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "data": {
                "webhookCreate": {
                    "success": true,
                    "webhook": { "id": "webhook-uuid-1" }
                }
            }
        })))
        .mount(&linear_mock)
        .await;

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: ":memory:".to_string(),
        linear_oauth_authorize_base_url: linear_mock.uri(),
        linear_api_base_url: linear_mock.uri(),
        ..ServerConfig::default()
    };
    let state = DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();
    let installs = state.chat_org_installs.clone();
    let data_key_manager = state.data_key_manager.clone();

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

    // (1) Install redirect — extract state JTI from Location header.
    let install_url = format!(
        "http://{addr}/api/v1/chat/linear/install?tenant_id={tenant}",
        tenant = DEFAULT_TENANT_ID,
    );
    let resp = http.get(&install_url).send().await.expect("GET install");
    assert!(
        matches!(resp.status().as_u16(), 302 | 303 | 307),
        "install returns a redirect; got {}",
        resp.status()
    );
    let location = resp
        .headers()
        .get(reqwest::header::LOCATION)
        .expect("Location header")
        .to_str()
        .unwrap()
        .to_string();
    assert!(
        location.contains("/oauth/authorize"),
        "Location should point at Linear's /oauth/authorize; got {location}"
    );
    assert!(
        location.contains("actor%3Dapp") || location.contains("actor=app"),
        "redirect URL must include the actor=app scope; got {location}"
    );
    let state_param = location
        .split("state=")
        .nth(1)
        .and_then(|tail| tail.split('&').next())
        .expect("state in redirect URL");
    let state_jti = urlencoding::decode(state_param).expect("decode state").into_owned();

    // (2) OAuth callback completes the install.
    let resp = http
        .get(format!(
            "http://{addr}/api/v1/chat/linear/oauth-callback?code=testcode&state={}",
            urlencoding::encode(&state_jti),
        ))
        .send()
        .await
        .expect("GET oauth-callback");
    assert_eq!(
        resp.status().as_u16(),
        200,
        "oauth-callback returns 200; got {} body={}",
        resp.status(),
        resp.text().await.unwrap_or_default()
    );

    // (3) Verify chat_org_installs row was inserted with the expected
    // metadata.
    let rows = installs
        .list_active_for_tenant("linear", DEFAULT_TENANT_ID)
        .await
        .expect("list installs");
    assert_eq!(rows.len(), 1, "exactly one install row inserted");
    let row = &rows[0];
    assert_eq!(row.channel_type, "linear");
    assert_eq!(row.platform_org_id, WORKSPACE_ID);
    let metadata = row.metadata_json();
    // Security: the OAuth access + refresh tokens must NOT be stored as
    // plaintext.  Only the envelope-encrypted `*_enc_*` pairs remain,
    // and the access token decrypts back to the original under the DEK.
    let raw_metadata = row.install_metadata.clone().unwrap_or_default();
    assert!(
        !raw_metadata.contains("lin_oauth_access_with_actor_app"),
        "access token leaked as plaintext in install_metadata: {raw_metadata}"
    );
    assert!(
        !raw_metadata.contains("lin_oauth_refresh"),
        "refresh token leaked as plaintext in install_metadata"
    );
    assert!(metadata.get("access_token").is_none());
    assert!(metadata.get("refresh_token").is_none());
    assert_ne!(
        row.access_token_enc, b"lin_oauth_access_with_actor_app",
        "access_token_enc must be ciphertext, not plaintext"
    );
    {
        use base64::Engine;
        let b64 = base64::engine::general_purpose::STANDARD;
        let wrapped = ah_bot_manager::WrappedSecret {
            nonce: b64
                .decode(
                    metadata.get("access_token_enc_nonce").and_then(|v| v.as_str()).expect("nonce"),
                )
                .expect("b64 nonce"),
            ciphertext: b64
                .decode(
                    metadata
                        .get("access_token_enc_ciphertext")
                        .and_then(|v| v.as_str())
                        .expect("ciphertext"),
                )
                .expect("b64 ct"),
        };
        let tenant_ctx =
            TenantContext::new(ah_local_db::TenantId::new(DEFAULT_TENANT_ID).expect("tenant"));
        let plain = data_key_manager
            .decrypt_for_tenant(&tenant_ctx, &wrapped)
            .await
            .expect("decrypt access token");
        assert_eq!(
            String::from_utf8(plain).unwrap(),
            "lin_oauth_access_with_actor_app",
            "access token decrypts back"
        );
    }
    let scopes = metadata.get("scopes").and_then(|v| v.as_str()).unwrap_or("");
    assert!(
        scopes.contains("actor=app"),
        "stored scopes include actor=app; got {scopes:?}"
    );
    let team_ids = metadata.get("team_ids").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    assert!(
        team_ids.iter().any(|t| t.as_str() == Some(TEAM_ID)),
        "team_ids includes the expected team UUID; got {team_ids:?}"
    );

    serve.abort();
}

// ---------------------------------------------------------------------------
// Test 2: OAuth install without actor=app is rejected
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn linear_oauth_install_without_actor_app_rejected() {
    let _ = tracing_subscriber::fmt::try_init();

    let linear_mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/oauth/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "access_token": "lin_oauth_no_actor_app",
            "refresh_token": "lin_oauth_refresh",
            "expires_in": 3600,
            "token_type": "Bearer",
            // CRITICAL: scope does NOT contain actor=app.
            "scope": "read write app:assignable app:mentionable",
        })))
        .mount(&linear_mock)
        .await;

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: ":memory:".to_string(),
        linear_oauth_authorize_base_url: linear_mock.uri(),
        linear_api_base_url: linear_mock.uri(),
        ..ServerConfig::default()
    };
    let state = DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();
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

    // (1) Install redirect.
    let install_url = format!(
        "http://{addr}/api/v1/chat/linear/install?tenant_id={tenant}",
        tenant = DEFAULT_TENANT_ID,
    );
    let resp = http.get(&install_url).send().await.expect("GET install");
    let location = resp
        .headers()
        .get(reqwest::header::LOCATION)
        .expect("Location")
        .to_str()
        .unwrap()
        .to_string();
    let state_jti = location
        .split("state=")
        .nth(1)
        .and_then(|tail| tail.split('&').next())
        .map(|s| urlencoding::decode(s).unwrap().into_owned())
        .expect("state");

    // (2) Callback returns 400 because Linear did NOT include
    // actor=app in the returned scope.
    let resp = http
        .get(format!(
            "http://{addr}/api/v1/chat/linear/oauth-callback?code=testcode&state={}",
            urlencoding::encode(&state_jti),
        ))
        .send()
        .await
        .expect("GET oauth-callback");
    assert_eq!(
        resp.status().as_u16(),
        400,
        "oauth-callback returns 400 when scope is missing actor=app"
    );
    let body = resp.text().await.unwrap_or_default();
    assert!(
        body.to_lowercase().contains("actor=app") || body.to_lowercase().contains("retro"),
        "documented error mentions actor=app or retro-applying; got {body}"
    );

    // (3) No chat_org_installs row inserted.
    let rows = installs
        .list_active_for_tenant("linear", DEFAULT_TENANT_ID)
        .await
        .expect("list installs");
    assert!(
        rows.is_empty(),
        "no install row inserted when actor=app was missing; got {rows:?}"
    );

    serve.abort();
}

// ---------------------------------------------------------------------------
// Test 3: Team Flow A (project-bind token)
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn linear_team_flow_a_token_bind() {
    let _ = tracing_subscriber::fmt::try_init();

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: ":memory:".to_string(),
        ..ServerConfig::default()
    };
    let mut state =
        DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();

    seed_linear_install(
        state.channel_store.as_ref(),
        state.chat_org_installs.as_ref(),
        WEBHOOK_SECRET,
        WORKSPACE_ID,
    )
    .await;

    let mock_client = Arc::new(MockLinearApiClient::new());
    state.linear_api_per_row = Some(Arc::new(SingleLinearClientResolver {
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
            "network": "linear",
            "workspace_id": "W-linear-test",
            "platform_project_id": TEAM_ID,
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
        "instructions populated for linear network"
    );

    // (2) POST an AppUserNotification with `/connect <token>` body.
    let envelope = build_envelope_with_team(&format!("/connect {token}"));
    let body_bytes = serde_json::to_vec(&envelope).expect("serialize");
    let sig = sign_for_test(&body_bytes);

    let url = format!("http://{addr}/api/v1/chat/linear/webhook/{WEBHOOK_SECRET}");
    let resp = http
        .post(&url)
        .header(LINEAR_SIGNATURE_HEADER, &sig)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body_bytes)
        .send()
        .await
        .expect("post webhook");
    assert_eq!(resp.status().as_u16(), 200, "/connect webhook 200s");

    // Poll for the binding to appear.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let mut binding = None;
    while std::time::Instant::now() < deadline {
        if let Some(b) = project_store.get_active("linear", TEAM_ID).await.expect("query") {
            binding = Some(b);
            break;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    let binding = binding.expect("project binding inserted");
    assert_eq!(binding.workspace_id, "W-linear-test");
    assert_eq!(binding.tenant_id, DEFAULT_TENANT_ID);
    assert_eq!(binding.platform_project_id, TEAM_ID);

    // The bot posts a confirmation comment.
    let outbox = mock_client.outbox();
    let reply = outbox
        .iter()
        .find_map(|r| match r {
            LinearCallRecord::PostComment { body, .. } => Some(body.clone()),
            _ => None,
        })
        .expect("post_comment recorded");
    assert!(
        reply.contains("W-linear-test") || reply.to_lowercase().contains("bound"),
        "confirmation mentions the workspace id or 'bound'; got: {reply}"
    );

    serve.abort();
}

// ---------------------------------------------------------------------------
// Test 4: Team Flow B (workspace picker)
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

#[tokio::test(flavor = "multi_thread")]
async fn linear_team_flow_b_workspace_picker() {
    let _ = tracing_subscriber::fmt::try_init();

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: ":memory:".to_string(),
        ..ServerConfig::default()
    };
    let mut state =
        DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();

    seed_linear_install(
        state.channel_store.as_ref(),
        state.chat_org_installs.as_ref(),
        WEBHOOK_SECRET,
        WORKSPACE_ID,
    )
    .await;
    // The picker handler looks up the commenter via
    // `chat_bindings.get_active("linear", actor_id)`.  Seed a binding
    // so the picker proceeds.
    state
        .chat_bindings
        .upsert(
            "linear",
            ACTOR_ID,
            ACTOR_NAME,
            DEFAULT_TENANT_ID,
            DEFAULT_TENANT_ID,
        )
        .await
        .expect("user binding");

    let choices = vec![
        WorkspaceChoice {
            tenant_id: DEFAULT_TENANT_ID.to_string(),
            workspace_id: "ws-eng".to_string(),
            display_name: "acme/eng".to_string(),
        },
        WorkspaceChoice {
            tenant_id: DEFAULT_TENANT_ID.to_string(),
            workspace_id: "ws-ops".to_string(),
            display_name: "acme/ops".to_string(),
        },
    ];
    state.chat_workspace_list = Some(Arc::new(FixedWorkspaceList {
        choices: choices.clone(),
    }) as Arc<dyn WorkspaceListLookup>);

    let mock_client = Arc::new(MockLinearApiClient::new());
    state.linear_api_per_row = Some(Arc::new(SingleLinearClientResolver {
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
    let url = format!("http://{addr}/api/v1/chat/linear/webhook/{WEBHOOK_SECRET}");

    // (1) Bare `@bot /connect` opens the picker.
    let envelope = build_envelope_with_team("@ah-bot /connect");
    let body_bytes = serde_json::to_vec(&envelope).expect("serialize");
    let sig = sign_for_test(&body_bytes);
    let resp = http
        .post(&url)
        .header(LINEAR_SIGNATURE_HEADER, &sig)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body_bytes)
        .send()
        .await
        .expect("post webhook");
    assert_eq!(resp.status().as_u16(), 200, "bare /connect 200s");

    // Poll for the picker reply.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        if !mock_client.outbox().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    let outbox = mock_client.outbox();
    let picker_body = outbox
        .iter()
        .find_map(|r| match r {
            LinearCallRecord::PostComment { body, .. } => Some(body.clone()),
            _ => None,
        })
        .expect("picker reply posted");
    assert!(
        picker_body.contains("acme/eng") && picker_body.contains("acme/ops"),
        "picker lists both workspaces; got: {picker_body}"
    );
    assert!(
        picker_body.contains("1.") && picker_body.contains("2."),
        "picker body is numbered; got: {picker_body}"
    );

    // (2) Follow up with `/connect 2`.
    let envelope = build_envelope_with_team("/connect 2");
    let body_bytes = serde_json::to_vec(&envelope).expect("serialize");
    let sig = sign_for_test(&body_bytes);
    let resp = http
        .post(&url)
        .header(LINEAR_SIGNATURE_HEADER, &sig)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body_bytes)
        .send()
        .await
        .expect("post pick webhook");
    assert_eq!(resp.status().as_u16(), 200, "picker selection 200s");

    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let mut binding = None;
    while std::time::Instant::now() < deadline {
        if let Some(b) = project_store.get_active("linear", TEAM_ID).await.expect("query") {
            binding = Some(b);
            break;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    let binding = binding.expect("binding inserted after picker selection");
    assert_eq!(binding.workspace_id, "ws-ops");
    assert_eq!(binding.platform_project_id, TEAM_ID);

    serve.abort();
}

// ---------------------------------------------------------------------------
// Test 5: cycle/project context in fetch_thread
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn linear_cycle_project_context_in_fetch_thread() {
    let _ = tracing_subscriber::fmt::try_init();

    // Direct GraphQL response with project + cycle.  We use the
    // helpers `build_issue_query` + `parse_thread_response` to exercise
    // the M2 metadata-folding code path without spinning up the full
    // HTTP stack.
    let _ = build_issue_query(ISSUE_UUID); // sanity: builds without panic.
    let scripted_response = serde_json::json!({
        "data": {
            "issue": {
                "id": ISSUE_UUID,
                "identifier": "ENG-42",
                "title": "scripted issue with project+cycle",
                "description": "issue body",
                "state": { "name": "In Progress" },
                "assignee": { "id": "u1", "name": "Carol" },
                "project": {
                    "id": "project-uuid-1",
                    "name": "Q3 Roadmap",
                    "targetDate": "2026-09-30",
                    "lead": { "id": "lead-uuid-1", "name": "Dana" }
                },
                "cycle": {
                    "id": "cycle-uuid-1",
                    "name": "Cycle 12",
                    "endsAt": "2026-06-15T00:00:00Z"
                },
                "comments": {
                    "nodes": [
                        {
                            "id": "c1",
                            "body": "first comment",
                            "user": { "id": ACTOR_ID, "name": ACTOR_NAME },
                            "createdAt": "2026-06-05T10:00:00Z",
                            "parent": null
                        }
                    ]
                }
            }
        }
    });

    let thread = parse_thread_response(&scripted_response, 50, None).expect("parse thread");
    // Project metadata.
    assert_eq!(
        thread.metadata.get("project_name").map(String::as_str),
        Some("Q3 Roadmap"),
        "BoundedThread.metadata.project_name populated; got: {:?}",
        thread.metadata
    );
    assert_eq!(
        thread.metadata.get("project_lead").map(String::as_str),
        Some("Dana")
    );
    assert_eq!(
        thread.metadata.get("project_target_date").map(String::as_str),
        Some("2026-09-30")
    );
    // Cycle metadata.
    assert_eq!(
        thread.metadata.get("cycle_name").map(String::as_str),
        Some("Cycle 12"),
        "BoundedThread.metadata.cycle_name populated; got: {:?}",
        thread.metadata
    );
    assert_eq!(
        thread.metadata.get("cycle_ends_at").map(String::as_str),
        Some("2026-06-15T00:00:00Z")
    );

    // Also exercise the RealLinearApiClient::fetch_issue path so the
    // production code (not just the helper) folds in cycle/project
    // metadata.
    let linear_mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/graphql"))
        .respond_with(ResponseTemplate::new(200).set_body_json(scripted_response.clone()))
        .mount(&linear_mock)
        .await;
    let client = ah_bot_manager::RealLinearApiClient::new()
        .with_base_url(format!("{}/graphql", linear_mock.uri()));
    let mut extra = HashMap::new();
    extra.insert(
        "access_token".to_string(),
        serde_json::Value::String("fixture".to_string()),
    );
    let install = OrgInstall {
        id: "fixture-install".to_string(),
        channel_type: "linear".to_string(),
        bot_handle: "ah-bot".to_string(),
        tenant_id: DEFAULT_TENANT_ID.to_string(),
        extra,
    };
    let live_thread = client.fetch_issue(&install, ISSUE_UUID).await.expect("fetch_issue");
    assert_eq!(
        live_thread.metadata.get("project_name").map(String::as_str),
        Some("Q3 Roadmap"),
        "RealLinearApiClient::fetch_issue surfaces project metadata; got: {:?}",
        live_thread.metadata
    );
    assert_eq!(
        live_thread.metadata.get("cycle_name").map(String::as_str),
        Some("Cycle 12")
    );
}

// ---------------------------------------------------------------------------
// Test 6: App webhook subscription on install
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn linear_app_webhook_subscription_on_install() {
    let _ = tracing_subscriber::fmt::try_init();

    let linear_mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/oauth/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "access_token": "lin_oauth_for_webhook_test",
            "refresh_token": "lin_oauth_refresh",
            "expires_in": 3600,
            "token_type": "Bearer",
            "scope": "read write app:assignable app:mentionable actor=app",
        })))
        .mount(&linear_mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/graphql"))
        .and(body_string_contains("viewer"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "data": {
                "viewer": {
                    "id": "viewer-uuid-1",
                    "name": "Webhook Admin",
                    "organization": {
                        "id": WORKSPACE_ID,
                        "urlKey": "wh-test",
                        "teams": { "nodes": [{ "id": TEAM_ID, "key": "ENG", "name": "Eng" }] }
                    }
                }
            }
        })))
        .mount(&linear_mock)
        .await;
    // CRITICAL: we want the test to observe webhookCreate WITH
    // `AppUserNotification` in the resourceTypes array.
    Mock::given(method("POST"))
        .and(path("/graphql"))
        .and(body_string_contains("webhookCreate"))
        .and(body_string_contains("AppUserNotification"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "data": {
                "webhookCreate": {
                    "success": true,
                    "webhook": { "id": "wh-fixture-uuid-99" }
                }
            }
        })))
        .mount(&linear_mock)
        .await;

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: ":memory:".to_string(),
        linear_oauth_authorize_base_url: linear_mock.uri(),
        linear_api_base_url: linear_mock.uri(),
        ..ServerConfig::default()
    };
    let state = DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();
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

    // (1) Install redirect.
    let install_url = format!(
        "http://{addr}/api/v1/chat/linear/install?tenant_id={tenant}",
        tenant = DEFAULT_TENANT_ID,
    );
    let resp = http.get(&install_url).send().await.expect("GET install");
    let location = resp
        .headers()
        .get(reqwest::header::LOCATION)
        .expect("Location")
        .to_str()
        .unwrap()
        .to_string();
    let state_jti = location
        .split("state=")
        .nth(1)
        .and_then(|tail| tail.split('&').next())
        .map(|s| urlencoding::decode(s).unwrap().into_owned())
        .expect("state");

    // (2) Callback completes — wiremock observed the webhookCreate
    // mutation (otherwise the AppUserNotification matcher wouldn't
    // have served the response and the install would fail).
    let resp = http
        .get(format!(
            "http://{addr}/api/v1/chat/linear/oauth-callback?code=testcode&state={}",
            urlencoding::encode(&state_jti),
        ))
        .send()
        .await
        .expect("GET oauth-callback");
    assert_eq!(
        resp.status().as_u16(),
        200,
        "oauth-callback returns 200; got {} body={}",
        resp.status(),
        resp.text().await.unwrap_or_default()
    );

    // (3) Verify the install row records the returned webhook_id.
    let rows = installs
        .list_active_for_tenant("linear", DEFAULT_TENANT_ID)
        .await
        .expect("list installs");
    assert_eq!(rows.len(), 1, "exactly one install row inserted");
    let metadata = rows[0].metadata_json();
    assert_eq!(
        metadata.get("webhook_id").and_then(|v| v.as_str()),
        Some("wh-fixture-uuid-99"),
        "install_metadata.webhook_id captured from webhookCreate response; got: {:?}",
        metadata
    );

    // (4) Inspect the received wiremock requests to confirm the
    // webhookCreate mutation carried the AppUserNotification resource
    // type.  This is the load-bearing assertion of the verification
    // entry.
    let received = linear_mock.received_requests().await.expect("received");
    let webhook_create_calls: Vec<_> = received
        .iter()
        .filter(|r| {
            r.url.path() == "/graphql"
                && std::str::from_utf8(&r.body)
                    .map(|s| s.contains("webhookCreate"))
                    .unwrap_or(false)
        })
        .collect();
    assert!(
        !webhook_create_calls.is_empty(),
        "wiremock observed the webhookCreate mutation"
    );
    let raw = std::str::from_utf8(&webhook_create_calls[0].body).unwrap_or("");
    assert!(
        raw.contains("AppUserNotification"),
        "webhookCreate input carried resourceTypes=AppUserNotification; got: {raw}"
    );
    assert!(
        raw.contains("/api/v1/chat/linear/webhook/"),
        "webhookCreate input carried the AH webhook URL; got: {raw}"
    );

    serve.abort();
}
