// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Real SSH implementation of the RemoteExecutor trait.
//!
//! This module provides `SshRemoteExecutor`, which executes commands on remote
//! hosts via SSH. It supports:
//!
//! - Multiple authentication methods (key file, password, agent)
//! - Per-OS command dispatch (bash for Linux, zsh for macOS, PowerShell for Windows)
//! - ControlMaster connection multiplexing
//! - Automatic retry of transient errors
//! - File transfer via scp
//!
//! # Example
//!
//! ```ignore
//! use ah_remote_exec::{SshRemoteExecutor, RemoteHost, SshConfig};
//! use ah_domain_types::OperatingSystem;
//!
//! let host = RemoteHost::with_agent("server.example.com", "admin", OperatingSystem::Linux);
//! let executor = SshRemoteExecutor::new(host, SshConfig::for_testing()).await?;
//!
//! let output = executor.exec("uname -a", Duration::from_secs(30)).await?;
//! println!("Kernel: {}", output.stdout);
//! ```

use crate::config::{AuthMethod, RemoteHost, SshConfig};
use crate::control_master::{ControlMaster, IDENTITIES_ONLY, control_path_options};
use crate::error::{RemoteExecError, Result, is_transient_ssh_error};
use crate::events::{RemoteExecEvent, emit};
use crate::executor::{ExecOptions, ExecOutput, RemoteExecutor};
use ah_domain_types::OperatingSystem;
use async_trait::async_trait;
use std::ffi::OsString;
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::{Mutex, mpsc};
use tokio::time::{sleep, timeout};
use tracing::{debug, info};

const SSH_BINARY_ENV: &str = "AH_REMOTE_EXEC_SSH_BINARY";
const SCP_BINARY_ENV: &str = "AH_REMOTE_EXEC_SCP_BINARY";

pub(crate) fn ssh_binary() -> OsString {
    std::env::var_os(SSH_BINARY_ENV).unwrap_or_else(|| OsString::from("ssh"))
}

fn scp_binary() -> OsString {
    std::env::var_os(SCP_BINARY_ENV).unwrap_or_else(|| OsString::from("scp"))
}

fn configure_sshpass_password(cmd: &mut Command) {
    // `sshpass -p` exposes the password through process listings, and
    // `SSHPASS` exposes it through process environments. Feed the secret
    // through fd 0 after spawning instead.
    cmd.args(["-d", "0"]);
    cmd.stdin(Stdio::piped());
}

/// SSH-based remote executor implementation.
///
/// This struct implements the `RemoteExecutor` trait using SSH for remote
/// command execution. It manages:
///
/// - SSH connection lifecycle via ControlMaster (optional)
/// - Authentication (key file, password, or agent)
/// - Command wrapping for different operating systems
/// - Retry logic for transient errors
///
/// # Thread Safety
///
/// This struct is thread-safe. The ControlMaster is protected by a Mutex
/// to allow concurrent access from multiple async tasks.
///
/// # ControlMaster
///
/// When `use_control_master` is enabled in the SSH config, a persistent
/// master connection is maintained. This significantly improves performance
/// when executing multiple commands.
pub struct SshRemoteExecutor {
    /// Remote host configuration.
    host: RemoteHost,

    /// SSH configuration.
    config: SshConfig,

    /// ControlMaster instance (protected by Mutex for thread safety).
    control_master: Option<Arc<Mutex<ControlMaster>>>,
}

impl SshRemoteExecutor {
    /// Create a new SSH executor for the given remote host.
    ///
    /// If ControlMaster is enabled in the config, this will start a persistent
    /// master connection that subsequent commands will reuse.
    ///
    /// # Arguments
    ///
    /// * `host` - Remote host configuration.
    /// * `config` - SSH configuration.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - Password authentication is requested but sshpass is not available
    /// - Key file authentication is requested but the key file doesn't exist
    /// - ControlMaster fails to start (if enabled)
    pub async fn new(host: RemoteHost, config: SshConfig) -> Result<Self> {
        // Validate authentication configuration.
        Self::validate_auth(&host.auth).await?;

        // Create ControlMaster if enabled.
        let control_master = if config.use_control_master {
            let mut cm = ControlMaster::with_config(&host, config.clone())?;
            cm.start().await?;
            Some(Arc::new(Mutex::new(cm)))
        } else {
            None
        };

        Ok(Self {
            host,
            config,
            control_master,
        })
    }

    /// Create a new SSH executor without starting ControlMaster.
    ///
    /// This is useful when you want to create the executor but control
    /// the ControlMaster lifecycle separately.
    ///
    /// # Arguments
    ///
    /// * `host` - Remote host configuration.
    /// * `config` - SSH configuration.
    ///
    /// # Errors
    ///
    /// Returns an error if validation fails (e.g., missing key file).
    pub fn without_control_master(host: RemoteHost, config: SshConfig) -> Result<Self> {
        // Note: We can't call validate_auth here because it's async and this
        // function is sync. Validation will happen on first use.
        Ok(Self {
            host,
            config,
            control_master: None,
        })
    }

    /// Validate the authentication configuration.
    async fn validate_auth(auth: &AuthMethod) -> Result<()> {
        match auth {
            AuthMethod::KeyFile { path } => {
                if !path.exists() {
                    return Err(RemoteExecError::KeyFileNotFound { path: path.clone() });
                }
                Ok(())
            }
            AuthMethod::Password { .. } => {
                if sshpass_available() {
                    Ok(())
                } else {
                    Err(RemoteExecError::SshpassNotFound)
                }
            }
            AuthMethod::Agent => {
                // Agent auth uses SSH_AUTH_SOCK, which is checked at runtime.
                Ok(())
            }
        }
    }

    /// Wrap a command for the target operating system.
    ///
    /// Different operating systems have different default shells and command
    /// invocation patterns:
    ///
    /// - **Linux**: Uses `bash -lc 'command'` for a login shell
    /// - **macOS**: Uses `zsh -lc 'command'` as zsh is the default shell
    /// - **Windows**: Uses `powershell -NoProfile -Command "command"`
    fn wrap_command_for_os(&self, command: &str) -> String {
        match self.host.os {
            OperatingSystem::Linux => {
                // Use bash login shell for consistent environment.
                // The -l flag sources profile files (.bash_profile, etc.)
                format!("bash -lc {}", shell_escape(command))
            }
            OperatingSystem::Macos => {
                // macOS default shell is zsh since Catalina.
                // Use login shell for consistent environment.
                format!("zsh -lc {}", shell_escape(command))
            }
            OperatingSystem::Windows => {
                // Windows SSH typically uses PowerShell as the default shell.
                // -NoProfile prevents loading user profile for faster execution.
                // The command is passed directly to -Command.
                format!(
                    "powershell -NoProfile -Command {}",
                    powershell_escape(command)
                )
            }
        }
    }

    /// Build the base SSH command with authentication and options.
    async fn build_ssh_command(&self) -> Result<Command> {
        let mut cmd = self.build_base_command().await?;

        // Add the connection string (user@host).
        cmd.arg(self.host.connection_string());

        Ok(cmd)
    }

    /// Build the base command (ssh or sshpass + ssh) with options.
    async fn build_base_command(&self) -> Result<Command> {
        // Start with ssh or sshpass depending on auth method.
        let mut cmd = match &self.host.auth {
            AuthMethod::Password { .. } => {
                let mut c = Command::new("sshpass");
                configure_sshpass_password(&mut c);
                c.arg("ssh");
                c
            }
            _ => Command::new(ssh_binary()),
        };
        cmd.kill_on_drop(true);

        // Add port if non-default.
        if self.host.port != 22 {
            cmd.args(["-p", &self.host.port.to_string()]);
        }

        // Add connection timeout.
        cmd.args([
            "-o",
            &format!("ConnectTimeout={}", self.config.connect_timeout.as_secs()),
        ]);

        // Add host key checking options.
        if self.config.disable_host_key_check {
            cmd.args([
                "-o",
                "StrictHostKeyChecking=no",
                "-o",
                "UserKnownHostsFile=/dev/null",
            ]);
        }

        // Add authentication-specific options.
        match &self.host.auth {
            AuthMethod::KeyFile { path } => {
                cmd.args(["-i", &path.display().to_string()]);
                // Offer only the named key, not every ssh-agent key first.
                cmd.args(["-o", IDENTITIES_ONLY]);
                cmd.args(["-o", "PasswordAuthentication=no"]);
            }
            AuthMethod::Password { .. } => {
                // Password is already handled by sshpass.
            }
            AuthMethod::Agent => {
                // Agent auth uses SSH_AUTH_SOCK from environment.
            }
        }

        // Add ControlPath if ControlMaster is active.
        if let Some(cm) = &self.control_master {
            let cm_guard = cm.lock().await;
            if cm_guard.is_active() {
                let options = control_path_options(cm_guard.socket_path());
                for opt in options {
                    cmd.arg(opt);
                }
            }
        }

        // Batch mode to prevent interactive prompts.
        cmd.args(["-o", "BatchMode=yes"]);

        cmd.stdout(Stdio::piped());
        cmd.stderr(Stdio::piped());

        Ok(cmd)
    }

    /// Build an SCP command for file transfer.
    async fn build_scp_command(&self) -> Result<Command> {
        // Start with scp or sshpass + scp depending on auth method.
        let mut cmd = match &self.host.auth {
            AuthMethod::Password { .. } => {
                let mut c = Command::new("sshpass");
                configure_sshpass_password(&mut c);
                c.arg("scp");
                c
            }
            _ => Command::new(scp_binary()),
        };
        cmd.kill_on_drop(true);

        // Add port if non-default (scp uses -P instead of -p).
        if self.host.port != 22 {
            cmd.args(["-P", &self.host.port.to_string()]);
        }

        // Add host key checking options.
        if self.config.disable_host_key_check {
            cmd.args([
                "-o",
                "StrictHostKeyChecking=no",
                "-o",
                "UserKnownHostsFile=/dev/null",
            ]);
        }

        // Add authentication-specific options.
        match &self.host.auth {
            AuthMethod::KeyFile { path } => {
                cmd.args(["-i", &path.display().to_string()]);
                // Offer only the named key, not every ssh-agent key first.
                cmd.args(["-o", IDENTITIES_ONLY]);
            }
            AuthMethod::Password { .. } => {
                // Password is handled by sshpass.
            }
            AuthMethod::Agent => {
                // Agent auth uses SSH_AUTH_SOCK from environment.
            }
        }

        // Add ControlPath if ControlMaster is active.
        if let Some(cm) = &self.control_master {
            let cm_guard = cm.lock().await;
            if cm_guard.is_active() {
                let options = control_path_options(cm_guard.socket_path());
                for opt in options {
                    cmd.arg(opt);
                }
            }
        }

        cmd.stdout(Stdio::piped());
        cmd.stderr(Stdio::piped());

        Ok(cmd)
    }

    async fn feed_sshpass_password_stdin(&self, child: &mut tokio::process::Child) -> Result<()> {
        let AuthMethod::Password { password } = &self.host.auth else {
            return Ok(());
        };

        let mut stdin = child.stdin.take().ok_or_else(|| {
            RemoteExecError::connection_failed(
                self.host.host.clone(),
                "sshpass password auth was configured without piped stdin",
            )
        })?;
        stdin.write_all(password.as_bytes()).await?;
        stdin.write_all(b"\n").await?;
        stdin.shutdown().await?;
        Ok(())
    }

    /// Execute a command with retry logic for transient errors.
    async fn exec_with_retry(
        &self,
        command: &str,
        timeout_duration: Duration,
    ) -> Result<ExecOutput> {
        self.exec_with_retry_and_events(command, timeout_duration, &None).await
    }

    /// Retry-aware exec that also streams progress events. When
    /// `event_tx` is `None` this falls back to the legacy
    /// non-streaming path (a single `Command::output` await per
    /// attempt) which is slightly cheaper since it avoids the
    /// per-stream tokio spawn. When `event_tx` is `Some`, every
    /// attempt goes through `exec_once_with_events` so the caller
    /// sees the full `ConnectStart` → `CommandEnd` event sequence
    /// once per retry.
    async fn exec_with_retry_and_events(
        &self,
        command: &str,
        timeout_duration: Duration,
        event_tx: &Option<mpsc::Sender<RemoteExecEvent>>,
    ) -> Result<ExecOutput> {
        let deadline = Instant::now() + timeout_duration;
        let mut attempt = 0;
        let max_attempts = self.config.retry.max_attempts;

        loop {
            attempt += 1;
            let remaining = deadline.saturating_duration_since(Instant::now());

            if remaining.is_zero() {
                return Err(RemoteExecError::CommandTimeout(timeout_duration));
            }

            let result = if event_tx.is_some() {
                self.exec_once_with_events(command, remaining, event_tx).await
            } else {
                self.exec_once(command, remaining).await
            };

            match result {
                Ok(output) => return Ok(output),
                Err(e) if e.is_transient() && attempt < max_attempts => {
                    let backoff = self.config.retry.delay_for_attempt(attempt);
                    debug!(
                        "Transient SSH error (attempt {}/{}), retrying in {:?}: {}",
                        attempt, max_attempts, backoff, e
                    );
                    sleep(backoff).await;
                    continue;
                }
                Err(e) if e.is_transient() => {
                    return Err(RemoteExecError::MaxRetriesExceeded {
                        max_attempts,
                        last_error: e.to_string(),
                    });
                }
                Err(e) => return Err(e),
            }
        }
    }

    /// Execute a command once, streaming stdout/stderr line by line
    /// to the given event channel as `CommandStdout` / `CommandStderr`
    /// events. This is the engine behind `exec_with_options` when an
    /// event channel is attached; legacy `exec_once` (below) is the
    /// fast path when no events are needed (single `Command::output`
    /// await, no per-line tokio task spawn).
    ///
    /// Lifecycle: emits `ConnectStart` + `ConnectOk` on the FIRST call
    /// (or on every call when ControlMaster is disabled);
    /// `CommandStart` then per-line `CommandStdout`/`CommandStderr`;
    /// finally `CommandEnd { exit_code, duration_ms }`.
    async fn exec_once_with_events(
        &self,
        command: &str,
        timeout_duration: Duration,
        event_tx: &Option<mpsc::Sender<RemoteExecEvent>>,
    ) -> Result<ExecOutput> {
        let start = Instant::now();

        let wrapped_command = self.wrap_command_for_os(command);

        // Connection-lifecycle events: ConnectStart fires unconditionally
        // (the SSH process always handshakes, even when ControlMaster
        // multiplexes — the multiplex check is logged inside ConnectOk).
        emit(
            event_tx,
            RemoteExecEvent::ConnectStart {
                host: self.host.host.clone(),
                port: self.host.port,
                username: self.host.username.clone(),
            },
        );

        // Are we riding the ControlMaster? We probe before building the
        // command so the event reflects what actually happened.
        let control_master_active = if let Some(cm) = &self.control_master {
            let g = cm.lock().await;
            g.is_active()
        } else {
            false
        };

        emit(
            event_tx,
            RemoteExecEvent::ConnectOk {
                host: self.host.host.clone(),
                control_master: control_master_active,
            },
        );

        let mut cmd = self.build_ssh_command().await?;
        cmd.arg(&wrapped_command);

        emit(
            event_tx,
            RemoteExecEvent::CommandStart {
                command: command.to_string(),
            },
        );

        debug!(
            "exec_with_options on {}: {} (wrapped: {})",
            self.host.host, command, wrapped_command
        );

        let mut child = cmd.spawn().map_err(|e| RemoteExecError::ConnectionFailed {
            host: self.host.host.clone(),
            message: format!("Failed to spawn SSH command: {}", e),
        })?;
        if let Err(error) = self.feed_sshpass_password_stdin(&mut child).await {
            let _ = child.kill().await;
            return Err(error);
        }

        // Take stdio handles so we can stream line-by-line.
        let stdout = child.stdout.take().expect("stdout was piped in build_base_command");
        let stderr = child.stderr.take().expect("stderr was piped in build_base_command");

        // Spawn line-streaming tasks for each stream. Both tasks also
        // accumulate the full text so we can return it in ExecOutput
        // alongside the per-line events (callers may want both
        // streaming + the final string).
        let stdout_tx = event_tx.clone();
        let stdout_task = tokio::spawn(async move {
            let mut buf = String::new();
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                emit(
                    &stdout_tx,
                    RemoteExecEvent::CommandStdout { line: line.clone() },
                );
                buf.push_str(&line);
                buf.push('\n');
            }
            buf
        });

        let stderr_tx = event_tx.clone();
        let stderr_task = tokio::spawn(async move {
            let mut buf = String::new();
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                emit(
                    &stderr_tx,
                    RemoteExecEvent::CommandStderr { line: line.clone() },
                );
                buf.push_str(&line);
                buf.push('\n');
            }
            buf
        });

        // Wait for the child with the per-call timeout. On timeout we
        // kill the child so its file descriptors close, which lets the
        // line tasks exit cleanly.
        let status = match timeout(timeout_duration, child.wait()).await {
            Ok(Ok(s)) => s,
            Ok(Err(e)) => {
                let _ = child.kill().await;
                return Err(RemoteExecError::ConnectionFailed {
                    host: self.host.host.clone(),
                    message: format!("Failed to wait for SSH command: {}", e),
                });
            }
            Err(_) => {
                let _ = child.kill().await;
                // Drain the line tasks so they don't leak.
                let _ = stdout_task.await;
                let _ = stderr_task.await;
                emit(event_tx, RemoteExecEvent::command_end(-1, start.elapsed()));
                return Err(RemoteExecError::CommandTimeout(timeout_duration));
            }
        };

        // Drain the line tasks; they're guaranteed to finish soon now
        // that the child has exited (file descriptors closed).
        let stdout_text = stdout_task.await.unwrap_or_default();
        let stderr_text = stderr_task.await.unwrap_or_default();

        let exit_code = status.code().unwrap_or(-1);
        let duration = start.elapsed();

        // SSH-level transient errors get retried at the layer above
        // (exec_with_retry); for now we just classify so callers can
        // observe the transient flag in events if they extend the enum.
        if exit_code == 255 && is_transient_ssh_error(&stderr_text) {
            emit(event_tx, RemoteExecEvent::command_end(exit_code, duration));
            return Err(RemoteExecError::transient(
                1,
                self.config.retry.max_attempts,
                stderr_text,
            ));
        }

        emit(event_tx, RemoteExecEvent::command_end(exit_code, duration));

        Ok(ExecOutput::new(
            exit_code,
            stdout_text,
            stderr_text,
            duration,
        ))
    }

    /// Execute a command once without retry.
    async fn exec_once(&self, command: &str, timeout_duration: Duration) -> Result<ExecOutput> {
        let start = Instant::now();

        // Wrap command for the target OS.
        let wrapped_command = self.wrap_command_for_os(command);

        // Build the SSH command.
        let mut cmd = self.build_ssh_command().await?;
        cmd.arg(&wrapped_command);

        debug!(
            "Executing on {}: {} (wrapped: {})",
            self.host.host, command, wrapped_command
        );

        let mut child = cmd.spawn().map_err(|e| RemoteExecError::ConnectionFailed {
            host: self.host.host.clone(),
            message: format!("Failed to spawn SSH command: {}", e),
        })?;
        if let Err(error) = self.feed_sshpass_password_stdin(&mut child).await {
            let _ = child.kill().await;
            return Err(error);
        }

        // Execute with timeout.
        let output = timeout(timeout_duration, child.wait_with_output())
            .await
            .map_err(|_| RemoteExecError::CommandTimeout(timeout_duration))?
            .map_err(|e| RemoteExecError::ConnectionFailed {
                host: self.host.host.clone(),
                message: format!("Failed to wait for SSH command: {}", e),
            })?;

        let duration = start.elapsed();
        let stdout = String::from_utf8_lossy(&output.stdout).to_string();
        let stderr = String::from_utf8_lossy(&output.stderr).to_string();
        let exit_code = output.status.code().unwrap_or(-1);

        // Check for SSH-level failures (exit code 255 typically indicates SSH error).
        if exit_code == 255 && is_transient_ssh_error(&stderr) {
            return Err(RemoteExecError::transient(
                1, // attempt number is managed by the caller
                self.config.retry.max_attempts,
                stderr,
            ));
        }

        Ok(ExecOutput::new(exit_code, stdout, stderr, duration))
    }

    /// Start or restart the ControlMaster connection.
    ///
    /// This is useful if the connection was dropped or if you want to
    /// refresh the connection.
    pub async fn start_control_master(&self) -> Result<()> {
        if let Some(cm) = &self.control_master {
            let mut cm_guard = cm.lock().await;
            if !cm_guard.is_active() {
                cm_guard.start().await?;
            }
        }
        Ok(())
    }

    /// Stop the ControlMaster connection.
    ///
    /// After stopping, subsequent commands will establish new connections.
    pub async fn stop_control_master(&self) -> Result<()> {
        if let Some(cm) = &self.control_master {
            let mut cm_guard = cm.lock().await;
            cm_guard.stop().await?;
        }
        Ok(())
    }

    /// Check if the ControlMaster connection is active.
    pub async fn is_control_master_active(&self) -> bool {
        if let Some(cm) = &self.control_master {
            let cm_guard = cm.lock().await;
            cm_guard.is_active()
        } else {
            false
        }
    }

    /// Probe the *actual* health of the ControlMaster with `ssh -O check`.
    ///
    /// Unlike [`is_control_master_active`](Self::is_control_master_active) — which
    /// only reflects our internal bookkeeping flag — this sends a real check over
    /// the control socket, so it returns `false` once the OS-level master has gone
    /// away (peer ran `ssh -O exit`, the link dropped, the daemon host rebooted,
    /// …). It is the predicate the auto-reconnect path keys off (M7, §9). Returns
    /// `false` when no ControlMaster is configured.
    pub async fn control_master_healthy(&self) -> bool {
        if let Some(cm) = &self.control_master {
            let cm_guard = cm.lock().await;
            cm_guard.check_connection().await.unwrap_or(false)
        } else {
            false
        }
    }

    /// Force-reconnect the ControlMaster after a transient drop.
    ///
    /// Tears down any half-dead master and establishes a fresh one (see
    /// [`ControlMaster::reconnect`](crate::control_master::ControlMaster::reconnect)).
    /// The error returned on failure is the genuine SSH-level reason the host is
    /// unreachable, so an *unrecoverable* drop surfaces a truthful error rather
    /// than a misleading success. Retry/backoff around this call is the caller's
    /// responsibility (it uses [`SshConfig::retry`](crate::SshConfig)).
    pub async fn reconnect_control_master(&self) -> Result<()> {
        if let Some(cm) = &self.control_master {
            let mut cm_guard = cm.lock().await;
            cm_guard.reconnect().await
        } else {
            Ok(())
        }
    }

    /// Get the ControlMaster socket path if active.
    pub async fn control_master_socket_path(&self) -> Option<std::path::PathBuf> {
        if let Some(cm) = &self.control_master {
            let cm_guard = cm.lock().await;
            if cm_guard.is_active() {
                return Some(cm_guard.socket_path().to_path_buf());
            }
        }
        None
    }
}

#[async_trait]
impl RemoteExecutor for SshRemoteExecutor {
    async fn exec(&self, command: &str, timeout_duration: Duration) -> Result<ExecOutput> {
        info!(
            "Executing command on {}: {}",
            self.host.full_connection_string(),
            command
        );

        self.exec_with_retry(command, timeout_duration).await
    }

    async fn exec_with_options(&self, command: &str, opts: ExecOptions) -> Result<ExecOutput> {
        info!(
            "Executing command on {} (with options): {}",
            self.host.full_connection_string(),
            command
        );
        // The retry+events helper takes the channel by reference so
        // events can fire on every retry attempt without re-cloning
        // the Sender.
        self.exec_with_retry_and_events(command, opts.timeout, &opts.event_tx).await
    }

    async fn copy_to(&self, local: &Path, remote: &str) -> Result<()> {
        info!(
            "Copying {} to {}:{}",
            local.display(),
            self.host.host,
            remote
        );

        // Verify local file exists.
        if !local.exists() {
            return Err(RemoteExecError::file_copy_failed(
                local.display().to_string(),
                remote.to_string(),
                "Local file does not exist",
            ));
        }

        let mut cmd = self.build_scp_command().await?;

        // Add source (local) and destination (remote).
        cmd.arg(local);
        cmd.arg(format!("{}:{}", self.host.connection_string(), remote));

        let mut child = cmd.spawn().map_err(|e| {
            RemoteExecError::file_copy_failed(
                local.display().to_string(),
                remote.to_string(),
                format!("Failed to spawn SCP command: {}", e),
            )
        })?;
        if let Err(error) = self.feed_sshpass_password_stdin(&mut child).await {
            let _ = child.kill().await;
            return Err(RemoteExecError::file_copy_failed(
                local.display().to_string(),
                remote.to_string(),
                error.to_string(),
            ));
        }

        let output = timeout(self.config.command_timeout, child.wait_with_output())
            .await
            .map_err(|_| {
                RemoteExecError::file_copy_failed(
                    local.display().to_string(),
                    remote.to_string(),
                    format!("Copy timed out after {:?}", self.config.command_timeout),
                )
            })?
            .map_err(|e| {
                RemoteExecError::file_copy_failed(
                    local.display().to_string(),
                    remote.to_string(),
                    format!("Failed to wait for SCP command: {}", e),
                )
            })?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(RemoteExecError::file_copy_failed(
                local.display().to_string(),
                remote.to_string(),
                stderr.to_string(),
            ));
        }

        Ok(())
    }

    async fn copy_from(&self, remote: &str, local: &Path) -> Result<()> {
        info!(
            "Copying {}:{} to {}",
            self.host.host,
            remote,
            local.display()
        );

        let mut cmd = self.build_scp_command().await?;

        // Add source (remote) and destination (local).
        cmd.arg(format!("{}:{}", self.host.connection_string(), remote));
        cmd.arg(local);

        let mut child = cmd.spawn().map_err(|e| {
            RemoteExecError::file_copy_failed(
                remote.to_string(),
                local.display().to_string(),
                format!("Failed to spawn SCP command: {}", e),
            )
        })?;
        if let Err(error) = self.feed_sshpass_password_stdin(&mut child).await {
            let _ = child.kill().await;
            return Err(RemoteExecError::file_copy_failed(
                remote.to_string(),
                local.display().to_string(),
                error.to_string(),
            ));
        }

        let output = timeout(self.config.command_timeout, child.wait_with_output())
            .await
            .map_err(|_| {
                RemoteExecError::file_copy_failed(
                    remote.to_string(),
                    local.display().to_string(),
                    format!("Copy timed out after {:?}", self.config.command_timeout),
                )
            })?
            .map_err(|e| {
                RemoteExecError::file_copy_failed(
                    remote.to_string(),
                    local.display().to_string(),
                    format!("Failed to wait for SCP command: {}", e),
                )
            })?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(RemoteExecError::file_copy_failed(
                remote.to_string(),
                local.display().to_string(),
                stderr.to_string(),
            ));
        }

        Ok(())
    }

    async fn is_reachable(&self, timeout_duration: Duration) -> Result<bool> {
        debug!(
            "Checking reachability of {} (timeout: {:?})",
            self.host.host, timeout_duration
        );

        // Try to execute a simple command that works on all platforms.
        let check_command = match self.host.os {
            OperatingSystem::Linux | OperatingSystem::Macos => "echo ready",
            OperatingSystem::Windows => "Write-Output ready",
        };

        match self.exec_once(check_command, timeout_duration).await {
            Ok(output) => {
                let is_ready = output.is_success() && output.stdout_trimmed() == "ready";
                Ok(is_ready)
            }
            Err(e) => {
                debug!("Reachability check failed: {}", e);
                Ok(false)
            }
        }
    }

    fn host(&self) -> &str {
        &self.host.host
    }

    fn username(&self) -> &str {
        &self.host.username
    }

    fn description(&self) -> String {
        format!(
            "{}@{}:{} ({:?})",
            self.host.username, self.host.host, self.host.port, self.host.os
        )
    }
}

impl Drop for SshRemoteExecutor {
    fn drop(&mut self) {
        // ControlMaster cleanup is handled by its own Drop implementation.
        // We just log for debugging.
        if self.control_master.is_some() {
            debug!(
                "SshRemoteExecutor dropped for {}, ControlMaster will be cleaned up",
                self.host.host
            );
        }
    }
}

/// Escape a string for safe use in shell commands.
///
/// This wraps the string in single quotes and escapes any embedded single quotes.
/// This prevents shell injection vulnerabilities when building commands.
///
/// # Examples
///
/// ```ignore
/// assert_eq!(shell_escape("hello"), "'hello'");
/// assert_eq!(shell_escape("it's"), "'it'\\''s'");
/// ```
fn shell_escape(s: &str) -> String {
    // Replace ' with '\'' (close quote, escaped single quote, open quote).
    // Then wrap the whole thing in single quotes.
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// Escape a string for safe use in PowerShell commands.
///
/// PowerShell uses different escaping rules than Unix shells. This function
/// escapes special characters for use in a `-Command` argument.
fn powershell_escape(s: &str) -> String {
    // For PowerShell -Command, we use double quotes and escape internal double quotes.
    // We also need to escape backticks (`) which is the escape character in PowerShell.
    let escaped = s.replace('`', "``").replace('"', "`\"").replace('$', "`$");
    format!("\"{}\"", escaped)
}

/// Whether `sshpass` — required for [`AuthMethod::Password`] — is installed.
///
/// # Why not `which sshpass`
///
/// This probe used to spawn the external `which(1)` binary. That made the
/// answer depend on a tool that is not part of the question: Windows ships no
/// `which`, and minimal Nix shells frequently omit it, so the spawn failed and
/// `validate_auth` returned `RemoteExecError::Other("Failed to check for
/// sshpass: program not found")` — a report about the *probe* dressed up as a
/// report about the user's SSH configuration. Worse, it was indistinguishable
/// from a genuinely missing `sshpass`, so `SshpassNotFound` (which names the
/// real remedy) could never be produced on those hosts.
///
/// [`which::which`] performs the same `PATH` walk in-process, and on Windows
/// additionally honours `%PATHEXT%`, so a bare `sshpass` matches a
/// `sshpass.exe` install.
fn sshpass_available() -> bool {
    which::which("sshpass").is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::RemoteExecutor;

    #[cfg(unix)]
    use serial_test::serial;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    /// How long a planted fixture binary is allowed to take to start.
    ///
    /// Every use is a wait that ends as soon as the fixture responds, so this
    /// bounds a hang rather than asserting a latency. It is sized for the
    /// worst case of *launching* a process, which on a busy host is far slower
    /// than anything these fixtures actually do.
    #[cfg(unix)]
    const FIXTURE_STARTUP_BUDGET: Duration = Duration::from_secs(90);

    /// Restores an environment variable when dropped, so process-global test
    /// state cannot leak into any test that follows.
    struct EnvVarGuard {
        key: &'static str,
        original: Option<std::ffi::OsString>,
    }

    impl EnvVarGuard {
        fn set(key: &'static str, value: impl AsRef<std::ffi::OsStr>) -> Self {
            let original = std::env::var_os(key);
            std::env::set_var(key, value);
            Self { key, original }
        }
    }

    impl Drop for EnvVarGuard {
        fn drop(&mut self) {
            match &self.original {
                Some(value) => std::env::set_var(self.key, value),
                None => std::env::remove_var(self.key),
            }
        }
    }

    /// REGRESSION: password auth must be validated by a `PATH` lookup, not by
    /// spawning the external `which(1)`.
    ///
    /// `PATH` is narrowed to a single scratch directory holding a planted,
    /// executable `sshpass` and nothing else — in particular no `which`, which
    /// is asserted so the test cannot quietly stop proving anything. Copying
    /// the running test binary is what makes the fixture cross-platform:
    /// `fs::copy` carries the Unix mode bits, and on Windows the planted file
    /// is `sshpass.exe` while the probe asks for the bare `sshpass`, which is
    /// the `%PATHEXT%` case.
    ///
    /// The old implementation cannot pass this: with no `which` binary
    /// reachable the spawn fails and `validate_auth` returns
    /// `RemoteExecError::Other("Failed to check for sshpass: …")` about an
    /// `sshpass` that is plainly installed. That is the Windows behaviour
    /// verbatim — Windows ships no `which` — and it also means the accurate
    /// `SshpassNotFound` diagnostic was unreachable on such a host.
    #[tokio::test]
    #[serial_test::serial]
    async fn password_auth_validation_does_not_shell_out_to_which() {
        let tmp = tempfile::tempdir().expect("temp hermetic PATH dir");
        let planted = tmp.path().join(format!("sshpass{}", std::env::consts::EXE_SUFFIX));
        std::fs::copy(std::env::current_exe().expect("test binary path"), &planted)
            .expect("plant fake sshpass on the hermetic PATH");

        let _path = EnvVarGuard::set("PATH", tmp.path());

        assert!(
            which::which("which").is_err(),
            "the hermetic PATH {} must not contain a `which` binary, or this \
             test proves nothing",
            tmp.path().display()
        );

        let auth = AuthMethod::Password {
            password: "unused-by-this-assertion".to_owned(),
        };
        SshRemoteExecutor::validate_auth(&auth)
            .await
            .expect("planted sshpass must be detected without spawning `which`");
    }

    /// The complementary half: a genuinely absent `sshpass` must yield the
    /// specific `SshpassNotFound` diagnostic that names the remedy, never the
    /// generic `Other` that a failed probe spawn used to produce.
    #[tokio::test]
    #[serial_test::serial]
    async fn absent_sshpass_reports_sshpass_not_found_not_a_probe_failure() {
        let tmp = tempfile::tempdir().expect("temp empty PATH dir");
        let _path = EnvVarGuard::set("PATH", tmp.path());

        let auth = AuthMethod::Password {
            password: "unused-by-this-assertion".to_owned(),
        };
        let error = SshRemoteExecutor::validate_auth(&auth)
            .await
            .expect_err("an empty PATH has no sshpass");
        assert!(
            matches!(error, RemoteExecError::SshpassNotFound),
            "missing sshpass must report SshpassNotFound, got: {error:?}"
        );
    }

    fn write_command_inspection_log(label: &str, body: &str) -> std::path::PathBuf {
        let dir = std::path::Path::new("target").join("test-logs").join("ah-remote-exec");
        std::fs::create_dir_all(&dir).expect("create command inspection log dir");
        let path = dir.join(format!("{label}-{}.log", std::process::id()));
        std::fs::write(&path, body).expect("write command inspection log");
        path
    }

    fn assert_password_command_is_fd_backed(cmd: &Command, subcommand: &str, secret: &str) {
        let program = cmd.as_std().get_program().to_string_lossy().into_owned();
        let args: Vec<String> =
            cmd.as_std().get_args().map(|arg| arg.to_string_lossy().into_owned()).collect();
        let envs: Vec<(String, Option<String>)> = cmd
            .as_std()
            .get_envs()
            .map(|(key, value)| {
                (
                    key.to_string_lossy().into_owned(),
                    value.map(|value| value.to_string_lossy().into_owned()),
                )
            })
            .collect();
        let log = write_command_inspection_log(
            "build_password_auth_commands_keep_password_out_of_argv_and_env",
            &format!("program={program:?}\nargs={args:?}\nenvs={envs:?}\n"),
        );

        assert_eq!(
            program,
            "sshpass",
            "unexpected program; log={}",
            log.display()
        );
        assert!(
            args.windows(2).any(|window| window == ["-d".to_string(), "0".to_string()]),
            "sshpass must read the password from piped stdin; log={}",
            log.display()
        );
        assert!(
            args.iter().any(|arg| arg == subcommand),
            "sshpass must invoke {subcommand}; log={}",
            log.display()
        );
        assert!(
            !args.iter().any(|arg| arg == "-p" || arg == secret),
            "password auth must not put the password in argv; log={}",
            log.display()
        );
        assert!(
            !envs
                .iter()
                .any(|(key, value)| key == "SSHPASS" || value.as_deref() == Some(secret)),
            "password auth must not put the password in explicit env overrides; log={}",
            log.display()
        );
    }

    #[cfg(unix)]
    fn process_exists(pid: i32) -> bool {
        ["/bin/kill", "/usr/bin/kill"].iter().any(|kill| {
            std::process::Command::new(kill)
                .arg("-0")
                .arg(pid.to_string())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .is_ok_and(|status| status.success())
        })
    }

    /// Runs a planted fixture binary once so its first-launch cost is paid
    /// before any timed measurement, then leaves the filesystem as it found it.
    ///
    /// `marker` is the path the fixture writes as its first statement; waiting
    /// for it is what proves the process actually reached its own code rather
    /// than merely being spawned. The wait is bounded only so a fixture that
    /// never starts fails with a clear message instead of hanging the suite.
    #[cfg(unix)]
    async fn warm_up_fixture_binary(binary: &Path, marker: &Path) {
        let mut child = std::process::Command::new(binary)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn fixture for warm-up");

        let deadline = Instant::now() + FIXTURE_STARTUP_BUDGET;
        while !marker.exists() && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let started = marker.exists();

        let _ = child.kill();
        let _ = child.wait();
        let _ = std::fs::remove_file(marker);

        assert!(
            started,
            "fixture {} did not reach its first statement within {:?}",
            binary.display(),
            FIXTURE_STARTUP_BUDGET
        );
    }

    #[test]
    fn test_shell_escape() {
        assert_eq!(shell_escape("hello"), "'hello'");
        assert_eq!(shell_escape("hello world"), "'hello world'");
        assert_eq!(shell_escape("it's"), "'it'\\''s'");
        assert_eq!(shell_escape(""), "''");
        assert_eq!(shell_escape("a'b'c"), "'a'\\''b'\\''c'");
    }

    #[test]
    fn test_powershell_escape() {
        assert_eq!(powershell_escape("hello"), "\"hello\"");
        assert_eq!(powershell_escape("hello world"), "\"hello world\"");
        assert_eq!(powershell_escape("say \"hi\""), "\"say `\"hi`\"\"");
        assert_eq!(powershell_escape("$var"), "\"`$var\"");
        assert_eq!(powershell_escape("a`b"), "\"a``b\"");
    }

    #[test]
    fn test_command_wrapping_linux() {
        let host = RemoteHost::with_agent("example.com", "admin", OperatingSystem::Linux);
        let executor =
            SshRemoteExecutor::without_control_master(host, SshConfig::for_testing()).unwrap();

        let wrapped = executor.wrap_command_for_os("echo hello");
        assert!(wrapped.starts_with("bash -lc"));
        assert!(wrapped.contains("echo hello"));
    }

    #[test]
    fn test_command_wrapping_macos() {
        let host = RemoteHost::with_agent("example.com", "admin", OperatingSystem::Macos);
        let executor =
            SshRemoteExecutor::without_control_master(host, SshConfig::for_testing()).unwrap();

        let wrapped = executor.wrap_command_for_os("echo hello");
        assert!(wrapped.starts_with("zsh -lc"));
        assert!(wrapped.contains("echo hello"));
    }

    #[test]
    fn test_command_wrapping_windows() {
        let host = RemoteHost::with_agent("example.com", "admin", OperatingSystem::Windows);
        let executor =
            SshRemoteExecutor::without_control_master(host, SshConfig::for_testing()).unwrap();

        let wrapped = executor.wrap_command_for_os("Write-Output hello");
        assert!(wrapped.starts_with("powershell -NoProfile -Command"));
        assert!(wrapped.contains("Write-Output hello"));
    }

    #[test]
    fn test_executor_description() {
        let host = RemoteHost::with_agent("server.example.com", "admin", OperatingSystem::Linux)
            .with_port(2222);
        let executor =
            SshRemoteExecutor::without_control_master(host, SshConfig::default()).unwrap();

        let desc = executor.description();
        assert!(desc.contains("admin@server.example.com:2222"));
        assert!(desc.contains("Linux"));
    }

    /// REGRESSION: every key-file SSH and SCP command must offer only the
    /// named key.
    ///
    /// Without `IdentitiesOnly=yes`, `ssh`/`scp` offer every key the user's
    /// ssh-agent holds before the `-i` file, and sshd's `MaxAuthTries`
    /// disconnects with "Too many authentication failures" before the named
    /// key is tried.
    ///
    /// Issue: issues/2026-11-18-a-key-file-ssh-controlmaster-offers-the-agents-keys-first-so-loopback-ssh-tests-hit-too-many-authentication-failures.org
    ///
    /// @tag ah-remote-exec ssh-remote-sessions auth
    /// @spec specs/SSH-Remote-Sessions.md
    #[tokio::test]
    async fn key_file_commands_offer_only_the_named_key() {
        let host = RemoteHost::with_key_file(
            "server.example.com",
            "admin",
            "/keys/id_ed25519",
            OperatingSystem::Linux,
        );
        let executor =
            SshRemoteExecutor::without_control_master(host, SshConfig::for_testing()).unwrap();

        let ssh_cmd = executor.build_base_command().await.expect("build key-file SSH command");
        let scp_cmd = executor.build_scp_command().await.expect("build key-file SCP command");

        for (label, cmd) in [("ssh", &ssh_cmd), ("scp", &scp_cmd)] {
            let argv: Vec<String> =
                cmd.as_std().get_args().map(|a| a.to_string_lossy().into_owned()).collect();
            let i_idx = argv
                .iter()
                .position(|s| s == "-i")
                .unwrap_or_else(|| panic!("{label} argv has -i: {argv:?}"));
            assert_eq!(
                argv[i_idx + 1],
                "/keys/id_ed25519",
                "{label} argv: {argv:?}"
            );
            assert!(
                argv.windows(2).any(|w| w[0] == "-o" && w[1] == "IdentitiesOnly=yes"),
                "{label} key-file argv must carry `-o IdentitiesOnly=yes`: {argv:?}"
            );
        }
    }

    #[tokio::test]
    async fn build_password_auth_commands_keep_password_out_of_argv_and_env() {
        let secret = "correct-horse-battery-staple";
        let host = RemoteHost::with_password(
            "server.example.com",
            "admin",
            secret,
            OperatingSystem::Linux,
        );
        let executor =
            SshRemoteExecutor::without_control_master(host, SshConfig::for_testing()).unwrap();

        let ssh_cmd = executor.build_base_command().await.expect("build password SSH command");
        assert_password_command_is_fd_backed(&ssh_cmd, "ssh", secret);

        let scp_cmd = executor.build_scp_command().await.expect("build password SCP command");
        assert_password_command_is_fd_backed(&scp_cmd, "scp", secret);
    }

    #[cfg(unix)]
    #[tokio::test]
    #[serial]
    async fn password_auth_exec_feeds_secret_over_stdin() {
        let tmp = tempfile::tempdir().unwrap();
        let bin_dir = tmp.path().join("bin");
        std::fs::create_dir(&bin_dir).unwrap();
        let log_path = tmp.path().join("fake-sshpass.log");
        let sshpass_path = bin_dir.join("sshpass");
        std::fs::write(
            &sshpass_path,
            r#"#!/bin/sh
set -eu
printf 'args=%s\n' "$*" > "$AH_TEST_SSHPASS_LOG"
printf 'env=%s\n' "${SSHPASS-unset}" >> "$AH_TEST_SSHPASS_LOG"
IFS= read -r password
printf 'stdin=%s\n' "$password" >> "$AH_TEST_SSHPASS_LOG"
printf 'ok\n'
"#,
        )
        .unwrap();
        std::fs::set_permissions(&sshpass_path, std::fs::Permissions::from_mode(0o755)).unwrap();

        let path = format!(
            "{}:{}",
            bin_dir.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let _path_guard = EnvVarGuard::set("PATH", path);
        let _log_guard = EnvVarGuard::set("AH_TEST_SSHPASS_LOG", &log_path);

        let secret = "stdin-only-password";
        let host = RemoteHost::with_password(
            "server.example.com",
            "admin",
            secret,
            OperatingSystem::Linux,
        );
        let executor =
            SshRemoteExecutor::without_control_master(host, SshConfig::for_testing()).unwrap();

        // `exec_once` returns the moment the fixture exits, so this budget only
        // bounds a hang; it is not a latency assertion. It is generous because
        // the cost being covered is process startup, not the fixture's work:
        // macOS validates an executable on its first exec from a new path
        // through a shared, machine-wide service, and while anything else on
        // the host is exec'ing heavily that first launch can take tens of
        // seconds. A five-second budget failed here with the fixture healthy
        // and merely late.
        let output = executor.exec_once("echo remote", FIXTURE_STARTUP_BUDGET).await.unwrap();
        assert_eq!(output.exit_code, 0);
        assert_eq!(output.stdout, "ok\n");

        let log = std::fs::read_to_string(&log_path).expect("read fake sshpass log");
        let log_copy =
            write_command_inspection_log("password_auth_exec_feeds_secret_over_stdin", &log);
        let args_line = log.lines().find(|line| line.starts_with("args=")).expect("args line");
        assert!(
            !args_line.contains(secret),
            "sshpass argv must not include the password; log={}",
            log_copy.display()
        );
        assert!(
            log.lines().any(|line| line == "env=unset"),
            "sshpass env must not include SSHPASS; log={}",
            log_copy.display()
        );
        assert!(
            log.lines().any(|line| line == format!("stdin={secret}")),
            "sshpass must receive the password through stdin; log={}",
            log_copy.display()
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    #[serial]
    async fn test_ssh_timeout_reaps_spawned_child_process() {
        let tmp = tempfile::tempdir().unwrap();
        let bin_dir = tmp.path().join("bin");
        std::fs::create_dir(&bin_dir).unwrap();
        let pid_file = tmp.path().join("fake-ssh.pid");
        let ssh_path = bin_dir.join("ssh");
        std::fs::write(
            &ssh_path,
            format!(
                "#!/bin/sh\nprintf '%s\\n' $$ > '{}'\nsleep 30\n",
                pid_file.display()
            ),
        )
        .unwrap();
        let mut perms = std::fs::metadata(&ssh_path).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&ssh_path, perms).unwrap();

        let _ssh_binary_guard = EnvVarGuard::set(SSH_BINARY_ENV, &ssh_path);

        // Unlike the other fixture tests, this one deliberately waits out its
        // own timeout, so the timeout cannot simply be made generous — every
        // second spent there is a second of test runtime. That leaves the
        // fixture with a one-second window to reach its first statement, which
        // a cold first exec does not fit: macOS validates an executable on its
        // first launch from a new path through a shared machine-wide service,
        // and while anything else on the host is exec'ing heavily that can take
        // tens of seconds. The timeout would then fire and reap the fixture
        // before it ever ran, leaving no pid to check.
        //
        // So pay that cost once, up front and untimed. After this the fixture
        // starts in milliseconds and the one-second budget below measures what
        // the test is actually about: that a timed-out command kills and reaps
        // the process it spawned.
        warm_up_fixture_binary(&ssh_path, &pid_file).await;

        let host = RemoteHost::with_agent("example.com", "admin", OperatingSystem::Linux);
        let executor =
            SshRemoteExecutor::without_control_master(host, SshConfig::for_testing()).unwrap();

        let result = executor.exec("echo should-time-out", Duration::from_secs(1)).await;
        assert!(
            matches!(result, Err(RemoteExecError::CommandTimeout(_))),
            "expected SSH command timeout, got {result:?}"
        );

        let pid: i32 = std::fs::read_to_string(&pid_file)
            .expect("fake ssh should write its pid before timeout")
            .trim()
            .parse()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while process_exists(pid) && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(
            !process_exists(pid),
            "timed out waiting for fake ssh child {pid} to be reaped"
        );
    }
}
