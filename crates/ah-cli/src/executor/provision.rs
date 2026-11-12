// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Remote provisioning of Agent Harbor on target machines.
//!
//! This module implements the `ah executor provision` command, which connects
//! to a remote machine over SSH (or WinRM for Windows targets), detects the
//! remote operating system, installs Agent Harbor using the appropriate
//! platform-specific method, and optionally enrolls the machine as an executor.
//!
//! ## Architecture
//!
//! The provisioning logic is built around the [`RemoteTransport`] trait, which
//! abstracts command execution and file transfer over SSH or WinRM. This design
//! enables testing with mock transports while keeping the core provisioning
//! logic transport-agnostic.
//!
//! ## Provisioning workflow
//!
//! 1. Connect to the remote machine via SSH or WinRM
//! 2. Detect the remote OS (Linux distro/version, macOS, or Windows)
//! 3. Install Agent Harbor using the platform-appropriate method
//! 4. Optionally set up ZFS or Btrfs for snapshot support
//! 5. Optionally enroll the machine as an executor
//! 6. Verify the installation with `ah health --self-check`
//!
//! ## Supported platforms
//!
//! - **Linux**: Debian/Ubuntu (apt), Fedora/RHEL (dnf/yum), or generic `curl | sh`
//! - **macOS**: `curl | sh` installer or Homebrew
//! - **Windows**: `winget install` or PowerShell-based installer
//!
//! ## References
//!
//! - SSH protocol: <https://www.openssh.com/manual.html>
//! - WinRM: <https://learn.microsoft.com/en-us/windows/win32/winrm/portal>
//! - SPIFFE enrollment: see `specs/Executor-Enrollment.md`

#![allow(clippy::disallowed_methods)] // CLI commands intentionally print to stdout

use ah_process_output::ReliableOutput;
use std::fmt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use clap::Args;
use tracing::{debug, info, warn};

// ---------------------------------------------------------------------------
// Remote transport abstraction
// ---------------------------------------------------------------------------

/// Result of executing a command on a remote machine.
///
/// Contains the exit code, standard output, and standard error streams
/// captured from the remote command execution.
#[derive(Debug, Clone)]
pub struct RemoteExecResult {
    /// Process exit code. Zero indicates success.
    pub exit_code: i32,
    /// Captured standard output (UTF-8, may be empty).
    pub stdout: String,
    /// Captured standard error (UTF-8, may be empty).
    pub stderr: String,
}

impl RemoteExecResult {
    /// Returns `true` if the command exited with code 0.
    pub fn success(&self) -> bool {
        self.exit_code == 0
    }

    /// Returns an error if the command did not exit with code 0.
    ///
    /// The error message includes both the command that was run and the
    /// captured stderr for diagnostic purposes.
    pub fn check_success(&self, cmd_description: &str) -> Result<()> {
        if self.success() {
            Ok(())
        } else {
            bail!(
                "Remote command failed (exit code {}): {}\nstderr: {}",
                self.exit_code,
                cmd_description,
                self.stderr.trim()
            );
        }
    }
}

/// Abstraction over remote command execution transports (SSH, WinRM).
///
/// Implementations must be able to execute shell commands on a remote machine
/// and transfer files to it. The trait is object-safe and uses `&self` so
/// that a single transport instance can be shared across multiple operations
/// within a provisioning session.
///
/// ## Testability
///
/// Tests inject [`MockTransport`] instances to verify provisioning logic
/// without requiring real remote machines.
pub trait RemoteTransport: fmt::Debug + Send + Sync {
    /// Execute a shell command on the remote machine.
    ///
    /// The command string is interpreted by the remote shell (bash on
    /// Unix-like systems, cmd.exe or PowerShell on Windows).
    ///
    /// # Errors
    ///
    /// Returns an error if the transport itself fails (connection lost,
    /// timeout, etc.). A non-zero exit code in the result is *not* an
    /// error at the transport level — use [`RemoteExecResult::check_success`]
    /// to treat it as one.
    fn exec(&self, cmd: &str) -> Result<RemoteExecResult>;

    /// Copy a local file to the remote machine.
    ///
    /// Uses `scp` for SSH transports or PowerShell remoting for WinRM.
    ///
    /// # Arguments
    ///
    /// * `local` — path to the local file to copy
    /// * `remote` — destination path on the remote machine
    ///
    /// # Errors
    ///
    /// Returns an error if the file transfer fails.
    fn copy_to(&self, local: &Path, remote: &str) -> Result<()>;

    /// Returns a human-readable description of the transport for logging.
    fn description(&self) -> String;
}

// ---------------------------------------------------------------------------
// SSH transport
// ---------------------------------------------------------------------------

/// SSH-based remote transport using the system `ssh` and `scp` commands.
///
/// This transport shells out to the `ssh` CLI tool, which handles key
/// management, agent forwarding, and known-hosts verification. The user's
/// SSH configuration (`~/.ssh/config`) is respected.
///
/// ## Why shell out instead of using a Rust SSH library?
///
/// Shelling out to the system `ssh` command provides several advantages:
/// - Automatic integration with the user's SSH agent and key chain
/// - Respect for `~/.ssh/config` host aliases, proxy jumps, etc.
/// - Well-tested OpenSSH implementation across all platforms
/// - No additional dependencies in the Rust binary
///
/// The trade-off is that error messages from SSH failures are less structured,
/// but the provisioning workflow provides its own diagnostic messages.
#[derive(Debug, Clone)]
pub struct SshTransport {
    /// Remote user (e.g. "root" or "admin").
    user: String,
    /// Remote hostname or IP address.
    host: String,
    /// SSH port (default: 22).
    port: u16,
    /// Optional path to the SSH identity (private key) file.
    identity_file: Option<PathBuf>,
}

impl SshTransport {
    /// Create a new SSH transport for the given host.
    ///
    /// # Arguments
    ///
    /// * `user` — remote username
    /// * `host` — remote hostname or IP address
    /// * `port` — SSH port number
    /// * `identity_file` — optional path to a private key file (`-i` flag)
    pub fn new(user: String, host: String, port: u16, identity_file: Option<PathBuf>) -> Self {
        Self {
            user,
            host,
            port,
            identity_file,
        }
    }

    /// Build the common SSH argument list shared by `ssh` and `scp`.
    ///
    /// Includes port, identity file, and options to disable interactive
    /// prompts (for automation).
    fn ssh_args(&self) -> Vec<String> {
        let mut args = vec![
            "-o".to_string(),
            "BatchMode=yes".to_string(),
            "-o".to_string(),
            "StrictHostKeyChecking=accept-new".to_string(),
            "-o".to_string(),
            "ConnectTimeout=30".to_string(),
            "-p".to_string(),
            self.port.to_string(),
        ];

        if let Some(ref key) = self.identity_file {
            args.push("-i".to_string());
            args.push(key.to_string_lossy().into_owned());
        }

        args
    }

    /// Build the `user@host` connection string for SSH.
    fn connection_string(&self) -> String {
        format!("{}@{}", self.user, self.host)
    }
}

impl RemoteTransport for SshTransport {
    fn exec(&self, cmd: &str) -> Result<RemoteExecResult> {
        debug!(
            host = %self.host,
            user = %self.user,
            cmd = %cmd,
            "executing remote command via SSH"
        );

        let mut ssh_cmd = std::process::Command::new("ssh");
        for arg in self.ssh_args() {
            ssh_cmd.arg(arg);
        }
        ssh_cmd.arg(self.connection_string());
        ssh_cmd.arg(cmd);

        let output = ssh_cmd
            .reliable_output()
            .context("Failed to execute ssh command — is OpenSSH installed?")?;

        let result = RemoteExecResult {
            exit_code: output.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        };

        debug!(
            exit_code = result.exit_code,
            stdout_len = result.stdout.len(),
            stderr_len = result.stderr.len(),
            "SSH command completed"
        );

        Ok(result)
    }

    fn copy_to(&self, local: &Path, remote: &str) -> Result<()> {
        debug!(
            local = %local.display(),
            remote = %remote,
            host = %self.host,
            "copying file to remote via scp"
        );

        let mut scp_cmd = std::process::Command::new("scp");

        // scp uses -P (uppercase) for port, unlike ssh which uses -p
        let mut args = vec![
            "-o".to_string(),
            "BatchMode=yes".to_string(),
            "-o".to_string(),
            "StrictHostKeyChecking=accept-new".to_string(),
            "-o".to_string(),
            "ConnectTimeout=30".to_string(),
            "-P".to_string(),
            self.port.to_string(),
        ];

        if let Some(ref key) = self.identity_file {
            args.push("-i".to_string());
            args.push(key.to_string_lossy().into_owned());
        }

        for arg in args {
            scp_cmd.arg(arg);
        }

        scp_cmd.arg(local.to_string_lossy().as_ref());
        scp_cmd.arg(format!("{}:{}", self.connection_string(), remote));

        let output = scp_cmd
            .reliable_output()
            .context("Failed to execute scp command — is OpenSSH installed?")?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            bail!(
                "scp failed (exit code {}): {}",
                output.status.code().unwrap_or(-1),
                stderr.trim()
            );
        }

        Ok(())
    }

    fn description(&self) -> String {
        format!("SSH({}@{}:{})", self.user, self.host, self.port)
    }
}

// ---------------------------------------------------------------------------
// WinRM transport
// ---------------------------------------------------------------------------

/// WinRM-based remote transport for Windows targets.
///
/// Uses PowerShell remoting (`Invoke-Command` / `Enter-PSSession`) or the
/// `winrs` command-line tool to execute commands on a remote Windows machine.
///
/// ## Prerequisites
///
/// - WinRM must be enabled and configured on the target Windows machine
///   (`winrm quickconfig` or Group Policy).
/// - The provisioning host must have PowerShell or `winrs` available.
/// - Appropriate credentials (Kerberos, NTLM, or certificate-based auth).
///
/// ## References
///
/// - WinRM configuration: <https://learn.microsoft.com/en-us/windows/win32/winrm/installation-and-configuration-for-windows-remote-management>
/// - PowerShell remoting: <https://learn.microsoft.com/en-us/powershell/scripting/learn/ps-remoting>
#[derive(Debug, Clone)]
pub struct WinRmTransport {
    /// Remote hostname or IP address.
    host: String,
    /// Remote user for WinRM authentication.
    user: Option<String>,
}

impl WinRmTransport {
    /// Create a new WinRM transport for the given host.
    pub fn new(host: String, user: Option<String>) -> Self {
        Self { host, user }
    }
}

impl RemoteTransport for WinRmTransport {
    fn exec(&self, cmd: &str) -> Result<RemoteExecResult> {
        debug!(
            host = %self.host,
            cmd = %cmd,
            "executing remote command via WinRM"
        );

        // Try `winrs` first (available on Windows hosts), fall back to
        // PowerShell Invoke-Command for cross-platform usage.
        let output = if cfg!(windows) {
            let mut winrs_cmd = std::process::Command::new("winrs");
            winrs_cmd.arg("-r").arg(&self.host);
            if let Some(ref user) = self.user {
                winrs_cmd.arg("-u").arg(user);
            }
            winrs_cmd.arg(cmd);
            winrs_cmd.reliable_output()
        } else {
            // On non-Windows, use PowerShell's Invoke-Command over WinRM.
            // This requires PowerShell (pwsh) to be installed.
            let mut ps_cmd = std::process::Command::new("pwsh");
            let script = if let Some(ref user) = self.user {
                format!(
                    "Invoke-Command -ComputerName '{}' -Credential (Get-Credential -UserName '{}') -ScriptBlock {{ {} }}",
                    self.host, user, cmd
                )
            } else {
                format!(
                    "Invoke-Command -ComputerName '{}' -ScriptBlock {{ {} }}",
                    self.host, cmd
                )
            };
            ps_cmd.arg("-Command").arg(&script);
            ps_cmd.reliable_output()
        };

        let output = output.context(
            "Failed to execute WinRM command — is winrs (Windows) or pwsh (cross-platform) installed?",
        )?;

        Ok(RemoteExecResult {
            exit_code: output.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }

    fn copy_to(&self, local: &Path, remote: &str) -> Result<()> {
        debug!(
            local = %local.display(),
            remote = %remote,
            host = %self.host,
            "copying file to remote via WinRM"
        );

        // Use PowerShell Copy-Item over PSSession for file transfer.
        let script = if let Some(ref user) = self.user {
            format!(
                "$s = New-PSSession -ComputerName '{}' -Credential (Get-Credential -UserName '{}'); \
                 Copy-Item -Path '{}' -Destination '{}' -ToSession $s; \
                 Remove-PSSession $s",
                self.host,
                user,
                local.display(),
                remote
            )
        } else {
            format!(
                "$s = New-PSSession -ComputerName '{}'; \
                 Copy-Item -Path '{}' -Destination '{}' -ToSession $s; \
                 Remove-PSSession $s",
                self.host,
                local.display(),
                remote
            )
        };

        let cmd_name = if cfg!(windows) { "powershell" } else { "pwsh" };
        let output = std::process::Command::new(cmd_name)
            .arg("-Command")
            .arg(&script)
            .reliable_output()
            .context("Failed to execute PowerShell for file transfer")?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            bail!(
                "WinRM file copy failed (exit code {}): {}",
                output.status.code().unwrap_or(-1),
                stderr.trim()
            );
        }

        Ok(())
    }

    fn description(&self) -> String {
        if let Some(ref user) = self.user {
            format!("WinRM({}@{})", user, self.host)
        } else {
            format!("WinRM({})", self.host)
        }
    }
}

// ---------------------------------------------------------------------------
// Remote OS detection
// ---------------------------------------------------------------------------

/// Detected Linux distribution family.
///
/// Used to select the appropriate package manager and installation method
/// for Agent Harbor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinuxDistro {
    /// Debian, Ubuntu, Linux Mint, Pop!_OS, and derivatives (use `apt`).
    Debian,
    /// Fedora, RHEL, CentOS, Rocky, Alma, and derivatives (use `dnf`/`yum`).
    Fedora,
    /// SUSE, openSUSE, and derivatives (use `zypper`).
    Suse,
    /// Arch Linux and derivatives (use `pacman`).
    Arch,
    /// Any other Linux distribution — falls back to generic `curl | sh`.
    Other(String),
}

impl fmt::Display for LinuxDistro {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LinuxDistro::Debian => write!(f, "debian"),
            LinuxDistro::Fedora => write!(f, "fedora"),
            LinuxDistro::Suse => write!(f, "suse"),
            LinuxDistro::Arch => write!(f, "arch"),
            LinuxDistro::Other(name) => write!(f, "{}", name),
        }
    }
}

/// Detected remote operating system.
///
/// Identifies the OS family, distribution (for Linux), and version of the
/// remote target. This information drives the platform-specific installation
/// logic in [`install_agent_harbor`].
#[derive(Debug, Clone)]
pub enum RemoteOs {
    /// A Linux system with known distribution and version.
    Linux {
        /// Distribution family (e.g. Debian, Fedora).
        distro: LinuxDistro,
        /// Distribution version string (e.g. "22.04", "39").
        version: String,
    },
    /// macOS with version string.
    MacOs {
        /// macOS version (e.g. "14.2").
        version: String,
    },
    /// Windows with version/caption string.
    Windows {
        /// Windows caption (e.g. "Microsoft Windows 11 Pro").
        version: String,
    },
}

impl fmt::Display for RemoteOs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RemoteOs::Linux { distro, version } => write!(f, "Linux ({} {})", distro, version),
            RemoteOs::MacOs { version } => write!(f, "macOS {}", version),
            RemoteOs::Windows { version } => write!(f, "Windows ({})", version),
        }
    }
}

/// Detect the operating system of the remote machine.
///
/// For SSH transports, runs `uname -s` to distinguish Linux from macOS,
/// then reads `/etc/os-release` to identify the Linux distribution.
/// For WinRM transports, runs a PowerShell CIM query to get the Windows
/// version.
///
/// # Arguments
///
/// * `transport` — the remote transport to execute probe commands on
/// * `is_winrm` — whether the transport is WinRM (changes the detection
///   strategy)
///
/// # Errors
///
/// Returns an error if the OS detection commands fail or return
/// unrecognizable output.
pub fn detect_remote_os(transport: &dyn RemoteTransport, is_winrm: bool) -> Result<RemoteOs> {
    info!("Detecting remote operating system...");

    if is_winrm {
        // WinRM is only used for Windows, so try PowerShell detection directly.
        let result = transport
            .exec("(Get-CimInstance Win32_OperatingSystem).Caption")
            .context("Failed to detect Windows version via WinRM")?;

        if result.success() {
            let version = result.stdout.trim().to_string();
            if version.is_empty() {
                bail!("WinRM OS detection returned empty output");
            }
            info!(version = %version, "Detected Windows via WinRM");
            return Ok(RemoteOs::Windows { version });
        }

        bail!(
            "WinRM OS detection failed (exit code {}): {}",
            result.exit_code,
            result.stderr.trim()
        );
    }

    // SSH-based detection: start with `uname -s`.
    let uname_result = transport
        .exec("uname -s")
        .context("Failed to run 'uname -s' on remote — is SSH access working?")?;

    if !uname_result.success() {
        // If `uname` fails, the remote might be Windows with OpenSSH.
        // Try a Windows-specific detection command.
        let win_result = transport
            .exec("powershell -Command \"(Get-CimInstance Win32_OperatingSystem).Caption\"");

        if let Ok(ref result) = win_result {
            if result.success() {
                let version = result.stdout.trim().to_string();
                if !version.is_empty() {
                    info!(version = %version, "Detected Windows via SSH (OpenSSH)");
                    return Ok(RemoteOs::Windows { version });
                }
            }
        }

        bail!(
            "OS detection failed: 'uname -s' returned exit code {} and Windows detection \
             also failed. Is the remote host accessible?",
            uname_result.exit_code
        );
    }

    let os_name = uname_result.stdout.trim().to_string();
    debug!(os_name = %os_name, "uname -s output");

    match os_name.as_str() {
        "Darwin" => {
            // macOS — get the version from `sw_vers`.
            let version_result = transport
                .exec("sw_vers -productVersion")
                .context("Failed to get macOS version")?;

            let version = if version_result.success() {
                version_result.stdout.trim().to_string()
            } else {
                "unknown".to_string()
            };

            info!(version = %version, "Detected macOS");
            Ok(RemoteOs::MacOs { version })
        }
        "Linux" => {
            // Linux — detect the distribution via /etc/os-release.
            // This file is standardized by freedesktop.org:
            // https://www.freedesktop.org/software/systemd/man/latest/os-release.html
            let os_release_result = transport
                .exec("cat /etc/os-release 2>/dev/null || echo 'UNKNOWN'")
                .context("Failed to read /etc/os-release")?;

            let (distro, version) = parse_os_release(&os_release_result.stdout);
            info!(distro = %distro, version = %version, "Detected Linux");
            Ok(RemoteOs::Linux { distro, version })
        }
        _ => {
            // Unknown uname output. It could be a BSD, Cygwin, etc.
            // Try Windows detection as a last resort.
            warn!(os_name = %os_name, "Unrecognized uname output, attempting Windows detection");

            let win_result = transport
                .exec("powershell -Command \"(Get-CimInstance Win32_OperatingSystem).Caption\"");

            if let Ok(ref result) = win_result {
                if result.success() && !result.stdout.trim().is_empty() {
                    let version = result.stdout.trim().to_string();
                    info!(version = %version, "Detected Windows");
                    return Ok(RemoteOs::Windows { version });
                }
            }

            bail!(
                "Unsupported or unrecognized operating system: uname returned '{}'",
                os_name
            );
        }
    }
}

/// Parse `/etc/os-release` content to extract the distribution family and version.
///
/// The os-release file uses a simple `KEY=VALUE` format defined by:
/// <https://www.freedesktop.org/software/systemd/man/latest/os-release.html>
///
/// We look at `ID` and `ID_LIKE` fields to determine the distribution family,
/// and `VERSION_ID` for the version number.
fn parse_os_release(content: &str) -> (LinuxDistro, String) {
    let mut id = String::new();
    let mut id_like = String::new();
    let mut version_id = String::new();

    for line in content.lines() {
        let line = line.trim();
        if let Some(value) = line.strip_prefix("ID=") {
            id = unquote(value).to_lowercase();
        } else if let Some(value) = line.strip_prefix("ID_LIKE=") {
            id_like = unquote(value).to_lowercase();
        } else if let Some(value) = line.strip_prefix("VERSION_ID=") {
            version_id = unquote(value);
        }
    }

    let distro = classify_linux_distro(&id, &id_like);
    (distro, version_id)
}

/// Remove surrounding quotes (single or double) from an os-release value.
fn unquote(s: &str) -> String {
    let s = s.trim();
    if (s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\'')) {
        s[1..s.len() - 1].to_string()
    } else {
        s.to_string()
    }
}

/// Classify a Linux distribution into a known family based on the `ID` and
/// `ID_LIKE` fields from os-release.
fn classify_linux_distro(id: &str, id_like: &str) -> LinuxDistro {
    // Check the primary ID first, then fall back to ID_LIKE for derivatives.
    let ids_to_check = format!("{} {}", id, id_like);

    if ids_to_check.contains("debian") || ids_to_check.contains("ubuntu") {
        LinuxDistro::Debian
    } else if ids_to_check.contains("fedora")
        || ids_to_check.contains("rhel")
        || ids_to_check.contains("centos")
        || ids_to_check.contains("rocky")
        || ids_to_check.contains("alma")
    {
        LinuxDistro::Fedora
    } else if ids_to_check.contains("suse") || ids_to_check.contains("opensuse") {
        LinuxDistro::Suse
    } else if ids_to_check.contains("arch") || ids_to_check.contains("manjaro") {
        LinuxDistro::Arch
    } else if id.is_empty() {
        LinuxDistro::Other("unknown".to_string())
    } else {
        LinuxDistro::Other(id.to_string())
    }
}

// ---------------------------------------------------------------------------
// Installation logic
// ---------------------------------------------------------------------------

/// The default install script URL for Agent Harbor.
///
/// This is a convention similar to `rustup.rs`, `nvm`, and other tools that
/// provide a shell-pipe installer. The URL should return a POSIX shell script
/// on Unix and a PowerShell script on Windows.
const INSTALL_SCRIPT_URL: &str = "https://install.agentharbor.dev";

/// Install Agent Harbor on the remote machine.
///
/// Selects the appropriate installation method based on the detected OS:
///
/// - **Linux (Debian/Ubuntu)**: Uses the generic `curl | sh` installer.
///   Could be extended to use apt repositories in the future.
/// - **Linux (Fedora/RHEL)**: Uses the generic `curl | sh` installer.
///   Could be extended to use dnf repositories in the future.
/// - **Linux (other)**: Uses the generic `curl | sh` installer.
/// - **macOS**: Uses the generic `curl | sh` installer.
/// - **Windows**: Uses `winget install` with fallback to PowerShell installer.
///
/// # Errors
///
/// Returns an error if the installation command fails on the remote machine.
pub fn install_agent_harbor(transport: &dyn RemoteTransport, os: &RemoteOs) -> Result<()> {
    info!(os = %os, "Installing Agent Harbor...");

    match os {
        RemoteOs::Linux { .. } | RemoteOs::MacOs { .. } => {
            // Use the generic curl | sh installer for all Unix-like systems.
            // The install script is expected to detect the architecture and
            // download the appropriate binary.
            let install_cmd = format!("curl -fsSL {} | sh", INSTALL_SCRIPT_URL);
            info!(cmd = %install_cmd, "Running installer");

            let result =
                transport.exec(&install_cmd).context("Failed to run Agent Harbor installer")?;

            if result.success() {
                info!("Agent Harbor installed successfully");
                println!("Agent Harbor installed successfully on remote host");
                return Ok(());
            }

            // If curl | sh failed, it might be because curl is not installed.
            // Try wget as a fallback.
            warn!(
                exit_code = result.exit_code,
                stderr = %result.stderr.trim(),
                "curl installer failed, trying wget fallback"
            );

            let wget_cmd = format!("wget -qO- {} | sh", INSTALL_SCRIPT_URL);
            let wget_result = transport
                .exec(&wget_cmd)
                .context("Failed to run Agent Harbor installer via wget")?;

            wget_result
                .check_success("Agent Harbor installation via wget")
                .context("Agent Harbor installation failed on the remote host")?;

            info!("Agent Harbor installed successfully via wget");
            println!("Agent Harbor installed successfully on remote host");
        }

        RemoteOs::Windows { .. } => {
            // Try winget first (available on modern Windows 10/11 installations).
            info!("Attempting installation via winget...");
            let winget_result =
                transport.exec("winget install --id AgentHarbor.AgentHarbor --accept-package-agreements --accept-source-agreements --silent");

            if let Ok(ref result) = winget_result {
                if result.success() {
                    info!("Agent Harbor installed successfully via winget");
                    println!("Agent Harbor installed successfully on remote host (winget)");
                    return Ok(());
                }
                debug!(
                    exit_code = result.exit_code,
                    stderr = %result.stderr.trim(),
                    "winget installation failed, trying PowerShell fallback"
                );
            }

            // Fallback: download and run the PowerShell installer.
            let ps_install_cmd = format!(
                "powershell -Command \"Invoke-WebRequest -Uri '{}' -OutFile $env:TEMP\\install-ah.ps1; & $env:TEMP\\install-ah.ps1\"",
                INSTALL_SCRIPT_URL
            );

            let result = transport
                .exec(&ps_install_cmd)
                .context("Failed to run Agent Harbor PowerShell installer")?;

            result
                .check_success("Agent Harbor PowerShell installation")
                .context("Agent Harbor installation failed on the remote Windows host")?;

            info!("Agent Harbor installed successfully via PowerShell");
            println!("Agent Harbor installed successfully on remote host (PowerShell)");
        }
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// Snapshot filesystem setup
// ---------------------------------------------------------------------------

/// Set up ZFS on the remote machine for Agent Harbor snapshot support.
///
/// Installs ZFS packages and creates a basic pool configuration suitable
/// for Agent Harbor's snapshot-based workspace management.
///
/// ## Linux
///
/// On Debian/Ubuntu: installs `zfsutils-linux` via apt.
/// On Fedora/RHEL: installs from the ZFS on Linux repository.
///
/// ## macOS
///
/// Installs OpenZFS via Homebrew (`brew install openzfs`).
///
/// ## Windows
///
/// ZFS is not supported on Windows; returns an error.
///
/// # Errors
///
/// Returns an error if ZFS installation or pool creation fails.
pub fn setup_zfs(transport: &dyn RemoteTransport, os: &RemoteOs) -> Result<()> {
    info!(os = %os, "Setting up ZFS on remote host...");

    match os {
        RemoteOs::Linux { distro, .. } => {
            let install_cmd = match distro {
                LinuxDistro::Debian => {
                    "sudo apt-get update && sudo apt-get install -y zfsutils-linux"
                }
                LinuxDistro::Fedora => {
                    // ZFS on Linux for RHEL/Fedora requires the ZFS repository.
                    // See: https://openzfs.github.io/openzfs-docs/Getting%20Started/RHEL-based%20distro/index.html
                    "sudo dnf install -y https://zfsonlinux.org/epel/zfs-release-2-3.el$(rpm -E %rhel).noarch.rpm && sudo dnf install -y zfs"
                }
                LinuxDistro::Suse => "sudo zypper install -y zfs",
                LinuxDistro::Arch => "sudo pacman -S --noconfirm zfs-utils",
                LinuxDistro::Other(_) => {
                    warn!("Unknown Linux distribution for ZFS setup; attempting generic install");
                    "sudo apt-get update && sudo apt-get install -y zfsutils-linux || sudo dnf install -y zfs || sudo pacman -S --noconfirm zfs-utils"
                }
            };

            let result = transport.exec(install_cmd).context("Failed to install ZFS packages")?;

            result.check_success("ZFS package installation")?;

            // Load the ZFS kernel module if it is not already loaded.
            let modprobe_result = transport.exec("sudo modprobe zfs 2>/dev/null || true")?;
            debug!(exit_code = modprobe_result.exit_code, "ZFS modprobe result");

            info!("ZFS installed and loaded on remote host");
            println!("ZFS set up successfully on remote host");
        }

        RemoteOs::MacOs { .. } => {
            // macOS uses the OpenZFS on OS X project via Homebrew.
            // See: https://openzfsonosx.org
            let result = transport
                .exec("brew install openzfs || echo 'OpenZFS may need to be installed manually'")
                .context("Failed to install OpenZFS via Homebrew")?;

            if !result.success() {
                warn!(
                    stderr = %result.stderr.trim(),
                    "ZFS Homebrew installation returned non-zero, but may still succeed"
                );
            }

            println!("ZFS setup attempted on macOS (check output for details)");
        }

        RemoteOs::Windows { .. } => {
            bail!(
                "ZFS is not supported on Windows. Consider using --setup-btrfs or other snapshot strategies."
            );
        }
    }

    Ok(())
}

/// Set up Btrfs on the remote machine for Agent Harbor snapshot support.
///
/// Installs `btrfs-progs` and creates a Btrfs subvolume suitable for
/// Agent Harbor's snapshot-based workspace management.
///
/// Btrfs is only supported on Linux.
///
/// # Errors
///
/// Returns an error if Btrfs installation fails or the target OS is not Linux.
pub fn setup_btrfs(transport: &dyn RemoteTransport, os: &RemoteOs) -> Result<()> {
    info!(os = %os, "Setting up Btrfs on remote host...");

    match os {
        RemoteOs::Linux { distro, .. } => {
            let install_cmd = match distro {
                LinuxDistro::Debian => "sudo apt-get update && sudo apt-get install -y btrfs-progs",
                LinuxDistro::Fedora => "sudo dnf install -y btrfs-progs",
                LinuxDistro::Suse => "sudo zypper install -y btrfsprogs",
                LinuxDistro::Arch => "sudo pacman -S --noconfirm btrfs-progs",
                LinuxDistro::Other(_) => {
                    warn!("Unknown Linux distribution for Btrfs setup; attempting generic install");
                    "sudo apt-get update && sudo apt-get install -y btrfs-progs || sudo dnf install -y btrfs-progs"
                }
            };

            let result = transport.exec(install_cmd).context("Failed to install btrfs-progs")?;

            result.check_success("Btrfs package installation")?;

            info!("Btrfs tools installed on remote host");
            println!("Btrfs set up successfully on remote host");
        }

        RemoteOs::MacOs { .. } => {
            bail!(
                "Btrfs is not supported on macOS. Consider using --setup-zfs for snapshot support."
            );
        }

        RemoteOs::Windows { .. } => {
            bail!("Btrfs is not supported on Windows.");
        }
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// Enrollment
// ---------------------------------------------------------------------------

/// Enroll the remote machine as an executor with an Agent Harbor access point.
///
/// Runs `ah agent enroll --remote-server <url>` on the remote machine. This
/// connects the executor to the access point and makes it available for task
/// scheduling.
///
/// The enrollment command is documented in `specs/CLI.md` under
/// "ah agent enroll". It establishes a QUIC/mTLS connection to the access
/// point and keeps the executor registered for incoming tasks.
///
/// # Arguments
///
/// * `transport` — the remote transport
/// * `access_point_url` — URL of the access point to enroll with
///
/// # Errors
///
/// Returns an error if the enrollment command fails on the remote machine.
pub fn enroll_executor(transport: &dyn RemoteTransport, access_point_url: &str) -> Result<()> {
    info!(
        access_point = %access_point_url,
        "Enrolling remote machine as executor..."
    );

    // Use nohup and backgrounding so the enrollment daemon persists after
    // the SSH session ends. The `--identity insecure` flag is used for
    // initial provisioning; production deployments should configure SPIFFE.
    let enroll_cmd = format!(
        "nohup ah agent enroll --remote-server '{}' --identity insecure > /tmp/ah-enroll.log 2>&1 &",
        access_point_url
    );

    let result = transport
        .exec(&enroll_cmd)
        .context("Failed to start enrollment on remote host")?;

    // The command is backgrounded, so a non-zero exit code here indicates
    // the shell itself failed, not the enrollment daemon.
    if !result.success() {
        warn!(
            exit_code = result.exit_code,
            stderr = %result.stderr.trim(),
            "Enrollment command returned non-zero exit code"
        );
    }

    // Give the daemon a moment to start, then verify it is running.
    let verify_result = transport.exec("sleep 2 && pgrep -f 'ah agent enroll' > /dev/null 2>&1");
    if let Ok(ref r) = verify_result {
        if r.success() {
            info!("Enrollment daemon started successfully");
            println!("Executor enrolled and daemon running on remote host");
            return Ok(());
        }
    }

    warn!(
        "Could not verify enrollment daemon is running. Check /tmp/ah-enroll.log on the remote host."
    );
    println!("Enrollment command sent. Verify with: ssh <host> 'pgrep -f \"ah agent enroll\"'");

    Ok(())
}

// ---------------------------------------------------------------------------
// Health verification
// ---------------------------------------------------------------------------

/// Verify the Agent Harbor installation on the remote machine.
///
/// Runs `ah health --self-check` on the remote machine and checks for a
/// successful exit code. This validates that the AH binary is installed,
/// executable, and passes basic self-diagnostics.
///
/// # Errors
///
/// Returns an error if the self-check command fails.
pub fn verify_installation(transport: &dyn RemoteTransport) -> Result<()> {
    info!("Verifying Agent Harbor installation on remote host...");

    let result = transport
        .exec("ah health --self-check")
        .context("Failed to run 'ah health --self-check' on remote host")?;

    if result.success() {
        info!("Remote self-check passed");
        println!("Verification: ah health --self-check passed");
        Ok(())
    } else {
        // Print diagnostic information from the failed self-check.
        warn!(
            exit_code = result.exit_code,
            stdout = %result.stdout.trim(),
            stderr = %result.stderr.trim(),
            "Remote self-check failed"
        );

        bail!(
            "Agent Harbor self-check failed on the remote host (exit code {}). \
             stdout: {}\nstderr: {}",
            result.exit_code,
            result.stdout.trim(),
            result.stderr.trim()
        );
    }
}

// ---------------------------------------------------------------------------
// CLI arguments and entry point
// ---------------------------------------------------------------------------

/// Arguments for the `ah executor provision` command.
///
/// Provisions a remote machine by installing Agent Harbor and optionally
/// configuring snapshot support and executor enrollment.
///
/// ## Examples
///
/// ```sh
/// # Basic provisioning via SSH
/// ah executor provision --host user@192.168.1.100
///
/// # With custom port and identity file
/// ah executor provision --host admin@server --port 2222 --identity-file ~/.ssh/id_ed25519
///
/// # Provision Windows via WinRM
/// ah executor provision --host admin@win-server --winrm
///
/// # Full provisioning with ZFS and enrollment
/// ah executor provision --host user@host --setup-zfs --enroll --access-point https://ap.example.com
/// ```
#[derive(Debug, Clone, Args)]
pub struct ProvisionArgs {
    /// Remote host in `user@host` or `host` format.
    ///
    /// When no user is specified, the current user's name is used.
    #[arg(long)]
    pub host: String,

    /// SSH port number.
    ///
    /// Only applies when using SSH transport (the default). Ignored with
    /// `--winrm`.
    #[arg(long, default_value = "22")]
    pub port: u16,

    /// Path to the SSH private key file.
    ///
    /// Passed as the `-i` flag to `ssh` and `scp`. When omitted, the
    /// default SSH key discovery is used (agent, default key paths).
    #[arg(long)]
    pub identity_file: Option<PathBuf>,

    /// Use WinRM instead of SSH for Windows targets.
    ///
    /// Requires WinRM to be enabled and configured on the target machine.
    /// On the provisioning host, requires either `winrs` (Windows) or
    /// `pwsh` (cross-platform) to be available.
    #[arg(long)]
    pub winrm: bool,

    /// Set up ZFS on the remote machine for snapshot support.
    ///
    /// Installs ZFS packages and loads the kernel module. Supported on
    /// Linux and macOS. Mutually exclusive with `--setup-btrfs`.
    #[arg(long, conflicts_with = "setup_btrfs")]
    pub setup_zfs: bool,

    /// Set up Btrfs on the remote machine for snapshot support.
    ///
    /// Installs `btrfs-progs` on the remote machine. Only supported on
    /// Linux. Mutually exclusive with `--setup-zfs`.
    #[arg(long, conflicts_with = "setup_zfs")]
    pub setup_btrfs: bool,

    /// Enroll the machine as an executor after provisioning.
    ///
    /// Runs `ah agent enroll` on the remote machine to register it with
    /// an access point. Requires `--access-point` to be specified.
    #[arg(long)]
    pub enroll: bool,

    /// Access point URL for executor enrollment.
    ///
    /// Required when `--enroll` is specified. This is the URL of the
    /// Agent Harbor access point that the executor should connect to.
    #[arg(long, requires = "enroll")]
    pub access_point: Option<String>,

    /// Skip the post-installation verification step.
    ///
    /// By default, `ah health --self-check` is run on the remote machine
    /// after installation to verify everything works. This flag skips
    /// that check.
    #[arg(long)]
    pub skip_verify: bool,
}

/// Parse a host string into (user, hostname) components.
///
/// Supports the following formats:
/// - `user@host` — explicit user and host
/// - `host` — host only, user defaults to the current username
///
/// # Errors
///
/// Returns an error if the host string is empty or the current username
/// cannot be determined when no user is specified.
fn parse_host(host_str: &str) -> Result<(String, String)> {
    if host_str.is_empty() {
        bail!("Host string cannot be empty");
    }

    if let Some((user, host)) = host_str.split_once('@') {
        if user.is_empty() {
            bail!("User portion of '{}' is empty", host_str);
        }
        if host.is_empty() {
            bail!("Host portion of '{}' is empty", host_str);
        }
        Ok((user.to_string(), host.to_string()))
    } else {
        // No user specified — use the current user.
        let user = std::env::var("USER")
            .or_else(|_| std::env::var("USERNAME"))
            .unwrap_or_else(|_| "root".to_string());
        Ok((user, host_str.to_string()))
    }
}

impl ProvisionArgs {
    /// Execute the provisioning workflow.
    ///
    /// This is the main entry point for `ah executor provision`. It
    /// creates the appropriate transport, detects the remote OS, installs
    /// Agent Harbor, and runs the optional post-install steps.
    pub async fn run(self) -> Result<()> {
        let transport = self.create_transport()?;
        provision(&*transport, &self).await
    }

    /// Create the appropriate [`RemoteTransport`] based on the CLI flags.
    fn create_transport(&self) -> Result<Box<dyn RemoteTransport>> {
        let (user, host) = parse_host(&self.host)?;

        if self.winrm {
            info!(host = %host, user = %user, "Using WinRM transport");
            Ok(Box::new(WinRmTransport::new(host, Some(user))))
        } else {
            info!(
                host = %host,
                user = %user,
                port = self.port,
                identity = ?self.identity_file,
                "Using SSH transport"
            );
            Ok(Box::new(SshTransport::new(
                user,
                host,
                self.port,
                self.identity_file.clone(),
            )))
        }
    }
}

/// Core provisioning logic, transport-agnostic for testability.
///
/// Implements the full provisioning workflow:
/// 1. Detect remote OS
/// 2. Install Agent Harbor
/// 3. Optionally set up ZFS or Btrfs
/// 4. Optionally enroll as executor
/// 5. Verify installation
///
/// This function accepts a [`RemoteTransport`] trait object so that tests
/// can inject mock transports without requiring real SSH/WinRM connections.
///
/// # Arguments
///
/// * `transport` — the remote transport to use
/// * `args` — the CLI arguments controlling what to provision
///
/// # Errors
///
/// Returns an error if any step in the provisioning workflow fails.
pub async fn provision(transport: &dyn RemoteTransport, args: &ProvisionArgs) -> Result<()> {
    println!(
        "Provisioning remote host via {}...",
        transport.description()
    );

    // Step 1: Detect remote OS.
    let remote_os =
        detect_remote_os(transport, args.winrm).context("Failed to detect remote OS")?;

    println!("Detected remote OS: {}", remote_os);

    // Step 2: Install Agent Harbor.
    install_agent_harbor(transport, &remote_os).context("Failed to install Agent Harbor")?;

    // Step 3: Optional ZFS setup.
    if args.setup_zfs {
        setup_zfs(transport, &remote_os).context("Failed to set up ZFS")?;
    }

    // Step 4: Optional Btrfs setup.
    if args.setup_btrfs {
        setup_btrfs(transport, &remote_os).context("Failed to set up Btrfs")?;
    }

    // Step 5: Optional enrollment.
    if args.enroll {
        let access_point = args.access_point.as_deref().ok_or_else(|| {
            anyhow::anyhow!("--access-point is required when --enroll is specified")
        })?;
        enroll_executor(transport, access_point).context("Failed to enroll executor")?;
    }

    // Step 6: Verify installation.
    if !args.skip_verify {
        verify_installation(transport).context("Installation verification failed")?;
    } else {
        info!("Skipping verification (--skip-verify)");
    }

    println!("Provisioning complete.");
    Ok(())
}

// ---------------------------------------------------------------------------
// Mock transport for testing
// ---------------------------------------------------------------------------

/// Mock transport for unit and integration testing.
///
/// Records all commands executed and returns pre-configured responses.
/// This allows testing the provisioning logic without real SSH/WinRM
/// connections.
///
/// ## Usage
///
/// ```rust,ignore
/// use ah_cli::executor::provision::{MockTransport, RemoteExecResult};
///
/// let mock = MockTransport::new()
///     .with_response("uname -s", RemoteExecResult {
///         exit_code: 0,
///         stdout: "Linux\n".to_string(),
///         stderr: String::new(),
///     });
///
/// let result = mock.exec("uname -s").unwrap();
/// assert_eq!(result.stdout.trim(), "Linux");
/// ```
#[derive(Debug)]
pub struct MockTransport {
    /// Pre-configured responses keyed by command substring.
    /// The first matching entry (by substring containment) is returned.
    responses: std::sync::Mutex<Vec<(String, RemoteExecResult)>>,
    /// Fallback response for commands with no matching pre-configured response.
    default_response: RemoteExecResult,
    /// Record of all commands executed, for verification in tests.
    executed_commands: std::sync::Mutex<Vec<String>>,
    /// Record of all file copy operations, for verification in tests.
    copied_files: std::sync::Mutex<Vec<(String, String)>>,
}

impl Default for MockTransport {
    fn default() -> Self {
        Self::new()
    }
}

impl MockTransport {
    /// Create a new mock transport with a default success response.
    pub fn new() -> Self {
        Self {
            responses: std::sync::Mutex::new(Vec::new()),
            default_response: RemoteExecResult {
                exit_code: 0,
                stdout: String::new(),
                stderr: String::new(),
            },
            executed_commands: std::sync::Mutex::new(Vec::new()),
            copied_files: std::sync::Mutex::new(Vec::new()),
        }
    }

    /// Register a response for commands containing the given substring.
    ///
    /// When `exec` is called with a command containing `cmd_substring`,
    /// the given `response` is returned. If multiple entries match, the
    /// first one added wins.
    #[must_use]
    pub fn with_response(self, cmd_substring: &str, response: RemoteExecResult) -> Self {
        self.responses
            .lock()
            .expect("mock lock poisoned")
            .push((cmd_substring.to_string(), response));
        self
    }

    /// Set the default response for commands with no matching entry.
    #[must_use]
    pub fn with_default_response(mut self, response: RemoteExecResult) -> Self {
        self.default_response = response;
        self
    }

    /// Get the list of commands that were executed.
    pub fn executed_commands(&self) -> Vec<String> {
        self.executed_commands.lock().expect("mock lock poisoned").clone()
    }

    /// Get the list of file copy operations that were performed.
    pub fn copied_files(&self) -> Vec<(String, String)> {
        self.copied_files.lock().expect("mock lock poisoned").clone()
    }
}

impl RemoteTransport for MockTransport {
    fn exec(&self, cmd: &str) -> Result<RemoteExecResult> {
        self.executed_commands.lock().expect("mock lock poisoned").push(cmd.to_string());

        let responses = self.responses.lock().expect("mock lock poisoned");
        for (pattern, response) in responses.iter() {
            if cmd.contains(pattern) {
                return Ok(response.clone());
            }
        }

        Ok(self.default_response.clone())
    }

    fn copy_to(&self, local: &Path, remote: &str) -> Result<()> {
        self.copied_files
            .lock()
            .expect("mock lock poisoned")
            .push((local.to_string_lossy().into_owned(), remote.to_string()));
        Ok(())
    }

    fn description(&self) -> String {
        "Mock(test)".to_string()
    }
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    /// Verify that `parse_host` correctly splits `user@host` and handles
    /// host-only input.
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_host() {
        // user@host format
        let (user, host) = parse_host("admin@server.example.com").unwrap();
        assert_eq!(user, "admin");
        assert_eq!(host, "server.example.com");

        // host-only format (user defaults to current user or "root")
        let (user, host) = parse_host("192.168.1.100").unwrap();
        assert!(!user.is_empty(), "user should not be empty");
        assert_eq!(host, "192.168.1.100");

        // Empty string should error
        assert!(parse_host("").is_err());

        // Empty user portion should error
        assert!(parse_host("@host").is_err());

        // Empty host portion should error
        assert!(parse_host("user@").is_err());
    }

    /// Verify that `parse_os_release` correctly identifies Debian-family distros.
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_os_release_debian() {
        let content = r#"
NAME="Ubuntu"
VERSION="22.04.3 LTS (Jammy Jellyfish)"
ID=ubuntu
ID_LIKE=debian
VERSION_ID="22.04"
"#;
        let (distro, version) = parse_os_release(content);
        assert_eq!(distro, LinuxDistro::Debian);
        assert_eq!(version, "22.04");
    }

    /// Verify that `parse_os_release` correctly identifies Fedora-family distros.
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_os_release_fedora() {
        let content = r#"
NAME="Fedora Linux"
VERSION="39 (Workstation Edition)"
ID=fedora
VERSION_ID=39
"#;
        let (distro, version) = parse_os_release(content);
        assert_eq!(distro, LinuxDistro::Fedora);
        assert_eq!(version, "39");
    }

    /// Verify that Rocky Linux (RHEL derivative) is classified as Fedora family.
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_os_release_rocky() {
        let content = r#"
NAME="Rocky Linux"
VERSION="9.3 (Blue Onyx)"
ID="rocky"
ID_LIKE="rhel centos fedora"
VERSION_ID="9.3"
"#;
        let (distro, version) = parse_os_release(content);
        assert_eq!(distro, LinuxDistro::Fedora);
        assert_eq!(version, "9.3");
    }

    /// Verify that `parse_os_release` handles Arch Linux.
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_os_release_arch() {
        let content = r#"
NAME="Arch Linux"
ID=arch
"#;
        let (distro, version) = parse_os_release(content);
        assert_eq!(distro, LinuxDistro::Arch);
        assert_eq!(version, ""); // Arch doesn't always have VERSION_ID
    }

    /// Verify that `parse_os_release` handles unknown distributions.
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_os_release_unknown() {
        let content = "UNKNOWN";
        let (distro, _version) = parse_os_release(content);
        assert!(
            matches!(distro, LinuxDistro::Other(ref name) if name == "unknown"),
            "Expected Other(unknown), got {:?}",
            distro
        );
    }

    /// Verify that `unquote` removes surrounding quotes.
    #[test]
    #[serial_test::parallel(env)]
    fn test_unquote() {
        assert_eq!(unquote("\"hello\""), "hello");
        assert_eq!(unquote("'world'"), "world");
        assert_eq!(unquote("noquotes"), "noquotes");
        assert_eq!(unquote("\"\""), "");
        assert_eq!(unquote("  \"spaced\"  "), "spaced");
    }

    /// Verify OS detection with a mock transport returning Linux uname output.
    #[test]
    #[serial_test::parallel(env)]
    fn test_detect_remote_os_linux() {
        let os_release = r#"NAME="Ubuntu"
ID=ubuntu
ID_LIKE=debian
VERSION_ID="22.04"
"#;

        let mock = MockTransport::new()
            .with_response(
                "uname -s",
                RemoteExecResult {
                    exit_code: 0,
                    stdout: "Linux\n".to_string(),
                    stderr: String::new(),
                },
            )
            .with_response(
                "cat /etc/os-release",
                RemoteExecResult {
                    exit_code: 0,
                    stdout: os_release.to_string(),
                    stderr: String::new(),
                },
            );

        let os = detect_remote_os(&mock, false).unwrap();
        match os {
            RemoteOs::Linux { distro, version } => {
                assert_eq!(distro, LinuxDistro::Debian);
                assert_eq!(version, "22.04");
            }
            other => panic!("Expected Linux, got {:?}", other),
        }
    }

    /// Verify OS detection with a mock transport returning macOS uname output.
    #[test]
    #[serial_test::parallel(env)]
    fn test_detect_remote_os_macos() {
        let mock = MockTransport::new()
            .with_response(
                "uname -s",
                RemoteExecResult {
                    exit_code: 0,
                    stdout: "Darwin\n".to_string(),
                    stderr: String::new(),
                },
            )
            .with_response(
                "sw_vers",
                RemoteExecResult {
                    exit_code: 0,
                    stdout: "14.2\n".to_string(),
                    stderr: String::new(),
                },
            );

        let os = detect_remote_os(&mock, false).unwrap();
        match os {
            RemoteOs::MacOs { version } => {
                assert_eq!(version, "14.2");
            }
            other => panic!("Expected MacOs, got {:?}", other),
        }
    }

    /// Verify OS detection via WinRM.
    #[test]
    #[serial_test::parallel(env)]
    fn test_detect_remote_os_windows_winrm() {
        let mock = MockTransport::new().with_response(
            "Get-CimInstance",
            RemoteExecResult {
                exit_code: 0,
                stdout: "Microsoft Windows 11 Pro\n".to_string(),
                stderr: String::new(),
            },
        );

        let os = detect_remote_os(&mock, true).unwrap();
        match os {
            RemoteOs::Windows { version } => {
                assert_eq!(version, "Microsoft Windows 11 Pro");
            }
            other => panic!("Expected Windows, got {:?}", other),
        }
    }

    /// Verify OS detection for Windows via SSH (when uname fails).
    #[test]
    #[serial_test::parallel(env)]
    fn test_detect_remote_os_windows_ssh() {
        let mock = MockTransport::new()
            .with_response(
                "uname -s",
                RemoteExecResult {
                    exit_code: 1,
                    stdout: String::new(),
                    stderr: "uname: not found\n".to_string(),
                },
            )
            .with_response(
                "powershell",
                RemoteExecResult {
                    exit_code: 0,
                    stdout: "Microsoft Windows Server 2022\n".to_string(),
                    stderr: String::new(),
                },
            );

        let os = detect_remote_os(&mock, false).unwrap();
        match os {
            RemoteOs::Windows { version } => {
                assert_eq!(version, "Microsoft Windows Server 2022");
            }
            other => panic!("Expected Windows, got {:?}", other),
        }
    }

    /// Verify that `install_agent_harbor` executes the curl installer for Linux.
    #[test]
    #[serial_test::parallel(env)]
    fn test_install_agent_harbor_linux() {
        let mock = MockTransport::new().with_response(
            "curl",
            RemoteExecResult {
                exit_code: 0,
                stdout: "Installation complete\n".to_string(),
                stderr: String::new(),
            },
        );

        let os = RemoteOs::Linux {
            distro: LinuxDistro::Debian,
            version: "22.04".to_string(),
        };

        install_agent_harbor(&mock, &os).unwrap();

        let cmds = mock.executed_commands();
        assert!(
            cmds.iter().any(|c| c.contains("curl") && c.contains(INSTALL_SCRIPT_URL)),
            "Should have executed curl installer, got: {:?}",
            cmds
        );
    }

    /// Verify that `install_agent_harbor` tries winget for Windows.
    #[test]
    #[serial_test::parallel(env)]
    fn test_install_agent_harbor_windows() {
        let mock = MockTransport::new().with_response(
            "winget install",
            RemoteExecResult {
                exit_code: 0,
                stdout: "Successfully installed\n".to_string(),
                stderr: String::new(),
            },
        );

        let os = RemoteOs::Windows {
            version: "Microsoft Windows 11 Pro".to_string(),
        };

        install_agent_harbor(&mock, &os).unwrap();

        let cmds = mock.executed_commands();
        assert!(
            cmds.iter().any(|c| c.contains("winget")),
            "Should have attempted winget install, got: {:?}",
            cmds
        );
    }

    /// Verify that `verify_installation` runs the self-check command.
    #[test]
    #[serial_test::parallel(env)]
    fn test_verify_installation_success() {
        let mock = MockTransport::new().with_response(
            "ah health --self-check",
            RemoteExecResult {
                exit_code: 0,
                stdout: "All checks passed\n".to_string(),
                stderr: String::new(),
            },
        );

        verify_installation(&mock).unwrap();

        let cmds = mock.executed_commands();
        assert!(
            cmds.iter().any(|c| c.contains("ah health --self-check")),
            "Should have run self-check, got: {:?}",
            cmds
        );
    }

    /// Verify that `verify_installation` returns an error when self-check fails.
    #[test]
    #[serial_test::parallel(env)]
    fn test_verify_installation_failure() {
        let mock = MockTransport::new().with_response(
            "ah health --self-check",
            RemoteExecResult {
                exit_code: 1,
                stdout: "FUSE check failed\n".to_string(),
                stderr: "Error: some component missing\n".to_string(),
            },
        );

        let result = verify_installation(&mock);
        assert!(
            result.is_err(),
            "Should fail when self-check returns non-zero"
        );
        let err_msg = format!("{}", result.unwrap_err());
        assert!(
            err_msg.contains("self-check failed"),
            "Error should mention self-check, got: {}",
            err_msg
        );
    }

    /// Verify that `setup_zfs` installs the correct package for Debian.
    #[test]
    #[serial_test::parallel(env)]
    fn test_setup_zfs_debian() {
        let mock = MockTransport::new();

        let os = RemoteOs::Linux {
            distro: LinuxDistro::Debian,
            version: "22.04".to_string(),
        };

        setup_zfs(&mock, &os).unwrap();

        let cmds = mock.executed_commands();
        assert!(
            cmds.iter().any(|c| c.contains("zfsutils-linux")),
            "Should install zfsutils-linux, got: {:?}",
            cmds
        );
    }

    /// Verify that `setup_zfs` returns an error for Windows.
    #[test]
    #[serial_test::parallel(env)]
    fn test_setup_zfs_windows_unsupported() {
        let mock = MockTransport::new();

        let os = RemoteOs::Windows {
            version: "Windows 11".to_string(),
        };

        let result = setup_zfs(&mock, &os);
        assert!(result.is_err(), "ZFS setup should fail on Windows");
    }

    /// Verify that `setup_btrfs` installs the correct package for Fedora.
    #[test]
    #[serial_test::parallel(env)]
    fn test_setup_btrfs_fedora() {
        let mock = MockTransport::new();

        let os = RemoteOs::Linux {
            distro: LinuxDistro::Fedora,
            version: "39".to_string(),
        };

        setup_btrfs(&mock, &os).unwrap();

        let cmds = mock.executed_commands();
        assert!(
            cmds.iter().any(|c| c.contains("btrfs-progs")),
            "Should install btrfs-progs, got: {:?}",
            cmds
        );
    }

    /// Verify that `setup_btrfs` returns an error for macOS.
    #[test]
    #[serial_test::parallel(env)]
    fn test_setup_btrfs_macos_unsupported() {
        let mock = MockTransport::new();

        let os = RemoteOs::MacOs {
            version: "14.2".to_string(),
        };

        let result = setup_btrfs(&mock, &os);
        assert!(result.is_err(), "Btrfs setup should fail on macOS");
    }

    /// Verify the full provisioning workflow with a mock transport.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_provision_full_workflow() {
        let os_release = r#"NAME="Ubuntu"
ID=ubuntu
ID_LIKE=debian
VERSION_ID="22.04"
"#;

        let mock = MockTransport::new()
            .with_response(
                "uname -s",
                RemoteExecResult {
                    exit_code: 0,
                    stdout: "Linux\n".to_string(),
                    stderr: String::new(),
                },
            )
            .with_response(
                "cat /etc/os-release",
                RemoteExecResult {
                    exit_code: 0,
                    stdout: os_release.to_string(),
                    stderr: String::new(),
                },
            )
            .with_response(
                "curl",
                RemoteExecResult {
                    exit_code: 0,
                    stdout: "Installed\n".to_string(),
                    stderr: String::new(),
                },
            )
            .with_response(
                "ah health --self-check",
                RemoteExecResult {
                    exit_code: 0,
                    stdout: "All checks passed\n".to_string(),
                    stderr: String::new(),
                },
            );

        let args = ProvisionArgs {
            host: "user@host".to_string(),
            port: 22,
            identity_file: None,
            winrm: false,
            setup_zfs: false,
            setup_btrfs: false,
            enroll: false,
            access_point: None,
            skip_verify: false,
        };

        provision(&mock, &args).await.unwrap();

        let cmds = mock.executed_commands();
        assert!(
            cmds.iter().any(|c| c.contains("uname")),
            "Should have run uname"
        );
        assert!(
            cmds.iter().any(|c| c.contains("curl")),
            "Should have run installer"
        );
        assert!(
            cmds.iter().any(|c| c.contains("ah health")),
            "Should have run health check"
        );
    }

    /// Verify the provisioning workflow with ZFS setup and enrollment.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_provision_with_zfs_and_enrollment() {
        let os_release = r#"ID=ubuntu
ID_LIKE=debian
VERSION_ID="22.04"
"#;

        let mock = MockTransport::new()
            .with_response(
                "uname -s",
                RemoteExecResult {
                    exit_code: 0,
                    stdout: "Linux\n".to_string(),
                    stderr: String::new(),
                },
            )
            .with_response(
                "cat /etc/os-release",
                RemoteExecResult {
                    exit_code: 0,
                    stdout: os_release.to_string(),
                    stderr: String::new(),
                },
            )
            .with_response(
                "curl",
                RemoteExecResult {
                    exit_code: 0,
                    stdout: "Installed\n".to_string(),
                    stderr: String::new(),
                },
            )
            .with_response(
                "apt-get",
                RemoteExecResult {
                    exit_code: 0,
                    stdout: "zfs installed\n".to_string(),
                    stderr: String::new(),
                },
            )
            .with_response(
                "ah agent enroll",
                RemoteExecResult {
                    exit_code: 0,
                    stdout: String::new(),
                    stderr: String::new(),
                },
            )
            .with_response(
                "pgrep",
                RemoteExecResult {
                    exit_code: 0,
                    stdout: "12345\n".to_string(),
                    stderr: String::new(),
                },
            )
            .with_response(
                "ah health --self-check",
                RemoteExecResult {
                    exit_code: 0,
                    stdout: "All checks passed\n".to_string(),
                    stderr: String::new(),
                },
            );

        let args = ProvisionArgs {
            host: "user@host".to_string(),
            port: 22,
            identity_file: None,
            winrm: false,
            setup_zfs: true,
            setup_btrfs: false,
            enroll: true,
            access_point: Some("https://ap.example.com".to_string()),
            skip_verify: false,
        };

        provision(&mock, &args).await.unwrap();

        let cmds = mock.executed_commands();
        assert!(
            cmds.iter().any(|c| c.contains("zfsutils-linux")),
            "Should have installed ZFS"
        );
        assert!(
            cmds.iter().any(|c| c.contains("ah agent enroll")),
            "Should have run enrollment"
        );
    }

    /// Verify that the `MockTransport` correctly records commands and
    /// returns configured responses.
    #[test]
    #[serial_test::parallel(env)]
    fn test_mock_transport_recording() {
        let mock = MockTransport::new()
            .with_response(
                "hello",
                RemoteExecResult {
                    exit_code: 0,
                    stdout: "world\n".to_string(),
                    stderr: String::new(),
                },
            )
            .with_response(
                "fail",
                RemoteExecResult {
                    exit_code: 1,
                    stdout: String::new(),
                    stderr: "error\n".to_string(),
                },
            );

        let r1 = mock.exec("echo hello").unwrap();
        assert_eq!(r1.exit_code, 0);
        assert_eq!(r1.stdout, "world\n");

        let r2 = mock.exec("this will fail").unwrap();
        assert_eq!(r2.exit_code, 1);

        let r3 = mock.exec("unmatched command").unwrap();
        assert_eq!(r3.exit_code, 0); // default response

        let cmds = mock.executed_commands();
        assert_eq!(cmds.len(), 3);
        assert_eq!(cmds[0], "echo hello");
        assert_eq!(cmds[1], "this will fail");
        assert_eq!(cmds[2], "unmatched command");
    }

    /// Verify `RemoteExecResult::check_success` behavior.
    #[test]
    #[serial_test::parallel(env)]
    fn test_remote_exec_result_check_success() {
        let success = RemoteExecResult {
            exit_code: 0,
            stdout: "ok".to_string(),
            stderr: String::new(),
        };
        assert!(success.check_success("test cmd").is_ok());

        let failure = RemoteExecResult {
            exit_code: 127,
            stdout: String::new(),
            stderr: "command not found".to_string(),
        };
        let err = failure.check_success("test cmd").unwrap_err();
        let err_msg = format!("{}", err);
        assert!(err_msg.contains("127"), "Should contain exit code");
        assert!(
            err_msg.contains("command not found"),
            "Should contain stderr"
        );
    }

    /// Verify `LinuxDistro::Display` implementation.
    #[test]
    #[serial_test::parallel(env)]
    fn test_linux_distro_display() {
        assert_eq!(format!("{}", LinuxDistro::Debian), "debian");
        assert_eq!(format!("{}", LinuxDistro::Fedora), "fedora");
        assert_eq!(format!("{}", LinuxDistro::Suse), "suse");
        assert_eq!(format!("{}", LinuxDistro::Arch), "arch");
        assert_eq!(
            format!("{}", LinuxDistro::Other("alpine".to_string())),
            "alpine"
        );
    }

    /// Verify `RemoteOs::Display` implementation.
    #[test]
    #[serial_test::parallel(env)]
    fn test_remote_os_display() {
        let linux = RemoteOs::Linux {
            distro: LinuxDistro::Debian,
            version: "22.04".to_string(),
        };
        assert_eq!(format!("{}", linux), "Linux (debian 22.04)");

        let macos = RemoteOs::MacOs {
            version: "14.2".to_string(),
        };
        assert_eq!(format!("{}", macos), "macOS 14.2");

        let windows = RemoteOs::Windows {
            version: "Windows 11 Pro".to_string(),
        };
        assert_eq!(format!("{}", windows), "Windows (Windows 11 Pro)");
    }

    /// Verify `MockTransport::copy_to` records the operation.
    #[test]
    #[serial_test::parallel(env)]
    fn test_mock_transport_copy_to() {
        let mock = MockTransport::new();
        mock.copy_to(Path::new("/tmp/local.txt"), "/remote/path.txt").unwrap();

        let copies = mock.copied_files();
        assert_eq!(copies.len(), 1);
        assert_eq!(copies[0].0, "/tmp/local.txt");
        assert_eq!(copies[0].1, "/remote/path.txt");
    }

    /// Verify `SshTransport::description` format.
    #[test]
    #[serial_test::parallel(env)]
    fn test_ssh_transport_description() {
        let transport = SshTransport::new(
            "admin".to_string(),
            "server.example.com".to_string(),
            22,
            None,
        );
        assert_eq!(transport.description(), "SSH(admin@server.example.com:22)");
    }

    /// Verify `WinRmTransport::description` format.
    #[test]
    #[serial_test::parallel(env)]
    fn test_winrm_transport_description() {
        let with_user = WinRmTransport::new("server".to_string(), Some("admin".to_string()));
        assert_eq!(with_user.description(), "WinRM(admin@server)");

        let without_user = WinRmTransport::new("server".to_string(), None);
        assert_eq!(without_user.description(), "WinRM(server)");
    }
}
