// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The native re-login guard for Codex accounts, over a real vault (`credentials.codex.reauth-policy`).
//!
//! No mock. The vault, its sealing and the custody object are real. The guard reads only whether
//! the custody object exists, so no codex login runs and no provider is contacted.

use ah_cli::credentials::codex_refresh::{guard_native_relogin, in_custody_on_this_host};
use ah_credentials::CredentialsConfig;
use ah_credentials::config::CodexCredentialsConfig;
use ah_vault::Vault;

const PASS: &str = "correct-horse-battery-staple";
const ACCOUNT: &str = "codex-work";

fn config(dir: &std::path::Path, policy: Option<&str>) -> CredentialsConfig {
    CredentialsConfig {
        storage_path: Some(dir.to_path_buf()),
        codex: CodexCredentialsConfig {
            form_automation: false,
            host_id: Some("high-mem-server".into()),
            reauth_policy: policy.map(str::to_string),
        },
        ..Default::default()
    }
}

fn vault_with_custody(dir: &std::path::Path, present: bool) {
    let mut vault = Vault::open(dir.to_path_buf());
    vault.create_first_device(PASS, "reauth-policy-test").unwrap();
    if present {
        vault.unlock(PASS).unwrap();
        vault
            .seal_service_credential(ACCOUNT, "codex-oauth", br#"{"schema":"codex-account/v1"}"#)
            .unwrap();
        vault.lock();
    }
}

#[test]
fn an_account_in_custody_refuses_native_relogin_by_default() {
    let dir = tempfile::tempdir().unwrap();
    vault_with_custody(dir.path(), true);
    let cfg = config(dir.path(), None);
    assert!(in_custody_on_this_host(&cfg, ACCOUNT).unwrap());
    let err = guard_native_relogin(&cfg, ACCOUNT).unwrap_err().to_string();
    assert!(err.contains("--method codex-device"), "{err}");
    assert!(err.contains("second token family"), "{err}");
}

#[test]
fn an_account_not_yet_in_custody_may_use_native_relogin_by_default() {
    let dir = tempfile::tempdir().unwrap();
    vault_with_custody(dir.path(), false);
    let cfg = config(dir.path(), None);
    assert!(!in_custody_on_this_host(&cfg, ACCOUNT).unwrap());
    guard_native_relogin(&cfg, ACCOUNT).expect("native allowed before adoption");
}

#[test]
fn device_only_refuses_native_even_before_adoption() {
    let dir = tempfile::tempdir().unwrap();
    vault_with_custody(dir.path(), false);
    let cfg = config(dir.path(), Some("device-only"));
    assert!(guard_native_relogin(&cfg, ACCOUNT).is_err());
}

#[test]
fn an_unknown_policy_is_refused_not_guessed() {
    let dir = tempfile::tempdir().unwrap();
    vault_with_custody(dir.path(), false);
    let cfg = config(dir.path(), Some("native-always"));
    let err = guard_native_relogin(&cfg, ACCOUNT).unwrap_err().to_string();
    assert!(err.contains("native-always"), "{err}");
}

#[test]
fn no_vault_means_nothing_is_in_custody() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(dir.path(), None);
    assert!(!in_custody_on_this_host(&cfg, ACCOUNT).unwrap());
}
