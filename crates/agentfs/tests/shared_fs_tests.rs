// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Test code may use eprintln! for skip messages per Logging Guidelines
// (see specs/Public/Logging-Guidelines.md "Test Code" section)
#![allow(clippy::disallowed_methods)]

//! Shared filesystem integration tests that run against Interpose, FUSE, and FSKit backends.
//!
//! These tests execute the filesystem-agnostic test commands from the `agentfs-e2e-test-helper`
//! binary against both transport modes, ensuring consistent behavior across backends.
//!
//! # Running the Tests
//!
//! These tests are part of the regular test suite and run with `cargo test` or `just test-rust`.
//! They gracefully skip when the required infrastructure is not available:
//!
//! - For FUSE mode: macFUSE installed and the `agentfs-fuse-host` binary built
//! - For Interpose mode: macOS with `agentfs-daemon` and `libagentfs_interpose_shim.dylib` built
//! - For FSKit mode: macOS 15.4+ with the AgentHarborFS FSKit extension activated
//! - For all modes: The `agentfs-e2e-test-helper` binary must be built
//!
//! When prerequisites are not met, tests emit a skip message and return successfully,
//! allowing the test suite to pass even on systems without FUSE or interpose support.

use agentfs::config::{BackstoreSpec, ModeConfig};
use agentfs::modes::{FSKitMode, FuseMode, InterposeMode, WinFspMode};
use agentfs::{AgentFsError, AgentFsMode};
use ci_skip_tracker::skip_void;
use rstest::rstest;
use serial_test::serial;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// Transport type for test parametrization.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Transport {
    Interpose,
    Fuse,
    FSKit,
    WinFsp,
}

impl std::fmt::Display for Transport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Transport::Interpose => write!(f, "interpose"),
            Transport::Fuse => write!(f, "fuse"),
            Transport::FSKit => write!(f, "fskit"),
            Transport::WinFsp => write!(f, "winfsp"),
        }
    }
}

/// Backstore configuration for FSKit-specific tests.
#[derive(Debug, Clone, Copy)]
enum BackstoreConfig {
    InMemory,
    BumpAllocator,
}

/// Find the agentfs-e2e-test-helper binary path.
fn find_test_helper_path() -> Result<PathBuf, String> {
    let profile = std::env::var("PROFILE").unwrap_or_else(|_| "debug".into());
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("target")
        .join(&profile);

    let helper_name = if cfg!(target_os = "windows") {
        "agentfs-e2e-test-helper.exe"
    } else {
        "agentfs-e2e-test-helper"
    };

    let helper_path = root.join(helper_name);
    if helper_path.exists() {
        return Ok(helper_path);
    }

    Err(format!(
        "agentfs-e2e-test-helper binary not found at {}. Build with: cargo build -p agentfs-e2e-tests",
        helper_path.display()
    ))
}

/// Check that the test helper binary exists, skip if not.
/// Must be called before expensive setup (mount creation).
macro_rules! require_test_helper {
    () => {
        if find_test_helper_path().is_err() {
            skip_void!("agentfs-e2e-test-helper not built (run: cargo build -p agentfs-e2e-tests)");
        }
    };
}

/// Counter for generating unique test subdirectory names within a pre-existing mount.
static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Well-known path for the pre-existing FSKit test filesystem.
/// Created by `just create-test-filesystems` and persisted across test runs.
const PREEXISTING_FSKIT_MOUNT: &str = ".cache/agent-harbor/fskit_mount";

/// Check if a pre-existing FSKit mount is available and usable.
///
/// Returns the mount point path if `~/.cache/agent-harbor/fskit_mount` exists and
/// is an actual FSKit mount (verified via the `mount` command output).
fn try_preexisting_fskit_mount() -> Option<PathBuf> {
    let home = dirs::home_dir()?;
    let mount_point = home.join(PREEXISTING_FSKIT_MOUNT);
    if !mount_point.exists() {
        return None;
    }

    // Verify it's actually mounted (not just an empty directory)
    let output = std::process::Command::new("mount").output().ok()?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let mount_str = mount_point.to_str()?;
    if stdout.contains(mount_str) {
        Some(mount_point)
    } else {
        None
    }
}

/// Create an isolated subdirectory within the pre-existing mount for a test.
///
/// Each test gets its own subdirectory (e.g., `test_42/`) to avoid interference
/// when tests run in parallel or leave artifacts.
fn create_test_subdir(mount_point: &std::path::Path) -> Result<PathBuf, AgentFsError> {
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let pid = std::process::id();
    let subdir = mount_point.join(format!("test_{}_{}", pid, id));
    std::fs::create_dir_all(&subdir).map_err(AgentFsError::Io)?;
    Ok(subdir)
}

/// Unified test setup that handles all transports, with pre-existing mount optimization for FSKit.
///
/// Encapsulates the working directory and optional mode, providing a uniform interface
/// for running test commands and tearing down regardless of whether we're using a
/// fresh mount or a pre-existing one.
struct TestSetup {
    working_dir: PathBuf,
    /// None when reusing a pre-existing FSKit mount.
    mode: Option<Box<dyn AgentFsMode>>,
    /// True if working_dir is a subdirectory we created inside a pre-existing mount.
    is_subdir: bool,
}

impl TestSetup {
    /// Set up a test environment for the given transport.
    ///
    /// For FSKit with InMemory backstore, prefers the pre-existing mount from
    /// `just create-test-filesystems` (~0ms) over creating a fresh mount (~5-10s).
    async fn new(transport: Transport, backstore: BackstoreConfig) -> Result<Self, AgentFsError> {
        // FSKit + InMemory: try pre-existing mount for near-instant setup
        if matches!(transport, Transport::FSKit) && matches!(backstore, BackstoreConfig::InMemory) {
            if let Some(mount_point) = try_preexisting_fskit_mount() {
                let subdir = create_test_subdir(&mount_point)?;
                return Ok(Self {
                    working_dir: subdir,
                    mode: None,
                    is_subdir: true,
                });
            }
        }

        let mode = create_mode(transport);
        let working_dir = setup_mode_with_backstore(mode.as_ref(), backstore).await?;
        Ok(Self {
            working_dir,
            mode: Some(mode),
            is_subdir: false,
        })
    }

    /// Run a test command against this setup.
    async fn run_command(&self, test_name: &str, args: &[&str]) -> Result<(), AgentFsError> {
        if let Some(ref mode) = self.mode {
            run_test_command(mode.as_ref(), &self.working_dir, test_name, args).await
        } else {
            // Pre-existing mount: run the helper binary directly
            Self::run_command_direct(&self.working_dir, test_name, args).await
        }
    }

    /// Run a test command directly without going through a mode.
    async fn run_command_direct(
        working_dir: &std::path::Path,
        test_name: &str,
        args: &[&str],
    ) -> Result<(), AgentFsError> {
        let helper_path = find_test_helper_path().map_err(AgentFsError::CommandFailed)?;

        let mut full_args = vec![test_name];
        full_args.extend_from_slice(args);

        let output = tokio::process::Command::new(helper_path.to_str().unwrap())
            .args(&full_args)
            .current_dir(working_dir)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .output()
            .await
            .map_err(|e| {
                AgentFsError::CommandFailed(format!("Failed to execute test helper: {}", e))
            })?;

        if !output.status.success() {
            return Err(AgentFsError::CommandFailed(format!(
                "Test command '{}' failed with exit code {}\nstdout: {}\nstderr: {}",
                test_name,
                output.status.code().unwrap_or(-1),
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr),
            )));
        }

        Ok(())
    }

    /// Clean up the test environment.
    async fn teardown(self) {
        if self.is_subdir {
            let _ = std::fs::remove_dir_all(&self.working_dir);
        }
        if let Some(mode) = self.mode {
            let _ = mode.teardown().await;
        }
    }
}

/// Create an AgentFsMode instance for the given transport.
fn create_mode(transport: Transport) -> Box<dyn AgentFsMode> {
    match transport {
        Transport::Interpose => Box::new(InterposeMode::new()),
        Transport::Fuse => Box::new(FuseMode::new()),
        Transport::FSKit => Box::new(FSKitMode::new()),
        Transport::WinFsp => Box::new(WinFspMode::new()),
    }
}

/// Check if the given transport is available on this platform.
fn transport_available(transport: Transport) -> bool {
    match transport {
        #[cfg(target_os = "macos")]
        Transport::Interpose => {
            // Check if daemon and dylib exist
            agentfs::modes::find_daemon_path().is_ok() && agentfs::modes::find_dylib_path().is_ok()
        }
        #[cfg(not(target_os = "macos"))]
        Transport::Interpose => false,

        #[cfg(any(target_os = "linux", target_os = "macos"))]
        Transport::Fuse => {
            // Check if FUSE host binary exists
            agentfs::modes::find_fuse_host_path().is_ok()
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        Transport::Fuse => false,

        #[cfg(target_os = "macos")]
        Transport::FSKit => {
            // Check if FSKit extension is activated via pluginkit
            agentfs::modes::is_fskit_extension_active()
        }
        #[cfg(not(target_os = "macos"))]
        Transport::FSKit => false,

        #[cfg(target_os = "windows")]
        Transport::WinFsp => {
            // Check if WinFSP host binary exists
            agentfs::modes::find_winfsp_host_path().is_ok()
        }
        #[cfg(not(target_os = "windows"))]
        Transport::WinFsp => false,
    }
}

/// Run a test command against the given mode and verify it succeeds.
async fn run_test_command(
    mode: &dyn AgentFsMode,
    working_dir: &std::path::Path,
    test_name: &str,
    args: &[&str],
) -> Result<(), AgentFsError> {
    let helper_path = find_test_helper_path().map_err(AgentFsError::CommandFailed)?;

    let mut full_args = vec![test_name];
    full_args.extend_from_slice(args);

    let output = mode
        .execute_command(helper_path.to_str().unwrap(), &full_args, working_dir)
        .await?;

    if !output.success() {
        return Err(AgentFsError::CommandFailed(format!(
            "Test command '{}' failed with exit code {}\nstdout: {}\nstderr: {}",
            test_name,
            output.exit_code,
            output.stdout_utf8(),
            output.stderr_utf8()
        )));
    }

    Ok(())
}

/// Setup a mode with a specific backstore configuration and return the working directory.
async fn setup_mode_with_backstore(
    mode: &dyn AgentFsMode,
    backstore: BackstoreConfig,
) -> Result<PathBuf, AgentFsError> {
    // Create a temporary directory to use as the lower layer (base_dir).
    // This provides the initial filesystem state that the test commands see.
    let temp_dir = tempfile::Builder::new()
        .prefix("agentfs-shared-test-")
        .tempdir()
        .map_err(AgentFsError::Io)?;

    let base_dir = temp_dir.path().to_path_buf();

    let config = match backstore {
        BackstoreConfig::InMemory => ModeConfig {
            // Upper layer: InMemory backstore for test writes
            backstore: BackstoreSpec::InMemory,
            // Lower layer: the temp directory (overlay base)
            base_dir: Some(base_dir),
            // Use 30s timeout to ensure graceful skip before nextest's 60s timeout
            timeout: Duration::from_secs(30),
            label: Some("shared-fs-test".to_string()),
            fuse_standalone: true,
            ..Default::default()
        },
        BackstoreConfig::BumpAllocator => ModeConfig {
            backstore: BackstoreSpec::InMemory,
            base_dir: Some(base_dir),
            timeout: Duration::from_secs(30),
            label: Some("shared-fs-test-bump".to_string()),
            fuse_standalone: true,
            use_bump_allocator: true,
            sparse_device_size_mb: 50,
            ..Default::default()
        },
    };

    let result = mode.setup(&config).await?;

    // Leak the temp_dir so it stays alive for the duration of the test
    // (it will be cleaned up when the test process exits)
    std::mem::forget(temp_dir);

    Ok(result.working_dir)
}

// =============================================================================
// Shared filesystem tests
// =============================================================================
//
// Each test is parametrized over Transport::{Interpose, Fuse, FSKit} using rstest.
// Tests are serialized to avoid concurrent FUSE mount conflicts.
//
// FSKit tests automatically reuse the pre-existing mount from `just create-test-filesystems`
// when available, reducing per-test setup time from ~5-10s to near-instant.

/// Test basic file open/read/write operations.
#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_basic_open(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_basic_open for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_basic_open for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let test_file = setup.working_dir.join("basic_open_test.txt");
    let result = setup.run_command("basic-open", &[test_file.to_str().unwrap()]).await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "basic-open test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

// Note: test_large_file and test_multiple_files are excluded because they require
// pre-existing files in the working directory, which isn't compatible with the
// interpose mode where files must be created through the interposed syscalls.

/// Test directory operations.
#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_directory_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_directory_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_directory_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup.run_command("directory-ops", &[setup.working_dir.to_str().unwrap()]).await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "directory-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

/// Test metadata operations (stat, lstat, fstat, chmod, truncate, utimes, statfs).
///
/// FSKit is skipped due to known metadata limitations (lstat size discrepancy).
/// See decomposed tests below for FSKit-compatible metadata coverage.
#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_metadata_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_metadata_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    // FSKit has known limitations with metadata operations (lstat size discrepancy)
    if matches!(transport, Transport::FSKit) {
        skip_void!("test_metadata_ops for FSKit transport: known metadata limitations");
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_metadata_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup.run_command("metadata-ops", &[setup.working_dir.to_str().unwrap()]).await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "metadata-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

/// Test namespace operations (link, symlink, rename, unlink).
///
/// FSKit is skipped because it doesn't support hard links (ENOTSUP).
/// See decomposed tests below for FSKit-compatible namespace coverage.
#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_namespace_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_namespace_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    // FSKit doesn't support hard link operations (returns ENOTSUP/errno 45)
    if matches!(transport, Transport::FSKit) {
        skip_void!("test_namespace_ops for FSKit transport: hard links not supported");
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_namespace_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup.run_command("namespace-ops", &[setup.working_dir.to_str().unwrap()]).await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "namespace-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

// =============================================================================
// Decomposed operation tests (symlink, rename, unlink, truncate)
// =============================================================================
//
// These tests break down composite operations so FSKit can participate
// (namespace-ops includes hard links which FSKit doesn't support).

/// Test symlink operations (create, read via symlink, readlink, remove).
#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_symlink_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_symlink_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_symlink_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup.run_command("symlink-ops", &[setup.working_dir.to_str().unwrap()]).await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "symlink-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

/// Test rename operations (file rename, directory rename, content verification).
#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_rename_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_rename_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_rename_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup.run_command("rename-ops", &[setup.working_dir.to_str().unwrap()]).await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "rename-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

/// Test unlink operations (create, unlink, verify ENOENT).
///
/// FSKit is skipped: unlink succeeds but stat still finds the file
/// (directory entry cache not invalidated).
#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_unlink_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_unlink_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_unlink_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup.run_command("unlink-ops", &[setup.working_dir.to_str().unwrap()]).await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "unlink-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

/// Test truncate operations (truncate to smaller size, truncate to 0).
#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_truncate_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_truncate_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_truncate_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup.run_command("truncate-ops", &[setup.working_dir.to_str().unwrap()]).await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "truncate-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

// =============================================================================
// Decomposed metadata tests (chmod, stat-verify)
// =============================================================================
//
// The full metadata-ops test is skipped on FSKit. These decomposed tests
// exercise individual metadata operations that are known to work on FSKit.

/// Test chmod/fchmod operations with verification via stat.
#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_chmod_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_chmod_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_chmod_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup.run_command("chmod-ops", &[setup.working_dir.to_str().unwrap()]).await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "chmod-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

/// Test utimes/futimes operations with verification via stat.
#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_time_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_time_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_time_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup.run_command("time-ops", &[setup.working_dir.to_str().unwrap()]).await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "time-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

/// Test statfs/fstatfs operations.
#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_statfs_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_statfs_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_statfs_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup.run_command("statfs-ops", &[setup.working_dir.to_str().unwrap()]).await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "statfs-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

// =============================================================================
// pjdfstest-inspired tests (chown, open modes, ftruncate, rmdir, mkdir)
// =============================================================================

/// Test chown/fchown operations with verification via stat.
#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_chown_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_chown_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_chown_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup.run_command("chown-ops", &[setup.working_dir.to_str().unwrap()]).await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "chown-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

/// Test open flag combinations (O_CREAT|O_EXCL, O_APPEND, O_TRUNC, ENOENT).
#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_open_modes_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_open_modes_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_open_modes_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup
        .run_command("open-modes-ops", &[setup.working_dir.to_str().unwrap()])
        .await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "open-modes-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

/// Test ftruncate operations via file descriptor (shrink, zero, grow).
#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_ftruncate_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_ftruncate_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_ftruncate_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup.run_command("ftruncate-ops", &[setup.working_dir.to_str().unwrap()]).await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "ftruncate-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

/// Test rmdir operations (empty dir, non-empty dir, ENOENT, ENOTDIR).
#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_rmdir_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_rmdir_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_rmdir_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup.run_command("rmdir-ops", &[setup.working_dir.to_str().unwrap()]).await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "rmdir-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

/// Test mkdir operations (mode preservation, EEXIST, ENOENT).
#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_mkdir_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_mkdir_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_mkdir_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup.run_command("mkdir-ops", &[setup.working_dir.to_str().unwrap()]).await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "mkdir-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

// =============================================================================
// pjdfstest-inspired extended tests (link, write/read, cross-dir rename, deep tree, fd ops)
// =============================================================================

/// Test hard link operations (nlink count, inode sharing, link errors).
///
/// FSKit is skipped: hard links not supported (ENOTSUP).
#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_link_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_link_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    // FSKit doesn't support hard links
    if matches!(transport, Transport::FSKit) {
        skip_void!("test_link_ops for FSKit transport: hard links not supported");
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_link_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup.run_command("link-ops", &[setup.working_dir.to_str().unwrap()]).await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "link-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

/// Test write/read patterns (pwrite, seek, multi-write, content verification).
#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_write_read_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_write_read_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_write_read_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup
        .run_command("write-read-ops", &[setup.working_dir.to_str().unwrap()])
        .await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "write-read-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

/// Test cross-directory rename and atomic replace.
#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_rename_cross_dir_ops(
    #[case] transport: Transport,
    #[case] backstore: BackstoreConfig,
) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_rename_cross_dir_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_rename_cross_dir_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup
        .run_command(
            "rename-cross-dir-ops",
            &[setup.working_dir.to_str().unwrap()],
        )
        .await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "rename-cross-dir-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

/// Test deep directory tree operations (nested mkdir, files at depth, bottom-up removal).
#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_deep_tree_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_deep_tree_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_deep_tree_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup.run_command("deep-tree-ops", &[setup.working_dir.to_str().unwrap()]).await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "deep-tree-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

/// Test file descriptor operations (dup, multiple fds to same file, write via one read via another).
#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_fd_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_fd_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_fd_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup.run_command("fd-ops", &[setup.working_dir.to_str().unwrap()]).await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "fd-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

// =============================================================================
// pjdfstest-inspired extended tests (append, readlink, unlink-open-fd)
// =============================================================================

/// Test O_APPEND write semantics (writes always go to end of file).
#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_append_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_append_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_append_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup.run_command("append-ops", &[setup.working_dir.to_str().unwrap()]).await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "append-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

/// Test readlink and symlink target verification (lstat shows S_IFLNK, stat follows).
#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_readlink_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_readlink_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_readlink_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup.run_command("readlink-ops", &[setup.working_dir.to_str().unwrap()]).await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "readlink-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

/// Test open-unlink-read pattern (fd survives unlink, read/write still work).
#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_unlink_open_fd_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_unlink_open_fd_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_unlink_open_fd_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup
        .run_command("unlink-open-fd-ops", &[setup.working_dir.to_str().unwrap()])
        .await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "unlink-open-fd-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

/// Test POSIX error conditions for path operations (ENAMETOOLONG, ENOTDIR, etc.).
#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_error_path_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_error_path_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_error_path_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup
        .run_command("error-path-ops", &[setup.working_dir.to_str().unwrap()])
        .await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "error-path-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

/// Test file descriptor lifecycle edge cases (dup2, shared positions, independent fds).
#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_fd_lifecycle_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_fd_lifecycle_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_fd_lifecycle_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup
        .run_command("fd-lifecycle-ops", &[setup.working_dir.to_str().unwrap()])
        .await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "fd-lifecycle-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

/// Test sparse file and truncation edge cases (ftruncate extend, seek holes, truncate+extend).
#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_sparse_file_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_sparse_file_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_sparse_file_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup
        .run_command("sparse-file-ops", &[setup.working_dir.to_str().unwrap()])
        .await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "sparse-file-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

/// Test chmod permission bits actually affect file access (EACCES, mode preservation, symlink target).
#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_chmod_perm_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_chmod_perm_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_chmod_perm_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup
        .run_command("chmod-perm-ops", &[setup.working_dir.to_str().unwrap()])
        .await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "chmod-perm-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

/// Test large directory operations (100 files, readdir, partial delete, nested dirs).
#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_large_dir_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_large_dir_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_large_dir_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup.run_command("large-dir-ops", &[setup.working_dir.to_str().unwrap()]).await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "large-dir-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

/// Test atomic rename operations and edge cases (content preservation, atomic replace,
/// inode preservation, directory rename, same-path no-op, ENOENT, file-over-dir error).
#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_atomic_rename_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_atomic_rename_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_atomic_rename_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup
        .run_command("atomic-rename-ops", &[setup.working_dir.to_str().unwrap()])
        .await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "atomic-rename-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

/// Test symlink edge cases (dangling, chains, write-through, permissions, EEXIST).
#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_symlink_edge_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_symlink_edge_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_symlink_edge_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup
        .run_command("symlink-edge-ops", &[setup.working_dir.to_str().unwrap()])
        .await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "symlink-edge-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

/// Test advanced open(2) flag combinations (O_EXCL, O_TRUNC, O_DIRECTORY, O_NOFOLLOW, umask, O_RDWR).
#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_open_flags_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_open_flags_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_open_flags_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup
        .run_command("open-flags-ops", &[setup.working_dir.to_str().unwrap()])
        .await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "open-flags-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

/// Test timestamp manipulation (mtime on create, write, utimes, chmod, rename).
#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_timestamp_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_timestamp_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_timestamp_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup.run_command("timestamp-ops", &[setup.working_dir.to_str().unwrap()]).await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "timestamp-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

/// Test hard link count (st_nlink) behavior inspired by pjdfstest.
///
/// Uses best-effort / SKIP semantics for nlink tracking where interpose may not update counts.
#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_nlink_count_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_nlink_count_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_nlink_count_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup
        .run_command("nlink-count-ops", &[setup.working_dir.to_str().unwrap()])
        .await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "nlink-count-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

/// Test access(2) system call behavior (F_OK, R_OK, W_OK, X_OK) inspired by pjdfstest.
///
/// Permission-sensitive sub-tests use SKIP semantics when running as root or in a
/// permissive environment.
#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_access_check_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_access_check_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_access_check_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup
        .run_command("access-check-ops", &[setup.working_dir.to_str().unwrap()])
        .await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "access-check-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

/// Test scatter/gather I/O operations (pread, pwrite, readv, writev) inspired by pjdfstest.
///
/// Verifies that pwrite at a given offset creates a sparse hole of zeros, pread reads from
/// the correct offset, pwrite preserves the caller's file position, and that writev/readv
/// scatter/gather across multiple iovecs round-trip correctly.
#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_scatter_gather_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_scatter_gather_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_scatter_gather_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup
        .run_command("scatter-gather-ops", &[setup.working_dir.to_str().unwrap()])
        .await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "scatter-gather-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

/// Test rename edge cases inspired by pjdfstest (directory-over-directory semantics,
/// rename into own subdirectory, parent directory entry updates).
#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_rename_edge_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_rename_edge_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_rename_edge_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup
        .run_command("rename-edge-ops", &[setup.working_dir.to_str().unwrap()])
        .await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "rename-edge-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

/// Test ELOOP detection when too many symlinks are encountered during path resolution.
#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_eloop_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_eloop_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_eloop_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup.run_command("eloop-ops", &[setup.working_dir.to_str().unwrap()]).await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "eloop-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

/// Test ENAMETOOLONG error conditions for oversized name and path components.
#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_enametoolong_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_enametoolong_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_enametoolong_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup
        .run_command("enametoolong-ops", &[setup.working_dir.to_str().unwrap()])
        .await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "enametoolong-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

/// Test that SUID/SGID bits are cleared appropriately after write and chown operations.
#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_suid_sgid_clear_ops(
    #[case] transport: Transport,
    #[case] backstore: BackstoreConfig,
) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_suid_sgid_clear_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_suid_sgid_clear_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup
        .run_command(
            "suid-sgid-clear-ops",
            &[setup.working_dir.to_str().unwrap()],
        )
        .await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "suid-sgid-clear-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

/// Test EISDIR error conditions when directory-invalid operations are attempted.
#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_eisdir_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_eisdir_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_eisdir_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup.run_command("eisdir-ops", &[setup.working_dir.to_str().unwrap()]).await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "eisdir-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

/// Test sticky bit (S_ISVTX) directory semantics.
#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_sticky_bit_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_sticky_bit_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_sticky_bit_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup
        .run_command("sticky-bit-ops", &[setup.working_dir.to_str().unwrap()])
        .await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "sticky-bit-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

/// Test lseek operations (SEEK_SET, SEEK_CUR, SEEK_END, past-EOF), inspired by pjdfstest.
#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_lseek_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_lseek_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_lseek_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup.run_command("lseek-ops", &[setup.working_dir.to_str().unwrap()]).await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "lseek-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

/// Test POSIX advisory file locking via fcntl, inspired by pjdfstest.
#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_fcntl_lock_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_fcntl_lock_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_fcntl_lock_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup
        .run_command("fcntl-lock-ops", &[setup.working_dir.to_str().unwrap()])
        .await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "fcntl-lock-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

/// Test readdir iteration completeness and correctness.
#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_readdir_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_readdir_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_readdir_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup.run_command("readdir-ops", &[setup.working_dir.to_str().unwrap()]).await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "readdir-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

/// Test multiple simultaneous opens on the same file, inspired by pjdfstest open tests.
#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_multi_open_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_multi_open_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_multi_open_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup
        .run_command("multi-open-ops", &[setup.working_dir.to_str().unwrap()])
        .await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "multi-open-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

/// Test memory-mapped file I/O consistency.
#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_mmap_consistency_ops(
    #[case] transport: Transport,
    #[case] backstore: BackstoreConfig,
) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_mmap_consistency_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_mmap_consistency_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup
        .run_command(
            "mmap-consistency-ops",
            &[setup.working_dir.to_str().unwrap()],
        )
        .await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "mmap-consistency-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

/// Test multi-threaded concurrent file descriptor operations.
#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_concurrent_fd_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_concurrent_fd_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_concurrent_fd_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup
        .run_command("concurrent-fd-ops", &[setup.working_dir.to_str().unwrap()])
        .await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "concurrent-fd-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

/// Test file type bits from stat/lstat (S_IFREG, S_IFDIR, S_IFLNK), inspired by pjdfstest.
#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_file_type_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_file_type_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_file_type_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup.run_command("file-type-ops", &[setup.working_dir.to_str().unwrap()]).await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "file-type-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

/// Test nanosecond timestamp precision and special values (UTIME_NOW, UTIME_OMIT) via utimensat,
/// inspired by pjdfstest.
#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_utimensat_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_utimensat_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_utimensat_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup.run_command("utimensat-ops", &[setup.working_dir.to_str().unwrap()]).await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "utimensat-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

/// Test file descriptor duplication semantics (dup, dup2, shared offset), inspired by pjdfstest.
#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_dup_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_dup_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_dup_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup.run_command("dup-ops", &[setup.working_dir.to_str().unwrap()]).await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "dup-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

/// Test path resolution edge cases (trailing slash, dot/dotdot, multi-slash, empty path),
/// inspired by pjdfstest.
#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_path_resolution_ops(
    #[case] transport: Transport,
    #[case] backstore: BackstoreConfig,
) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_path_resolution_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_path_resolution_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup
        .run_command(
            "path-resolution-ops",
            &[setup.working_dir.to_str().unwrap()],
        )
        .await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "path-resolution-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

/// Test posix_fallocate space preallocation (pjdfstest inspired).
#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_posix_fallocate_ops(
    #[case] transport: Transport,
    #[case] backstore: BackstoreConfig,
) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_posix_fallocate_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_posix_fallocate_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup
        .run_command(
            "posix-fallocate-ops",
            &[setup.working_dir.to_str().unwrap()],
        )
        .await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "posix-fallocate-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

/// Test umask interaction with file and directory creation (pjdfstest open/mkdir inspired).
#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_umask_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_umask_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_umask_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup.run_command("umask-ops", &[setup.working_dir.to_str().unwrap()]).await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "umask-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

/// Test renaming a file/directory onto itself (pjdfstest rename-00 through rename-03 inspired).
#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_rename_self_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_rename_self_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_rename_self_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup
        .run_command("rename-self-ops", &[setup.working_dir.to_str().unwrap()])
        .await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "rename-self-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

/// Test that writes to an open fd continue working after the file is unlinked (pjdfstest unlink-14 inspired).
#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_write_after_unlink_ops(
    #[case] transport: Transport,
    #[case] backstore: BackstoreConfig,
) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_write_after_unlink_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_write_after_unlink_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup
        .run_command(
            "write-after-unlink-ops",
            &[setup.working_dir.to_str().unwrap()],
        )
        .await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "write-after-unlink-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

/// Test that directory link count (st_nlink) changes correctly with mkdir/rmdir (pjdfstest mkdir/rmdir inspired).
#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_dir_nlink_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_dir_nlink_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_dir_nlink_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup.run_command("dir-nlink-ops", &[setup.working_dir.to_str().unwrap()]).await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "dir-nlink-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

/// Test O_NOFOLLOW behavior on symlinks (pjdfstest open inspired).
#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_nofollow_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_nofollow_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_nofollow_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup.run_command("nofollow-ops", &[setup.working_dir.to_str().unwrap()]).await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "nofollow-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

/// Test truncate(2) error conditions (pjdfstest truncate inspired).
#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_truncate_error_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_truncate_error_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_truncate_error_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup
        .run_command("truncate-error-ops", &[setup.working_dir.to_str().unwrap()])
        .await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "truncate-error-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

/// Test unlink(2) error conditions (pjdfstest unlink inspired).
#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_unlink_error_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_unlink_error_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_unlink_error_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup
        .run_command("unlink-error-ops", &[setup.working_dir.to_str().unwrap()])
        .await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "unlink-error-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

/// Test link(2) error conditions (pjdfstest link inspired).
#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_link_error_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_link_error_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_link_error_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup
        .run_command("link-error-ops", &[setup.working_dir.to_str().unwrap()])
        .await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "link-error-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

/// Test operations on files larger than typical buffer sizes and near 2GB boundary (pjdfstest large I/O inspired).
#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_large_file_ops2(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_large_file_ops2 for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_large_file_ops2 for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup
        .run_command("large-file-ops2", &[setup.working_dir.to_str().unwrap()])
        .await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "large-file-ops2 test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_enotempty_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_enotempty_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_enotempty_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup.run_command("enotempty-ops", &[setup.working_dir.to_str().unwrap()]).await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "enotempty-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_open_creat_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_open_creat_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_open_creat_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup
        .run_command("open-creat-ops", &[setup.working_dir.to_str().unwrap()])
        .await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "open-creat-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_rename_overwrite_ops(
    #[case] transport: Transport,
    #[case] backstore: BackstoreConfig,
) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_rename_overwrite_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_rename_overwrite_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup
        .run_command(
            "rename-overwrite-ops",
            &[setup.working_dir.to_str().unwrap()],
        )
        .await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "rename-overwrite-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_ftruncate_error_ops(
    #[case] transport: Transport,
    #[case] backstore: BackstoreConfig,
) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_ftruncate_error_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_ftruncate_error_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup
        .run_command(
            "ftruncate-error-ops",
            &[setup.working_dir.to_str().unwrap()],
        )
        .await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "ftruncate-error-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_chown_suid_clear_ops(
    #[case] transport: Transport,
    #[case] backstore: BackstoreConfig,
) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_chown_suid_clear_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_chown_suid_clear_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup
        .run_command(
            "chown-suid-clear-ops",
            &[setup.working_dir.to_str().unwrap()],
        )
        .await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "chown-suid-clear-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_mkdir_error_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_mkdir_error_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_mkdir_error_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup
        .run_command("mkdir-error-ops", &[setup.working_dir.to_str().unwrap()])
        .await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "mkdir-error-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_symlink_error_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_symlink_error_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_symlink_error_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup
        .run_command("symlink-error-ops", &[setup.working_dir.to_str().unwrap()])
        .await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "symlink-error-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_stat_symlink_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_stat_symlink_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_stat_symlink_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup
        .run_command("stat-symlink-ops", &[setup.working_dir.to_str().unwrap()])
        .await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "stat-symlink-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_open_dir_error_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_open_dir_error_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_open_dir_error_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup
        .run_command("open-dir-error-ops", &[setup.working_dir.to_str().unwrap()])
        .await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "open-dir-error-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_creat_semantics_ops(
    #[case] transport: Transport,
    #[case] backstore: BackstoreConfig,
) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_creat_semantics_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_creat_semantics_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup
        .run_command(
            "creat-semantics-ops",
            &[setup.working_dir.to_str().unwrap()],
        )
        .await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "creat-semantics-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_fchmod_fd_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_fchmod_fd_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_fchmod_fd_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup.run_command("fchmod-fd-ops", &[setup.working_dir.to_str().unwrap()]).await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "fchmod-fd-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_dup2_replace_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_dup2_replace_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_dup2_replace_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup
        .run_command("dup2-replace-ops", &[setup.working_dir.to_str().unwrap()])
        .await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "dup2-replace-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_pread_error_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_pread_error_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_pread_error_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup
        .run_command("pread-error-ops", &[setup.working_dir.to_str().unwrap()])
        .await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "pread-error-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_o_directory_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_o_directory_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_o_directory_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup
        .run_command("o-directory-ops", &[setup.working_dir.to_str().unwrap()])
        .await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "o-directory-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_close_reuse_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_close_reuse_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_close_reuse_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup
        .run_command("close-reuse-ops", &[setup.working_dir.to_str().unwrap()])
        .await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "close-reuse-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_rename_notempty_ops(
    #[case] transport: Transport,
    #[case] backstore: BackstoreConfig,
) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_rename_notempty_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_rename_notempty_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup
        .run_command(
            "rename-notempty-ops",
            &[setup.working_dir.to_str().unwrap()],
        )
        .await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "rename-notempty-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_link_nofollow_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_link_nofollow_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_link_nofollow_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup
        .run_command("link-nofollow-ops", &[setup.working_dir.to_str().unwrap()])
        .await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "link-nofollow-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_unlink_eisdir_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_unlink_eisdir_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_unlink_eisdir_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup
        .run_command("unlink-eisdir-ops", &[setup.working_dir.to_str().unwrap()])
        .await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "unlink-eisdir-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_write_boundary_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_write_boundary_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_write_boundary_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup
        .run_command("write-boundary-ops", &[setup.working_dir.to_str().unwrap()])
        .await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "write-boundary-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_readdir_complete_ops(
    #[case] transport: Transport,
    #[case] backstore: BackstoreConfig,
) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_readdir_complete_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_readdir_complete_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup
        .run_command(
            "readdir-complete-ops",
            &[setup.working_dir.to_str().unwrap()],
        )
        .await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "readdir-complete-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_fstat_types_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_fstat_types_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_fstat_types_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup
        .run_command("fstat-types-ops", &[setup.working_dir.to_str().unwrap()])
        .await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "fstat-types-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_cross_dev_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_cross_dev_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_cross_dev_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup.run_command("cross-dev-ops", &[setup.working_dir.to_str().unwrap()]).await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "cross-dev-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_truncate_perm_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_truncate_perm_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_truncate_perm_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup
        .run_command("truncate-perm-ops", &[setup.working_dir.to_str().unwrap()])
        .await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "truncate-perm-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_open_many_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_open_many_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_open_many_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup.run_command("open-many-ops", &[setup.working_dir.to_str().unwrap()]).await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "open-many-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_mtime_update_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_mtime_update_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }

    require_test_helper!();

    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_mtime_update_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };

    let result = setup
        .run_command("mtime-update-ops", &[setup.working_dir.to_str().unwrap()])
        .await;
    setup.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "mtime-update-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_chmod_error_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_chmod_error_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }
    require_test_helper!();
    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_chmod_error_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };
    let result = setup
        .run_command("chmod-error-ops", &[setup.working_dir.to_str().unwrap()])
        .await;
    setup.teardown().await;
    result.unwrap_or_else(|e| {
        panic!(
            "chmod-error-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_truncate_follow_ops(
    #[case] transport: Transport,
    #[case] backstore: BackstoreConfig,
) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_truncate_follow_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }
    require_test_helper!();
    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_truncate_follow_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };
    let result = setup
        .run_command(
            "truncate-follow-ops",
            &[setup.working_dir.to_str().unwrap()],
        )
        .await;
    setup.teardown().await;
    result.unwrap_or_else(|e| {
        panic!(
            "truncate-follow-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_lchown_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_lchown_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }
    require_test_helper!();
    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_lchown_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };
    let result = setup.run_command("lchown-ops", &[setup.working_dir.to_str().unwrap()]).await;
    setup.teardown().await;
    result.unwrap_or_else(|e| {
        panic!(
            "lchown-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_hardlink_unlink_ops(
    #[case] transport: Transport,
    #[case] backstore: BackstoreConfig,
) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_hardlink_unlink_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }
    require_test_helper!();
    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_hardlink_unlink_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };
    let result = setup
        .run_command(
            "hardlink-unlink-ops",
            &[setup.working_dir.to_str().unwrap()],
        )
        .await;
    setup.teardown().await;
    result.unwrap_or_else(|e| {
        panic!(
            "hardlink-unlink-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_file_hole_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_file_hole_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }
    require_test_helper!();
    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_file_hole_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };
    let result = setup.run_command("file-hole-ops", &[setup.working_dir.to_str().unwrap()]).await;
    setup.teardown().await;
    result.unwrap_or_else(|e| {
        panic!(
            "file-hole-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_mkfifo_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_mkfifo_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }
    require_test_helper!();
    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_mkfifo_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };
    let result = setup.run_command("mkfifo-ops", &[setup.working_dir.to_str().unwrap()]).await;
    setup.teardown().await;
    result.unwrap_or_else(|e| {
        panic!(
            "mkfifo-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_flock_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_flock_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }
    require_test_helper!();
    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_flock_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };
    let result = setup.run_command("flock-ops", &[setup.working_dir.to_str().unwrap()]).await;
    setup.teardown().await;
    result.unwrap_or_else(|e| {
        panic!(
            "flock-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_fsync_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_fsync_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }
    require_test_helper!();
    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_fsync_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };
    let result = setup.run_command("fsync-ops", &[setup.working_dir.to_str().unwrap()]).await;
    setup.teardown().await;
    result.unwrap_or_else(|e| {
        panic!(
            "fsync-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_open_path_edge_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_open_path_edge_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }
    require_test_helper!();
    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_open_path_edge_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };
    let result = setup
        .run_command("open-path-edge-ops", &[setup.working_dir.to_str().unwrap()])
        .await;
    setup.teardown().await;
    result.unwrap_or_else(|e| {
        panic!(
            "open-path-edge-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_dir_perm_enforce_ops(
    #[case] transport: Transport,
    #[case] backstore: BackstoreConfig,
) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_dir_perm_enforce_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }
    require_test_helper!();
    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_dir_perm_enforce_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };
    let result = setup
        .run_command(
            "dir-perm-enforce-ops",
            &[setup.working_dir.to_str().unwrap()],
        )
        .await;
    setup.teardown().await;
    result.unwrap_or_else(|e| {
        panic!(
            "dir-perm-enforce-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_pwrite_pread_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_pwrite_pread_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }
    require_test_helper!();
    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_pwrite_pread_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };
    let result = setup
        .run_command("pwrite-pread-ops", &[setup.working_dir.to_str().unwrap()])
        .await;
    setup.teardown().await;
    result.unwrap_or_else(|e| {
        panic!(
            "pwrite-pread-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_open_excl_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_open_excl_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }
    require_test_helper!();
    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_open_excl_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };
    let result = setup.run_command("open-excl-ops", &[setup.working_dir.to_str().unwrap()]).await;
    setup.teardown().await;
    result.unwrap_or_else(|e| {
        panic!(
            "open-excl-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_ctime_update_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_ctime_update_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }
    require_test_helper!();
    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_ctime_update_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };
    let result = setup
        .run_command("ctime-update-ops", &[setup.working_dir.to_str().unwrap()])
        .await;
    setup.teardown().await;
    result.unwrap_or_else(|e| {
        panic!(
            "ctime-update-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_rename_open_fd_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_rename_open_fd_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }
    require_test_helper!();
    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_rename_open_fd_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };
    let result = setup
        .run_command("rename-open-fd-ops", &[setup.working_dir.to_str().unwrap()])
        .await;
    setup.teardown().await;
    result.unwrap_or_else(|e| {
        panic!(
            "rename-open-fd-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}

#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[case::fuse(Transport::Fuse, BackstoreConfig::InMemory)]
#[case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)]
#[case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)]
#[case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_nlink_rename_ops(#[case] transport: Transport, #[case] backstore: BackstoreConfig) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_nlink_rename_ops for {} transport ({:?} backstore): infrastructure not available",
            transport, backstore
        ));
    }
    require_test_helper!();
    let setup = match TestSetup::new(transport, backstore).await {
        Ok(s) => s,
        Err(e) => {
            skip_void!(&format!(
                "test_nlink_rename_ops for {} transport ({:?} backstore): setup failed: {}",
                transport, backstore, e
            ));
        }
    };
    let result = setup
        .run_command("nlink-rename-ops", &[setup.working_dir.to_str().unwrap()])
        .await;
    setup.teardown().await;
    result.unwrap_or_else(|e| {
        panic!(
            "nlink-rename-ops test failed for {} transport ({:?} backstore): {}",
            transport, backstore, e
        )
    });
}
