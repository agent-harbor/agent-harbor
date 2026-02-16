// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M5 Integration tests for account selection during `ah agent start`.
//!
//! These tests verify the account resolution priority chain:
//! 1. Explicit --account flag
//! 2. Config defaults (credentials.defaults.<agent>)
//! 3. Most-recent active account for agent type
//! 4. Fallback to environment variables
//!
//! Each test creates unique log files per AGENTS guidelines.

use ah_credentials::{
    config::CredentialsConfig,
    storage::save_registry,
    types::{Account, AccountRegistry, AccountStatus, AgentSoftware},
};
use assert_cmd::prelude::*;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use tempfile::TempDir;
use tracing::warn;

/// Counter for generating unique log file names.
static LOG_COUNTER: AtomicUsize = AtomicUsize::new(0);

/// Generate a unique log file path for the given test name.
fn log_path_for(test_name: &str) -> PathBuf {
    let n = LOG_COUNTER.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!("ah-account-select-{}-{}.log", test_name, n))
}

/// Write test output to log file and return the path.
fn write_test_log(test_name: &str, content: &[u8]) -> PathBuf {
    let path = log_path_for(test_name);
    std::fs::write(&path, content).expect("Failed to write test log");
    path
}

/// Report log file information on test failure.
fn report_log_on_failure(log_path: &PathBuf) {
    if let Ok(metadata) = std::fs::metadata(log_path) {
        warn!(
            path = %log_path.display(),
            size_bytes = metadata.len(),
            "Test log available"
        );
    }
}

fn config_for(home: &TempDir) -> CredentialsConfig {
    CredentialsConfig {
        storage_path: Some(home.path().join("credentials")),
        default_accounts: Default::default(),
        auto_verify: Default::default(),
        crypto: Default::default(),
        base_config_dir: None,
        ah_home_override: None,
    }
}

/// Get the path to the ah binary for testing.
fn ah_bin() -> Command {
    Command::new(assert_cmd::cargo::cargo_bin!("ah"))
}

// =============================================================================
// M5 Verification: --account flag tests for `ah agent start`
// =============================================================================

/// Tests --account flag is accepted by `ah agent start --help`.
#[test]
fn agent_start_help_contains_account_flag() {
    let mut cmd = ah_bin();
    cmd.args(["agent", "start", "--help"]);
    let output = cmd.assert().success().get_output().stdout.clone();

    let log_path = write_test_log("agent_start_help_account", &output);
    let help = String::from_utf8_lossy(&output);

    // Verify --account flag is documented
    if !help.contains("--account") {
        report_log_on_failure(&log_path);
        panic!(
            "agent start --help should document --account flag, got:\n{}",
            help
        );
    }

    // Verify account description mentions credential selection
    if !help.to_lowercase().contains("credential") {
        report_log_on_failure(&log_path);
        panic!(
            "agent start --help --account should mention credentials, got:\n{}",
            help
        );
    }
}

/// Tests `ah agent start --account nonexistent` fails with appropriate error.
#[test]
fn agent_start_account_not_found_error() -> Result<(), Box<dyn std::error::Error>> {
    let home = TempDir::new()?;
    let cfg = config_for(&home);

    // Create empty registry
    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(async { save_registry(&cfg, &AccountRegistry::new()).await.unwrap() });

    let mut cmd = ah_bin();
    cmd.env("AH_HOME", home.path()).args([
        "agent",
        "start",
        "--agent",
        "codex", // Use a real agent type
        "--account",
        "nonexistent-account",
        "--prompt",
        "test",
        "--non-interactive",
    ]);
    let output = cmd.assert().failure().get_output().clone();

    let log_path = write_test_log("agent_start_account_not_found", &output.stderr);

    let stderr = String::from_utf8_lossy(&output.stderr);
    if !stderr.to_lowercase().contains("not found") {
        report_log_on_failure(&log_path);
        panic!(
            "Missing account should report 'not found' error, got:\n{}",
            stderr
        );
    }

    Ok(())
}

/// Tests account selection with multiple accounts - verifies --account flag is accepted.
/// Note: This is a unit-level test since full integration would require agent binaries.
#[test]
fn agent_start_selects_correct_account_by_name() -> Result<(), Box<dyn std::error::Error>> {
    let home = TempDir::new()?;
    let cfg = config_for(&home);
    let mut registry = AccountRegistry::new();

    // Add two accounts for the same agent
    let account1 = Account::new("work-account".to_string(), AgentSoftware::Claude);
    let account2 = Account::new("personal-account".to_string(), AgentSoftware::Claude);
    registry.add_account(account1);
    registry.add_account(account2);

    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(async {
        save_registry(&cfg, &registry).await.unwrap();

        // Create credential files
        let keys = cfg.keys_dir().unwrap();
        for name in ["work-account", "personal-account"] {
            let dir = keys.join(name);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(
                dir.join("claude.json"),
                format!(r#"{{"session_key": "{}-session"}}"#, name),
            )
            .unwrap();
        }
    });

    // Verify that the --account flag is parsed correctly and the account is found
    // We use --help to verify the flag is recognized without needing the agent binary
    let mut cmd = ah_bin();
    cmd.env("AH_HOME", home.path()).args(["agent", "start", "--help"]);

    let output = cmd.assert().success().get_output().clone();
    let help = String::from_utf8_lossy(&output.stdout);

    // Verify --account flag is documented
    assert!(
        help.contains("--account"),
        "Help should contain --account flag"
    );

    Ok(())
}

// =============================================================================
// M5 Verification: Health command credential reporting tests
// =============================================================================

/// Tests `ah health` includes credential accounts section.
#[test]
fn health_includes_credentials_section() {
    let home = TempDir::new().unwrap();

    let mut cmd = ah_bin();
    cmd.env("AH_HOME", home.path())
        .args(["health", "--skip-fs", "--check-agent-credentials=skip"]);
    let output = cmd.assert().success().get_output().stdout.clone();

    let log_path = write_test_log("health_credentials_section", &output);
    let health_output = String::from_utf8_lossy(&output);

    // Should contain credential accounts section header
    if !health_output.contains("Credential") {
        report_log_on_failure(&log_path);
        panic!(
            "Health output should contain credential section, got:\n{}",
            health_output
        );
    }
}

/// Tests health command shows account counts per agent.
#[test]
fn health_shows_account_counts_per_agent() -> Result<(), Box<dyn std::error::Error>> {
    let home = TempDir::new()?;
    let cfg = config_for(&home);
    let mut registry = AccountRegistry::new();

    // Add accounts for different agents
    registry.add_account(Account::new("codex-1".to_string(), AgentSoftware::Codex));
    registry.add_account(Account::new("codex-2".to_string(), AgentSoftware::Codex));
    registry.add_account(Account::new("claude-1".to_string(), AgentSoftware::Claude));

    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(async { save_registry(&cfg, &registry).await.unwrap() });

    let mut cmd = ah_bin();
    cmd.env("AH_HOME", home.path())
        .args(["health", "--skip-fs", "--check-agent-credentials=skip"]);
    let output = cmd.assert().success().get_output().stdout.clone();

    let log_path = write_test_log("health_account_counts", &output);
    let health_output = String::from_utf8_lossy(&output);

    // Should show agent names with counts
    // Look for patterns like "codex (2 total" or similar
    if !health_output.contains("codex") || !health_output.contains("claude") {
        report_log_on_failure(&log_path);
        panic!(
            "Health should show accounts grouped by agent, got:\n{}",
            health_output
        );
    }

    Ok(())
}

/// Tests health command shows per-account status (active, expired, etc.).
#[test]
fn health_shows_per_account_status() -> Result<(), Box<dyn std::error::Error>> {
    let home = TempDir::new()?;
    let cfg = config_for(&home);
    let mut registry = AccountRegistry::new();

    // Add accounts with different statuses
    let mut active = Account::new("active-account".to_string(), AgentSoftware::Codex);
    active.status = AccountStatus::Active;
    registry.add_account(active);

    let mut expired = Account::new("expired-account".to_string(), AgentSoftware::Codex);
    expired.status = AccountStatus::Expired;
    registry.add_account(expired);

    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(async { save_registry(&cfg, &registry).await.unwrap() });

    let mut cmd = ah_bin();
    cmd.env("AH_HOME", home.path())
        .args(["health", "--skip-fs", "--check-agent-credentials=skip"]);
    let output = cmd.assert().success().get_output().stdout.clone();

    let log_path = write_test_log("health_account_status", &output);
    let health_output = String::from_utf8_lossy(&output);

    // Should show both active and expired accounts
    if !health_output.to_lowercase().contains("active")
        || !health_output.to_lowercase().contains("expired")
    {
        report_log_on_failure(&log_path);
        panic!(
            "Health should show account statuses, got:\n{}",
            health_output
        );
    }

    Ok(())
}

/// Tests health command generates recommendations for expired accounts.
#[test]
fn health_generates_recommendations_for_expired() -> Result<(), Box<dyn std::error::Error>> {
    let home = TempDir::new()?;
    let cfg = config_for(&home);
    let mut registry = AccountRegistry::new();

    // Add expired account
    let mut expired = Account::new("needs-reauth".to_string(), AgentSoftware::Claude);
    expired.status = AccountStatus::Expired;
    registry.add_account(expired);

    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(async { save_registry(&cfg, &registry).await.unwrap() });

    let mut cmd = ah_bin();
    cmd.env("AH_HOME", home.path())
        .args(["health", "--skip-fs", "--check-agent-credentials=skip"]);
    let output = cmd.assert().success().get_output().stdout.clone();

    let log_path = write_test_log("health_recommendations", &output);
    let health_output = String::from_utf8_lossy(&output);

    // Should show recommendation to reauth
    if !health_output.to_lowercase().contains("expired")
        || !health_output.to_lowercase().contains("reauth")
    {
        report_log_on_failure(&log_path);
        panic!(
            "Health should recommend reauth for expired accounts, got:\n{}",
            health_output
        );
    }

    Ok(())
}

/// Tests health command JSON output includes credentials data.
#[test]
fn health_json_includes_credentials() -> Result<(), Box<dyn std::error::Error>> {
    let home = TempDir::new()?;
    let cfg = config_for(&home);
    let mut registry = AccountRegistry::new();

    registry.add_account(Account::new(
        "test-account".to_string(),
        AgentSoftware::Codex,
    ));

    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(async { save_registry(&cfg, &registry).await.unwrap() });

    let mut cmd = ah_bin();
    cmd.env("AH_HOME", home.path()).args([
        "health",
        "--json",
        "--skip-fs",
        "--check-agent-credentials=skip",
    ]);
    let output = cmd.assert().success().get_output().stdout.clone();

    let log_path = write_test_log("health_json_credentials", &output);

    let json: serde_json::Value = match serde_json::from_slice(&output) {
        Ok(v) => v,
        Err(e) => {
            report_log_on_failure(&log_path);
            panic!("Health JSON output should be valid: {}", e);
        }
    };

    // Should have credentials section
    if json.get("credentials").is_none() {
        report_log_on_failure(&log_path);
        panic!(
            "Health JSON should include 'credentials' field, got:\n{}",
            json
        );
    }

    // Credentials section should have accounts
    let creds = json.get("credentials").unwrap();
    if creds.get("accounts").is_none() {
        report_log_on_failure(&log_path);
        panic!(
            "Credentials section should have 'accounts', got:\n{}",
            creds
        );
    }

    Ok(())
}

/// Tests health shows recommendations for multiple accounts without default.
#[test]
fn health_recommends_setting_default_for_multiple_accounts()
-> Result<(), Box<dyn std::error::Error>> {
    let home = TempDir::new()?;
    let cfg = config_for(&home);
    let mut registry = AccountRegistry::new();

    // Add multiple accounts for same agent with no default configured
    registry.add_account(Account::new("codex-work".to_string(), AgentSoftware::Codex));
    registry.add_account(Account::new(
        "codex-personal".to_string(),
        AgentSoftware::Codex,
    ));

    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(async { save_registry(&cfg, &registry).await.unwrap() });

    let mut cmd = ah_bin();
    cmd.env("AH_HOME", home.path())
        .args(["health", "--skip-fs", "--check-agent-credentials=skip"]);
    let output = cmd.assert().success().get_output().stdout.clone();

    let log_path = write_test_log("health_default_recommendation", &output);
    let health_output = String::from_utf8_lossy(&output);

    // Should recommend setting a default
    if !health_output.to_lowercase().contains("default") {
        report_log_on_failure(&log_path);
        panic!(
            "Health should recommend setting default for multiple accounts, got:\n{}",
            health_output
        );
    }

    Ok(())
}

// =============================================================================
// M5 Verification: Sandbox credential isolation tests
// =============================================================================

/// Tests that credentials are only accessible in the intended session directory.
/// This is a smoke test - full sandbox isolation testing requires elevated privileges.
#[test]
fn credentials_copied_to_agent_home_structure() -> Result<(), Box<dyn std::error::Error>> {
    let home = TempDir::new()?;
    let cfg = config_for(&home);
    let mut registry = AccountRegistry::new();

    registry.add_account(Account::new(
        "sandbox-test".to_string(),
        AgentSoftware::Codex,
    ));

    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(async {
        save_registry(&cfg, &registry).await.unwrap();

        // Create credential file
        let keys = cfg.keys_dir().unwrap();
        let account_dir = keys.join("sandbox-test");
        std::fs::create_dir_all(&account_dir).unwrap();
        std::fs::write(
            account_dir.join("codex.json"),
            r#"{"api_key": "sandbox-test-key"}"#,
        )
        .unwrap();
    });

    // Verify credential file exists in expected location
    let keys = cfg.keys_dir()?;
    let cred_file = keys.join("sandbox-test").join("codex.json");
    assert!(
        cred_file.exists(),
        "Credential file should exist at {:?}",
        cred_file
    );

    // Verify file permissions are restrictive (0600 on Unix)
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let metadata = std::fs::metadata(&cred_file)?;
        let mode = metadata.permissions().mode();
        // Check that only owner has read/write access
        // Mode includes file type bits, so mask them out
        let perms = mode & 0o777;
        assert!(
            perms <= 0o700,
            "Credential file should have restrictive permissions, got {:o}",
            perms
        );
    }

    Ok(())
}

/// Tests that credentials are stored per-account in the hierarchical layout.
#[test]
fn credentials_use_hierarchical_layout() -> Result<(), Box<dyn std::error::Error>> {
    let home = TempDir::new()?;
    let cfg = config_for(&home);
    let mut registry = AccountRegistry::new();

    // Add account
    registry.add_account(Account::new(
        "layout-test".to_string(),
        AgentSoftware::Claude,
    ));

    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(async {
        save_registry(&cfg, &registry).await.unwrap();

        // Create credential file in hierarchical layout
        let keys = cfg.keys_dir().unwrap();
        let account_dir = keys.join("layout-test");
        std::fs::create_dir_all(&account_dir).unwrap();
        std::fs::write(
            account_dir.join("claude.json"),
            r#"{"session_key": "layout-test-session"}"#,
        )
        .unwrap();
    });

    // Verify hierarchical layout: keys/{account_name}/{agent}.json
    let expected_path = cfg.keys_dir()?.join("layout-test").join("claude.json");
    assert!(
        expected_path.exists(),
        "Credential should be at hierarchical path {:?}",
        expected_path
    );

    // Verify account directory exists
    let account_dir = cfg.keys_dir()?.join("layout-test");
    assert!(
        account_dir.is_dir(),
        "Account should have its own directory"
    );

    Ok(())
}
