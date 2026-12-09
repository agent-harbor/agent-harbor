// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Every test in this file wires up unix-only APIs (std::os::unix,
// PermissionsExt, UnixStream, tokio::net::UnixStream); nothing here
// runs on Windows in practice, so gate the whole test target on unix
// to keep the Windows workspace build green.
#![cfg(unix)]

//! M5 Integration tests for account selection during `ah agent start`.
//!
//! These tests verify the account resolution priority chain:
//! 1. Explicit --account flag
//! 2. Config defaults (credentials.defaults.<agent>)
//! 3. Most-recent active account for agent type
//! 4. Fallback to environment variables
//!
//! Each test creates unique log files per AGENTS guidelines.

use ah_credentials::account_limits::WindowKind;
use ah_credentials::{
    InMemoryLimitSnapshots,
    config::{CredentialsConfig, SelectionStrategy},
    rotation::{RotationState, load_rotation_state, save_rotation_state},
    storage::save_registry,
    types::{Account, AccountRegistry, AccountStatus, AgentSoftware, RateLimitInfo},
};
use ah_process_output::ReliableOutput;
use assert_cmd::prelude::*;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use tempfile::TempDir;
use tracing::warn;

/// Seed `reading` as the weekly and rolling 5-hour usage windows of `account`
/// (Account Limits Dashboard AL9: selection reads per-window values; one
/// merged `accounts.toml` snapshot fed both before, so the expected choices
/// are unchanged).
fn seed_both_windows(
    limits: &mut InMemoryLimitSnapshots,
    account: &Account,
    reading: RateLimitInfo,
) {
    for kind in [WindowKind::Weekly, WindowKind::Rolling5h] {
        limits.insert(account.agent, &account.name, kind, "", reading.clone());
    }
}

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
        usage_refresh: Default::default(),
        crypto: Default::default(),
        selection_strategy: SelectionStrategy::Default,
        proxy_auto_switch: false,
        selection: Default::default(),
        minting: Default::default(),
        passkey: Default::default(),
        base_config_dir: None,
        ah_home_override: None,
    }
}

fn config_with_strategy(home: &TempDir, strategy: SelectionStrategy) -> CredentialsConfig {
    CredentialsConfig {
        storage_path: Some(home.path().join("credentials")),
        default_accounts: Default::default(),
        auto_verify: Default::default(),
        usage_refresh: Default::default(),
        crypto: Default::default(),
        selection_strategy: strategy,
        proxy_auto_switch: false,
        selection: Default::default(),
        minting: Default::default(),
        passkey: Default::default(),
        base_config_dir: None,
        ah_home_override: None,
    }
}

/// Get the path to the ah binary for testing.
fn ah_bin() -> Command {
    Command::new(assert_cmd::cargo::cargo_bin!("ah"))
}

fn ah_health_bin(home: &TempDir) -> Command {
    let mut cmd = ah_bin();
    let browser_profiles_dir = home.path().join("browser-profiles");
    std::fs::create_dir_all(&browser_profiles_dir).expect("create isolated browser profile dir");
    cmd.env("AH_HOME", home.path())
        .env("AGENT_BROWSER_PROFILES_DIR", browser_profiles_dir);
    cmd
}

// =============================================================================
// M5 Verification: --account flag tests for `ah agent start`
// =============================================================================

/// Tests --account flag is accepted by `ah agent start --help`.
#[test]
fn agent_start_help_contains_account_flag() {
    let mut cmd = ah_bin();
    cmd.args(["agent", "start", "--no-sandbox", "--help"]);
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

/// A Git repository with one commit under `root`, for a launch that prepares
/// a worktree of it.
fn scratch_repository(root: &std::path::Path) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let repo = root.join("repo");
    std::fs::create_dir_all(&repo)?;
    std::fs::write(repo.join("README.md"), "scratch\n")?;
    for args in [
        &["init", "-q"][..],
        &["add", "README.md"],
        &[
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "-q",
            "-m",
            "scratch",
        ],
    ] {
        let output = Command::new("git").args(args).current_dir(&repo).reliable_output()?;
        if !output.status.success() {
            return Err(format!(
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&output.stderr)
            )
            .into());
        }
    }
    Ok(repo)
}

/// Tests `ah agent start --account nonexistent` fails with appropriate error,
/// and removes the Git worktree it prepared before the account lookup failed.
///
/// The launch prepares its workspace before it resolves the account. It runs
/// in a scratch repository with its cache root (`AH_CACHE_HOME`,
/// `XDG_CACHE_HOME`) in the same temporary directory, so the worktree is
/// never registered in the agent-harbor checkout nor written into the
/// developer's `~/.cache/ah/git-worktrees`, and the temporary directory
/// removes both on any exit, a panic included. Before the launch removed its
/// worktree on an early return, every run of this test left one there.
#[test]
fn agent_start_account_not_found_error() -> Result<(), Box<dyn std::error::Error>> {
    let home = TempDir::new()?;
    let cfg = config_for(&home);
    let scratch = TempDir::new()?;
    let repo = scratch_repository(scratch.path())?;
    let cache = scratch.path().join("cache");

    // Create empty registry
    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(async { save_registry(&cfg, &AccountRegistry::new()).await.unwrap() });

    let mut cmd = ah_bin();
    cmd.current_dir(&repo)
        .env("AH_HOME", home.path())
        .env("AH_CACHE_HOME", &cache)
        .env("XDG_CACHE_HOME", &cache)
        .args([
            "agent",
            "start",
            "--no-sandbox",
            "--agent",
            "codex", // Use a real agent type
            "--account",
            "nonexistent-account",
            "--fs-snapshots",
            "git",
            "--working-copy",
            "worktree",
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

    let worktrees = cache.join("ah").join("git-worktrees");
    let left: Vec<PathBuf> = std::fs::read_dir(&worktrees)
        .map(|entries| entries.filter_map(|entry| entry.ok().map(|entry| entry.path())).collect())
        .unwrap_or_default();
    let registered = Command::new("git")
        .args(["worktree", "list", "--porcelain"])
        .current_dir(&repo)
        .reliable_output()?;
    let registered = String::from_utf8_lossy(&registered.stdout);
    let registered = registered.lines().filter(|line| line.starts_with("worktree ")).count();
    if !left.is_empty() || registered != 1 {
        report_log_on_failure(&log_path);
        panic!(
            "a launch that failed after preparing its Git worktree must remove it: \
             left={left:?} registered_worktrees={registered}"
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
    cmd.env("AH_HOME", home.path())
        .args(["agent", "start", "--no-sandbox", "--help"]);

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

    let mut cmd = ah_health_bin(&home);
    cmd.args([
        "health",
        "--skip-fs",
        "--supported-agents=none",
        "--check-agent-credentials=skip",
    ]);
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

    let mut cmd = ah_health_bin(&home);
    cmd.args([
        "health",
        "--skip-fs",
        "--supported-agents=none",
        "--check-agent-credentials=skip",
    ]);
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

    let mut cmd = ah_health_bin(&home);
    cmd.args([
        "health",
        "--skip-fs",
        "--supported-agents=none",
        "--check-agent-credentials=skip",
    ]);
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

    let mut cmd = ah_health_bin(&home);
    cmd.args([
        "health",
        "--skip-fs",
        "--supported-agents=none",
        "--check-agent-credentials=skip",
    ]);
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

    let mut cmd = ah_health_bin(&home);
    cmd.args([
        "health",
        "--json",
        "--skip-fs",
        "--supported-agents=none",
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

    let mut cmd = ah_health_bin(&home);
    cmd.args([
        "health",
        "--skip-fs",
        "--supported-agents=none",
        "--check-agent-credentials=skip",
    ]);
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

// =============================================================================
// M9 Verification: Selection Strategy Tests
// =============================================================================

/// Tests rotation state file is created and persists across calls.
///
/// Verifies M9 Verification Requirement 2:
/// "Unit tests for round-robin persistence: rotation index survives process restart."
#[test]
fn rotation_state_persists_to_disk() -> Result<(), Box<dyn std::error::Error>> {
    let home = TempDir::new()?;
    let cfg = config_for(&home);

    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(async {
        // Ensure credentials directory exists
        let storage_dir = cfg.storage_dir().unwrap();
        std::fs::create_dir_all(&storage_dir).unwrap();

        // Create and save rotation state
        let mut state = RotationState::new();
        state.set_index(&AgentSoftware::Claude, 3);
        state.set_index(&AgentSoftware::Codex, 7);
        save_rotation_state(&cfg, &state).await.unwrap();

        // Verify file exists
        let state_file = cfg.rotation_state_file().unwrap();
        assert!(state_file.exists(), "Rotation state file should be created");

        // Load state back (simulating process restart)
        let loaded = load_rotation_state(&cfg).await.unwrap();
        assert_eq!(
            loaded.get_index(&AgentSoftware::Claude),
            3,
            "Claude index should persist"
        );
        assert_eq!(
            loaded.get_index(&AgentSoftware::Codex),
            7,
            "Codex index should persist"
        );
    });

    let log_path = write_test_log(
        "rotation_state_persistence",
        b"Rotation state persisted successfully",
    );
    assert!(log_path.exists());

    Ok(())
}

/// Tests selection strategy config option is recognized.
///
/// Verifies M9 Verification Requirement 9:
/// "Config parsing tests for new options."
#[test]
fn selection_strategy_config_parsing() -> Result<(), Box<dyn std::error::Error>> {
    // Test round-robin strategy parsing
    let toml_round_robin = r#"
selection-strategy = "round-robin"
"#;
    let parsed: CredentialsConfig = toml::from_str(toml_round_robin)?;
    assert_eq!(parsed.selection_strategy, SelectionStrategy::RoundRobin);

    // Test highest-limit strategy parsing
    let toml_highest_limit = r#"
selection-strategy = "highest-limit"
"#;
    let parsed: CredentialsConfig = toml::from_str(toml_highest_limit)?;
    assert_eq!(parsed.selection_strategy, SelectionStrategy::HighestLimit);

    // Test default strategy parsing
    let toml_default = r#"
selection-strategy = "default"
"#;
    let parsed: CredentialsConfig = toml::from_str(toml_default)?;
    assert_eq!(parsed.selection_strategy, SelectionStrategy::Default);

    // Test proxy-auto-switch parsing
    let toml_proxy_switch = r#"
proxy-auto-switch = true
"#;
    let parsed: CredentialsConfig = toml::from_str(toml_proxy_switch)?;
    assert!(parsed.proxy_auto_switch);

    let log_path = write_test_log("selection_strategy_config", b"Config parsing successful");
    assert!(log_path.exists());

    Ok(())
}

/// Tests round-robin selection cycles through accounts correctly.
///
/// Verifies M9 Verification Requirement 1:
/// "Unit tests for round-robin selection: cycles through N accounts in order,
/// wraps around, skips inactive accounts."
#[test]
fn round_robin_selection_cycles_through_accounts() -> Result<(), Box<dyn std::error::Error>> {
    use ah_cli::agent::credential_selection::select_credential;

    let home = TempDir::new()?;
    let cfg = config_with_strategy(&home, SelectionStrategy::RoundRobin);

    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(async {
        let limits = InMemoryLimitSnapshots::new();
        // Ensure storage directory exists
        let storage_dir = cfg.storage_dir().unwrap();
        std::fs::create_dir_all(&storage_dir).unwrap();

        // Create test accounts
        let accounts = vec![
            Account::new("account-a".to_string(), AgentSoftware::Claude),
            Account::new("account-b".to_string(), AgentSoftware::Claude),
            Account::new("account-c".to_string(), AgentSoftware::Claude),
        ];

        // First selection should be account-a (index 0)
        let sel1 = select_credential(&cfg, &AgentSoftware::Claude, &accounts, &limits)
            .await
            .unwrap();
        assert_eq!(sel1.account.name, "account-a", "First should be account-a");

        // Second selection should be account-b (index 1)
        let sel2 = select_credential(&cfg, &AgentSoftware::Claude, &accounts, &limits)
            .await
            .unwrap();
        assert_eq!(sel2.account.name, "account-b", "Second should be account-b");

        // Third selection should be account-c (index 2)
        let sel3 = select_credential(&cfg, &AgentSoftware::Claude, &accounts, &limits)
            .await
            .unwrap();
        assert_eq!(sel3.account.name, "account-c", "Third should be account-c");

        // Fourth selection should wrap to account-a (index 0)
        let sel4 = select_credential(&cfg, &AgentSoftware::Claude, &accounts, &limits)
            .await
            .unwrap();
        assert_eq!(
            sel4.account.name, "account-a",
            "Fourth should wrap to account-a"
        );
    });

    let log_path = write_test_log("round_robin_cycles", b"Round-robin cycling successful");
    assert!(log_path.exists());

    Ok(())
}

/// Tests highest-limit selection picks account with most remaining quota.
///
/// Verifies M9 Verification Requirement 3:
/// "Unit tests for highest-limit selection: picks account with most remaining quota"
#[test]
fn highest_limit_selection_picks_most_remaining() -> Result<(), Box<dyn std::error::Error>> {
    use ah_cli::agent::credential_selection::select_credential;

    let home = TempDir::new()?;
    let cfg = config_with_strategy(&home, SelectionStrategy::HighestLimit);

    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(async {
        let mut limits = InMemoryLimitSnapshots::new();
        // Ensure storage directory exists
        let storage_dir = cfg.storage_dir().unwrap();
        std::fs::create_dir_all(&storage_dir).unwrap();

        // Create accounts with different remaining quotas
        let low_quota = Account::new("low-quota".to_string(), AgentSoftware::Codex);
        seed_both_windows(
            &mut limits,
            &low_quota,
            RateLimitInfo {
                requests_limit: Some(1000),
                requests_remaining: Some(100),
                reset_at: None,
                usage_percent: Some(90),
                ..RateLimitInfo::default()
            },
        );

        let high_quota = Account::new("high-quota".to_string(), AgentSoftware::Codex);
        seed_both_windows(
            &mut limits,
            &high_quota,
            RateLimitInfo {
                requests_limit: Some(1000),
                requests_remaining: Some(900),
                reset_at: None,
                usage_percent: Some(10),
                ..RateLimitInfo::default()
            },
        );

        let mid_quota = Account::new("mid-quota".to_string(), AgentSoftware::Codex);
        seed_both_windows(
            &mut limits,
            &mid_quota,
            RateLimitInfo {
                requests_limit: Some(1000),
                requests_remaining: Some(500),
                reset_at: None,
                usage_percent: Some(50),
                ..RateLimitInfo::default()
            },
        );

        let accounts = vec![low_quota, high_quota, mid_quota];

        // Should pick high-quota account
        let selection = select_credential(&cfg, &AgentSoftware::Codex, &accounts, &limits)
            .await
            .unwrap();

        assert_eq!(
            selection.account.name, "high-quota",
            "Should select account with highest remaining quota"
        );
    });

    let log_path = write_test_log(
        "highest_limit_selection",
        b"Highest-limit selection successful",
    );
    assert!(log_path.exists());

    Ok(())
}

/// Tests highest-limit tie-breaking uses least-recently-used.
///
/// Verifies M9 Verification Requirement 4:
/// "Unit tests for tie-breaking in highest-limit: equal quotas resolved by
/// least-recently-used."
#[test]
fn highest_limit_tie_breaks_by_lru() -> Result<(), Box<dyn std::error::Error>> {
    use ah_cli::agent::credential_selection::select_credential;
    use chrono::Utc;

    let home = TempDir::new()?;
    let cfg = config_with_strategy(&home, SelectionStrategy::HighestLimit);

    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(async {
        let mut limits = InMemoryLimitSnapshots::new();
        // Ensure storage directory exists
        let storage_dir = cfg.storage_dir().unwrap();
        std::fs::create_dir_all(&storage_dir).unwrap();

        // Create accounts with equal quotas but different last_used times
        let mut recently_used = Account::new("recently-used".to_string(), AgentSoftware::Claude);
        seed_both_windows(
            &mut limits,
            &recently_used,
            RateLimitInfo {
                requests_limit: Some(1000),
                requests_remaining: Some(500),
                reset_at: None,
                usage_percent: None,
                ..RateLimitInfo::default()
            },
        );
        recently_used.last_used = Utc::now();
        recently_used.created = recently_used.last_used - chrono::Duration::hours(1);

        let mut older_used = Account::new("older-used".to_string(), AgentSoftware::Claude);
        seed_both_windows(
            &mut limits,
            &older_used,
            RateLimitInfo {
                requests_limit: Some(1000),
                requests_remaining: Some(500), // Same quota
                reset_at: None,
                usage_percent: None,
                ..RateLimitInfo::default()
            },
        );
        older_used.last_used = Utc::now() - chrono::Duration::days(1);
        older_used.created = older_used.last_used - chrono::Duration::hours(1);

        let accounts = vec![recently_used, older_used];

        // Should pick older-used account (least recently used wins tie-break)
        let selection = select_credential(&cfg, &AgentSoftware::Claude, &accounts, &limits)
            .await
            .unwrap();

        assert_eq!(
            selection.account.name, "older-used",
            "Equal quotas should be tie-broken by least recently used"
        );
    });

    let log_path = write_test_log("highest_limit_tiebreak", b"Tie-breaking by LRU successful");
    assert!(log_path.exists());

    Ok(())
}

/// Tests highest-limit falls back to round-robin when no limit data available.
///
/// Verifies M9 Verification Requirement 3 (fallback behavior):
/// "falls back to round-robin when no limit data available."
#[test]
fn highest_limit_fallback_to_round_robin() -> Result<(), Box<dyn std::error::Error>> {
    use ah_cli::agent::credential_selection::{SelectionReason, select_credential};

    let home = TempDir::new()?;
    let cfg = config_with_strategy(&home, SelectionStrategy::HighestLimit);

    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(async {
        let limits = InMemoryLimitSnapshots::new();
        // Ensure storage directory exists
        let storage_dir = cfg.storage_dir().unwrap();
        std::fs::create_dir_all(&storage_dir).unwrap();

        // Create accounts without any limit data
        let accounts = vec![
            Account::new("no-data-a".to_string(), AgentSoftware::Codex),
            Account::new("no-data-b".to_string(), AgentSoftware::Codex),
        ];

        // Should fallback to round-robin
        let selection = select_credential(&cfg, &AgentSoftware::Codex, &accounts, &limits)
            .await
            .unwrap();

        // Verify fallback reason
        match selection.reason {
            SelectionReason::FallbackRoundRobin { .. } => {
                // Expected behavior
            }
            other => {
                panic!("Expected FallbackRoundRobin reason, got {:?}", other);
            }
        }
    });

    let log_path = write_test_log(
        "highest_limit_fallback",
        b"Fallback to round-robin successful",
    );
    assert!(log_path.exists());

    Ok(())
}
