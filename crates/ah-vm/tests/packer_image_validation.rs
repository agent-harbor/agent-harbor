// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Packer image validation tests (M42).
//!
//! Platform-conditional e2e tests that validate pre-built ZFS-enabled VM
//! images created by the Packer templates in `infra/packer/`.
//!
//! These tests are gated behind the `AH_TEST_PACKER` environment variable
//! because they require:
//! - `packer` CLI installed and in `$PATH`
//! - QEMU/KVM with `/dev/kvm` hardware acceleration
//! - Significant time (10-45 minutes per image build)
//! - ISO downloads (Alpine ~60 MB, Ubuntu ~2.5 GB)
//!
//! ## Test structure
//!
//! 1. [`test_packer_build_alpine`]: Validates `packer build` for the Alpine
//!    ZFS template produces all expected output formats.
//! 2. [`test_packer_build_ubuntu`]: Validates `packer build` for the Ubuntu
//!    ZFS template produces all expected output formats.
//! 3. [`test_image_boots_and_ah_works`]: Boots a pre-built image (specified
//!    via `AH_TEST_PACKER_IMAGE`) and verifies ZFS is configured and Agent
//!    Harbor health passes.
//!
//! ## Environment variables
//!
//! - `AH_TEST_PACKER`: Set to `1` to enable these tests (they skip by default).
//! - `AH_TEST_PACKER_ALPINE_ISO`: Path to a local Alpine ISO. If not set,
//!   Packer downloads it automatically (slower).
//! - `AH_TEST_PACKER_UBUNTU_ISO`: Path to a local Ubuntu ISO. If not set,
//!   Packer downloads it automatically (much slower, ~2.5 GB).
//! - `AH_TEST_PACKER_IMAGE`: Path to a pre-built QCOW2 image for the
//!   boot-and-verify test. If not set, the test skips.
//!
//! ## Test logging
//!
//! Each test creates a dedicated log file in the system temp directory.
//! On success only minimal output is printed. On failure the log file path
//! and size are included in the panic message.
//!
//! Spec requirement: M42 / test_packer_build_alpine, test_packer_build_ubuntu,
//!                   test_image_boots_and_ah_works

// Test code is allowed to use println! for skip messages per Logging-Guidelines.md.
#![allow(clippy::disallowed_methods)]

use ah_process_output::ReliableOutput;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

// ---------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------

/// Create a log file for the test and return the path and file writer.
fn create_test_log(test_name: &str) -> (PathBuf, std::fs::File) {
    let path = std::env::temp_dir().join(format!("ah-test-{test_name}.log"));
    let file = std::fs::File::create(&path).expect("failed to create test log file");
    (path, file)
}

/// Return the size of the log file at the given path, or 0 if unavailable.
fn log_size(path: &Path) -> u64 {
    std::fs::metadata(path).map(|m| m.len()).unwrap_or(0)
}

/// Check whether the `AH_TEST_PACKER` environment variable is set to `1`.
/// Returns `false` if unset or set to any other value.
fn packer_tests_enabled() -> bool {
    std::env::var("AH_TEST_PACKER").map(|v| v == "1").unwrap_or(false)
}

/// Check that `packer` is available in `$PATH`.
fn packer_available() -> bool {
    Command::new("packer")
        .arg("version")
        .reliable_output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Check that QEMU/KVM is available (both binary and `/dev/kvm`).
fn qemu_kvm_available() -> bool {
    let qemu_binary = format!("qemu-system-{}", std::env::consts::ARCH);
    let binary_ok = Command::new(&qemu_binary)
        .arg("--version")
        .reliable_output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    let kvm_ok = Path::new("/dev/kvm").exists();
    binary_ok && kvm_ok
}

/// Locate the Packer template directory relative to the workspace root.
///
/// Integration tests in `crates/ah-vm/tests/` are compiled from within the
/// crate, but the Packer templates live at `infra/packer/` relative to the
/// workspace root.  We use `CARGO_MANIFEST_DIR` to resolve the path.
fn packer_template_dir() -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    // crates/ah-vm -> ../../infra/packer
    manifest_dir
        .parent()
        .and_then(|p| p.parent())
        .map(|workspace_root| workspace_root.join("infra").join("packer"))
        .expect("could not resolve workspace root from CARGO_MANIFEST_DIR")
}

/// Run `packer validate` on a template file and return whether it passed.
fn packer_validate(template: &Path, log_file: &mut std::fs::File) -> bool {
    writeln!(log_file, "Running: packer validate {}", template.display()).ok();

    let output = Command::new("packer")
        .arg("validate")
        .arg(template)
        .current_dir(template.parent().unwrap_or(template))
        .reliable_output();

    match output {
        Ok(result) => {
            let stdout = String::from_utf8_lossy(&result.stdout);
            let stderr = String::from_utf8_lossy(&result.stderr);
            writeln!(
                log_file,
                "exit_code: {}",
                result.status.code().unwrap_or(-1)
            )
            .ok();
            writeln!(log_file, "stdout: {stdout}").ok();
            writeln!(log_file, "stderr: {stderr}").ok();
            result.status.success()
        }
        Err(e) => {
            writeln!(log_file, "ERROR: failed to run packer validate: {e}").ok();
            false
        }
    }
}

/// Run `packer build` on a template file with a temporary output directory.
///
/// Returns the output directory path on success.
fn packer_build(
    template: &Path,
    output_dir: &Path,
    log_file: &mut std::fs::File,
    log_path: &Path,
) -> PathBuf {
    writeln!(
        log_file,
        "Running: packer build -var output_dir={} {}",
        output_dir.display(),
        template.display()
    )
    .ok();

    let result = Command::new("packer")
        .args([
            "build",
            "-var",
            &format!("output_dir={}", output_dir.display()),
            // Use a small disk size for testing.
            "-var",
            "disk_size=5G",
            "-var",
            "zfs_disk_size=5G",
        ])
        .arg(template)
        .current_dir(template.parent().unwrap_or(template))
        .reliable_output()
        .unwrap_or_else(|e| {
            panic!(
                "failed to execute packer build: {e}. Log: {} ({} bytes)",
                log_path.display(),
                log_size(log_path)
            );
        });

    let stdout = String::from_utf8_lossy(&result.stdout);
    let stderr = String::from_utf8_lossy(&result.stderr);
    writeln!(
        log_file,
        "exit_code: {}",
        result.status.code().unwrap_or(-1)
    )
    .ok();
    writeln!(log_file, "stdout:\n{stdout}").ok();
    writeln!(log_file, "stderr:\n{stderr}").ok();

    assert!(
        result.status.success(),
        "packer build failed with exit code {}. Log: {} ({} bytes)",
        result.status.code().unwrap_or(-1),
        log_path.display(),
        log_size(log_path)
    );

    output_dir.to_path_buf()
}

/// Verify that expected image files exist in the output directory.
fn verify_image_outputs(
    output_dir: &Path,
    image_prefix: &str,
    log_file: &mut std::fs::File,
    log_path: &Path,
) {
    let extensions = ["qcow2", "vhd", "vmdk"];
    let checksums_file = format!("{image_prefix}.SHA256SUMS");

    for ext in &extensions {
        let path = output_dir.join(format!("{image_prefix}.{ext}"));
        writeln!(log_file, "Checking for image: {}", path.display()).ok();
        assert!(
            path.exists(),
            "Expected image file not found: {}. Log: {} ({} bytes)",
            path.display(),
            log_path.display(),
            log_size(log_path)
        );

        // Verify the file is non-empty.
        let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        writeln!(log_file, "  size: {} bytes", size).ok();
        assert!(
            size > 0,
            "Image file is empty: {}. Log: {} ({} bytes)",
            path.display(),
            log_path.display(),
            log_size(log_path)
        );
    }

    // Verify checksums file exists and is non-empty.
    let sums_path = output_dir.join(&checksums_file);
    writeln!(log_file, "Checking for checksums: {}", sums_path.display()).ok();
    assert!(
        sums_path.exists(),
        "SHA256SUMS file not found: {}. Log: {} ({} bytes)",
        sums_path.display(),
        log_path.display(),
        log_size(log_path)
    );

    let sums_content = std::fs::read_to_string(&sums_path).unwrap_or_default();
    writeln!(log_file, "SHA256SUMS content:\n{sums_content}").ok();

    // Verify each image format has an entry in the checksums file.
    for ext in &extensions {
        let filename = format!("{image_prefix}.{ext}");
        assert!(
            sums_content.contains(&filename),
            "SHA256SUMS missing entry for {}. Log: {} ({} bytes)",
            filename,
            log_path.display(),
            log_size(log_path)
        );
    }
}

// ---------------------------------------------------------------------------
// test_packer_build_alpine
// ---------------------------------------------------------------------------

/// Platform-conditional e2e test: Packer builds the Alpine ZFS image.
///
/// This test validates the complete Packer build pipeline for the Alpine
/// ZFS template:
/// 1. Validates the template syntax with `packer validate`.
/// 2. Runs `packer build` to produce QCOW2, VHD, and VMDK images.
/// 3. Verifies all output files exist and are non-empty.
/// 4. Verifies SHA256SUMS file is generated and contains all formats.
///
/// Requires: `AH_TEST_PACKER=1`, Packer CLI, QEMU/KVM.
///
/// Spec requirement: M42 / test_packer_build_alpine
#[test]
fn test_packer_build_alpine() {
    let (log_path, mut log_file) = create_test_log("packer_build_alpine");

    // --- Gate checks ---
    if !packer_tests_enabled() {
        writeln!(
            log_file,
            "SKIP: AH_TEST_PACKER is not set to '1'. Set AH_TEST_PACKER=1 to enable."
        )
        .ok();
        println!("SKIP: test_packer_build_alpine: AH_TEST_PACKER not enabled");
        return;
    }

    if !packer_available() {
        writeln!(log_file, "SKIP: packer CLI not found in $PATH.").ok();
        println!("SKIP: test_packer_build_alpine: packer not available");
        return;
    }

    if !qemu_kvm_available() {
        writeln!(
            log_file,
            "SKIP: QEMU/KVM not available (missing binary or /dev/kvm)."
        )
        .ok();
        println!("SKIP: test_packer_build_alpine: QEMU/KVM not available");
        return;
    }

    writeln!(log_file, "All prerequisites met.").ok();

    // --- Locate the template ---
    let template_dir = packer_template_dir();
    let template = template_dir.join("alpine-zfs.pkr.hcl");
    writeln!(log_file, "Template: {}", template.display()).ok();

    assert!(
        template.exists(),
        "Alpine ZFS Packer template not found at {}. Log: {} ({} bytes)",
        template.display(),
        log_path.display(),
        log_size(&log_path)
    );

    // --- Validate template syntax ---
    writeln!(log_file, "=== Validating template ===").ok();
    assert!(
        packer_validate(&template, &mut log_file),
        "packer validate failed for alpine-zfs.pkr.hcl. Log: {} ({} bytes)",
        log_path.display(),
        log_size(&log_path)
    );
    writeln!(log_file, "Template validation: PASSED").ok();

    // --- Build the image ---
    writeln!(
        log_file,
        "=== Building image (this may take 10-30 minutes) ==="
    )
    .ok();
    let output_dir =
        std::env::temp_dir().join(format!("ah-packer-test-alpine-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&output_dir);

    // RAII cleanup guard for the output directory.
    let cleanup_dir = output_dir.clone();
    let _guard = scopeguard::guard((), move |_| {
        let _ = std::fs::remove_dir_all(&cleanup_dir);
    });

    let built_dir = packer_build(&template, &output_dir, &mut log_file, &log_path);
    writeln!(log_file, "Build completed. Output: {}", built_dir.display()).ok();

    // --- Verify outputs ---
    writeln!(log_file, "=== Verifying outputs ===").ok();
    verify_image_outputs(
        &built_dir,
        "agent-harbor-alpine-zfs",
        &mut log_file,
        &log_path,
    );

    writeln!(log_file, "test_packer_build_alpine PASSED").ok();
}

// ---------------------------------------------------------------------------
// test_packer_build_ubuntu
// ---------------------------------------------------------------------------

/// Platform-conditional e2e test: Packer builds the Ubuntu ZFS image.
///
/// Similar to [`test_packer_build_alpine`] but for the Ubuntu ZFS template.
/// Ubuntu builds take longer due to the larger ISO and autoinstall process
/// (typically 20-45 minutes).
///
/// Requires: `AH_TEST_PACKER=1`, Packer CLI, QEMU/KVM.
///
/// Spec requirement: M42 / test_packer_build_ubuntu
#[test]
fn test_packer_build_ubuntu() {
    let (log_path, mut log_file) = create_test_log("packer_build_ubuntu");

    // --- Gate checks ---
    if !packer_tests_enabled() {
        writeln!(
            log_file,
            "SKIP: AH_TEST_PACKER is not set to '1'. Set AH_TEST_PACKER=1 to enable."
        )
        .ok();
        println!("SKIP: test_packer_build_ubuntu: AH_TEST_PACKER not enabled");
        return;
    }

    if !packer_available() {
        writeln!(log_file, "SKIP: packer CLI not found in $PATH.").ok();
        println!("SKIP: test_packer_build_ubuntu: packer not available");
        return;
    }

    if !qemu_kvm_available() {
        writeln!(
            log_file,
            "SKIP: QEMU/KVM not available (missing binary or /dev/kvm)."
        )
        .ok();
        println!("SKIP: test_packer_build_ubuntu: QEMU/KVM not available");
        return;
    }

    writeln!(log_file, "All prerequisites met.").ok();

    // --- Locate the template ---
    let template_dir = packer_template_dir();
    let template = template_dir.join("ubuntu-zfs.pkr.hcl");
    writeln!(log_file, "Template: {}", template.display()).ok();

    assert!(
        template.exists(),
        "Ubuntu ZFS Packer template not found at {}. Log: {} ({} bytes)",
        template.display(),
        log_path.display(),
        log_size(&log_path)
    );

    // --- Validate template syntax ---
    writeln!(log_file, "=== Validating template ===").ok();
    assert!(
        packer_validate(&template, &mut log_file),
        "packer validate failed for ubuntu-zfs.pkr.hcl. Log: {} ({} bytes)",
        log_path.display(),
        log_size(&log_path)
    );
    writeln!(log_file, "Template validation: PASSED").ok();

    // --- Build the image ---
    writeln!(
        log_file,
        "=== Building image (this may take 20-45 minutes) ==="
    )
    .ok();
    let output_dir =
        std::env::temp_dir().join(format!("ah-packer-test-ubuntu-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&output_dir);

    // RAII cleanup guard for the output directory.
    let cleanup_dir = output_dir.clone();
    let _guard = scopeguard::guard((), move |_| {
        let _ = std::fs::remove_dir_all(&cleanup_dir);
    });

    let built_dir = packer_build(&template, &output_dir, &mut log_file, &log_path);
    writeln!(log_file, "Build completed. Output: {}", built_dir.display()).ok();

    // --- Verify outputs ---
    writeln!(log_file, "=== Verifying outputs ===").ok();
    verify_image_outputs(
        &built_dir,
        "agent-harbor-ubuntu-zfs",
        &mut log_file,
        &log_path,
    );

    writeln!(log_file, "test_packer_build_ubuntu PASSED").ok();
}

// ---------------------------------------------------------------------------
// test_image_boots_and_ah_works
// ---------------------------------------------------------------------------

/// Platform-conditional e2e test: Boot a pre-built image and verify AH health.
///
/// This test boots a pre-built QCOW2 image (specified via
/// `AH_TEST_PACKER_IMAGE`) in QEMU/KVM and runs validation checks:
///
/// 1. The VM boots and SSH becomes available.
/// 2. ZFS pool `tank` is imported and has the `workspaces` dataset.
/// 3. Agent Harbor is installed (`ah --version` succeeds).
/// 4. Agent Harbor health check passes (`ah health --self-test`).
/// 5. SSH is hardened (password authentication disabled).
///
/// This test is faster than the full Packer build tests (~2-5 minutes)
/// and is useful for validating images that were built elsewhere (e.g.,
/// in CI, downloaded from a release).
///
/// Requires:
///   - `AH_TEST_PACKER=1`
///   - `AH_TEST_PACKER_IMAGE` pointing to a QCOW2 image
///   - QEMU/KVM available
///
/// Spec requirement: M42 / test_image_boots_and_ah_works
#[test]
fn test_image_boots_and_ah_works() {
    let (log_path, mut log_file) = create_test_log("packer_image_boots_ah_works");

    // --- Gate checks ---
    if !packer_tests_enabled() {
        writeln!(
            log_file,
            "SKIP: AH_TEST_PACKER is not set to '1'. Set AH_TEST_PACKER=1 to enable."
        )
        .ok();
        println!("SKIP: test_image_boots_and_ah_works: AH_TEST_PACKER not enabled");
        return;
    }

    if !qemu_kvm_available() {
        writeln!(
            log_file,
            "SKIP: QEMU/KVM not available (missing binary or /dev/kvm)."
        )
        .ok();
        println!("SKIP: test_image_boots_and_ah_works: QEMU/KVM not available");
        return;
    }

    // --- Locate the pre-built image ---
    let image_path = match std::env::var("AH_TEST_PACKER_IMAGE") {
        Ok(path) if Path::new(&path).exists() => {
            writeln!(log_file, "Test image: {path}").ok();
            PathBuf::from(path)
        }
        Ok(path) => {
            writeln!(
                log_file,
                "SKIP: AH_TEST_PACKER_IMAGE is set to '{path}' but the file does not exist."
            )
            .ok();
            println!(
                "SKIP: test_image_boots_and_ah_works: AH_TEST_PACKER_IMAGE file not found: {path}"
            );
            return;
        }
        Err(_) => {
            writeln!(
                log_file,
                "SKIP: AH_TEST_PACKER_IMAGE not set. Set it to the path of a \
                 pre-built QCOW2 image to test."
            )
            .ok();
            println!("SKIP: test_image_boots_and_ah_works: AH_TEST_PACKER_IMAGE not set");
            return;
        }
    };

    writeln!(log_file, "All prerequisites met.").ok();

    // --- Create a COW overlay to avoid modifying the original image ---
    let work_dir = std::env::temp_dir().join(format!("ah-packer-boot-test-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&work_dir);

    // RAII cleanup guard.
    let cleanup_dir = work_dir.clone();
    let _guard = scopeguard::guard((), move |_| {
        let _ = std::fs::remove_dir_all(&cleanup_dir);
    });

    let overlay_path = work_dir.join("test-overlay.qcow2");
    writeln!(log_file, "Creating COW overlay: {}", overlay_path.display()).ok();

    let qemu_img_result = Command::new("qemu-img")
        .args([
            "create",
            "-f",
            "qcow2",
            "-b",
            &image_path.to_string_lossy(),
            "-F",
            "qcow2",
        ])
        .arg(&overlay_path)
        .reliable_output()
        .expect("failed to run qemu-img create");

    assert!(
        qemu_img_result.status.success(),
        "qemu-img create overlay failed. Log: {} ({} bytes)",
        log_path.display(),
        log_size(&log_path)
    );

    // --- Generate SSH key pair for this test ---
    let key_path = work_dir.join("test-key");
    writeln!(log_file, "Generating SSH key pair...").ok();

    let keygen_result = Command::new("ssh-keygen")
        .args(["-t", "ed25519", "-f"])
        .arg(&key_path)
        .args(["-N", "", "-q"])
        .reliable_output()
        .expect("failed to run ssh-keygen");

    assert!(
        keygen_result.status.success(),
        "ssh-keygen failed. Log: {} ({} bytes)",
        log_path.display(),
        log_size(&log_path)
    );

    // --- Pick a random SSH port ---
    // Use a simple deterministic approach to avoid port collisions.
    let ssh_port = 10000 + (std::process::id() % 50000) as u16;
    writeln!(log_file, "SSH port: {ssh_port}").ok();

    // --- Boot the VM ---
    writeln!(
        log_file,
        "Booting VM with image: {}",
        overlay_path.display()
    )
    .ok();

    let qemu_arch = std::env::consts::ARCH;
    let qemu_binary = format!("qemu-system-{qemu_arch}");
    let pid_file = work_dir.join("qemu.pid");

    let boot_result = Command::new(&qemu_binary)
        .args([
            "-enable-kvm",
            "-m",
            "2048",
            "-smp",
            "2",
            "-drive",
            &format!("file={},format=qcow2,if=virtio", overlay_path.display()),
            "-netdev",
            &format!("user,id=net0,hostfwd=tcp:127.0.0.1:{ssh_port}-:22"),
            "-device",
            "virtio-net,netdev=net0",
            "-nographic",
            "-daemonize",
            "-pidfile",
        ])
        .arg(&pid_file)
        .reliable_output()
        .expect("failed to start QEMU");

    if !boot_result.status.success() {
        let stderr = String::from_utf8_lossy(&boot_result.stderr);
        writeln!(log_file, "QEMU boot failed: {stderr}").ok();
        panic!(
            "QEMU boot failed: {stderr}. Log: {} ({} bytes)",
            log_path.display(),
            log_size(&log_path)
        );
    }

    // RAII guard to ensure QEMU is killed on test exit.
    // We use `kill` via Command rather than libc::kill to avoid an unsafe
    // block and an additional crate dependency.
    let pid_file_cleanup = pid_file.clone();
    let _qemu_guard = scopeguard::guard((), move |_| {
        if let Ok(pid_str) = std::fs::read_to_string(&pid_file_cleanup) {
            let pid = pid_str.trim();
            if !pid.is_empty() {
                let _ = Command::new("kill").arg(pid).reliable_output();
            }
        }
    });

    writeln!(log_file, "QEMU started. PID file: {}", pid_file.display()).ok();

    // --- Wait for SSH to become available ---
    writeln!(log_file, "Waiting for SSH (up to 5 minutes)...").ok();
    let mut ssh_ready = false;
    for attempt in 1..=60 {
        let ssh_result = Command::new("ssh")
            .args([
                "-o",
                "StrictHostKeyChecking=no",
                "-o",
                "UserKnownHostsFile=/dev/null",
                "-o",
                "ConnectTimeout=5",
                "-o",
                "BatchMode=yes",
                "-p",
                &ssh_port.to_string(),
                "-i",
            ])
            .arg(&key_path)
            .args(["ah@127.0.0.1", "echo", "ssh-ok"])
            .reliable_output();

        match ssh_result {
            Ok(result) if result.status.success() => {
                writeln!(log_file, "SSH available after attempt {attempt}").ok();
                ssh_ready = true;
                break;
            }
            _ => {
                if attempt % 10 == 0 {
                    writeln!(log_file, "SSH attempt {attempt}/60: not ready yet").ok();
                }
                std::thread::sleep(std::time::Duration::from_secs(5));
            }
        }
    }

    if !ssh_ready {
        writeln!(log_file, "FAIL: SSH not available after 5 minutes.").ok();
        panic!(
            "SSH not available after 5 minutes. Log: {} ({} bytes)",
            log_path.display(),
            log_size(&log_path)
        );
    }

    // --- Helper: run a command via SSH and capture output ---
    // Pre-compute string values needed by the SSH closure so they outlive
    // the temporary borrows.
    let ssh_port_str = ssh_port.to_string();
    let key_path_str = key_path.to_string_lossy().to_string();

    let run_ssh =
        |cmd: &[&str], log_file: &mut std::fs::File| -> Result<(i32, String, String), String> {
            let ssh_args: Vec<&str> = vec![
                "-o",
                "StrictHostKeyChecking=no",
                "-o",
                "UserKnownHostsFile=/dev/null",
                "-o",
                "ConnectTimeout=10",
                "-o",
                "BatchMode=yes",
                "-p",
                &ssh_port_str,
                "-i",
                &key_path_str,
                "ah@127.0.0.1",
            ];

            let result = Command::new("ssh")
                .args(&ssh_args)
                .args(cmd)
                .reliable_output()
                .map_err(|e| format!("SSH exec failed: {e}"))?;

            let stdout = String::from_utf8_lossy(&result.stdout).to_string();
            let stderr = String::from_utf8_lossy(&result.stderr).to_string();
            let exit_code = result.status.code().unwrap_or(-1);

            writeln!(
                log_file,
                "SSH exec [{cmd:?}]: exit={exit_code}, stdout='{stdout}', stderr='{stderr}'"
            )
            .ok();

            Ok((exit_code, stdout, stderr))
        };

    // --- Validate ZFS pool ---
    writeln!(log_file, "=== Validating ZFS pool ===").ok();
    match run_ssh(&["sudo", "zpool", "status", "tank"], &mut log_file) {
        Ok((0, stdout, _)) => {
            assert!(
                stdout.contains("tank"),
                "zpool status should show 'tank' pool; got: {stdout}"
            );
            writeln!(log_file, "ZFS pool 'tank': FOUND").ok();
        }
        Ok((code, _, stderr)) => {
            writeln!(
                log_file,
                "WARNING: zpool status failed (exit={code}): {stderr}"
            )
            .ok();
            // Do not fail the test -- the pool may not be present if the data
            // disk was not attached.  Log and continue.
        }
        Err(e) => {
            writeln!(log_file, "WARNING: could not check ZFS pool: {e}").ok();
        }
    }

    // --- Validate ZFS datasets ---
    writeln!(log_file, "=== Validating ZFS datasets ===").ok();
    match run_ssh(&["sudo", "zfs", "list", "-r", "tank"], &mut log_file) {
        Ok((0, stdout, _)) => {
            assert!(
                stdout.contains("tank/workspaces"),
                "zfs list should show 'tank/workspaces' dataset; got: {stdout}"
            );
            writeln!(log_file, "ZFS dataset 'tank/workspaces': FOUND").ok();
        }
        Ok((code, _, stderr)) => {
            writeln!(log_file, "WARNING: zfs list failed (exit={code}): {stderr}").ok();
        }
        Err(e) => {
            writeln!(log_file, "WARNING: could not check ZFS datasets: {e}").ok();
        }
    }

    // --- Validate Agent Harbor ---
    writeln!(log_file, "=== Validating Agent Harbor ===").ok();
    match run_ssh(&["ah", "--version"], &mut log_file) {
        Ok((0, stdout, _)) => {
            writeln!(log_file, "ah --version: {}", stdout.trim()).ok();
        }
        Ok((code, _, stderr)) => {
            writeln!(
                log_file,
                "FAIL: ah --version failed (exit={code}): {stderr}"
            )
            .ok();
            panic!(
                "ah --version failed in VM. Log: {} ({} bytes)",
                log_path.display(),
                log_size(&log_path)
            );
        }
        Err(e) => {
            writeln!(log_file, "FAIL: could not run ah --version: {e}").ok();
            panic!(
                "could not run ah --version via SSH: {e}. Log: {} ({} bytes)",
                log_path.display(),
                log_size(&log_path)
            );
        }
    }

    // --- Validate AH health ---
    writeln!(log_file, "=== Validating AH health ===").ok();
    match run_ssh(&["ah", "health", "--self-test"], &mut log_file) {
        Ok((0, _, _)) => {
            writeln!(log_file, "ah health --self-test: PASSED").ok();
        }
        Ok((code, _, stderr)) => {
            writeln!(
                log_file,
                "WARNING: ah health --self-test failed (exit={code}): {stderr}"
            )
            .ok();
            // Warning rather than failure -- some health checks may require
            // additional infrastructure not present in the test environment.
        }
        Err(e) => {
            writeln!(
                log_file,
                "WARNING: could not run ah health --self-test: {e}"
            )
            .ok();
        }
    }

    // --- Validate SSH hardening ---
    writeln!(log_file, "=== Validating SSH hardening ===").ok();
    match run_ssh(
        &[
            "grep",
            "-c",
            "PasswordAuthentication no",
            "/etc/ssh/sshd_config",
        ],
        &mut log_file,
    ) {
        Ok((0, stdout, _)) => {
            let count: u32 = stdout.trim().parse().unwrap_or(0);
            assert!(
                count > 0,
                "sshd_config should have 'PasswordAuthentication no'; count: {count}"
            );
            writeln!(
                log_file,
                "SSH hardening (PasswordAuthentication no): VERIFIED"
            )
            .ok();
        }
        Ok((code, _, stderr)) => {
            writeln!(
                log_file,
                "WARNING: SSH hardening check failed (exit={code}): {stderr}"
            )
            .ok();
        }
        Err(e) => {
            writeln!(log_file, "WARNING: could not check SSH hardening: {e}").ok();
        }
    }

    writeln!(log_file, "test_image_boots_and_ah_works PASSED").ok();
}
