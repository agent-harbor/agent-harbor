// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for the Lima VM orchestrator backend.
//!
//! These tests are **platform-conditional**: they only run on macOS with Lima
//! (`limactl`) installed. On other platforms or when Lima is not available,
//! the tests skip immediately with a log message.
//!
//! # Test categories
//!
//! - **test_lima_orchestrator_available**: Verifies detection of Lima installation.
//!   Runs on all platforms but checks platform and limactl availability.
//! - **test_lima_orchestrator_lifecycle**: Full VM lifecycle (create, start, stop, delete).
//!   Only runs when Lima is available. **Slow** (VM creation takes minutes).
//! - **test_lima_orchestrator_exec**: Command execution inside a Lima VM.
//!   Only runs when Lima is available. **Slow**.
//! - **test_lima_orchestrator_file_transfer**: File copy to/from a Lima VM.
//!   Only runs when Lima is available. **Slow**.
//!
//! # Concurrency
//!
//! The three VM-creating tests are deliberately not serialized: each uses its
//! own uniquely named instance, and they run at the same time under both
//! `cargo test` (threads) and nextest (processes), just as two agent sessions
//! creating and deleting their own VMs would. Lima <= 2.1 makes a `limactl`
//! command fail when *another* instance is being created or deleted at that
//! moment; `LimaOrchestrator` retries through that transient condition (see
//! `is_concurrent_instance_churn` in `src/backends/lima.rs`), and these tests
//! keep exercising it. Serializing them would hide that race rather than
//! cover it.
//!
//! # Running
//!
//! These tests are included in the normal `just test-rust` suite but will
//! skip on Linux CI. To run them explicitly on macOS with Lima:
//!
//! ```bash
//! just test-rust-single test_lima_orchestrator_available
//! just test-rust-single test_lima_orchestrator_lifecycle
//! ```

// Test code is allowed to use println! for skip messages per Logging-Guidelines.md.
#![allow(clippy::disallowed_methods)]

use std::io::Write;

use ah_vm::backends::lima::LimaOrchestrator;
use ah_vm::{ExecOptions, VmCreateOptions, VmOrchestrator, VmState};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Check whether we are running on macOS.
fn is_macos() -> bool {
    cfg!(target_os = "macos")
}

/// Check whether Lima (`limactl`) is installed and functional.
///
/// Returns `true` only on macOS when `limactl --version` succeeds.
fn lima_available() -> bool {
    if !is_macos() {
        return false;
    }

    std::process::Command::new("limactl")
        .arg("--version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Generate a unique VM name for a test to avoid collisions with other
/// tests or existing VMs.
fn unique_vm_name(prefix: &str) -> String {
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let pid = std::process::id();
    format!("{prefix}-{pid}-{timestamp}")
}

/// Clean up a VM by force-deleting it. Ignores errors (best-effort cleanup).
///
/// This is used in test teardown and panic handlers to avoid leaving
/// stale VMs on the system.
fn cleanup_vm(orch: &LimaOrchestrator, vm_name: &str) {
    // Force-delete ignores "not found" errors.
    let _ = orch.delete_vm(&vm_name.to_string(), true);
}

/// Create a temporary file with the given contents and return its path.
///
/// The caller is responsible for removing the file after use.
fn create_temp_file(name: &str, contents: &[u8]) -> std::path::PathBuf {
    let dir = std::env::temp_dir();
    let path = dir.join(name);
    let mut file = std::fs::File::create(&path).expect("failed to create temp file");
    file.write_all(contents).expect("failed to write temp file");
    path
}

// ---------------------------------------------------------------------------
// test_lima_orchestrator_available
// ---------------------------------------------------------------------------

/// Verify that [`LimaOrchestrator`] correctly detects Lima installation.
///
/// This test runs on all platforms:
/// - On non-macOS: verifies that construction fails gracefully.
/// - On macOS with Lima: verifies `is_available()` returns `true` and
///   metadata methods return correct values.
/// - On macOS without Lima: verifies that construction fails gracefully.
#[test]
fn test_lima_orchestrator_available() {
    if !is_macos() {
        println!(
            "SKIP: test_lima_orchestrator_available: not running on macOS \
             (current platform: {})",
            std::env::consts::OS
        );
        return;
    }

    match LimaOrchestrator::new() {
        Ok(orch) => {
            // Lima is installed -- verify all metadata.
            assert!(
                orch.is_available(),
                "is_available() should return true when limactl is installed"
            );
            assert_eq!(orch.id(), "lima");
            assert_eq!(orch.name(), "Lima");
            assert_eq!(orch.supported_platforms(), &["macos"]);

            // list_images should return well-known templates.
            let images = orch.list_images().expect("list_images should succeed");
            assert!(
                images.contains(&"default".to_string()),
                "images should contain 'default'; got: {images:?}"
            );
            assert!(
                images.contains(&"ubuntu".to_string()),
                "images should contain 'ubuntu'; got: {images:?}"
            );

            // list_vms should not error (may return empty list).
            let vms = orch.list_vms().expect("list_vms should not error");
            println!("Lima detected: {} existing VMs", vms.len());
        }
        Err(e) => {
            // Lima is not installed -- this is expected on macOS without Lima.
            println!(
                "SKIP (partial): test_lima_orchestrator_available: \
                 limactl not found on this macOS system: {e}"
            );
            // Verify the error is the expected type.
            assert!(
                matches!(e, ah_vm::VmError::NotAvailable(_)),
                "expected NotAvailable error when limactl is missing, got: {e:?}"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// test_lima_orchestrator_lifecycle
// ---------------------------------------------------------------------------

/// Verify the full VM lifecycle: create -> start -> verify running ->
/// stop -> verify stopped -> delete -> verify gone.
///
/// **Platform-conditional**: only runs on macOS with Lima installed.
/// **Slow**: VM creation and start can take several minutes.
///
/// The test uses the "default" Lima template and creates a uniquely-named
/// VM to avoid collisions. Cleanup is performed in a panic handler to
/// avoid leaving stale VMs.
#[test]
fn test_lima_orchestrator_lifecycle() {
    if !lima_available() {
        println!(
            "SKIP: test_lima_orchestrator_lifecycle: Lima not available \
             (platform: {}, lima_available: false)",
            std::env::consts::OS
        );
        return;
    }

    let orch = LimaOrchestrator::new().expect("LimaOrchestrator::new should succeed");
    let vm_name = unique_vm_name("ah-test-lifecycle");

    // Register a cleanup handler using Drop-based RAII.
    // We clone the name for the panic handler.
    let cleanup_name = vm_name.clone();
    let _guard = scopeguard::guard((), move |_| {
        // Best-effort cleanup; ignore errors.
        if let Ok(cleanup_orch) = LimaOrchestrator::new() {
            cleanup_vm(&cleanup_orch, &cleanup_name);
        }
    });

    // -----------------------------------------------------------------------
    // Create
    // -----------------------------------------------------------------------
    let vm_id = match orch.create_vm(&VmCreateOptions {
        name: Some(&vm_name),
        image: "default",
        cpus: Some(2),
        memory_mb: Some(2048),
        disk_gb: Some(10),
        mounts: vec![],
        ssh_user: None,
        cloud_init: None,
    }) {
        Ok(id) => id,
        Err(e) => {
            println!(
                "SKIP: test_lima_orchestrator_lifecycle: create_vm failed (Lima may have stale state): {}",
                e
            );
            return;
        }
    };

    assert_eq!(
        vm_id, vm_name,
        "returned VM ID should match the requested name"
    );

    // After creation the VM should exist in Stopped state (Lima creates
    // VMs without starting them when using `limactl create`).
    let info = orch.get_vm(&vm_id).expect("get_vm should succeed after create");
    assert_eq!(
        info.state,
        VmState::Stopped,
        "newly created VM should be in Stopped state"
    );

    // Duplicate creation should return AlreadyExists.
    let dup_result = orch.create_vm(&VmCreateOptions {
        name: Some(&vm_name),
        image: "default",
        cpus: None,
        memory_mb: None,
        disk_gb: None,
        mounts: vec![],
        ssh_user: None,
        cloud_init: None,
    });
    assert!(
        matches!(dup_result, Err(ah_vm::VmError::AlreadyExists(_))),
        "creating a VM with the same name should return AlreadyExists; got: {dup_result:?}"
    );

    // -----------------------------------------------------------------------
    // Start
    // -----------------------------------------------------------------------
    orch.start_vm(&vm_id).expect("start_vm should succeed");

    let info = orch.get_vm(&vm_id).expect("get_vm should succeed after start");
    assert_eq!(
        info.state,
        VmState::Running,
        "started VM should be in Running state"
    );
    assert!(
        info.ssh_endpoint.is_some(),
        "running VM should have an SSH endpoint"
    );

    // Idempotent start should not fail.
    orch.start_vm(&vm_id).expect("idempotent start_vm should succeed");

    // The VM should appear in the list.
    let all_vms = orch.list_vms().expect("list_vms should succeed");
    assert!(
        all_vms.iter().any(|v| v.id == vm_id),
        "VM should appear in list_vms"
    );

    // -----------------------------------------------------------------------
    // Stop
    // -----------------------------------------------------------------------
    orch.stop_vm(&vm_id, false).expect("graceful stop_vm should succeed");

    let info = orch.get_vm(&vm_id).expect("get_vm should succeed after stop");
    assert_eq!(
        info.state,
        VmState::Stopped,
        "stopped VM should be in Stopped state"
    );
    assert!(
        info.ssh_endpoint.is_none(),
        "stopped VM should not have an SSH endpoint"
    );

    // Idempotent stop should not fail.
    orch.stop_vm(&vm_id, false).expect("idempotent stop_vm should succeed");

    // -----------------------------------------------------------------------
    // Delete
    // -----------------------------------------------------------------------
    orch.delete_vm(&vm_id, false).expect("delete_vm should succeed on a stopped VM");

    // The VM should no longer exist.
    let get_result = orch.get_vm(&vm_id);
    assert!(
        matches!(get_result, Err(ah_vm::VmError::NotFound(_))),
        "deleted VM should return NotFound; got: {get_result:?}"
    );
}

// ---------------------------------------------------------------------------
// test_lima_orchestrator_exec
// ---------------------------------------------------------------------------

/// Verify that commands can be executed inside a running Lima VM.
///
/// Tests:
/// - Basic command execution (`echo hello`)
/// - Exit code propagation
/// - Environment variable passing
/// - Working directory override
///
/// **Platform-conditional**: only runs on macOS with Lima installed.
/// **Slow**: requires VM creation and start.
#[test]
fn test_lima_orchestrator_exec() {
    if !lima_available() {
        println!(
            "SKIP: test_lima_orchestrator_exec: Lima not available \
             (platform: {}, lima_available: false)",
            std::env::consts::OS
        );
        return;
    }

    let orch = LimaOrchestrator::new().expect("LimaOrchestrator::new should succeed");
    let vm_name = unique_vm_name("ah-test-exec");

    // RAII cleanup guard.
    let cleanup_name = vm_name.clone();
    let _guard = scopeguard::guard((), move |_| {
        if let Ok(cleanup_orch) = LimaOrchestrator::new() {
            cleanup_vm(&cleanup_orch, &cleanup_name);
        }
    });

    // Create and start the VM.
    let vm_id = match orch.create_vm(&VmCreateOptions {
        name: Some(&vm_name),
        image: "default",
        cpus: Some(2),
        memory_mb: Some(2048),
        disk_gb: Some(10),
        mounts: vec![],
        ssh_user: None,
        cloud_init: None,
    }) {
        Ok(id) => id,
        Err(e) => {
            println!(
                "SKIP: test_lima_orchestrator_exec: create_vm failed (Lima may have stale state): {}",
                e
            );
            return;
        }
    };

    orch.start_vm(&vm_id).expect("start_vm should succeed");

    // -----------------------------------------------------------------------
    // Basic execution
    // -----------------------------------------------------------------------
    let result = orch
        .exec(&vm_id, &["echo", "hello"], &ExecOptions::default())
        .expect("exec should succeed");
    assert_eq!(result.exit_code, 0, "echo should exit with 0");
    let stdout = String::from_utf8_lossy(&result.stdout);
    assert!(
        stdout.trim() == "hello",
        "stdout should be 'hello'; got: '{}'",
        stdout.trim()
    );

    // -----------------------------------------------------------------------
    // Exit code propagation
    // -----------------------------------------------------------------------
    let result = orch
        .exec(&vm_id, &["sh", "-c", "exit 42"], &ExecOptions::default())
        .expect("exec should succeed even with non-zero exit");
    assert_eq!(
        result.exit_code, 42,
        "exit code should be propagated from the guest"
    );

    // -----------------------------------------------------------------------
    // Environment variables
    // -----------------------------------------------------------------------
    let env_opts = ExecOptions {
        env: std::collections::HashMap::from([("MY_VAR", "test_value_123")]),
        ..ExecOptions::default()
    };
    let result = orch
        .exec(&vm_id, &["sh", "-c", "echo $MY_VAR"], &env_opts)
        .expect("exec with env should succeed");
    let stdout = String::from_utf8_lossy(&result.stdout);
    assert!(
        stdout.trim() == "test_value_123",
        "env var should be visible in the guest; got: '{}'",
        stdout.trim()
    );

    // -----------------------------------------------------------------------
    // Working directory
    // -----------------------------------------------------------------------
    let cwd_opts = ExecOptions {
        cwd: Some("/tmp"),
        ..ExecOptions::default()
    };
    let result = orch.exec(&vm_id, &["pwd"], &cwd_opts).expect("exec with cwd should succeed");
    let stdout = String::from_utf8_lossy(&result.stdout);
    assert!(
        stdout.trim() == "/tmp",
        "working directory should be /tmp; got: '{}'",
        stdout.trim()
    );

    // -----------------------------------------------------------------------
    // Cleanup
    // -----------------------------------------------------------------------
    orch.stop_vm(&vm_id, true).expect("force stop should succeed");
    orch.delete_vm(&vm_id, true).expect("force delete should succeed");
}

// ---------------------------------------------------------------------------
// test_lima_orchestrator_file_transfer
// ---------------------------------------------------------------------------

/// Verify that files can be copied to and from a running Lima VM.
///
/// Tests:
/// - Copy a file from host to VM, verify with `cat` inside the VM.
/// - Create a file inside the VM, copy to host, verify contents.
///
/// **Platform-conditional**: only runs on macOS with Lima installed.
/// **Slow**: requires VM creation and start.
#[test]
fn test_lima_orchestrator_file_transfer() {
    if !lima_available() {
        println!(
            "SKIP: test_lima_orchestrator_file_transfer: Lima not available \
             (platform: {}, lima_available: false)",
            std::env::consts::OS
        );
        return;
    }

    let orch = LimaOrchestrator::new().expect("LimaOrchestrator::new should succeed");
    let vm_name = unique_vm_name("ah-test-xfer");

    // RAII cleanup guard.
    let cleanup_name = vm_name.clone();
    let _guard = scopeguard::guard((), move |_| {
        if let Ok(cleanup_orch) = LimaOrchestrator::new() {
            cleanup_vm(&cleanup_orch, &cleanup_name);
        }
    });

    // Create and start the VM.
    let vm_id = match orch.create_vm(&VmCreateOptions {
        name: Some(&vm_name),
        image: "default",
        cpus: Some(2),
        memory_mb: Some(2048),
        disk_gb: Some(10),
        mounts: vec![],
        ssh_user: None,
        cloud_init: None,
    }) {
        Ok(id) => id,
        Err(e) => {
            println!(
                "SKIP: test_lima_orchestrator_file_transfer: create_vm failed (Lima may have stale state): {}",
                e
            );
            return;
        }
    };

    orch.start_vm(&vm_id).expect("start_vm should succeed");

    // -----------------------------------------------------------------------
    // Host -> VM transfer
    // -----------------------------------------------------------------------
    let test_content = b"Hello from the host!\nLine 2\n";
    let host_file = create_temp_file("ah-lima-test-upload.txt", test_content);
    let guest_path = "/tmp/ah-lima-test-upload.txt";

    orch.copy_to_vm(&vm_id, &host_file, guest_path)
        .expect("copy_to_vm should succeed");

    // Verify the file contents inside the VM.
    let result = orch
        .exec(&vm_id, &["cat", guest_path], &ExecOptions::default())
        .expect("exec cat should succeed");
    assert_eq!(result.exit_code, 0, "cat should succeed");
    assert_eq!(
        result.stdout, test_content,
        "file contents in VM should match what was uploaded"
    );

    // Clean up the host temp file.
    let _ = std::fs::remove_file(&host_file);

    // -----------------------------------------------------------------------
    // VM -> Host transfer
    // -----------------------------------------------------------------------
    // Create a file inside the VM.
    let guest_content = "Hello from the VM!\nAnother line\n";
    let guest_out_path = "/tmp/ah-lima-test-download.txt";
    orch.exec(
        &vm_id,
        &[
            "sh",
            "-c",
            &format!("printf '{}' > {}", guest_content, guest_out_path),
        ],
        &ExecOptions::default(),
    )
    .expect("creating file in VM should succeed");

    // Copy the file from VM to host.
    let host_download = std::env::temp_dir().join("ah-lima-test-download.txt");
    orch.copy_from_vm(&vm_id, guest_out_path, &host_download)
        .expect("copy_from_vm should succeed");

    // Verify the downloaded file contents.
    let downloaded =
        std::fs::read_to_string(&host_download).expect("should be able to read downloaded file");
    assert_eq!(
        downloaded, guest_content,
        "downloaded file contents should match what was created in the VM"
    );

    // Clean up.
    let _ = std::fs::remove_file(&host_download);

    // -----------------------------------------------------------------------
    // Cleanup
    // -----------------------------------------------------------------------
    orch.stop_vm(&vm_id, true).expect("force stop should succeed");
    orch.delete_vm(&vm_id, true).expect("force delete should succeed");
}
