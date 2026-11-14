// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for Codex custody and refresh wiring (CXR M2).
//!
//! Mock justification: the only fake is the token endpoint, which is an external
//! provider. It is a loopback `wiremock` server reached through
//! `TokenEndpoint`, which is the same override the Codex CLI honours. The vault,
//! the registry, the sealing and the file locks are all real.

use std::path::Path;

use ah_cli::credentials::codex_refresh::{VaultSlots, guard_form_login, run_codex_refresh_with};
use ah_credentials::codex_account::{CodexRecordStore, RecordSlots, Slot};
use ah_credentials::codex_oauth::{TokenEndpoint, build_http_client};
use ah_credentials::storage::read_account_credentials;
use ah_credentials::{Account, AccountRegistry, AgentSoftware, CredentialsConfig};
use ah_vault::Vault;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{Duration, Utc};
use serde_json::{Value, json};
use wiremock::matchers::{body_json, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const VAULT_PASS: &str = "correct-horse-battery-staple";
const ACCOUNT: &str = "codex-work";
const ACCOUNT_ID: &str = "acct-123";
const CLIENT_ID: &str = "app_test_client";
const SECRET_REFRESH: &str = "SECRET-REFRESH-MARKER-rt-1";

fn jwt(claims: Value) -> String {
    let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"none"}"#);
    let payload = URL_SAFE_NO_PAD.encode(claims.to_string());
    format!("{header}.{payload}.sig")
}

fn id_token(plan: &str) -> String {
    jwt(json!({
        "exp": (Utc::now() + Duration::hours(1)).timestamp(),
        "https://api.openai.com/auth": {
            "chatgpt_account_id": ACCOUNT_ID,
            "chatgpt_plan_type": plan,
        }
    }))
}

fn expired_access() -> String {
    jwt(json!({ "exp": (Utc::now() - Duration::hours(1)).timestamp() }))
}

fn config(dir: &Path) -> CredentialsConfig {
    CredentialsConfig {
        storage_path: Some(dir.to_path_buf()),
        codex: ah_credentials::config::CodexCredentialsConfig {
            form_automation: false,
            host_id: Some("high-mem-server".into()),
            reauth_policy: None,
        },
        ..Default::default()
    }
}

fn create_vault(dir: &Path) {
    let mut vault = Vault::open(dir.to_path_buf());
    vault
        .create_first_device(VAULT_PASS, "codex-custody-test")
        .expect("initialize vault");
}

/// Concatenated bytes of every file under `dir`, for leak scanning.
fn all_bytes(dir: &Path) -> Vec<u8> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for entry in std::fs::read_dir(&d).unwrap() {
            let p = entry.unwrap().path();
            if p.is_dir() {
                stack.push(p);
            } else if let Ok(bytes) = std::fs::read(&p) {
                out.extend(bytes);
            }
        }
    }
    out
}

#[test]
fn vault_slots_hold_the_record_as_a_sealed_synced_service_object() {
    let dir = tempfile::tempdir().unwrap();
    create_vault(dir.path());
    let slots = VaultSlots::unlock(dir.path(), VAULT_PASS).unwrap();

    let payload = format!(r#"{{"schema":"codex-account/v1","refresh":"{SECRET_REFRESH}"}}"#);
    slots.write(ACCOUNT, Slot::Record, payload.as_bytes()).unwrap();
    assert_eq!(
        slots.read(ACCOUNT, Slot::Record).unwrap().as_deref(),
        Some(payload.as_bytes())
    );
    assert_eq!(slots.read(ACCOUNT, Slot::Pending).unwrap(), None);

    // The write goes through the vault's sync ledger, so `push` will upload it.
    let mut vault = Vault::open(dir.path().to_path_buf());
    vault.unlock(VAULT_PASS).unwrap();
    let id = ah_vault::svc_object_id(ACCOUNT, "codex-oauth");
    assert!(
        vault.read_sync_state().unwrap().objects.contains_key(&id),
        "custody record must be a ledger object so sync carries it"
    );

    // No plaintext anywhere under the credentials directory.
    assert!(
        !all_bytes(dir.path())
            .windows(SECRET_REFRESH.len())
            .any(|w| w == SECRET_REFRESH.as_bytes())
    );

    slots.remove(ACCOUNT, Slot::Record).unwrap();
    assert_eq!(slots.read(ACCOUNT, Slot::Record).unwrap(), None);
}

#[test]
fn form_login_is_refused_for_codex_unless_enabled() {
    let mut cfg = CredentialsConfig::default();
    assert!(guard_form_login(&cfg, AgentSoftware::Codex).is_err());
    assert!(guard_form_login(&cfg, AgentSoftware::Claude).is_ok());
    cfg.codex.form_automation = true;
    assert!(guard_form_login(&cfg, AgentSoftware::Codex).is_ok());
}

#[tokio::test]
async fn refresh_adopts_refreshes_mirrors_the_registry_and_then_stays_fresh() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/oauth/token"))
        .and(body_json(json!({
            "grant_type": "refresh_token",
            "client_id": CLIENT_ID,
            "refresh_token": "rt-1",
        })))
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
    create_vault(dir.path());
    let cfg = config(dir.path());

    // The registry login that this host adopts into custody.
    let registry = AccountRegistry::new(cfg.clone());
    let account = Account::new(ACCOUNT.into(), AgentSoftware::Codex);
    registry.add_account(account.clone()).await.unwrap();
    registry.save().await.unwrap();
    let auth = json!({
        "tokens": {
            "id_token": id_token("plus"),
            "access_token": expired_access(),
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
    .expect("first refresh succeeds");

    // Custody record: rotated token, new plan, generation advanced.
    let slots = VaultSlots::unlock(dir.path(), VAULT_PASS).unwrap();
    let store = CodexRecordStore::new(
        Box::new(slots),
        dir.path().join("codex-custody-locks"),
        "high-mem-server",
    )
    .unwrap();
    let rec = store.load(ACCOUNT).unwrap().expect("record adopted");
    assert_eq!(rec.generation, 2);
    assert_eq!(rec.tokens.refresh_token, "rt-2");
    assert_eq!(rec.plan.as_deref(), Some("pro"));

    // Registry copy mirrors the rotation, so it no longer holds the spent token.
    let mirrored = read_account_credentials(&cfg, &account, None).await.unwrap();
    assert_eq!(mirrored["tokens"]["refresh_token"], "rt-2");
    assert_eq!(mirrored["tokens"]["account_id"], ACCOUNT_ID);

    // A second run is a no-op: nothing is sent (the mock allows exactly one request).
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
    .expect("second refresh is a no-op");
}

#[tokio::test]
async fn refresh_without_a_host_id_is_refused_before_any_network() {
    let dir = tempfile::tempdir().unwrap();
    create_vault(dir.path());
    let mut cfg = config(dir.path());
    cfg.codex.host_id = None;
    let registry = AccountRegistry::new(cfg.clone());
    registry
        .add_account(Account::new(ACCOUNT.into(), AgentSoftware::Codex))
        .await
        .unwrap();
    registry.save().await.unwrap();
    let endpoint = TokenEndpoint::new("https://auth.openai.com/oauth/token", CLIENT_ID).unwrap();
    let http = build_http_client().unwrap();
    let err = run_codex_refresh_with(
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
    .unwrap_err();
    assert!(
        err.to_string().contains("credentials.codex.host-id"),
        "{err}"
    );
}
