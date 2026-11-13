// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Installation and management subcommands for the macOS LaunchDaemon.
//!
//! This module provides:
//! - `install`: Install and start the daemon as a system service
//! - `uninstall`: Stop and remove the daemon
//! - `status`: Check installation and runtime status
//!
//! Per specs/Logging-Guidelines.md, CLI user interface output
//! (status commands, installation progress) may use eprintln!.

#![allow(clippy::disallowed_methods)] // CLI user interface output, not logging

use anyhow::{Context, Result, bail};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

/// Expected app bundle path on macOS
const APP_BUNDLE_PATH: &str = "/Applications/Agent Harbor.app";

/// LaunchDaemon plist ID
const DAEMON_PLIST_ID: &str = "com.agentharbor.daemon";

/// LaunchDaemon plist filename
const DAEMON_PLIST_FILE: &str = "com.agentharbor.daemon.plist";

/// System LaunchDaemons directory
const LAUNCHDAEMONS_DIR: &str = "/Library/LaunchDaemons";

/// Log directory for daemon output
const LOG_DIR: &str = "/Library/Logs/AgentHarbor";

/// Install the daemon as a macOS LaunchDaemon system service.
///
/// This function performs the following steps:
/// 1. Verifies it's running from the correct app bundle location
/// 2. Detects architecture and creates a symlink
/// 3. Copies the plist to /Library/LaunchDaemons/
/// 4. Creates the log directory
/// 5. Bootstraps the LaunchDaemon
/// 6. Waits for the daemon socket to appear
///
/// Exit codes:
/// - 0: Success
/// - 1: Verification failure (not running from app bundle)
/// - 2: Installation failed
pub fn install() -> Result<()> {
    use ah_process_output::ReliableOutput;
    eprintln!("Installing Agent Harbor daemon as system service...");

    // Step 1: Verify we're running from the app bundle
    let exe_path = std::env::current_exe().context("Failed to get current executable path")?;

    let expected_cli_dir = PathBuf::from(APP_BUNDLE_PATH).join("Contents/Resources/cli");

    let exe_parent = exe_path.parent().context("Executable has no parent directory")?;

    if exe_parent != expected_cli_dir {
        bail!(
            "Installation must run from app bundle.\n\
             Expected: {}\n\
             Actual: {}",
            expected_cli_dir.display(),
            exe_parent.display()
        );
    }

    eprintln!("✓ Verified running from app bundle");

    // Step 2: Detect architecture and create symlink
    let arch = std::env::consts::ARCH;
    let arch_suffix = match arch {
        "aarch64" => "arm64",
        "x86_64" => "x64",
        _ => bail!("Unsupported architecture: {}", arch),
    };

    let arch_binary = exe_parent.join(format!("ah-fs-snapshots-daemon-{}", arch_suffix));
    let symlink_target = exe_parent.join("ah-fs-snapshots-daemon");

    if !arch_binary.exists() {
        bail!(
            "Architecture-specific binary not found: {}",
            arch_binary.display()
        );
    }

    // Remove existing symlink if present
    if symlink_target.exists() || symlink_target.symlink_metadata().is_ok() {
        fs::remove_file(&symlink_target).context("Failed to remove existing symlink")?;
    }

    // Create symlink
    std::os::unix::fs::symlink(
        format!("ah-fs-snapshots-daemon-{}", arch_suffix),
        &symlink_target,
    )
    .context("Failed to create symlink")?;

    eprintln!("✓ Created symlink for {} architecture", arch_suffix);

    // Step 3: Copy plist to system location
    let plist_source = PathBuf::from(APP_BUNDLE_PATH)
        .join("Contents/Resources/daemons")
        .join(DAEMON_PLIST_FILE);

    let plist_dest = PathBuf::from(LAUNCHDAEMONS_DIR).join(DAEMON_PLIST_FILE);

    if !plist_source.exists() {
        bail!("Plist not found in app bundle: {}", plist_source.display());
    }

    fs::copy(&plist_source, &plist_dest).context("Failed to copy plist to LaunchDaemons")?;

    // Set permissions: 644, root:wheel
    let metadata = fs::metadata(&plist_dest)?;
    let mut permissions = metadata.permissions();
    permissions.set_mode(0o644);
    fs::set_permissions(&plist_dest, permissions).context("Failed to set plist permissions")?;

    // Change ownership to root:wheel (requires root)
    let status = Command::new("chown")
        .arg("root:wheel")
        .arg(&plist_dest)
        .status()
        .context("Failed to run chown")?;

    if !status.success() {
        bail!("Failed to set plist ownership to root:wheel");
    }

    eprintln!("✓ Installed plist to {}", plist_dest.display());

    // Step 4: Create log directory
    fs::create_dir_all(LOG_DIR).context("Failed to create log directory")?;

    let log_metadata = fs::metadata(LOG_DIR)?;
    let mut log_permissions = log_metadata.permissions();
    log_permissions.set_mode(0o755);
    fs::set_permissions(LOG_DIR, log_permissions)
        .context("Failed to set log directory permissions")?;

    eprintln!("✓ Created log directory: {}", LOG_DIR);

    // Step 5: Bootstrap the LaunchDaemon
    eprintln!("Starting daemon via launchctl...");

    // Try modern bootstrap command first
    let bootstrap_result = Command::new("launchctl")
        .arg("bootstrap")
        .arg("system")
        .arg(&plist_dest)
        .reliable_output()
        .context("Failed to run launchctl bootstrap")?;

    if !bootstrap_result.status.success() {
        let stderr = String::from_utf8_lossy(&bootstrap_result.stderr);

        // Check if it's already loaded
        if stderr.contains("already loaded") || stderr.contains("service already loaded") {
            eprintln!("✓ Daemon was already loaded");
        } else {
            // Try legacy load command as fallback
            eprintln!("Bootstrap failed, trying legacy load command...");
            let load_result = Command::new("launchctl")
                .arg("load")
                .arg(&plist_dest)
                .reliable_output()
                .context("Failed to run launchctl load")?;

            if !load_result.status.success() {
                let load_stderr = String::from_utf8_lossy(&load_result.stderr);
                bail!("Failed to load daemon:\n{}", load_stderr);
            }

            eprintln!("✓ Loaded daemon via legacy launchctl load");
        }
    } else {
        eprintln!("✓ Bootstrapped daemon successfully");
    }

    // Step 6: Wait for daemon socket to appear
    eprintln!("Waiting for daemon to start...");

    let socket_path = get_daemon_socket_path();
    let timeout = Duration::from_secs(30);
    let start = Instant::now();

    while start.elapsed() < timeout {
        if socket_path.exists() {
            eprintln!("✓ Daemon started successfully!");
            eprintln!("\nInstallation complete.");
            eprintln!("The daemon will start automatically on system boot.");
            eprintln!("Logs: {}/daemon.log", LOG_DIR);
            return Ok(());
        }

        std::thread::sleep(Duration::from_millis(500));
    }

    // Socket didn't appear - daemon may have failed to start
    eprintln!("\n⚠ Warning: Daemon socket not detected within 30 seconds.");
    eprintln!("The daemon may still be starting. Check logs at:");
    eprintln!("  {}/daemon.log", LOG_DIR);
    eprintln!("  {}/daemon-error.log", LOG_DIR);

    // Don't fail - the daemon is installed, it just might need more time
    Ok(())
}

/// Uninstall the daemon and remove the LaunchDaemon configuration.
///
/// Exit codes:
/// - 0: Success
/// - 2: Uninstallation failed
pub fn uninstall() -> Result<()> {
    use ah_process_output::ReliableOutput;
    eprintln!("Uninstalling Agent Harbor daemon...");

    let plist_dest = PathBuf::from(LAUNCHDAEMONS_DIR).join(DAEMON_PLIST_FILE);

    if !plist_dest.exists() {
        eprintln!("Daemon is not installed (plist not found).");
        return Ok(());
    }

    // Step 1: Bootout the daemon
    eprintln!("Stopping daemon...");

    let bootout_result = Command::new("launchctl")
        .arg("bootout")
        .arg("system")
        .arg(&plist_dest)
        .reliable_output()
        .context("Failed to run launchctl bootout")?;

    if !bootout_result.status.success() {
        let stderr = String::from_utf8_lossy(&bootout_result.stderr);

        // Check if it's not loaded (already stopped)
        if stderr.contains("Could not find") || stderr.contains("No such process") {
            eprintln!("✓ Daemon was not running");
        } else {
            // Try legacy unload as fallback
            eprintln!("Bootout failed, trying legacy unload...");
            let unload_result = Command::new("launchctl")
                .arg("unload")
                .arg(&plist_dest)
                .reliable_output()
                .context("Failed to run launchctl unload")?;

            if !unload_result.status.success() {
                let unload_stderr = String::from_utf8_lossy(&unload_result.stderr);
                eprintln!("Warning: Failed to unload daemon:\n{}", unload_stderr);
                eprintln!("Continuing with plist removal...");
            } else {
                eprintln!("✓ Unloaded daemon via legacy launchctl unload");
            }
        }
    } else {
        eprintln!("✓ Stopped daemon");
    }

    // Step 2: Remove plist
    fs::remove_file(&plist_dest).context("Failed to remove plist")?;

    eprintln!("✓ Removed {}", plist_dest.display());

    // Optional: Clean up symlink
    let cli_dir = PathBuf::from(APP_BUNDLE_PATH).join("Contents/Resources/cli");
    let symlink = cli_dir.join("ah-fs-snapshots-daemon");

    if symlink.exists() || symlink.symlink_metadata().is_ok() {
        if let Err(e) = fs::remove_file(&symlink) {
            eprintln!("Warning: Failed to remove symlink: {}", e);
        } else {
            eprintln!("✓ Removed symlink");
        }
    }

    eprintln!("\nUninstallation complete.");
    eprintln!("Note: Log directory {} was not removed.", LOG_DIR);

    Ok(())
}

/// Check and display the daemon installation and runtime status.
///
/// This does not require root privileges.
///
/// Exit codes:
/// - 0: Daemon is installed and running
/// - 1: Daemon is not installed or not running
pub fn status() -> Result<()> {
    let plist_dest = PathBuf::from(LAUNCHDAEMONS_DIR).join(DAEMON_PLIST_FILE);

    let plist_installed = plist_dest.exists();
    let socket_path = get_daemon_socket_path();
    let daemon_running = socket_path.exists();

    eprintln!("Agent Harbor Daemon Status");
    eprintln!("===========================");
    eprintln!();
    eprintln!(
        "Installed: {}",
        if plist_installed { "✓ Yes" } else { "✗ No" }
    );
    eprintln!(
        "Running:   {}",
        if daemon_running { "✓ Yes" } else { "✗ No" }
    );
    eprintln!();

    if plist_installed {
        eprintln!("Plist: {}", plist_dest.display());
        eprintln!("Logs:  {}/daemon.log", LOG_DIR);
    }

    if daemon_running {
        eprintln!("Socket: {}", socket_path.display());
    } else if plist_installed {
        eprintln!("\n⚠ Daemon is installed but not running.");
        eprintln!("Check logs at {}/daemon-error.log", LOG_DIR);
        eprintln!(
            "\nTo restart: sudo launchctl kickstart -k system/{}",
            DAEMON_PLIST_ID
        );
    }

    if !plist_installed {
        eprintln!("\nTo install: sudo ah-fs-snapshots-daemon install");
    }

    // Exit with non-zero if not fully operational
    if !plist_installed || !daemon_running {
        std::process::exit(1);
    }

    Ok(())
}

/// Get the expected daemon socket path on macOS.
fn get_daemon_socket_path() -> PathBuf {
    // Use the same logic as the daemon client
    ah_domain_types::get_default_socket_path()
}
