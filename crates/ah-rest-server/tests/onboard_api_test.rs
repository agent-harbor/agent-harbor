// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for onboarding API endpoints (M29)
//!
//! Tests the REST API endpoints used by the Electron GUI wizard, ensuring
//! they properly delegate to ah-core onboarding functions and return correct
//! JSON responses.
//!
//! The vault-sync tests (Login-First Onboarding M3) drive the real handlers
//! over HTTP against the real CLI onboarding backend, with real registries,
//! vaults, cookie databases and profile directories in temporary
//! directories. The stand-ins, and why each is acceptable:
//!
//! - The platform's vault relay is the shared [`MockVaultRelay`] of the
//!   `ah credentials` suites. The real relay lives in the commercial platform
//!   workspace; the stand-in serves the same object endpoints with the same
//!   optimistic concurrency.
//! - The device-authorization grant (`/api/v1/auth/device/{code,token}`) is
//!   answered by a few routes mounted on the relay's address, approving at
//!   once. Those endpoints are the hosted control plane's, which is not in
//!   this workspace; `fleet_connect_harness` stands in for them the same way.
//! - The other device that sealed and pushed the account's objects is not a
//!   second `ah` process but the library calls `ah credentials` makes, so the
//!   relay holds exactly what another machine would have uploaded.
//! - `claude-code` on `PATH` is a shell script answering `--version`, which is
//!   all agent detection asks of an installed agent.
//! - `AH_DAEMON_INPROC` makes sign-in's best-effort daemon poke refuse to fork
//!   a daemon from the test binary. Sign-in never fails on that poke, and fleet
//!   enrollment after sign-in is covered by `e2e_onboard_sign_in_enrolls_machine`.

use ah_rest_server::{Server, config::ServerConfig, dependencies::DefaultServerDependencies};
use serde_json::Value;
use serial_test::serial;
use std::{net::TcpListener, time::Duration};
use tempfile::TempDir;
use tokio::task::JoinHandle;

/// Helper to spawn a test server with isolated config
async fn spawn_test_server() -> (String, TempDir, JoinHandle<()>) {
    let temp_dir = TempDir::new().unwrap();
    std::env::set_var("AH_HOME", temp_dir.path());

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind to ephemeral port");
    let addr = listener.local_addr().expect("port");
    drop(listener);

    // Use a unique database file per test to avoid locking issues
    let db_path = temp_dir.path().join("test.db");
    let db_url = format!("sqlite:{}", db_path.display());

    let config = ServerConfig {
        bind_addr: addr,
        enable_cors: true,
        database_path: db_url,
        ..Default::default()
    };

    let state = DefaultServerDependencies::new(config.clone()).await.unwrap().into_state();
    let server = Server::with_state(config, state).await.unwrap();
    let base_url = format!("http://{}", addr);

    let handle = tokio::spawn(async move {
        server.run().await.expect("server run");
    });

    // Wait for server to be ready
    wait_for_health(&base_url).await;

    (base_url, temp_dir, handle)
}

async fn wait_for_health(base_url: &str) {
    let client = reqwest::Client::new();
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
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

#[tokio::test]
#[serial(ah_home)]
async fn test_get_status_returns_onboarding_state() {
    let (base_url, _temp_dir, _handle) = spawn_test_server().await;
    let client = reqwest::Client::new();

    let response = client.get(format!("{}/api/onboard/status", base_url)).send().await.unwrap();

    assert_eq!(response.status(), reqwest::StatusCode::OK);

    let json: Value = response.json().await.unwrap();

    // Verify response structure
    assert!(json.get("onboarding_completed").is_some());
    assert!(json.get("platform").is_some());
    assert!(json.get("multiplexers").is_some());
    assert!(json.get("agents").is_some());

    // Verify platform is a valid string
    let platform = json["platform"].as_str().unwrap();
    assert!(
        platform == "darwin" || platform == "linux" || platform == "windows",
        "Platform should be one of: darwin, linux, windows"
    );

    // Verify multiplexers is an array
    assert!(
        json["multiplexers"].is_array(),
        "multiplexers should be an array"
    );

    // Verify agents is an array
    assert!(json["agents"].is_array(), "agents should be an array");
}

#[tokio::test]
#[serial(ah_home)]
async fn test_select_tools_persists_configuration() {
    let (base_url, temp_dir, _handle) = spawn_test_server().await;
    let client = reqwest::Client::new();

    let request_body = serde_json::json!({
        "multiplexer": "tmux",
        "agents": ["codex", "claude-code"]
    });

    let response = client
        .post(format!("{}/api/onboard/select-tools", base_url))
        .json(&request_body)
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), reqwest::StatusCode::OK);

    let json: Value = response.json().await.unwrap();

    // Verify response
    assert_eq!(json["success"], true);
    assert!(json["config_path"].is_string());

    // Verify config file was created
    let config_path = temp_dir.path().join("config.toml");
    assert!(config_path.exists(), "Config file should be created");

    // Verify config content
    let config_content = std::fs::read_to_string(&config_path).unwrap();
    assert!(
        config_content.contains("multiplexer = \"tmux\""),
        "Config should contain multiplexer"
    );
    assert!(
        config_content.contains("\"codex\""),
        "Config should contain codex"
    );
    assert!(
        config_content.contains("\"claude-code\""),
        "Config should contain claude-code"
    );
}

#[tokio::test]
#[serial(ah_home)]
async fn test_select_tools_with_null_multiplexer() {
    let (base_url, _temp_dir, _handle) = spawn_test_server().await;
    let client = reqwest::Client::new();

    // GUI-only users don't need a multiplexer
    let request_body = serde_json::json!({
        "multiplexer": null,
        "agents": ["codex"]
    });

    let response = client
        .post(format!("{}/api/onboard/select-tools", base_url))
        .json(&request_body)
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), reqwest::StatusCode::OK);

    let json: Value = response.json().await.unwrap();
    assert_eq!(json["success"], true);
}

#[tokio::test]
#[serial(ah_home)]
async fn test_select_tools_rejects_empty_agents() {
    let (base_url, _temp_dir, _handle) = spawn_test_server().await;
    let client = reqwest::Client::new();

    let request_body = serde_json::json!({
        "multiplexer": "tmux",
        "agents": []
    });

    let response = client
        .post(format!("{}/api/onboard/select-tools", base_url))
        .json(&request_body)
        .send()
        .await
        .unwrap();

    // Should return 400 Bad Request
    assert_eq!(response.status(), reqwest::StatusCode::BAD_REQUEST);

    let json: Value = response.json().await.unwrap();

    // Should be a ProblemDetails response
    assert!(json.get("title").is_some());
    assert!(json.get("detail").is_some());
}

#[tokio::test]
#[serial(ah_home)]
async fn test_import_credentials_without_backend_reports_the_refusal() {
    let (base_url, _temp_dir, _handle) = spawn_test_server().await;
    let client = reqwest::Client::new();

    let request_body = serde_json::json!({
        "agent": "codex",
        "account_name": "default"
    });

    let response = client
        .post(format!("{}/api/onboard/import-credentials", base_url))
        .json(&request_body)
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), reqwest::StatusCode::OK);

    let json: Value = response.json().await.unwrap();

    // A server without an onboarding backend cannot touch the credential
    // store, so it must refuse in the body rather than report an import.
    assert_eq!(json["success"], false, "{json}");
    assert!(
        json["error"].as_str().is_some_and(|error| error.contains("onboarding backend")),
        "the refusal says why: {json}"
    );
}

#[tokio::test]
#[serial(ah_home)]
async fn test_complete_marks_onboarding_complete() {
    let (base_url, _temp_dir, _handle) = spawn_test_server().await;
    let client = reqwest::Client::new();

    let response = client.post(format!("{}/api/onboard/complete", base_url)).send().await.unwrap();

    assert_eq!(response.status(), reqwest::StatusCode::OK);

    let json: Value = response.json().await.unwrap();

    assert_eq!(json["success"], true);
    assert!(json["onboarding_completed_at"].is_string());

    // Verify timestamp is valid ISO 8601
    let timestamp = json["onboarding_completed_at"].as_str().unwrap();
    assert!(chrono::DateTime::parse_from_rfc3339(timestamp).is_ok());
}

#[tokio::test]
#[serial(ah_home)]
async fn test_system_setup_not_implemented_on_linux() {
    let (base_url, _temp_dir, _handle) = spawn_test_server().await;
    let client = reqwest::Client::new();

    let request_body = serde_json::json!({
        "install_daemon": true,
        "create_cli_symlink": true
    });

    let response = client
        .post(format!("{}/api/onboard/system-setup", base_url))
        .json(&request_body)
        .send()
        .await
        .unwrap();

    if cfg!(target_os = "macos") {
        // On macOS, should return 200 with placeholder response
        assert_eq!(response.status(), reqwest::StatusCode::OK);
    } else {
        // On Linux/other, should return 501 Not Implemented
        assert_eq!(response.status(), reqwest::StatusCode::NOT_IMPLEMENTED);
    }
}

#[tokio::test]
#[serial(ah_home)]
async fn test_full_onboarding_flow() {
    let (base_url, temp_dir, _handle) = spawn_test_server().await;
    let client = reqwest::Client::new();

    // Step 1: Get initial status
    let response = client.get(format!("{}/api/onboard/status", base_url)).send().await.unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);

    let status1: Value = response.json().await.unwrap();

    // Initially, no current_config should exist
    assert!(
        status1.get("current_config").is_none()
            || status1["current_config"].is_null()
            || (status1["current_config"].is_object()
                && status1["current_config"]["agents"].as_array().unwrap().is_empty())
    );

    // Step 2: Select tools
    let select_request = serde_json::json!({
        "multiplexer": "zellij",
        "agents": ["codex", "gemini"]
    });

    let response = client
        .post(format!("{}/api/onboard/select-tools", base_url))
        .json(&select_request)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);

    // Step 3: Get status again to verify config was saved
    let response = client.get(format!("{}/api/onboard/status", base_url)).send().await.unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);

    let status2: Value = response.json().await.unwrap();

    // Now current_config should reflect our selections
    assert!(status2.get("current_config").is_some());
    let current_config = &status2["current_config"];
    assert_eq!(current_config["multiplexer"], "zellij");
    assert_eq!(
        current_config["agents"].as_array().unwrap().len(),
        2,
        "Should have 2 agents"
    );

    // Step 4: Mark complete
    let response = client.post(format!("{}/api/onboard/complete", base_url)).send().await.unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);

    // Verify final config file
    let config_path = temp_dir.path().join("config.toml");
    assert!(config_path.exists());
    let config_content = std::fs::read_to_string(&config_path).unwrap();
    assert!(config_content.contains("multiplexer = \"zellij\""));
    assert!(config_content.contains("\"codex\""));
    assert!(config_content.contains("\"gemini\""));
}

#[tokio::test]
#[serial(ah_home)]
async fn test_status_response_structure_matches_spec() {
    let (base_url, _temp_dir, _handle) = spawn_test_server().await;
    let client = reqwest::Client::new();

    let response = client.get(format!("{}/api/onboard/status", base_url)).send().await.unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);

    let json: Value = response.json().await.unwrap();

    // Verify all required fields from spec
    assert!(
        json.get("onboarding_completed").is_some(),
        "Missing onboarding_completed"
    );
    assert!(json.get("platform").is_some(), "Missing platform");
    assert!(json.get("multiplexers").is_some(), "Missing multiplexers");
    assert!(json.get("agents").is_some(), "Missing agents");

    // Verify multiplexers array structure
    if let Some(multiplexers) = json["multiplexers"].as_array() {
        for mux in multiplexers {
            assert!(mux.get("name").is_some(), "Multiplexer missing name");
            assert!(mux.get("path").is_some(), "Multiplexer missing path");
            // version is optional
        }
    }

    // Verify agents array structure
    if let Some(agents) = json["agents"].as_array() {
        for agent in agents {
            assert!(agent.get("name").is_some(), "Agent missing name");
            assert!(agent.get("installed").is_some(), "Agent missing installed");
            assert!(
                agent.get("authenticated").is_some(),
                "Agent missing authenticated"
            );
            // config_path is optional
        }
    }
}

#[tokio::test]
#[serial(ah_home)]
async fn test_select_tools_updates_existing_config() {
    let (base_url, temp_dir, _handle) = spawn_test_server().await;
    let client = reqwest::Client::new();

    // Create initial config with some selections
    let initial_request = serde_json::json!({
        "multiplexer": "tmux",
        "agents": ["codex"]
    });

    client
        .post(format!("{}/api/onboard/select-tools", base_url))
        .json(&initial_request)
        .send()
        .await
        .unwrap();

    // Update with different selections
    let update_request = serde_json::json!({
        "multiplexer": "zellij",
        "agents": ["claude-code", "gemini"]
    });

    let response = client
        .post(format!("{}/api/onboard/select-tools", base_url))
        .json(&update_request)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);

    // Verify updated config
    let config_path = temp_dir.path().join("config.toml");
    let config_content = std::fs::read_to_string(&config_path).unwrap();

    // Should have new values, not old
    assert!(config_content.contains("multiplexer = \"zellij\""));
    assert!(!config_content.contains("multiplexer = \"tmux\""));
    assert!(config_content.contains("\"claude-code\""));
    assert!(config_content.contains("\"gemini\""));
    assert!(!config_content.contains("\"codex\""));
}

/// POST /api/onboard/complete records `[onboarding].completed = true` in the
/// user config, and GET /api/onboard/status reports it from there. The server
/// runs in-process against an isolated `AH_HOME`, so the file the endpoints
/// read and write is the real one on disk.
#[tokio::test]
#[serial(ah_home)]
async fn test_rest_onboard_complete_persists_completion_to_user_config() {
    let (base_url, temp_dir, _handle) = spawn_test_server().await;
    let client = reqwest::Client::new();

    let status: Value = client
        .get(format!("{}/api/onboard/status", base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        status["onboarding_completed"], false,
        "fresh install: {status}"
    );

    let response = client.post(format!("{}/api/onboard/complete", base_url)).send().await.unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let json: Value = response.json().await.unwrap();
    assert_eq!(json["success"], true);
    let completed_at = json["onboarding_completed_at"].as_str().unwrap();
    chrono::DateTime::parse_from_rfc3339(completed_at).expect("RFC 3339 timestamp");

    let config_content = std::fs::read_to_string(temp_dir.path().join("config.toml")).unwrap();
    let table: toml::Table = config_content.parse().unwrap();
    let onboarding = table["onboarding"].as_table().expect("[onboarding] table");
    assert_eq!(
        onboarding["completed"].as_bool(),
        Some(true),
        "{config_content}"
    );
    assert_eq!(onboarding["completed_at"].as_str(), Some(completed_at));
    assert!(onboarding["version"].as_str().is_some_and(|v| !v.is_empty()));

    let status: Value = client
        .get(format!("{}/api/onboard/status", base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        status["onboarding_completed"], true,
        "after complete: {status}"
    );
}

// ---------------------------------------------------------------------------
// Login-First Onboarding M3: post-sign-in vault sync and sealing
// ---------------------------------------------------------------------------

#[path = "../../ah-cli/tests/common/mock_vault_relay.rs"]
mod mock_vault_relay;

#[path = "common/mod.rs"]
mod common;

// Most helpers and imports serve only the unix-only sign-in status test;
// gating each would split the shared import list.
#[cfg_attr(not(unix), allow(dead_code, unused_imports))]
mod vault_sync {
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::time::Duration;

    use ah_cli::credentials::vault_bridge::{self, BrowserProfileVaultPayload, SealOutcome};
    use ah_credentials::storage::{load_registry, save_registry, write_account_credentials};
    use ah_credentials::{Account, AgentSoftware, CredentialKind, CredentialsConfig};
    use ah_vault::{LocalObject, Vault};
    use ah_vault_sync_client::{SyncDirection, VaultSyncClient, VaultSyncTransport};
    use axum::{Json, Router, routing::post};
    use base64::Engine as _;
    use browser_credentials_migration::{
        Cookie, CookieExpiry, CookieValue, CookieWriter as _, SameSite,
        chromium::ChromiumCookieStore,
    };
    use serde_json::{Value, json};
    use serial_test::serial;

    use super::common::rest_harness::RestHarness;
    use super::common::test_controller::TestTaskController;
    use super::mock_vault_relay::MockVaultRelay;
    use crate::{DefaultServerDependencies, Server, ServerConfig, wait_for_health};

    const PASS: &str = "onboarding-vault-sync-passphrase";
    const ACCOUNT_EMAIL: &str = "alice@example.com";

    /// Restores every environment variable a test changed, whatever it asserts.
    struct EnvGuard(Vec<(&'static str, Option<std::ffi::OsString>)>);

    impl EnvGuard {
        fn set(pairs: &[(&'static str, std::ffi::OsString)]) -> Self {
            let saved = pairs.iter().map(|(key, _)| (*key, std::env::var_os(key))).collect();
            for (key, value) in pairs {
                std::env::set_var(key, value);
            }
            EnvGuard(saved)
        }

        fn set_opt(pairs: &[(&'static str, Option<std::ffi::OsString>)]) -> Self {
            let saved = pairs.iter().map(|(key, _)| (*key, std::env::var_os(key))).collect();
            for (key, value) in pairs {
                match value {
                    Some(val) => std::env::set_var(key, val),
                    None => std::env::remove_var(key),
                }
            }
            EnvGuard(saved)
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            for (key, value) in &self.0 {
                match value {
                    Some(value) => std::env::set_var(key, value),
                    None => std::env::remove_var(key),
                }
            }
        }
    }

    /// An access token shaped like the platform's, whose claims name the
    /// account, so the sign-in status can show who signed in.
    fn access_token() -> String {
        let claims = json!({ "email": ACCOUNT_EMAIL, "sub": "user-1" });
        let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(claims.to_string());
        format!("header.{payload}.signature")
    }

    /// The device grant, approved on the first poll.
    fn device_grant_routes() -> Router {
        Router::new()
            .route(
                "/api/v1/auth/device/code",
                post(|| async {
                    Json(json!({
                        "device_code": "onboarding-device-code",
                        "user_code": "WXYZ-1234",
                        "verification_uri": "https://example.test/activate",
                        "verification_uri_complete":
                            "https://example.test/activate?user_code=WXYZ-1234",
                        "expires_in": 600,
                        "interval": 0
                    }))
                }),
            )
            .route(
                "/api/v1/auth/device/token",
                post(|| async {
                    Json(json!({
                        "access_token": access_token(),
                        "refresh_token": "onboarding-refresh-token",
                        "token_type": "Bearer",
                        "expires_in": 3600
                    }))
                }),
            )
    }

    /// A persistent session cookie for `domain`, valid for a day.
    fn session_cookie(domain: &str, name: &str, value: &str) -> Cookie {
        let now = chrono::Utc::now().timestamp();
        Cookie {
            domain: domain.to_string(),
            name: name.to_string(),
            path: "/".to_string(),
            value: CookieValue::Plaintext(value.to_string()),
            expires: CookieExpiry::AtUnixSeconds(now + 86_400),
            secure: true,
            http_only: true,
            same_site: SameSite::Lax,
            created: now,
            last_accessed: now,
        }
    }

    /// Store one personal agent login in `config`'s registry, unencrypted.
    async fn store_account(config: &CredentialsConfig, account: &Account, credential: &Value) {
        write_account_credentials(config, account, credential, None, None)
            .await
            .expect("write credential");
        let mut registry = load_registry(config).await.expect("load registry");
        registry.accounts.push(account.clone());
        save_registry(config, &registry).await.expect("save registry");
    }

    /// An executable that answers `--version`.
    #[cfg(unix)]
    fn write_agent_shim(path: &Path) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(path, "#!/bin/sh\necho 'shim 1.0.0'\n").expect("write shim");
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).expect("chmod shim");
    }

    /// `PATH` with `dir` searched first.
    fn path_with(dir: &Path) -> std::ffi::OsString {
        let mut paths = vec![dir.to_path_buf()];
        if let Some(existing) = std::env::var_os("PATH") {
            paths.extend(std::env::split_paths(&existing));
        }
        std::env::join_paths(paths).expect("join PATH")
    }

    /// Open the personal vault object `id` of the vault in `credentials_dir`.
    fn open_object(credentials_dir: &Path, id: &str) -> Vec<u8> {
        let mut vault = Vault::open(credentials_dir);
        vault.unlock(PASS).expect("unlock the vault");
        let object = match vault.read_object(id).expect("read the vault object") {
            Some(LocalObject::Personal(object)) => object,
            other => panic!("vault object {id} must be a personal object, got {other:?}"),
        };
        let plaintext = vault.open_sealed_object(&object).expect("open the vault object");
        vault.lock();
        plaintext
    }

    async fn get_json(url: String) -> Value {
        let response = reqwest::Client::new().get(&url).send().await.expect("GET");
        assert!(
            response.status().is_success(),
            "GET {url}: {}",
            response.status()
        );
        response.json().await.expect("JSON body")
    }

    async fn post_json(url: String, body: Value) -> Value {
        let response = reqwest::Client::new().post(&url).json(&body).send().await.expect("POST");
        assert!(
            response.status().is_success(),
            "POST {url}: {}",
            response.status()
        );
        response.json().await.expect("JSON body")
    }

    fn agent<'a>(status: &'a Value, name: &str) -> &'a Value {
        status["agents"]
            .as_array()
            .expect("agents array")
            .iter()
            .find(|agent| agent["name"] == name)
            .unwrap_or_else(|| panic!("{name} is reported: {status}"))
    }

    /// Another machine of the same account seals a Claude login and a managed
    /// browser profile holding a Claude session into its vault and pushes
    /// both. Returns its credentials directory, whose wrapped UMK a second
    /// device of the vault shares.
    async fn seal_and_push_from_another_device(root: &Path, relay: &MockVaultRelay) -> PathBuf {
        let config = CredentialsConfig {
            storage_path: Some(root.join("other-device/credentials")),
            ..CredentialsConfig::default()
        };
        let credentials_dir = config.storage_dir().expect("storage dir");
        Vault::open(&credentials_dir).create(PASS).expect("create the vault");
        let mut vault = Vault::open(&credentials_dir);
        vault.unlock(PASS).expect("unlock the vault");

        let mut account = Account::new("work".to_string(), AgentSoftware::Claude);
        account.credential_kind = Some(CredentialKind::LongLivedIssuedToken);
        let credential = json!({
            "CLAUDE_CODE_OAUTH_TOKEN": "sk-ant-oat01-onboarding-vault-sync",
            "token_kind": "setup-token",
            "expires_at": "2027-10-12T00:00:00Z",
        });
        store_account(&config, &account, &credential).await;
        let sealed = vault_bridge::seal_account(&mut vault, &config, &account, None)
            .await
            .expect("seal the login");
        assert!(matches!(sealed, SealOutcome::Sealed(_)), "{sealed:?}");

        let profile_dir = root.join("other-device/profiles/default");
        std::fs::create_dir_all(&profile_dir).expect("profile dir");
        agent_browser_profiles::ProfileMetadata {
            schema_version: agent_browser_profiles::CURRENT_SCHEMA_VERSION,
            profile_name: "default".to_string(),
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
            created_by: vec!["onboarding-test".to_string()],
            ..Default::default()
        }
        .write_to(profile_dir.join(agent_browser_profiles::METADATA_FILE_NAME))
        .expect("write metadata");
        let chromium = profile_dir.join("browsers/chromium/Default");
        std::fs::create_dir_all(&chromium).expect("chromium dir");
        ChromiumCookieStore::new(&chromium)
            .write_cookies(&[session_cookie(
                ".claude.ai",
                "sessionKey",
                "sk-ant-sid01-onboarding-vault-sync",
            )])
            .expect("write cookies");
        vault_bridge::seal_browser_profile(&mut vault, &profile_dir)
            .expect("seal the browser profile");

        let transport =
            VaultSyncTransport::from_url(&relay.base_url, access_token()).expect("transport");
        let pushed = VaultSyncClient::new(transport)
            .sync_once(&mut vault, SyncDirection::Push)
            .await
            .expect("push");
        vault.lock();
        assert_eq!(
            pushed.pushed.len(),
            2,
            "both objects reach the relay: {pushed:?}"
        );
        credentials_dir
    }

    /// Completing sign-in through the REST surface pulls the account's vault:
    /// the status reports what was synced, and the agent status that follows
    /// shows the pulled agent as vault-synced, so the wizard skips importing it.
    #[cfg(unix)]
    #[tokio::test]
    #[serial(ah_home)]
    async fn test_rest_sign_in_status_reports_vault_sync_summary_and_refreshes_agents() {
        let root = tempfile::tempdir().expect("tempdir");
        let relay = MockVaultRelay::start_with_routes(device_grant_routes()).await;
        let other_device = seal_and_push_from_another_device(root.path(), &relay).await;

        // This machine: an installed but unauthenticated Claude Code, and a
        // vault that is the account's (the wrapped UMK is shared, as on any
        // device of the vault) holding nothing yet.
        let ah_home = root.path().join("ah-home");
        let home = root.path().join("home");
        let bin = root.path().join("bin");
        let profiles = root.path().join("profiles");
        for dir in [&ah_home, &home, &bin, &profiles] {
            std::fs::create_dir_all(dir).expect("create dir");
        }
        write_agent_shim(&bin.join("claude-code"));
        let vault_dir = ah_home.join("credentials/vault");
        std::fs::create_dir_all(&vault_dir).expect("vault dir");
        std::fs::copy(
            other_device.join("vault/umk.json"),
            vault_dir.join("umk.json"),
        )
        .expect("share the wrapped UMK");

        // The passphrase reaches the unlock through the environment: the
        // pull runs on a background task with no terminal to prompt on.
        let _env = EnvGuard::set(&[
            ("AH_HOME", ah_home.clone().into()),
            ("HOME", home.clone().into()),
            // The real onboarding backend probes (and on a mode switch would
            // write) the login registration, which resolves the REAL user
            // home unless this redirects it.
            (ah_core::user_home::AH_TEST_HOME_ENV, home.clone().into()),
            ("XDG_CONFIG_HOME", home.join(".config").into()),
            ("AGENT_BROWSER_PROFILES_DIR", profiles.clone().into()),
            ("AH_VAULT_PASSPHRASE", PASS.into()),
            ("AH_DAEMON_INPROC", "1".into()),
            ("PATH", path_with(&bin)),
        ]);

        let harness = RestHarness::start_with_onboarding(
            Arc::new(TestTaskController::new()),
            Arc::new(ah_cli::onboard::backend::CliOnboardingBackend::reloading()),
        )
        .await;
        let base = harness.rest_url.clone();

        // Before signing in, Claude Code holds no credential.
        let before = get_json(format!("{base}/api/onboard/status")).await;
        let claude = agent(&before, "claude-code");
        assert_eq!(claude["installed"], true, "{claude}");
        assert_eq!(claude["already_synced"], false, "{claude}");
        assert_eq!(claude["credential_source"], "none", "{claude}");

        let prompt = post_json(
            format!("{base}/api/onboard/sign-in"),
            json!({ "server": relay.base_url }),
        )
        .await;
        assert_eq!(prompt["userCode"], "WXYZ-1234", "{prompt}");

        // The grant is approved at once; the pull follows it on the same task.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(120);
        let status = loop {
            let status = get_json(format!("{base}/api/onboard/sign-in/status")).await;
            if status.get("vaultSync").is_some() {
                break status;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "the vault sync was never reported: {status}"
            );
            tokio::time::sleep(Duration::from_millis(200)).await;
        };
        assert_eq!(status["signedIn"], true, "{status}");
        assert_eq!(status["account"], ACCOUNT_EMAIL, "{status}");
        let vault_sync = &status["vaultSync"];
        assert_eq!(vault_sync["synced"], true, "{status}");
        assert!(vault_sync.get("error").is_none(), "{status}");
        assert_eq!(
            vault_sync["syncedAgents"],
            json!(["claude-code"]),
            "{status}"
        );
        assert_eq!(
            vault_sync["syncedBrowserProfiles"],
            json!(["default"]),
            "{status}"
        );
        assert_eq!(vault_sync["syncedServices"], json!(["Claude"]), "{status}");

        // The pull materialized both objects on this machine.
        let registry = load_registry(&CredentialsConfig::default()).await.expect("registry");
        assert!(
            registry
                .find_account_by_name_and_agent("work", &AgentSoftware::Claude)
                .is_some(),
            "the pulled login is in accounts.toml"
        );
        assert!(
            profiles
                .join("default")
                .join(agent_browser_profiles::METADATA_FILE_NAME)
                .is_file(),
            "the pulled browser profile is in the profiles directory"
        );

        // The status the wizard re-reads now reports the agent as synced from
        // the vault, and carries the same summary.
        let after = get_json(format!("{base}/api/onboard/status")).await;
        let claude = agent(&after, "claude-code");
        assert_eq!(claude["authenticated"], true, "{claude}");
        assert_eq!(claude["already_synced"], true, "{claude}");
        assert_eq!(claude["credential_source"], "vault-synced", "{claude}");
        assert_eq!(
            after["platformConnection"]["vaultSync"], *vault_sync,
            "{after}"
        );

        harness.shutdown();
    }

    /// Importing a local agent credential and migrating browser cookies
    /// during onboarding seal both into the unlocked vault, and push them,
    /// because this machine is signed in.
    #[tokio::test]
    #[serial(ah_home)]
    async fn test_onboarding_import_and_cookie_migration_seal_into_vault() {
        let root = tempfile::tempdir().expect("tempdir");
        let relay = MockVaultRelay::start().await;

        let ah_home = root.path().join("ah-home");
        let home = root.path().join("home");
        let xdg_config = home.join(".config");
        let codex_home = root.path().join("codex-home");
        let profiles = root.path().join("profiles");
        for dir in [&ah_home, &home, &codex_home, &profiles] {
            std::fs::create_dir_all(dir).expect("create dir");
        }
        let _env = EnvGuard::set(&[
            ("AH_HOME", ah_home.clone().into()),
            ("HOME", home.clone().into()),
            // The real onboarding backend probes (and on a mode switch would
            // write) the login registration, which resolves the REAL user
            // home unless this redirects it.
            (ah_core::user_home::AH_TEST_HOME_ENV, home.clone().into()),
            ("XDG_CONFIG_HOME", xdg_config.clone().into()),
            ("CODEX_HOME", codex_home.clone().into()),
            ("AGENT_BROWSER_PROFILES_DIR", profiles.clone().into()),
            ("AH_VAULT_PASSPHRASE", PASS.into()),
        ]);

        // A signed-in machine with a vault, a local Codex API-key login that
        // Agent Harbor does not hold yet, and a Chrome profile with a Claude
        // session the managed profile does not hold yet.
        let credentials_dir = CredentialsConfig::default().storage_dir().expect("storage dir");
        Vault::open(&credentials_dir).create(PASS).expect("create the vault");
        super::mock_vault_relay::write_session(&ah_home, &relay.base_url);
        std::fs::write(
            codex_home.join("auth.json"),
            json!({ "OPENAI_API_KEY": "sk-onboarding-import-test" }).to_string(),
        )
        .expect("write the Codex login");
        let chrome_profile = xdg_config.join("google-chrome/Default");
        ChromiumCookieStore::new(&chrome_profile)
            .write_cookies(&[session_cookie(
                ".claude.ai",
                "sessionKey",
                "sk-ant-sid01-onboarding-migrate",
            )])
            .expect("write the Chrome cookies");

        let harness = RestHarness::start_with_onboarding(
            Arc::new(TestTaskController::new()),
            Arc::new(ah_cli::onboard::backend::CliOnboardingBackend::reloading()),
        )
        .await;
        let base = harness.rest_url.clone();

        // Import: the login is stored, sealed and pushed.
        let imported = post_json(
            format!("{base}/api/onboard/import-credentials"),
            json!({ "agent": "codex", "account_name": "work" }),
        )
        .await;
        assert_eq!(imported["success"], true, "{imported}");
        assert!(imported.get("error").is_none(), "{imported}");

        let login_id = vault_bridge::registry_object_id("work", &AgentSoftware::Codex);
        let payload =
            ah_credentials::RegistryVaultPayload::parse(&open_object(&credentials_dir, &login_id))
                .expect("the sealed object is a registry login");
        assert_eq!(payload.account.name, "work");
        assert_eq!(payload.account.agent, AgentSoftware::Codex);
        assert!(
            payload.credential.to_string().contains("sk-onboarding-import-test"),
            "the sealed login carries the imported key: {}",
            payload.credential
        );
        assert!(
            relay.stored_objects().contains_key(&login_id),
            "the sealed login was pushed: {:?}",
            relay.stored_objects().keys().collect::<Vec<_>>()
        );

        // Migration: the cookie lands in the managed profile, which is sealed
        // and pushed.
        let migrated = post_json(
            format!("{base}/api/onboard/migrate-cookies"),
            json!({ "profile_paths": [chrome_profile.to_string_lossy()] }),
        )
        .await;
        let result = &migrated["results"][0];
        assert_eq!(result["cookies_written"], 1, "{migrated}");
        assert_eq!(result["warnings"], json!([]), "{migrated}");

        let profile_id = vault_bridge::browser_profile_object_id("default");
        let profile =
            BrowserProfileVaultPayload::parse(&open_object(&credentials_dir, &profile_id))
                .expect("the sealed object is a browser profile");
        assert_eq!(profile.profile_name, "default");
        assert!(
            profile.cookies.iter().any(|cookie| cookie.domain == ".claude.ai"
                && cookie.name == "sessionKey"
                && cookie.value
                    == CookieValue::Plaintext("sk-ant-sid01-onboarding-migrate".to_string())),
            "the sealed profile carries the migrated Claude session: {:?}",
            profile.cookies
        );
        assert!(
            relay.stored_objects().contains_key(&profile_id),
            "the sealed profile was pushed: {:?}",
            relay.stored_objects().keys().collect::<Vec<_>>()
        );

        harness.shutdown();
    }

    /// `GET /api/onboard/browser-profiles` reports, per service, whether the
    /// managed browser profile already holds its session, so the GUI can skip
    /// services the vault pull already brought down (User-Onboarding.md, GUI
    /// Step 7). The managed profile is written with the cookie store's own
    /// writer at the directory detection resolves, as a vault pull leaves it.
    #[tokio::test]
    #[serial(ah_home)]
    async fn test_browser_profiles_reports_already_synced_for_each_service() {
        let root = tempfile::tempdir().expect("tempdir");
        let ah_home = root.path().join("ah-home");
        let home = root.path().join("home");
        let xdg_config = home.join(".config");
        let profiles = root.path().join("profiles");
        for dir in [&ah_home, &home, &profiles] {
            std::fs::create_dir_all(dir).expect("create dir");
        }
        let _env = EnvGuard::set(&[
            ("AH_HOME", ah_home.clone().into()),
            ("HOME", home.clone().into()),
            // The real onboarding backend probes (and on a mode switch would
            // write) the login registration, which resolves the REAL user
            // home unless this redirects it.
            (ah_core::user_home::AH_TEST_HOME_ENV, home.clone().into()),
            ("XDG_CONFIG_HOME", xdg_config.clone().into()),
            ("AGENT_BROWSER_PROFILES_DIR", profiles.clone().into()),
        ]);

        // A local Chrome profile with ChatGPT and Claude sessions.
        let chrome_profile = xdg_config.join("google-chrome/Default");
        ChromiumCookieStore::new(&chrome_profile)
            .write_cookies(&[
                session_cookie(
                    ".chatgpt.com",
                    "__Secure-next-auth.session-token",
                    "local-gpt",
                ),
                session_cookie(".claude.ai", "sessionKey", "local-claude"),
            ])
            .expect("write the Chrome cookies");

        // The managed profile already holds Claude; ChatGPT is not there yet.
        let managed = agent_browser_profiles::resolve_profile_dir(None)
            .expect("managed profile dir")
            .join("browsers/chromium/Default");
        ChromiumCookieStore::new(&managed)
            .write_cookies(&[session_cookie(".claude.ai", "sessionKey", "synced-claude")])
            .expect("write the managed cookies");

        let harness = RestHarness::start_with_onboarding(
            Arc::new(TestTaskController::new()),
            Arc::new(ah_cli::onboard::backend::CliOnboardingBackend::reloading()),
        )
        .await;
        let base = harness.rest_url.clone();

        let body = get_json(format!("{base}/api/onboard/browser-profiles")).await;
        let chrome = body["profiles"]
            .as_array()
            .expect("profiles array")
            .iter()
            .find(|profile| {
                profile["browser_name"] == "Google Chrome" && profile["profile_name"] == "Default"
            })
            .unwrap_or_else(|| panic!("the seeded Chrome profile is reported: {body}"));
        let service = |name: &str| {
            chrome["services"]
                .as_array()
                .expect("services array")
                .iter()
                .find(|service| service["service"] == name)
                .unwrap_or_else(|| panic!("{name} is reported: {chrome}"))
                .clone()
        };

        let claude = service("Claude");
        assert_eq!(claude["has_cookies"], true, "{claude}");
        assert_eq!(claude["already_synced"], true, "{claude}");
        let chatgpt = service("ChatGPT");
        assert_eq!(chatgpt["has_cookies"], true, "{chatgpt}");
        assert_eq!(chatgpt["already_synced"], false, "{chatgpt}");
        // Every service carries the key, including one with no session at all.
        let grok = service("Grok");
        assert_eq!(grok["has_cookies"], false, "{grok}");
        assert_eq!(grok["already_synced"], false, "{grok}");

        harness.shutdown();
    }

    // -----------------------------------------------------------------------
    // Onboarding Advanced Settings: third-party session import on completion
    // -----------------------------------------------------------------------

    fn set_file_mtime_past(path: &std::path::Path) {
        let past = std::time::SystemTime::now() - std::time::Duration::from_secs(300);
        let file = std::fs::OpenOptions::new().write(true).open(path).expect("open for mtime");
        file.set_times(std::fs::FileTimes::new().set_modified(past))
            .expect("set mtime > quiet period");
    }

    fn seed_third_party_native_sessions(home: &std::path::Path) {
        // Synthetic Claude Code session transcript under ~/.claude/projects/<slug>/<id>.jsonl
        let claude_dir = home.join(".claude/projects/-Users-alice-projects-demo");
        std::fs::create_dir_all(&claude_dir).expect("create claude projects dir");
        let claude_file = claude_dir.join("11111111-1111-4111-8111-111111111111.jsonl");
        let claude_lines = [
            serde_json::json!({
                "type": "user",
                "uuid": "u1",
                "sessionId": "11111111-1111-4111-8111-111111111111",
                "cwd": "/Users/alice/projects/demo",
                "timestamp": "2026-10-01T10:00:00.000Z",
                "message": { "role": "user", "content": "Review the onboarding wizard" }
            })
            .to_string(),
            serde_json::json!({
                "type": "assistant",
                "uuid": "a1",
                "sessionId": "11111111-1111-4111-8111-111111111111",
                "cwd": "/Users/alice/projects/demo",
                "timestamp": "2026-10-01T10:00:05.000Z",
                "message": {
                    "role": "assistant",
                    "model": "claude-sonnet-4-5",
                    "content": [{ "type": "text", "text": "Onboarding wizard looks clean." }]
                }
            })
            .to_string(),
        ]
        .join("\n")
            + "\n";
        std::fs::write(&claude_file, claude_lines).expect("write claude session");
        set_file_mtime_past(&claude_file);

        // Synthetic Codex session rollout under ~/.codex/sessions/2026/10/01/rollout-...jsonl
        let codex_dir = home.join(".codex/sessions/2026/10/01");
        std::fs::create_dir_all(&codex_dir).expect("create codex sessions dir");
        let codex_file = codex_dir
            .join("rollout-2026-10-01T10-00-00-22222222-2222-4222-8222-222222222222.jsonl");
        let codex_lines = [
            serde_json::json!({
                "timestamp": "2026-10-01T10:00:00.000Z",
                "type": "session_meta",
                "payload": {
                    "id": "22222222-2222-4222-8222-222222222222",
                    "timestamp": "2026-10-01T10:00:00.000Z",
                    "cwd": "/Users/alice/projects/demo-codex",
                    "originator": "codex_cli_rs",
                    "cli_version": "0.42.0",
                    "source": "cli"
                }
            })
            .to_string(),
            serde_json::json!({
                "timestamp": "2026-10-01T10:00:01.000Z",
                "type": "response_item",
                "payload": {
                    "type": "message",
                    "role": "user",
                    "content": [{ "type": "input_text", "text": "Check third-party session import" }]
                }
            })
            .to_string(),
            serde_json::json!({
                "timestamp": "2026-10-01T10:00:03.000Z",
                "type": "response_item",
                "payload": {
                    "type": "message",
                    "role": "assistant",
                    "content": [{ "type": "output_text", "text": "Sessions imported successfully." }]
                }
            })
            .to_string(),
        ]
        .join("\n")
            + "\n";
        std::fs::write(&codex_file, codex_lines).expect("write codex session");
        set_file_mtime_past(&codex_file);
    }

    async fn spawn_server_with_real_session_import(
        root: &std::path::Path,
    ) -> (String, tokio::task::JoinHandle<()>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
        let addr = listener.local_addr().expect("local addr");
        drop(listener);
        let base_url = format!("http://{addr}");

        let db_path = root.join("onboard-import.db");
        let recordings_dir = root.join("recordings");
        std::fs::create_dir_all(&recordings_dir).expect("create recordings dir");

        let config = ServerConfig {
            bind_addr: addr,
            enable_cors: true,
            database_path: format!("sqlite:{}", db_path.display()),
            recordings_dir: Some(recordings_dir),
            ..Default::default()
        };
        let mut state = DefaultServerDependencies::new(config.clone())
            .await
            .expect("server deps")
            .into_state();
        state.onboarding = Some(Arc::new(
            ah_cli::onboard::backend::CliOnboardingBackend::reloading_for_server(&base_url),
        ));
        let server = Server::with_state(config, state).await.expect("server");
        let handle = tokio::spawn(async move {
            let _ = server.run().await;
        });
        wait_for_health(&base_url).await;
        (base_url, handle)
    }

    #[tokio::test]
    #[serial(ah_home)]
    async fn complete_defaults_to_import_all_and_populates_sessions_for_sidebar() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = tmp.path().join("home");
        let ah_home = tmp.path().join("ah-home");
        std::fs::create_dir_all(&home).expect("home");
        std::fs::create_dir_all(&ah_home).expect("ah_home");
        seed_third_party_native_sessions(&home);

        let _env = EnvGuard::set_opt(&[
            ("HOME", Some(home.as_os_str().to_os_string())),
            (
                "XDG_CONFIG_HOME",
                Some(home.join(".config").as_os_str().to_os_string()),
            ),
            (
                "XDG_DATA_HOME",
                Some(home.join(".local/share").as_os_str().to_os_string()),
            ),
            ("AH_HOME", Some(ah_home.as_os_str().to_os_string())),
            ("CLAUDE_CONFIG_DIR", None),
            ("CODEX_HOME", None),
            ("GEMINI_DIR", None),
            ("COPILOT_HOME", None),
        ]);

        let (base_url, handle) = spawn_server_with_real_session_import(tmp.path()).await;
        let client = reqwest::Client::new();

        // Complete onboarding with empty body -> defaults to "Import all".
        let resp = client
            .post(format!("{base_url}/api/onboard/complete"))
            .send()
            .await
            .expect("complete request");
        assert_eq!(resp.status(), reqwest::StatusCode::OK);
        let body: Value = resp.json().await.expect("complete json");
        assert_eq!(body["success"], true);
        assert_eq!(body["session_import"]["enabled"], true, "{body}");
        assert_eq!(body["session_import"]["triggered"], true, "{body}");
        assert_eq!(body["session_import"]["imported"], 2, "{body}");

        // Both third-party sessions immediately appear in GET /api/v1/sessions (what WorkspaceSidebar reads).
        let sessions_body: Value = client
            .get(format!("{base_url}/api/v1/sessions"))
            .send()
            .await
            .expect("list sessions")
            .json()
            .await
            .expect("sessions json");
        let items = sessions_body["items"].as_array().expect("items array");
        assert_eq!(
            items.len(),
            2,
            "expected 2 imported sessions: {sessions_body}"
        );

        handle.abort();
    }

    #[tokio::test]
    #[serial(ah_home)]
    async fn complete_respects_customized_subset_disabled_and_rejects_unknown_agent() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = tmp.path().join("home");
        let ah_home = tmp.path().join("ah-home");
        std::fs::create_dir_all(&home).expect("home");
        std::fs::create_dir_all(&ah_home).expect("ah_home");
        seed_third_party_native_sessions(&home);

        let _env = EnvGuard::set_opt(&[
            ("HOME", Some(home.as_os_str().to_os_string())),
            (
                "XDG_CONFIG_HOME",
                Some(home.join(".config").as_os_str().to_os_string()),
            ),
            (
                "XDG_DATA_HOME",
                Some(home.join(".local/share").as_os_str().to_os_string()),
            ),
            ("AH_HOME", Some(ah_home.as_os_str().to_os_string())),
            ("CLAUDE_CONFIG_DIR", None),
            ("CODEX_HOME", None),
            ("GEMINI_DIR", None),
            ("COPILOT_HOME", None),
        ]);

        let (base_url, handle) = spawn_server_with_real_session_import(tmp.path()).await;
        let client = reqwest::Client::new();

        // Unknown agent is rejected with 400 Bad Request.
        let bad = client
            .post(format!("{base_url}/api/onboard/complete"))
            .json(&serde_json::json!({
                "session_import": { "enabled": true, "agents": ["unknown-agent"] }
            }))
            .send()
            .await
            .expect("bad request");
        assert_eq!(bad.status(), reqwest::StatusCode::BAD_REQUEST);

        // Disabled skips import completely.
        let disabled_resp = client
            .post(format!("{base_url}/api/onboard/complete"))
            .json(&serde_json::json!({
                "session_import": { "enabled": false, "agents": [] }
            }))
            .send()
            .await
            .expect("disabled request");
        assert_eq!(disabled_resp.status(), reqwest::StatusCode::OK);
        let disabled_body: Value = disabled_resp.json().await.expect("disabled json");
        assert_eq!(disabled_body["session_import"]["enabled"], false);
        assert_eq!(disabled_body["session_import"]["triggered"], false);
        assert_eq!(disabled_body["session_import"]["imported"], 0);

        let sessions_none: Value = client
            .get(format!("{base_url}/api/v1/sessions"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(sessions_none["items"].as_array().unwrap().len(), 0);

        // Customized subset (only claude-code) imports ONLY Claude Code, not Codex.
        let subset_resp = client
            .post(format!("{base_url}/api/onboard/complete"))
            .json(&serde_json::json!({
                "session_import": { "enabled": true, "agents": ["claude-code"] }
            }))
            .send()
            .await
            .expect("subset request");
        assert_eq!(subset_resp.status(), reqwest::StatusCode::OK);
        let subset_body: Value = subset_resp.json().await.expect("subset json");
        assert_eq!(
            subset_body["session_import"]["enabled"], true,
            "{subset_body}"
        );
        assert_eq!(
            subset_body["session_import"]["triggered"], true,
            "{subset_body}"
        );
        assert_eq!(
            subset_body["session_import"]["imported"], 1,
            "{subset_body}"
        );
        assert_eq!(
            subset_body["session_import"]["agents"],
            serde_json::json!(["claude-code"])
        );

        let sessions_one: Value = client
            .get(format!("{base_url}/api/v1/sessions"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let items = sessions_one["items"].as_array().unwrap();
        assert_eq!(
            items.len(),
            1,
            "expected only claude-code session: {sessions_one}"
        );
        assert_eq!(
            items[0]["workspace"]["mountPath"], "/Users/alice/projects/demo",
            "{sessions_one}"
        );
        assert_eq!(
            items[0]["agent"]["agent"]["software"], "Claude",
            "{sessions_one}"
        );

        handle.abort();
    }
}
