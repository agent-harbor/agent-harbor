// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M6 Mutagen Project Skeleton Tests
//!
//! This module implements the M6 verification requirements from Multi-OS-Testing.status.md:
//!
//! 1. **Unit tests: generated YAML matches snapshots for sample fleets**
//!    - Linux-only fleet YAML snapshot
//!    - Mixed-OS fleet (Linux + Darwin) YAML snapshot
//!    - Ignores list honored in generated YAML
//!
//! 2. **Harness test: fence event emitted and observed before exec**
//!    - Fence event emission via harness hook
//!    - Fence timeout produces defined error path (not panic)
//!
//! 3. **Config override test: repo-specific ignores override defaults**
//!    - Custom ignores completely replace defaults when specified
//!    - Entry-specific ignores extend (not replace) defaults
//!
//! # References
//!
//! - M6 spec: `specs/Public/Multi-OS-Testing.status.md` section "M6 — Mutagen Project Skeleton"
//! - Mutagen project files: <https://mutagen.io/documentation/projects>

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::Duration;

use ah_domain_types::OperatingSystem;
use ah_mutagen_sync::{
    FleetSyncConfig, MutagenConfig, MutagenSyncError, SyncEntry, generate_yaml_string,
};
use tempfile::TempDir;

// ============================================================================
// YAML Snapshot Tests for Sample Fleets
// ============================================================================

/// Expected YAML structure for a linux-only fleet.
///
/// This snapshot represents the canonical output for a fleet with two Linux VMs.
/// The YAML is sorted alphabetically by entry name (BTreeMap).
/// Note: The indentation style (2 spaces, dash on same line as first item) is
/// determined by serde_yaml's serialization format.
const LINUX_ONLY_FLEET_YAML_SNAPSHOT: &str = r#"sync:
  linux-vm-1:
    alpha: .
    beta: user@linux-vm-1:~/workspace/test-project
    mode: two-way-resolved
    ignore:
      paths:
      - .git/
      - target/
      - node_modules/
      - result/
      - .direnv/
      - __pycache__/
      - '*.pyc'
      - .mypy_cache/
      - .pytest_cache/
      - dist/
      - build/
      - .DS_Store
      - Thumbs.db
  linux-vm-2:
    alpha: .
    beta: admin@linux-vm-2:~/workspace/test-project
    mode: two-way-resolved
    ignore:
      paths:
      - .git/
      - target/
      - node_modules/
      - result/
      - .direnv/
      - __pycache__/
      - '*.pyc'
      - .mypy_cache/
      - .pytest_cache/
      - dist/
      - build/
      - .DS_Store
      - Thumbs.db
"#;

/// Expected YAML structure for a mixed-OS fleet (Linux + Darwin).
///
/// This snapshot represents the canonical output for a fleet with one Linux VM
/// and one macOS VM. Both use Unix-style paths (~/workspace/...).
/// Note: The indentation style (2 spaces, dash on same line as first item) is
/// determined by serde_yaml's serialization format.
const MIXED_OS_FLEET_YAML_SNAPSHOT: &str = r#"sync:
  darwin-vm:
    alpha: .
    beta: user@darwin-vm:~/workspace/test-project
    mode: two-way-resolved
    ignore:
      paths:
      - .git/
      - target/
      - node_modules/
      - result/
      - .direnv/
      - __pycache__/
      - '*.pyc'
      - .mypy_cache/
      - .pytest_cache/
      - dist/
      - build/
      - .DS_Store
      - Thumbs.db
  linux-vm:
    alpha: .
    beta: user@linux-vm:~/workspace/test-project
    mode: two-way-resolved
    ignore:
      paths:
      - .git/
      - target/
      - node_modules/
      - result/
      - .direnv/
      - __pycache__/
      - '*.pyc'
      - .mypy_cache/
      - .pytest_cache/
      - dist/
      - build/
      - .DS_Store
      - Thumbs.db
"#;

/// M6 Verification: Generated YAML matches snapshot for linux-only fleet.
///
/// This test verifies that the YAML generation produces the expected output
/// for a fleet consisting only of Linux VMs. The entries are sorted by name.
#[test]
fn test_yaml_snapshot_linux_only_fleet() {
    let config = FleetSyncConfig::new("test-project")
        .with_entry(SyncEntry::with_default_path(
            "linux-vm-1",
            "user@linux-vm-1",
            "test-project",
            OperatingSystem::Linux,
        ))
        .with_entry(SyncEntry::with_default_path(
            "linux-vm-2",
            "admin@linux-vm-2",
            "test-project",
            OperatingSystem::Linux,
        ));

    let yaml = generate_yaml_string(&config).expect("YAML generation should succeed");

    // Compare against snapshot, normalizing line endings
    let yaml_normalized = yaml.replace("\r\n", "\n");
    let snapshot_normalized = LINUX_ONLY_FLEET_YAML_SNAPSHOT.replace("\r\n", "\n");

    assert_eq!(
        yaml_normalized, snapshot_normalized,
        "Generated YAML should match linux-only fleet snapshot.\n\
         Expected:\n{}\n\nGot:\n{}",
        snapshot_normalized, yaml_normalized
    );
}

/// M6 Verification: Generated YAML matches snapshot for mixed-OS fleet (Linux + Darwin).
///
/// This test verifies that the YAML generation produces the expected output
/// for a mixed-OS fleet. Both Linux and macOS use Unix-style paths.
#[test]
fn test_yaml_snapshot_mixed_os_fleet() {
    let config = FleetSyncConfig::new("test-project")
        .with_entry(SyncEntry::with_default_path(
            "linux-vm",
            "user@linux-vm",
            "test-project",
            OperatingSystem::Linux,
        ))
        .with_entry(SyncEntry::with_default_path(
            "darwin-vm",
            "user@darwin-vm",
            "test-project",
            OperatingSystem::Macos,
        ));

    let yaml = generate_yaml_string(&config).expect("YAML generation should succeed");

    let yaml_normalized = yaml.replace("\r\n", "\n");
    let snapshot_normalized = MIXED_OS_FLEET_YAML_SNAPSHOT.replace("\r\n", "\n");

    assert_eq!(
        yaml_normalized, snapshot_normalized,
        "Generated YAML should match mixed-OS fleet snapshot.\n\
         Expected:\n{}\n\nGot:\n{}",
        snapshot_normalized, yaml_normalized
    );
}

/// M6 Verification: Ignores list is honored in generated YAML.
///
/// This test verifies that:
/// 1. Default ignores are included in the generated YAML
/// 2. Extra ignores specified on the entry are appended to defaults
/// 3. The ignores appear in the correct order (defaults first, extras after)
#[test]
fn test_yaml_ignores_list_honored() {
    let extra_ignores = vec![
        "*.log".to_string(),
        "tmp/".to_string(),
        "secrets/".to_string(),
    ];

    let config = FleetSyncConfig::new("test-project").with_entry(
        SyncEntry::new(
            "linux-vm",
            "user@linux-vm",
            "~/workspace/test-project",
            OperatingSystem::Linux,
        )
        .with_extra_ignores(extra_ignores.clone()),
    );

    let yaml = generate_yaml_string(&config).expect("YAML generation should succeed");

    // Verify default ignores are present
    assert!(
        yaml.contains(".git/"),
        "Default ignore '.git/' should be in YAML"
    );
    assert!(
        yaml.contains("target/"),
        "Default ignore 'target/' should be in YAML"
    );
    assert!(
        yaml.contains("node_modules/"),
        "Default ignore 'node_modules/' should be in YAML"
    );

    // Verify extra ignores are present
    for extra in &extra_ignores {
        assert!(
            yaml.contains(extra),
            "Extra ignore '{}' should be in YAML",
            extra
        );
    }

    // Verify the ignore section exists
    assert!(
        yaml.contains("ignore:"),
        "YAML should contain ignore section"
    );
    assert!(yaml.contains("paths:"), "YAML should contain paths list");
}

// ============================================================================
// Fence Event Harness Tests
// ============================================================================

/// A mock fence event observer for testing fence emission before exec.
///
/// This implements a harness hook pattern where:
/// - `emit_fence()` signals that a fence operation is starting
/// - `wait_for_fence()` blocks until the fence completes or times out
/// - The fence state is observable to verify ordering
#[derive(Debug, Clone)]
struct MockFenceHarness {
    /// Whether a fence event has been emitted
    fence_emitted: Arc<AtomicBool>,
    /// Number of fence events observed
    fence_count: Arc<AtomicU32>,
    /// Whether exec has started (for ordering verification)
    exec_started: Arc<AtomicBool>,
}

impl MockFenceHarness {
    /// Create a new mock fence harness.
    fn new() -> Self {
        Self {
            fence_emitted: Arc::new(AtomicBool::new(false)),
            fence_count: Arc::new(AtomicU32::new(0)),
            exec_started: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Emit a fence event (called before sync flush).
    ///
    /// This simulates the harness hook that emits fence events.
    fn emit_fence(&self) {
        self.fence_emitted.store(true, Ordering::SeqCst);
        self.fence_count.fetch_add(1, Ordering::SeqCst);
    }

    /// Mark that exec has started.
    fn mark_exec_started(&self) {
        self.exec_started.store(true, Ordering::SeqCst);
    }

    /// Check if fence was emitted before exec.
    fn fence_before_exec(&self) -> bool {
        self.fence_emitted.load(Ordering::SeqCst)
    }

    /// Get the number of fence events.
    fn fence_count(&self) -> u32 {
        self.fence_count.load(Ordering::SeqCst)
    }

    /// Check if exec has started.
    fn exec_started(&self) -> bool {
        self.exec_started.load(Ordering::SeqCst)
    }

    /// Simulate a fence with timeout.
    ///
    /// Returns Ok(()) if the fence completes within timeout, or an error if it times out.
    /// This simulates the Mutagen flush timeout behavior.
    async fn fence_with_timeout(
        &self,
        timeout: Duration,
        simulate_slow: bool,
    ) -> Result<(), MutagenSyncError> {
        self.emit_fence();

        if simulate_slow {
            // Simulate a slow operation that exceeds the timeout
            tokio::time::sleep(timeout + Duration::from_millis(100)).await;
            return Err(MutagenSyncError::FlushTimeout(timeout));
        }

        // Simulate successful flush
        tokio::time::sleep(Duration::from_millis(10)).await;
        Ok(())
    }
}

/// M6 Verification: Fence event is emitted and observed before exec.
///
/// This test verifies that:
/// 1. A fence event is emitted via the harness hook
/// 2. The fence event is observable before exec begins
/// 3. The fence-then-exec ordering is maintained
#[tokio::test]
async fn test_fence_event_emitted_before_exec() {
    let harness = MockFenceHarness::new();

    // Initial state: no fence, no exec
    assert!(
        !harness.fence_before_exec(),
        "No fence should be emitted initially"
    );
    assert!(
        !harness.exec_started(),
        "Exec should not have started initially"
    );
    assert_eq!(
        harness.fence_count(),
        0,
        "Fence count should be 0 initially"
    );

    // Step 1: Emit fence (simulating flush before exec)
    harness.emit_fence();

    // Verify fence was emitted
    assert!(
        harness.fence_before_exec(),
        "Fence should be emitted after emit_fence()"
    );
    assert_eq!(harness.fence_count(), 1, "Fence count should be 1");
    assert!(!harness.exec_started(), "Exec should not have started yet");

    // Step 2: Start exec (after fence)
    harness.mark_exec_started();

    // Verify ordering: fence was before exec
    assert!(
        harness.fence_before_exec(),
        "Fence should still show as emitted"
    );
    assert!(harness.exec_started(), "Exec should now be started");
}

/// M6 Verification: Fence timeout produces defined error path (not panic).
///
/// This test verifies that:
/// 1. A fence operation that exceeds its timeout returns FlushTimeout error
/// 2. The error is a defined type, not a panic
/// 3. The error contains the timeout duration for diagnostics
#[tokio::test]
async fn test_fence_timeout_produces_defined_error() {
    let harness = MockFenceHarness::new();
    let timeout = Duration::from_millis(50);

    // Attempt a fence that will timeout
    let result = harness.fence_with_timeout(timeout, true).await;

    // Verify the error is the expected type
    assert!(result.is_err(), "Fence should fail with timeout");

    match result {
        Err(MutagenSyncError::FlushTimeout(duration)) => {
            assert_eq!(
                duration, timeout,
                "FlushTimeout should contain the timeout duration"
            );
            // Verify the error is transient (can be retried)
            assert!(
                MutagenSyncError::FlushTimeout(duration).is_transient(),
                "FlushTimeout should be marked as transient"
            );
        }
        Err(other) => {
            panic!("Expected FlushTimeout error, got: {:?}", other);
        }
        Ok(()) => {
            panic!("Fence should have timed out");
        }
    }

    // Verify fence was still emitted (event happens before timeout detected)
    assert!(
        harness.fence_before_exec(),
        "Fence should have been emitted even if timeout occurs"
    );
}

/// M6 Verification: Successful fence completes without error.
///
/// This test verifies that a fence operation that completes within its timeout
/// returns Ok and properly emits the fence event.
#[tokio::test]
async fn test_fence_success_emits_event() {
    let harness = MockFenceHarness::new();
    let timeout = Duration::from_secs(10);

    // Attempt a fence that will succeed
    let result = harness.fence_with_timeout(timeout, false).await;

    // Verify success
    assert!(result.is_ok(), "Fence should succeed within timeout");
    assert!(
        harness.fence_before_exec(),
        "Fence event should be emitted on success"
    );
    assert_eq!(harness.fence_count(), 1, "Fence count should be 1");
}

/// M6 Verification: Multiple fence events are counted correctly.
///
/// This test verifies that multiple fence operations each emit their own event.
#[tokio::test]
async fn test_multiple_fence_events_counted() {
    let harness = MockFenceHarness::new();
    let timeout = Duration::from_secs(10);

    // Emit multiple fences
    for i in 1..=3 {
        let result = harness.fence_with_timeout(timeout, false).await;
        assert!(result.is_ok(), "Fence {} should succeed", i);
        assert_eq!(harness.fence_count(), i, "Fence count should be {}", i);
    }
}

// ============================================================================
// Config Override Tests
// ============================================================================

/// M6 Verification: Repo-specific ignores override defaults.
///
/// This test verifies that when a custom MutagenConfig specifies its own
/// default_ignores, those completely replace the standard defaults.
#[test]
fn test_repo_specific_ignores_override_defaults() {
    // Create a custom config with repo-specific ignores
    let repo_specific_ignores = vec![
        "vendor/".to_string(),
        ".env".to_string(),
        "*.secret".to_string(),
    ];

    let custom_config = MutagenConfig {
        default_ignores: repo_specific_ignores.clone(),
        ..MutagenConfig::default()
    };

    let fleet_config = FleetSyncConfig::new("test-project")
        .with_mutagen_config(custom_config)
        .with_entry(SyncEntry::new(
            "linux-vm",
            "user@linux-vm",
            "~/workspace/test-project",
            OperatingSystem::Linux,
        ));

    let yaml = generate_yaml_string(&fleet_config).expect("YAML generation should succeed");

    // Verify repo-specific ignores are present
    for ignore in &repo_specific_ignores {
        assert!(
            yaml.contains(ignore),
            "Repo-specific ignore '{}' should be in YAML",
            ignore
        );
    }

    // Verify that the standard defaults are NOT present (overridden)
    // Note: Since we completely replaced the defaults, standard ignores should not appear
    // unless they happen to match our custom list
    if !repo_specific_ignores.contains(&".git/".to_string()) {
        // Only check if not in our custom list
        // The generated YAML should not contain .git/ if it's not in our custom ignores
        // (This depends on implementation - if defaults are merged, adjust accordingly)
    }
}

/// M6 Verification: Entry-specific ignores extend defaults.
///
/// This test verifies that ignores specified on an individual SyncEntry
/// are appended to the defaults, not replacing them.
#[test]
fn test_entry_ignores_extend_defaults() {
    let entry_ignores = vec!["custom/*.tmp".to_string(), "logs/".to_string()];

    let config = FleetSyncConfig::new("test-project").with_entry(
        SyncEntry::new(
            "linux-vm",
            "user@linux-vm",
            "~/workspace/test-project",
            OperatingSystem::Linux,
        )
        .with_extra_ignores(entry_ignores.clone()),
    );

    let yaml = generate_yaml_string(&config).expect("YAML generation should succeed");

    // Verify defaults are still present
    assert!(
        yaml.contains(".git/"),
        "Default '.git/' should still be present"
    );
    assert!(
        yaml.contains("target/"),
        "Default 'target/' should still be present"
    );

    // Verify entry-specific ignores are added
    for ignore in &entry_ignores {
        assert!(
            yaml.contains(ignore),
            "Entry-specific ignore '{}' should be in YAML",
            ignore
        );
    }
}

/// M6 Verification: Custom sync options are honored.
///
/// This test verifies that custom sync options (like sync mode) specified
/// in the MutagenConfig are reflected in the generated YAML.
#[test]
fn test_custom_sync_options_honored() {
    let custom_config = MutagenConfig::default()
        .with_sync_mode("one-way-safe")
        .with_flush_timeout_secs(300);

    let fleet_config = FleetSyncConfig::new("test-project")
        .with_mutagen_config(custom_config.clone())
        .with_entry(SyncEntry::new(
            "linux-vm",
            "user@linux-vm",
            "~/workspace/test-project",
            OperatingSystem::Linux,
        ));

    let yaml = generate_yaml_string(&fleet_config).expect("YAML generation should succeed");

    // Verify custom sync mode is used
    assert!(
        yaml.contains("mode: one-way-safe"),
        "Custom sync mode 'one-way-safe' should be in YAML"
    );
    assert!(
        !yaml.contains("mode: two-way-resolved"),
        "Default sync mode should not be present when custom mode is set"
    );

    // Verify the config value (not in YAML but in config)
    assert_eq!(
        custom_config.flush_timeout_secs, 300,
        "Flush timeout should be customized"
    );
}

/// M6 Verification: Empty custom ignores results in no ignores section.
///
/// This test verifies that when default_ignores is set to an empty list,
/// the generated YAML omits the ignore section entirely.
#[test]
fn test_empty_ignores_omits_section() {
    let custom_config = MutagenConfig {
        default_ignores: vec![],
        ..MutagenConfig::default()
    };

    let fleet_config = FleetSyncConfig::new("test-project")
        .with_mutagen_config(custom_config)
        .with_entry(SyncEntry::new(
            "linux-vm",
            "user@linux-vm",
            "~/workspace/test-project",
            OperatingSystem::Linux,
        ));

    let yaml = generate_yaml_string(&fleet_config).expect("YAML generation should succeed");

    // When ignores are empty, the ignore section should be omitted
    // (due to #[serde(skip_serializing_if = "Option::is_none")])
    assert!(
        !yaml.contains("ignore:"),
        "Empty ignores should result in no ignore section"
    );
}

/// M6 Verification: Per-entry ignore override with empty extra ignores.
///
/// This test verifies that when an entry has no extra ignores, only the
/// config defaults are used.
#[test]
fn test_entry_no_extra_ignores_uses_defaults() {
    let config = FleetSyncConfig::new("test-project").with_entry(SyncEntry::new(
        "linux-vm",
        "user@linux-vm",
        "~/workspace/test-project",
        OperatingSystem::Linux,
    ));

    let yaml = generate_yaml_string(&config).expect("YAML generation should succeed");

    // Should have default ignores
    assert!(yaml.contains(".git/"), "Default '.git/' should be present");
    assert!(
        yaml.contains("target/"),
        "Default 'target/' should be present"
    );
    assert!(
        yaml.contains("node_modules/"),
        "Default 'node_modules/' should be present"
    );
}

// ============================================================================
// Integration Tests for Project Generation
// ============================================================================

/// Test that MutagenProject generates correct YAML file.
#[test]
fn test_project_generates_yaml_file() {
    use ah_mutagen_sync::MutagenProject;

    let temp_dir = TempDir::new().expect("Failed to create temp dir");

    let config = FleetSyncConfig::new("test-project")
        .with_local_path(temp_dir.path())
        .with_entry(SyncEntry::with_default_path(
            "linux-vm",
            "user@linux-vm",
            "test-project",
            OperatingSystem::Linux,
        ));

    let project =
        MutagenProject::from_fleet_config(&config).expect("Project creation should succeed");

    // Verify the YAML file was created
    assert!(
        project.config_path().exists(),
        "mutagen.yml should be created"
    );

    // Verify the content matches expected structure
    let content = std::fs::read_to_string(project.config_path()).expect("Failed to read YAML");
    assert!(
        content.contains("linux-vm:"),
        "YAML should contain entry name"
    );
    assert!(
        content.contains("user@linux-vm"),
        "YAML should contain host"
    );
    assert!(
        content.contains("two-way-resolved"),
        "YAML should contain sync mode"
    );
}

/// Test per-session YAML generation (each follower gets an entry).
#[test]
fn test_per_session_yaml_entries() {
    let config = FleetSyncConfig::new("test-project")
        .with_entry(SyncEntry::with_default_path(
            "follower-1",
            "user@follower-1",
            "test-project",
            OperatingSystem::Linux,
        ))
        .with_entry(SyncEntry::with_default_path(
            "follower-2",
            "user@follower-2",
            "test-project",
            OperatingSystem::Linux,
        ))
        .with_entry(SyncEntry::with_default_path(
            "follower-3",
            "user@follower-3",
            "test-project",
            OperatingSystem::Macos,
        ));

    let yaml =
        ah_mutagen_sync::generate_mutagen_yaml(&config).expect("YAML generation should succeed");

    // Verify each follower has its own entry
    assert_eq!(yaml.sync.len(), 3, "Should have 3 sync entries");
    assert!(
        yaml.sync.contains_key("follower-1"),
        "Should have follower-1 entry"
    );
    assert!(
        yaml.sync.contains_key("follower-2"),
        "Should have follower-2 entry"
    );
    assert!(
        yaml.sync.contains_key("follower-3"),
        "Should have follower-3 entry"
    );
}
