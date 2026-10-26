// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Codex refresh tick over a real vault and registry (CXR M4).
//!
//! Mock justification: the only fake is the loopback token endpoint (an external
//! provider), reached through `TokenEndpoint`. The vault, registry, custody store and
//! file locks are real. The tick takes the clock from the system, so the tests use a
//! token that is fresh at the time of the tick, and assert that nothing is sent.

use ah_cli::credentials::codex_refresh::{run_codex_refresh_with, run_codex_tick};
use ah_credentials::codex_oauth::{TokenEndpoint, build_http_client};
use ah_credentials::codex_schedule::{CodexScheduler, SchedulePolicy, TickEvent};
use ah_credentials::{Account, AccountRegistry, AgentSoftware, CredentialsConfig};
use ah_vault::Vault;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{Duration, Utc};
use serde_json::{Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const VAULT_PASS: &str = "correct-horse-battery-staple";
const ACCOUNT: &str = "codex-work";
const ACCOUNT_ID: &str = "acct-123";
const CLIENT_ID: &str = "app_test_client";

fn jwt(claims: Value) -> String {
    let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"none"}"#);
    let payload = URL_SAFE_NO_PAD.encode(claims.to_string());
    format!("{header}.{payload}.sig")
}

fn id_token(plan: &str) -> String {
    jwt(json!({
        "exp": (Utc::now() + Duration::hours(1)).timestamp(),
        "iat": Utc::now().timestamp(),
        "https://api.openai.com/auth": {
            "chatgpt_account_id": ACCOUNT_ID,
            "chatgpt_plan_type": plan,
        }
    }))
}

fn config(dir: &std::path::Path, host: Option<&str>) -> CredentialsConfig {
    let mut cfg = CredentialsConfig {
        storage_path: Some(dir.to_path_buf()),
        ..Default::default()
    };
    cfg.codex.host_id = host.map(str::to_string);
    cfg
}

#[tokio::test]
async fn a_tick_leaves_a_fresh_token_alone_and_returns_the_vault_unlocked() {
    let server = MockServer::start().await;
    // Exactly one request: the adoption refresh. The tick must send none.
    Mock::given(method("POST"))
        .and(path("/oauth/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": jwt(json!({ "exp": (Utc::now() + Duration::hours(1)).timestamp() })),
            "token_type": "bearer",
            "id_token": id_token("pro"),
            "refresh_token": "rt-2",
            "expires_in": 3600,
        })))
        .expect(1)
        .mount(&server)
        .await;

    let dir = tempfile::tempdir().unwrap();
    let mut vault = Vault::open(dir.path().to_path_buf());
    vault.create_first_device(VAULT_PASS, "codex-tick-test").unwrap();
    drop(vault);
    let cfg = config(dir.path(), Some("high-mem-server"));

    let registry = AccountRegistry::new(cfg.clone());
    let account = Account::new(ACCOUNT.into(), AgentSoftware::Codex);
    registry.add_account(account.clone()).await.unwrap();
    registry.save().await.unwrap();
    let expired = jwt(json!({ "exp": (Utc::now() - Duration::hours(1)).timestamp() }));
    let auth = json!({
        "tokens": {
            "id_token": id_token("plus"),
            "access_token": expired,
            "refresh_token": "rt-1",
            "account_id": ACCOUNT_ID,
        },
        "last_refresh": (Utc::now() - Duration::days(1)).to_rfc3339(),
    });
    ah_credentials::storage::write_account_credentials(&cfg, &account, &auth, None, None)
        .await
        .unwrap();

    let endpoint = TokenEndpoint::new(&format!("{}/oauth/token", server.uri()), CLIENT_ID).unwrap();
    let http = build_http_client().unwrap();
    run_codex_refresh_with(
        &cfg,
        ACCOUNT,
        None,
        Some(VAULT_PASS),
        false,
        true,
        &endpoint,
        &http,
    )
    .await
    .expect("adoption refresh");

    // Now open the vault the way the daemon's sync pass does, and tick.
    let mut unlocked = Vault::open(dir.path().to_path_buf());
    unlocked.unlock(VAULT_PASS).unwrap();
    let mut scheduler = CodexScheduler::new(SchedulePolicy::default());
    let (returned, result) = run_codex_tick(&cfg, unlocked, &mut scheduler, &endpoint, &http).await;

    let vault = returned.expect("the vault comes back");
    assert!(
        vault.is_unlocked(),
        "the tick must hand back the unlocked vault"
    );
    let events = result.expect("tick runs");
    assert_eq!(events.len(), 1);
    assert!(
        matches!(events[0], TickEvent::Fresh { .. }),
        "a token with an hour left is not due: {:?}",
        events[0]
    );
}

#[tokio::test]
async fn a_tick_without_a_host_id_refuses_and_still_returns_the_vault() {
    let dir = tempfile::tempdir().unwrap();
    let mut vault = Vault::open(dir.path().to_path_buf());
    vault.create_first_device(VAULT_PASS, "codex-tick-test").unwrap();
    drop(vault);
    let cfg = config(dir.path(), None);
    let endpoint = TokenEndpoint::new("https://auth.openai.com/oauth/token", CLIENT_ID).unwrap();
    let http = build_http_client().unwrap();
    let mut unlocked = Vault::open(dir.path().to_path_buf());
    unlocked.unlock(VAULT_PASS).unwrap();
    let mut scheduler = CodexScheduler::new(SchedulePolicy::default());

    let (returned, result) = run_codex_tick(&cfg, unlocked, &mut scheduler, &endpoint, &http).await;
    assert!(returned.is_some(), "a refused tick must not lose the vault");
    assert!(result.unwrap_err().to_string().contains("credentials.codex.host-id"));
}
