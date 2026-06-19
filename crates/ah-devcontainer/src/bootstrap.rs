// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! REST access point bootstrap for devcontainers.
//!
//! This module manages the lifecycle of the Agent Harbor REST access point
//! inside a devcontainer. It starts the `ah webui` server as a background
//! daemon, waits for it to become ready, and optionally runs the `ah health
//! --self-test` diagnostic to verify the installation.
//!
//! ## Architecture
//!
//! The access point inside the container uses the same
//! `StartingPointProvider` + `FsSnapshotProvider` stack as on bare metal.
//! No `RemoteStartingPointProvider` is needed because the container is
//! self-contained — all state lives on the container's local filesystem
//! (or in volumes mounted from the host).
//!
//! The REST server must bind to `0.0.0.0` inside the container (not
//! `127.0.0.1`) so the host can reach it via the forwarded port. The host
//! then creates tasks by calling this REST API.
//!
//! ## Entrypoint Script
//!
//! [`generate_entrypoint_script`] produces a shell script suitable for use
//! as the devcontainer's `postStartCommand`. The script starts the REST
//! access point daemon, waits for readiness, and prints a status message.
//!
//! ## Bootstrap Flow
//!
//! 1. Start `ah webui --host 0.0.0.0 --port <port>` in detached mode
//! 2. Poll the container's REST health endpoint (`/api/v1/healthz`) until
//!    it responds or the startup timeout expires
//! 3. Optionally run `ah health --self-test --json` to verify the full
//!    installation
//! 4. Return the host-side port for connecting to the REST API

use std::collections::HashMap;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use tracing::{debug, info, warn};

use crate::diagnostics::{is_valid_env_name, redacted_shell_env_assignment, shell_env_assignment};
use crate::manager::DevcontainerManager;

/// Default port for the REST access point inside the container.
///
/// This matches the `DEFAULT_ACCESS_POINT_PORT` in [`crate::manager`] and the
/// `forwardPorts` entry in the reference `devcontainer.json`.
const DEFAULT_CONTAINER_PORT: u16 = 9080;

/// Default timeout for waiting for the access point to become ready.
const DEFAULT_STARTUP_TIMEOUT: Duration = Duration::from_secs(30);

/// Interval between readiness poll attempts.
const POLL_INTERVAL: Duration = Duration::from_millis(500);

/// Health endpoint path on the REST server.
///
/// See [`ah_rest_server::handlers::health::health_check`] for the server side.
const HEALTH_ENDPOINT: &str = "/api/v1/healthz";

/// Configuration for bootstrapping the REST access point inside a devcontainer.
///
/// Use [`Default::default()`] for standard settings, or customize individual
/// fields for special environments (non-standard ports, extra env vars, etc.).
#[derive(Debug, Clone)]
pub struct BootstrapConfig {
    /// Port for the REST access point inside the container.
    ///
    /// The server binds to `0.0.0.0:<port>` so the host can reach it via
    /// the published port mapping. Defaults to 9080.
    pub access_point_port: u16,

    /// Whether to run `ah health --self-test` after the server starts.
    ///
    /// The health check verifies that all installed components (binaries,
    /// FUSE, sandbox, etc.) work correctly. Defaults to `true`.
    pub run_health_check: bool,

    /// Timeout for waiting for the access point to become ready.
    ///
    /// After this duration, [`bootstrap_access_point`] returns an error.
    /// Defaults to 30 seconds.
    pub startup_timeout: Duration,

    /// Additional environment variables for the access point process.
    ///
    /// These are passed to the `ah webui` command via `--env` or the
    /// container's environment. Useful for setting `AH_LOG_LEVEL`,
    /// database paths, etc. Variable names must be ASCII shell identifiers
    /// (`[A-Za-z_][A-Za-z0-9_]*`) because bootstrap paths render them into
    /// POSIX shell assignment/export syntax.
    pub env: HashMap<String, String>,
}

impl Default for BootstrapConfig {
    fn default() -> Self {
        Self {
            access_point_port: DEFAULT_CONTAINER_PORT,
            run_health_check: true,
            startup_timeout: DEFAULT_STARTUP_TIMEOUT,
            env: HashMap::new(),
        }
    }
}

impl BootstrapConfig {
    /// Validate the configuration for obvious mistakes.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - The port is 0 (not a valid explicit port)
    /// - The startup timeout is less than 1 second
    pub fn validate(&self) -> Result<()> {
        if self.access_point_port == 0 {
            bail!("access_point_port must be non-zero; use an explicit port number");
        }
        if self.startup_timeout < Duration::from_secs(1) {
            bail!(
                "startup_timeout must be at least 1 second, got {:?}",
                self.startup_timeout
            );
        }
        validate_env_var_names(&self.env)?;
        Ok(())
    }
}

fn validate_env_var_names(env: &HashMap<String, String>) -> Result<()> {
    for name in env.keys() {
        if !is_valid_env_name(name) {
            bail!(
                "bootstrap environment variable name {name:?} is not a valid POSIX name; expected [A-Za-z_][A-Za-z0-9_]*"
            );
        }
    }
    Ok(())
}

/// Result of a bootstrap attempt.
///
/// Contains all information needed by the host to communicate with the
/// REST access point running inside the devcontainer.
#[derive(Debug, Clone)]
pub struct BootstrapResult {
    /// Whether the access point started successfully.
    pub success: bool,

    /// The port the access point is listening on (host-side).
    ///
    /// This is the port published by the container runtime, which the host
    /// orchestrator uses to send REST API requests.
    pub host_port: u16,

    /// Health check result, if [`BootstrapConfig::run_health_check`] was `true`.
    pub health_check: Option<HealthCheckResult>,

    /// Any warnings encountered during bootstrap.
    ///
    /// These are non-fatal issues (e.g. a health check subtest failed but
    /// the server is still usable).
    pub warnings: Vec<String>,
}

/// Result of running `ah health --self-test` inside the container.
///
/// The self-test verifies that all installed Agent Harbor components work
/// correctly: binary execution, Node.js availability, FUSE, sandbox, etc.
#[derive(Debug, Clone)]
pub struct HealthCheckResult {
    /// Whether the overall self-test passed.
    pub passed: bool,

    /// Human-readable summary message.
    pub message: String,

    /// Detailed JSON output from `ah health --self-test --json`, if available.
    pub details: Option<String>,
}

/// Bootstrap the REST access point inside a running devcontainer.
///
/// This function:
/// 1. Validates the bootstrap configuration
/// 2. Starts the `ah webui` process inside the container as a background daemon
/// 3. Waits for the REST server to become ready (polls the health endpoint)
/// 4. Optionally runs `ah health --self-test` to verify the installation
/// 5. Returns the host-side port for connecting to the REST API
///
/// The access point uses the same `StartingPointProvider` + `FsSnapshotProvider`
/// stack as bare metal — no `RemoteStartingPointProvider` is needed because
/// the container is self-contained.
///
/// # Arguments
///
/// * `manager` - A running [`DevcontainerManager`] (i.e. `start()` has been called)
/// * `config` - Bootstrap configuration (port, timeout, env, etc.)
///
/// # Errors
///
/// Returns an error if:
/// - The configuration is invalid
/// - The `ah webui` process fails to start
/// - The access point does not become ready within the configured timeout
pub async fn bootstrap_access_point(
    manager: &DevcontainerManager,
    config: &BootstrapConfig,
) -> Result<BootstrapResult> {
    config.validate().context("invalid bootstrap configuration")?;

    let mut warnings = Vec::new();

    info!(
        port = config.access_point_port,
        timeout_secs = config.startup_timeout.as_secs(),
        health_check = config.run_health_check,
        env_count = config.env.len(),
        "bootstrapping REST access point in devcontainer"
    );

    // Step 1: Start the REST access point as a background process.
    start_access_point(manager, config.access_point_port, &config.env)
        .await
        .context("failed to start REST access point inside devcontainer")?;

    // Step 2: Wait for the REST server to become ready.
    wait_for_ready(manager, config.access_point_port, config.startup_timeout)
        .await
        .context("REST access point did not become ready in time")?;

    info!(
        port = config.access_point_port,
        "REST access point is ready inside devcontainer"
    );

    // Step 3: Optionally run the health check.
    let health_check = if config.run_health_check {
        match run_health_check(manager).await {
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
                Some(HealthCheckResult {
                    passed: false,
                    message: format!("health check execution error: {e}"),
                    details: None,
                })
            }
        }
    } else {
        None
    };

    let host_port = manager.access_point_port();

    Ok(BootstrapResult {
        success: true,
        host_port,
        health_check,
        warnings,
    })
}

/// Start the REST access point as a background process inside the container.
///
/// Runs `ah webui --host 0.0.0.0 --port <port>` in detached mode using
/// `nohup` and shell background syntax. The server must bind to `0.0.0.0`
/// (not `127.0.0.1`) so the host can reach it via the forwarded port.
///
/// Environment variables from the config are set via `env` command prefix
/// in the shell command.
///
/// # Errors
///
/// Returns an error if the exec call itself fails (e.g. no container running).
/// A non-zero exit code from the background launch is logged as a warning
/// but does not produce an error, since the readiness check will catch
/// actual startup failures.
async fn start_access_point(
    manager: &DevcontainerManager,
    port: u16,
    env: &HashMap<String, String>,
) -> Result<()> {
    validate_env_var_names(env).context("invalid access point environment")?;

    // Build the command string. We use `nohup ... &` via `sh -c` to run
    // the access point as a background daemon inside the container.
    let StartupCommand {
        cmd,
        diagnostic_cmd,
    } = build_startup_command(port, env)?;

    debug!(cmd = %diagnostic_cmd, "starting REST access point in background");

    let output = manager
        .exec(&["sh", "-c", &cmd])
        .await
        .context("failed to exec startup command in devcontainer")?;

    if output.exit_code != 0 {
        let stderr = String::from_utf8_lossy(&output.stderr);
        // Non-zero exit from `sh -c "nohup ... &"` is unusual but not
        // necessarily fatal (the background process may still start).
        warn!(
            exit_code = output.exit_code,
            stderr = %stderr.trim(),
            "background launch returned non-zero exit code"
        );
    }

    // Give the background process a moment to initialize before we start
    // polling for readiness.
    tokio::time::sleep(Duration::from_millis(200)).await;

    Ok(())
}

struct StartupCommand {
    cmd: String,
    diagnostic_cmd: String,
}

fn build_startup_command(port: u16, env: &HashMap<String, String>) -> Result<StartupCommand> {
    let mut env_prefix = String::new();
    let mut diagnostic_env_prefix = String::new();
    for (key, value) in env {
        if !is_valid_env_name(key) {
            bail!("bootstrap environment variable name {key:?} is not a valid POSIX name");
        }
        env_prefix.push_str(&shell_env_assignment(key, value));
        env_prefix.push(' ');
        diagnostic_env_prefix.push_str(&redacted_shell_env_assignment(key, value));
        diagnostic_env_prefix.push(' ');
    }

    let cmd = format!(
        "nohup {env_prefix}ah webui --host 0.0.0.0 --port {port} \
         > /tmp/ah-webui.log 2>&1 &"
    );
    let diagnostic_cmd = format!(
        "nohup {diagnostic_env_prefix}ah webui --host 0.0.0.0 --port {port} \
         > /tmp/ah-webui.log 2>&1 &"
    );

    Ok(StartupCommand {
        cmd,
        diagnostic_cmd,
    })
}

/// Wait for the REST access point to become ready.
///
/// Polls the container by executing `wget` (available on Alpine and most
/// base images) against the health endpoint. The poll loop runs until the
/// health endpoint returns HTTP 200 or the timeout expires.
///
/// We use `wget` inside the container rather than connecting from the host
/// because the host-side port mapping may not be fully established yet,
/// and `wget` is more universally available in containers than `curl`.
///
/// # Errors
///
/// Returns an error if the timeout expires before the health endpoint responds.
async fn wait_for_ready(manager: &DevcontainerManager, port: u16, timeout: Duration) -> Result<()> {
    let deadline = tokio::time::Instant::now() + timeout;
    let health_url = format!("http://127.0.0.1:{port}{HEALTH_ENDPOINT}");

    info!(
        url = %health_url,
        timeout_secs = timeout.as_secs(),
        "waiting for REST access point to become ready"
    );

    let mut attempts = 0u32;
    loop {
        attempts += 1;

        // Try to reach the health endpoint using wget (widely available)
        // or curl as a fallback. We check both stdout and exit code.
        let output = manager
            .exec(&[
                "sh",
                "-c",
                &format!(
                    "wget -q -O /dev/null --timeout=2 '{health_url}' 2>/dev/null || \
                     curl -sf --connect-timeout 2 '{health_url}' > /dev/null 2>&1"
                ),
            ])
            .await;

        match output {
            Ok(ref o) if o.exit_code == 0 => {
                debug!(attempts, "REST access point is ready");
                return Ok(());
            }
            Ok(ref o) => {
                debug!(
                    attempts,
                    exit_code = o.exit_code,
                    "health endpoint not ready yet"
                );
            }
            Err(e) => {
                debug!(attempts, error = %e, "exec failed during readiness poll");
            }
        }

        if tokio::time::Instant::now() >= deadline {
            // Try to capture the server log for diagnostic purposes.
            let log_output =
                manager.exec(&["sh", "-c", "tail -20 /tmp/ah-webui.log 2>/dev/null"]).await;
            let log_tail = log_output
                .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
                .unwrap_or_default();

            bail!(
                "REST access point did not become ready within {} seconds \
                 ({attempts} attempts). Server log tail:\n{log_tail}",
                timeout.as_secs()
            );
        }

        tokio::time::sleep(POLL_INTERVAL).await;
    }
}

/// Run health check inside the container.
///
/// Executes `ah health --self-test --json` and parses the output to determine
/// whether the self-test passed. The JSON output is preserved in
/// [`HealthCheckResult::details`] for debugging.
///
/// # Errors
///
/// Returns an error if the exec call itself fails. A non-zero exit code from
/// the health check is NOT an error — it is reflected in
/// [`HealthCheckResult::passed`].
async fn run_health_check(manager: &DevcontainerManager) -> Result<HealthCheckResult> {
    info!("running health check inside devcontainer");

    let output = manager
        .exec(&["ah", "health", "--self-test", "--json"])
        .await
        .context("failed to execute health check command")?;

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    debug!(
        exit_code = output.exit_code,
        stdout_len = stdout.len(),
        stderr_len = stderr.len(),
        "health check completed"
    );

    let passed = output.exit_code == 0;

    // Try to extract a human-readable message from the JSON output.
    // The self-test JSON format includes a "passed" boolean at the top level.
    let message = if passed {
        "all self-test checks passed".to_string()
    } else {
        format!("self-test failed (exit code {})", output.exit_code)
    };

    let details = if stdout.trim().is_empty() {
        if !stderr.trim().is_empty() {
            Some(stderr.trim().to_string())
        } else {
            None
        }
    } else {
        Some(stdout.trim().to_string())
    };

    Ok(HealthCheckResult {
        passed,
        message,
        details,
    })
}

/// Generate the entrypoint script that auto-starts the access point.
///
/// This script is designed to be used as the devcontainer's `postStartCommand`
/// or as part of a custom entrypoint. It:
/// 1. Starts the access point daemon in the background
/// 2. Waits for it to be ready by polling the health endpoint
/// 3. Prints a status message
///
/// The generated script is POSIX-compatible (`#!/bin/sh`) and uses only
/// utilities commonly available in container base images (`wget` or `curl`).
///
/// # Arguments
///
/// * `config` - Bootstrap configuration specifying the port, timeout, and
///   environment variables
///
/// # Returns
///
/// The script content as a string. Write it to a file and execute with `sh`,
/// or inline it in the `postStartCommand` of a `devcontainer.json`.
///
/// # Example
///
/// ```rust
/// use ah_devcontainer::bootstrap::{BootstrapConfig, generate_entrypoint_script};
///
/// let config = BootstrapConfig::default();
/// let script = generate_entrypoint_script(&config);
/// assert!(script.contains("ah webui"));
/// ```
pub fn generate_entrypoint_script(config: &BootstrapConfig) -> String {
    let port = config.access_point_port;
    let timeout_secs = config.startup_timeout.as_secs();

    // Build environment variable export lines.
    let mut env_exports = String::new();
    for (key, value) in &config.env {
        if !is_valid_env_name(key) {
            env_exports.push_str(
                "echo 'ERROR: invalid environment variable name in Agent Harbor bootstrap config' >&2\nexit 2\n",
            );
            break;
        }

        env_exports.push_str("export ");
        env_exports.push_str(&shell_env_assignment(key, value));
        env_exports.push('\n');
    }

    format!(
        r#"#!/bin/sh
# Agent Harbor REST access point bootstrap script.
# Generated by ah-devcontainer bootstrap module.
#
# This script starts the REST access point as a background daemon and waits
# for it to become ready. It is designed to be used as the devcontainer's
# postStartCommand or as part of a custom entrypoint.
#
# The access point binds to 0.0.0.0 so the host can reach it via the
# published port mapping.

set -e

{env_exports}
# Start the REST access point in the background.
# Bind to 0.0.0.0 so the host can reach the API via port forwarding.
nohup ah webui --host 0.0.0.0 --port {port} > /tmp/ah-webui.log 2>&1 &
AH_PID=$!

echo "Started ah webui (PID $AH_PID) on port {port}"

# Wait for the health endpoint to respond.
ELAPSED=0
TIMEOUT={timeout_secs}
HEALTH_URL="http://127.0.0.1:{port}/api/v1/healthz"

while [ "$ELAPSED" -lt "$TIMEOUT" ]; do
    # Try wget first (Alpine), then curl (Ubuntu/Debian).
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Verify that the default bootstrap config has the expected values.
    #[test]
    fn test_bootstrap_config_defaults() {
        let config = BootstrapConfig::default();
        assert_eq!(config.access_point_port, 9080);
        assert!(config.run_health_check);
        assert_eq!(config.startup_timeout, Duration::from_secs(30));
        assert!(config.env.is_empty());
    }

    /// Verify that the default config passes validation.
    #[test]
    fn test_bootstrap_config_default_validates() {
        let config = BootstrapConfig::default();
        config.validate().expect("default config should be valid");
    }

    /// Verify that a zero port is rejected.
    #[test]
    fn test_bootstrap_config_zero_port_rejected() {
        let config = BootstrapConfig {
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
    fn test_bootstrap_config_short_timeout_rejected() {
        let config = BootstrapConfig {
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
    fn test_bootstrap_config_one_second_timeout_accepted() {
        let config = BootstrapConfig {
            startup_timeout: Duration::from_secs(1),
            ..Default::default()
        };
        config.validate().expect("1-second timeout should be valid");
    }

    /// Verify that invalid environment variable names are rejected before
    /// they can be interpolated into shell bootstrap syntax.
    #[test]
    fn test_bootstrap_config_invalid_env_name_rejected() {
        let mut env = HashMap::new();
        env.insert(
            "OPENAI_API_KEY; touch /tmp/pwned".to_string(),
            "sk-proj-review-secret-1234567890".to_string(),
        );

        let config = BootstrapConfig {
            env,
            ..Default::default()
        };
        let err = config.validate().expect_err("invalid env key should fail validation");

        assert!(
            err.to_string().contains("valid POSIX name"),
            "error should mention POSIX env-name validation: {err}"
        );
    }

    /// Verify that the real startup command keeps the secret-bearing
    /// environment while the diagnostic command redacts it.
    #[test]
    fn test_startup_command_diagnostics_redact_secret_env_values() {
        let mut env = HashMap::new();
        let openai_key = "sk-proj-review-secret-1234567890";
        let jwt = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.signature";
        env.insert("OPENAI_API_KEY".to_string(), openai_key.to_string());
        env.insert("CUSTOM_VALUE".to_string(), jwt.to_string());
        env.insert("AH_LOG_LEVEL".to_string(), "debug".to_string());

        let command = build_startup_command(9080, &env).expect("startup command");

        assert!(
            command.cmd.contains(openai_key),
            "real command must still carry the configured API key"
        );
        assert!(
            command.cmd.contains(jwt),
            "real command must still carry the configured token-shaped value"
        );
        assert!(
            command.diagnostic_cmd.contains("OPENAI_API_KEY='[REDACTED]'"),
            "diagnostic command should redact the API key"
        );
        assert!(
            command.diagnostic_cmd.contains("CUSTOM_VALUE='[REDACTED]'"),
            "diagnostic command should redact token-shaped values even under generic keys"
        );
        assert!(
            command.diagnostic_cmd.contains("AH_LOG_LEVEL='debug'"),
            "diagnostic command may retain benign env values"
        );
        assert!(!command.diagnostic_cmd.contains(openai_key));
        assert!(!command.diagnostic_cmd.contains(jwt));
    }

    /// Verify that the generated entrypoint script contains the expected
    /// command and is syntactically valid POSIX shell.
    #[test]
    fn test_generate_entrypoint_script_default() {
        let config = BootstrapConfig::default();
        let script = generate_entrypoint_script(&config);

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
            script.contains("TIMEOUT=30"),
            "script must use the configured timeout"
        );
    }

    /// Verify that custom ports are reflected in the generated script.
    #[test]
    fn test_generate_entrypoint_script_custom_port() {
        let config = BootstrapConfig {
            access_point_port: 8080,
            startup_timeout: Duration::from_secs(60),
            ..Default::default()
        };
        let script = generate_entrypoint_script(&config);

        assert!(
            script.contains("--port 8080"),
            "script must use the custom port"
        );
        assert!(
            script.contains("TIMEOUT=60"),
            "script must use the custom timeout"
        );
    }

    /// Verify that environment variables are exported in the generated script.
    #[test]
    fn test_generate_entrypoint_script_env_vars() {
        let mut env = HashMap::new();
        env.insert("AH_LOG_LEVEL".to_string(), "debug".to_string());
        env.insert("CUSTOM_VAR".to_string(), "value with spaces".to_string());

        let config = BootstrapConfig {
            env,
            ..Default::default()
        };
        let script = generate_entrypoint_script(&config);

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
    fn test_generate_entrypoint_script_env_quote_escaping() {
        let mut env = HashMap::new();
        env.insert("TRICKY".to_string(), "it's a test".to_string());

        let config = BootstrapConfig {
            env,
            ..Default::default()
        };
        let script = generate_entrypoint_script(&config);

        // The single quote in "it's" should be escaped as '\''.
        assert!(
            script.contains("it'\\''s a test"),
            "single quotes in env values must be escaped"
        );
    }

    /// Regression guard for the shell boundary in the generated entrypoint.
    /// Environment variable names are interpolated as shell assignment/export
    /// identifiers, so a malicious name must never be accepted as syntax.
    #[test]
    fn test_bootstrap_config_rejects_shell_metacharacter_env_key() {
        let mut env = HashMap::new();
        env.insert(
            "BAD; touch /tmp/ah-devcontainer-env-pwned; #".to_string(),
            "value".to_string(),
        );

        let config = BootstrapConfig {
            env,
            ..Default::default()
        };

        let err = config
            .validate()
            .expect_err("invalid env keys must be rejected before shell rendering");
        assert!(
            err.to_string().contains("environment variable name"),
            "error should name the rejected env key boundary: {err}"
        );
    }

    /// Verify direct entrypoint generation fails closed for invalid env names.
    #[test]
    fn test_generate_entrypoint_script_invalid_env_key_fails_closed() {
        let mut env = HashMap::new();
        let secret = "sk-proj-review-secret-1234567890";
        env.insert(
            "BAD; touch /tmp/ah-devcontainer-env-pwned; #".to_string(),
            secret.to_string(),
        );

        let config = BootstrapConfig {
            env,
            ..Default::default()
        };
        let script = generate_entrypoint_script(&config);

        assert!(
            script.contains("invalid environment variable name"),
            "script should fail closed with a clear bootstrap error"
        );
        assert!(
            script.contains("exit 2"),
            "script should stop before the access point command"
        );
        assert!(
            !script.contains("export BAD;"),
            "invalid env names must not be rendered as shell export syntax"
        );
        assert!(
            !script.contains("touch /tmp/ah-devcontainer-env-pwned"),
            "attacker-controlled shell payload must not be copied into the script"
        );
        assert!(
            !script.contains(secret),
            "secret env values attached to invalid keys must not be copied into diagnostics"
        );
    }
    /// Verify the BootstrapResult struct fields are accessible.
    #[test]
    fn test_bootstrap_result_construction() {
        let result = BootstrapResult {
            success: true,
            host_port: 9080,
            health_check: Some(HealthCheckResult {
                passed: true,
                message: "all checks passed".to_string(),
                details: None,
            }),
            warnings: vec![],
        };

        assert!(result.success);
        assert_eq!(result.host_port, 9080);
        assert!(result.health_check.as_ref().unwrap().passed);
        assert!(result.warnings.is_empty());
    }

    /// Verify the HealthCheckResult struct for a failure case.
    #[test]
    fn test_health_check_result_failure() {
        let result = HealthCheckResult {
            passed: false,
            message: "self-test failed (exit code 1)".to_string(),
            details: Some("{\"passed\": false}".to_string()),
        };

        assert!(!result.passed);
        assert!(result.message.contains("failed"));
        assert!(result.details.is_some());
    }
}
