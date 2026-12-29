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

use std::{
    fs::{File, metadata},
    io::Write,
    path::{Path, PathBuf},
    sync::Mutex,
};

use ah_ampa_ui_adapter_sdk::{MouseMotionOpts, Primitive, PrimitiveError, TypingCadenceOpts};
use ah_cli::credentials::refresh::refresh_service_credential_via_primitive;
use ah_cli::credentials::refresh_adapter::LoginInput;
use ah_credentials::CredentialsConfig;
use async_trait::async_trait;
use serde_json::{Value, json};
use tempfile::tempdir;
use uuid::Uuid;

struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let mut path = std::env::temp_dir();
        path.push(format!("ah-cli-refresh-{name}-{}.log", Uuid::new_v4()));
        let file = File::create(&path).expect("create log file");
        Self { path, file }
    }

    fn record(&mut self, message: impl AsRef<str>) {
        writeln!(self.file, "{}", message.as_ref()).expect("write log line");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = metadata(&self.path).map(|metadata| metadata.len()).unwrap_or(0);
            let mut stderr = std::io::stderr().lock();
            let _ = writeln!(stderr, "test log: {} ({} bytes)", self.path.display(), size);
        }
    }
}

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

fn credentials_dir(ah_home: &Path) -> PathBuf {
    ah_home.join("credentials")
}

fn creds_config(ah_home: &Path) -> CredentialsConfig {
    CredentialsConfig {
        // `AH_HOME` intentionally takes precedence over `base_config_dir` in
        // production. Use the dedicated test override so this fixture remains
        // isolated even when the test runner provides its own `AH_HOME`.
        ah_home_override: Some(ah_home.to_path_buf()),
        ..CredentialsConfig::default()
    }
}

// =============================================================================
// e2e_local_refresh_service_seals_into_vault
// =============================================================================

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_local_refresh_service_seals_into_vault() {
    const PASSPHRASE: &str = "svc-refresh-passphrase-d7";

    let mut log = TestLog::new("service-seals-into-vault");
    let home = tempdir().expect("tempdir");
    let creds = credentials_dir(home.path());
    log.record(format!("test home: {}", home.path().display()));
    log.record(format!("credentials directory: {}", creds.display()));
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
    // It names another credential: what is sealed has the name and service of the refresh.
    let page = json!({
        "name": "a-name-from-the-page",
        "kind": "bearer_token",
        "token": "figd_FRESH-from-figma-login-d7",
    });
    let mut minted = page.clone();
    minted["name"] = "figma-pat".into();
    minted["service"] = "figma".into();
    let primitive = MockLoginPagePrimitive::new(page);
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
    log.record(format!(
        "sealed credential: service={}, name={}, object_id={}",
        report.service, report.name, report.object_id
    ));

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
    log.record(format!("adapter actions: {actions:?}"));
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
    // back via open_service_credential, under the name and service of the refresh.
    let expected_bytes = serde_json::to_vec(&minted).expect("serialize minted");
    let sealed_bytes = {
        let mut v = ah_vault::Vault::open(&creds);
        v.unlock(PASSPHRASE).expect("unlock");
        v.open_service_credential("figma-pat", "figma")
            .expect("open sealed service credential")
    };
    assert_eq!(
        sealed_bytes, expected_bytes,
        "the sealed service credential is the freshly minted secret, named as it was asked for"
    );

    // And it parses back to the JSON the mock login page minted, with that name and service.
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
    log.record("e2e_local_refresh_service_seals_into_vault: PASSED");
}
