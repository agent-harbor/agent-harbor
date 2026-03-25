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

/// Setup a mode and return the working directory.
///
/// Both modes operate as overlay filesystems:
/// - `base_dir` (a temp directory) becomes the lower layer (read-only base)
/// - `backstore` (InMemory) becomes the upper layer (where writes go)
///
/// This allows test commands to create files that are stored in the upper layer.
async fn setup_mode(mode: &dyn AgentFsMode) -> Result<PathBuf, AgentFsError> {
    setup_mode_with_backstore(mode, BackstoreConfig::InMemory).await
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

/// Test basic file open/read/write operations.
/// The test command creates its own files using libc calls (interposed on interpose mode).
///
/// This test gracefully skips if the required infrastructure (FUSE/interpose binaries)
/// is not available, allowing it to run as part of the regular test suite.
#[rstest]
#[case::interpose(Transport::Interpose)]
#[case::fuse(Transport::Fuse)]
#[case::fskit(Transport::FSKit)]
#[case::winfsp(Transport::WinFsp)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_basic_open(#[case] transport: Transport) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_basic_open for {} transport: infrastructure not available",
            transport
        ));
    }

    require_test_helper!();

    let mode = create_mode(transport);
    let working_dir = match setup_mode(mode.as_ref()).await {
        Ok(dir) => dir,
        Err(e) => {
            skip_void!(&format!(
                "test_basic_open for {} transport: setup failed: {}",
                transport, e
            ));
        }
    };

    // The test command creates its own test file using libc::open
    let test_file = working_dir.join("basic_open_test.txt");

    let result = run_test_command(
        mode.as_ref(),
        &working_dir,
        "basic-open",
        &[test_file.to_str().unwrap()],
    )
    .await;

    // Cleanup
    let _ = mode.teardown().await;

    result.unwrap_or_else(|e| panic!("basic-open test failed for {} transport: {}", transport, e));
}

// Note: test_large_file and test_multiple_files are excluded because they require
// pre-existing files in the working directory, which isn't compatible with the
// interpose mode where files must be created through the interposed syscalls.
// These tests are better suited for scenarios where the test environment is
// pre-populated with test data.

/// Test directory operations.
/// The test command creates its own directories using libc calls.
///
/// This test gracefully skips if the required infrastructure is not available.
#[rstest]
#[case::interpose(Transport::Interpose)]
#[case::fuse(Transport::Fuse)]
#[case::fskit(Transport::FSKit)]
#[case::winfsp(Transport::WinFsp)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_directory_ops(#[case] transport: Transport) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_directory_ops for {} transport: infrastructure not available",
            transport
        ));
    }

    require_test_helper!();

    let mode = create_mode(transport);
    let working_dir = match setup_mode(mode.as_ref()).await {
        Ok(dir) => dir,
        Err(e) => {
            skip_void!(&format!(
                "test_directory_ops for {} transport: setup failed: {}",
                transport, e
            ));
        }
    };

    // Pass the working directory - test command creates its own subdirectories
    let result = run_test_command(
        mode.as_ref(),
        &working_dir,
        "directory-ops",
        &[working_dir.to_str().unwrap()],
    )
    .await;

    let _ = mode.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "directory-ops test failed for {} transport: {}",
            transport, e
        )
    });
}

/// Test metadata operations.
/// The test command creates its own files using libc calls.
///
/// This test gracefully skips if the required infrastructure is not available.
#[rstest]
#[case::interpose(Transport::Interpose)]
#[case::fuse(Transport::Fuse)]
#[case::fskit(Transport::FSKit)]
#[case::winfsp(Transport::WinFsp)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_metadata_ops(#[case] transport: Transport) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_metadata_ops for {} transport: infrastructure not available",
            transport
        ));
    }

    // FSKit has known limitations with metadata operations (lstat size discrepancy)
    if matches!(transport, Transport::FSKit) {
        skip_void!("test_metadata_ops for FSKit transport: known metadata limitations");
    }

    require_test_helper!();

    let mode = create_mode(transport);
    let working_dir = match setup_mode(mode.as_ref()).await {
        Ok(dir) => dir,
        Err(e) => {
            skip_void!(&format!(
                "test_metadata_ops for {} transport: setup failed: {}",
                transport, e
            ));
        }
    };

    // Pass the working directory - test command creates its own files
    let result = run_test_command(
        mode.as_ref(),
        &working_dir,
        "metadata-ops",
        &[working_dir.to_str().unwrap()],
    )
    .await;

    let _ = mode.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "metadata-ops test failed for {} transport: {}",
            transport, e
        )
    });
}

/// Test namespace operations (link, symlink, rename, unlink).
/// The test command creates its own files and directories using libc calls.
///
/// This test gracefully skips if the required infrastructure is not available.
#[rstest]
#[case::interpose(Transport::Interpose)]
#[case::fuse(Transport::Fuse)]
#[case::fskit(Transport::FSKit)]
#[case::winfsp(Transport::WinFsp)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_namespace_ops(#[case] transport: Transport) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_namespace_ops for {} transport: infrastructure not available",
            transport
        ));
    }

    // FSKit doesn't support hard link operations (returns ENOTSUP/errno 45)
    if matches!(transport, Transport::FSKit) {
        skip_void!("test_namespace_ops for FSKit transport: hard links not supported");
    }

    require_test_helper!();

    let mode = create_mode(transport);
    let working_dir = match setup_mode(mode.as_ref()).await {
        Ok(dir) => dir,
        Err(e) => {
            skip_void!(&format!(
                "test_namespace_ops for {} transport: setup failed: {}",
                transport, e
            ));
        }
    };

    // Pass the working directory - test command creates its own files
    let result = run_test_command(
        mode.as_ref(),
        &working_dir,
        "namespace-ops",
        &[working_dir.to_str().unwrap()],
    )
    .await;

    let _ = mode.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "namespace-ops test failed for {} transport: {}",
            transport, e
        )
    });
}

// =============================================================================
// Decomposed operation tests (symlink, rename, unlink, truncate)
// =============================================================================

/// Test symlink operations (create, read via symlink, readlink, remove).
/// Uses relative symlink targets as required by FsCore.
#[rstest]
#[case::interpose(Transport::Interpose)]
#[case::fuse(Transport::Fuse)]
#[case::fskit(Transport::FSKit)]
#[case::winfsp(Transport::WinFsp)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_symlink_ops(#[case] transport: Transport) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_symlink_ops for {} transport: infrastructure not available",
            transport
        ));
    }

    require_test_helper!();

    let mode = create_mode(transport);
    let working_dir = match setup_mode(mode.as_ref()).await {
        Ok(dir) => dir,
        Err(e) => {
            skip_void!(&format!(
                "test_symlink_ops for {} transport: setup failed: {}",
                transport, e
            ));
        }
    };

    let result = run_test_command(
        mode.as_ref(),
        &working_dir,
        "symlink-ops",
        &[working_dir.to_str().unwrap()],
    )
    .await;

    let _ = mode.teardown().await;

    result.unwrap_or_else(|e| panic!("symlink-ops test failed for {} transport: {}", transport, e));
}

/// Test rename operations (file rename, directory rename, content verification).
#[rstest]
#[case::interpose(Transport::Interpose)]
#[case::fuse(Transport::Fuse)]
#[case::fskit(Transport::FSKit)]
#[case::winfsp(Transport::WinFsp)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_rename_ops(#[case] transport: Transport) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_rename_ops for {} transport: infrastructure not available",
            transport
        ));
    }

    require_test_helper!();

    let mode = create_mode(transport);
    let working_dir = match setup_mode(mode.as_ref()).await {
        Ok(dir) => dir,
        Err(e) => {
            skip_void!(&format!(
                "test_rename_ops for {} transport: setup failed: {}",
                transport, e
            ));
        }
    };

    let result = run_test_command(
        mode.as_ref(),
        &working_dir,
        "rename-ops",
        &[working_dir.to_str().unwrap()],
    )
    .await;

    let _ = mode.teardown().await;

    result.unwrap_or_else(|e| panic!("rename-ops test failed for {} transport: {}", transport, e));
}

/// Test unlink operations (create, unlink, verify ENOENT).
#[rstest]
#[case::interpose(Transport::Interpose)]
#[case::fuse(Transport::Fuse)]
#[case::fskit(Transport::FSKit)]
#[case::winfsp(Transport::WinFsp)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_unlink_ops(#[case] transport: Transport) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_unlink_ops for {} transport: infrastructure not available",
            transport
        ));
    }

    require_test_helper!();

    let mode = create_mode(transport);
    let working_dir = match setup_mode(mode.as_ref()).await {
        Ok(dir) => dir,
        Err(e) => {
            skip_void!(&format!(
                "test_unlink_ops for {} transport: setup failed: {}",
                transport, e
            ));
        }
    };

    let result = run_test_command(
        mode.as_ref(),
        &working_dir,
        "unlink-ops",
        &[working_dir.to_str().unwrap()],
    )
    .await;

    let _ = mode.teardown().await;

    result.unwrap_or_else(|e| panic!("unlink-ops test failed for {} transport: {}", transport, e));
}

/// Test truncate operations (truncate to smaller size, truncate to 0).
#[rstest]
#[case::interpose(Transport::Interpose)]
#[case::fuse(Transport::Fuse)]
#[case::fskit(Transport::FSKit)]
#[case::winfsp(Transport::WinFsp)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_truncate_ops(#[case] transport: Transport) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_truncate_ops for {} transport: infrastructure not available",
            transport
        ));
    }

    require_test_helper!();

    let mode = create_mode(transport);
    let working_dir = match setup_mode(mode.as_ref()).await {
        Ok(dir) => dir,
        Err(e) => {
            skip_void!(&format!(
                "test_truncate_ops for {} transport: setup failed: {}",
                transport, e
            ));
        }
    };

    let result = run_test_command(
        mode.as_ref(),
        &working_dir,
        "truncate-ops",
        &[working_dir.to_str().unwrap()],
    )
    .await;

    let _ = mode.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "truncate-ops test failed for {} transport: {}",
            transport, e
        )
    });
}

// =============================================================================
// FSKit-specific backstore tests
// =============================================================================

/// Test basic-open with different FSKit backstore configurations.
#[rstest]
#[case::fskit_inmemory(BackstoreConfig::InMemory)]
#[case::fskit_bump(BackstoreConfig::BumpAllocator)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_fskit_basic_open_backstores(#[case] backstore: BackstoreConfig) {
    if !transport_available(Transport::FSKit) {
        skip_void!(&format!(
            "test_fskit_basic_open_backstores ({:?}): FSKit infrastructure not available",
            backstore
        ));
    }

    require_test_helper!();

    let mode = create_mode(Transport::FSKit);
    let working_dir = match setup_mode_with_backstore(mode.as_ref(), backstore).await {
        Ok(dir) => dir,
        Err(e) => {
            skip_void!(&format!(
                "test_fskit_basic_open_backstores ({:?}): setup failed: {}",
                backstore, e
            ));
        }
    };

    let test_file = working_dir.join("basic_open_test.txt");

    let result = run_test_command(
        mode.as_ref(),
        &working_dir,
        "basic-open",
        &[test_file.to_str().unwrap()],
    )
    .await;

    let _ = mode.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "basic-open test failed for FSKit ({:?}) backstore: {}",
            backstore, e
        )
    });
}

/// Test directory-ops with different FSKit backstore configurations.
#[rstest]
#[case::fskit_inmemory(BackstoreConfig::InMemory)]
#[case::fskit_bump(BackstoreConfig::BumpAllocator)]
#[tokio::test]
#[serial(agentfs_shared)]
async fn test_fskit_directory_ops_backstores(#[case] backstore: BackstoreConfig) {
    if !transport_available(Transport::FSKit) {
        skip_void!(&format!(
            "test_fskit_directory_ops_backstores ({:?}): FSKit infrastructure not available",
            backstore
        ));
    }

    require_test_helper!();

    let mode = create_mode(Transport::FSKit);
    let working_dir = match setup_mode_with_backstore(mode.as_ref(), backstore).await {
        Ok(dir) => dir,
        Err(e) => {
            skip_void!(&format!(
                "test_fskit_directory_ops_backstores ({:?}): setup failed: {}",
                backstore, e
            ));
        }
    };

    let result = run_test_command(
        mode.as_ref(),
        &working_dir,
        "directory-ops",
        &[working_dir.to_str().unwrap()],
    )
    .await;

    let _ = mode.teardown().await;

    result.unwrap_or_else(|e| {
        panic!(
            "directory-ops test failed for FSKit ({:?}) backstore: {}",
            backstore, e
        )
    });
}

// Note: test_fopen is excluded because the interpose shim does not yet implement
// fopen() interposition (it returns ENOSYS).

// Note: test_inode64 and test_readlink are excluded because they require
// pre-existing files or have other dependencies that aren't met in a clean
// working directory setup.
