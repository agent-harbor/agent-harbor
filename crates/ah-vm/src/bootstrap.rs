// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! REST access point bootstrap for virtual machines.
//!
//! This module manages the lifecycle of the Agent Harbor REST access point
//! inside a VM. It starts the `ah webui` server as a background daemon,
//! waits for it to become ready, exposes the REST API port to the host
//! (via direct access or SSH tunnel), and optionally runs the
//! `ah health --self-test` diagnostic to verify the installation.
//!
//! ## Architecture
//!
//! The access point inside the VM uses the same `StartingPointProvider` +
//! `FsSnapshotProvider` stack as on bare metal. No `RemoteStartingPointProvider`
//! is needed because the VM is self-contained -- all state lives on the VM's
//! local filesystem (ZFS, Btrfs, or AgentFS).
//!
//! The REST server must bind to `0.0.0.0` inside the VM (not `127.0.0.1`) so
//! the host can reach it either directly (if the VM has a routable IP) or via
//! an SSH tunnel. The host then creates tasks by calling this REST API.
//!
//! ## VmOrchestrator Agnostic
//!
//! All functions in this module take `&dyn VmOrchestrator`, so they work with
//! any backend (Lima, QEMU/KVM, Hyper-V, VirtualBox, etc.) without
//! modification.
//!
//! ## Bootstrap Flow
//!
//! 1. Start `ah webui --host 0.0.0.0 --port <port>` in detached mode inside
//!    the VM via [`VmOrchestrator::exec`].
//! 2. Poll the VM's REST health endpoint (`/api/v1/healthz`) until it
//!    responds or the startup timeout expires.
//! 3. Resolve the host-side access URL -- either direct (using the SSH
//!    endpoint's host and the access point port) or tunneled (via an SSH
//!    local-port-forward from a host port to the VM's access point port).
//! 4. Optionally run `ah health --self-test --json` inside the VM to verify
//!    the full installation.
//! 5. Return a [`VmBootstrapResult`] with the access URL, health check
//!    result, and any warnings.
//!
//! ## Entrypoint Script
//!
//! [`generate_vm_bootstrap_script`] produces a POSIX shell script that can be
//! included in a cloud-init `runcmd` section, a provisioning script, or any
//! other first-boot automation. It performs the same bootstrap flow as the
//! programmatic API.
//!
//! ## References
//!
//! - Devcontainer bootstrap (analogous pattern):
//!   [`ah_devcontainer::bootstrap`](https://github.com/agent-harbor/agent-harbor/blob/main/crates/ah-devcontainer/src/bootstrap.rs)
//! - VM Orchestration spec:
//!   [VM-Orchestration-Overview.md](https://github.com/agent-harbor/agent-harbor/blob/main/specs/Public/VM-Orchestration/VM-Orchestration-Overview.md)
//! - Session Starting Points spec:
//!   [Session-Starting-Points.status.org](https://github.com/agent-harbor/agent-harbor/blob/main/specs/Public/Session-Starting-Points.status.org)

use std::collections::HashMap;
use std::process::Command;
use std::time::{Duration, Instant};

use tracing::{debug, info, warn};

use crate::{ExecOptions, VmError, VmId, VmOrchestrator};

// ---------------------------------------------------------------------------
// Constants
// ---------------------------------------------------------------------------

/// Default port for the Agent Harbor REST access point inside VMs.
///
/// This matches the default used in the devcontainer bootstrap module and the
/// reference configurations.
pub const DEFAULT_ACCESS_POINT_PORT: u16 = 9080;

/// Default timeout for waiting for the access point to become ready.
///
/// VMs typically take longer to start services than containers, so we use
/// a longer default than the devcontainer bootstrap (30s vs 30s here, but
/// the VM itself may take additional time to boot).
const DEFAULT_STARTUP_TIMEOUT: Duration = Duration::from_secs(60);

/// Interval between readiness poll attempts.
///
/// We use 1-second intervals (vs 500ms for devcontainers) because the
/// overhead of SSH-based exec in a VM is higher than docker exec.
const POLL_INTERVAL: Duration = Duration::from_secs(1);

/// Initial delay after launching the background daemon before starting
/// to poll for readiness. Gives the process time to initialize.
const INITIAL_DELAY: Duration = Duration::from_millis(500);

/// Health endpoint path on the REST server.
///
/// This must match the route registered by the `ah webui` server.
/// See [`ah_rest_server::handlers::health::health_check`] for the server side.
const HEALTH_ENDPOINT: &str = "/api/v1/healthz";

// ---------------------------------------------------------------------------
// Configuration
// ---------------------------------------------------------------------------

/// Configuration for bootstrapping the REST access point inside a VM.
///
/// Use [`Default::default()`] for standard settings, or customize individual
/// fields for special environments (non-standard ports, tunneled access, etc.).
#[derive(Debug, Clone)]
pub struct VmBootstrapConfig {
    /// Port for the REST access point inside the VM.
    ///
    /// The server binds to `0.0.0.0:<port>` so the host can reach it via
    /// direct access or an SSH tunnel. Defaults to [`DEFAULT_ACCESS_POINT_PORT`]
    /// (9080).
    pub access_point_port: u16,

    /// Whether to run `ah health --self-test` after the server starts.
    ///
    /// The health check verifies that all installed components (binaries,
    /// FUSE, sandbox, etc.) work correctly inside the VM. Defaults to `true`.
    pub run_health_check: bool,

    /// Timeout for waiting for the access point to become ready.
    ///
    /// After this duration, [`bootstrap_vm_access_point`] returns an error.
    /// Defaults to 60 seconds (longer than the devcontainer default to
    /// account for VM boot overhead).
    pub startup_timeout: Duration,

    /// Host port for SSH tunnel (if using tunnel mode).
    ///
    /// When `Some(port)`, an SSH local-port-forward is established from
    /// `localhost:<port>` on the host to `127.0.0.1:<access_point_port>`
    /// inside the VM. The returned access URL will use this host port.
    ///
    /// When `None`, the access URL is constructed from the VM's SSH
    /// endpoint host and the access point port (direct mode). This works
    /// when the VM has a routable IP address reachable from the host.
    pub tunnel_host_port: Option<u16>,

    /// Additional environment variables for the access point process.
    ///
    /// These are set in the shell environment when launching `ah webui`.
    /// Useful for setting `AH_LOG_LEVEL`, database paths, etc.
    pub env: HashMap<String, String>,
}

impl Default for VmBootstrapConfig {
    fn default() -> Self {
        Self {
            access_point_port: DEFAULT_ACCESS_POINT_PORT,
            run_health_check: true,
            startup_timeout: DEFAULT_STARTUP_TIMEOUT,
            tunnel_host_port: None,
            env: HashMap::new(),
        }
    }
}

impl VmBootstrapConfig {
    /// Validate the configuration for obvious mistakes.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - The access point port is 0 (not a valid explicit port)
    /// - The startup timeout is less than 1 second
    /// - The tunnel host port is 0 when tunnel mode is enabled
    pub fn validate(&self) -> Result<(), VmError> {
        if self.access_point_port == 0 {
            return Err(VmError::OperationFailed(
                "access_point_port must be non-zero; use an explicit port number".to_owned(),
            ));
        }
        if self.startup_timeout < Duration::from_secs(1) {
            return Err(VmError::OperationFailed(format!(
                "startup_timeout must be at least 1 second, got {:?}",
                self.startup_timeout
            )));
        }
        if let Some(tunnel_port) = self.tunnel_host_port {
            if tunnel_port == 0 {
                return Err(VmError::OperationFailed(
                    "tunnel_host_port must be non-zero when tunnel mode is enabled".to_owned(),
                ));
            }
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Result types
// ---------------------------------------------------------------------------

/// Result of a VM bootstrap attempt.
///
/// Contains all information needed by the host to communicate with the
/// REST access point running inside the VM.
#[derive(Debug, Clone)]
pub struct VmBootstrapResult {
    /// Whether the access point started successfully and is reachable.
    pub success: bool,

    /// URL for the host to reach the REST API.
    ///
    /// In tunnel mode, this is `http://127.0.0.1:<tunnel_host_port>`.
    /// In direct mode, this is `http://<vm_ssh_host>:<access_point_port>`.
    pub access_url: String,

    /// Health check result, if [`VmBootstrapConfig::run_health_check`] was `true`.
    pub health_check: Option<VmHealthCheckResult>,

    /// Non-fatal warnings encountered during bootstrap.
    ///
    /// These are issues that did not prevent the access point from starting
    /// but may indicate degraded functionality (e.g., health check subtests
    /// failing).
    pub warnings: Vec<String>,
}

/// Result of running `ah health --self-test` inside the VM.
///
/// The self-test verifies that all installed Agent Harbor components work
/// correctly: binary execution, Node.js availability, FUSE, sandbox, etc.
#[derive(Debug, Clone)]
pub struct VmHealthCheckResult {
    /// Whether the overall self-test passed (exit code 0).
    pub passed: bool,

    /// Human-readable summary message.
    pub message: String,

    /// Detailed output from `ah health --self-test --json`, if available.
    ///
    /// Contains the raw JSON string for programmatic inspection.
    pub details: Option<String>,
}

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// Bootstrap the REST access point inside a running VM.
///
/// Works with any [`VmOrchestrator`] backend (Lima, QEMU, Hyper-V, etc.).
/// The VM must already be created, started, and provisioned with Agent Harbor
/// (i.e., `ah` must be on the guest's `$PATH`).
///
/// # Steps
///
/// 1. Validate the bootstrap configuration.
/// 2. Start `ah webui` as a background daemon inside the VM.
/// 3. Wait for the access point to become ready (poll health endpoint).
/// 4. Resolve the host-side access URL (direct or tunneled).
/// 5. Optionally run `ah health --self-test` inside the VM.
/// 6. Return a [`VmBootstrapResult`] with the access URL and status.
///
/// # Arguments
///
/// * `orchestrator` - Any [`VmOrchestrator`] implementation.
/// * `vm_id` - The identifier of the running VM.
/// * `config` - Bootstrap configuration (port, timeout, tunnel, env, etc.).
///
/// # Errors
///
/// Returns [`VmError`] if:
/// - The configuration is invalid.
/// - The VM is not found or not running.
/// - The `ah webui` process fails to start.
/// - The access point does not become ready within the configured timeout.
/// - The SSH tunnel cannot be established (in tunnel mode).
pub fn bootstrap_vm_access_point(
    orchestrator: &dyn VmOrchestrator,
    vm_id: &VmId,
    config: &VmBootstrapConfig,
) -> Result<VmBootstrapResult, VmError> {
    config.validate()?;

    let mut warnings = Vec::new();

    info!(
        port = config.access_point_port,
        timeout_secs = config.startup_timeout.as_secs(),
        health_check = config.run_health_check,
        tunnel = config.tunnel_host_port.is_some(),
        env_count = config.env.len(),
        "bootstrapping REST access point in VM"
    );

    // Step 1: Start the REST access point as a background process.
    start_access_point(orchestrator, vm_id, config)?;

    // Step 2: Wait for the REST server to become ready.
    wait_for_ready(orchestrator, vm_id, config)?;

    info!(
        port = config.access_point_port,
        "REST access point is ready inside VM"
    );

    // Step 3: Determine the host-side access URL.
    let access_url = resolve_access_url(orchestrator, vm_id, config)?;

    // Step 4: Optionally run the health check.
    let health_check = if config.run_health_check {
        match run_health_check(orchestrator, vm_id) {
            Ok(result) => {
                if !result.passed {
                    warn!(
                        message = %result.message,
                        "health check reported failures, but REST access point is running"
                    );
                    warnings.push(format!("health check warning: {}", result.message));
                } else {
                    info!(message = %result.message, "health check passed");
                }
                Some(result)
            }
            Err(e) => {
                // Health check failure is non-fatal: the REST server may still
                // be functional even if some subtests fail (e.g. FUSE not available).
                warn!(error = %e, "health check failed to execute");
                warnings.push(format!("health check could not be executed: {e}"));
                Some(VmHealthCheckResult {
                    passed: false,
                    message: format!("health check execution error: {e}"),
                    details: None,
                })
            }
        }
    } else {
        None
    };

    Ok(VmBootstrapResult {
        success: true,
        access_url,
        health_check,
        warnings,
    })
}

/// Generate a provisioning script that auto-starts the REST access point.
///
/// This script is designed to be included in a cloud-init `runcmd` section,
/// appended to a provisioning script, or executed as a standalone script
/// after Agent Harbor is installed. It:
///
/// 1. Exports any configured environment variables.
/// 2. Starts the access point daemon in the background (bound to `0.0.0.0`).
/// 3. Waits for the health endpoint to respond.
/// 4. Prints a status message.
///
/// The generated script is POSIX-compatible (`#!/bin/sh`) and uses only
/// utilities commonly available in Linux base images (`wget` or `curl`).
///
/// # Arguments
///
/// * `config` - Bootstrap configuration specifying the port, timeout, and
///   environment variables.
///
/// # Returns
///
/// The script content as a string. Write it to a file and execute with `sh`,
/// or inline it in a cloud-init configuration.
///
/// # Example
///
/// ```rust
/// use ah_vm::bootstrap::{VmBootstrapConfig, generate_vm_bootstrap_script};
///
/// let config = VmBootstrapConfig::default();
/// let script = generate_vm_bootstrap_script(&config);
/// assert!(script.contains("ah webui"));
/// ```
pub fn generate_vm_bootstrap_script(config: &VmBootstrapConfig) -> String {
    let port = config.access_point_port;
    let timeout_secs = config.startup_timeout.as_secs();

    // Build environment variable export lines.
    let mut env_exports = String::new();
    for (key, value) in &config.env {
        // Shell-escape the value by replacing single quotes with the
        // standard '\'' escape sequence.
        let escaped = value.replace('\'', "'\\''");
        env_exports.push_str(&format!("export {key}='{escaped}'\n"));
    }

    format!(
        r#"#!/bin/sh
# Agent Harbor REST access point bootstrap script for VMs.
# Generated by ah-vm bootstrap module.
#
# This script starts the REST access point as a background daemon and waits
# for it to become ready. It is designed to be executed after Agent Harbor
# has been installed inside the VM (via the standard install script or
# manual installation).
#
# The access point binds to 0.0.0.0 so the host can reach it via direct
# access or an SSH tunnel.

set -e

{env_exports}
# Start the REST access point in the background.
# Bind to 0.0.0.0 so the host can reach the API via the network.
nohup ah webui --host 0.0.0.0 --port {port} > /tmp/ah-webui.log 2>&1 &
AH_PID=$!

echo "Started ah webui (PID $AH_PID) on port {port}"

# Wait for the health endpoint to respond.
ELAPSED=0
TIMEOUT={timeout_secs}
HEALTH_URL="http://127.0.0.1:{port}{HEALTH_ENDPOINT}"

while [ "$ELAPSED" -lt "$TIMEOUT" ]; do
    # Try wget first (Alpine), then curl (Ubuntu/Debian/Fedora).
    if wget -q -O /dev/null --timeout=2 "$HEALTH_URL" 2>/dev/null; then
        echo "REST access point is ready on port {port}"
        exit 0
    elif curl -sf --connect-timeout 2 "$HEALTH_URL" > /dev/null 2>&1; then
        echo "REST access point is ready on port {port}"
        exit 0
    fi
    sleep 1
    ELAPSED=$((ELAPSED + 1))
done

echo "WARNING: REST access point did not become ready within ${{TIMEOUT}}s"
echo "Check /tmp/ah-webui.log for details"
exit 1
"#
    )
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Start the REST access point as a background process inside the VM.
///
/// Runs `ah webui --host 0.0.0.0 --port <port>` in detached mode using
/// `nohup` and shell background syntax. The server must bind to `0.0.0.0`
/// (not `127.0.0.1`) so the host can reach it via the network.
///
/// Environment variables from the config are set via the `env` command prefix
/// in the shell command.
fn start_access_point(
    orchestrator: &dyn VmOrchestrator,
    vm_id: &VmId,
    config: &VmBootstrapConfig,
) -> Result<(), VmError> {
    // Build the environment variable prefix for the command.
    let mut env_prefix = String::new();
    for (key, value) in &config.env {
        // Use single-quote escaping for safety. Replace single quotes in
        // values with the '\'' escape sequence.
        let escaped_value = value.replace('\'', "'\\''");
        env_prefix.push_str(&format!("{key}='{escaped_value}' "));
    }

    let port = config.access_point_port;
    let cmd = format!(
        "nohup {env_prefix}ah webui --host 0.0.0.0 --port {port} \
         > /tmp/ah-webui.log 2>&1 &"
    );

    debug!(cmd = %cmd, "starting REST access point in VM background");

    let result = orchestrator.exec(vm_id, &["sh", "-c", &cmd], &ExecOptions::default())?;

    if result.exit_code != 0 {
        let stderr = String::from_utf8_lossy(&result.stderr);
        // Non-zero exit from `sh -c "nohup ... &"` is unusual but not
        // necessarily fatal (the background process may still start).
        warn!(
            exit_code = result.exit_code,
            stderr = %stderr.trim(),
            "background launch returned non-zero exit code"
        );
    }

    // Give the background process a moment to initialize before we start
    // polling for readiness.
    std::thread::sleep(INITIAL_DELAY);

    Ok(())
}

/// Wait for the REST access point to become ready by polling the health
/// endpoint inside the VM.
///
/// We execute the health check inside the VM (using `wget` or `curl`) rather
/// than from the host because the host-side access path (direct or tunnel)
/// may not be established yet. The `wget`/`curl` fallback ensures
/// compatibility with any Linux base image.
fn wait_for_ready(
    orchestrator: &dyn VmOrchestrator,
    vm_id: &VmId,
    config: &VmBootstrapConfig,
) -> Result<(), VmError> {
    let deadline = Instant::now() + config.startup_timeout;
    let port = config.access_point_port;
    let health_url = format!("http://127.0.0.1:{port}{HEALTH_ENDPOINT}");

    info!(
        url = %health_url,
        timeout_secs = config.startup_timeout.as_secs(),
        "waiting for REST access point to become ready inside VM"
    );

    let mut attempts = 0u32;
    loop {
        attempts += 1;

        // Try to reach the health endpoint using wget (widely available on
        // Alpine and most base images) or curl as a fallback.
        let check_cmd = format!(
            "wget -q -O /dev/null --timeout=2 '{health_url}' 2>/dev/null || \
             curl -sf --connect-timeout 2 '{health_url}' > /dev/null 2>&1"
        );

        let result = orchestrator.exec(vm_id, &["sh", "-c", &check_cmd], &ExecOptions::default());

        match result {
            Ok(ref r) if r.exit_code == 0 => {
                debug!(attempts, "REST access point is ready inside VM");
                return Ok(());
            }
            Ok(ref r) => {
                debug!(
                    attempts,
                    exit_code = r.exit_code,
                    "health endpoint not ready yet"
                );
            }
            Err(ref e) => {
                debug!(attempts, error = %e, "exec failed during readiness poll");
            }
        }

        if Instant::now() >= deadline {
            // Try to capture the server log for diagnostic purposes.
            let log_output = orchestrator.exec(
                vm_id,
                &["sh", "-c", "tail -20 /tmp/ah-webui.log 2>/dev/null"],
                &ExecOptions::default(),
            );
            let log_tail = log_output
                .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
                .unwrap_or_default();

            warn!(
                attempts,
                timeout_secs = config.startup_timeout.as_secs(),
                log_tail = %log_tail.trim(),
                "REST access point did not become ready in time"
            );

            return Err(VmError::Timeout);
        }

        std::thread::sleep(POLL_INTERVAL);
    }
}

/// Resolve the host-side access URL for the REST API.
///
/// In tunnel mode ([`VmBootstrapConfig::tunnel_host_port`] is `Some`), this
/// function establishes an SSH local-port-forward from the host to the VM
/// and returns `http://127.0.0.1:<tunnel_port>`.
///
/// In direct mode ([`VmBootstrapConfig::tunnel_host_port`] is `None`), this
/// function uses the VM's SSH endpoint host and the access point port to
/// construct `http://<host>:<port>`.
fn resolve_access_url(
    orchestrator: &dyn VmOrchestrator,
    vm_id: &VmId,
    config: &VmBootstrapConfig,
) -> Result<String, VmError> {
    if let Some(tunnel_port) = config.tunnel_host_port {
        // Tunnel mode: establish SSH port-forward and use localhost.
        setup_ssh_tunnel(orchestrator, vm_id, tunnel_port, config.access_point_port)?;
        let url = format!("http://127.0.0.1:{tunnel_port}");
        info!(url = %url, "using SSH tunnel for REST access");
        Ok(url)
    } else {
        // Direct mode: use the VM's SSH endpoint host with the access point port.
        let ssh = orchestrator.ssh_endpoint(vm_id)?;
        let url = format!("http://{}:{}", ssh.host, config.access_point_port);
        info!(url = %url, "using direct access for REST API");
        Ok(url)
    }
}

/// Set up an SSH local-port-forward from `host_port` on the host to
/// `vm_port` inside the VM.
///
/// This launches an `ssh` process in the background with the `-fNL` flags:
/// - `-f`: go to background after authentication
/// - `-N`: do not execute a remote command
/// - `-L`: local port forwarding
///
/// The SSH connection parameters (host, port, user, identity file) are
/// obtained from the orchestrator's [`VmOrchestrator::ssh_endpoint`].
///
/// # Errors
///
/// Returns [`VmError::SshFailed`] if the SSH tunnel cannot be established.
fn setup_ssh_tunnel(
    orchestrator: &dyn VmOrchestrator,
    vm_id: &VmId,
    host_port: u16,
    vm_port: u16,
) -> Result<(), VmError> {
    let ssh = orchestrator.ssh_endpoint(vm_id)?;

    let forward_spec = format!("{host_port}:127.0.0.1:{vm_port}");

    let mut cmd = Command::new("ssh");
    cmd.arg("-fNL")
        .arg(&forward_spec)
        .arg("-p")
        .arg(ssh.port.to_string())
        // Disable strict host key checking for automated use.
        // This is acceptable because VMs are ephemeral and the SSH
        // endpoint is typically on localhost or a private network.
        .arg("-o")
        .arg("StrictHostKeyChecking=no")
        .arg("-o")
        .arg("UserKnownHostsFile=/dev/null")
        // Suppress the "Warning: Permanently added..." message.
        .arg("-o")
        .arg("LogLevel=ERROR");

    if let Some(ref identity_file) = ssh.identity_file {
        cmd.arg("-i").arg(identity_file);
    }

    cmd.arg(format!("{}@{}", ssh.user, ssh.host));

    info!(
        forward = %forward_spec,
        ssh_host = %ssh.host,
        ssh_port = ssh.port,
        "establishing SSH tunnel for REST access"
    );

    let output = cmd
        .output()
        .map_err(|e| VmError::SshFailed(format!("failed to spawn ssh tunnel: {e}")))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(VmError::SshFailed(format!(
            "SSH tunnel setup failed (exit {}): {}",
            output.status.code().unwrap_or(-1),
            stderr.trim()
        )));
    }

    debug!("SSH tunnel established successfully");
    Ok(())
}

/// Run `ah health --self-test --json` inside the VM and parse the result.
///
/// The self-test verifies that all installed Agent Harbor components work
/// correctly. The JSON output is preserved in [`VmHealthCheckResult::details`]
/// for debugging.
///
/// A non-zero exit code from the health check is NOT an error -- it is
/// reflected in [`VmHealthCheckResult::passed`]. Only transport failures
/// (e.g., SSH connection lost) produce errors.
fn run_health_check(
    orchestrator: &dyn VmOrchestrator,
    vm_id: &VmId,
) -> Result<VmHealthCheckResult, VmError> {
    info!("running health check inside VM");

    let result = orchestrator.exec(
        vm_id,
        &["ah", "health", "--self-test", "--json"],
        &ExecOptions::default(),
    )?;

    let stdout = String::from_utf8_lossy(&result.stdout);
    let stderr = String::from_utf8_lossy(&result.stderr);

    debug!(
        exit_code = result.exit_code,
        stdout_len = stdout.len(),
        stderr_len = stderr.len(),
        "health check completed inside VM"
    );

    let passed = result.exit_code == 0;

    // Construct a human-readable summary message.
    let message = if passed {
        "all self-test checks passed".to_string()
    } else {
        format!("self-test failed (exit code {})", result.exit_code)
    };

    // Preserve whichever output stream has content for diagnostics.
    let details = if stdout.trim().is_empty() {
        if !stderr.trim().is_empty() {
            Some(stderr.trim().to_string())
        } else {
            None
        }
    } else {
        Some(stdout.trim().to_string())
    };

    Ok(VmHealthCheckResult {
        passed,
        message,
        details,
    })
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    /// Verify that the default bootstrap config has the expected values.
    #[test]
    fn test_vm_bootstrap_config_defaults() {
        let config = VmBootstrapConfig::default();
        assert_eq!(config.access_point_port, DEFAULT_ACCESS_POINT_PORT);
        assert!(config.run_health_check);
        assert_eq!(config.startup_timeout, DEFAULT_STARTUP_TIMEOUT);
        assert!(config.tunnel_host_port.is_none());
        assert!(config.env.is_empty());
    }

    /// Verify that the default config passes validation.
    #[test]
    fn test_vm_bootstrap_config_default_validates() {
        let config = VmBootstrapConfig::default();
        config.validate().expect("default config should be valid");
    }

    /// Verify that a zero port is rejected.
    #[test]
    fn test_vm_bootstrap_config_zero_port_rejected() {
        let config = VmBootstrapConfig {
            access_point_port: 0,
            ..Default::default()
        };
        let result = config.validate();
        assert!(result.is_err());
        assert!(
            result.unwrap_err().to_string().contains("non-zero"),
            "error should mention non-zero port"
        );
    }

    /// Verify that a sub-second timeout is rejected.
    #[test]
    fn test_vm_bootstrap_config_short_timeout_rejected() {
        let config = VmBootstrapConfig {
            startup_timeout: Duration::from_millis(500),
            ..Default::default()
        };
        let result = config.validate();
        assert!(result.is_err());
        assert!(
            result.unwrap_err().to_string().contains("at least 1 second"),
            "error should mention minimum timeout"
        );
    }

    /// Verify that a 1-second timeout is accepted (boundary condition).
    #[test]
    fn test_vm_bootstrap_config_one_second_timeout_accepted() {
        let config = VmBootstrapConfig {
            startup_timeout: Duration::from_secs(1),
            ..Default::default()
        };
        config.validate().expect("1-second timeout should be valid");
    }

    /// Verify that a zero tunnel host port is rejected.
    #[test]
    fn test_vm_bootstrap_config_zero_tunnel_port_rejected() {
        let config = VmBootstrapConfig {
            tunnel_host_port: Some(0),
            ..Default::default()
        };
        let result = config.validate();
        assert!(result.is_err());
        assert!(
            result.unwrap_err().to_string().contains("tunnel_host_port"),
            "error should mention tunnel_host_port"
        );
    }

    /// Verify that a valid tunnel host port is accepted.
    #[test]
    fn test_vm_bootstrap_config_valid_tunnel_port_accepted() {
        let config = VmBootstrapConfig {
            tunnel_host_port: Some(19080),
            ..Default::default()
        };
        config.validate().expect("valid tunnel port should be accepted");
    }

    /// Verify that the generated bootstrap script contains the expected
    /// command and is syntactically valid POSIX shell.
    #[test]
    fn test_generate_vm_bootstrap_script_default() {
        let config = VmBootstrapConfig::default();
        let script = generate_vm_bootstrap_script(&config);

        // Must contain the ah webui command with the correct flags.
        assert!(
            script.contains("ah webui --host 0.0.0.0 --port 9080"),
            "script must contain the correct ah webui command"
        );

        // Must contain the health endpoint URL.
        assert!(
            script.contains(HEALTH_ENDPOINT),
            "script must poll the health endpoint"
        );

        // Must be a proper shell script.
        assert!(
            script.starts_with("#!/bin/sh"),
            "script must have a shebang line"
        );

        // Must contain the timeout value.
        assert!(
            script.contains("TIMEOUT=60"),
            "script must use the configured timeout"
        );

        // Must mention the log file location.
        assert!(
            script.contains("/tmp/ah-webui.log"),
            "script must reference the log file"
        );
    }

    /// Verify that custom ports are reflected in the generated script.
    #[test]
    fn test_generate_vm_bootstrap_script_custom_port() {
        let config = VmBootstrapConfig {
            access_point_port: 8080,
            startup_timeout: Duration::from_secs(120),
            ..Default::default()
        };
        let script = generate_vm_bootstrap_script(&config);

        assert!(
            script.contains("--port 8080"),
            "script must use the custom port"
        );
        assert!(
            script.contains("TIMEOUT=120"),
            "script must use the custom timeout"
        );
    }

    /// Verify that environment variables are exported in the generated script.
    #[test]
    fn test_generate_vm_bootstrap_script_env_vars() {
        let mut env = HashMap::new();
        env.insert("AH_LOG_LEVEL".to_string(), "debug".to_string());
        env.insert("CUSTOM_VAR".to_string(), "value with spaces".to_string());

        let config = VmBootstrapConfig {
            env,
            ..Default::default()
        };
        let script = generate_vm_bootstrap_script(&config);

        assert!(
            script.contains("export AH_LOG_LEVEL='debug'"),
            "script must export AH_LOG_LEVEL"
        );
        assert!(
            script.contains("export CUSTOM_VAR='value with spaces'"),
            "script must export CUSTOM_VAR with spaces preserved"
        );
    }

    /// Verify that single quotes in env values are properly escaped.
    #[test]
    fn test_generate_vm_bootstrap_script_env_quote_escaping() {
        let mut env = HashMap::new();
        env.insert("TRICKY".to_string(), "it's a test".to_string());

        let config = VmBootstrapConfig {
            env,
            ..Default::default()
        };
        let script = generate_vm_bootstrap_script(&config);

        // The single quote in "it's" should be escaped as '\''.
        assert!(
            script.contains("it'\\''s a test"),
            "single quotes in env values must be escaped"
        );
    }

    /// Verify VmBootstrapResult struct fields are accessible.
    #[test]
    fn test_vm_bootstrap_result_construction() {
        let result = VmBootstrapResult {
            success: true,
            access_url: "http://127.0.0.1:9080".to_string(),
            health_check: Some(VmHealthCheckResult {
                passed: true,
                message: "all checks passed".to_string(),
                details: None,
            }),
            warnings: vec![],
        };

        assert!(result.success);
        assert_eq!(result.access_url, "http://127.0.0.1:9080");
        assert!(result.health_check.as_ref().unwrap().passed);
        assert!(result.warnings.is_empty());
    }

    /// Verify the VmHealthCheckResult struct for a failure case.
    #[test]
    fn test_vm_health_check_result_failure() {
        let result = VmHealthCheckResult {
            passed: false,
            message: "self-test failed (exit code 1)".to_string(),
            details: Some("{\"passed\": false}".to_string()),
        };

        assert!(!result.passed);
        assert!(result.message.contains("failed"));
        assert!(result.details.is_some());
    }
}
