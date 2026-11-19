// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! GitLab-Channel M2 integration tests.
//!
//! Eight verification entries from
//! `milestones/GitLab-Channel.milestones.org`:
//!
//! - `gitlab_oauth_install_gitlab_com` — OAuth install for the
//!   gitlab.com tenant creates a `chat_org_installs` row.
//! - `gitlab_oauth_install_self_hosted` — self-hosted install with
//!   tenant-supplied OAuth credentials.
//! - `gitlab_gat_validation` — `POST /chat/gitlab/install/gat`
//!   validates the GAT against `/user`; invalid GAT returns 400 and
//!   is NOT persisted.
//! - `gitlab_project_flow_a_token_bind` — `/connect <token>` in a
//!   Note Hook writes a project binding.
//! - `gitlab_project_flow_b_workspace_picker` — bare `/connect`
//!   opens a picker; numeric reply binds the project.
//! - `gitlab_group_level_webhook_registration` — Premium+ install
//!   records `webhook_scope=group`; Free-tier install (403/404)
//!   records `webhook_scope=project`.
//! - `gitlab_project_renamed` — `project_update` / system-hook
//!   `project_rename` event updates the binding's display path.
//! - `gitlab_epic_note_routing` — Note Hook with `noteable_type=Epic`
//!   routes via `install_metadata.epic_workspace_id`.

use ah_bot_manager::adapters::gitlab::signature::{
    GITLAB_DELIVERY_HEADER, GITLAB_SIGNATURE_HEADER, compute_signature,
};
use ah_bot_manager::{
    ChannelStore, ChatOrgInstallStore, ChatProjectBindingStore, CreateChannelParams,
    CreateOrgInstallParams, CreateProjectBindingParams, GitLabIssuableKind, MockGitLabApiClient,
};
use ah_local_db::{AuditEventFilter, AuditEventStore, DEFAULT_TENANT_ID, TenantContext};
use ah_rest_server::Server;
use ah_rest_server::channel_inbound::{WorkspaceChoice, WorkspaceListLookup};
use ah_rest_server::config::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::gitlab_inbound::{ScriptedGitLabDispatcher, SingleGitLabClientResolver};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const SIGNING_SECRET: &str = "test-gitlab-webhook-secret";
const WEBHOOK_SECRET: &str = "wh-secret-gitlab-m2";
const ORG_USERNAME: &str = "acme-admin";
const PROJECT_ID: u64 = 12345;
const PROJECT_PATH: &str = "acme/demo";
const ISSUE_IID: u32 = 7;
const HUMAN_COMMENTER: &str = "alice";
const HUMAN_COMMENTER_ID: u64 = 42_001;
const TRIGGERING_NOTE_ID: u64 = 999_001;
const WORKSPACE_ID: &str = "W-test";
const GROUP_ID: u64 = 88_111;
const EPIC_IID: u32 = 3;

const GL_OAUTH_CLIENT_ID: &str = "test-gl-client-id";
const GL_OAUTH_CLIENT_SECRET: &str = "test-gl-client-secret";

async fn start_gitlab_install(
    http: &reqwest::Client,
    addr: std::net::SocketAddr,
    platform_base_url: &str,
    client_id: &str,
    client_secret: &str,
) -> String {
    let resp = http
        .post(format!("http://{addr}/api/v1/chat/gitlab/install"))
        .json(&serde_json::json!({
            "org_id": DEFAULT_TENANT_ID,
            "platform_base_url": platform_base_url,
            "client_id": client_id,
            "client_secret": client_secret,
        }))
        .send()
        .await
        .expect("POST install");
    assert!(
        matches!(resp.status().as_u16(), 302 | 303 | 307),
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
        !location.contains(client_secret),
        "GitLab OAuth redirect URL leaked client_secret: {location}"
    );
    assert!(
        location.contains("/oauth/authorize"),
        "Location should point at GitLab's /oauth/authorize; got {location}"
    );
    let state_param = location
        .split("state=")
        .nth(1)
        .and_then(|tail| tail.split('&').next())
        .expect("state in redirect URL");
    urlencoding::decode(state_param).expect("decode state").into_owned()
}

fn sign_for_test(body: &[u8], now: i64) -> String {
    compute_signature(SIGNING_SECRET.as_bytes(), body, now)
}

/// Helper: seed a `channels` + matching `chat_org_installs` row; returns the
/// install's id.
#[allow(clippy::too_many_arguments)]
async fn seed_gitlab_install(
    channel_store: &dyn ChannelStore,
    install_store: &ChatOrgInstallStore,
    webhook_secret: &str,
    platform_base_url: &str,
    platform_org_id: &str,
    extra_metadata: serde_json::Value,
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

    let mut metadata = serde_json::json!({
        "webhook_secret": webhook_secret,
        "signing_secret": SIGNING_SECRET,
        "group_access_token": "glpat-test-fixture",
        "oauth_client_id": GL_OAUTH_CLIENT_ID,
        "oauth_client_secret": GL_OAUTH_CLIENT_SECRET,
        "bot_handle": "ah-bot",
        "signature_scheme": "modern",
    });
    if let serde_json::Value::Object(map) = &mut metadata {
        if let serde_json::Value::Object(extras) = extra_metadata {
            for (k, v) in extras {
                map.insert(k, v);
            }
        }
    }

    let install = install_store
        .create(CreateOrgInstallParams {
            channel_id: channel.record.id.clone(),
            channel_type: "gitlab".to_string(),
            platform_org_id: platform_org_id.to_string(),
            platform_base_url: Some(platform_base_url.to_string()),
            access_token_enc: b"placeholder".to_vec(),
            org_id: DEFAULT_TENANT_ID.to_string(),
            installed_by_ah_user_id: "installer".to_string(),
            install_metadata: Some(metadata),
            enterprise_id: None,
        })
        .await
        .expect("create chat_org_installs row");
    install.id
}

/// The install's hook URL as the server registers it (and the only GitLab
/// hook URL it serves): `/api/v1/chat/gitlab/webhook/{install_id}/{secret}`.
fn hook_url(addr: std::net::SocketAddr, install_id: i64) -> String {
    format!("http://{addr}/api/v1/chat/gitlab/webhook/{install_id}/{WEBHOOK_SECRET}")
}

async fn seed_project_binding(
    project_store: &ChatProjectBindingStore,
    project_id: u64,
    project_path: &str,
    workspace_id: &str,
) {
    project_store
        .create(CreateProjectBindingParams {
            channel_type: "gitlab".to_string(),
            platform_project_id: project_id.to_string(),
            platform_project_path: Some(project_path.to_string()),
            org_id: DEFAULT_TENANT_ID.to_string(),
            workspace_id: workspace_id.to_string(),
            bound_by_ah_user_id: "installer".to_string(),
        })
        .await
        .expect("create chat_project_bindings row");
}

fn note_hook_envelope(body: &str, commenter: &str, commenter_id: u64) -> serde_json::Value {
    serde_json::json!({
        "object_kind": "note",
        "event_type": "note",
        "user": {
            "id": commenter_id,
            "username": commenter,
            "name": "Alice Author",
        },
        "project": {
            "id": PROJECT_ID,
            "path_with_namespace": PROJECT_PATH,
        },
        "object_attributes": {
            "id": TRIGGERING_NOTE_ID,
            "noteable_type": "Issue",
            "noteable_id": ISSUE_IID,
            "note": body,
            "created_at": "2026-06-04 00:00:00 UTC",
        },
        "issue": {
            "id": 900_001,
            "iid": ISSUE_IID,
            "title": "scripted issue",
            "state": "opened",
        },
    })
}

// ---------------------------------------------------------------------------
// Test 1: GitLab OAuth install — gitlab.com tenant
// ---------------------------------------------------------------------------

/// `gitlab_oauth_install_gitlab_com` — wiremock stubs
/// `gitlab.com/oauth/token` + `/api/v4/user`.  Install flow exchanges
/// a scripted code and creates a `chat_org_installs` row with
/// `platform_base_url=https://gitlab.com` and the encrypted OAuth
/// tokens.
#[tokio::test(flavor = "multi_thread")]
async fn gitlab_oauth_install_gitlab_com() {
    let _ = tracing_subscriber::fmt::try_init();

    let gitlab_mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/oauth/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "access_token": "gloas_test_access",
            "refresh_token": "gloar_test_refresh",
            "expires_in": 7200,
            "token_type": "Bearer",
            "scope": "api read_api read_repository",
        })))
        .mount(&gitlab_mock)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v4/user"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": 4242,
            "username": ORG_USERNAME,
            "name": "Acme Admin",
            "email": "admin@acme.test",
        })))
        .mount(&gitlab_mock)
        .await;

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: ":memory:".to_string(),
        // Tests point the install at a loopback wiremock; relax the
        // SSRF guard so the install endpoint accepts it.
        allow_insecure_platform_urls: true,
        ..ServerConfig::default()
    };
    let state = DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();
    let db = state.db.clone();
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

    // (1) POST /chat/gitlab/install — extract the state JTI from the
    // redirect's Location header. The client_secret is carried in JSON,
    // not in the URL.
    let state_jti = start_gitlab_install(
        &http,
        addr,
        &gitlab_mock.uri(),
        GL_OAUTH_CLIENT_ID,
        GL_OAUTH_CLIENT_SECRET,
    )
    .await;

    // (2) GET /chat/gitlab/oauth-callback with the captured state.
    let resp = http
        .get(format!(
            "http://{addr}/api/v1/chat/gitlab/oauth-callback?code=testcode&state={}",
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

    // (3) Verify the chat_org_installs row.
    let rows = installs
        .list_active_for_tenant("gitlab", DEFAULT_TENANT_ID)
        .await
        .expect("list installs");
    assert_eq!(rows.len(), 1, "exactly one install row inserted");
    let row = &rows[0];
    assert_eq!(row.channel_type, "gitlab");
    assert_eq!(
        row.platform_base_url.as_deref(),
        Some(gitlab_mock.uri().as_str())
    );
    assert_eq!(row.platform_org_id, ORG_USERNAME);
    let metadata = row.metadata_json();

    // Security: the OAuth tokens + client secret must NOT be stored as
    // plaintext.  The plaintext field names are absent; only the
    // envelope-encrypted `*_enc_*` pairs remain.
    let raw_metadata = row.install_metadata.clone().unwrap_or_default();
    assert!(
        !raw_metadata.contains("gloas_test_access"),
        "access token leaked as plaintext in install_metadata: {raw_metadata}"
    );
    assert!(
        !raw_metadata.contains("gloar_test_refresh"),
        "refresh token leaked as plaintext in install_metadata"
    );
    assert!(
        !raw_metadata.contains(GL_OAUTH_CLIENT_SECRET),
        "client secret leaked as plaintext in install_metadata"
    );
    assert!(metadata.get("oauth_access_token").is_none());
    assert!(metadata.get("oauth_refresh_token").is_none());
    assert!(metadata.get("oauth_client_secret").is_none());
    assert!(metadata.get("oauth_access_token_enc_ciphertext").is_some());
    // The non-sensitive client id stays readable.
    assert_eq!(
        metadata.get("oauth_client_id").and_then(|v| v.as_str()),
        Some(GL_OAUTH_CLIENT_ID)
    );

    // `access_token_enc` is encrypted, not plaintext bytes.
    assert_ne!(
        row.access_token_enc, b"gloas_test_access",
        "access_token_enc must be ciphertext, not plaintext"
    );

    // Decrypt round-trips back to the original tokens under the tenant DEK.
    let tenant_ctx =
        TenantContext::new(ah_local_db::TenantId::new(DEFAULT_TENANT_ID).expect("tenant"));

    fn decode_b64(v: &serde_json::Value, key: &str) -> Vec<u8> {
        use base64::Engine;
        base64::engine::general_purpose::STANDARD
            .decode(v.get(key).and_then(|x| x.as_str()).unwrap_or(""))
            .expect("b64")
    }
    let wrapped = ah_bot_manager::WrappedSecret {
        nonce: decode_b64(&metadata, "oauth_access_token_enc_nonce"),
        ciphertext: decode_b64(&metadata, "oauth_access_token_enc_ciphertext"),
    };
    let plain = data_key_manager
        .decrypt_for_tenant(&tenant_ctx, &wrapped)
        .await
        .expect("decrypt access token");
    assert_eq!(String::from_utf8(plain).unwrap(), "gloas_test_access");

    let audit_store = AuditEventStore::new(db.pool(), &tenant_ctx);
    let audit_events = audit_store.list(&AuditEventFilter::default()).await.unwrap();
    assert!(
        audit_events
            .iter()
            .any(|event| event.path.starts_with("gitlab_oauth_install_state:")),
        "GitLab install start was not persisted to audit_events: {audit_events:?}"
    );
    assert!(
        audit_events.iter().any(|event| event.path.starts_with("gitlab_org_install:")),
        "GitLab install completion was not persisted to audit_events: {audit_events:?}"
    );

    serve.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn gitlab_install_rejects_client_secret_in_query_string() {
    let _ = tracing_subscriber::fmt::try_init();

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: ":memory:".to_string(),
        ..ServerConfig::default()
    };
    let state = DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();
    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let addr = bound.local_addr();
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    let leaked_secret = "should-not-appear-in-response";
    let resp = reqwest::Client::new()
        .get(format!(
            "http://{addr}/api/v1/chat/gitlab/install?org_id={tenant}&platform_base_url=https%3A%2F%2Fgitlab.example.test&client_id=test-client&client_secret={secret}",
            tenant = DEFAULT_TENANT_ID,
            secret = leaked_secret,
        ))
        .send()
        .await
        .expect("GET install");

    assert_eq!(resp.status().as_u16(), 400);
    assert!(
        resp.headers().get(reqwest::header::LOCATION).is_none(),
        "rejected GET install must not redirect"
    );
    let body = resp.text().await.unwrap_or_default();
    assert!(
        body.contains("POST JSON body"),
        "response should direct callers to the secret-safe POST flow: {body}"
    );
    assert!(
        !body.contains(leaked_secret),
        "rejected GET install echoed the client_secret value: {body}"
    );

    serve.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn gitlab_oauth_callback_redacts_upstream_error_detail() {
    let _ = tracing_subscriber::fmt::try_init();

    let gitlab_mock = MockServer::start().await;
    let upstream_detail = "token endpoint on gitlab.internal rejected secret=supersecret";
    Mock::given(method("POST"))
        .and(path("/oauth/token"))
        .respond_with(ResponseTemplate::new(400).set_body_json(serde_json::json!({
            "error": "invalid_grant",
            "error_description": upstream_detail,
        })))
        .mount(&gitlab_mock)
        .await;

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: ":memory:".to_string(),
        allow_insecure_platform_urls: true,
        ..ServerConfig::default()
    };
    let state = DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();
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
    let state_jti = start_gitlab_install(
        &http,
        addr,
        &gitlab_mock.uri(),
        GL_OAUTH_CLIENT_ID,
        GL_OAUTH_CLIENT_SECRET,
    )
    .await;

    let resp = http
        .get(format!(
            "http://{addr}/api/v1/chat/gitlab/oauth-callback?code=testcode&state={}",
            urlencoding::encode(&state_jti),
        ))
        .send()
        .await
        .expect("GET oauth-callback");
    assert_eq!(resp.status().as_u16(), 400);
    let body = resp.text().await.unwrap_or_default();
    assert!(
        body.contains("GitLab OAuth authorization failed"),
        "client response should use stable redacted message: {body}"
    );
    assert!(
        !body.contains(upstream_detail) && !body.contains("gitlab.internal"),
        "client response leaked upstream OAuth details: {body}"
    );

    serve.abort();
}

// ---------------------------------------------------------------------------
// Test 2: GitLab OAuth install — self-hosted
// ---------------------------------------------------------------------------

/// `gitlab_oauth_install_self_hosted` — same as Test 1 but the
/// per-tenant `platform_base_url` is a self-hosted URL and the
/// tenant admin supplied per-instance OAuth credentials via the
/// install URL.
#[tokio::test(flavor = "multi_thread")]
async fn gitlab_oauth_install_self_hosted() {
    let _ = tracing_subscriber::fmt::try_init();

    let gitlab_mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/oauth/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "access_token": "sh_access",
            "refresh_token": "sh_refresh",
            "expires_in": 7200,
            "token_type": "Bearer",
        })))
        .mount(&gitlab_mock)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v4/user"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": 7777,
            "username": "self-hosted-admin",
            "name": "SH Admin",
        })))
        .mount(&gitlab_mock)
        .await;

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: ":memory:".to_string(),
        // Tests point the install at a loopback wiremock; relax the
        // SSRF guard so the install endpoint accepts it.
        allow_insecure_platform_urls: true,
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

    let state_jti = start_gitlab_install(
        &http,
        addr,
        &gitlab_mock.uri(),
        "sh-per-instance-client",
        "sh-per-instance-secret",
    )
    .await;

    let resp = http
        .get(format!(
            "http://{addr}/api/v1/chat/gitlab/oauth-callback?code=sh-code&state={}",
            urlencoding::encode(&state_jti),
        ))
        .send()
        .await
        .expect("GET oauth-callback");
    assert_eq!(resp.status().as_u16(), 200);

    let rows = installs
        .list_active_for_tenant("gitlab", DEFAULT_TENANT_ID)
        .await
        .expect("list installs");
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(
        row.platform_base_url.as_deref(),
        Some(gitlab_mock.uri().as_str())
    );
    let metadata = row.metadata_json();
    assert_eq!(
        metadata.get("oauth_client_id").and_then(|v| v.as_str()),
        Some("sh-per-instance-client"),
        "self-hosted install carries the per-instance client_id (not a shared default)"
    );
    // The per-instance client secret + tokens must be encrypted, not
    // stored in plaintext.
    let raw_metadata = row.install_metadata.clone().unwrap_or_default();
    assert!(
        !raw_metadata.contains("sh-per-instance-secret"),
        "self-hosted client secret leaked as plaintext: {raw_metadata}"
    );
    assert!(
        !raw_metadata.contains("sh_access") && !raw_metadata.contains("sh_refresh"),
        "self-hosted tokens leaked as plaintext"
    );
    assert!(metadata.get("oauth_client_secret_enc_ciphertext").is_some());

    serve.abort();
}

// ---------------------------------------------------------------------------
// Test 3: GAT validation
// ---------------------------------------------------------------------------

/// `gitlab_gat_validation` — POST /chat/gitlab/install/gat validates
/// the token via GET /user.  Invalid GAT returns 400 and is NOT
/// persisted.  Valid GAT is stored on `install_metadata.group_access_token`.
#[tokio::test(flavor = "multi_thread")]
async fn gitlab_gat_validation() {
    let _ = tracing_subscriber::fmt::try_init();

    // wiremock: /api/v4/user returns 200 for "good-gat" and 401 for
    // "bad-gat".
    let gitlab_mock = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v4/user"))
        .and(wiremock::matchers::header(
            "Authorization",
            "Bearer good-gat",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": 9001,
            "username": "ah-bot-user",
        })))
        .mount(&gitlab_mock)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v4/user"))
        .and(wiremock::matchers::header(
            "Authorization",
            "Bearer bad-gat",
        ))
        .respond_with(ResponseTemplate::new(401))
        .mount(&gitlab_mock)
        .await;
    // Group-hook endpoint returns 403 (Free tier) so the install
    // flow records `webhook_scope=project`.
    Mock::given(method("POST"))
        .and(path(format!("/api/v4/groups/{}/hooks", ORG_USERNAME)))
        .respond_with(ResponseTemplate::new(403))
        .mount(&gitlab_mock)
        .await;

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: ":memory:".to_string(),
        // Tests point the install at a loopback wiremock; relax the
        // SSRF guard so the install endpoint accepts it.
        allow_insecure_platform_urls: true,
        ..ServerConfig::default()
    };
    let state = DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();
    let installs = state.chat_org_installs.clone();
    let data_key_manager = state.data_key_manager.clone();

    // Pre-seed an install row so we have an id to POST against.
    seed_gitlab_install(
        state.channel_store.as_ref(),
        installs.as_ref(),
        WEBHOOK_SECRET,
        &gitlab_mock.uri(),
        ORG_USERNAME,
        serde_json::json!({}),
    )
    .await;
    let install_rows = installs
        .list_active_for_tenant("gitlab", DEFAULT_TENANT_ID)
        .await
        .expect("list");
    let install_id = install_rows[0].id;

    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let addr = bound.local_addr();
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    let http = reqwest::Client::new();
    let url = format!("http://{addr}/api/v1/chat/gitlab/install/gat");

    // (1) Invalid GAT → 400 + no metadata change.
    let resp = http
        .post(&url)
        .json(&serde_json::json!({
            "install_id": install_id,
            "group_access_token": "bad-gat",
        }))
        .send()
        .await
        .expect("POST bad gat");
    assert_eq!(
        resp.status().as_u16(),
        400,
        "invalid GAT returns 400; got {}",
        resp.status()
    );
    let row = installs.get_by_id(install_id).await.expect("get install").expect("install row");
    assert_eq!(
        row.metadata_json().get("group_access_token").and_then(|v| v.as_str()),
        Some("glpat-test-fixture"),
        "invalid GAT must NOT overwrite the seeded fixture token"
    );

    // (2) Valid GAT → 200 + metadata updated.
    let resp = http
        .post(&url)
        .json(&serde_json::json!({
            "install_id": install_id,
            "group_access_token": "good-gat",
        }))
        .send()
        .await
        .expect("POST good gat");
    assert_eq!(
        resp.status().as_u16(),
        200,
        "valid GAT returns 200; got {}",
        resp.status()
    );
    let body: serde_json::Value = resp.json().await.expect("json");
    assert_eq!(
        body.get("stored").and_then(|v| v.as_bool()),
        Some(true),
        "response confirms stored=true"
    );
    // Group hook returned 403 so we fall back to project-scope.
    assert_eq!(
        body.get("group_webhook_registered").and_then(|v| v.as_bool()),
        Some(false),
        "Free-tier (403) falls back to project-scope"
    );

    let row = installs.get_by_id(install_id).await.expect("get install").expect("install row");
    // The valid GAT is persisted ENCRYPTED — no plaintext, only the
    // envelope-encrypted pair, which decrypts back to "good-gat".
    let raw_metadata = row.install_metadata.clone().unwrap_or_default();
    assert!(
        !raw_metadata.contains("good-gat"),
        "GAT leaked as plaintext in install_metadata: {raw_metadata}"
    );
    let metadata = row.metadata_json();
    assert!(metadata.get("group_access_token").is_none());
    use base64::Engine;
    let b64 = base64::engine::general_purpose::STANDARD;
    let wrapped = ah_bot_manager::WrappedSecret {
        nonce: b64
            .decode(
                metadata
                    .get("group_access_token_enc_nonce")
                    .and_then(|v| v.as_str())
                    .expect("nonce"),
            )
            .expect("b64 nonce"),
        ciphertext: b64
            .decode(
                metadata
                    .get("group_access_token_enc_ciphertext")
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
        .expect("decrypt GAT");
    assert_eq!(
        String::from_utf8(plain).unwrap(),
        "good-gat",
        "GAT decrypts back"
    );
    assert_eq!(
        metadata.get("webhook_scope").and_then(|v| v.as_str()),
        Some("project"),
        "Free-tier fallback sets webhook_scope=project"
    );

    serve.abort();
}

// ---------------------------------------------------------------------------
// Test 4: Project Flow A (token bind)
// ---------------------------------------------------------------------------

/// `gitlab_project_flow_a_token_bind` — `/connect <token>` in a Note
/// Hook writes a `chat_project_bindings` row.
#[tokio::test(flavor = "multi_thread")]
async fn gitlab_project_flow_a_token_bind() {
    let _ = tracing_subscriber::fmt::try_init();

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: ":memory:".to_string(),
        // Tests point the install at a loopback wiremock; relax the
        // SSRF guard so the install endpoint accepts it.
        allow_insecure_platform_urls: true,
        ..ServerConfig::default()
    };
    let mut state =
        DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();

    let install_id = seed_gitlab_install(
        state.channel_store.as_ref(),
        state.chat_org_installs.as_ref(),
        WEBHOOK_SECRET,
        "https://gitlab.example.com",
        ORG_USERNAME,
        serde_json::json!({}),
    )
    .await;
    state
        .chat_bindings
        .upsert(
            "gitlab",
            &HUMAN_COMMENTER_ID.to_string(),
            HUMAN_COMMENTER,
            DEFAULT_TENANT_ID,
            DEFAULT_TENANT_ID,
        )
        .await
        .expect("user binding");

    let mock_client = Arc::new(MockGitLabApiClient::new());
    let dispatcher = ScriptedGitLabDispatcher::new("agent reply");
    state.gitlab_dispatcher = Some(dispatcher.clone());
    state.gitlab_api_per_row = Some(Arc::new(SingleGitLabClientResolver {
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
            "network": "gitlab",
            "workspace_id": WORKSPACE_ID,
            "platform_project_id": PROJECT_ID.to_string(),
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
        "instructions populated for gitlab network"
    );

    // (2) POST a Note Hook with `/connect <token>`.
    let envelope = note_hook_envelope(
        &format!("/connect {token}"),
        HUMAN_COMMENTER,
        HUMAN_COMMENTER_ID,
    );
    let body_bytes = serde_json::to_vec(&envelope).expect("serialize");
    let now = chrono::Utc::now().timestamp();
    let sig = sign_for_test(&body_bytes, now);
    let delivery_id = "30000000-aaaa-4000-8000-000000000001";

    let url = hook_url(addr, install_id);
    let resp = http
        .post(&url)
        .header(GITLAB_SIGNATURE_HEADER, &sig)
        .header(GITLAB_DELIVERY_HEADER, delivery_id)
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
        if let Some(b) = project_store
            .get_active("gitlab", &PROJECT_ID.to_string())
            .await
            .expect("query")
        {
            binding = Some(b);
            break;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    let binding = binding.expect("project binding inserted");
    assert_eq!(binding.workspace_id, WORKSPACE_ID);
    assert_eq!(binding.org_id, DEFAULT_TENANT_ID);
    assert_eq!(binding.platform_project_id, PROJECT_ID.to_string());

    // The bot posts a confirmation note.
    let outbox = mock_client.outbox();
    assert!(
        !outbox.is_empty(),
        "bot posted a confirmation note after Flow A binding"
    );
    let call = outbox.last().expect("at least one call");
    assert!(
        call.body.contains(WORKSPACE_ID),
        "confirmation mentions the workspace id; got: {}",
        call.body
    );

    // (3) A subsequent inbound routes through the dispatcher now.
    let follow = note_hook_envelope("@ah-bot follow up", "bob", 9999);
    let body_bytes = serde_json::to_vec(&follow).expect("serialize");
    let now = chrono::Utc::now().timestamp();
    let sig = sign_for_test(&body_bytes, now);
    let resp = http
        .post(&url)
        .header(GITLAB_SIGNATURE_HEADER, &sig)
        .header(
            GITLAB_DELIVERY_HEADER,
            "30000000-aaaa-4000-8000-000000000002",
        )
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body_bytes)
        .send()
        .await
        .expect("post follow-up");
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
        "dispatcher invoked for the follow-up note after Flow A binding"
    );

    serve.abort();
}

// ---------------------------------------------------------------------------
// Test 5: Project Flow B (workspace picker)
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

/// `gitlab_project_flow_b_workspace_picker` — bare `/connect`
/// opens a workspace picker (rendered as a numbered list).  A
/// follow-up `/connect 1` writes the binding.
#[tokio::test(flavor = "multi_thread")]
async fn gitlab_project_flow_b_workspace_picker() {
    let _ = tracing_subscriber::fmt::try_init();

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: ":memory:".to_string(),
        // Tests point the install at a loopback wiremock; relax the
        // SSRF guard so the install endpoint accepts it.
        allow_insecure_platform_urls: true,
        ..ServerConfig::default()
    };
    let mut state =
        DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();

    let install_id = seed_gitlab_install(
        state.channel_store.as_ref(),
        state.chat_org_installs.as_ref(),
        WEBHOOK_SECRET,
        "https://gitlab.example.com",
        ORG_USERNAME,
        serde_json::json!({}),
    )
    .await;
    state
        .chat_bindings
        .upsert(
            "gitlab",
            &HUMAN_COMMENTER_ID.to_string(),
            HUMAN_COMMENTER,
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

    let mock_client = Arc::new(MockGitLabApiClient::new());
    state.gitlab_api_per_row = Some(Arc::new(SingleGitLabClientResolver {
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
    let url = hook_url(addr, install_id);

    // (1) Post bare `@bot /connect`.
    let envelope = note_hook_envelope("@ah-bot /connect", HUMAN_COMMENTER, HUMAN_COMMENTER_ID);
    let body_bytes = serde_json::to_vec(&envelope).expect("serialize");
    let now = chrono::Utc::now().timestamp();
    let sig = sign_for_test(&body_bytes, now);
    let resp = http
        .post(&url)
        .header(GITLAB_SIGNATURE_HEADER, &sig)
        .header(
            GITLAB_DELIVERY_HEADER,
            "40000000-aaaa-4000-8000-000000000001",
        )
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
    assert_eq!(outbox.len(), 1, "picker reply posted");
    let call = &outbox[0];
    assert!(
        call.body.contains("acme/web") && call.body.contains("acme/infra"),
        "picker lists both workspaces; got: {}",
        call.body
    );
    assert!(
        call.body.contains("1.") && call.body.contains("2."),
        "picker body is numbered; got: {}",
        call.body
    );

    // (2) Follow-up `/connect 2`.
    let envelope = note_hook_envelope("/connect 2", HUMAN_COMMENTER, HUMAN_COMMENTER_ID);
    let body_bytes = serde_json::to_vec(&envelope).expect("serialize");
    let now = chrono::Utc::now().timestamp();
    let sig = sign_for_test(&body_bytes, now);
    let resp = http
        .post(&url)
        .header(GITLAB_SIGNATURE_HEADER, &sig)
        .header(
            GITLAB_DELIVERY_HEADER,
            "40000000-aaaa-4000-8000-000000000002",
        )
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body_bytes)
        .send()
        .await
        .expect("post pick webhook");
    assert_eq!(resp.status().as_u16(), 200, "picker selection 200s");

    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let mut binding = None;
    while std::time::Instant::now() < deadline {
        if let Some(b) = project_store
            .get_active("gitlab", &PROJECT_ID.to_string())
            .await
            .expect("query")
        {
            binding = Some(b);
            break;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    let binding = binding.expect("binding inserted after picker selection");
    assert_eq!(binding.workspace_id, "ws-2");

    serve.abort();
}

// ---------------------------------------------------------------------------
// Test 6: Group-level webhook registration
// ---------------------------------------------------------------------------

/// `gitlab_group_level_webhook_registration` — Premium+ install
/// records `webhook_scope=group`; Free-tier install (403/404)
/// records `webhook_scope=project`.
#[tokio::test(flavor = "multi_thread")]
async fn gitlab_group_level_webhook_registration() {
    let _ = tracing_subscriber::fmt::try_init();

    // Premium tenant: groups/hooks returns 201 (success).
    let premium_mock = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v4/user"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": 1,
            "username": "premium-admin",
        })))
        .mount(&premium_mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v4/groups/premium-admin/hooks"))
        .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
            "id": 555,
            "url": "https://example.test/webhook",
        })))
        .mount(&premium_mock)
        .await;

    // Free-tier tenant: groups/hooks returns 403.
    let free_mock = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v4/user"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": 2,
            "username": "free-admin",
        })))
        .mount(&free_mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v4/groups/free-admin/hooks"))
        .respond_with(ResponseTemplate::new(403))
        .mount(&free_mock)
        .await;

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: ":memory:".to_string(),
        // Tests point the install at a loopback wiremock; relax the
        // SSRF guard so the install endpoint accepts it.
        allow_insecure_platform_urls: true,
        ..ServerConfig::default()
    };
    let state = DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();

    // Seed two installs (one per tier).
    seed_gitlab_install(
        state.channel_store.as_ref(),
        state.chat_org_installs.as_ref(),
        "wh-premium",
        &premium_mock.uri(),
        "premium-admin",
        serde_json::json!({}),
    )
    .await;
    seed_gitlab_install(
        state.channel_store.as_ref(),
        state.chat_org_installs.as_ref(),
        "wh-free",
        &free_mock.uri(),
        "free-admin",
        serde_json::json!({}),
    )
    .await;

    let installs = state.chat_org_installs.clone();
    let all = installs
        .list_active_for_tenant("gitlab", DEFAULT_TENANT_ID)
        .await
        .expect("list");
    let premium_id = all
        .iter()
        .find(|i| i.platform_org_id == "premium-admin")
        .expect("premium row")
        .id;
    let free_id = all.iter().find(|i| i.platform_org_id == "free-admin").expect("free row").id;

    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let addr = bound.local_addr();
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    let http = reqwest::Client::new();
    let url = format!("http://{addr}/api/v1/chat/gitlab/install/gat");

    // Premium GAT post → group webhook succeeds.
    let resp = http
        .post(&url)
        .json(&serde_json::json!({
            "install_id": premium_id,
            "group_access_token": "premium-gat",
        }))
        .send()
        .await
        .expect("POST premium gat");
    assert_eq!(resp.status().as_u16(), 200);
    let body: serde_json::Value = resp.json().await.expect("json");
    assert_eq!(
        body.get("group_webhook_registered").and_then(|v| v.as_bool()),
        Some(true),
        "Premium+ install registers a group webhook"
    );
    let premium_row = installs.get_by_id(premium_id).await.expect("get").expect("row");
    assert_eq!(
        premium_row.metadata_json().get("webhook_scope").and_then(|v| v.as_str()),
        Some("group")
    );
    // The hook is registered at the per-install URL, which names the install
    // beside its routing secret (External-Conversation-Routing.md "Webhook
    // receivers"), so a delivery resolves its install before any
    // organization is known.
    let registered: Vec<serde_json::Value> = premium_mock
        .received_requests()
        .await
        .expect("recorded requests")
        .iter()
        .filter(|request| request.url.path() == "/api/v4/groups/premium-admin/hooks")
        .map(|request| request.body_json().expect("hook body"))
        .collect();
    assert_eq!(
        registered.iter().map(|hook| hook["url"].clone()).collect::<Vec<_>>(),
        vec![serde_json::json!(format!(
            "https://example.test/api/v1/chat/gitlab/webhook/{premium_id}/wh-premium"
        ))],
        "the group hook names the install and its routing secret"
    );

    // Free GAT post → group webhook falls back to project.
    let resp = http
        .post(&url)
        .json(&serde_json::json!({
            "install_id": free_id,
            "group_access_token": "free-gat",
        }))
        .send()
        .await
        .expect("POST free gat");
    assert_eq!(resp.status().as_u16(), 200);
    let body: serde_json::Value = resp.json().await.expect("json");
    assert_eq!(
        body.get("group_webhook_registered").and_then(|v| v.as_bool()),
        Some(false),
        "Free-tier install falls back to per-project webhooks"
    );
    let free_row = installs.get_by_id(free_id).await.expect("get").expect("row");
    assert_eq!(
        free_row.metadata_json().get("webhook_scope").and_then(|v| v.as_str()),
        Some("project")
    );

    serve.abort();
}

// ---------------------------------------------------------------------------
// Test 7: project_update (project rename)
// ---------------------------------------------------------------------------

/// `gitlab_project_renamed` — `project_update` (or system-hook
/// `project_rename`) event updates `chat_project_bindings.platform_project_path`;
/// numeric `platform_project_id` unchanged.
#[tokio::test(flavor = "multi_thread")]
async fn gitlab_project_renamed() {
    let _ = tracing_subscriber::fmt::try_init();

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: ":memory:".to_string(),
        // Tests point the install at a loopback wiremock; relax the
        // SSRF guard so the install endpoint accepts it.
        allow_insecure_platform_urls: true,
        ..ServerConfig::default()
    };
    let state = DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();

    let install_id = seed_gitlab_install(
        state.channel_store.as_ref(),
        state.chat_org_installs.as_ref(),
        WEBHOOK_SECRET,
        "https://gitlab.example.com",
        ORG_USERNAME,
        serde_json::json!({}),
    )
    .await;
    seed_project_binding(
        state.chat_project_bindings.as_ref(),
        PROJECT_ID,
        PROJECT_PATH,
        WORKSPACE_ID,
    )
    .await;
    let project_store = state.chat_project_bindings.clone();

    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let addr = bound.local_addr();
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    let http = reqwest::Client::new();

    let envelope = serde_json::json!({
        "object_kind": "project_update",
        "event_name": "project_update",
        "project": {
            "id": PROJECT_ID,
            "path_with_namespace": "acme/renamed-demo",
        },
    });
    let body_bytes = serde_json::to_vec(&envelope).expect("serialize");
    let now = chrono::Utc::now().timestamp();
    let sig = sign_for_test(&body_bytes, now);
    let delivery_id = "50000000-aaaa-4000-8000-000000000001";

    let url = hook_url(addr, install_id);
    let resp = http
        .post(&url)
        .header(GITLAB_SIGNATURE_HEADER, &sig)
        .header(GITLAB_DELIVERY_HEADER, delivery_id)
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
            .get_active("gitlab", &PROJECT_ID.to_string())
            .await
            .expect("query")
            .expect("binding");
        if binding.platform_project_path.as_deref() == Some("acme/renamed-demo") {
            updated = true;
            assert_eq!(binding.platform_project_id, PROJECT_ID.to_string());
            break;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    assert!(updated, "binding path updated to acme/renamed-demo");

    serve.abort();
}

// ---------------------------------------------------------------------------
// Test 8: Epic note routing
// ---------------------------------------------------------------------------

/// `gitlab_epic_note_routing` — Note Hook with `noteable_type=Epic`
/// routes via `install_metadata.epic_workspace_id` and fetches the
/// epic via `/groups/{id}/epics/{epic_iid}` (no project binding
/// needed).
#[tokio::test(flavor = "multi_thread")]
async fn gitlab_epic_note_routing() {
    let _ = tracing_subscriber::fmt::try_init();

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: ":memory:".to_string(),
        // Tests point the install at a loopback wiremock; relax the
        // SSRF guard so the install endpoint accepts it.
        allow_insecure_platform_urls: true,
        ..ServerConfig::default()
    };
    let mut state =
        DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();

    let install_id = seed_gitlab_install(
        state.channel_store.as_ref(),
        state.chat_org_installs.as_ref(),
        WEBHOOK_SECRET,
        "https://gitlab.example.com",
        ORG_USERNAME,
        serde_json::json!({ "epic_workspace_id": "W-epic-default" }),
    )
    .await;

    let mock_client = Arc::new(MockGitLabApiClient::new());
    let dispatcher = ScriptedGitLabDispatcher::new("epic agent reply");
    state.gitlab_dispatcher = Some(dispatcher.clone());
    state.gitlab_api_per_row = Some(Arc::new(SingleGitLabClientResolver {
        client: mock_client.clone(),
    }));

    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let addr = bound.local_addr();
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    let envelope = serde_json::json!({
        "object_kind": "note",
        "event_type": "note",
        "user": {
            "id": HUMAN_COMMENTER_ID,
            "username": HUMAN_COMMENTER,
            "name": "Alice Author",
        },
        "group": {
            "id": GROUP_ID,
            "path": "acme",
        },
        "object_attributes": {
            "id": 777_001,
            "noteable_type": "Epic",
            "noteable_id": EPIC_IID,
            "note": "@ah-bot please review this epic",
            "created_at": "2026-06-04 00:00:00 UTC",
        },
        "epic": {
            "id": 9_001,
            "iid": EPIC_IID,
            "title": "scripted epic",
        },
    });
    let body_bytes = serde_json::to_vec(&envelope).expect("serialize");
    let now = chrono::Utc::now().timestamp();
    let sig = sign_for_test(&body_bytes, now);

    let url = hook_url(addr, install_id);
    let http = reqwest::Client::new();
    let resp = http
        .post(&url)
        .header(GITLAB_SIGNATURE_HEADER, &sig)
        .header(
            GITLAB_DELIVERY_HEADER,
            "60000000-aaaa-4000-8000-000000000001",
        )
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body_bytes)
        .send()
        .await
        .expect("post epic webhook");
    assert_eq!(resp.status().as_u16(), 200);

    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        if !dispatcher.seen().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }

    let seen = dispatcher.seen();
    assert_eq!(seen.len(), 1, "dispatcher invoked once for the epic event");
    let (_install, parsed) = &seen[0];
    assert_eq!(
        parsed.thread_kind,
        ah_bot_manager::adapters::gitlab::events::GitLabThreadKind::Epic
    );
    assert_eq!(parsed.thread_iid, EPIC_IID);
    assert_eq!(parsed.group_id, GROUP_ID);

    let outbox = mock_client.outbox();
    assert_eq!(outbox.len(), 1, "epic reply was posted");
    let call = &outbox[0];
    assert_eq!(call.kind, GitLabIssuableKind::Epic);
    assert_eq!(call.issuable_iid, EPIC_IID);
    // The mock client splits owner id by kind: epics land in `group_id`,
    // issues/MRs in `project_id`.  Verify the epic surfaced under group.
    assert_eq!(
        call.group_id, GROUP_ID,
        "epic outbound uses group_id as owner"
    );
    assert_eq!(call.project_id, 0, "epic outbound has no project_id");

    serve.abort();
}

// ---------------------------------------------------------------------------
// Security: dedup write must follow signature verification
// ---------------------------------------------------------------------------

/// `gitlab_dedup_after_signature_verify` — a delivery whose signature
/// does NOT verify must not create a `chat_webhook_deliveries` row.
/// Otherwise a caller who only knows the URL secret could pre-insert a
/// chosen `webhook-id` to suppress (200-dedup, no dispatch) a later
/// LEGITIMATE delivery carrying the same id.  After the fix, the
/// unsigned attempt is rejected (401) with no dedup row, and a
/// subsequent correctly-signed delivery with the same id is still
/// dispatched.
#[tokio::test(flavor = "multi_thread")]
async fn gitlab_dedup_after_signature_verify() {
    let _ = tracing_subscriber::fmt::try_init();

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: ":memory:".to_string(),
        allow_insecure_platform_urls: true,
        ..ServerConfig::default()
    };
    let mut state =
        DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();

    let install_id = seed_gitlab_install(
        state.channel_store.as_ref(),
        state.chat_org_installs.as_ref(),
        WEBHOOK_SECRET,
        "https://gitlab.example.com",
        ORG_USERNAME,
        serde_json::json!({}),
    )
    .await;

    // Bind the project so a verified delivery actually dispatches.
    seed_project_binding(
        state.chat_project_bindings.as_ref(),
        PROJECT_ID,
        PROJECT_PATH,
        WORKSPACE_ID,
    )
    .await;

    let mock_client = Arc::new(MockGitLabApiClient::new());
    let dispatcher = ScriptedGitLabDispatcher::new("agent reply");
    state.gitlab_dispatcher = Some(dispatcher.clone());
    state.gitlab_api_per_row = Some(Arc::new(SingleGitLabClientResolver {
        client: mock_client.clone(),
    }));
    let deliveries = state.chat_webhook_deliveries.clone();

    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let addr = bound.local_addr();
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    let http = reqwest::Client::new();
    let url = hook_url(addr, install_id);
    let delivery_id = "40000000-bbbb-4000-8000-00000000dedup";

    // (1) Attacker-controlled, INVALID-signature delivery with a chosen
    // delivery id.  Must be rejected and must NOT create a dedup row.
    let envelope = note_hook_envelope("@ah-bot hi", "mallory", 6_6_6);
    let body_bytes = serde_json::to_vec(&envelope).expect("serialize");
    let resp = http
        .post(&url)
        .header(GITLAB_SIGNATURE_HEADER, "not-a-valid-signature")
        .header(GITLAB_DELIVERY_HEADER, delivery_id)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body_bytes)
        .send()
        .await
        .expect("post unsigned");
    assert_eq!(
        resp.status().as_u16(),
        401,
        "invalid signature must be rejected"
    );
    assert!(
        !deliveries.exists(delivery_id).await.expect("exists check"),
        "an unverified delivery must NOT create a dedup row"
    );

    // (2) Legitimate, correctly-signed delivery with the SAME id is
    // still processed (not pre-suppressed by the attacker's attempt).
    let envelope = note_hook_envelope("@ah-bot real", "alice", HUMAN_COMMENTER_ID);
    let body_bytes = serde_json::to_vec(&envelope).expect("serialize");
    let now = chrono::Utc::now().timestamp();
    let sig = sign_for_test(&body_bytes, now);
    let resp = http
        .post(&url)
        .header(GITLAB_SIGNATURE_HEADER, &sig)
        .header(GITLAB_DELIVERY_HEADER, delivery_id)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body_bytes)
        .send()
        .await
        .expect("post signed");
    assert_eq!(
        resp.status().as_u16(),
        200,
        "legitimate signed delivery with the same id must still be accepted"
    );
    assert!(
        deliveries.exists(delivery_id).await.expect("exists check"),
        "the verified delivery records its dedup row"
    );

    // The verified delivery dispatched to the scripted dispatcher.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        if !dispatcher.seen().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    assert!(
        !dispatcher.seen().is_empty(),
        "the legitimate delivery must reach the dispatcher"
    );

    serve.abort();
}
