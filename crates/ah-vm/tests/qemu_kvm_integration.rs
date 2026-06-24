// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for the QEMU/KVM VM orchestrator backend.
//!
//! These tests are **platform-conditional**: they only run on Linux with QEMU
//! and KVM available. On other platforms or when QEMU/KVM is not installed,
//! the tests skip immediately with a log message.
//!
//! # Test categories
//!
//! - **test_qemu_orchestrator_lifecycle**: Full VM lifecycle (create, start,
//!   get, stop, delete). Only runs when QEMU/KVM and a test image are
//!   available. **Slow** (VM creation/boot takes 30-120 seconds).
//! - **test_qemu_orchestrator_exec**: Command execution inside a QEMU VM.
//!   Only runs when QEMU/KVM and a test image are available. **Slow**.
//!
//! # Prerequisites
//!
//! These integration tests require:
//! 1. Linux host with KVM (`/dev/kvm` accessible)
//! 2. `qemu-system-x86_64` (or the appropriate arch variant) in `$PATH`
//! 3. `qemu-img` in `$PATH`
//! 4. `ssh-keygen` in `$PATH`
//! 5. A cloud-init-enabled QCOW2 image (set via `AH_TEST_QEMU_IMAGE` env var)
//! 6. A tool for generating cloud-init ISOs: `cloud-localds`, `genisoimage`,
//!    or `mkisofs`
//!
//! If the `AH_TEST_QEMU_IMAGE` environment variable is not set, lifecycle
//! and exec tests will be skipped (they cannot run without a base image).
//!
//! # Running
//!
//! ```bash
//! # Set the path to a cloud-init-enabled QCOW2 image
//! export AH_TEST_QEMU_IMAGE=/path/to/ubuntu-cloud.qcow2
//!
//! # Run specific tests
//! just test-rust-single test_qemu_orchestrator_lifecycle
//! just test-rust-single test_qemu_orchestrator_exec
//! ```
//!
//! # Image preparation
//!
//! You can obtain a suitable test image from Ubuntu cloud images:
//!
//! ```bash
//! wget https://cloud-images.ubuntu.com/jammy/current/jammy-server-cloudimg-amd64.img
//! export AH_TEST_QEMU_IMAGE=$PWD/jammy-server-cloudimg-amd64.img
//! ```

// Test code is allowed to use println! for skip messages per Logging-Guidelines.md.
#![allow(clippy::disallowed_methods)]

use std::path::Path;

use ah_vm::backends::qemu_kvm::QemuKvmOrchestrator;
use ah_vm::{ExecOptions, VmCreateOptions, VmOrchestrator, VmState};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Check whether we are running on Linux.
fn is_linux() -> bool {
    cfg!(target_os = "linux")
}

/// Check whether QEMU/KVM is available for integration testing.
///
/// Returns `true` only on Linux when `qemu-system-*`, `qemu-img`, and
/// `/dev/kvm` are all available.
fn qemu_kvm_available() -> bool {
    if !is_linux() {
        return false;
    }

    // Check for /dev/kvm.
    if !Path::new("/dev/kvm").exists() {
        return false;
    }

    // Try to construct the orchestrator (checks for QEMU binaries).
    let temp_dir = std::env::temp_dir().join(format!("ah-vm-test-check-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&temp_dir);
    let result = QemuKvmOrchestrator::with_base_dir(temp_dir.clone());
    let _ = std::fs::remove_dir_all(&temp_dir);
    result.is_ok()
}

/// Return the path to the test QCOW2 image, if set.
///
/// The image path is specified via the `AH_TEST_QEMU_IMAGE` environment
/// variable. Returns `None` if the variable is not set or the file does
/// not exist.
fn test_image_path() -> Option<String> {
    std::env::var("AH_TEST_QEMU_IMAGE").ok().filter(|p| Path::new(p).exists())
}

/// Create a temporary base directory for test VMs and return the
/// orchestrator and base dir path.
///
/// The caller is responsible for cleaning up the directory after the test.
fn create_test_orchestrator() -> (QemuKvmOrchestrator, std::path::PathBuf) {
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let pid = std::process::id();

    let base_dir = std::env::temp_dir().join(format!("ah-vm-test-{pid}-{timestamp}"));
    std::fs::create_dir_all(&base_dir).expect("failed to create test base dir");

    let orch = QemuKvmOrchestrator::with_base_dir(base_dir.clone())
        .expect("QemuKvmOrchestrator should be constructable");

    (orch, base_dir)
}

// ---------------------------------------------------------------------------
// test_qemu_orchestrator_available
// ---------------------------------------------------------------------------

/// Verify that [`QemuKvmOrchestrator`] correctly detects QEMU/KVM availability.
///
/// On Linux this checks for `qemu-system-*` binaries and `/dev/kvm`.
/// On non-Linux platforms, availability should always be `false`.
///
/// This test always runs (never skips) — it validates the detection logic
/// itself rather than requiring the infrastructure to be present.
///
/// Spec requirement: M37 / test_qemu_orchestrator_available
#[test]
fn test_qemu_orchestrator_available() {
    if !is_linux() {
        // On non-Linux, the QEMU/KVM backend should report unavailable.
        // We cannot construct the orchestrator on non-Linux, so just verify
        // the helper agrees.
        assert!(
            !qemu_kvm_available(),
            "QEMU/KVM should not be available on non-Linux platforms"
        );
        println!(
            "PASS: test_qemu_orchestrator_available: correctly reports unavailable \
             on {} (non-Linux)",
            std::env::consts::OS
        );
        return;
    }

    // On Linux, construct the orchestrator and verify is_available() is
    // consistent with our helper's checks (/dev/kvm, qemu-system-*).
    let has_kvm = Path::new("/dev/kvm").exists();
    let helper_result = qemu_kvm_available();

    if helper_result {
        // The orchestrator should be constructable and report available.
        let temp_dir =
            std::env::temp_dir().join(format!("ah-vm-avail-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&temp_dir);
        let orch = QemuKvmOrchestrator::with_base_dir(temp_dir.clone())
            .expect("QemuKvmOrchestrator should be constructable when helper says available");
        let _ = std::fs::remove_dir_all(&temp_dir);

        assert!(
            orch.is_available(),
            "is_available() should return true when QEMU/KVM is present"
        );
        assert_eq!(orch.id(), "qemu", "orchestrator ID should be 'qemu'");
        assert!(
            orch.supported_platforms().contains(&"linux"),
            "QEMU/KVM should list 'linux' as a supported platform"
        );

        println!(
            "PASS: test_qemu_orchestrator_available: QEMU/KVM detected \
             (kvm={has_kvm}, is_available=true)"
        );
    } else {
        // Helper says unavailable — either /dev/kvm missing or QEMU binaries
        // not installed. This is not a test failure, just an environment
        // without QEMU/KVM.
        println!(
            "PASS: test_qemu_orchestrator_available: correctly reports unavailable \
             (kvm={has_kvm}, qemu_binaries={})",
            if has_kvm { "missing" } else { "n/a (no KVM)" }
        );
    }
}

// ---------------------------------------------------------------------------
// test_qemu_orchestrator_lifecycle
// ---------------------------------------------------------------------------

/// Verify the full VM lifecycle: create -> start -> verify running ->
/// stop -> verify stopped -> delete -> verify gone.
///
/// **Platform-conditional**: only runs on Linux with QEMU/KVM and a test image.
/// **Slow**: VM creation, boot, and cloud-init can take 30-120 seconds.
///
/// The test creates a uniquely-named VM and uses scopeguard for cleanup.
///
/// Spec requirement: M37 / test_qemu_orchestrator_lifecycle
#[test]
fn test_qemu_orchestrator_lifecycle() {
    if !qemu_kvm_available() {
        println!(
            "SKIP: test_qemu_orchestrator_lifecycle: QEMU/KVM not available \
             (platform: {}, kvm: {})",
            std::env::consts::OS,
            Path::new("/dev/kvm").exists()
        );
        return;
    }

    let image = match test_image_path() {
        Some(p) => p,
        None => {
            println!(
                "SKIP: test_qemu_orchestrator_lifecycle: AH_TEST_QEMU_IMAGE \
                 not set or image not found. Set this env var to a cloud-init-enabled \
                 QCOW2 image path to run this test."
            );
            return;
        }
    };

    let (orch, base_dir) = create_test_orchestrator();

    // RAII cleanup guard for both the VM and the base directory.
    let cleanup_base = base_dir.clone();
    let _guard = scopeguard::guard((), move |_| {
        // Best-effort cleanup of the entire test directory.
        let _ = std::fs::remove_dir_all(&cleanup_base);
    });

    // -----------------------------------------------------------------------
    // Create
    // -----------------------------------------------------------------------
    let vm_id = orch
        .create_vm(&VmCreateOptions {
            name: Some("lifecycle-test"),
            image: &image,
            cpus: Some(2),
            memory_mb: Some(2048),
            disk_gb: Some(10),
            mounts: vec![],
            ssh_user: None,
            cloud_init: None,
        })
        .expect("create_vm should succeed");

    assert!(!vm_id.is_empty(), "VM ID should be non-empty");

    // After creation the VM should exist in Stopped state.
    let info = orch.get_vm(&vm_id).expect("get_vm should succeed after create");
    assert_eq!(
        info.state,
        VmState::Stopped,
        "newly created VM should be in Stopped state"
    );
    assert_eq!(info.os.as_deref(), Some("linux"));

    // Duplicate creation with the same name should fail.
    let dup_result = orch.create_vm(&VmCreateOptions {
        name: Some("lifecycle-test"),
        image: &image,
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
    // SSH endpoint
    // -----------------------------------------------------------------------
    let endpoint = orch.ssh_endpoint(&vm_id).expect("ssh_endpoint should succeed");
    assert_eq!(endpoint.host, "127.0.0.1");
    assert!(endpoint.port > 0);
    assert!(!endpoint.user.is_empty());
    assert!(
        endpoint.identity_file.is_some(),
        "SSH endpoint should include the identity file"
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

    // SSH endpoint should fail on a stopped VM.
    assert!(
        orch.ssh_endpoint(&vm_id).is_err(),
        "ssh_endpoint on stopped VM should fail"
    );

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

    // Operations on the deleted VM should fail.
    assert!(
        orch.start_vm(&vm_id).is_err(),
        "starting a deleted VM should fail"
    );
}

// ---------------------------------------------------------------------------
// test_qemu_orchestrator_exec
// ---------------------------------------------------------------------------

/// Verify that commands can be executed inside a running QEMU/KVM VM.
///
/// Tests:
/// - Basic command execution (`echo hello`)
/// - Exit code propagation
/// - Working directory override
/// - Environment variable passing
///
/// **Platform-conditional**: only runs on Linux with QEMU/KVM and a test image.
/// **Slow**: requires VM creation and boot.
///
/// Spec requirement: M37 / test_qemu_orchestrator_exec
#[test]
fn test_qemu_orchestrator_exec() {
    if !qemu_kvm_available() {
        println!(
            "SKIP: test_qemu_orchestrator_exec: QEMU/KVM not available \
             (platform: {}, kvm: {})",
            std::env::consts::OS,
            Path::new("/dev/kvm").exists()
        );
        return;
    }

    let image = match test_image_path() {
        Some(p) => p,
        None => {
            println!(
                "SKIP: test_qemu_orchestrator_exec: AH_TEST_QEMU_IMAGE \
                 not set or image not found. Set this env var to a cloud-init-enabled \
                 QCOW2 image path to run this test."
            );
            return;
        }
    };

    let (orch, base_dir) = create_test_orchestrator();

    // RAII cleanup guard.
    let cleanup_base = base_dir.clone();
    let _guard = scopeguard::guard((), move |_| {
        let _ = std::fs::remove_dir_all(&cleanup_base);
    });

    // Create and start the VM.
    let vm_id = orch
        .create_vm(&VmCreateOptions {
            name: Some("exec-test"),
            image: &image,
            cpus: Some(2),
            memory_mb: Some(2048),
            disk_gb: Some(10),
            mounts: vec![],
            ssh_user: None,
            cloud_init: None,
        })
        .expect("create_vm should succeed");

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
    // Environment variables
    // -----------------------------------------------------------------------
    let env_opts = ExecOptions {
        env: std::collections::HashMap::from([("MY_TEST_VAR", "test_value_42")]),
        ..ExecOptions::default()
    };
    let result = orch
        .exec(&vm_id, &["sh", "-c", "echo $MY_TEST_VAR"], &env_opts)
        .expect("exec with env should succeed");
    let stdout = String::from_utf8_lossy(&result.stdout);
    assert!(
        stdout.trim() == "test_value_42",
        "env var should be visible in the guest; got: '{}'",
        stdout.trim()
    );

    // -----------------------------------------------------------------------
    // Exec on stopped VM should fail
    // -----------------------------------------------------------------------
    orch.stop_vm(&vm_id, true).expect("force stop should succeed");

    let err = orch.exec(&vm_id, &["echo", "fail"], &ExecOptions::default());
    assert!(err.is_err(), "exec on stopped VM should fail");

    // -----------------------------------------------------------------------
    // Cleanup
    // -----------------------------------------------------------------------
    orch.delete_vm(&vm_id, true).expect("force delete should succeed");
}
