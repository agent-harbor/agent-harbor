// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for sandbox configuration precedence.
//!
//! These tests verify that the sandbox configuration system respects the
//! documented precedence order (from Local-Sandboxing-on-Linux.md Section 13):
//!
//! 1. CLI flags (highest precedence)
//! 2. Environment variables (AH_SANDBOX_*)
//! 3. CLI config file (via --config)
//! 4. Repo-user config (<repo>/.agents/config.local.toml)
//! 5. Repo config (<repo>/.agents/config.toml)
//! 6. User config (~/.config/agent-harbor/config.toml)
//! 7. System config (/etc/agent-harbor/config.toml) (lowest precedence)
//!
//! The tests use the config-core crate to load and merge configuration layers,
//! then extract the `SandboxConfig` to verify correct precedence behavior.

use ah_config_types::sandbox::{SandboxConfig, SandboxMode};
use config_core::{load_all, paths::Paths};
use std::fs;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};
use tempfile::TempDir;

// ============================================================================
// Test Utilities
// ============================================================================

static TEST_LOG_COUNTER: AtomicUsize = AtomicUsize::new(0);
static TEST_LOG_DIR: OnceLock<PathBuf> = OnceLock::new();

/// Get the path for a test log file.
fn test_log_path(test_name: &str) -> PathBuf {
    let counter = TEST_LOG_COUNTER.fetch_add(1, Ordering::SeqCst);
    let log_dir = TEST_LOG_DIR
        .get_or_init(|| std::env::temp_dir().join("ah-config-types-sandbox-precedence-logs"));

    // Create log directory if it doesn't exist
    fs::create_dir_all(log_dir).unwrap();

    log_dir.join(format!("test-{}-{}.log", test_name, counter))
}

/// Setup test logging for a test and return the log path.
fn setup_test_logging(test_name: &str) -> PathBuf {
    let log_path = test_log_path(test_name);

    // Write initial log entry
    if let Err(e) = fs::write(&log_path, format!("Starting test: {}\n", test_name)) {
        panic!("Failed to write to test log {}: {}", log_path.display(), e);
    }

    log_path
}

/// Append a message to the test log.
fn log_message(log_path: &PathBuf, message: &str) {
    use std::io::Write;
    if let Ok(mut file) = std::fs::OpenOptions::new().append(true).open(log_path) {
        let _ = writeln!(file, "{}", message);
    }
}

// ============================================================================
// Config Precedence Tests
// ============================================================================

/// Verifies that user config values override system config values.
///
/// Precedence: system (7) < user (6)
///
/// Test scenario:
/// - System config sets `allow-network = false`
/// - User config sets `allow-network = true`
/// - Expected result: `allow-network = true` (user wins)
#[tokio::test]
async fn test_sandbox_config_user_overrides_system() {
    let log_path = setup_test_logging("test_sandbox_config_user_overrides_system");

    log_message(&log_path, "Testing config precedence: user over system");

    let temp_dir = TempDir::new().unwrap();

    // Create system config (lowest precedence)
    let system_config_path = temp_dir.path().join("system_config.toml");
    fs::write(
        &system_config_path,
        r#"
        [sandbox]
        allow-network = false
        debug = false
        mode = "static"
        tmpfs-size = "128m"
        "#,
    )
    .unwrap();

    // Create user config (overrides system)
    let user_config_path = temp_dir.path().join("user_config.toml");
    fs::write(
        &user_config_path,
        r#"
        [sandbox]
        allow-network = true
        "#,
    )
    .unwrap();

    let paths = Paths {
        system: system_config_path,
        user: user_config_path,
        repo: None,
        repo_user: None,
        cli_config: None,
    };

    let resolved = load_all(&paths, None).unwrap();
    let sandbox_config: SandboxConfig =
        config_core::extract::get_at(&resolved.json, "sandbox").unwrap();

    // User config should override system config for allow-network
    assert_eq!(
        sandbox_config.allow_network,
        Some(true),
        "User config (allow-network=true) should override system config (allow-network=false)"
    );

    // System config values that weren't overridden should persist
    assert_eq!(
        sandbox_config.debug,
        Some(false),
        "System config debug=false should persist (not overridden by user)"
    );
    assert_eq!(
        sandbox_config.mode,
        Some(SandboxMode::Static),
        "System config mode=static should persist (not overridden by user)"
    );
    assert_eq!(
        sandbox_config.tmpfs_size,
        Some("128m".to_string()),
        "System config tmpfs-size should persist (not overridden by user)"
    );

    log_message(&log_path, "User over system precedence test completed");

    assert!(
        log_path.exists(),
        "Test log file should exist at: {}",
        log_path.display()
    );
}

/// Verifies that repo config values override user config values.
///
/// Precedence: user (6) < repo (5)
///
/// Test scenario:
/// - User config sets `debug = true`
/// - Repo config sets `debug = false`
/// - Expected result: `debug = false` (repo wins)
#[tokio::test]
async fn test_sandbox_config_repo_overrides_user() {
    let log_path = setup_test_logging("test_sandbox_config_repo_overrides_user");

    log_message(&log_path, "Testing config precedence: repo over user");

    let temp_dir = TempDir::new().unwrap();
    let repo_root = temp_dir.path().join("repo");
    fs::create_dir(&repo_root).unwrap();

    // Create user config
    let user_config_path = temp_dir.path().join("user_config.toml");
    fs::write(
        &user_config_path,
        r#"
        [sandbox]
        debug = true
        allow-network = true
        mode = "dynamic"
        "#,
    )
    .unwrap();

    // Create repo config (overrides user)
    let repo_config_path = repo_root.join(".agents").join("config.toml");
    fs::create_dir_all(repo_config_path.parent().unwrap()).unwrap();
    fs::write(
        &repo_config_path,
        r#"
        [sandbox]
        debug = false
        "#,
    )
    .unwrap();

    let paths = Paths {
        system: temp_dir.path().join("system.toml"), // doesn't exist
        user: user_config_path,
        repo: Some(repo_config_path),
        repo_user: None,
        cli_config: None,
    };

    let resolved = load_all(&paths, None).unwrap();
    let sandbox_config: SandboxConfig =
        config_core::extract::get_at(&resolved.json, "sandbox").unwrap();

    // Repo config should override user config for debug
    assert_eq!(
        sandbox_config.debug,
        Some(false),
        "Repo config (debug=false) should override user config (debug=true)"
    );

    // User config values that weren't overridden should persist
    assert_eq!(
        sandbox_config.allow_network,
        Some(true),
        "User config allow-network=true should persist (not overridden by repo)"
    );
    assert_eq!(
        sandbox_config.mode,
        Some(SandboxMode::Dynamic),
        "User config mode=dynamic should persist (not overridden by repo)"
    );

    log_message(&log_path, "Repo over user precedence test completed");

    assert!(
        log_path.exists(),
        "Test log file should exist at: {}",
        log_path.display()
    );
}

/// Verifies that repo-user config values override repo config values.
///
/// Precedence: repo (5) < repo-user (4)
///
/// Test scenario:
/// - Repo config sets `containers = false`
/// - Repo-user config sets `containers = true`
/// - Expected result: `containers = true` (repo-user wins)
#[tokio::test]
async fn test_sandbox_config_repo_user_overrides_repo() {
    let log_path = setup_test_logging("test_sandbox_config_repo_user_overrides_repo");

    log_message(&log_path, "Testing config precedence: repo-user over repo");

    let temp_dir = TempDir::new().unwrap();
    let repo_root = temp_dir.path().join("repo");
    fs::create_dir(&repo_root).unwrap();

    // Create repo config
    let repo_config_path = repo_root.join(".agents").join("config.toml");
    fs::create_dir_all(repo_config_path.parent().unwrap()).unwrap();
    fs::write(
        &repo_config_path,
        r#"
        [sandbox]
        containers = false
        vm = false
        mode = "static"
        "#,
    )
    .unwrap();

    // Create repo-user config (overrides repo - this is config.local.toml)
    let repo_user_config_path = repo_root.join(".agents").join("config.local.toml");
    fs::write(
        &repo_user_config_path,
        r#"
        [sandbox]
        containers = true
        "#,
    )
    .unwrap();

    let paths = Paths {
        system: temp_dir.path().join("system.toml"),
        user: temp_dir.path().join("user.toml"),
        repo: Some(repo_config_path),
        repo_user: Some(repo_user_config_path),
        cli_config: None,
    };

    let resolved = load_all(&paths, None).unwrap();
    let sandbox_config: SandboxConfig =
        config_core::extract::get_at(&resolved.json, "sandbox").unwrap();

    // Repo-user config should override repo config for containers
    assert_eq!(
        sandbox_config.containers,
        Some(true),
        "Repo-user config (containers=true) should override repo config (containers=false)"
    );

    // Repo config values that weren't overridden should persist
    assert_eq!(
        sandbox_config.vm,
        Some(false),
        "Repo config vm=false should persist (not overridden by repo-user)"
    );
    assert_eq!(
        sandbox_config.mode,
        Some(SandboxMode::Static),
        "Repo config mode=static should persist (not overridden by repo-user)"
    );

    log_message(&log_path, "Repo-user over repo precedence test completed");

    assert!(
        log_path.exists(),
        "Test log file should exist at: {}",
        log_path.display()
    );
}

/// Verifies that CLI config file values override repo-user config values.
///
/// Precedence: repo-user (4) < cli-config (3)
///
/// Test scenario:
/// - Repo-user config sets `allow-kvm = false`, `vm = true`
/// - CLI config sets `allow-kvm = true`
/// - Expected result: `allow-kvm = true` (CLI config wins)
#[tokio::test]
async fn test_sandbox_config_cli_overrides_repo_user() {
    let log_path = setup_test_logging("test_sandbox_config_cli_overrides_repo_user");

    log_message(
        &log_path,
        "Testing config precedence: CLI config over repo-user",
    );

    let temp_dir = TempDir::new().unwrap();
    let repo_root = temp_dir.path().join("repo");
    fs::create_dir(&repo_root).unwrap();

    // Create repo-user config
    let repo_user_config_path = repo_root.join(".agents").join("config.local.toml");
    fs::create_dir_all(repo_user_config_path.parent().unwrap()).unwrap();
    fs::write(
        &repo_user_config_path,
        r#"
        [sandbox]
        vm = true
        allow-kvm = false
        debug = true
        "#,
    )
    .unwrap();

    // Create CLI config file (overrides repo-user)
    let cli_config_path = temp_dir.path().join("cli_config.toml");
    fs::write(
        &cli_config_path,
        r#"
        [sandbox]
        allow-kvm = true
        "#,
    )
    .unwrap();

    let paths = Paths {
        system: temp_dir.path().join("system.toml"),
        user: temp_dir.path().join("user.toml"),
        repo: None,
        repo_user: Some(repo_user_config_path),
        cli_config: Some(cli_config_path),
    };

    let resolved = load_all(&paths, None).unwrap();
    let sandbox_config: SandboxConfig =
        config_core::extract::get_at(&resolved.json, "sandbox").unwrap();

    // CLI config should override repo-user config for allow-kvm
    assert_eq!(
        sandbox_config.allow_kvm,
        Some(true),
        "CLI config (allow-kvm=true) should override repo-user config (allow-kvm=false)"
    );

    // Repo-user config values that weren't overridden should persist
    assert_eq!(
        sandbox_config.vm,
        Some(true),
        "Repo-user config vm=true should persist (not overridden by CLI config)"
    );
    assert_eq!(
        sandbox_config.debug,
        Some(true),
        "Repo-user config debug=true should persist (not overridden by CLI config)"
    );

    log_message(
        &log_path,
        "CLI config over repo-user precedence test completed",
    );

    assert!(
        log_path.exists(),
        "Test log file should exist at: {}",
        log_path.display()
    );
}

/// Verifies that merging configs preserves values that are not explicitly set
/// in higher-precedence layers.
///
/// This tests the "merge" behavior where only explicitly set values override,
/// and None/unset values don't clobber lower-precedence settings.
///
/// Test scenario:
/// - System sets multiple values: mode, debug, allow-network, tmpfs-size
/// - User sets only: allow-network
/// - Repo sets only: debug
/// - Expected result: User's allow-network, repo's debug, system's mode and tmpfs-size
#[tokio::test]
async fn test_sandbox_config_merge_preserves_unset_values() {
    let log_path = setup_test_logging("test_sandbox_config_merge_preserves_unset_values");

    log_message(&log_path, "Testing that merge preserves unset values");

    let temp_dir = TempDir::new().unwrap();
    let repo_root = temp_dir.path().join("repo");
    fs::create_dir(&repo_root).unwrap();

    // Create system config with many values
    let system_config_path = temp_dir.path().join("system_config.toml");
    fs::write(
        &system_config_path,
        r#"
        [sandbox]
        mode = "static"
        debug = false
        allow-network = false
        tmpfs-size = "512m"
        containers = false
        "#,
    )
    .unwrap();

    // Create user config - only sets allow-network
    let user_config_path = temp_dir.path().join("user_config.toml");
    fs::write(
        &user_config_path,
        r#"
        [sandbox]
        allow-network = true
        "#,
    )
    .unwrap();

    // Create repo config - only sets debug
    let repo_config_path = repo_root.join(".agents").join("config.toml");
    fs::create_dir_all(repo_config_path.parent().unwrap()).unwrap();
    fs::write(
        &repo_config_path,
        r#"
        [sandbox]
        debug = true
        "#,
    )
    .unwrap();

    let paths = Paths {
        system: system_config_path,
        user: user_config_path,
        repo: Some(repo_config_path),
        repo_user: None,
        cli_config: None,
    };

    let resolved = load_all(&paths, None).unwrap();
    let sandbox_config: SandboxConfig =
        config_core::extract::get_at(&resolved.json, "sandbox").unwrap();

    // Values should be merged from all layers
    assert_eq!(
        sandbox_config.mode,
        Some(SandboxMode::Static),
        "System config mode=static should persist through merge"
    );
    assert_eq!(
        sandbox_config.allow_network,
        Some(true),
        "User config allow-network=true should override system"
    );
    assert_eq!(
        sandbox_config.debug,
        Some(true),
        "Repo config debug=true should override system (via user passthrough)"
    );
    assert_eq!(
        sandbox_config.tmpfs_size,
        Some("512m".to_string()),
        "System config tmpfs-size should persist (not overridden)"
    );
    assert_eq!(
        sandbox_config.containers,
        Some(false),
        "System config containers=false should persist (not overridden)"
    );

    log_message(&log_path, "Merge preserves unset values test completed");

    assert!(
        log_path.exists(),
        "Test log file should exist at: {}",
        log_path.display()
    );
}

/// Verifies that rw-paths list is properly replaced (not merged) when
/// a higher-precedence layer specifies it.
///
/// Test scenario:
/// - System sets `rw-paths = ["/sys/path1", "/sys/path2"]`
/// - User sets `rw-paths = ["/user/path"]`
/// - Expected result: `rw-paths = ["/user/path"]` (complete replacement)
#[tokio::test]
async fn test_sandbox_config_rw_paths_replacement() {
    let log_path = setup_test_logging("test_sandbox_config_rw_paths_replacement");

    log_message(
        &log_path,
        "Testing that rw-paths list is replaced, not merged",
    );

    let temp_dir = TempDir::new().unwrap();

    // Create system config with rw-paths
    let system_config_path = temp_dir.path().join("system_config.toml");
    fs::write(
        &system_config_path,
        r#"
        [sandbox]
        rw-paths = ["/sys/path1", "/sys/path2"]
        "#,
    )
    .unwrap();

    // Create user config with different rw-paths
    let user_config_path = temp_dir.path().join("user_config.toml");
    fs::write(
        &user_config_path,
        r#"
        [sandbox]
        rw-paths = ["/user/path"]
        "#,
    )
    .unwrap();

    let paths = Paths {
        system: system_config_path,
        user: user_config_path,
        repo: None,
        repo_user: None,
        cli_config: None,
    };

    let resolved = load_all(&paths, None).unwrap();
    let sandbox_config: SandboxConfig =
        config_core::extract::get_at(&resolved.json, "sandbox").unwrap();

    // User's rw-paths should completely replace system's rw-paths
    assert_eq!(
        sandbox_config.rw_paths,
        vec!["/user/path".to_string()],
        "User config rw-paths should completely replace system config rw-paths"
    );

    log_message(&log_path, "rw-paths replacement test completed");

    assert!(
        log_path.exists(),
        "Test log file should exist at: {}",
        log_path.display()
    );
}

/// Verifies that nested limits values are properly merged, with individual
/// fields from higher-precedence layers overriding those from lower layers.
///
/// Test scenario:
/// - System sets: pids-max = 512, memory-max = "1G", cpu-max = "50000 100000"
/// - User sets: pids-max = 2048
/// - Repo sets: memory-max = "4G"
/// - Expected result: pids-max = 2048 (user), memory-max = "4G" (repo), cpu-max = "50000 100000" (system)
#[tokio::test]
async fn test_sandbox_config_limits_nested_merge() {
    let log_path = setup_test_logging("test_sandbox_config_limits_nested_merge");

    log_message(
        &log_path,
        "Testing that limits nested values merge correctly",
    );

    let temp_dir = TempDir::new().unwrap();
    let repo_root = temp_dir.path().join("repo");
    fs::create_dir(&repo_root).unwrap();

    // Create system config with limits
    let system_config_path = temp_dir.path().join("system_config.toml");
    fs::write(
        &system_config_path,
        r#"
        [sandbox.limits]
        pids-max = 512
        memory-max = "1G"
        cpu-max = "50000 100000"
        "#,
    )
    .unwrap();

    // Create user config - only overrides pids-max
    let user_config_path = temp_dir.path().join("user_config.toml");
    fs::write(
        &user_config_path,
        r#"
        [sandbox.limits]
        pids-max = 2048
        "#,
    )
    .unwrap();

    // Create repo config - only overrides memory-max
    let repo_config_path = repo_root.join(".agents").join("config.toml");
    fs::create_dir_all(repo_config_path.parent().unwrap()).unwrap();
    fs::write(
        &repo_config_path,
        r#"
        [sandbox.limits]
        memory-max = "4G"
        "#,
    )
    .unwrap();

    let paths = Paths {
        system: system_config_path,
        user: user_config_path,
        repo: Some(repo_config_path),
        repo_user: None,
        cli_config: None,
    };

    let resolved = load_all(&paths, None).unwrap();
    let sandbox_config: SandboxConfig =
        config_core::extract::get_at(&resolved.json, "sandbox").unwrap();

    let limits = sandbox_config.limits.expect("limits should be present");

    // Each limit field should come from the appropriate precedence level
    assert_eq!(
        limits.pids_max,
        Some(2048),
        "User config pids-max=2048 should override system"
    );
    assert_eq!(
        limits.memory_max,
        Some("4G".to_string()),
        "Repo config memory-max=4G should override user/system"
    );
    assert_eq!(
        limits.cpu_max,
        Some("50000 100000".to_string()),
        "System config cpu-max should persist (not overridden)"
    );

    log_message(&log_path, "Limits nested merge test completed");

    assert!(
        log_path.exists(),
        "Test log file should exist at: {}",
        log_path.display()
    );
}

/// Verifies the full precedence chain with all layers present.
///
/// Precedence (highest to lowest): cli-config > repo-user > repo > user > system
///
/// Test scenario:
/// - System sets: mode = "static", debug = false, allow-network = false
/// - User sets: debug = true
/// - Repo sets: allow-network = true
/// - Repo-user sets: containers = true
/// - CLI config sets: mode = "dynamic"
/// - Expected result: mode = "dynamic", debug = true, allow-network = true, containers = true
#[tokio::test]
async fn test_sandbox_config_full_precedence_chain() {
    let log_path = setup_test_logging("test_sandbox_config_full_precedence_chain");

    log_message(&log_path, "Testing full precedence chain with all layers");

    let temp_dir = TempDir::new().unwrap();
    let repo_root = temp_dir.path().join("repo");
    fs::create_dir(&repo_root).unwrap();

    // Create system config (lowest precedence for file-based config)
    let system_config_path = temp_dir.path().join("system_config.toml");
    fs::write(
        &system_config_path,
        r#"
        [sandbox]
        mode = "static"
        debug = false
        allow-network = false
        tmpfs-size = "128m"
        "#,
    )
    .unwrap();

    // Create user config
    let user_config_path = temp_dir.path().join("user_config.toml");
    fs::write(
        &user_config_path,
        r#"
        [sandbox]
        debug = true
        "#,
    )
    .unwrap();

    // Create repo config
    let repo_config_path = repo_root.join(".agents").join("config.toml");
    fs::create_dir_all(repo_config_path.parent().unwrap()).unwrap();
    fs::write(
        &repo_config_path,
        r#"
        [sandbox]
        allow-network = true
        "#,
    )
    .unwrap();

    // Create repo-user config
    let repo_user_config_path = repo_root.join(".agents").join("config.local.toml");
    fs::write(
        &repo_user_config_path,
        r#"
        [sandbox]
        containers = true
        "#,
    )
    .unwrap();

    // Create CLI config (highest precedence for file-based config)
    let cli_config_path = temp_dir.path().join("cli_config.toml");
    fs::write(
        &cli_config_path,
        r#"
        [sandbox]
        mode = "dynamic"
        "#,
    )
    .unwrap();

    let paths = Paths {
        system: system_config_path,
        user: user_config_path,
        repo: Some(repo_config_path),
        repo_user: Some(repo_user_config_path),
        cli_config: Some(cli_config_path),
    };

    let resolved = load_all(&paths, None).unwrap();
    let sandbox_config: SandboxConfig =
        config_core::extract::get_at(&resolved.json, "sandbox").unwrap();

    // Verify each value comes from the correct precedence level
    assert_eq!(
        sandbox_config.mode,
        Some(SandboxMode::Dynamic),
        "CLI config mode=dynamic should win (highest precedence)"
    );
    assert_eq!(
        sandbox_config.debug,
        Some(true),
        "User config debug=true should override system"
    );
    assert_eq!(
        sandbox_config.allow_network,
        Some(true),
        "Repo config allow-network=true should override user/system"
    );
    assert_eq!(
        sandbox_config.containers,
        Some(true),
        "Repo-user config containers=true should be present"
    );
    assert_eq!(
        sandbox_config.tmpfs_size,
        Some("128m".to_string()),
        "System config tmpfs-size should persist (not overridden by any layer)"
    );

    log_message(&log_path, "Full precedence chain test completed");

    assert!(
        log_path.exists(),
        "Test log file should exist at: {}",
        log_path.display()
    );
}

/// Verifies that overlay-paths and blacklist-paths lists are replaced (not merged)
/// similar to rw-paths.
#[tokio::test]
async fn test_sandbox_config_path_lists_replacement() {
    let log_path = setup_test_logging("test_sandbox_config_path_lists_replacement");

    log_message(
        &log_path,
        "Testing that path lists are replaced, not merged",
    );

    let temp_dir = TempDir::new().unwrap();

    // Create system config with path lists
    let system_config_path = temp_dir.path().join("system_config.toml");
    fs::write(
        &system_config_path,
        r#"
        [sandbox]
        overlay-paths = ["/sys/overlay1", "/sys/overlay2"]
        blacklist-paths = ["/sys/blacklist1"]
        "#,
    )
    .unwrap();

    // Create user config with different path lists
    let user_config_path = temp_dir.path().join("user_config.toml");
    fs::write(
        &user_config_path,
        r#"
        [sandbox]
        overlay-paths = ["/user/overlay"]
        "#,
    )
    .unwrap();

    let paths = Paths {
        system: system_config_path,
        user: user_config_path,
        repo: None,
        repo_user: None,
        cli_config: None,
    };

    let resolved = load_all(&paths, None).unwrap();
    let sandbox_config: SandboxConfig =
        config_core::extract::get_at(&resolved.json, "sandbox").unwrap();

    // User's overlay-paths should completely replace system's
    assert_eq!(
        sandbox_config.overlay_paths,
        vec!["/user/overlay".to_string()],
        "User overlay-paths should replace system overlay-paths"
    );

    // System's blacklist-paths should persist since user didn't override
    assert_eq!(
        sandbox_config.blacklist_paths,
        vec!["/sys/blacklist1".to_string()],
        "System blacklist-paths should persist when not overridden"
    );

    log_message(&log_path, "Path lists replacement test completed");

    assert!(
        log_path.exists(),
        "Test log file should exist at: {}",
        log_path.display()
    );
}

/// Verifies that effective_* methods work correctly after config merging.
///
/// This tests that the convenience methods on SandboxConfig return
/// correct values after the merge process, using defaults where appropriate.
#[tokio::test]
async fn test_sandbox_config_effective_values_after_merge() {
    let log_path = setup_test_logging("test_sandbox_config_effective_values_after_merge");

    log_message(&log_path, "Testing effective_* methods after merge");

    let temp_dir = TempDir::new().unwrap();

    // Create system config with partial settings
    let system_config_path = temp_dir.path().join("system_config.toml");
    fs::write(
        &system_config_path,
        r#"
        [sandbox]
        mode = "static"
        "#,
    )
    .unwrap();

    let paths = Paths {
        system: system_config_path,
        user: temp_dir.path().join("user.toml"),
        repo: None,
        repo_user: None,
        cli_config: None,
    };

    let resolved = load_all(&paths, None).unwrap();
    let sandbox_config: SandboxConfig =
        config_core::extract::get_at(&resolved.json, "sandbox").unwrap();

    // Test effective_* methods
    assert_eq!(
        sandbox_config.effective_mode(),
        SandboxMode::Static,
        "effective_mode should return configured value"
    );
    assert!(
        sandbox_config.effective_debug(),
        "effective_debug should return default (true) when not configured"
    );
    assert!(
        !sandbox_config.effective_allow_network(),
        "effective_allow_network should return default (false) when not configured"
    );
    assert!(
        sandbox_config.effective_containers(),
        "effective_containers should return default (true) when not configured"
    );
    assert!(
        sandbox_config.effective_vm(),
        "effective_vm should return default (true) when not configured"
    );
    assert!(
        !sandbox_config.effective_allow_kvm(),
        "effective_allow_kvm should return default (false) when not configured"
    );
    assert_eq!(
        sandbox_config.tmpfs_size, None,
        "tmpfs-size is left for host-relative resolution when not configured"
    );

    // Unset limits stay unset: `sandbox_defaults` resolves them per host.
    let limits = sandbox_config.effective_limits();
    assert_eq!(
        limits.pids_max, None,
        "effective_limits should leave pids_max for host-relative resolution"
    );
    assert_eq!(
        limits.cpu_max, None,
        "effective_limits should leave cpu_max unset (no default CPU quota)"
    );
    assert_eq!(
        limits.memory_max, None,
        "effective_limits should leave memory_max for runtime policy resolution"
    );

    log_message(&log_path, "Effective values after merge test completed");

    assert!(
        log_path.exists(),
        "Test log file should exist at: {}",
        log_path.display()
    );
}
