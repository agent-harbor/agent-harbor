// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use ah_agents::{AcquisitionOptions, CredentialAcquirer};
use ah_cli::credentials::AcquisitionService;
use ah_credentials_tests::TestCredentialsFixture;
use async_trait::async_trait;
use chrono::Utc;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::process::Child;

static LOG_COUNTER: AtomicUsize = AtomicUsize::new(0);

fn log_path(test: &str) -> PathBuf {
    let n = LOG_COUNTER.fetch_add(1, Ordering::SeqCst);
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system clock should be after Unix epoch")
        .as_nanos();
    let path = std::env::temp_dir().join(format!(
        "ah-cli-creds-{test}-{}-{nonce}-{n}.log",
        std::process::id()
    ));
    std::fs::write(&path, format!("log for {}\n", test)).ok();
    path
}

struct FixtureAcquirer {
    agent: &'static str,
    payload: serde_json::Value,
}

#[async_trait]
impl CredentialAcquirer for FixtureAcquirer {
    fn agent_kind(&self) -> &'static str {
        self.agent
    }

    async fn launch_for_login(&self, home_dir: &Path) -> ah_agents::AgentResult<Child> {
        let path = credential_path(self.agent, home_dir);
        if let Some(parent) = path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        let bytes = serde_json::to_vec(&self.payload)
            .map_err(|e| ah_agents::AgentError::OutputParsingFailed(e.to_string()))?;
        tokio::fs::write(&path, bytes).await?;

        tokio::process::Command::new("sh")
            .arg("-c")
            .arg("exit 0")
            .spawn()
            .map_err(ah_agents::AgentError::ProcessSpawnFailed)
    }

    async fn extract_credentials(
        &self,
        home_dir: &Path,
    ) -> ah_agents::AgentResult<serde_json::Value> {
        let path = credential_path(self.agent, home_dir);
        let content = tokio::fs::read_to_string(&path).await?;
        serde_json::from_str(&content)
            .map_err(|e| ah_agents::AgentError::OutputParsingFailed(e.to_string()))
    }
}

fn credential_path(agent: &str, home: &Path) -> PathBuf {
    match agent {
        "claude" => home.join(".config/claude/auth.json"),
        "cursor" => home.join(".config/cursor/auth.json"),
        "agy" | "antigravity" => home.join(".gemini/antigravity-cli/antigravity-oauth-token"),
        _ => home.join(".codex/auth.json"),
    }
}

/// Tests credential acquisition stores credentials and registers account.
#[tokio::test]
async fn stores_acquired_credentials_and_account() {
    let _log = log_path("stores_acquired_credentials_and_account");
    let fixture = TestCredentialsFixture::new().await;
    let service = AcquisitionService::new(fixture.config.clone());

    let acquirer = FixtureAcquirer {
        agent: "codex",
        payload: serde_json::json!({"api_key": "sk-test-999"}),
    };

    let stored = service
        .acquire_and_store(
            &acquirer,
            "codex-work",
            false,
            None,
            Some(AcquisitionOptions::with_temp_root(fixture.temp_dir_path())),
        )
        .await
        .expect("acquisition should succeed");

    assert_eq!(stored.account.name, "codex-work");
    assert!(stored.credential_file.exists());
    let on_disk = tokio::fs::read_to_string(&stored.credential_file).await.unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&on_disk).unwrap();
    assert_eq!(parsed["api_key"], "sk-test-999");

    let registry_content = tokio::fs::read_to_string(fixture.accounts_file()).await.unwrap();
    assert!(
        registry_content.contains("codex-work"),
        "account should be written to registry"
    );
    assert_eq!(stored.account.status, ah_credentials::AccountStatus::Active);
}

/// Tests credential acquisition stores credentials and registers account for AntiGravity (agy).
#[tokio::test]
async fn stores_acquired_credentials_and_account_agy() {
    let _log = log_path("stores_acquired_credentials_and_account_agy");
    let fixture = TestCredentialsFixture::new().await;
    let service = AcquisitionService::new(fixture.config.clone());

    let acquirer = FixtureAcquirer {
        agent: "agy",
        payload: serde_json::json!({"api_key": "agy-test-key-123"}),
    };

    let stored = service
        .acquire_and_store(
            &acquirer,
            "agy-work",
            false,
            None,
            Some(AcquisitionOptions::with_temp_root(fixture.temp_dir_path())),
        )
        .await
        .expect("acquisition should succeed");

    assert_eq!(stored.account.name, "agy-work");
    assert!(stored.credential_file.exists());
    let on_disk = tokio::fs::read_to_string(&stored.credential_file).await.unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&on_disk).unwrap();
    assert_eq!(parsed["api_key"], "agy-test-key-123");

    let registry_content = tokio::fs::read_to_string(fixture.accounts_file()).await.unwrap();
    assert!(
        registry_content.contains("agy-work"),
        "account should be written to registry"
    );
    assert_eq!(stored.account.status, ah_credentials::AccountStatus::Active);
}

/// Tests credential acquisition marks accounts as Expired when token expired.
#[tokio::test]
async fn marks_expired_accounts() {
    let _log = log_path("marks_expired_accounts");
    let fixture = TestCredentialsFixture::new().await;
    let service = AcquisitionService::new(fixture.config.clone());

    let expired = (Utc::now() - chrono::Duration::hours(1)).to_rfc3339();
    let acquirer = FixtureAcquirer {
        agent: "claude",
        payload: serde_json::json!({"expires_at": expired}),
    };

    let stored = service
        .acquire_and_store(
            &acquirer,
            "claude-personal",
            false,
            None,
            Some(AcquisitionOptions::with_temp_root(fixture.temp_dir_path())),
        )
        .await
        .expect("acquisition should succeed");

    assert_eq!(
        stored.account.status,
        ah_credentials::AccountStatus::Expired
    );
}

// =============================================================================
// M4 Verification: Reauth flow tests
// =============================================================================

/// Tests reauth flow updates last_used timestamp and refreshes credentials.
///
/// This test verifies:
/// 1. Initial acquisition sets a baseline timestamp
/// 2. Simulating a reauth (re-acquisition) updates the last_used timestamp
/// 3. Credentials are refreshed with new payload
#[tokio::test]
async fn reauth_updates_timestamp_and_refreshes_credentials() {
    let log = log_path("reauth_updates_timestamp");
    let fixture = TestCredentialsFixture::new().await;
    let service = AcquisitionService::new(fixture.config.clone());

    // Initial acquisition
    let initial_acquirer = FixtureAcquirer {
        agent: "codex",
        payload: serde_json::json!({"api_key": "sk-initial-key", "version": 1}),
    };

    let initial_stored = service
        .acquire_and_store(
            &initial_acquirer,
            "reauth-test-acct",
            false,
            None,
            Some(AcquisitionOptions::with_temp_root(fixture.temp_dir_path())),
        )
        .await
        .expect("initial acquisition should succeed");

    let initial_last_used = initial_stored.account.last_used;
    let initial_credential_path = initial_stored.credential_file.clone();

    // Read initial credentials to verify content
    let initial_creds: serde_json::Value =
        serde_json::from_str(&tokio::fs::read_to_string(&initial_credential_path).await.unwrap())
            .unwrap();
    assert_eq!(initial_creds["api_key"], "sk-initial-key");
    assert_eq!(initial_creds["version"], 1);

    // Small delay to ensure timestamp difference
    tokio::time::sleep(std::time::Duration::from_millis(10)).await;

    // Simulate reauth by removing old account first (as reauth command does)
    {
        let registry = ah_credentials::AccountRegistry::new(fixture.config.clone());
        registry.load().await.unwrap();
        registry.remove_account("reauth-test-acct").await.unwrap();
        registry.save().await.unwrap();
    }

    // Reauth with new credentials
    let reauth_acquirer = FixtureAcquirer {
        agent: "codex",
        payload: serde_json::json!({"api_key": "sk-refreshed-key", "version": 2}),
    };

    let reauth_stored = service
        .acquire_and_store(
            &reauth_acquirer,
            "reauth-test-acct",
            false,
            None,
            Some(AcquisitionOptions::with_temp_root(fixture.temp_dir_path())),
        )
        .await
        .expect("reauth acquisition should succeed");

    // Verify timestamp was updated
    let reauth_last_used = reauth_stored.account.last_used;
    assert!(
        reauth_last_used > initial_last_used,
        "Reauth should update last_used timestamp. Initial: {:?}, After reauth: {:?}",
        initial_last_used,
        reauth_last_used
    );

    // Verify credentials were refreshed
    let refreshed_creds: serde_json::Value = serde_json::from_str(
        &tokio::fs::read_to_string(&reauth_stored.credential_file).await.unwrap(),
    )
    .unwrap();
    assert_eq!(
        refreshed_creds["api_key"], "sk-refreshed-key",
        "Credentials should be refreshed after reauth"
    );
    assert_eq!(
        refreshed_creds["version"], 2,
        "Credential version should be updated"
    );

    // Verify account is still active
    assert_eq!(
        reauth_stored.account.status,
        ah_credentials::AccountStatus::Active
    );

    // Log success
    tokio::fs::write(&log, "reauth test passed\n").await.unwrap();
}

/// Tests reauth from expired status transitions to active with fresh credentials.
#[tokio::test]
async fn reauth_from_expired_becomes_active() {
    let log = log_path("reauth_expired_to_active");
    let fixture = TestCredentialsFixture::new().await;
    let service = AcquisitionService::new(fixture.config.clone());

    // Initial acquisition with expired token
    let expired_time = (Utc::now() - chrono::Duration::hours(2)).to_rfc3339();
    let expired_acquirer = FixtureAcquirer {
        agent: "claude",
        payload: serde_json::json!({"token": "old-token", "expires_at": expired_time}),
    };

    let expired_stored = service
        .acquire_and_store(
            &expired_acquirer,
            "expired-reauth-acct",
            false,
            None,
            Some(AcquisitionOptions::with_temp_root(fixture.temp_dir_path())),
        )
        .await
        .expect("expired acquisition should succeed");

    assert_eq!(
        expired_stored.account.status,
        ah_credentials::AccountStatus::Expired,
        "Initial account should be marked as expired"
    );

    let expired_last_used = expired_stored.account.last_used;

    // Remove the account to simulate reauth
    {
        let registry = ah_credentials::AccountRegistry::new(fixture.config.clone());
        registry.load().await.unwrap();
        registry.remove_account("expired-reauth-acct").await.unwrap();
        registry.save().await.unwrap();
    }

    tokio::time::sleep(std::time::Duration::from_millis(10)).await;

    // Reauth with fresh (non-expired) credentials
    let fresh_time = (Utc::now() + chrono::Duration::hours(24)).to_rfc3339();
    let fresh_acquirer = FixtureAcquirer {
        agent: "claude",
        payload: serde_json::json!({"token": "fresh-token", "expires_at": fresh_time}),
    };

    let fresh_stored = service
        .acquire_and_store(
            &fresh_acquirer,
            "expired-reauth-acct",
            false,
            None,
            Some(AcquisitionOptions::with_temp_root(fixture.temp_dir_path())),
        )
        .await
        .expect("fresh acquisition should succeed");

    // Verify status transitioned to Active
    assert_eq!(
        fresh_stored.account.status,
        ah_credentials::AccountStatus::Active,
        "Reauthed account should be active after getting fresh credentials"
    );

    // Verify timestamp was updated
    assert!(
        fresh_stored.account.last_used > expired_last_used,
        "Reauth should update last_used timestamp"
    );

    // Verify new credentials are stored
    let fresh_creds: serde_json::Value = serde_json::from_str(
        &tokio::fs::read_to_string(&fresh_stored.credential_file).await.unwrap(),
    )
    .unwrap();
    assert_eq!(
        fresh_creds["token"], "fresh-token",
        "Fresh token should be stored"
    );

    tokio::fs::write(&log, "reauth expired->active test passed\n").await.unwrap();
}

/// Tests reauth preserves encryption settings from original account.
#[tokio::test]
async fn reauth_preserves_encryption_setting() {
    let log = log_path("reauth_preserves_encryption");
    let fixture = TestCredentialsFixture::new().await;
    let service = AcquisitionService::new(fixture.config.clone());

    // Initial acquisition with encryption
    let initial_acquirer = FixtureAcquirer {
        agent: "codex",
        payload: serde_json::json!({"api_key": "sk-encrypted-initial"}),
    };

    let initial_stored = service
        .acquire_and_store(
            &initial_acquirer,
            "encrypted-reauth-acct",
            true, // encrypted
            Some("test-passphrase"),
            Some(AcquisitionOptions::with_temp_root(fixture.temp_dir_path())),
        )
        .await
        .expect("encrypted acquisition should succeed");

    assert!(
        initial_stored.account.encrypted,
        "Initial account should be encrypted"
    );

    // Verify encrypted file exists (should have .enc extension)
    assert!(
        initial_stored.credential_file.extension() == Some(std::ffi::OsStr::new("enc")),
        "Encrypted credential file should have .enc extension"
    );

    // Remove account for reauth simulation
    {
        let registry = ah_credentials::AccountRegistry::new(fixture.config.clone());
        registry.load().await.unwrap();
        registry.remove_account("encrypted-reauth-acct").await.unwrap();
        registry.save().await.unwrap();
    }

    // Reauth with same encryption setting
    let reauth_acquirer = FixtureAcquirer {
        agent: "codex",
        payload: serde_json::json!({"api_key": "sk-encrypted-refreshed"}),
    };

    let reauth_stored = service
        .acquire_and_store(
            &reauth_acquirer,
            "encrypted-reauth-acct",
            true, // keep encryption
            Some("test-passphrase"),
            Some(AcquisitionOptions::with_temp_root(fixture.temp_dir_path())),
        )
        .await
        .expect("encrypted reauth should succeed");

    assert!(
        reauth_stored.account.encrypted,
        "Reauthed account should remain encrypted"
    );

    // Verify encrypted file still has .enc extension
    assert!(
        reauth_stored.credential_file.extension() == Some(std::ffi::OsStr::new("enc")),
        "Reauthed credential file should have .enc extension"
    );

    // Decrypt and verify new credentials
    let encrypted_bytes = tokio::fs::read(&reauth_stored.credential_file).await.unwrap();
    let decrypted = ah_credentials::decrypt_credential_data(&encrypted_bytes, "test-passphrase")
        .expect("Decryption should succeed");

    assert_eq!(
        decrypted["api_key"], "sk-encrypted-refreshed",
        "Decrypted credentials should contain refreshed key"
    );

    tokio::fs::write(&log, "reauth encryption preservation test passed\n")
        .await
        .unwrap();
}

/// M18: `ah credentials import agy` must read the OAuth token `agy` actually
/// writes.
///
/// The milestone named this `test_credentials_add_agy_imports_auth_json`, but
/// there is no `auth.json` in any `agy` installation — credentials live at
/// `~/.gemini/antigravity-cli/antigravity-oauth-token` as
/// `{"auth_method":"consumer","token":{"access_token":...}}`. This asserts
/// the real file, and that a token-less file is rejected rather than stored as
/// a credential that fails silently at launch.
#[tokio::test]
async fn test_credentials_import_agy_reads_oauth_token() {
    use ah_agents::CredentialAcquirer;
    use ah_agents::antigravity::AntiGravityAgent;

    let temp = tempfile::tempdir().expect("temp dir");
    let home = temp.path();
    let token_dir = home.join(".gemini/antigravity-cli");
    std::fs::create_dir_all(&token_dir).expect("token dir");
    let log = log_path("credentials_import_agy_reads_oauth_token");

    // A well-formed token file imports cleanly.
    std::fs::write(
        token_dir.join("antigravity-oauth-token"),
        r#"{"auth_method":"consumer","token":{"access_token":"ya29.fixture-token","token_type":"Bearer","refresh_token":"refresh","expiry":"2099-01-01T00:00:00Z"}}"#,
    )
    .expect("write token");

    let agent = AntiGravityAgent::new();
    let credentials = agent
        .extract_credentials(home)
        .await
        .expect("a well-formed OAuth token must import");
    assert_eq!(credentials["token"]["access_token"], "ya29.fixture-token");
    assert_eq!(credentials["auth_method"], "consumer");

    // A token-less file must be rejected, not stored.
    std::fs::write(
        token_dir.join("antigravity-oauth-token"),
        r#"{"auth_method":"consumer","token":{"refresh_token":"refresh"}}"#,
    )
    .expect("write token");
    let error = agent
        .extract_credentials(home)
        .await
        .expect_err("a token-less credential file must not import");
    std::fs::write(
        &log,
        format!("credentials={credentials}\ninvalid_error={error}\n"),
    )
    .expect("write agy credential import test log");
    assert!(
        error.to_string().contains("non-empty `token.access_token`"),
        "got: {error}; log={} size={} bytes",
        log.display(),
        std::fs::metadata(&log).map(|metadata| metadata.len()).unwrap_or(0)
    );
}
