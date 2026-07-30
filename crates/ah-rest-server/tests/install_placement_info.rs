// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Phase E.2 integration tests for the
//! `GET /api/v1/chat-installs/{install_id}/placement-info` REST
//! endpoint.
//!
//! The endpoint resolves the bound adapter manifest's
//! `capabilities.required_executor_features`, queries the
//! [`ExecutorPlacementMatcher`] against the live `executor_features`
//! table, and returns the typed [`InstallPlacement`] shape.
//!
//! Tests pinned by E.2:
//!
//! * `placement_info_rest_endpoint_returns_200_with_candidates` —
//!   full HTTP round trip with a registered manifest that requires
//!   `browser.automation@>=1.0` plus an enrolled executor that
//!   advertises it.
//! * `placement_info_rest_endpoint_404_unknown_install` — unknown
//!   install id returns 404 with the structured error body.

use std::collections::BTreeMap;
use std::fs;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ah_ampa_manifest::AdapterManifest;
use ah_bot_manager::{CreateChannelParams, CreateOrgInstallParams};
use ah_domain_types::executor_features::{
    FeatureDescriptor, FeatureHealth, FeatureName, FeatureScope,
};
use ah_local_db::{DEFAULT_TENANT_ID, ExecutorFeaturesStore, TenantContext, TenantId};
use ah_rest_server::{
    BoundServer, DeploymentMode, Server, ServerConfig, mock_dependencies::MockServerDependencies,
    state::AppState,
};
use jsonwebtoken::{EncodingKey, Header, encode};
use reqwest::Client;
use serde::Serialize;
use serial_test::serial;
use tokio::task::JoinHandle;

const TEST_CHANNEL_TYPE: &str = "ampa-test-ui";
const TEST_JWT_SECRET: &str = "test-secret-key-for-jwt-signing-do-not-use-in-production";

#[derive(Debug, Serialize)]
struct Claims {
    sub: String,
    exp: usize,
    org_id: Option<String>,
    project_id: Option<String>,
    roles: Vec<String>,
}

fn write_test_log(name: &str, body: &str) -> PathBuf {
    let workspace_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("ah-rest-server must live under crates");
    let target_dir = std::env::var_os("CARGO_TARGET_DIR")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .map(|path| {
            if path.is_absolute() {
                path
            } else {
                workspace_root.join(path)
            }
        })
        .unwrap_or_else(|| workspace_root.join("target"));
    let log_dir = target_dir.join("test-logs/install-placement-info");
    fs::create_dir_all(&log_dir)
        .unwrap_or_else(|error| panic!("create {}: {error}", log_dir.display()));
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock must be after the Unix epoch")
        .as_nanos();
    let log = log_dir.join(format!("{name}-{}-{unique}.log", std::process::id()));
    fs::write(&log, body).unwrap_or_else(|error| panic!("write {}: {error}", log.display()));
    log
}

fn log_context(log: &Path) -> String {
    let size = fs::metadata(log).map(|metadata| metadata.len()).unwrap_or(0);
    format!("log={} ({size} bytes)", log.display())
}

fn create_jwt_token(org_id: &str) -> String {
    let claims = Claims {
        sub: "placement-info-test-user".to_string(),
        exp: (chrono::Utc::now() + chrono::Duration::hours(1)).timestamp() as usize,
        org_id: Some(org_id.to_string()),
        project_id: None,
        roles: vec!["user".to_string()],
    };

    encode(
        &Header::default(),
        &claims,
        &EncodingKey::from_secret(TEST_JWT_SECRET.as_bytes()),
    )
    .expect("encode JWT")
}

fn descriptor_for(
    name: &str,
    version: &str,
    attrs: Vec<(&str, serde_json::Value)>,
    scope: FeatureScope,
    health: FeatureHealth,
) -> FeatureDescriptor {
    let mut bag = BTreeMap::new();
    for (k, v) in attrs {
        bag.insert(k.to_string(), v);
    }
    FeatureDescriptor {
        name: FeatureName::new(name).expect("valid feature name"),
        version: version.to_string(),
        attributes: bag,
        scope,
        health,
    }
}

/// Build a UI-automation manifest that requires
/// `browser.automation@>=1.0`.  Mirrors the
/// `tests/fixtures/mastodon_ui_v1_1.json` wire shape from
/// `ah-ampa-manifest`.
fn make_browser_automation_manifest() -> AdapterManifest {
    let manifest_json = serde_json::json!({
        "schema_version": "ampa-manifest/v1.1",
        "name": "ampa-test-ui",
        "channel_type": TEST_CHANNEL_TYPE,
        "version": "1.0.0",
        "protocol_versions": [1, 1.1],
        "binary": "/usr/bin/ampa-test-ui",
        "args": ["serve", "--stdio"],
        "transport": { "kind": "stdio_json_rpc", "framing": "newline_delimited" },
        "capabilities": {
            "conversation_unit": "sliding_window",
            "body_format": "plain_text",
            "mention_resolution": { "kind": "addressed" },
            "auth_model": { "kind": "credentials" },
            "webhook_signature_scheme": { "kind": "none" },
            "recommended_inbound_transport": "gateway_ws",
            "attention_capability": { "kind": "full_read_act_on_mention" },
            "supports_threading": "flat_replies",
            "supports_attachments": false,
            "adapter_class": "ui_automation",
            "required_executor_features": [
                {
                    "name": "browser.automation",
                    "version_req": ">=1.0",
                    "attribute_constraints": [],
                    "scope_required": null
                }
            ],
            "requires_browser_profile": true,
            "requires_desktop_session": false,
            "requires_human_bootstrap": true,
            "may_request_human_attention": true,
            "session_persistence": "cookies_in_profile",
            "expected_volume": "low_marketing",
            "terms_of_service_url": "https://example.org/tos"
        },
        "install_form_schema": { "fields": [] },
        "custom_tools": [],
        "common_tools_opt_in": [],
        "security": {
            "sandbox": "vm_required",
            "filesystem_access": "configured_paths",
            "network_access": "outbound_only"
        },
        "process_lifecycle": {
            "per_install_session": true,
            "max_concurrent_sessions": 1,
            "respawn_policy": "on_crash"
        },
        "minimum_host_version": "0.1.0"
    });
    let (manifest, _warnings) =
        AdapterManifest::parse_json_str(&manifest_json.to_string()).expect("parse manifest");
    manifest
}

/// Spawn a fresh test server.  The `seed` closure receives the
/// `AppState` so the test can populate `executor_features`,
/// register a manifest, and create a `chat_org_installs` row before
/// the server starts handling requests.
async fn spawn_test_server<F, Fut>(seed: F) -> (String, JoinHandle<()>, i64)
where
    F: FnOnce(AppState) -> Fut,
    Fut: std::future::Future<Output = i64>,
{
    spawn_test_server_with_config(
        ServerConfig {
            deployment_mode: DeploymentMode::SingleUser,
            enable_cors: true,
            ..Default::default()
        },
        seed,
    )
    .await
}

async fn spawn_test_server_with_config<F, Fut>(
    config: ServerConfig,
    seed: F,
) -> (String, JoinHandle<()>, i64)
where
    F: FnOnce(AppState) -> Fut,
    Fut: std::future::Future<Output = i64>,
{
    let (bind, bound, install_id) = bind_test_server_with_config(config, seed).await;
    let handle = tokio::spawn(async move {
        bound.serve().await.expect("server run");
    });
    wait_for_health(&bind).await;
    (bind, handle, install_id)
}

async fn bind_test_server_with_config<F, Fut>(
    mut config: ServerConfig,
    seed: F,
) -> (String, BoundServer, i64)
where
    F: FnOnce(AppState) -> Fut,
    Fut: std::future::Future<Output = i64>,
{
    config.bind_addr = "127.0.0.1:0".parse().expect("test bind address");

    let deps = MockServerDependencies::new(config.clone()).await.expect("mock deps");
    let state = deps.into_state();
    let install_id = seed(state.clone()).await;

    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind server");
    let bind = format!("http://{}", bound.local_addr());
    (bind, bound, install_id)
}

async fn wait_for_health(base_url: &str) {
    let client = Client::new();
    let healthz = format!("{}/api/v1/healthz", base_url);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(response) = client.get(&healthz).send().await {
            if response.status().is_success() {
                return;
            }
        }
        if tokio::time::Instant::now() > deadline {
            panic!("test server did not become healthy at {}", healthz);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test]
#[serial(api_test)]
async fn placement_info_fixture_reserves_ephemeral_listener_before_serve() {
    let (base_url, bound, _) = bind_test_server_with_config(
        ServerConfig {
            deployment_mode: DeploymentMode::SingleUser,
            enable_cors: true,
            ..Default::default()
        },
        |_state| async move { 0 },
    )
    .await;
    let addr = bound.local_addr();
    let competing_bind = TcpListener::bind(addr);
    let outcome = match &competing_bind {
        Ok(_) => "unexpected competing bind success".to_string(),
        Err(error) => format!("{:?}: {error}", error.kind()),
    };
    let log = write_test_log(
        "listener-reservation",
        &format!("base_url={base_url}\naddress={addr}\ncompeting_bind={outcome}\n"),
    );

    let error = match competing_bind {
        Ok(listener) => {
            drop(listener);
            panic!(
                "test fixture released its ephemeral listener before serve; {}",
                log_context(&log)
            );
        }
        Err(error) => error,
    };
    assert_eq!(
        error.kind(),
        std::io::ErrorKind::AddrInUse,
        "competing bind must fail because BoundServer owns the listener; {}",
        log_context(&log)
    );
    assert_eq!(
        base_url,
        format!("http://{addr}"),
        "fixture URL must expose BoundServer's actual address; {}",
        log_context(&log)
    );
}

/// E.2 verification entry `placement_info_rest_endpoint_returns_200_with_candidates`:
///
/// Register a manifest under `ampa-test-ui` requiring
/// `browser.automation@>=1.0`; enroll one executor that advertises
/// `browser.automation@1.5.0`; create a `chat_org_installs` row
/// pointing at the manifest; GET the placement-info endpoint;
/// assert 200 + candidate list with the matching executor.
#[tokio::test]
#[serial(api_test)]
async fn placement_info_rest_endpoint_returns_200_with_candidates() {
    let (base_url, handle, install_id) = spawn_test_server(|state| async move {
        // Enroll an executor advertising browser.automation@1.5.0.
        let efs = ExecutorFeaturesStore::new(state.db.pool());
        efs.replace_features(
            "executor-with-browser",
            &[descriptor_for(
                "browser.automation",
                "1.5.0",
                vec![],
                FeatureScope::SystemWide,
                FeatureHealth::Available,
            )],
        )
        .await
        .expect("replace features");

        // Register the manifest under `ampa-test-ui`.
        let manifest = make_browser_automation_manifest();
        state.ampa_manifest_store.register(manifest);

        // Create a `channels` row + matching `chat_org_installs` row
        // bound to `ampa-test-ui`.
        let tenant = ah_local_db::TenantContext::default();
        let channel = state
            .channel_store
            .create(
                &tenant,
                &CreateChannelParams {
                    channel_type: TEST_CHANNEL_TYPE.to_string(),
                    chat_id: None,
                    token: Some("test-token".to_string()),
                    agent: None,
                    workspace_path: None,
                    model: None,
                    config: std::collections::HashMap::new(),
                    purpose: None,
                    transport: None,
                    production: false,
                    id: None,
                },
            )
            .await
            .expect("create channels row");
        let install = state
            .chat_org_installs
            .create(CreateOrgInstallParams {
                channel_id: channel.record.id.clone(),
                channel_type: TEST_CHANNEL_TYPE.to_string(),
                platform_org_id: "test-org".to_string(),
                platform_base_url: None,
                access_token_enc: b"test-token".to_vec(),
                org_id: DEFAULT_TENANT_ID.to_string(),
                installed_by_ah_user_id: "installer".to_string(),
                install_metadata: None,
                enterprise_id: None,
            })
            .await
            .expect("create install row");
        install.id
    })
    .await;

    let client = Client::new();
    let response = client
        .get(format!(
            "{}/api/v1/chat-installs/{}/placement-info",
            base_url, install_id
        ))
        .send()
        .await
        .expect("request");

    let status = response.status().as_u16();
    let body: serde_json::Value = response.json().await.expect("json body");
    assert_eq!(
        status,
        200,
        "expected 200 OK, got {} with body {}",
        status,
        serde_json::to_string_pretty(&body).unwrap()
    );

    assert_eq!(
        body.get("install_id").and_then(|v| v.as_i64()),
        Some(install_id)
    );
    assert_eq!(
        body.get("channel_type").and_then(|v| v.as_str()),
        Some(TEST_CHANNEL_TYPE)
    );
    assert_eq!(
        body.get("manifest_registered").and_then(|v| v.as_bool()),
        Some(true)
    );
    let required = body
        .get("required_features")
        .and_then(|v| v.as_array())
        .expect("required_features present");
    assert_eq!(required.len(), 1);
    assert_eq!(
        required[0].get("name").and_then(|v| v.as_str()),
        Some("browser.automation")
    );

    let candidates = body.get("candidates").and_then(|v| v.as_array()).expect("candidates array");
    assert_eq!(candidates.len(), 1);
    assert_eq!(
        candidates[0].get("executor_id").and_then(|v| v.as_str()),
        Some("executor-with-browser")
    );

    handle.abort();
}

/// E.2 verification entry `placement_info_rest_endpoint_404_unknown_install`:
///
/// Unknown install id returns 404 with the structured error body.
#[tokio::test]
#[serial(api_test)]
async fn placement_info_rest_endpoint_404_unknown_install() {
    let (base_url, handle, _) = spawn_test_server(|_state| async move { 0 }).await;

    let client = Client::new();
    let response = client
        .get(format!(
            "{}/api/v1/chat-installs/{}/placement-info",
            base_url, 99999
        ))
        .send()
        .await
        .expect("request");

    let status = response.status().as_u16();
    let body: serde_json::Value = response.json().await.expect("json body");
    assert_eq!(
        status, 404,
        "expected 404, got {} with body {}",
        status, body
    );
    assert_eq!(
        body.get("error").and_then(|v| v.as_str()),
        Some("install_not_found")
    );
    assert_eq!(body.get("install_id").and_then(|v| v.as_i64()), Some(99999));

    handle.abort();
}

/// E.2 extension: when the install exists AND requires features that
/// no enrolled executor satisfies, the endpoint returns 422 with the
/// typed unmet report.
#[tokio::test]
#[serial(api_test)]
async fn placement_info_rest_endpoint_422_unsatisfiable() {
    let (base_url, handle, install_id) = spawn_test_server(|state| async move {
        // Enroll an executor advertising ONLY os.linux — no browser.
        let efs = ExecutorFeaturesStore::new(state.db.pool());
        efs.replace_features(
            "executor-no-browser",
            &[descriptor_for(
                "os.linux",
                "1.0.0",
                vec![],
                FeatureScope::SystemWide,
                FeatureHealth::Available,
            )],
        )
        .await
        .expect("replace features");

        // Register the browser-requiring manifest.
        state.ampa_manifest_store.register(make_browser_automation_manifest());

        let tenant = ah_local_db::TenantContext::default();
        let channel = state
            .channel_store
            .create(
                &tenant,
                &CreateChannelParams {
                    channel_type: TEST_CHANNEL_TYPE.to_string(),
                    chat_id: None,
                    token: Some("test-token".to_string()),
                    agent: None,
                    workspace_path: None,
                    model: None,
                    config: std::collections::HashMap::new(),
                    purpose: None,
                    transport: None,
                    production: false,
                    id: None,
                },
            )
            .await
            .expect("create channels row");
        let install = state
            .chat_org_installs
            .create(CreateOrgInstallParams {
                channel_id: channel.record.id.clone(),
                channel_type: TEST_CHANNEL_TYPE.to_string(),
                platform_org_id: "test-org-unsat".to_string(),
                platform_base_url: None,
                access_token_enc: b"test-token".to_vec(),
                org_id: DEFAULT_TENANT_ID.to_string(),
                installed_by_ah_user_id: "installer".to_string(),
                install_metadata: None,
                enterprise_id: None,
            })
            .await
            .expect("create install row");
        install.id
    })
    .await;

    let client = Client::new();
    let response = client
        .get(format!(
            "{}/api/v1/chat-installs/{}/placement-info",
            base_url, install_id
        ))
        .send()
        .await
        .expect("request");

    let status = response.status().as_u16();
    let body: serde_json::Value = response.json().await.expect("json body");
    assert_eq!(
        status, 422,
        "expected 422, got {} with body {}",
        status, body
    );
    let candidates = body.get("candidates").and_then(|v| v.as_array()).expect("candidates");
    assert!(candidates.is_empty(), "no candidates");
    // The typed unmet report still lists the executor with its
    // typed failure kind.
    let report = body
        .get("unmet_report")
        .and_then(|v| v.as_object())
        .expect("unmet_report present");
    let executors = report.get("executors").and_then(|v| v.as_array()).expect("report executors");
    assert_eq!(executors.len(), 1);
    let exec = &executors[0];
    assert_eq!(
        exec.get("executor_id").and_then(|v| v.as_str()),
        Some("executor-no-browser")
    );
    let unmet = exec.get("unmet").and_then(|v| v.as_array()).expect("unmet array");
    assert_eq!(unmet.len(), 1);
    assert_eq!(
        unmet[0].get("feature_name").and_then(|v| v.as_str()),
        Some("browser.automation")
    );
    // Typed: kind is itself an internally-tagged enum object
    // ({"kind": "not_advertised"} for the NotAdvertised variant).
    let kind_obj = unmet[0].get("kind").expect("kind present");
    let kind_discriminant =
        kind_obj.get("kind").and_then(|v| v.as_str()).expect("discriminant present");
    assert_eq!(kind_discriminant, "not_advertised");

    handle.abort();
}

/// E.2 extension: when the install's channel_type has no registered
/// manifest (in-tree adapter), the endpoint returns 200 + empty
/// required_features + identity-filter candidates.
#[tokio::test]
#[serial(api_test)]
async fn placement_info_rest_endpoint_unregistered_channel_200() {
    let (base_url, handle, install_id) = spawn_test_server(|state| async move {
        let efs = ExecutorFeaturesStore::new(state.db.pool());
        efs.replace_features(
            "executor-x",
            &[descriptor_for(
                "os.linux",
                "1.0.0",
                vec![],
                FeatureScope::SystemWide,
                FeatureHealth::Available,
            )],
        )
        .await
        .expect("replace features");

        // NB: no manifest registered for `in-tree-slack`.
        let tenant = ah_local_db::TenantContext::default();
        let channel = state
            .channel_store
            .create(
                &tenant,
                &CreateChannelParams {
                    channel_type: "in-tree-slack".to_string(),
                    chat_id: None,
                    token: Some("test-token".to_string()),
                    agent: None,
                    workspace_path: None,
                    model: None,
                    config: std::collections::HashMap::new(),
                    purpose: None,
                    transport: None,
                    production: false,
                    id: None,
                },
            )
            .await
            .expect("create channels row");
        let install = state
            .chat_org_installs
            .create(CreateOrgInstallParams {
                channel_id: channel.record.id.clone(),
                channel_type: "in-tree-slack".to_string(),
                platform_org_id: "test-org-slack".to_string(),
                platform_base_url: None,
                access_token_enc: b"test-token".to_vec(),
                org_id: DEFAULT_TENANT_ID.to_string(),
                installed_by_ah_user_id: "installer".to_string(),
                install_metadata: None,
                enterprise_id: None,
            })
            .await
            .expect("create install row");
        install.id
    })
    .await;

    let client = Client::new();
    let response = client
        .get(format!(
            "{}/api/v1/chat-installs/{}/placement-info",
            base_url, install_id
        ))
        .send()
        .await
        .expect("request");

    let status = response.status().as_u16();
    let body: serde_json::Value = response.json().await.expect("json body");
    assert_eq!(
        status, 200,
        "expected 200, got {} with body {}",
        status, body
    );
    assert_eq!(
        body.get("manifest_registered").and_then(|v| v.as_bool()),
        Some(false)
    );
    let required = body
        .get("required_features")
        .and_then(|v| v.as_array())
        .expect("required_features");
    assert!(
        required.is_empty(),
        "no required features for in-tree adapter"
    );
    let candidates = body.get("candidates").and_then(|v| v.as_array()).expect("candidates");
    assert_eq!(
        candidates.len(),
        1,
        "identity-filter: every executor matches"
    );

    handle.abort();
}

#[tokio::test]
#[serial(api_test)]
async fn placement_info_rest_endpoint_is_tenant_scoped_in_multi_tenant_mode() {
    let tenant_a = "123e4567-e89b-12d3-a456-426614174000";
    let tenant_b = "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11";
    let (base_url, handle, install_id) = spawn_test_server_with_config(
        ServerConfig {
            deployment_mode: DeploymentMode::MultiTenant,
            jwt_secret: Some(TEST_JWT_SECRET.to_string()),
            enable_cors: true,
            ..Default::default()
        },
        |state| async move {
            let efs = ExecutorFeaturesStore::new(state.db.pool());
            efs.replace_features(
                "tenant-a-executor-with-browser",
                &[descriptor_for(
                    "browser.automation",
                    "1.5.0",
                    vec![],
                    FeatureScope::SystemWide,
                    FeatureHealth::Available,
                )],
            )
            .await
            .expect("replace features");
            state.ampa_manifest_store.register(make_browser_automation_manifest());

            let tenant = TenantContext::new(TenantId::new(tenant_a).expect("valid tenant A"));
            let channel = state
                .channel_store
                .create(
                    &tenant,
                    &CreateChannelParams {
                        channel_type: TEST_CHANNEL_TYPE.to_string(),
                        chat_id: None,
                        token: Some("tenant-a-token".to_string()),
                        agent: None,
                        workspace_path: None,
                        model: None,
                        config: std::collections::HashMap::new(),
                        purpose: None,
                        transport: None,
                        production: false,
                        id: None,
                    },
                )
                .await
                .expect("create tenant A channel row");
            let install = state
                .chat_org_installs
                .create(CreateOrgInstallParams {
                    channel_id: channel.record.id.clone(),
                    channel_type: TEST_CHANNEL_TYPE.to_string(),
                    platform_org_id: "tenant-a-org".to_string(),
                    platform_base_url: None,
                    access_token_enc: b"tenant-a-token".to_vec(),
                    org_id: tenant_a.to_string(),
                    installed_by_ah_user_id: "tenant-a-installer".to_string(),
                    install_metadata: None,
                    enterprise_id: None,
                })
                .await
                .expect("create tenant A install row");
            install.id
        },
    )
    .await;

    let client = Client::new();
    let token_a = create_jwt_token(tenant_a);
    let owner_response = client
        .get(format!(
            "{}/api/v1/chat-installs/{}/placement-info",
            base_url, install_id
        ))
        .bearer_auth(&token_a)
        .send()
        .await
        .expect("tenant A request");
    assert_eq!(owner_response.status().as_u16(), 200);
    let owner_body: serde_json::Value = owner_response.json().await.expect("tenant A json body");
    assert_eq!(
        owner_body.get("channel_type").and_then(|v| v.as_str()),
        Some(TEST_CHANNEL_TYPE)
    );

    let token_b = create_jwt_token(tenant_b);
    let attacker_response = client
        .get(format!(
            "{}/api/v1/chat-installs/{}/placement-info",
            base_url, install_id
        ))
        .bearer_auth(&token_b)
        .send()
        .await
        .expect("tenant B request");
    let attacker_status = attacker_response.status().as_u16();
    let attacker_body: serde_json::Value =
        attacker_response.json().await.expect("tenant B json body");
    assert_eq!(
        attacker_status, 404,
        "tenant B must not read tenant A placement metadata: {attacker_body}"
    );
    assert_eq!(
        attacker_body.get("error").and_then(|v| v.as_str()),
        Some("install_not_found")
    );
    assert!(
        attacker_body.get("channel_type").is_none()
            && attacker_body.get("required_features").is_none()
            && attacker_body.get("candidates").is_none(),
        "denied response must not expose placement metadata: {attacker_body}"
    );

    handle.abort();
}
