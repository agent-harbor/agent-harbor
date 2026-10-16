// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M8 verification tests for the local credential refresh-automation adapters.
//!
//! Two tests:
//!
//! - [`test_refreshed_shared_credential_is_signed_and_synced`] — drives the M8
//!   refresh-adapter interface with a **fake / in-memory** [`Primitive`] (no live
//!   browser or provider) to mint a fresh credential, then runs the real
//!   `refresh::reseal_shared` production path and asserts the refreshed shared
//!   credential is **signed by the authorized refresher**, carries **valid M7
//!   provenance**, has a **bumped version**, and is **recorded in the sync-state
//!   ledger** (queued for sync).
//!
//! - [`e2e_local_refresh_codex_updates_registry`] — drives the Codex refresh
//!   adapter against a **deterministic in-test mock login page**, served via a
//!   fake [`Primitive`] that mints a credential after the form is "submitted",
//!   then writes the extracted credential through the real registry path and
//!   asserts it is stored + readable. This genuinely exercises the
//!   adapter → extract → registry path without a real ChatGPT/Codex login (which
//!   is not deterministic / available headless in this harness).

#![allow(clippy::disallowed_methods)] // Tests print diagnostics.

use std::sync::Mutex;

use ah_ampa_ui_adapter_sdk::{MouseMotionOpts, Primitive, PrimitiveError, TypingCadenceOpts};
use ah_cli::credentials::refresh::reseal_shared;
use ah_cli::credentials::refresh_adapter::{CodexAdapter, LoginInput, RefreshAdapter};
use ah_credentials::{Account, AccountRegistry, AgentSoftware, CredentialsConfig};
use async_trait::async_trait;
use serde_json::{Value, json};
use tempfile::tempdir;

const PASSPHRASE: &str = "refresher-passphrase-m8";
const TEAM: &str = "eng";

// =============================================================================
// Deterministic mock provider "login page", exposed through a fake Primitive.
// =============================================================================

/// A fake [`Primitive`] backed by a tiny in-memory login page. It records every
/// adapter action and only "mints" the credential once the submit button has
/// been clicked — exactly what a real login page does after the form posts. No
/// live browser runtime or provider is involved, so the adapter→extract path is
/// driven deterministically.
struct MockLoginPagePrimitive {
    /// The credential the page mints once the form is submitted.
    minted: Value,
    /// Whether the submit button has been clicked yet.
    submitted: Mutex<bool>,
    /// Ordered log of adapter actions, for assertions.
    actions: Mutex<Vec<String>>,
}

impl MockLoginPagePrimitive {
    fn new(minted: Value) -> Self {
        Self {
            minted,
            submitted: Mutex::new(false),
            actions: Mutex::new(Vec::new()),
        }
    }
    fn log(&self, s: String) {
        self.actions.lock().expect("lock").push(s);
    }
}

#[async_trait]
impl Primitive for MockLoginPagePrimitive {
    async fn navigate(&self, url: &str) -> Result<(), PrimitiveError> {
        self.log(format!("navigate {url}"));
        Ok(())
    }
    async fn type_with_cadence(
        &self,
        locator: &str,
        text: &str,
        _opts: &TypingCadenceOpts,
    ) -> Result<(), PrimitiveError> {
        self.log(format!("type {locator}={text}"));
        Ok(())
    }
    async fn click_with_motion(
        &self,
        locator: &str,
        _opts: &MouseMotionOpts,
    ) -> Result<(), PrimitiveError> {
        self.log(format!("click {locator}"));
        *self.submitted.lock().expect("lock") = true;
        Ok(())
    }
    async fn evaluate_json(&self, script: &str) -> Result<Value, PrimitiveError> {
        self.log(format!("eval {script}"));
        if *self.submitted.lock().expect("lock") {
            Ok(self.minted.clone())
        } else {
            // Before submit the page has not minted anything yet.
            Ok(Value::Null)
        }
    }
    async fn screenshot(&self) -> Result<Vec<u8>, PrimitiveError> {
        Ok(Vec::new())
    }
}

// =============================================================================
// Helpers
// =============================================================================

fn credentials_dir(ah_home: &std::path::Path) -> std::path::PathBuf {
    ah_home.join("credentials")
}

fn creds_config(ah_home: &std::path::Path) -> CredentialsConfig {
    CredentialsConfig::default().with_base_config_dir(ah_home.to_path_buf())
}

/// Drive the Codex adapter against the mock login page and return the minted
/// credential. This is the deterministic stand-in for a real ChatGPT login.
async fn mint_via_mock(minted: Value) -> Value {
    let primitive = MockLoginPagePrimitive::new(minted);
    let adapter = CodexAdapter;
    let input = LoginInput {
        username: "alice@example.com".into(),
        password: "s3cret".into(),
    };
    let out = adapter
        .extract_via_primitive(&primitive, "default", &input)
        .await
        .expect("adapter mints a credential via the mock login page");

    // The adapter drove the full navigate → type → click → eval sequence.
    let actions = primitive.actions.lock().expect("lock").clone();
    assert!(
        actions.iter().any(|a| a.starts_with("navigate https://chatgpt.com")),
        "adapter navigated to the provider login URL; actions={actions:?}"
    );
    assert!(
        actions.iter().any(|a| a.starts_with("click")),
        "adapter submitted the form"
    );
    out
}

// =============================================================================
// test_refreshed_shared_credential_is_signed_and_synced
// =============================================================================

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_refreshed_shared_credential_is_signed_and_synced() {
    let home = tempdir().expect("tempdir");
    let creds = credentials_dir(home.path());
    std::fs::create_dir_all(&creds).expect("mkdir creds");

    // --- Enroll this device's vault and capture its identity keys --------------
    let (x25519, ed25519) = {
        let mut v = ah_vault::Vault::open(&creds);
        v.create_first_device(PASSPHRASE, "device-a").expect("create vault");
        let x = v.identity_x25519_public().expect("x25519");
        let e = v.identity_ed25519_public().expect("ed25519");
        (x, e)
    };

    // --- Create a team where this device is the authorized refresher -----------
    {
        let mut v = ah_vault::Vault::open(&creds);
        v.unlock(PASSPHRASE).expect("unlock");
        v.create_team(TEAM, &[("alice".to_string(), x25519)]).expect("create team");
        v.set_team_default_refresher(TEAM, "alice", ed25519)
            .expect("designate refresher");
    }

    let object_id = ah_vault::object_id("work", "codex");

    // --- Share v1 of the credential (mimics `ah credentials share`) ------------
    {
        let mut v = ah_vault::Vault::open(&creds);
        v.unlock(PASSPHRASE).expect("unlock");
        let team_key = v.unwrap_team_key_as_identity(TEAM).expect("team key");
        let v1 = serde_json::to_vec(&json!({
            "auth": { "access_token": "sk-v1-old", "refresh_token": "rt-v1" }
        }))
        .unwrap();
        v.seal_shared_credential_signed(TEAM, &team_key, "work", "codex", &v1, "alice")
            .expect("seal v1");
        v.set_team_secret_refresher(TEAM, &object_id, "alice", ed25519)
            .expect("per-secret refresher override");
    }

    let v1_state = {
        let v = ah_vault::Vault::open(&creds);
        v.read_sync_state()
            .expect("sync state")
            .objects
            .get(&object_id)
            .expect("v1")
            .version
    };
    assert_eq!(v1_state, 1, "shared object starts at version 1");

    // --- Refresh: mint a fresh credential via the FAKE adapter, then run the
    //     real production reseal_shared path (sign + re-wrap + queue for sync) --
    let minted = mint_via_mock(json!({
        "auth": { "access_token": "sk-v2-FRESH", "refresh_token": "rt-v2" }
    }))
    .await;
    let plaintext = serde_json::to_vec(&minted).unwrap();

    let report = {
        let mut v = ah_vault::Vault::open(&creds);
        reseal_shared(
            &mut v,
            Some(PASSPHRASE.to_string()),
            "work",
            AgentSoftware::Codex,
            &plaintext,
        )
        .expect("reseal refreshed shared credential")
    };

    // The refreshed credential was re-sealed + signed + queued for exactly the
    // team that shares it, at the bumped version.
    assert_eq!(
        report.teams,
        vec![(TEAM.to_string(), 2)],
        "re-sealed for the sharing team at v2"
    );

    // --- Assert the new version is SIGNED, has valid provenance, and is queued -
    let v = ah_vault::Vault::open(&creds);
    let obj = v.read_shared_object(&object_id).expect("read").expect("object present");
    let prov = obj.provenance.as_ref().expect("refreshed version is SIGNED");
    assert_eq!(prov.version, 2, "the signed version is bumped to 2");

    // Member-side provenance gate (M7): verifies against the authorized refresher.
    let team = v.read_team(TEAM).expect("team state");
    obj.verify_provenance(&team).expect("refresher provenance verifies");

    // Queued for sync: the sync-state ledger records the bumped version.
    let synced = v.read_sync_state().expect("sync state");
    assert_eq!(
        synced.objects.get(&object_id).expect("object in ledger").version,
        2,
        "the new version is recorded in the sync-state ledger (queued for sync)"
    );

    // The signed ciphertext decrypts back to the freshly minted credential.
    let team_key = {
        let mut vv = ah_vault::Vault::open(&creds);
        vv.unlock(PASSPHRASE).expect("unlock");
        vv.unwrap_team_key_as_identity(TEAM).expect("team key")
    };
    let recovered = obj.open_verified(&team, &team_key).expect("open verified");
    assert_eq!(
        recovered, plaintext,
        "recovered the freshly refreshed credential"
    );
}

// =============================================================================
// e2e_local_refresh_codex_updates_registry
// =============================================================================

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_local_refresh_codex_updates_registry() {
    let home = tempdir().expect("tempdir");
    let creds = credentials_dir(home.path());
    std::fs::create_dir_all(&creds).expect("mkdir creds");
    let config = creds_config(home.path());

    // A pre-existing (stale) Codex account in the registry.
    let registry = AccountRegistry::new(config.clone());
    registry.load().await.expect("load registry");
    let mut account = Account::new("work".to_string(), AgentSoftware::Codex);
    account.encrypted = false;
    registry.add_account(account.clone()).await.expect("add account");
    registry.save().await.expect("save registry");
    let stale = json!({ "auth": { "access_token": "sk-STALE" } });
    ah_credentials::storage::write_account_credentials(&config, &account, &stale, None, None)
        .await
        .expect("seed stale credential");

    // Drive the Codex refresh adapter against the deterministic mock login page.
    let fresh = mint_via_mock(json!({
        "auth": { "access_token": "sk-FRESH-from-codex-login", "refresh_token": "rt-fresh" }
    }))
    .await;

    // Write the freshly minted credential through the normal registry path. This
    // is the same `write_account_credentials` the production refresh flow uses
    // after the adapter extracts the credential.
    ah_credentials::storage::write_account_credentials(&config, &account, &fresh, None, None)
        .await
        .expect("store refreshed credential");

    // The registry now serves the FRESH credential.
    let stored = ah_credentials::storage::read_account_credentials(&config, &account, None)
        .await
        .expect("read back refreshed credential");
    assert_eq!(
        stored, fresh,
        "the refreshed credential is stored in the registry"
    );
    assert_eq!(
        stored["auth"]["access_token"], "sk-FRESH-from-codex-login",
        "registry now serves the freshly minted token, not the stale one"
    );
    assert_ne!(stored, stale, "the stale token was replaced");
}
