// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! D7 verification test for the **service-keyed** credential refresh flow
//! (`ah credentials refresh --service <svc>`, EX1).
//!
//! [`e2e_local_refresh_service_seals_into_vault`] drives the service refresh
//! adapter against a **deterministic in-test mock login page** (a fake
//! [`Primitive`] that mints the credential only after the form is "submitted"),
//! through the real `refresh::refresh_service_credential_via_primitive`
//! production path — the same injectable seam the CLI uses, only with the mock
//! primitive substituted for the live `ah browser`/`ah desktop` primitive. It
//! asserts the freshly minted secret is **sealed into the vault via
//! `seal_service_credential`** and reads back **byte-identically** via
//! `open_service_credential`. No real browser/network is involved.
//!
//! This mirrors `local_refresh_m8.rs`'s `e2e_local_refresh_codex_updates_registry`
//! on the service axis: instead of writing through the agent-login registry, the
//! minted secret is sealed into a temp vault under its `(name, service)` key.

#![allow(clippy::disallowed_methods)] // Tests print diagnostics.

use std::sync::Mutex;

use ah_ampa_ui_adapter_sdk::{MouseMotionOpts, Primitive, PrimitiveError, TypingCadenceOpts};
use ah_cli::credentials::refresh::refresh_service_credential_via_primitive;
use ah_cli::credentials::refresh_adapter::LoginInput;
use ah_credentials::CredentialsConfig;
use async_trait::async_trait;
use serde_json::{Value, json};
use tempfile::tempdir;

// =============================================================================
// Deterministic mock provider "login page", exposed through a fake Primitive.
// =============================================================================

/// A fake [`Primitive`] backed by a tiny in-memory login page. It records every
/// adapter action and only "mints" the credential once the submit button has
/// been clicked — exactly what a real login page does after the form posts. No
/// live browser runtime or provider is involved, so the adapter→extract→seal
/// path is driven deterministically. Identical in spirit to the M8 mock.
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

// =============================================================================
// e2e_local_refresh_service_seals_into_vault
// =============================================================================

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_local_refresh_service_seals_into_vault() {
    const PASSPHRASE: &str = "svc-refresh-passphrase-d7";

    let home = tempdir().expect("tempdir");
    let creds = credentials_dir(home.path());
    std::fs::create_dir_all(&creds).expect("mkdir creds");
    let config = creds_config(home.path());

    // Enroll a vault so the service-credential seal has somewhere to write. The
    // storage dir resolves to the same `<ah_home>/credentials` the refresh path
    // opens.
    assert_eq!(
        config.storage_dir().expect("storage dir"),
        creds,
        "config storage dir matches the vault directory"
    );
    {
        let mut v = ah_vault::Vault::open(&creds);
        v.create(PASSPHRASE).expect("create vault");
    }

    // The credential the deterministic mock figma login page mints after submit.
    let minted = json!({
        "name": "figma-pat",
        "service": "figma",
        "kind": "bearer_token",
        "token": "figd_FRESH-from-figma-login-d7",
    });
    let primitive = MockLoginPagePrimitive::new(minted.clone());
    let input = LoginInput {
        username: "designer@example.com".into(),
        password: "s3cret".into(),
    };

    // Drive the SAME production seam the CLI uses, with the mock primitive
    // injected instead of the live browser primitive.
    let report = refresh_service_credential_via_primitive(
        &config,
        &primitive,
        "figma",
        "figma-pat",
        "default",
        &input,
        Some(PASSPHRASE),
    )
    .await
    .expect("service refresh mints + seals a credential");

    assert_eq!(report.service, "figma");
    assert_eq!(report.name, "figma-pat");
    assert_eq!(
        report.object_id,
        ah_vault::svc_object_id("figma-pat", "figma"),
        "sealed under the (name, service) service-credential key"
    );

    // The adapter drove the full navigate → type → click → eval sequence against
    // the figma login URL (the deterministic stand-in for the live login).
    let actions = primitive.actions.lock().expect("lock").clone();
    assert!(
        actions.iter().any(|a| a.starts_with("navigate https://www.figma.com")),
        "adapter navigated to the figma login URL; actions={actions:?}"
    );
    assert!(
        actions.iter().any(|a| a.contains("designer@example.com")),
        "adapter typed the login username"
    );
    assert!(
        actions.iter().any(|a| a.starts_with("click")),
        "adapter submitted the form"
    );

    // The freshly minted secret was SEALED via seal_service_credential and reads
    // back byte-identically via open_service_credential.
    let expected_bytes = serde_json::to_vec(&minted).expect("serialize minted");
    let sealed_bytes = {
        let mut v = ah_vault::Vault::open(&creds);
        v.unlock(PASSPHRASE).expect("unlock");
        v.open_service_credential("figma-pat", "figma")
            .expect("open sealed service credential")
    };
    assert_eq!(
        sealed_bytes, expected_bytes,
        "the sealed service credential is the freshly minted secret, byte-for-byte"
    );

    // And it round-trips back to the exact JSON the mock login page minted.
    let recovered: Value = serde_json::from_slice(&sealed_bytes).expect("json");
    assert_eq!(
        recovered, minted,
        "recovered the freshly refreshed figma secret"
    );
    assert_eq!(
        recovered["token"], "figd_FRESH-from-figma-login-d7",
        "vault now serves the freshly minted token"
    );

    // The vault lists exactly the one sealed service-credential id.
    let ids = {
        let v = ah_vault::Vault::open(&creds);
        v.service_credential_ids().expect("list ids")
    };
    assert_eq!(ids, vec![ah_vault::svc_object_id("figma-pat", "figma")]);
}
