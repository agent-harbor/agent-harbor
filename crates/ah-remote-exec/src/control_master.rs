// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SSH ControlMaster lifecycle management.
//!
//! This module provides functionality for managing SSH ControlMaster connections,
//! which allow multiple SSH sessions to share a single network connection. This
//! significantly reduces connection overhead when executing multiple commands
//! on the same remote host.
//!
//! # SSH ControlMaster Overview
//!
//! SSH ControlMaster is a feature that allows multiplexing multiple SSH sessions
//! over a single TCP connection. The benefits include:
//!
//! - **Reduced latency**: No repeated TCP handshakes or SSH key exchanges
//! - **Improved performance**: Faster command execution for multiple operations
//! - **Resource efficiency**: Single connection per host regardless of session count
//!
//! # Architecture
//!
//! ```text
//! ┌─────────────────┐     ┌─────────────────┐     ┌─────────────────┐
//! │  SSH Session 1  │     │  SSH Session 2  │     │  SSH Session 3  │
//! └────────┬────────┘     └────────┬────────┘     └────────┬────────┘
//!          │                       │                       │
//!          └───────────────────────┼───────────────────────┘
//!                                  │
//!                                  ▼
//!                       ┌─────────────────────┐
//!                       │ ControlMaster Socket │
//!                       │   (/tmp/ah-ssh-xxx)  │
//!                       └──────────┬──────────┘
//!                                  │
//!                                  ▼
//!                       ┌─────────────────────┐
//!                       │   SSH Connection    │
//!                       │   to Remote Host    │
//!                       └─────────────────────┘
//! ```
//!
//! # Usage
//!
//! ```ignore
//! use ah_remote_exec::control_master::ControlMaster;
//! use ah_remote_exec::config::RemoteHost;
//!
//! let host = RemoteHost::with_agent("server.example.com", "admin", OperatingSystem::Linux);
//! let mut cm = ControlMaster::new(&host)?;
//!
//! // Start the master connection
//! cm.start().await?;
//!
//! // Get the control path for SSH commands
//! let control_path = cm.socket_path();
//!
//! // ... execute commands using -o ControlPath=...
//!
//! // Stop the master connection when done
//! cm.stop().await?;
//! ```
//!
//! # References
//!
//! - OpenSSH ControlMaster: <https://man.openbsd.org/ssh_config.5#ControlMaster>
//! - SSH Multiplexing: <https://en.wikibooks.org/wiki/OpenSSH/Cookbook/Multiplexing>

use crate::config::{AuthMethod, RemoteHost, SshConfig};
use crate::error::{RemoteExecError, Result};
use crate::ssh::ssh_binary;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::process::Command;
use tokio::time::{sleep, timeout};
use tracing::{debug, info, warn};
use uuid::Uuid;

/// Default ControlMaster persist time in seconds.
///
/// This is how long the master connection stays alive after the last
/// session using it closes.
pub const DEFAULT_PERSIST_SECS: u64 = 60;

/// Maximum time to wait for ControlMaster to start.
const CONTROL_MASTER_START_TIMEOUT_SECS: u64 = 30;

/// Directory for ControlMaster socket files.
///
/// We use a subdirectory in the system temp directory to avoid
/// cluttering the temp root and to allow easy cleanup.
fn socket_dir() -> PathBuf {
    let base = std::env::temp_dir();
    base.join("ah-remote-exec")
}

/// SSH ControlMaster connection manager.
///
/// This struct manages the lifecycle of an SSH ControlMaster connection,
/// including starting, stopping, and checking the status of the master.
///
/// # Socket Path
///
/// The control socket is created in a temporary directory with a unique
/// name based on the host configuration. The socket file is removed when
/// the ControlMaster is stopped or when the `ControlMaster` struct is dropped.
///
/// # Thread Safety
///
/// This struct is not thread-safe by itself. Use external synchronization
/// (e.g., `Mutex`) if sharing across tasks.
#[derive(Debug)]
pub struct ControlMaster {
    /// Remote host configuration.
    host: RemoteHost,

    /// Path to the control socket file.
    socket_path: PathBuf,

    /// SSH configuration.
    ssh_config: SshConfig,

    /// Whether the control master is currently active.
    is_active: bool,
}

impl ControlMaster {
    /// Create a new ControlMaster for the given remote host.
    ///
    /// This creates the socket path but does not start the master connection.
    /// Call `start()` to establish the connection.
    ///
    /// # Arguments
    ///
    /// * `host` - Remote host configuration.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - The socket directory cannot be created
    /// - The socket path is invalid
    pub fn new(host: &RemoteHost) -> Result<Self> {
        Self::with_config(host, SshConfig::default())
    }

    /// Create a new ControlMaster with custom SSH configuration.
    ///
    /// # Arguments
    ///
    /// * `host` - Remote host configuration.
    /// * `ssh_config` - SSH configuration including timeouts and options.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - The socket directory cannot be created
    /// - The socket path is invalid
    pub fn with_config(host: &RemoteHost, ssh_config: SshConfig) -> Result<Self> {
        // Create the socket directory if it doesn't exist.
        let dir = socket_dir();
        std::fs::create_dir_all(&dir).map_err(|e| RemoteExecError::ControlMasterSocketError {
            path: dir.clone(),
            message: format!("Failed to create socket directory: {}", e),
        })?;

        // Generate a unique socket path.
        // Format: /tmp/ah-remote-exec/ssh-<host>-<uuid>
        let socket_name = format!(
            "ssh-{}-{}-{}",
            sanitize_for_path(&host.host),
            host.port,
            Uuid::new_v4().as_simple()
        );
        let socket_path = dir.join(socket_name);

        Ok(Self {
            host: host.clone(),
            socket_path,
            ssh_config,
            is_active: false,
        })
    }

    /// Start the ControlMaster connection.
    ///
    /// This establishes a master SSH connection that subsequent sessions can
    /// multiplex over. The connection runs in the background and persists
    /// for the configured duration after the last session closes.
    ///
    /// # Connection Process
    ///
    /// 1. Start SSH with `-M` (master mode) and `-N` (no command)
    /// 2. Wait for the socket file to appear (indicates successful connection)
    /// 3. Verify the connection is healthy with a check command
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - The SSH connection fails
    /// - Authentication fails
    /// - The socket file is not created within the timeout
    /// - The master connection check fails
    ///
    /// # Example
    ///
    /// ```ignore
    /// let mut cm = ControlMaster::new(&host)?;
    /// cm.start().await?;
    /// assert!(cm.is_active());
    /// ```
    pub async fn start(&mut self) -> Result<()> {
        if self.is_active {
            debug!("ControlMaster already active for {}", self.host.host);
            return Ok(());
        }

        info!(
            "Starting ControlMaster for {} at {}",
            self.host.full_connection_string(),
            self.socket_path.display()
        );

        // Build the SSH command for starting the master.
        let mut cmd = self.build_ssh_command();

        // ControlMaster-specific options:
        // -M: Master mode - create a control socket
        // -N: No remote command - just establish the connection
        // -f: Go to background after authentication
        // -o ControlMaster=yes: Enable master mode
        // -o ControlPath=<path>: Socket file location
        // -o ControlPersist=<secs>: Keep connection alive
        cmd.args([
            "-M",
            "-N",
            "-f",
            "-o",
            "ControlMaster=yes",
            "-o",
            &format!("ControlPath={}", self.socket_path.display()),
            "-o",
            &format!(
                "ControlPersist={}",
                self.ssh_config.control_master_persist.as_secs()
            ),
        ]);

        // Add the host destination.
        cmd.arg(self.host.connection_string());

        debug!("ControlMaster command: {:?}", cmd);

        // Execute the command and wait for it to background.
        let output = timeout(
            Duration::from_secs(CONTROL_MASTER_START_TIMEOUT_SECS),
            cmd.output(),
        )
        .await
        .map_err(|_| {
            RemoteExecError::control_master_error("Timeout waiting for ControlMaster to start")
        })?
        .map_err(|e| {
            RemoteExecError::control_master_error(format!("Failed to start ControlMaster: {}", e))
        })?;

        // Check if the command succeeded.
        // Note: With -f, the process backgrounds after authentication,
        // so a successful exit means authentication passed.
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(RemoteExecError::control_master_error(format!(
                "ControlMaster failed to start: {}",
                stderr.trim()
            )));
        }

        // Wait for the socket file to appear.
        // This confirms the master is actually ready.
        self.wait_for_socket(Duration::from_secs(10)).await?;

        // Verify the connection is healthy.
        self.check_connection().await?;

        self.is_active = true;
        info!("ControlMaster started successfully for {}", self.host.host);

        Ok(())
    }

    /// Stop the ControlMaster connection.
    ///
    /// This sends the exit command to the control socket, which terminates
    /// the master connection. The socket file is removed.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - The exit command fails
    /// - The socket file cannot be removed
    ///
    /// Note: Errors during stop are logged but generally don't need to be
    /// propagated since the connection may have already closed.
    ///
    /// # Example
    ///
    /// ```ignore
    /// cm.stop().await?;
    /// assert!(!cm.is_active());
    /// ```
    pub async fn stop(&mut self) -> Result<()> {
        if !self.is_active {
            debug!("ControlMaster not active for {}", self.host.host);
            return Ok(());
        }

        info!("Stopping ControlMaster for {}", self.host.host);

        // Send the exit command to the control socket.
        // -O exit: Send exit request to master
        let mut cmd = Command::new(ssh_binary());
        cmd.kill_on_drop(true);
        cmd.args([
            "-o",
            &format!("ControlPath={}", self.socket_path.display()),
            "-O",
            "exit",
            self.host.connection_string().as_str(),
        ]);
        cmd.stdout(Stdio::null());
        cmd.stderr(Stdio::null());

        // Execute and ignore errors (connection may already be closed).
        let _ = cmd.output().await;

        // Wait briefly for the socket to be removed.
        sleep(Duration::from_millis(500)).await;

        // Clean up the socket file if it still exists.
        if self.socket_path.exists() {
            if let Err(e) = std::fs::remove_file(&self.socket_path) {
                warn!(
                    "Failed to remove ControlMaster socket {}: {}",
                    self.socket_path.display(),
                    e
                );
            }
        }

        self.is_active = false;
        info!("ControlMaster stopped for {}", self.host.host);

        Ok(())
    }

    /// Check if the ControlMaster connection is active.
    ///
    /// This performs a health check on the control socket by sending
    /// a check command.
    ///
    /// # Returns
    ///
    /// `true` if the master connection is active and healthy.
    pub async fn check_connection(&self) -> Result<bool> {
        if !self.socket_path.exists() {
            return Ok(false);
        }

        // Send a check command to verify the connection.
        // -O check: Check that the master is running
        let mut cmd = Command::new(ssh_binary());
        cmd.kill_on_drop(true);
        cmd.args([
            "-o",
            &format!("ControlPath={}", self.socket_path.display()),
            "-O",
            "check",
            self.host.connection_string().as_str(),
        ]);
        cmd.stdout(Stdio::null());
        cmd.stderr(Stdio::null());

        let output = cmd.output().await.map_err(|e| {
            RemoteExecError::control_master_error(format!("Failed to check ControlMaster: {}", e))
        })?;

        Ok(output.status.success())
    }

    /// Get the path to the control socket.
    ///
    /// This path should be passed to SSH commands via `-o ControlPath=...`
    /// to use the multiplexed connection.
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    /// Check if the ControlMaster is currently active.
    ///
    /// Note: This checks the internal state, not the actual connection.
    /// Use `check_connection()` to verify the connection is healthy.
    pub fn is_active(&self) -> bool {
        self.is_active
    }

    /// Force-restart the master connection unconditionally.
    ///
    /// Unlike [`start`](Self::start) (which is a no-op when `is_active` is
    /// already set), this is used by the auto-reconnect path (SSH-Remote-Sessions
    /// M7, §9): after a transient drop the OS-level master may be gone while our
    /// internal `is_active` flag still reads `true` (e.g. the peer ran
    /// `ssh -O exit`). We send a best-effort `-O exit` to clear any half-dead
    /// master, remove a stale socket, reset our flag, then [`start`](Self::start)
    /// a fresh master. Errors from the teardown leg are ignored; only the
    /// re-establish leg can fail, and its error is truthful (it is the real
    /// reason the host is unreachable).
    pub async fn reconnect(&mut self) -> Result<()> {
        // Best-effort teardown of any half-dead master so a fresh `-M` start
        // does not collide with a stale socket.
        let mut exit_cmd = Command::new(ssh_binary());
        exit_cmd.kill_on_drop(true);
        exit_cmd.args([
            "-o",
            &format!("ControlPath={}", self.socket_path.display()),
            "-O",
            "exit",
            self.host.connection_string().as_str(),
        ]);
        exit_cmd.stdout(Stdio::null());
        exit_cmd.stderr(Stdio::null());
        let _ = exit_cmd.output().await;
        if self.socket_path.exists() {
            let _ = std::fs::remove_file(&self.socket_path);
        }

        // Reset the flag so `start()` actually re-establishes.
        self.is_active = false;
        self.start().await
    }

    /// Get the host configuration.
    pub fn host(&self) -> &RemoteHost {
        &self.host
    }

    /// Wait for the socket file to appear.
    ///
    /// This polls for the socket file existence with a short interval.
    async fn wait_for_socket(&self, timeout_duration: Duration) -> Result<()> {
        let start = std::time::Instant::now();
        let poll_interval = Duration::from_millis(100);

        while start.elapsed() < timeout_duration {
            if self.socket_path.exists() {
                return Ok(());
            }
            sleep(poll_interval).await;
        }

        Err(RemoteExecError::ControlMasterSocketError {
            path: self.socket_path.clone(),
            message: format!("Socket file not created within {:?}", timeout_duration),
        })
    }

    /// Build the base SSH command with authentication options.
    fn build_ssh_command(&self) -> Command {
        let mut cmd = Command::new(ssh_binary());
        cmd.kill_on_drop(true);

        // Add port if non-default.
        if self.host.port != 22 {
            cmd.args(["-p", &self.host.port.to_string()]);
        }

        // Add connection timeout.
        cmd.args([
            "-o",
            &format!(
                "ConnectTimeout={}",
                self.ssh_config.connect_timeout.as_secs()
            ),
        ]);

        // Add host key checking option.
        if self.ssh_config.disable_host_key_check {
            cmd.args([
                "-o",
                "StrictHostKeyChecking=no",
                "-o",
                "UserKnownHostsFile=/dev/null",
            ]);
        }

        // Add authentication options.
        match &self.host.auth {
            AuthMethod::KeyFile { path } => {
                cmd.args(["-i", &path.display().to_string()]);
                // Offer only the named key, not every ssh-agent key first.
                cmd.args(["-o", IDENTITIES_ONLY]);
                // Disable password auth when using key file.
                cmd.args(["-o", "PasswordAuthentication=no"]);
            }
            AuthMethod::Password { .. } => {
                // Password auth is handled by sshpass, not directly by SSH command.
                // For ControlMaster, we should already have the master connection
                // established with sshpass, so subsequent uses just reference the socket.
                warn!("ControlMaster with password auth may require sshpass wrapper");
            }
            AuthMethod::Agent => {
                // Agent forwarding uses SSH_AUTH_SOCK from environment.
                // No additional options needed.
            }
        }

        // Batch mode to prevent interactive prompts.
        cmd.args(["-o", "BatchMode=yes"]);

        cmd.stdout(Stdio::piped());
        cmd.stderr(Stdio::piped());

        cmd
    }
}

impl Drop for ControlMaster {
    fn drop(&mut self) {
        // Best-effort cleanup of the socket file.
        if self.socket_path.exists() {
            debug!(
                "Cleaning up ControlMaster socket: {}",
                self.socket_path.display()
            );

            // Try to send exit command synchronously.
            let _ = std::process::Command::new(ssh_binary())
                .args([
                    "-o",
                    &format!("ControlPath={}", self.socket_path.display()),
                    "-O",
                    "exit",
                    &self.host.connection_string(),
                ])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();

            // Remove socket file.
            let _ = std::fs::remove_file(&self.socket_path);
        }
    }
}

/// Sanitize a string for use in a file path.
///
/// This replaces characters that are problematic in file paths with
/// safe alternatives.
fn sanitize_for_path(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            c if c.is_ascii_alphanumeric() || c == '-' || c == '.' => c,
            _ => '_',
        })
        .collect()
}

/// The `-o` value that limits public-key authentication to the identities the
/// command names, added beside every `-i <key>` for [`AuthMethod::KeyFile`].
///
/// Without it `ssh`/`scp` offer every key the user's ssh-agent holds before
/// the `-i` file, and a server whose `MaxAuthTries` (default 6) is smaller
/// than the agent's key count disconnects with "Too many authentication
/// failures" before the named key is tried. With it only the named key is
/// offered, and an agent that holds that same key may still sign with it
/// (which a passphrase-protected key file needs under `BatchMode=yes`); that
/// is why `IdentityAgent=none`, which `crate::pinned` sets for its ephemeral
/// guest key, is deliberately not used here.
///
/// See `IdentitiesOnly` in ssh_config(5):
/// <https://man.openbsd.org/ssh_config#IdentitiesOnly>, and `MaxAuthTries`
/// in sshd_config(5): <https://man.openbsd.org/sshd_config#MaxAuthTries>.
pub(crate) const IDENTITIES_ONLY: &str = "IdentitiesOnly=yes";

/// Get the SSH options for using an existing ControlMaster.
///
/// These options should be added to SSH commands to use the multiplexed
/// connection instead of establishing a new one.
///
/// # Arguments
///
/// * `socket_path` - Path to the control socket file.
///
/// # Returns
///
/// A vector of SSH option strings to add to the command.
pub fn control_path_options(socket_path: &Path) -> Vec<String> {
    vec![
        "-o".to_string(),
        format!("ControlPath={}", socket_path.display()),
        "-o".to_string(),
        "ControlMaster=no".to_string(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_domain_types::OperatingSystem;

    #[test]
    fn test_sanitize_for_path() {
        assert_eq!(sanitize_for_path("example.com"), "example.com");
        assert_eq!(sanitize_for_path("192.168.1.1"), "192.168.1.1");
        assert_eq!(sanitize_for_path("host/with/slash"), "host_with_slash");
        assert_eq!(sanitize_for_path("host:port"), "host_port");
        assert_eq!(sanitize_for_path("host*special"), "host_special");
        assert_eq!(sanitize_for_path("user@host"), "user_host");
    }

    #[test]
    fn test_control_master_new() {
        let host = RemoteHost::with_agent("example.com", "admin", OperatingSystem::Linux);
        let cm = ControlMaster::new(&host).unwrap();

        assert!(!cm.is_active());
        assert!(cm.socket_path().to_string_lossy().contains("ssh-example.com-22"));
        assert_eq!(cm.host().host, "example.com");
    }

    #[test]
    fn test_control_master_socket_path_uniqueness() {
        let host = RemoteHost::with_agent("example.com", "admin", OperatingSystem::Linux);

        let cm1 = ControlMaster::new(&host).unwrap();
        let cm2 = ControlMaster::new(&host).unwrap();

        // Each ControlMaster should have a unique socket path
        assert_ne!(cm1.socket_path(), cm2.socket_path());
    }

    #[test]
    fn test_control_path_options() {
        let path = PathBuf::from("/tmp/test-socket");
        let options = control_path_options(&path);

        assert_eq!(options.len(), 4);
        assert_eq!(options[0], "-o");
        assert!(options[1].contains("/tmp/test-socket"));
        assert_eq!(options[2], "-o");
        assert_eq!(options[3], "ControlMaster=no");
    }

    /// Collects a command's argv as strings for inspection.
    fn argv_of(cmd: &Command) -> Vec<String> {
        cmd.as_std().get_args().map(|a| a.to_string_lossy().into_owned()).collect()
    }

    /// Whether `argv` carries the adjacent `-o <option>` pair.
    fn has_ssh_option(argv: &[String], option: &str) -> bool {
        argv.windows(2).any(|w| w[0] == "-o" && w[1] == option)
    }

    /// REGRESSION: a key-file ControlMaster must offer only the named key.
    ///
    /// Without `IdentitiesOnly=yes`, `ssh` offers every key the user's
    /// ssh-agent holds before the `-i` file, and sshd's `MaxAuthTries`
    /// (default 6) disconnects with "Too many authentication failures" before
    /// the named key is ever tried.
    ///
    /// Issue: issues/2026-11-18-a-key-file-ssh-controlmaster-offers-the-agents-keys-first-so-loopback-ssh-tests-hit-too-many-authentication-failures.org
    ///
    /// @tag ah-remote-exec ssh-remote-sessions control-master auth
    /// @spec specs/SSH-Remote-Sessions.md
    #[test]
    fn key_file_master_command_offers_only_the_named_key() {
        let host = RemoteHost::with_key_file(
            "example.com",
            "admin",
            "/keys/id_ed25519",
            OperatingSystem::Linux,
        );
        let cm = ControlMaster::new(&host).unwrap();
        let argv = argv_of(&cm.build_ssh_command());

        let i_idx = argv.iter().position(|s| s == "-i").expect("argv has -i");
        assert_eq!(argv[i_idx + 1], "/keys/id_ed25519");
        assert!(
            has_ssh_option(&argv, "IdentitiesOnly=yes"),
            "key-file ControlMaster argv must carry `-o IdentitiesOnly=yes`: {argv:?}"
        );
    }

    /// Agent auth names no key file, so it must not restrict the offer to
    /// configured identities: `IdentitiesOnly=yes` there would hide every
    /// agent key that is not also an `IdentityFile`.
    ///
    /// @tag ah-remote-exec ssh-remote-sessions control-master auth
    /// @spec specs/SSH-Remote-Sessions.md
    #[test]
    fn agent_master_command_keeps_offering_agent_keys() {
        let host = RemoteHost::with_agent("example.com", "admin", OperatingSystem::Linux);
        let cm = ControlMaster::new(&host).unwrap();
        let argv = argv_of(&cm.build_ssh_command());

        assert!(
            !argv.iter().any(|s| s == "-i"),
            "agent auth names no key: {argv:?}"
        );
        assert!(
            !has_ssh_option(&argv, "IdentitiesOnly=yes"),
            "agent-auth argv must not carry `-o IdentitiesOnly=yes`: {argv:?}"
        );
    }

    #[test]
    fn test_socket_dir() {
        let dir = socket_dir();
        assert!(dir.to_string_lossy().contains("ah-remote-exec"));
    }
}
