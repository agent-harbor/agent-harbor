// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Real registry/storage tests for creation-bound supervision references. These
//! do not mock storage, encryption, account selection, or credential material.

use ah_credentials::{
    Account, AccountCredentialReference, AccountRegistry, AgentSoftware, CredentialReferenceError,
    CredentialsConfig, storage,
};
use std::{io::Write as _, path::PathBuf};

struct TestLog(PathBuf);

impl TestLog {
    fn new(name: &str) -> Self {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "ah-credential-reference-{name}-{}-{nonce}.log",
            std::process::id()
        ));
        std::fs::write(&path, format!("starting {name}\n")).unwrap();
        Self(path)
    }

    fn record(&self, message: &str) {
        writeln!(
            std::fs::OpenOptions::new().append(true).open(&self.0).unwrap(),
            "{message}"
        )
        .unwrap();
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.0).map(|m| m.len()).unwrap_or_default();
            let _ = writeln!(
                std::io::stderr(),
                "test log: {} ({size} bytes)",
                self.0.display()
            );
        }
    }
}

fn config(root: &tempfile::TempDir) -> CredentialsConfig {
    CredentialsConfig {
        storage_path: Some(root.path().join("credentials")),
        ..Default::default()
    }
}

async fn save_account(config: &CredentialsConfig, account: &Account) {
    let registry = AccountRegistry::new(config.clone());
    registry.load().await.unwrap();
    registry.add_account(account.clone()).await.unwrap();
    registry.save().await.unwrap();
}

/// @spec specs/Public/Agent-Session-Supervision.md#3-durable-supervision-record
#[tokio::test]
async fn test_account_credential_reference_reopens_exact_account_without_fallback() {
    let log = TestLog::new("exact-reopen");
    let root = tempfile::tempdir().unwrap();
    let mut config = config(&root);
    let selected = Account::new("selected".into(), AgentSoftware::Codex);
    let mut other = Account::new("other".into(), AgentSoftware::Codex);
    other.add_alias("selected-alias".into());
    save_account(&config, &selected).await;
    save_account(&config, &other).await;
    save_account(
        &config,
        &Account::new("selected".into(), AgentSoftware::Claude),
    )
    .await;
    let payload = serde_json::json!({"OPENAI_API_KEY": "selected-secret-canary"});
    storage::write_account_credentials(&config, &selected, &payload, None, None)
        .await
        .unwrap();
    storage::write_account_credentials(
        &config,
        &other,
        &serde_json::json!({"OPENAI_API_KEY": "other-secret-canary"}),
        None,
        None,
    )
    .await
    .unwrap();
    config.default_accounts.insert("codex".into(), other.name.clone());

    let reference = AccountCredentialReference::new(&selected).unwrap();
    let persisted = serde_json::to_string(&reference).unwrap();
    assert!(!persisted.contains("secret-canary"));
    let reopened: AccountCredentialReference = serde_json::from_str(&persisted).unwrap();
    assert_eq!(reopened, reference);
    assert_eq!(reopened.account_name(), "selected");
    assert_eq!(reopened.agent(), AgentSoftware::Codex);
    assert_eq!(
        reopened.resolve_account(&config, AgentSoftware::Codex).await.unwrap(),
        selected
    );
    assert_eq!(
        reopened.read_credentials(&config, AgentSoftware::Codex, None).await.unwrap(),
        payload
    );
    assert_eq!(
        reopened.resolve_account(&config, AgentSoftware::Claude).await.unwrap_err(),
        CredentialReferenceError::AccountChanged
    );
    // The syntax itself cannot know whether a name is currently an alias.
    // Give the alias the exact target account's creation binding so switching
    // to alias-aware lookup would incorrectly succeed (not merely fail later
    // on an unrelated timestamp mismatch).
    let alias_reference = AccountCredentialReference::new(&other)
        .unwrap()
        .to_string()
        .replace("/other/", "/selected-alias/")
        .parse::<AccountCredentialReference>()
        .unwrap();
    assert_eq!(
        alias_reference
            .resolve_account(&config, AgentSoftware::Codex)
            .await
            .unwrap_err(),
        CredentialReferenceError::AccountMissing
    );
    log.record("serialized reference reopened selected name/agent, ignoring newer/default/alias and same-name other-agent accounts");

    // Refresh changes the material, not the admitted account identity. A saved
    // reference must read current credentials rather than a captured token.
    let refreshed = serde_json::json!({"OPENAI_API_KEY": "refreshed-secret-canary"});
    storage::write_account_credentials(&config, &selected, &refreshed, None, None)
        .await
        .unwrap();
    assert_eq!(
        reopened.read_credentials(&config, AgentSoftware::Codex, None).await.unwrap(),
        refreshed
    );
    log.record("same-account refresh remained readable through the unchanged reference");

    // These are advisory health states, not proof that an account can/cannot
    // refresh a native token. Preserve explicit-selection behavior; the real
    // provider/projection path decides usability rather than choosing a new
    // identity based on cached health metadata.
    let mut saved_registry = storage::load_registry(&config).await.unwrap();
    for status in [
        ah_credentials::AccountStatus::Inactive,
        ah_credentials::AccountStatus::Expired,
        ah_credentials::AccountStatus::Error,
        ah_credentials::AccountStatus::Active,
    ] {
        saved_registry
            .accounts
            .iter_mut()
            .find(|account| account.name == "selected" && account.agent == AgentSoftware::Codex)
            .unwrap()
            .status = status.clone();
        storage::save_registry(&config, &saved_registry).await.unwrap();
        assert_eq!(
            reopened.resolve_account(&config, AgentSoftware::Codex).await.unwrap().status,
            status
        );
    }
    log.record(
        "cached account health status did not become a fallback or terminal-usability decision",
    );

    let registry = AccountRegistry::new(config.clone());
    registry.load().await.unwrap();
    registry
        .remove_account_by_name_and_agent("selected", &AgentSoftware::Codex)
        .await
        .unwrap();
    registry.save().await.unwrap();
    drop(registry);
    assert_eq!(
        reopened
            .read_credentials(&config, AgentSoftware::Codex, None)
            .await
            .unwrap_err(),
        CredentialReferenceError::AccountMissing
    );
    let mut replacement = selected.clone();
    replacement.created += chrono::Duration::seconds(1);
    replacement.last_used = replacement.created;
    save_account(&config, &replacement).await;
    assert_eq!(
        reopened
            .read_credentials(&config, AgentSoftware::Codex, None)
            .await
            .unwrap_err(),
        CredentialReferenceError::AccountChanged
    );
    log.record(
        "missing and deleted/recreated accounts refused, without default/environment fallback",
    );
}

/// @spec specs/Public/Agent-Session-Supervision.md#ss-3-blocked-recovery-is-non-terminal
#[tokio::test]
async fn test_account_credential_reference_locked_and_unreadable_are_secret_safe_blockers() {
    let log = TestLog::new("locked-redaction");
    let root = tempfile::tempdir().unwrap();
    let config = config(&root);
    let mut selected = Account::new("encrypted".into(), AgentSoftware::Codex);
    selected.encrypted = true;
    save_account(&config, &selected).await;
    let payload = serde_json::json!({"OPENAI_API_KEY": "encrypted-secret-canary"});
    storage::write_account_credentials(&config, &selected, &payload, Some("unlock-canary"), None)
        .await
        .unwrap();
    let reference = AccountCredentialReference::new(&selected).unwrap();
    // Metadata resolution does not force an early unlock during admission.
    assert!(
        reference
            .resolve_account(&config, AgentSoftware::Codex)
            .await
            .unwrap()
            .encrypted
    );
    let locked = reference
        .read_credentials(&config, AgentSoftware::Codex, None)
        .await
        .unwrap_err();
    assert_eq!(locked, CredentialReferenceError::Locked);
    assert_eq!(
        reference
            .read_credentials(&config, AgentSoftware::Codex, Some("unlock-canary"))
            .await
            .unwrap(),
        payload
    );
    assert_eq!(
        reference
            .read_credentials(&config, AgentSoftware::Codex, Some("wrong-unlock-canary"))
            .await
            .unwrap_err(),
        CredentialReferenceError::Unavailable
    );
    log.record("encrypted metadata resolves without unlock; real encrypted read blocks locked, unlocks with passphrase, rejects wrong passphrase");

    let plain = Account::new("malformed".into(), AgentSoftware::Codex);
    save_account(&config, &plain).await;
    storage::write_credential_file(
        &config,
        &plain.name,
        &plain.agent,
        false,
        br#"{"secret":"payload-secret-canary",INVALID}"#,
    )
    .await
    .unwrap();
    let plain_ref = AccountCredentialReference::new(&plain).unwrap();
    let unreadable = plain_ref
        .read_credentials(&config, AgentSoftware::Codex, None)
        .await
        .unwrap_err();
    assert_eq!(unreadable, CredentialReferenceError::Unavailable);
    std::fs::remove_file(
        storage::credential_file_path(&config, &plain.name, &plain.agent, false).unwrap(),
    )
    .unwrap();
    assert_eq!(
        plain_ref
            .read_credentials(&config, AgentSoftware::Codex, None)
            .await
            .unwrap_err(),
        unreadable
    );
    // TOML decoder diagnostics can embed a source line; never propagate those
    // errors to supervision, even though registry metadata is normally public.
    std::fs::write(
        config.accounts_file().unwrap(),
        "secret = payload-secret-canary INVALID",
    )
    .unwrap();
    assert_eq!(
        reference.resolve_account(&config, AgentSoftware::Codex).await.unwrap_err(),
        unreadable
    );
    for error in [
        locked,
        unreadable,
        CredentialReferenceError::AccountMissing,
        CredentialReferenceError::AccountChanged,
    ] {
        let blocker = error.recovery_blocker();
        assert_eq!(
            blocker.kind,
            ah_domain_types::BlockedRecoveryKind::CredentialUnavailable
        );
        assert!(blocker.retryable);
        assert!(!blocker.automatic_attempts_exhausted);
        let diagnostic = format!(
            "{error:?} {error} {}",
            serde_json::to_string(&blocker).unwrap()
        );
        assert!(!diagnostic.contains("canary"));
    }
    log.record("missing and malformed payload/registry stay retryable; Display, Debug and blocker JSON do not expose secret/parser source");
}

/// @spec specs/Public/Agent-Session-Supervision.md#3-durable-supervision-record
#[test]
fn test_account_credential_reference_rejects_noncanonical_or_untrusted_identity() {
    let log = TestLog::new("canonical-parser");
    let account = Account::new("selected".into(), AgentSoftware::Codex);
    let reference = AccountCredentialReference::new(&account).unwrap().to_string();
    for invalid in [
        "explicit-llm-api-key".to_owned(),
        "credential-ref:account/v2/codex/selected/now".to_owned(),
        reference.replace("/selected/", "/../"),
        reference.replace("/selected/", "/%2fetc%2fpasswd/"),
        reference.replace("/codex/", "/cloud-codex/"),
        reference.replace("/codex/", "/unknown-agent/"),
        reference.replace('Z', "+00:00"),
        format!("{reference}/extra"),
        format!("{reference}\n"),
        format!("credential-ref:{}", "input-secret-canary".repeat(100)),
    ] {
        let error = invalid.parse::<AccountCredentialReference>().unwrap_err();
        assert_eq!(error, CredentialReferenceError::InvalidReference);
        assert!(!format!("{error:?} {error}").contains("canary"));
        let json = serde_json::to_string(&invalid).unwrap();
        let serde_error = serde_json::from_str::<AccountCredentialReference>(&json).unwrap_err();
        assert!(!serde_error.to_string().contains("canary"));
    }
    log.record("unknown versions/agents, traversal, encoded paths, alternate timestamp spelling, extra components and oversized secret-bearing input rejected by parser and serde");
}
