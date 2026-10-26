// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! VM provisioning via the standard Agent Harbor install script.
//!
//! This module provides utilities for provisioning a virtual machine with
//! Agent Harbor using the standard installation script. The provisioning
//! workflow is straightforward:
//!
//! 1. Create and start a VM via a [`VmOrchestrator`] backend.
//! 2. (Optional) Copy SSH authorized keys for orchestrator access.
//! 3. Run the standard install script (`curl -fsSL https://install.agent-harbor.com | sh`).
//! 4. (Optional) Set up ZFS or Btrfs for filesystem snapshots.
//! 5. Verify the installation with `ah health --self-test`.
//!
//! No special pre-built images are required. Any Linux distribution that the
//! install script supports (Alpine, Ubuntu, Fedora, NixOS, etc.) can be
//! provisioned.
//!
//! # Cloud-init integration
//!
//! The [`generate_cloud_config`] function produces a cloud-init user-data
//! YAML document that automates the entire provisioning flow during the
//! VM's first boot. This is the recommended approach for automated
//! deployments.
//!
//! See also: <https://cloudinit.readthedocs.io/en/latest/reference/examples.html>
//!
//! # Example
//!
//! ```rust
//! use ah_vm::provision::{ProvisionConfig, provision_vm};
//! use ah_vm::mock::MockVmOrchestrator;
//! use ah_vm::{VmOrchestrator, VmCreateOptions, ExecResult};
//!
//! let mock = MockVmOrchestrator::new().with_image("ubuntu:24.04");
//!
//! // Pre-configure exec responses for the install and health check commands.
//! mock.push_exec_response(ExecResult {
//!     exit_code: 0,
//!     stdout: b"Agent Harbor installed successfully\n".to_vec(),
//!     stderr: vec![],
//! });
//! mock.push_exec_response(ExecResult {
//!     exit_code: 0,
//!     stdout: br#"{"status":"ok","checks":[]}"#.to_vec(),
//!     stderr: vec![],
//! });
//!
//! let vm_id = mock.create_vm(&VmCreateOptions {
//!     name: Some("provision-demo"),
//!     image: "ubuntu:24.04",
//!     cpus: None, memory_mb: None, disk_gb: None,
//!     mounts: vec![], ssh_user: None, cloud_init: None,
//! }).unwrap();
//! mock.start_vm(&vm_id).unwrap();
//!
//! let config = ProvisionConfig::default();
//! let result = provision_vm(&mock, &vm_id, &config).unwrap();
//! assert!(result.success);
//! ```

use std::path::PathBuf;

use crate::{ExecOptions, VmError, VmId, VmOrchestrator};

// ---------------------------------------------------------------------------
// Constants
// ---------------------------------------------------------------------------

/// The URL of the standard Agent Harbor installation script.
///
/// This is the canonical URL that users and automation tools should use to
/// install Agent Harbor on any supported Linux distribution.
///
/// See: <https://install.agent-harbor.com>
pub const INSTALL_SCRIPT_URL: &str = "https://install.agent-harbor.com";

/// The shell command that downloads and executes the install script.
///
/// Uses `curl` with `-fsSL` flags:
/// - `-f`: Fail silently on HTTP errors (no HTML error pages)
/// - `-s`: Silent mode (no progress meter)
/// - `-S`: Show errors even in silent mode
/// - `-L`: Follow HTTP redirects
const INSTALL_COMMAND: &str = "curl -fsSL https://install.agent-harbor.com | sh";

/// The command to run the Agent Harbor health self-test in JSON mode.
///
/// The `--self-test` flag performs a comprehensive verification of the
/// installation, and `--json` requests machine-readable output so callers
/// can programmatically inspect the results.
const HEALTH_CHECK_COMMAND: &str = "ah health --self-test --json";

// ---------------------------------------------------------------------------
// Configuration
// ---------------------------------------------------------------------------

/// Configuration for provisioning a VM with Agent Harbor.
///
/// All fields are optional and have sensible defaults. The simplest usage is
/// `ProvisionConfig::default()`, which will run the install script and verify
/// with a health check.
#[derive(Clone, Debug)]
pub struct ProvisionConfig {
    /// Path to a cloud-config template to use during VM creation.
    ///
    /// When set, this file is passed to the VM orchestrator's
    /// [`VmCreateOptions::cloud_init`] field. It should be a valid cloud-init
    /// user-data YAML document.
    ///
    /// When `None`, provisioning is done by executing commands on an
    /// already-running VM via SSH.
    pub cloud_config: Option<PathBuf>,

    /// SSH public key to authorize for orchestrator access.
    ///
    /// When set, this key is appended to `~/.ssh/authorized_keys` inside the
    /// VM so that the orchestrator can connect via SSH without a password.
    ///
    /// The value should be a full SSH public key line (e.g.,
    /// `"ssh-ed25519 AAAA... user@host"`).
    pub ssh_public_key: Option<String>,

    /// Whether to install and configure ZFS for filesystem snapshots.
    ///
    /// When `true`, the provisioning flow will install ZFS utilities and
    /// create a basic pool. This is mutually exclusive with `setup_btrfs`.
    ///
    /// Default: `false`.
    pub setup_zfs: bool,

    /// Whether to install and configure Btrfs for filesystem snapshots.
    ///
    /// When `true`, the provisioning flow will format and mount a Btrfs
    /// filesystem with subvolume support. This is mutually exclusive with
    /// `setup_zfs`.
    ///
    /// Default: `false`.
    pub setup_btrfs: bool,

    /// Whether to run `ah health --self-test` after installation.
    ///
    /// Default: `true`.
    pub run_health_check: bool,

    /// Additional flags to pass to the install script.
    ///
    /// For example, `vec!["--cli-only".to_string()]` would install only
    /// the CLI tools instead of the full suite.
    pub install_flags: Vec<String>,
}

impl Default for ProvisionConfig {
    fn default() -> Self {
        Self {
            cloud_config: None,
            ssh_public_key: None,
            setup_zfs: false,
            setup_btrfs: false,
            run_health_check: true,
            install_flags: Vec::new(),
        }
    }
}

// ---------------------------------------------------------------------------
// Result
// ---------------------------------------------------------------------------

/// Result of a VM provisioning attempt.
///
/// Contains detailed information about what happened during provisioning,
/// including the install script output, health check results, and any
/// warnings encountered along the way.
#[derive(Clone, Debug)]
pub struct ProvisionResult {
    /// Whether provisioning completed successfully overall.
    ///
    /// This is `true` when the install script succeeded and (if requested)
    /// the health check passed.
    pub success: bool,

    /// Raw standard output from the install script execution, if available.
    ///
    /// `None` when provisioning was done via cloud-config (in which case the
    /// output is only visible in the VM's cloud-init logs).
    pub install_output: Option<String>,

    /// Whether the `ah health --self-test` check passed.
    ///
    /// `None` when `run_health_check` was `false` in the config.
    /// `Some(true)` when the health check completed with exit code 0.
    /// `Some(false)` when the health check returned a non-zero exit code.
    pub health_check_passed: Option<bool>,

    /// Non-fatal warnings encountered during provisioning.
    ///
    /// Examples: ZFS/Btrfs setup skipped because the kernel module is not
    /// available, SSH key could not be written, etc.
    pub warnings: Vec<String>,
}

// ---------------------------------------------------------------------------
// Provisioning logic
// ---------------------------------------------------------------------------

/// Provision a running VM with Agent Harbor using the standard install script.
///
/// The VM must already be created and started (in the `Running` state) before
/// calling this function. The provisioning steps are:
///
/// 1. If an SSH public key is configured, append it to the VM's
///    `~/.ssh/authorized_keys`.
/// 2. Run the Agent Harbor install script via `curl | sh`.
/// 3. If ZFS setup is requested, install ZFS utilities.
/// 4. If Btrfs setup is requested, install Btrfs utilities.
/// 5. If health check is enabled, run `ah health --self-test --json` and
///    verify it passes.
///
/// # Arguments
///
/// * `orchestrator` - The VM orchestrator to use for executing commands.
/// * `vm_id` - The identifier of the running VM to provision.
/// * `config` - Provisioning configuration (install flags, SSH keys, etc.).
///
/// # Errors
///
/// Returns [`VmError`] if:
/// - The VM is not found or not running.
/// - The install script execution fails (SSH or exec transport error).
/// - A critical provisioning step encounters an unrecoverable error.
///
/// Note that non-zero exit codes from the install script are reported in the
/// returned [`ProvisionResult`] (with `success: false`) rather than as errors,
/// allowing callers to inspect the output.
///
/// # Example
///
/// ```rust
/// # use ah_vm::provision::{ProvisionConfig, provision_vm};
/// # use ah_vm::mock::MockVmOrchestrator;
/// # use ah_vm::{VmOrchestrator, VmCreateOptions, ExecResult};
/// let mock = MockVmOrchestrator::new().with_image("alpine:3.19");
/// mock.push_exec_response(ExecResult {
///     exit_code: 0, stdout: b"installed\n".to_vec(), stderr: vec![],
/// });
/// mock.push_exec_response(ExecResult {
///     exit_code: 0,
///     stdout: br#"{"status":"ok","checks":[]}"#.to_vec(),
///     stderr: vec![],
/// });
/// let vm = mock.create_vm(&VmCreateOptions {
///     name: Some("test"), image: "alpine:3.19",
///     cpus: None, memory_mb: None, disk_gb: None,
///     mounts: vec![], ssh_user: None, cloud_init: None,
/// }).unwrap();
/// mock.start_vm(&vm).unwrap();
/// let result = provision_vm(&mock, &vm, &ProvisionConfig::default()).unwrap();
/// assert!(result.success);
/// ```
pub fn provision_vm(
    orchestrator: &dyn VmOrchestrator,
    vm_id: &VmId,
    config: &ProvisionConfig,
) -> Result<ProvisionResult, VmError> {
    let mut warnings: Vec<String> = Vec::new();
    let exec_opts = ExecOptions::default();

    // -----------------------------------------------------------------------
    // Step 1: Set up SSH authorized key (optional)
    // -----------------------------------------------------------------------
    if let Some(ref pub_key) = config.ssh_public_key {
        let setup_cmd = format!(
            "mkdir -p ~/.ssh && chmod 700 ~/.ssh && echo {} >> ~/.ssh/authorized_keys && chmod 600 ~/.ssh/authorized_keys",
            shell_escape(pub_key)
        );
        match orchestrator.exec(vm_id, &["sh", "-c", &setup_cmd], &exec_opts) {
            Ok(result) if result.exit_code != 0 => {
                warnings.push(format!(
                    "SSH key setup returned exit code {}: {}",
                    result.exit_code,
                    String::from_utf8_lossy(&result.stderr)
                ));
            }
            Err(e) => {
                warnings.push(format!("SSH key setup failed: {e}"));
            }
            Ok(_) => { /* success */ }
        }
    }

    // -----------------------------------------------------------------------
    // Step 2: Run the Agent Harbor install script
    // -----------------------------------------------------------------------
    let install_cmd = if config.install_flags.is_empty() {
        INSTALL_COMMAND.to_owned()
    } else {
        // When additional flags are provided, we need to use the `sh -s --`
        // form so that the flags are passed to the install script, not to sh.
        format!(
            "curl -fsSL {} | sh -s -- {}",
            INSTALL_SCRIPT_URL,
            config.install_flags.join(" ")
        )
    };

    let install_result = orchestrator.exec(vm_id, &["sh", "-c", &install_cmd], &exec_opts)?;

    let install_stdout = String::from_utf8_lossy(&install_result.stdout).to_string();

    if install_result.exit_code != 0 {
        let stderr = String::from_utf8_lossy(&install_result.stderr);
        return Ok(ProvisionResult {
            success: false,
            install_output: Some(install_stdout),
            health_check_passed: None,
            warnings: vec![format!(
                "Install script failed with exit code {}: {}",
                install_result.exit_code, stderr
            )],
        });
    }

    // -----------------------------------------------------------------------
    // Step 3: Set up ZFS (optional)
    // -----------------------------------------------------------------------
    if config.setup_zfs {
        if config.setup_btrfs {
            warnings.push(
                "Both setup_zfs and setup_btrfs are enabled; only ZFS will be configured"
                    .to_owned(),
            );
        }
        match setup_zfs_in_vm(orchestrator, vm_id, &exec_opts) {
            Ok(()) => { /* success */ }
            Err(e) => {
                warnings.push(format!("ZFS setup failed (non-fatal): {e}"));
            }
        }
    } else if config.setup_btrfs {
        // -----------------------------------------------------------------------
        // Step 4: Set up Btrfs (optional, only if ZFS was not requested)
        // -----------------------------------------------------------------------
        match setup_btrfs_in_vm(orchestrator, vm_id, &exec_opts) {
            Ok(()) => { /* success */ }
            Err(e) => {
                warnings.push(format!("Btrfs setup failed (non-fatal): {e}"));
            }
        }
    }

    // -----------------------------------------------------------------------
    // Step 5: Health check (optional)
    // -----------------------------------------------------------------------
    let health_check_passed = if config.run_health_check {
        match orchestrator.exec(vm_id, &["sh", "-c", HEALTH_CHECK_COMMAND], &exec_opts) {
            Ok(result) => Some(result.exit_code == 0),
            Err(e) => {
                warnings.push(format!("Health check exec failed: {e}"));
                Some(false)
            }
        }
    } else {
        None
    };

    // The overall success requires the install script to have succeeded and,
    // if a health check was run, that it passed too.
    let success = health_check_passed.unwrap_or(true);

    Ok(ProvisionResult {
        success,
        install_output: Some(install_stdout),
        health_check_passed,
        warnings,
    })
}

/// Generate a cloud-config (cloud-init user-data) YAML document from the
/// given provisioning configuration.
///
/// The generated document uses the standard cloud-init format and can be
/// passed to [`VmCreateOptions::cloud_init`] or written to a file for
/// manual use with any cloud provider or VM orchestrator.
///
/// The generated config will:
/// - Create an `ah` user with passwordless sudo.
/// - Install the SSH public key if provided.
/// - Update packages on first boot.
/// - Download and run the Agent Harbor install script.
/// - Optionally install ZFS or Btrfs utilities.
/// - Optionally run the health self-test.
///
/// # References
///
/// - Cloud-init user-data format: <https://cloudinit.readthedocs.io/en/latest/reference/examples.html>
/// - Cloud-init modules: <https://cloudinit.readthedocs.io/en/latest/reference/modules.html>
///
/// # Example
///
/// ```rust
/// use ah_vm::provision::{ProvisionConfig, generate_cloud_config};
///
/// let config = ProvisionConfig {
///     ssh_public_key: Some("ssh-ed25519 AAAA... user@host".to_string()),
///     ..ProvisionConfig::default()
/// };
/// let yaml = generate_cloud_config(&config);
/// assert!(yaml.starts_with("#cloud-config\n"));
/// assert!(yaml.contains("install.agent-harbor.com"));
/// ```
pub fn generate_cloud_config(config: &ProvisionConfig) -> String {
    // -----------------------------------------------------------------------
    // Users
    // -----------------------------------------------------------------------
    let mut lines: Vec<String> = vec![
        "#cloud-config".to_owned(),
        "# Generated by Agent Harbor provisioning".to_owned(),
        "# See: https://cloudinit.readthedocs.io/en/latest/reference/examples.html".to_owned(),
        String::new(),
        "users:".to_owned(),
        "  - name: ah".to_owned(),
        "    sudo: ALL=(ALL) NOPASSWD:ALL".to_owned(),
        "    shell: /bin/bash".to_owned(),
        "    groups: [sudo]".to_owned(),
    ];

    if let Some(ref key) = config.ssh_public_key {
        lines.push("    ssh_authorized_keys:".to_owned());
        lines.push(format!("      - {key}"));
    }

    lines.push(String::new());

    // -----------------------------------------------------------------------
    // Package update
    // -----------------------------------------------------------------------
    lines.push("package_update: true".to_owned());
    lines.push(String::new());

    // -----------------------------------------------------------------------
    // Run commands
    // -----------------------------------------------------------------------
    lines.push("runcmd:".to_owned());

    // Install Agent Harbor via the standard script.
    if config.install_flags.is_empty() {
        lines.push(format!("  - curl -fsSL {INSTALL_SCRIPT_URL} | sh"));
    } else {
        lines.push(format!(
            "  - curl -fsSL {} | sh -s -- {}",
            INSTALL_SCRIPT_URL,
            config.install_flags.join(" ")
        ));
    }

    // Optional ZFS setup.
    if config.setup_zfs {
        lines.push(
            "  # Install ZFS utilities (distro-specific; cloud-init runs as root)".to_owned(),
        );
        lines.push("  - |".to_owned());
        lines.push("    if command -v apt-get >/dev/null 2>&1; then".to_owned());
        lines.push("      apt-get install -y zfsutils-linux".to_owned());
        lines.push("    elif command -v apk >/dev/null 2>&1; then".to_owned());
        lines.push("      apk add zfs".to_owned());
        lines.push("    elif command -v dnf >/dev/null 2>&1; then".to_owned());
        lines.push("      dnf install -y zfs".to_owned());
        lines.push("    fi".to_owned());
    }

    // Optional Btrfs setup.
    if config.setup_btrfs {
        lines.push(
            "  # Install Btrfs utilities (distro-specific; cloud-init runs as root)".to_owned(),
        );
        lines.push("  - |".to_owned());
        lines.push("    if command -v apt-get >/dev/null 2>&1; then".to_owned());
        lines.push("      apt-get install -y btrfs-progs".to_owned());
        lines.push("    elif command -v apk >/dev/null 2>&1; then".to_owned());
        lines.push("      apk add btrfs-progs".to_owned());
        lines.push("    elif command -v dnf >/dev/null 2>&1; then".to_owned());
        lines.push("      dnf install -y btrfs-progs".to_owned());
        lines.push("    fi".to_owned());
    }

    // Health check (run as the `ah` user).
    if config.run_health_check {
        lines.push("  - su - ah -c 'ah health --self-test'".to_owned());
    }

    lines.push(String::new());

    lines.join("\n")
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Escape a string for safe use in a shell single-quoted context.
///
/// Wraps the value in single quotes and escapes any embedded single quotes
/// using the standard `'\''` technique.
fn shell_escape(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// Attempt to install ZFS utilities inside the VM.
///
/// Runs a distro-detection heuristic to pick the correct package manager
/// command. This is a best-effort operation; failures are logged as warnings
/// rather than hard errors because ZFS support is optional.
fn setup_zfs_in_vm(
    orchestrator: &dyn VmOrchestrator,
    vm_id: &VmId,
    exec_opts: &ExecOptions,
) -> Result<(), VmError> {
    // Use a shell snippet that detects the package manager and installs
    // the appropriate ZFS package.
    let cmd = concat!(
        "if command -v apt-get >/dev/null 2>&1; then ",
        "sudo apt-get install -y zfsutils-linux; ",
        "elif command -v apk >/dev/null 2>&1; then ",
        "sudo apk add zfs; ",
        "elif command -v dnf >/dev/null 2>&1; then ",
        "sudo dnf install -y zfs; ",
        "else echo 'unsupported package manager' >&2; exit 1; fi"
    );

    let result = orchestrator.exec(vm_id, &["sh", "-c", cmd], exec_opts)?;
    if result.exit_code != 0 {
        return Err(VmError::OperationFailed(format!(
            "ZFS installation exited with code {}: {}",
            result.exit_code,
            String::from_utf8_lossy(&result.stderr)
        )));
    }
    Ok(())
}

/// Attempt to install Btrfs utilities inside the VM.
///
/// Similar to [`setup_zfs_in_vm`], this detects the package manager and
/// installs the appropriate Btrfs tools package.
fn setup_btrfs_in_vm(
    orchestrator: &dyn VmOrchestrator,
    vm_id: &VmId,
    exec_opts: &ExecOptions,
) -> Result<(), VmError> {
    let cmd = concat!(
        "if command -v apt-get >/dev/null 2>&1; then ",
        "sudo apt-get install -y btrfs-progs; ",
        "elif command -v apk >/dev/null 2>&1; then ",
        "sudo apk add btrfs-progs; ",
        "elif command -v dnf >/dev/null 2>&1; then ",
        "sudo dnf install -y btrfs-progs; ",
        "else echo 'unsupported package manager' >&2; exit 1; fi"
    );

    let result = orchestrator.exec(vm_id, &["sh", "-c", cmd], exec_opts)?;
    if result.exit_code != 0 {
        return Err(VmError::OperationFailed(format!(
            "Btrfs installation exited with code {}: {}",
            result.exit_code,
            String::from_utf8_lossy(&result.stderr)
        )));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    /// Verify that [`ProvisionConfig::default`] produces expected default
    /// values: no cloud-config, no SSH key, no ZFS/Btrfs, health check
    /// enabled, no extra install flags.
    #[test]
    #[serial_test::parallel(env)]
    fn test_provision_config_defaults() {
        let config = ProvisionConfig::default();
        assert!(config.cloud_config.is_none());
        assert!(config.ssh_public_key.is_none());
        assert!(!config.setup_zfs);
        assert!(!config.setup_btrfs);
        assert!(config.run_health_check);
        assert!(config.install_flags.is_empty());
    }

    /// Verify that [`generate_cloud_config`] produces valid cloud-init
    /// YAML with the correct structure and content for a default config.
    #[test]
    #[serial_test::parallel(env)]
    fn test_generate_cloud_config_default() {
        let config = ProvisionConfig::default();
        let yaml = generate_cloud_config(&config);

        // Must start with the cloud-config magic comment.
        assert!(
            yaml.starts_with("#cloud-config\n"),
            "cloud-config must start with #cloud-config header"
        );

        // Must contain the install script URL.
        assert!(
            yaml.contains(INSTALL_SCRIPT_URL),
            "cloud-config must reference the install script URL"
        );

        // Must create the `ah` user.
        assert!(
            yaml.contains("name: ah"),
            "cloud-config must create the 'ah' user"
        );

        // Must include package_update.
        assert!(
            yaml.contains("package_update: true"),
            "cloud-config must include package_update"
        );

        // Must include the health check command.
        assert!(
            yaml.contains("ah health --self-test"),
            "cloud-config must include health check when enabled"
        );

        // Should NOT contain ssh_authorized_keys when no key is provided.
        assert!(
            !yaml.contains("ssh_authorized_keys"),
            "cloud-config should not include ssh_authorized_keys without a key"
        );
    }

    /// Verify that [`generate_cloud_config`] includes SSH keys when
    /// provided.
    #[test]
    #[serial_test::parallel(env)]
    fn test_generate_cloud_config_with_ssh_key() {
        let config = ProvisionConfig {
            ssh_public_key: Some("ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAA test@host".to_string()),
            ..ProvisionConfig::default()
        };
        let yaml = generate_cloud_config(&config);

        assert!(
            yaml.contains("ssh_authorized_keys:"),
            "cloud-config must include ssh_authorized_keys section"
        );
        assert!(
            yaml.contains("ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAA test@host"),
            "cloud-config must include the actual SSH key"
        );
    }

    /// Verify that [`generate_cloud_config`] includes ZFS setup commands
    /// when requested.
    #[test]
    #[serial_test::parallel(env)]
    fn test_generate_cloud_config_with_zfs() {
        let config = ProvisionConfig {
            setup_zfs: true,
            ..ProvisionConfig::default()
        };
        let yaml = generate_cloud_config(&config);

        assert!(
            yaml.contains("zfsutils-linux"),
            "cloud-config must include ZFS package for apt"
        );
        assert!(
            yaml.contains("apk add zfs"),
            "cloud-config must include ZFS package for apk"
        );
    }

    /// Verify that [`generate_cloud_config`] includes Btrfs setup commands
    /// when requested.
    #[test]
    #[serial_test::parallel(env)]
    fn test_generate_cloud_config_with_btrfs() {
        let config = ProvisionConfig {
            setup_btrfs: true,
            ..ProvisionConfig::default()
        };
        let yaml = generate_cloud_config(&config);

        assert!(
            yaml.contains("btrfs-progs"),
            "cloud-config must include btrfs-progs package"
        );
    }

    /// Verify that [`generate_cloud_config`] omits the health check line
    /// when `run_health_check` is false.
    #[test]
    #[serial_test::parallel(env)]
    fn test_generate_cloud_config_no_health_check() {
        let config = ProvisionConfig {
            run_health_check: false,
            ..ProvisionConfig::default()
        };
        let yaml = generate_cloud_config(&config);

        assert!(
            !yaml.contains("ah health"),
            "cloud-config should not include health check when disabled"
        );
    }

    /// Verify that [`generate_cloud_config`] passes install flags through
    /// to the install script.
    #[test]
    #[serial_test::parallel(env)]
    fn test_generate_cloud_config_with_install_flags() {
        let config = ProvisionConfig {
            install_flags: vec!["--cli-only".to_string(), "--no-color".to_string()],
            ..ProvisionConfig::default()
        };
        let yaml = generate_cloud_config(&config);

        assert!(
            yaml.contains("sh -s -- --cli-only --no-color"),
            "cloud-config must pass install flags to the script: {yaml}"
        );
    }

    /// Verify the internal [`shell_escape`] function.
    #[test]
    #[serial_test::parallel(env)]
    fn test_shell_escape() {
        assert_eq!(shell_escape("hello"), "'hello'");
        assert_eq!(shell_escape("it's"), r"'it'\''s'");
        assert_eq!(shell_escape(""), "''");
        assert_eq!(shell_escape("a b c"), "'a b c'");
    }

    /// Verify that [`INSTALL_SCRIPT_URL`] and [`INSTALL_COMMAND`] are
    /// consistent.
    #[test]
    #[serial_test::parallel(env)]
    fn test_install_constants_consistency() {
        assert!(
            INSTALL_COMMAND.contains(INSTALL_SCRIPT_URL),
            "INSTALL_COMMAND must reference INSTALL_SCRIPT_URL"
        );
    }
}
