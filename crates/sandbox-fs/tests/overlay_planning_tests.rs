// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for overlay filesystem planning and configuration logic.
//!
//! These tests verify the overlay filesystem setup without requiring actual mount operations,
//! which need root privileges. The tests focus on:
//! - Directory naming conventions (upper/work directories)
//! - Session state directory management
//! - Overlay configuration planning
//! - Blacklist path matching
//! - Static vs dynamic mode behavior
//!
//! Note: Since `ensure_session_state_dir` and `setup_overlay` are private methods,
//! these tests use the public API (`setup_mounts`, `cleanup_mounts`, `is_path_blacklisted`,
//! `config`) and verify behavior through observable side effects (directory creation,
//! configuration state).
//!
//! @tag sandbox-fs

#![cfg(target_os = "linux")]

use sandbox_fs::{FilesystemConfig, FilesystemManager};
use std::fs;
use tempfile::TempDir;

// =============================================================================
// Overlay Directory Naming Convention Tests
// =============================================================================

/// Verifies that overlay directory names follow the expected pattern:
/// - upper{path_with_underscores} for upper directories
/// - work{path_with_underscores} for work directories
///
/// The naming convention converts forward slashes in paths to underscores to
/// create valid directory names within the session state directory.
#[test]
fn test_overlay_directory_name_generation() {
    // The expected directory names should replace '/' with '_'
    let test_cases = vec![
        (
            "/tmp/test/nested",
            "upper_tmp_test_nested",
            "work_tmp_test_nested",
        ),
        ("/home/user", "upper_home_user", "work_home_user"),
        ("/var/log/app", "upper_var_log_app", "work_var_log_app"),
    ];

    for (overlay_path, expected_upper, expected_work) in test_cases {
        // Recreate the internal naming logic
        let upper_name = format!("upper{}", overlay_path.replace('/', "_"));
        let work_name = format!("work{}", overlay_path.replace('/', "_"));

        assert_eq!(
            upper_name, expected_upper,
            "Upper directory naming for '{}' should be '{}'",
            overlay_path, expected_upper
        );
        assert_eq!(
            work_name, expected_work,
            "Work directory naming for '{}' should be '{}'",
            overlay_path, expected_work
        );
    }
}

/// Verifies that root path "/" generates appropriate directory names.
/// The root path should produce "upper_" and "work_" directories.
#[test]
fn test_overlay_directory_name_for_root_path() {
    let overlay_path = "/";
    let upper_name = format!("upper{}", overlay_path.replace('/', "_"));
    let work_name = format!("work{}", overlay_path.replace('/', "_"));

    assert_eq!(
        upper_name, "upper_",
        "Root path upper dir should be 'upper_'"
    );
    assert_eq!(work_name, "work_", "Root path work dir should be 'work_'");
}

/// Verifies that paths with multiple consecutive slashes are handled correctly.
/// Double slashes should result in double underscores in the directory name.
#[test]
fn test_overlay_directory_name_with_consecutive_slashes() {
    let overlay_path = "/tmp//double";
    let upper_name = format!("upper{}", overlay_path.replace('/', "_"));

    assert_eq!(
        upper_name, "upper_tmp__double",
        "Consecutive slashes should result in consecutive underscores"
    );
}

/// Verifies that paths with trailing slashes produce consistent naming.
#[test]
fn test_overlay_directory_name_with_trailing_slash() {
    let overlay_path = "/tmp/test/";
    let upper_name = format!("upper{}", overlay_path.replace('/', "_"));

    assert_eq!(
        upper_name, "upper_tmp_test_",
        "Trailing slash should result in trailing underscore"
    );
}

// =============================================================================
// Session State Directory Creation Tests
// =============================================================================

/// Verifies that session state directory is created when setup_mounts is called
/// with a custom path specified.
#[tokio::test]
async fn test_session_state_directory_creation_with_custom_path() {
    let temp_dir = TempDir::new().expect("Failed to create temp directory");
    let custom_session_path = temp_dir.path().join("custom_session");

    // Ensure the custom path doesn't exist initially
    assert!(
        !custom_session_path.exists(),
        "Custom session path should not exist initially"
    );

    let config = FilesystemConfig {
        session_state_dir: Some(custom_session_path.to_string_lossy().to_string()),
        readonly_paths: Vec::new(), // Avoid actual mount operations
        bind_mounts: Vec::new(),
        overlay_paths: Vec::new(),
        ..Default::default()
    };

    let manager = FilesystemManager::with_config(config);

    // setup_mounts will create the session state directory
    let result = manager.setup_mounts().await;
    assert!(result.is_ok(), "Setup should succeed");

    assert!(
        custom_session_path.exists(),
        "Session state directory should exist after setup"
    );
}

/// Verifies that session state directory uses auto-generated temp path when not specified.
/// The auto-generated path should include the process ID for uniqueness.
#[tokio::test]
async fn test_session_state_directory_creation_with_auto_temp_path() {
    let config = FilesystemConfig {
        session_state_dir: None, // Will use auto-generated temp path
        readonly_paths: Vec::new(),
        bind_mounts: Vec::new(),
        overlay_paths: Vec::new(),
        ..Default::default()
    };

    let manager = FilesystemManager::with_config(config);
    let result = manager.setup_mounts().await;
    assert!(result.is_ok(), "Setup should succeed");

    // Verify the expected path pattern exists
    let temp_dir = std::env::temp_dir();
    let pid = std::process::id();
    let expected_session_dir = temp_dir.join(format!("sandbox-session-{}", pid));

    assert!(
        expected_session_dir.exists(),
        "Auto-generated session directory should exist at expected path"
    );

    // Cleanup the auto-created directory
    let _ = fs::remove_dir(&expected_session_dir);
}

/// Verifies that nested custom session paths are created correctly.
/// Parent directories should be created as needed.
#[tokio::test]
async fn test_session_state_directory_nested_path_creation() {
    let temp_dir = TempDir::new().expect("Failed to create temp directory");
    let nested_path = temp_dir.path().join("level1").join("level2").join("session");

    // Ensure none of the nested paths exist
    assert!(
        !nested_path.exists(),
        "Nested path should not exist initially"
    );

    let config = FilesystemConfig {
        session_state_dir: Some(nested_path.to_string_lossy().to_string()),
        readonly_paths: Vec::new(),
        bind_mounts: Vec::new(),
        overlay_paths: Vec::new(),
        ..Default::default()
    };

    let manager = FilesystemManager::with_config(config);
    let result = manager.setup_mounts().await;

    assert!(result.is_ok(), "Setup should succeed with nested path");
    assert!(
        nested_path.exists(),
        "Nested session directory should be created"
    );
}

// =============================================================================
// Overlay Configuration Tests
// =============================================================================

/// Verifies that overlay configuration with multiple paths stores them correctly.
#[test]
fn test_overlay_configuration_with_multiple_paths() {
    let config = FilesystemConfig {
        overlay_paths: vec![
            "/tmp/overlay1".to_string(),
            "/tmp/overlay2".to_string(),
            "/var/overlay3".to_string(),
        ],
        ..Default::default()
    };

    let manager = FilesystemManager::with_config(config);

    assert_eq!(
        manager.config().overlay_paths.len(),
        3,
        "Should have 3 overlay paths configured"
    );
    assert!(manager.config().overlay_paths.contains(&"/tmp/overlay1".to_string()));
    assert!(manager.config().overlay_paths.contains(&"/tmp/overlay2".to_string()));
    assert!(manager.config().overlay_paths.contains(&"/var/overlay3".to_string()));
}

/// Verifies that overlay setup creates upper and work directories.
/// This test uses setup_mounts which internally calls setup_overlay.
#[tokio::test]
async fn test_overlay_setup_creates_directories() {
    let temp_dir = TempDir::new().expect("Failed to create temp directory");
    let session_dir = temp_dir.path().join("session");
    let overlay_path = temp_dir.path().join("overlay");

    // Create the overlay path (required for setup_overlay to proceed)
    fs::create_dir(&overlay_path).expect("Failed to create overlay path");

    let overlay_path_str = overlay_path.to_string_lossy().to_string();
    let expected_upper = session_dir.join(format!("upper{}", overlay_path_str.replace('/', "_")));
    let expected_work = session_dir.join(format!("work{}", overlay_path_str.replace('/', "_")));

    let config = FilesystemConfig {
        overlay_paths: vec![overlay_path_str],
        session_state_dir: Some(session_dir.to_string_lossy().to_string()),
        readonly_paths: Vec::new(),
        bind_mounts: Vec::new(),
        ..Default::default()
    };

    let manager = FilesystemManager::with_config(config);

    // Directories should not exist before setup
    assert!(
        !expected_upper.exists(),
        "Upper dir should not exist before setup"
    );
    assert!(
        !expected_work.exists(),
        "Work dir should not exist before setup"
    );

    // Run setup - mount will fail without root but directories should be created
    let _ = manager.setup_mounts().await;

    // Directories should exist after setup attempt (created before mount)
    assert!(
        expected_upper.exists(),
        "Upper dir should be created during setup"
    );
    assert!(
        expected_work.exists(),
        "Work dir should be created during setup"
    );
}

// =============================================================================
// Overlay Cleanup Tests
// =============================================================================

/// Verifies that cleanup removes overlay upper and work directories.
#[tokio::test]
async fn test_overlay_cleanup_removes_directories() {
    let temp_dir = TempDir::new().expect("Failed to create temp directory");
    let session_dir = temp_dir.path().join("session");
    let overlay_path = temp_dir.path().join("test_overlay");

    // Create overlay and session directories
    fs::create_dir(&overlay_path).expect("Failed to create overlay path");
    fs::create_dir(&session_dir).expect("Failed to create session directory");

    let overlay_path_str = overlay_path.to_string_lossy().to_string();

    // Manually create upper and work directories to simulate post-setup state
    let upper_dir = session_dir.join(format!("upper{}", overlay_path_str.replace('/', "_")));
    let work_dir = session_dir.join(format!("work{}", overlay_path_str.replace('/', "_")));

    fs::create_dir_all(&upper_dir).expect("Failed to create upper directory");
    fs::create_dir_all(&work_dir).expect("Failed to create work directory");

    // Add some files to upper dir to test recursive removal
    fs::write(upper_dir.join("test_file.txt"), "test content").expect("Failed to create test file");

    assert!(upper_dir.exists(), "Upper dir should exist before cleanup");
    assert!(work_dir.exists(), "Work dir should exist before cleanup");

    let config = FilesystemConfig {
        overlay_paths: vec![overlay_path_str],
        session_state_dir: Some(session_dir.to_string_lossy().to_string()),
        readonly_paths: Vec::new(),
        bind_mounts: Vec::new(),
        ..Default::default()
    };

    let manager = FilesystemManager::with_config(config);

    // Run cleanup - unmount will fail but directories should still be cleaned
    let result = manager.cleanup_mounts().await;
    assert!(result.is_ok(), "Cleanup should complete without error");

    // Verify directories were removed
    assert!(
        !upper_dir.exists(),
        "Upper directory should be removed after cleanup"
    );
    assert!(
        !work_dir.exists(),
        "Work directory should be removed after cleanup"
    );
}

/// Verifies that cleanup gracefully handles non-existent directories.
#[tokio::test]
async fn test_overlay_cleanup_handles_nonexistent_directories() {
    let temp_dir = TempDir::new().expect("Failed to create temp directory");
    let session_dir = temp_dir.path().join("session");
    let overlay_path = temp_dir.path().join("test_overlay");

    // Create directories but don't create upper/work dirs
    fs::create_dir(&overlay_path).expect("Failed to create overlay path");
    fs::create_dir(&session_dir).expect("Failed to create session directory");

    let config = FilesystemConfig {
        overlay_paths: vec![overlay_path.to_string_lossy().to_string()],
        session_state_dir: Some(session_dir.to_string_lossy().to_string()),
        readonly_paths: Vec::new(),
        bind_mounts: Vec::new(),
        ..Default::default()
    };

    let manager = FilesystemManager::with_config(config);

    // Cleanup should succeed even without upper/work directories
    let result = manager.cleanup_mounts().await;
    assert!(
        result.is_ok(),
        "Cleanup should succeed even with non-existent overlay directories"
    );
}

/// Verifies cleanup behavior for multiple overlay paths.
#[tokio::test]
async fn test_overlay_cleanup_multiple_paths() {
    let temp_dir = TempDir::new().expect("Failed to create temp directory");
    let session_dir = temp_dir.path().join("session");
    fs::create_dir(&session_dir).expect("Failed to create session directory");

    // Create multiple overlay paths
    let overlay1 = temp_dir.path().join("overlay1");
    let overlay2 = temp_dir.path().join("overlay2");
    fs::create_dir(&overlay1).expect("Failed to create overlay1");
    fs::create_dir(&overlay2).expect("Failed to create overlay2");

    let overlay1_str = overlay1.to_string_lossy().to_string();
    let overlay2_str = overlay2.to_string_lossy().to_string();

    // Create upper/work directories for both overlays
    let upper1 = session_dir.join(format!("upper{}", overlay1_str.replace('/', "_")));
    let work1 = session_dir.join(format!("work{}", overlay1_str.replace('/', "_")));
    let upper2 = session_dir.join(format!("upper{}", overlay2_str.replace('/', "_")));
    let work2 = session_dir.join(format!("work{}", overlay2_str.replace('/', "_")));

    fs::create_dir_all(&upper1).unwrap();
    fs::create_dir_all(&work1).unwrap();
    fs::create_dir_all(&upper2).unwrap();
    fs::create_dir_all(&work2).unwrap();

    let config = FilesystemConfig {
        overlay_paths: vec![overlay1_str, overlay2_str],
        session_state_dir: Some(session_dir.to_string_lossy().to_string()),
        readonly_paths: Vec::new(),
        bind_mounts: Vec::new(),
        ..Default::default()
    };

    let manager = FilesystemManager::with_config(config);
    let result = manager.cleanup_mounts().await;

    assert!(result.is_ok(), "Cleanup should succeed");
    assert!(!upper1.exists(), "Upper1 should be removed");
    assert!(!work1.exists(), "Work1 should be removed");
    assert!(!upper2.exists(), "Upper2 should be removed");
    assert!(!work2.exists(), "Work2 should be removed");
}

// =============================================================================
// Static Mode vs Dynamic Mode Tests
// =============================================================================

/// Verifies that static mode enables blacklist checking.
#[test]
fn test_static_mode_enables_blacklist() {
    let config = FilesystemConfig {
        static_mode: true,
        blacklist_paths: vec!["/sensitive".to_string(), "/private".to_string()],
        ..Default::default()
    };

    let manager = FilesystemManager::with_config(config);

    assert!(
        manager.config().static_mode,
        "Static mode should be enabled"
    );
    assert!(
        manager.is_path_blacklisted("/sensitive"),
        "Blacklisted path should be identified in static mode"
    );
    assert!(
        manager.is_path_blacklisted("/private/data"),
        "Subdirectory of blacklisted path should be identified"
    );
}

/// Verifies that dynamic mode disables blacklist checking.
#[test]
fn test_dynamic_mode_disables_blacklist() {
    let config = FilesystemConfig {
        static_mode: false,
        blacklist_paths: vec!["/sensitive".to_string(), "/private".to_string()],
        ..Default::default()
    };

    let manager = FilesystemManager::with_config(config);

    assert!(
        !manager.config().static_mode,
        "Static mode should be disabled"
    );
    assert!(
        !manager.is_path_blacklisted("/sensitive"),
        "No paths should be blacklisted in dynamic mode"
    );
    assert!(
        !manager.is_path_blacklisted("/private"),
        "No paths should be blacklisted in dynamic mode"
    );
}

/// Verifies that static mode configuration combines blacklist and overlay paths.
#[test]
fn test_static_mode_with_overlays() {
    let config = FilesystemConfig {
        static_mode: true,
        blacklist_paths: vec!["/sensitive".to_string()],
        overlay_paths: vec!["/tmp".to_string()],
        readonly_paths: vec!["/etc".to_string()],
        ..Default::default()
    };

    let manager = FilesystemManager::with_config(config);

    assert!(manager.config().static_mode);
    assert_eq!(manager.config().blacklist_paths.len(), 1);
    assert_eq!(manager.config().overlay_paths.len(), 1);
    assert_eq!(manager.config().readonly_paths.len(), 1);
}

/// Verifies default configuration is in dynamic mode.
#[test]
fn test_default_is_dynamic_mode() {
    let config = FilesystemConfig::default();
    assert!(!config.static_mode, "Default should be dynamic mode");
}

// =============================================================================
// Blacklist Path Matching Edge Cases
// =============================================================================

/// Verifies exact match for blacklisted paths.
#[test]
fn test_blacklist_exact_match() {
    let config = FilesystemConfig {
        static_mode: true,
        blacklist_paths: vec!["/home".to_string(), "/etc/shadow".to_string()],
        ..Default::default()
    };

    let manager = FilesystemManager::with_config(config);

    assert!(
        manager.is_path_blacklisted("/home"),
        "Exact match '/home' should be blacklisted"
    );
    assert!(
        manager.is_path_blacklisted("/etc/shadow"),
        "Exact match '/etc/shadow' should be blacklisted"
    );
}

/// Verifies prefix matching for blacklisted paths.
#[test]
fn test_blacklist_prefix_match() {
    let config = FilesystemConfig {
        static_mode: true,
        blacklist_paths: vec!["/home".to_string()],
        ..Default::default()
    };

    let manager = FilesystemManager::with_config(config);

    // Paths starting with blacklisted prefix should be blacklisted
    assert!(
        manager.is_path_blacklisted("/home/user"),
        "Subdirectory '/home/user' should be blacklisted"
    );
    assert!(
        manager.is_path_blacklisted("/home/user/documents"),
        "Nested subdirectory should be blacklisted"
    );

    // Note: The current implementation uses starts_with, so "/homealone" matches "/home"
    // This is documented behavior of the current implementation
    assert!(
        manager.is_path_blacklisted("/homealone"),
        "starts_with matching means '/homealone' matches '/home'"
    );
}

/// Verifies subdirectory matching for blacklisted paths.
#[test]
fn test_blacklist_subdirectory_match() {
    let config = FilesystemConfig {
        static_mode: true,
        blacklist_paths: vec!["/var/log".to_string()],
        ..Default::default()
    };

    let manager = FilesystemManager::with_config(config);

    assert!(
        manager.is_path_blacklisted("/var/log/auth.log"),
        "File under blacklisted directory should be blacklisted"
    );
    assert!(
        manager.is_path_blacklisted("/var/log/nginx/access.log"),
        "Nested file should be blacklisted"
    );
}

/// Verifies that non-blacklisted paths are not matched.
#[test]
fn test_blacklist_non_matching_paths() {
    let config = FilesystemConfig {
        static_mode: true,
        blacklist_paths: vec!["/home".to_string(), "/etc/shadow".to_string()],
        ..Default::default()
    };

    let manager = FilesystemManager::with_config(config);

    assert!(
        !manager.is_path_blacklisted("/tmp"),
        "'/tmp' should not be blacklisted"
    );
    assert!(
        !manager.is_path_blacklisted("/usr/bin"),
        "'/usr/bin' should not be blacklisted"
    );
    assert!(
        !manager.is_path_blacklisted("/etc/passwd"),
        "'/etc/passwd' should not be blacklisted (only /etc/shadow is)"
    );
    assert!(
        !manager.is_path_blacklisted("/var/tmp"),
        "'/var/tmp' should not be blacklisted"
    );
}

/// Verifies blacklist behavior with empty blacklist list.
#[test]
fn test_blacklist_empty_list() {
    let config = FilesystemConfig {
        static_mode: true,
        blacklist_paths: Vec::new(),
        ..Default::default()
    };

    let manager = FilesystemManager::with_config(config);

    assert!(
        !manager.is_path_blacklisted("/home"),
        "No paths should be blacklisted with empty list"
    );
    assert!(
        !manager.is_path_blacklisted("/etc/shadow"),
        "No paths should be blacklisted with empty list"
    );
}

/// Verifies blacklist with root path "/" - all paths should be blacklisted.
#[test]
fn test_blacklist_root_path() {
    let config = FilesystemConfig {
        static_mode: true,
        blacklist_paths: vec!["/".to_string()],
        ..Default::default()
    };

    let manager = FilesystemManager::with_config(config);

    assert!(
        manager.is_path_blacklisted("/"),
        "Root should be blacklisted"
    );
    assert!(
        manager.is_path_blacklisted("/home"),
        "All paths should be blacklisted when root is"
    );
    assert!(
        manager.is_path_blacklisted("/etc/passwd"),
        "All paths should be blacklisted when root is"
    );
}

/// Verifies blacklist matching with paths containing special characters.
#[test]
fn test_blacklist_special_characters() {
    let config = FilesystemConfig {
        static_mode: true,
        blacklist_paths: vec![
            "/path with spaces".to_string(),
            "/path-with-dashes".to_string(),
            "/path_with_underscores".to_string(),
        ],
        ..Default::default()
    };

    let manager = FilesystemManager::with_config(config);

    assert!(
        manager.is_path_blacklisted("/path with spaces"),
        "Path with spaces should be matched"
    );
    assert!(
        manager.is_path_blacklisted("/path with spaces/subdir"),
        "Subdir of path with spaces should be matched"
    );
    assert!(
        manager.is_path_blacklisted("/path-with-dashes"),
        "Path with dashes should be matched"
    );
    assert!(
        manager.is_path_blacklisted("/path_with_underscores/file"),
        "Subpath of underscore path should be matched"
    );
}

/// Verifies that blacklist paths are case-sensitive.
#[test]
fn test_blacklist_case_sensitivity() {
    let config = FilesystemConfig {
        static_mode: true,
        blacklist_paths: vec!["/Home".to_string()],
        ..Default::default()
    };

    let manager = FilesystemManager::with_config(config);

    assert!(
        manager.is_path_blacklisted("/Home"),
        "/Home should be blacklisted"
    );
    // Linux paths are case-sensitive, so /home should not match /Home
    assert!(
        !manager.is_path_blacklisted("/home"),
        "/home should NOT match /Home (case-sensitive)"
    );
}

// =============================================================================
// Overlay Path Validation Tests
// =============================================================================

/// Verifies that overlay setup doesn't create directories for non-existent paths.
/// When setup_mounts encounters a non-existent overlay path, it should log and continue.
#[tokio::test]
async fn test_overlay_setup_skips_missing_path() {
    let temp_dir = TempDir::new().expect("Failed to create temp directory");
    let session_dir = temp_dir.path().join("session");
    let non_existent_path = temp_dir.path().join("does_not_exist");

    assert!(!non_existent_path.exists(), "Path should not exist");

    let non_existent_str = non_existent_path.to_string_lossy().to_string();
    let expected_upper = session_dir.join(format!("upper{}", non_existent_str.replace('/', "_")));

    let config = FilesystemConfig {
        overlay_paths: vec![non_existent_str],
        session_state_dir: Some(session_dir.to_string_lossy().to_string()),
        readonly_paths: Vec::new(),
        bind_mounts: Vec::new(),
        ..Default::default()
    };

    let manager = FilesystemManager::with_config(config);

    // Setup should complete (failures are logged, not returned)
    let result = manager.setup_mounts().await;
    assert!(result.is_ok(), "Setup should complete");

    // Upper directory should NOT be created for non-existent overlay path
    assert!(
        !expected_upper.exists(),
        "Upper dir should not be created for non-existent overlay path"
    );
}

/// Verifies that overlay setup proceeds for existing paths.
#[tokio::test]
async fn test_overlay_setup_proceeds_for_existing_path() {
    let temp_dir = TempDir::new().expect("Failed to create temp directory");
    let session_dir = temp_dir.path().join("session");
    let existing_path = temp_dir.path().join("existing_overlay");

    fs::create_dir(&existing_path).expect("Failed to create overlay path");
    assert!(existing_path.exists(), "Path should exist");

    let existing_str = existing_path.to_string_lossy().to_string();
    let expected_upper = session_dir.join(format!("upper{}", existing_str.replace('/', "_")));
    let expected_work = session_dir.join(format!("work{}", existing_str.replace('/', "_")));

    let config = FilesystemConfig {
        overlay_paths: vec![existing_str],
        session_state_dir: Some(session_dir.to_string_lossy().to_string()),
        readonly_paths: Vec::new(),
        bind_mounts: Vec::new(),
        ..Default::default()
    };

    let manager = FilesystemManager::with_config(config);
    let _ = manager.setup_mounts().await;

    // Directories should be created for existing overlay path
    assert!(
        expected_upper.exists(),
        "Upper dir should be created for existing overlay path"
    );
    assert!(
        expected_work.exists(),
        "Work dir should be created for existing overlay path"
    );
}

// =============================================================================
// Configuration Accessor Tests
// =============================================================================

/// Verifies that the config() accessor returns the correct configuration.
#[test]
fn test_config_accessor() {
    let custom_config = FilesystemConfig {
        readonly_paths: vec!["/custom/readonly".to_string()],
        bind_mounts: vec![("/src".to_string(), "/dst".to_string())],
        working_dir: Some("/work".to_string()),
        overlay_paths: vec!["/overlay".to_string()],
        blacklist_paths: vec!["/blacklist".to_string()],
        session_state_dir: Some("/session".to_string()),
        static_mode: true,
        ipc_endpoint_dirs: Vec::new(),
        readonly_bind_mounts: Vec::new(),
        hidden_paths: Vec::new(),
    };

    let manager = FilesystemManager::with_config(custom_config);
    let config = manager.config();

    assert_eq!(config.readonly_paths, vec!["/custom/readonly".to_string()]);
    assert_eq!(
        config.bind_mounts,
        vec![("/src".to_string(), "/dst".to_string())]
    );
    assert_eq!(config.working_dir, Some("/work".to_string()));
    assert_eq!(config.overlay_paths, vec!["/overlay".to_string()]);
    assert_eq!(config.blacklist_paths, vec!["/blacklist".to_string()]);
    assert_eq!(config.session_state_dir, Some("/session".to_string()));
    assert!(config.static_mode);
}

/// Verifies that FilesystemManager::new() creates a manager with default configuration.
#[test]
fn test_new_uses_default_config() {
    let manager = FilesystemManager::new();
    let config = manager.config();

    let default_config = FilesystemConfig::default();

    assert_eq!(config.readonly_paths, default_config.readonly_paths);
    assert_eq!(config.static_mode, default_config.static_mode);
    assert!(config.overlay_paths.is_empty());
    assert!(config.bind_mounts.is_empty());
}

/// Verifies that FilesystemManager implements Default trait correctly.
#[test]
fn test_manager_default_trait() {
    let manager = FilesystemManager::default();
    let config = manager.config();

    // Should be the same as new()
    assert!(!config.static_mode);
    assert!(config.readonly_paths.contains(&"/etc".to_string()));
}

/// Verifies FilesystemConfig default values.
#[test]
fn test_filesystem_config_default_values() {
    let config = FilesystemConfig::default();

    // Verify default readonly paths
    assert!(config.readonly_paths.contains(&"/etc".to_string()));
    assert!(config.readonly_paths.contains(&"/usr".to_string()));
    assert!(config.readonly_paths.contains(&"/bin".to_string()));
    assert!(config.readonly_paths.contains(&"/sbin".to_string()));
    assert!(config.readonly_paths.contains(&"/lib".to_string()));
    assert!(config.readonly_paths.contains(&"/lib64".to_string()));

    // Verify default blacklist paths
    assert!(config.blacklist_paths.contains(&"/home".to_string()));
    assert!(config.blacklist_paths.contains(&"/root".to_string()));
    assert!(config.blacklist_paths.contains(&"/var/log".to_string()));
    assert!(config.blacklist_paths.contains(&"/etc/passwd".to_string()));
    assert!(config.blacklist_paths.contains(&"/etc/shadow".to_string()));
    assert!(config.blacklist_paths.contains(&"/etc/ssh".to_string()));

    // Verify other defaults
    assert!(config.bind_mounts.is_empty());
    assert!(config.working_dir.is_none());
    assert!(config.overlay_paths.is_empty());
    assert!(config.session_state_dir.is_none());
    assert!(!config.static_mode);
}

// =============================================================================
// Working Directory Tests
// =============================================================================

/// Verifies that setup_mounts creates the working directory if it doesn't exist.
#[tokio::test]
async fn test_working_directory_creation() {
    let temp_dir = TempDir::new().expect("Failed to create temp directory");
    let work_dir = temp_dir.path().join("new_work_dir");

    assert!(!work_dir.exists(), "Work dir should not exist initially");

    let config = FilesystemConfig {
        working_dir: Some(work_dir.to_string_lossy().to_string()),
        readonly_paths: Vec::new(),
        overlay_paths: Vec::new(),
        bind_mounts: Vec::new(),
        ..Default::default()
    };

    let manager = FilesystemManager::with_config(config);
    let result = manager.setup_mounts().await;

    assert!(result.is_ok(), "Setup should succeed");
    assert!(work_dir.exists(), "Work directory should be created");
}

/// Verifies that nested working directories are created correctly.
#[tokio::test]
async fn test_working_directory_nested_creation() {
    let temp_dir = TempDir::new().expect("Failed to create temp directory");
    let nested_work = temp_dir.path().join("a").join("b").join("c").join("work");

    assert!(!nested_work.exists(), "Nested work dir should not exist");

    let config = FilesystemConfig {
        working_dir: Some(nested_work.to_string_lossy().to_string()),
        readonly_paths: Vec::new(),
        overlay_paths: Vec::new(),
        bind_mounts: Vec::new(),
        ..Default::default()
    };

    let manager = FilesystemManager::with_config(config);
    let result = manager.setup_mounts().await;

    assert!(
        result.is_ok(),
        "Setup should succeed with nested working dir"
    );
    assert!(
        nested_work.exists(),
        "Nested working directory should be created"
    );
}

// =============================================================================
// Integration Tests
// =============================================================================

/// Full integration test for overlay planning without actual mounts.
/// Verifies the complete flow from configuration to directory setup and cleanup.
#[tokio::test]
async fn test_overlay_planning_integration() {
    let temp_dir = TempDir::new().expect("Failed to create temp directory");

    // Create test directory structure
    let session_dir = temp_dir.path().join("session");
    let overlay1 = temp_dir.path().join("overlay1");
    let overlay2 = temp_dir.path().join("overlay2");
    let work_dir = temp_dir.path().join("workdir");

    fs::create_dir(&overlay1).expect("Failed to create overlay1");
    fs::create_dir(&overlay2).expect("Failed to create overlay2");

    let overlay1_str = overlay1.to_string_lossy().to_string();
    let overlay2_str = overlay2.to_string_lossy().to_string();

    let config = FilesystemConfig {
        readonly_paths: Vec::new(),
        bind_mounts: Vec::new(),
        working_dir: Some(work_dir.to_string_lossy().to_string()),
        overlay_paths: vec![overlay1_str.clone(), overlay2_str.clone()],
        blacklist_paths: vec!["/sensitive".to_string()],
        session_state_dir: Some(session_dir.to_string_lossy().to_string()),
        static_mode: false,
        ipc_endpoint_dirs: Vec::new(),
        readonly_bind_mounts: Vec::new(),
        hidden_paths: Vec::new(),
    };

    let manager = FilesystemManager::with_config(config);

    // Run setup
    let result = manager.setup_mounts().await;
    assert!(result.is_ok(), "Setup should complete");

    // Verify session directory was created
    assert!(session_dir.exists(), "Session directory should exist");

    // Verify work directory was created
    assert!(work_dir.exists(), "Work directory should be created");

    // Verify overlay directories were created
    let upper1 = session_dir.join(format!("upper{}", overlay1_str.replace('/', "_")));
    let work1 = session_dir.join(format!("work{}", overlay1_str.replace('/', "_")));
    let upper2 = session_dir.join(format!("upper{}", overlay2_str.replace('/', "_")));
    let work2 = session_dir.join(format!("work{}", overlay2_str.replace('/', "_")));

    assert!(upper1.exists(), "Upper1 should exist");
    assert!(work1.exists(), "Work1 should exist");
    assert!(upper2.exists(), "Upper2 should exist");
    assert!(work2.exists(), "Work2 should exist");

    // Run cleanup
    let cleanup_result = manager.cleanup_mounts().await;
    assert!(cleanup_result.is_ok(), "Cleanup should succeed");

    // Verify cleanup removed the overlay directories
    assert!(!upper1.exists(), "Upper1 should be removed after cleanup");
    assert!(!work1.exists(), "Work1 should be removed after cleanup");
    assert!(!upper2.exists(), "Upper2 should be removed after cleanup");
    assert!(!work2.exists(), "Work2 should be removed after cleanup");
}

/// Verifies that setup and cleanup can be called multiple times.
#[tokio::test]
async fn test_multiple_setup_cleanup_cycles() {
    let temp_dir = TempDir::new().expect("Failed to create temp directory");
    let session_dir = temp_dir.path().join("session");
    let overlay = temp_dir.path().join("overlay");

    fs::create_dir(&overlay).expect("Failed to create overlay");

    let overlay_str = overlay.to_string_lossy().to_string();
    let upper = session_dir.join(format!("upper{}", overlay_str.replace('/', "_")));

    let config = FilesystemConfig {
        overlay_paths: vec![overlay_str],
        session_state_dir: Some(session_dir.to_string_lossy().to_string()),
        readonly_paths: Vec::new(),
        bind_mounts: Vec::new(),
        ..Default::default()
    };

    let manager = FilesystemManager::with_config(config);

    // First cycle
    manager.setup_mounts().await.expect("First setup should succeed");
    assert!(upper.exists(), "Upper should exist after first setup");

    manager.cleanup_mounts().await.expect("First cleanup should succeed");
    assert!(
        !upper.exists(),
        "Upper should be removed after first cleanup"
    );

    // Second cycle
    manager.setup_mounts().await.expect("Second setup should succeed");
    assert!(upper.exists(), "Upper should exist after second setup");

    manager.cleanup_mounts().await.expect("Second cleanup should succeed");
    assert!(
        !upper.exists(),
        "Upper should be removed after second cleanup"
    );
}
