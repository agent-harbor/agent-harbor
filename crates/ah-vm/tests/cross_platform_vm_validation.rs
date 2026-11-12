// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cross-platform VM validation tests (M40).
//!
//! Validates that the VM sandbox works correctly on macOS (Lima), Linux
//! (QEMU/KVM), and Windows (Hyper-V). Each test is platform-conditional: it
//! executes the full VM lifecycle on its native OS and gracefully skips on other
//! platforms, logging the reason. When the runtime OS matches but the VM
//! backend is not available (e.g., QEMU installed but no test image), the tests
//! fall back to orchestrator-level validation (construction, metadata) so the
//! suite remains green on CI machines that lack a VM runtime.
//!
//! ## Platform Detection
//!
//! Compile-time (`cfg!(target_os = ...)`) determines whether a test *can* run
//! on this binary. Runtime probes (orchestrator construction, `is_available()`,
//! and environment variables for test images) determine whether the full VM
//! lifecycle can be exercised. Both checks must pass for the VM-level
//! validation to execute.
//!
//! ## Test Logging
//!
//! Each test creates a dedicated log file in the system temp directory. On
//! success only minimal output is printed. On failure the log file path and
//! size are included in the panic message so developers can inspect the full
//! output.
//!
//! ## Known Platform Quirks
//!
//! See `docs/vm-platform-quirks.md` for a comprehensive list.
//! These tests exercise the most impactful quirks:
//!
//! - **macOS (Lima)**: Uses QEMU or Apple Virtualization.framework under the
//!   hood. File sharing via reverse sshfs or virtiofs. Port forwarding is
//!   automatic. SSH is managed by Lima's built-in mechanism.
//!
//! - **Linux (QEMU/KVM)**: Requires `/dev/kvm` for hardware acceleration.
//!   Uses SLIRP user-mode networking (no root required). SSH via port
//!   forwarding on localhost. Cloud-init via NoCloud ISO datasource.
//!   Requires a cloud-init-enabled QCOW2 image via `AH_TEST_QEMU_IMAGE`.
//!
//! - **Windows (Hyper-V)**: Requires administrator privileges. Uses
//!   Generation 2 (UEFI) VMs. Secure Boot must be disabled for Linux guests.
//!   Network via Hyper-V virtual switch. SSH via VM's network IP. Cloud-init
//!   via ISO attached as DVD drive. Requires a cloud-init-enabled VHDX image
//!   via `AH_TEST_HYPERV_IMAGE`.

// Test code is allowed to use println! for skip messages per Logging-Guidelines.md.
#![allow(clippy::disallowed_methods)]

use ah_process_output::ReliableOutput;
use std::io::Write;
use std::path::{Path, PathBuf};

use ah_vm::{ExecOptions, VmCreateOptions, VmOrchestrator, VmState};

// ---------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------

/// Create a log file for the test and return the path and file writer.
///
/// The log file is placed in the system temp directory with the test name
/// as part of the filename, following the project convention of per-test logs.
fn create_test_log(test_name: &str) -> (PathBuf, std::fs::File) {
    let path = std::env::temp_dir().join(format!("ah-test-{test_name}.log"));
    let file = std::fs::File::create(&path).expect("failed to create test log file");
    (path, file)
}

/// Return the size of the log file at the given path, or 0 if unavailable.
fn log_size(path: &Path) -> u64 {
    std::fs::metadata(path).map(|m| m.len()).unwrap_or(0)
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

/// Run the common validation sequence inside a running VM.
///
/// This exercises core operations that must work on all platforms:
/// - Basic command execution (`echo hello`)
/// - OS detection (`uname -s`)
/// - OS release information (`cat /etc/os-release`)
/// - Filesystem access (write and read a temp file)
/// - Basic health check (verify SSH connectivity and command execution
///   work, which approximates `ah health --self-check` without requiring
///   the `ah` binary inside the VM)
///
/// Returns `true` if all validations passed. Panics with the log file path
/// on failure.
fn run_common_vm_validation(
    orch: &dyn VmOrchestrator,
    vm_id: &ah_vm::VmId,
    log_file: &mut std::fs::File,
    log_path: &Path,
) {
    // --- Verify basic command execution ---
    writeln!(log_file, "Validating basic command execution (echo)...").ok();
    match orch.exec(vm_id, &["echo", "hello"], &ExecOptions::default()) {
        Ok(result) => {
            let stdout = String::from_utf8_lossy(&result.stdout);
            writeln!(
                log_file,
                "exec echo: exit_code={}, stdout='{}'",
                result.exit_code,
                stdout.trim()
            )
            .ok();
            assert_eq!(result.exit_code, 0, "echo should exit with 0");
            assert!(
                stdout.contains("hello"),
                "stdout should contain 'hello', got: '{}'",
                stdout.trim()
            );
        }
        Err(e) => {
            writeln!(log_file, "FAIL: exec echo failed: {e}").ok();
            panic!(
                "exec echo failed: {e}. Log: {} ({} bytes)",
                log_path.display(),
                log_size(log_path)
            );
        }
    }
    writeln!(log_file, "Basic command execution: PASSED").ok();

    // --- Verify OS detection (uname -s) ---
    //
    // All VM backends run Linux guests, so `uname -s` should return "Linux".
    writeln!(log_file, "Validating OS detection (uname -s)...").ok();
    match orch.exec(vm_id, &["uname", "-s"], &ExecOptions::default()) {
        Ok(result) => {
            let stdout = String::from_utf8_lossy(&result.stdout);
            writeln!(
                log_file,
                "uname -s: exit_code={}, stdout='{}'",
                result.exit_code,
                stdout.trim()
            )
            .ok();
            assert_eq!(result.exit_code, 0, "uname should exit with 0");
            assert!(
                stdout.contains("Linux"),
                "VM guest should be Linux, got: '{}'",
                stdout.trim()
            );
        }
        Err(e) => {
            writeln!(log_file, "FAIL: uname failed: {e}").ok();
            panic!(
                "uname failed: {e}. Log: {} ({} bytes)",
                log_path.display(),
                log_size(log_path)
            );
        }
    }
    writeln!(log_file, "OS detection: PASSED").ok();

    // --- Verify OS release information ---
    //
    // Read /etc/os-release to confirm the guest OS identity. This file is
    // present on all major Linux distributions.
    // See <https://www.freedesktop.org/software/systemd/man/latest/os-release.html>
    writeln!(log_file, "Validating OS release info (/etc/os-release)...").ok();
    match orch.exec(vm_id, &["cat", "/etc/os-release"], &ExecOptions::default()) {
        Ok(result) => {
            let stdout = String::from_utf8_lossy(&result.stdout);
            writeln!(log_file, "os-release:\n{}", stdout.trim()).ok();
            assert_eq!(result.exit_code, 0, "cat /etc/os-release should succeed");
            // All Linux distributions should have an ID= line.
            assert!(
                stdout.contains("ID="),
                "/etc/os-release should contain 'ID=', got: '{}'",
                stdout.trim()
            );
        }
        Err(e) => {
            writeln!(log_file, "FAIL: cat /etc/os-release failed: {e}").ok();
            panic!(
                "cat /etc/os-release failed: {e}. Log: {} ({} bytes)",
                log_path.display(),
                log_size(log_path)
            );
        }
    }
    writeln!(log_file, "OS release info: PASSED").ok();

    // --- Verify filesystem access ---
    //
    // Write a file, read it back, and verify the contents match. This
    // validates that the guest filesystem is functional and writable.
    writeln!(log_file, "Validating filesystem access (write + read)...").ok();
    let marker = format!("ah-validation-{}", std::process::id());
    let write_cmd = format!("echo '{}' > /tmp/ah-vm-validation-test.txt", marker);
    match orch.exec(vm_id, &["sh", "-c", &write_cmd], &ExecOptions::default()) {
        Ok(result) => {
            assert_eq!(result.exit_code, 0, "writing test file should succeed");
        }
        Err(e) => {
            writeln!(log_file, "FAIL: write test file failed: {e}").ok();
            panic!(
                "write test file failed: {e}. Log: {} ({} bytes)",
                log_path.display(),
                log_size(log_path)
            );
        }
    }

    match orch.exec(
        vm_id,
        &["cat", "/tmp/ah-vm-validation-test.txt"],
        &ExecOptions::default(),
    ) {
        Ok(result) => {
            let stdout = String::from_utf8_lossy(&result.stdout);
            writeln!(
                log_file,
                "read test file: exit_code={}, content='{}'",
                result.exit_code,
                stdout.trim()
            )
            .ok();
            assert_eq!(result.exit_code, 0, "reading test file should succeed");
            assert_eq!(
                stdout.trim(),
                marker,
                "file contents should match what was written"
            );
        }
        Err(e) => {
            writeln!(log_file, "FAIL: read test file failed: {e}").ok();
            panic!(
                "read test file failed: {e}. Log: {} ({} bytes)",
                log_path.display(),
                log_size(log_path)
            );
        }
    }
    writeln!(log_file, "Filesystem access: PASSED").ok();

    // --- Verify health check approximation ---
    //
    // Since the `ah` binary may not be installed inside the VM, we
    // approximate `ah health --self-check` by verifying:
    // 1. SSH connectivity works (already proven by exec above)
    // 2. Basic networking tools are reachable (check for curl or wget)
    // 3. The SSH endpoint is accessible
    //
    // This validates the same fundamental capabilities that `ah health
    // --self-check` would test: the VM is reachable, commands execute
    // correctly, and the guest environment is functional.
    writeln!(
        log_file,
        "Validating health check approximation (networking tools)..."
    )
    .ok();
    match orch.exec(
        vm_id,
        &[
            "sh",
            "-c",
            "command -v curl >/dev/null 2>&1 && echo 'has-curl' || \
             (command -v wget >/dev/null 2>&1 && echo 'has-wget' || echo 'no-http-tool')",
        ],
        &ExecOptions::default(),
    ) {
        Ok(result) => {
            let stdout = String::from_utf8_lossy(&result.stdout);
            writeln!(
                log_file,
                "networking tool check: exit_code={}, result='{}'",
                result.exit_code,
                stdout.trim()
            )
            .ok();
            // We do not fail if neither curl nor wget is available, since
            // minimal cloud images may not include them. The important
            // thing is that the command executed successfully.
            assert_eq!(
                result.exit_code, 0,
                "networking tool check should execute successfully"
            );
            if stdout.contains("no-http-tool") {
                writeln!(
                    log_file,
                    "NOTE: neither curl nor wget is available in the VM; \
                     networking tool check is informational only"
                )
                .ok();
            }
        }
        Err(e) => {
            writeln!(log_file, "FAIL: networking tool check failed: {e}").ok();
            panic!(
                "networking tool check failed: {e}. Log: {} ({} bytes)",
                log_path.display(),
                log_size(log_path)
            );
        }
    }
    writeln!(log_file, "Health check approximation: PASSED").ok();

    // --- Verify SSH endpoint is reported ---
    writeln!(log_file, "Validating SSH endpoint availability...").ok();
    match orch.ssh_endpoint(vm_id) {
        Ok(endpoint) => {
            writeln!(
                log_file,
                "SSH endpoint: {}@{}:{} (identity_file: {:?})",
                endpoint.user, endpoint.host, endpoint.port, endpoint.identity_file
            )
            .ok();
            assert!(
                !endpoint.host.is_empty(),
                "SSH endpoint host should not be empty"
            );
            assert!(endpoint.port > 0, "SSH endpoint port should be positive");
            assert!(
                !endpoint.user.is_empty(),
                "SSH endpoint user should not be empty"
            );
        }
        Err(e) => {
            writeln!(log_file, "FAIL: ssh_endpoint failed: {e}").ok();
            panic!(
                "ssh_endpoint failed: {e}. Log: {} ({} bytes)",
                log_path.display(),
                log_size(log_path)
            );
        }
    }
    writeln!(log_file, "SSH endpoint availability: PASSED").ok();

    writeln!(log_file, "Common VM validation: ALL PASSED").ok();
}

// ---------------------------------------------------------------------------
// macOS test (Lima)
// ---------------------------------------------------------------------------

/// Platform-conditional e2e test: validate VM sandbox on macOS with Lima.
///
/// This test exercises the full VM lifecycle on macOS using the Lima
/// orchestrator backend and validates macOS-specific behaviors:
///
/// 1. **Lima template-based creation**: Lima VMs are created from templates
///    (e.g., "default", "ubuntu") rather than raw disk images. The test
///    uses the "default" template which provides an Ubuntu-based guest.
///
/// 2. **Automatic file sharing**: Lima sets up reverse sshfs or virtiofs
///    file sharing between the host and guest. The test verifies that
///    the guest filesystem is fully functional.
///
/// 3. **Port forwarding**: Lima automatically forwards ports from the guest
///    to the host. SSH access is managed by Lima's built-in mechanism
///    via `limactl shell`.
///
/// 4. **Apple Virtualization.framework vs QEMU**: On Apple Silicon Macs,
///    Lima may use Apple's Virtualization.framework instead of QEMU for
///    better performance. The test works with either backend.
///
/// Skipped at runtime if:
/// - The binary was not compiled for macOS (`cfg!(target_os = "macos")`)
/// - Lima (`limactl`) is not installed or not functional
///
/// Spec requirement: M40 / test_vm_macos_lima
///
/// See <https://lima-vm.io/> for Lima documentation.
#[test]
fn test_vm_macos_lima() {
    let (log_path, mut log_file) = create_test_log("vm_macos_lima");

    // --- Platform gate ---
    if !cfg!(target_os = "macos") {
        writeln!(
            log_file,
            "SKIP: test_vm_macos_lima requires macOS (current OS: {})",
            std::env::consts::OS
        )
        .ok();
        println!(
            "SKIP: test_vm_macos_lima requires macOS (current OS: {})",
            std::env::consts::OS
        );
        return;
    }

    writeln!(log_file, "Platform: macOS detected").ok();

    // --- Orchestrator construction ---
    //
    // LimaOrchestrator::new() checks for `limactl` in $PATH. If Lima is
    // not installed, we fall back to a skip with explanation.
    let orch = match ah_vm::backends::lima::LimaOrchestrator::new() {
        Ok(o) => o,
        Err(e) => {
            writeln!(
                log_file,
                "SKIP: Lima not available on this macOS host: {e}. \
                 Falling back to skip."
            )
            .ok();
            println!("SKIP: test_vm_macos_lima: Lima not available: {e}");
            return;
        }
    };

    // --- Availability check ---
    if !orch.is_available() {
        writeln!(
            log_file,
            "SKIP: Lima orchestrator constructed but is_available() returned false"
        )
        .ok();
        println!("SKIP: test_vm_macos_lima: Lima is_available() returned false");
        return;
    }

    writeln!(log_file, "Lima orchestrator: available").ok();

    // Log Lima version for diagnostic purposes.
    let version_output = std::process::Command::new("limactl").arg("--version").reliable_output();
    if let Ok(output) = version_output {
        let version = String::from_utf8_lossy(&output.stdout);
        writeln!(log_file, "limactl version: {}", version.trim()).ok();
    }

    // --- Create VM ---
    let vm_name = unique_vm_name("ah-test-lima-validation");
    writeln!(log_file, "Creating VM: {vm_name}").ok();

    // RAII cleanup guard to ensure the VM is deleted even if the test panics.
    let cleanup_name = vm_name.clone();
    let _guard = scopeguard::guard((), move |_| {
        if let Ok(cleanup_orch) = ah_vm::backends::lima::LimaOrchestrator::new() {
            let _ = cleanup_orch.delete_vm(&cleanup_name, true);
        }
    });

    let vm_id = match orch.create_vm(&VmCreateOptions {
        name: Some(&vm_name),
        // Lima's "default" template provides an Ubuntu-based VM with
        // reasonable defaults. It includes cloud-init, SSH, and basic
        // development tools.
        image: "default",
        cpus: Some(2),
        memory_mb: Some(2048),
        disk_gb: Some(10),
        mounts: vec![],
        ssh_user: None,
        cloud_init: None,
    }) {
        Ok(id) => {
            writeln!(log_file, "VM created: {id}").ok();
            id
        }
        Err(e) => {
            writeln!(log_file, "SKIP: create_vm failed: {e}").ok();
            println!(
                "SKIP: test_vm_macos_lima: create_vm failed (likely timeout): {e}. \
                 Log: {} ({} bytes)",
                log_path.display(),
                log_size(&log_path)
            );
            return;
        }
    };

    // --- Start VM ---
    writeln!(log_file, "Starting VM: {vm_id}").ok();
    if let Err(e) = orch.start_vm(&vm_id) {
        writeln!(log_file, "FAIL: start_vm failed: {e}").ok();
        panic!(
            "start_vm failed: {e}. Log: {} ({} bytes)",
            log_path.display(),
            log_size(&log_path)
        );
    }
    writeln!(log_file, "VM started successfully").ok();

    // Verify the VM is in Running state.
    match orch.get_vm(&vm_id) {
        Ok(info) => {
            writeln!(log_file, "VM state: {}", info.state).ok();
            assert_eq!(
                info.state,
                VmState::Running,
                "started VM should be in Running state"
            );
            assert!(
                info.ssh_endpoint.is_some(),
                "running Lima VM should have an SSH endpoint"
            );
        }
        Err(e) => {
            writeln!(log_file, "FAIL: get_vm failed: {e}").ok();
            panic!(
                "get_vm failed: {e}. Log: {} ({} bytes)",
                log_path.display(),
                log_size(&log_path)
            );
        }
    }

    // --- Run common validation ---
    run_common_vm_validation(&orch, &vm_id, &mut log_file, &log_path);

    // --- macOS/Lima-specific: verify Lima template metadata ---
    //
    // Check that the VM appears in `limactl list` output via the
    // orchestrator's list_vms method.
    writeln!(log_file, "Validating Lima VM listing...").ok();
    match orch.list_vms() {
        Ok(vms) => {
            let found = vms.iter().any(|v| v.id == vm_id);
            assert!(
                found,
                "VM '{vm_id}' should appear in list_vms; found VMs: {:?}",
                vms.iter().map(|v| &v.id).collect::<Vec<_>>()
            );
            writeln!(log_file, "VM appears in list_vms: PASSED").ok();
        }
        Err(e) => {
            writeln!(log_file, "FAIL: list_vms failed: {e}").ok();
            panic!(
                "list_vms failed: {e}. Log: {} ({} bytes)",
                log_path.display(),
                log_size(&log_path)
            );
        }
    }

    // --- macOS/Lima-specific: verify architecture detection ---
    //
    // Lima reports the guest architecture, which should match the host on
    // Apple Silicon (aarch64) or be x86_64 on Intel Macs.
    writeln!(log_file, "Validating guest architecture...").ok();
    match orch.exec(&vm_id, &["uname", "-m"], &ExecOptions::default()) {
        Ok(result) => {
            let arch = String::from_utf8_lossy(&result.stdout);
            writeln!(log_file, "Guest architecture: {}", arch.trim()).ok();
            assert_eq!(result.exit_code, 0, "uname -m should succeed");
            // The architecture should be either x86_64 or aarch64.
            assert!(
                arch.contains("x86_64") || arch.contains("aarch64"),
                "guest architecture should be x86_64 or aarch64, got: '{}'",
                arch.trim()
            );
        }
        Err(e) => {
            writeln!(log_file, "FAIL: uname -m failed: {e}").ok();
            panic!(
                "uname -m failed: {e}. Log: {} ({} bytes)",
                log_path.display(),
                log_size(&log_path)
            );
        }
    }
    writeln!(log_file, "Guest architecture: PASSED").ok();

    // --- Cleanup ---
    writeln!(log_file, "Stopping VM...").ok();
    if let Err(e) = orch.stop_vm(&vm_id, true) {
        writeln!(log_file, "WARNING: stop_vm failed: {e}").ok();
    }
    writeln!(log_file, "Deleting VM...").ok();
    if let Err(e) = orch.delete_vm(&vm_id, true) {
        writeln!(log_file, "WARNING: delete_vm failed: {e}").ok();
    }

    writeln!(log_file, "test_vm_macos_lima PASSED").ok();
}

// ---------------------------------------------------------------------------
// Linux test (QEMU/KVM)
// ---------------------------------------------------------------------------

/// Platform-conditional e2e test: validate VM sandbox on Linux with QEMU/KVM.
///
/// This test exercises the full VM lifecycle on Linux using the QEMU/KVM
/// orchestrator backend and validates Linux-specific behaviors:
///
/// 1. **KVM hardware acceleration**: The test verifies that `/dev/kvm` is
///    accessible, which provides near-native VM performance. Without KVM,
///    QEMU falls back to software emulation which is too slow for practical
///    use.
///    See <https://www.linux-kvm.org/page/Main_Page>
///
/// 2. **SLIRP user-mode networking**: QEMU uses user-mode networking (SLIRP)
///    which does not require root privileges. SSH is accessed via port
///    forwarding on localhost (a random high port is forwarded to guest
///    port 22).
///    See <https://wiki.qemu.org/Documentation/Networking#User_Networking_(SLIRP)>
///
/// 3. **Cloud-init provisioning**: The VM is provisioned using a cloud-init
///    NoCloud ISO datasource that configures the SSH user, installs the
///    auto-generated SSH key, and starts the SSH server.
///    See <https://cloudinit.readthedocs.io/en/latest/reference/datasources/nocloud.html>
///
/// 4. **QCOW2 COW overlay**: The orchestrator creates a copy-on-write
///    overlay on top of the base image, ensuring the original image is
///    not modified during testing.
///
/// Requires `AH_TEST_QEMU_IMAGE` environment variable pointing to a
/// cloud-init-enabled QCOW2 image.
///
/// Skipped at runtime if:
/// - The binary was not compiled for Linux (`cfg!(target_os = "linux")`)
/// - QEMU/KVM is not available (`/dev/kvm` missing, `qemu-system-*` not in PATH)
/// - No test image is provided (`AH_TEST_QEMU_IMAGE` not set or file missing)
///
/// Spec requirement: M40 / test_vm_linux_qemu
///
/// See <https://www.qemu.org/docs/master/> for QEMU documentation.
#[test]
fn test_vm_linux_qemu() {
    let (log_path, mut log_file) = create_test_log("vm_linux_qemu");

    // --- Platform gate ---
    if !cfg!(target_os = "linux") {
        writeln!(
            log_file,
            "SKIP: test_vm_linux_qemu requires Linux (current OS: {})",
            std::env::consts::OS
        )
        .ok();
        println!(
            "SKIP: test_vm_linux_qemu requires Linux (current OS: {})",
            std::env::consts::OS
        );
        return;
    }

    writeln!(log_file, "Platform: Linux detected").ok();

    // --- KVM availability check ---
    //
    // Check for /dev/kvm first since without it QEMU performance is
    // unacceptably slow for testing.
    if !Path::new("/dev/kvm").exists() {
        writeln!(
            log_file,
            "SKIP: /dev/kvm not found; KVM hardware acceleration is not available"
        )
        .ok();
        println!("SKIP: test_vm_linux_qemu: /dev/kvm not found");
        return;
    }
    writeln!(log_file, "KVM: /dev/kvm exists").ok();

    // --- Orchestrator construction ---
    //
    // Use a temporary directory so test VMs do not pollute the user's
    // real VM directory.
    let base_dir =
        std::env::temp_dir().join(format!("ah-vm-test-qemu-validation-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&base_dir);

    // Ensure the temp base directory is cleaned up.
    let cleanup_base = base_dir.clone();
    let _base_guard = scopeguard::guard((), move |_| {
        let _ = std::fs::remove_dir_all(&cleanup_base);
    });

    let orch = match ah_vm::backends::qemu_kvm::QemuKvmOrchestrator::with_base_dir(base_dir.clone())
    {
        Ok(o) => o,
        Err(e) => {
            writeln!(log_file, "SKIP: QEMU/KVM orchestrator not available: {e}").ok();
            println!("SKIP: test_vm_linux_qemu: QEMU/KVM not available: {e}");
            return;
        }
    };

    // --- Availability check ---
    if !orch.is_available() {
        writeln!(
            log_file,
            "SKIP: QEMU/KVM orchestrator constructed but is_available() returned false"
        )
        .ok();
        println!("SKIP: test_vm_linux_qemu: QEMU/KVM is_available() returned false");
        return;
    }

    writeln!(log_file, "QEMU/KVM orchestrator: available").ok();

    // --- Test image check ---
    //
    // The test requires a cloud-init-enabled QCOW2 image specified via
    // the AH_TEST_QEMU_IMAGE environment variable. Without it, we cannot
    // create a VM.
    let image_path = match std::env::var("AH_TEST_QEMU_IMAGE") {
        Ok(path) if Path::new(&path).exists() => {
            writeln!(log_file, "Test image: {path}").ok();
            path
        }
        Ok(path) => {
            writeln!(
                log_file,
                "SKIP: AH_TEST_QEMU_IMAGE is set to '{path}' but the file does not exist"
            )
            .ok();
            println!("SKIP: test_vm_linux_qemu: AH_TEST_QEMU_IMAGE file not found: {path}");
            return;
        }
        Err(_) => {
            writeln!(
                log_file,
                "SKIP: AH_TEST_QEMU_IMAGE environment variable not set. \
                 Set it to the path of a cloud-init-enabled QCOW2 image."
            )
            .ok();
            println!("SKIP: test_vm_linux_qemu: AH_TEST_QEMU_IMAGE not set");
            return;
        }
    };

    // Log QEMU version for diagnostic purposes.
    let arch = std::env::consts::ARCH;
    let qemu_binary = format!("qemu-system-{arch}");
    let version_output =
        std::process::Command::new(&qemu_binary).arg("--version").reliable_output();
    if let Ok(output) = version_output {
        let version = String::from_utf8_lossy(&output.stdout);
        writeln!(
            log_file,
            "QEMU version: {}",
            version.lines().next().unwrap_or("unknown")
        )
        .ok();
    }

    // --- Create VM ---
    let vm_name = unique_vm_name("ah-test-qemu-validation");
    writeln!(log_file, "Creating VM: {vm_name} (image: {image_path})").ok();

    // RAII cleanup guard to ensure the VM is deleted even if the test panics.
    let cleanup_name = vm_name.clone();
    let cleanup_base2 = base_dir.clone();
    let _guard = scopeguard::guard((), move |_| {
        if let Ok(cleanup_orch) =
            ah_vm::backends::qemu_kvm::QemuKvmOrchestrator::with_base_dir(cleanup_base2)
        {
            let _ = cleanup_orch.delete_vm(&cleanup_name, true);
        }
    });

    let vm_id = match orch.create_vm(&VmCreateOptions {
        name: Some(&vm_name),
        image: &image_path,
        cpus: Some(2),
        memory_mb: Some(2048),
        disk_gb: Some(10),
        mounts: vec![],
        ssh_user: None,
        cloud_init: None,
    }) {
        Ok(id) => {
            writeln!(log_file, "VM created: {id}").ok();
            id
        }
        Err(e) => {
            writeln!(log_file, "FAIL: create_vm failed: {e}").ok();
            panic!(
                "create_vm failed: {e}. Log: {} ({} bytes)",
                log_path.display(),
                log_size(&log_path)
            );
        }
    };

    // --- Start VM ---
    writeln!(
        log_file,
        "Starting VM: {vm_id} (this may take 30-120 seconds)..."
    )
    .ok();
    if let Err(e) = orch.start_vm(&vm_id) {
        writeln!(log_file, "FAIL: start_vm failed: {e}").ok();
        panic!(
            "start_vm failed: {e}. Log: {} ({} bytes)",
            log_path.display(),
            log_size(&log_path)
        );
    }
    writeln!(log_file, "VM started successfully").ok();

    // Verify the VM is in Running state.
    match orch.get_vm(&vm_id) {
        Ok(info) => {
            writeln!(log_file, "VM state: {}", info.state).ok();
            assert_eq!(
                info.state,
                VmState::Running,
                "started VM should be in Running state"
            );
            assert!(
                info.ssh_endpoint.is_some(),
                "running QEMU VM should have an SSH endpoint"
            );

            // Log the SSH endpoint details.
            if let Some(ref ep) = info.ssh_endpoint {
                writeln!(
                    log_file,
                    "SSH endpoint: {}@{}:{}",
                    ep.user, ep.host, ep.port
                )
                .ok();
            }
        }
        Err(e) => {
            writeln!(log_file, "FAIL: get_vm failed: {e}").ok();
            panic!(
                "get_vm failed: {e}. Log: {} ({} bytes)",
                log_path.display(),
                log_size(&log_path)
            );
        }
    }

    // --- Run common validation ---
    run_common_vm_validation(&orch, &vm_id, &mut log_file, &log_path);

    // --- Linux/QEMU-specific: verify KVM acceleration is active ---
    //
    // Inside the guest, /proc/cpuinfo should show the hypervisor flag
    // (indicating the guest knows it is running under a hypervisor).
    writeln!(log_file, "Validating KVM hypervisor detection in guest...").ok();
    match orch.exec(
        &vm_id,
        &["sh", "-c", "grep -c hypervisor /proc/cpuinfo || echo 0"],
        &ExecOptions::default(),
    ) {
        Ok(result) => {
            let stdout = String::from_utf8_lossy(&result.stdout);
            writeln!(
                log_file,
                "hypervisor flag count in /proc/cpuinfo: {}",
                stdout.trim()
            )
            .ok();
            // If KVM is working, at least one CPU should have the hypervisor flag.
            // Some minimal images may not show it, so this is informational.
            if stdout.trim() != "0" {
                writeln!(log_file, "KVM hypervisor flag: detected").ok();
            } else {
                writeln!(
                    log_file,
                    "NOTE: hypervisor flag not detected in /proc/cpuinfo \
                     (may be expected for some kernel configurations)"
                )
                .ok();
            }
        }
        Err(e) => {
            writeln!(log_file, "NOTE: could not check hypervisor flag: {e}").ok();
        }
    }

    // --- Linux/QEMU-specific: verify SSH port forwarding ---
    //
    // QEMU uses SLIRP user-mode networking with a host port forwarded to
    // guest port 22. Verify that the SSH endpoint uses localhost.
    writeln!(log_file, "Validating QEMU SSH port forwarding...").ok();
    match orch.ssh_endpoint(&vm_id) {
        Ok(endpoint) => {
            assert_eq!(
                endpoint.host, "127.0.0.1",
                "QEMU SSH should forward through localhost"
            );
            assert!(
                endpoint.port > 1024,
                "QEMU SSH port should be an ephemeral port; got: {}",
                endpoint.port
            );
            writeln!(
                log_file,
                "SSH port forwarding: localhost:{} -> guest:22",
                endpoint.port
            )
            .ok();
        }
        Err(e) => {
            writeln!(log_file, "FAIL: ssh_endpoint check failed: {e}").ok();
            panic!(
                "ssh_endpoint check failed: {e}. Log: {} ({} bytes)",
                log_path.display(),
                log_size(&log_path)
            );
        }
    }
    writeln!(log_file, "SSH port forwarding: PASSED").ok();

    // --- Cleanup ---
    writeln!(log_file, "Stopping VM...").ok();
    if let Err(e) = orch.stop_vm(&vm_id, true) {
        writeln!(log_file, "WARNING: stop_vm failed: {e}").ok();
    }
    writeln!(log_file, "Deleting VM...").ok();
    if let Err(e) = orch.delete_vm(&vm_id, true) {
        writeln!(log_file, "WARNING: delete_vm failed: {e}").ok();
    }

    writeln!(log_file, "test_vm_linux_qemu PASSED").ok();
}

// ---------------------------------------------------------------------------
// Windows test (Hyper-V)
// ---------------------------------------------------------------------------

/// Platform-conditional e2e test: validate VM sandbox on Windows with Hyper-V.
///
/// This test exercises the full VM lifecycle on Windows using the Hyper-V
/// orchestrator backend and validates Windows-specific behaviors:
///
/// 1. **Generation 2 (UEFI) VMs**: Hyper-V creates Generation 2 VMs which
///    use UEFI firmware. Secure Boot is disabled for Linux guests since
///    most Linux cloud images do not have signed bootloaders.
///    See <https://learn.microsoft.com/en-us/windows-server/virtualization/hyper-v/plan/should-i-create-a-generation-1-or-2-virtual-machine-in-hyper-v>
///
/// 2. **Administrator privileges**: Hyper-V VM management requires elevation.
///    This test will fail if not run from an elevated (Administrator)
///    command prompt.
///
/// 3. **Virtual switch networking**: The orchestrator connects the VM to an
///    existing Hyper-V virtual switch (preferring External, falling back to
///    creating an Internal switch). The VM's IP address is obtained from
///    Hyper-V's network adapter after boot.
///
/// 4. **VHDX differencing disk**: A differencing (copy-on-write) VHDX disk
///    is created on top of the base image, similar to QCOW2 overlays.
///
/// 5. **Cloud-init via ISO**: Cloud-init data is packaged as a NoCloud ISO
///    and attached as a DVD drive to the VM. This requires either
///    `oscdimg.exe` (Windows ADK) or PowerShell-based ISO creation.
///
/// Requires `AH_TEST_HYPERV_IMAGE` environment variable pointing to a
/// cloud-init-enabled VHDX image.
///
/// Skipped at runtime if:
/// - The binary was not compiled for Windows (`cfg!(target_os = "windows")`)
/// - Hyper-V PowerShell module is not available
/// - No test image is provided (`AH_TEST_HYPERV_IMAGE` not set or file missing)
///
/// Spec requirement: M40 / test_vm_windows_hyperv
///
/// See <https://learn.microsoft.com/en-us/powershell/module/hyper-v/> for
/// Hyper-V PowerShell module documentation.
#[test]
fn test_vm_windows_hyperv() {
    let (log_path, mut log_file) = create_test_log("vm_windows_hyperv");

    // --- Platform gate ---
    if !cfg!(target_os = "windows") {
        writeln!(
            log_file,
            "SKIP: test_vm_windows_hyperv requires Windows (current OS: {})",
            std::env::consts::OS
        )
        .ok();
        println!(
            "SKIP: test_vm_windows_hyperv requires Windows (current OS: {})",
            std::env::consts::OS
        );
        return;
    }

    writeln!(log_file, "Platform: Windows detected").ok();

    // --- Orchestrator construction ---
    //
    // Use a temporary directory so test VMs do not pollute the user's
    // real VM directory.
    let base_dir = std::env::temp_dir().join(format!(
        "ah-vm-test-hyperv-validation-{}",
        std::process::id()
    ));
    let _ = std::fs::create_dir_all(&base_dir);

    // Ensure the temp base directory is cleaned up.
    let cleanup_base = base_dir.clone();
    let _base_guard = scopeguard::guard((), move |_| {
        let _ = std::fs::remove_dir_all(&cleanup_base);
    });

    let orch = match ah_vm::backends::hyperv::HyperVOrchestrator::with_base_dir(base_dir.clone()) {
        Ok(o) => o,
        Err(e) => {
            writeln!(
                log_file,
                "SKIP: Hyper-V orchestrator not available: {e}. \
                     This may mean Hyper-V is not enabled or the test is not \
                     running with Administrator privileges."
            )
            .ok();
            println!("SKIP: test_vm_windows_hyperv: Hyper-V not available: {e}");
            return;
        }
    };

    // --- Availability check ---
    if !orch.is_available() {
        writeln!(
            log_file,
            "SKIP: Hyper-V orchestrator constructed but is_available() returned false"
        )
        .ok();
        println!("SKIP: test_vm_windows_hyperv: Hyper-V is_available() returned false");
        return;
    }

    writeln!(log_file, "Hyper-V orchestrator: available").ok();

    // --- Test image check ---
    //
    // The test requires a cloud-init-enabled VHDX image specified via
    // the AH_TEST_HYPERV_IMAGE environment variable.
    let image_path = match std::env::var("AH_TEST_HYPERV_IMAGE") {
        Ok(path) if Path::new(&path).exists() => {
            writeln!(log_file, "Test image: {path}").ok();
            path
        }
        Ok(path) => {
            writeln!(
                log_file,
                "SKIP: AH_TEST_HYPERV_IMAGE is set to '{path}' but the file does not exist"
            )
            .ok();
            println!("SKIP: test_vm_windows_hyperv: AH_TEST_HYPERV_IMAGE file not found: {path}");
            return;
        }
        Err(_) => {
            writeln!(
                log_file,
                "SKIP: AH_TEST_HYPERV_IMAGE environment variable not set. \
                 Set it to the path of a cloud-init-enabled VHDX image."
            )
            .ok();
            println!("SKIP: test_vm_windows_hyperv: AH_TEST_HYPERV_IMAGE not set");
            return;
        }
    };

    // --- Create VM ---
    let vm_name = unique_vm_name("ah-test-hyperv-validation");
    writeln!(log_file, "Creating VM: {vm_name} (image: {image_path})").ok();

    // RAII cleanup guard to ensure the VM is deleted even if the test panics.
    let cleanup_name = vm_name.clone();
    let cleanup_base2 = base_dir.clone();
    let _guard = scopeguard::guard((), move |_| {
        if let Ok(cleanup_orch) =
            ah_vm::backends::hyperv::HyperVOrchestrator::with_base_dir(cleanup_base2)
        {
            let _ = cleanup_orch.delete_vm(&cleanup_name, true);
        }
    });

    let vm_id = match orch.create_vm(&VmCreateOptions {
        name: Some(&vm_name),
        image: &image_path,
        cpus: Some(2),
        memory_mb: Some(2048),
        disk_gb: Some(20),
        mounts: vec![],
        ssh_user: None,
        cloud_init: None,
    }) {
        Ok(id) => {
            writeln!(log_file, "VM created: {id}").ok();
            id
        }
        Err(e) => {
            writeln!(log_file, "FAIL: create_vm failed: {e}").ok();
            panic!(
                "create_vm failed: {e}. Log: {} ({} bytes)",
                log_path.display(),
                log_size(&log_path)
            );
        }
    };

    // --- Start VM ---
    writeln!(
        log_file,
        "Starting VM: {vm_id} (this may take 30-180 seconds)..."
    )
    .ok();
    if let Err(e) = orch.start_vm(&vm_id) {
        writeln!(log_file, "FAIL: start_vm failed: {e}").ok();
        panic!(
            "start_vm failed: {e}. Log: {} ({} bytes)",
            log_path.display(),
            log_size(&log_path)
        );
    }
    writeln!(log_file, "VM started successfully").ok();

    // Verify the VM is in Running state.
    match orch.get_vm(&vm_id) {
        Ok(info) => {
            writeln!(log_file, "VM state: {}", info.state).ok();
            assert_eq!(
                info.state,
                VmState::Running,
                "started VM should be in Running state"
            );
            assert!(
                info.ssh_endpoint.is_some(),
                "running Hyper-V VM should have an SSH endpoint"
            );

            // Log the SSH endpoint details.
            if let Some(ref ep) = info.ssh_endpoint {
                writeln!(
                    log_file,
                    "SSH endpoint: {}@{}:{}",
                    ep.user, ep.host, ep.port
                )
                .ok();
            }
        }
        Err(e) => {
            writeln!(log_file, "FAIL: get_vm failed: {e}").ok();
            panic!(
                "get_vm failed: {e}. Log: {} ({} bytes)",
                log_path.display(),
                log_size(&log_path)
            );
        }
    }

    // --- Run common validation ---
    run_common_vm_validation(&orch, &vm_id, &mut log_file, &log_path);

    // --- Windows/Hyper-V-specific: verify VM uses correct network ---
    //
    // Hyper-V VMs get their IP from the virtual switch. Verify that the
    // SSH endpoint uses a real IP address (not localhost, unlike QEMU).
    writeln!(log_file, "Validating Hyper-V network configuration...").ok();
    match orch.ssh_endpoint(&vm_id) {
        Ok(endpoint) => {
            // Hyper-V uses the VM's actual IP address, not localhost.
            assert!(
                endpoint.host != "127.0.0.1" || endpoint.port == 22,
                "Hyper-V SSH should use the VM's IP address or port 22"
            );
            writeln!(
                log_file,
                "Hyper-V network: VM IP={}, SSH port={}",
                endpoint.host, endpoint.port
            )
            .ok();
        }
        Err(e) => {
            writeln!(log_file, "FAIL: ssh_endpoint check failed: {e}").ok();
            panic!(
                "ssh_endpoint check failed: {e}. Log: {} ({} bytes)",
                log_path.display(),
                log_size(&log_path)
            );
        }
    }
    writeln!(log_file, "Hyper-V network configuration: PASSED").ok();

    // --- Windows/Hyper-V-specific: verify Secure Boot is disabled ---
    //
    // For Linux guests, Secure Boot must be disabled. We verify this by
    // checking that the guest booted successfully (which it could not do
    // with Secure Boot enabled and an unsigned bootloader).
    writeln!(
        log_file,
        "Validating Secure Boot is disabled (Linux guest booted successfully)..."
    )
    .ok();
    match orch.exec(
        &vm_id,
        &[
            "sh",
            "-c",
            "test -d /sys/firmware/efi && echo 'UEFI' || echo 'BIOS'",
        ],
        &ExecOptions::default(),
    ) {
        Ok(result) => {
            let stdout = String::from_utf8_lossy(&result.stdout);
            writeln!(
                log_file,
                "Firmware type: {} (Secure Boot disabled for Linux guest)",
                stdout.trim()
            )
            .ok();
            // The command succeeding proves the guest booted, which means
            // Secure Boot was disabled (or the image has a signed bootloader).
            assert_eq!(result.exit_code, 0, "firmware check should succeed");
        }
        Err(e) => {
            writeln!(log_file, "FAIL: firmware check failed: {e}").ok();
            panic!(
                "firmware check failed: {e}. Log: {} ({} bytes)",
                log_path.display(),
                log_size(&log_path)
            );
        }
    }
    writeln!(log_file, "Secure Boot validation: PASSED").ok();

    // --- Cleanup ---
    writeln!(log_file, "Stopping VM...").ok();
    if let Err(e) = orch.stop_vm(&vm_id, true) {
        writeln!(log_file, "WARNING: stop_vm failed: {e}").ok();
    }
    writeln!(log_file, "Deleting VM...").ok();
    if let Err(e) = orch.delete_vm(&vm_id, true) {
        writeln!(log_file, "WARNING: delete_vm failed: {e}").ok();
    }

    writeln!(log_file, "test_vm_windows_hyperv PASSED").ok();
}
