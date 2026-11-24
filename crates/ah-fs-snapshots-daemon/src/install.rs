// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Installation and management subcommands for the macOS LaunchDaemon.
//!
//! This module provides:
//! - `install`: stage the daemon out of the app bundle and (re)start it as a
//!   system service
//! - `uninstall`: stop the service and remove its LaunchDaemon plist
//! - `status`: check installation and runtime status
//!
//! `install` follows specs/Packaging.md § "LaunchDaemon Installation":
//!
//! 1. it runs from `/Applications/Agent Harbor.app/Contents/Resources/cli/`;
//! 2. it copies the bundle's `cli/ah-fs-snapshots-daemon` (the binary both
//!    the DMG and the Nix app ship; there is no arch-suffixed copy, each
//!    bundle is one architecture) into the root-owned
//!    `/Library/Application Support/Agent Harbor/privileged/versions/<version>/bin/`,
//!    with the bundle's loader-relative dylib closure (`cli/lib`) beside it
//!    when the bundle has one;
//! 3. it atomically points `privileged/current` at that version;
//! 4. it installs the bundle's plist, whose `ProgramArguments` name
//!    `privileged/current/bin/ah-fs-snapshots-daemon` (it refuses a plist
//!    that names anything else, such as the in-bundle path);
//! 5. it boots out a loaded daemon first, so a reinstall restarts it on the
//!    new payload and plist instead of leaving the previous one running;
//! 6. it bootstraps the service and waits until it runs.
//!
//! It never writes inside the app bundle: the bundle is signed, and changing
//! a sealed file makes `codesign --verify --deep --strict` reject it
//! (specs/Packaging.md PKG-AREQ7 item 3, PKG-AREQ8; issue
//! 2026-11-23-the-privileged-daemons-macos-installer-needs-an-arch-suffixed-binary-no-bundle-ships-and-rewrites-the-signed-bundle.org).
//! A copied Mach-O keeps its embedded code signature, so the staged daemon
//! is still the signed build.
//!
//! The steps are [`install_with`] over an [`InstallLayout`] (where things
//! live) and a [`ServiceManager`] (`launchctl` and ownership changes), so
//! they are tested against a temporary root on any Unix; only
//! [`LaunchctlServiceManager`] and the entry points touch the real system.
//!
//! Per specs/Logging-Guidelines.md, CLI user interface output (status
//! commands, installation progress) may use eprintln!.

#![allow(clippy::disallowed_methods)]
// CLI user interface output, not logging
// The entry points are macOS-only (main.rs); the logic is compiled on every
// Unix so its tests run on Linux too.
#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

use anyhow::{Context, Result, bail};
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Expected app bundle path on macOS
const APP_BUNDLE_PATH: &str = "/Applications/Agent Harbor.app";

/// LaunchDaemon label (the plist's `Label`).
pub const DAEMON_LABEL: &str = "com.agentharbor.daemon";

/// LaunchDaemon plist filename
const DAEMON_PLIST_FILE: &str = "com.agentharbor.daemon.plist";

/// The daemon binary's name, in the bundle's `cli/` and in a staged version's
/// `bin/`.
pub const DAEMON_BINARY: &str = "ah-fs-snapshots-daemon";

/// System LaunchDaemons directory
const LAUNCH_DAEMONS_DIR: &str = "/Library/LaunchDaemons";

/// The root-owned privileged activation store (specs/Packaging.md
/// § "Hot-upgrade role", specs/Daemon-Hot-Upgrades.md § macOS).
const PRIVILEGED_ROOT: &str = "/Library/Application Support/Agent Harbor/privileged";

/// Log directory for daemon output
const LOG_DIR: &str = "/Library/Logs/AgentHarbor";

/// How long `install` waits for launchd to drop a booted-out daemon.
const BOOTOUT_WAIT: Duration = Duration::from_secs(10);

/// How long `install` waits for the bootstrapped daemon to run.
const START_WAIT: Duration = Duration::from_secs(30);

/// How often it asks while it waits.
const POLL: Duration = Duration::from_millis(500);

/// Where the installer reads and writes. [`InstallLayout::system`] is the
/// real one; tests root it in a temporary directory.
#[derive(Debug, Clone)]
pub struct InstallLayout {
    /// `/Applications/Agent Harbor.app`
    pub app_bundle: PathBuf,
    /// `/Library/LaunchDaemons`
    pub launch_daemons_dir: PathBuf,
    /// `/Library/Application Support/Agent Harbor/privileged`
    pub privileged_root: PathBuf,
    /// `/Library/Logs/AgentHarbor`
    pub log_dir: PathBuf,
}

impl InstallLayout {
    /// The layout of an installed macOS app.
    pub fn system() -> Self {
        Self {
            app_bundle: PathBuf::from(APP_BUNDLE_PATH),
            launch_daemons_dir: PathBuf::from(LAUNCH_DAEMONS_DIR),
            privileged_root: PathBuf::from(PRIVILEGED_ROOT),
            log_dir: PathBuf::from(LOG_DIR),
        }
    }

    /// The bundle's `Contents/Resources/cli`, where `install` must run from.
    pub fn cli_dir(&self) -> PathBuf {
        self.app_bundle.join("Contents/Resources/cli")
    }

    /// The daemon binary the bundle ships.
    pub fn bundled_daemon(&self) -> PathBuf {
        self.cli_dir().join(DAEMON_BINARY)
    }

    /// The bundle's LaunchDaemon plist.
    pub fn bundled_plist(&self) -> PathBuf {
        self.app_bundle.join("Contents/Resources/daemons").join(DAEMON_PLIST_FILE)
    }

    /// The installed LaunchDaemon plist.
    pub fn installed_plist(&self) -> PathBuf {
        self.launch_daemons_dir.join(DAEMON_PLIST_FILE)
    }

    /// `privileged/versions`
    pub fn versions_dir(&self) -> PathBuf {
        self.privileged_root.join("versions")
    }

    /// `privileged/current`
    pub fn current_link(&self) -> PathBuf {
        self.privileged_root.join("current")
    }

    /// The path the LaunchDaemon runs: `privileged/current/bin/ah-fs-snapshots-daemon`.
    pub fn current_daemon(&self) -> PathBuf {
        self.current_link().join("bin").join(DAEMON_BINARY)
    }
}

/// The system operations `install` needs besides plain file I/O.
pub trait ServiceManager {
    /// Whether launchd has the service loaded (`launchctl print system/<label>`).
    fn is_loaded(&mut self, label: &str) -> io::Result<bool>;
    /// Whether the loaded service runs and serves its socket.
    fn is_running(&mut self, label: &str) -> io::Result<bool>;
    /// `launchctl bootout system/<label>`.
    fn bootout(&mut self, label: &str) -> io::Result<()>;
    /// `launchctl bootstrap system <plist>`.
    fn bootstrap(&mut self, plist: &Path) -> io::Result<()>;
    /// Make `path` owned by root:wheel.
    fn set_root_owner(&mut self, path: &Path) -> io::Result<()>;
    /// Wait between polls.
    fn sleep(&mut self, duration: Duration);
}

/// What [`install_with`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallOutcome {
    /// The staged version directory.
    pub version_dir: PathBuf,
    /// A loaded daemon was booted out and started again.
    pub restarted: bool,
}

/// Stage the bundle's daemon into the privileged store, install the plist
/// and (re)start the service. See the module documentation for the steps.
/// `exe` is the running installer's path, `version` the directory name under
/// `privileged/versions`.
pub fn install_with(
    layout: &InstallLayout,
    exe: &Path,
    version: &str,
    svc: &mut dyn ServiceManager,
    progress: &mut dyn FnMut(&str),
) -> Result<InstallOutcome> {
    // Step 1: run from the installed bundle, so a copy elsewhere (Downloads,
    // a build directory) cannot install itself as root.
    let cli_dir = layout.cli_dir();
    let exe_parent = exe.parent().context("Executable has no parent directory")?;
    if exe_parent != cli_dir {
        bail!(
            "Installation must run from app bundle.\n\
             Expected: {}\n\
             Actual: {}",
            cli_dir.display(),
            exe_parent.display()
        );
    }
    progress("✓ Verified running from app bundle");

    if version.is_empty() || version.contains('/') || version.starts_with('.') {
        bail!("invalid daemon version directory name {version:?}");
    }

    // Step 2: the binary the bundle ships, as a regular file.
    let bundled = layout.bundled_daemon();
    let meta = fs::symlink_metadata(&bundled)
        .with_context(|| format!("the bundle has no daemon binary at {}", bundled.display()))?;
    if !meta.file_type().is_file() {
        bail!(
            "{} is not a regular file; the bundle is damaged (reinstall Agent Harbor)",
            bundled.display()
        );
    }

    // The plist is checked before anything is staged, so a bundle whose plist
    // still names the in-bundle path changes nothing.
    let plist_source = layout.bundled_plist();
    let plist_text = fs::read_to_string(&plist_source)
        .with_context(|| format!("Plist not found in app bundle: {}", plist_source.display()))?;
    let program = plist_program(&plist_text)
        .with_context(|| format!("{} has no ProgramArguments to run", plist_source.display()))?;
    let expected_program = layout.current_daemon();
    if Path::new(&program) != expected_program {
        bail!(
            "{} runs {program}, not the staged {}; the LaunchDaemon must not run a file inside the app bundle",
            plist_source.display(),
            expected_program.display()
        );
    }

    // Step 3: stage the version, then switch `current` to it.
    let version_dir = stage_version(layout, &bundled, version, svc)?;
    progress(&format!("✓ Staged the daemon in {}", version_dir.display()));
    switch_current(layout, version)?;
    progress(&format!(
        "✓ {} -> versions/{version}",
        layout.current_link().display()
    ));

    // Step 4: the plist, written beside its destination and renamed over it.
    fs::create_dir_all(&layout.launch_daemons_dir)
        .with_context(|| format!("Failed to create {}", layout.launch_daemons_dir.display()))?;
    let plist_dest = layout.installed_plist();
    let plist_tmp = layout
        .launch_daemons_dir
        .join(format!(".{DAEMON_PLIST_FILE}.tmp-{}", std::process::id()));
    fs::write(&plist_tmp, &plist_text)
        .with_context(|| format!("Failed to write {}", plist_tmp.display()))?;
    fs::set_permissions(&plist_tmp, fs::Permissions::from_mode(0o644))
        .context("Failed to set plist permissions")?;
    svc.set_root_owner(&plist_tmp)
        .context("Failed to set plist ownership to root:wheel")?;
    fs::rename(&plist_tmp, &plist_dest)
        .with_context(|| format!("Failed to install {}", plist_dest.display()))?;
    progress(&format!("✓ Installed plist to {}", plist_dest.display()));

    // Step 5: log directory
    fs::create_dir_all(&layout.log_dir).context("Failed to create log directory")?;
    fs::set_permissions(&layout.log_dir, fs::Permissions::from_mode(0o755))
        .context("Failed to set log directory permissions")?;
    progress(&format!(
        "✓ Created log directory: {}",
        layout.log_dir.display()
    ));

    // Step 6: a loaded daemon keeps running its old payload (and the old
    // plist) until it is booted out; `bootstrap` of a loaded service only
    // answers "already loaded".
    let restarted = if svc.is_loaded(DAEMON_LABEL).context("launchctl print failed")? {
        progress("Stopping the running daemon...");
        svc.bootout(DAEMON_LABEL).context("launchctl bootout failed")?;
        if !wait_for(svc, BOOTOUT_WAIT, |svc| Ok(!svc.is_loaded(DAEMON_LABEL)?))? {
            bail!(
                "launchd still has system/{DAEMON_LABEL} loaded {} s after bootout",
                BOOTOUT_WAIT.as_secs()
            );
        }
        true
    } else {
        false
    };

    progress("Starting daemon via launchctl...");
    svc.bootstrap(&plist_dest).context("launchctl bootstrap failed")?;
    if !wait_for(svc, START_WAIT, |svc| svc.is_running(DAEMON_LABEL))? {
        bail!(
            "the daemon did not start within {} s; see {}/daemon-error.log",
            START_WAIT.as_secs(),
            layout.log_dir.display()
        );
    }
    progress("✓ Daemon started successfully!");

    // Earlier versions are no longer run by anything: launchd runs only
    // `current`, and the previous daemon was booted out above.
    prune_versions(layout, version, progress);

    Ok(InstallOutcome {
        version_dir,
        restarted,
    })
}

/// Poll `ready` until it holds or `timeout` passes.
fn wait_for(
    svc: &mut dyn ServiceManager,
    timeout: Duration,
    mut ready: impl FnMut(&mut dyn ServiceManager) -> io::Result<bool>,
) -> Result<bool> {
    let mut waited = Duration::ZERO;
    loop {
        if ready(svc)? {
            return Ok(true);
        }
        if waited >= timeout {
            return Ok(false);
        }
        svc.sleep(POLL);
        waited += POLL;
    }
}

/// Copy the bundled daemon (and the bundle's `cli/lib` closure, which its
/// `@loader_path/lib` references resolve to) into a fresh
/// `versions/<version>`, replacing an earlier copy of the same version.
fn stage_version(
    layout: &InstallLayout,
    bundled: &Path,
    version: &str,
    svc: &mut dyn ServiceManager,
) -> Result<PathBuf> {
    let versions = layout.versions_dir();
    for dir in [&layout.privileged_root, &versions] {
        fs::create_dir_all(dir).with_context(|| format!("Failed to create {}", dir.display()))?;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o755))
            .with_context(|| format!("Failed to set permissions on {}", dir.display()))?;
        svc.set_root_owner(dir)
            .with_context(|| format!("Failed to make {} root-owned", dir.display()))?;
    }

    let pid = std::process::id();
    let staging = versions.join(format!(".{version}.staging-{pid}"));
    remove_path(&staging)?;
    let bin = staging.join("bin");
    fs::create_dir_all(&bin).with_context(|| format!("Failed to create {}", bin.display()))?;
    let staged = bin.join(DAEMON_BINARY);
    fs::copy(bundled, &staged).with_context(|| {
        format!(
            "Failed to copy {} to {}",
            bundled.display(),
            staged.display()
        )
    })?;
    fs::set_permissions(&staged, fs::Permissions::from_mode(0o755))
        .context("Failed to set the staged daemon's permissions")?;
    let bundle_lib = layout.cli_dir().join("lib");
    if bundle_lib.is_dir() {
        copy_tree(&bundle_lib, &bin.join("lib"))?;
    }
    set_owner_recursive(&staging, svc)?;

    let target = versions.join(version);
    let previous = versions.join(format!(".{version}.old-{pid}"));
    let had_previous = target.symlink_metadata().is_ok();
    if had_previous {
        remove_path(&previous)?;
        fs::rename(&target, &previous)
            .with_context(|| format!("Failed to move {} aside", target.display()))?;
    }
    fs::rename(&staging, &target)
        .with_context(|| format!("Failed to move the staged daemon to {}", target.display()))?;
    if had_previous {
        // A daemon started from the earlier copy keeps its open file; only
        // the directory entry goes.
        remove_path(&previous)?;
    }
    Ok(target)
}

/// Point `privileged/current` at `versions/<version>` with one rename.
fn switch_current(layout: &InstallLayout, version: &str) -> Result<()> {
    let link = layout.current_link();
    let tmp = layout.privileged_root.join(format!(".current.tmp-{}", std::process::id()));
    remove_path(&tmp)?;
    std::os::unix::fs::symlink(Path::new("versions").join(version), &tmp)
        .with_context(|| format!("Failed to create {}", tmp.display()))?;
    // rename(2) replaces the old link atomically; a directory (never written
    // by this installer) would make it fail, which is reported.
    fs::rename(&tmp, &link).with_context(|| format!("Failed to update {}", link.display()))?;
    Ok(())
}

/// Remove every `versions/` entry other than `keep`. Failures are reported
/// and do not fail the install: the daemon already runs.
fn prune_versions(layout: &InstallLayout, keep: &str, progress: &mut dyn FnMut(&str)) {
    let Ok(entries) = fs::read_dir(layout.versions_dir()) else {
        return;
    };
    for entry in entries.flatten() {
        if entry.file_name() == keep {
            continue;
        }
        let path = entry.path();
        if let Err(e) = remove_path(&path) {
            progress(&format!(
                "Warning: could not remove the earlier daemon version {}: {e:#}",
                path.display()
            ));
        }
    }
}

fn remove_path(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e).with_context(|| format!("Failed to inspect {}", path.display())),
        Ok(meta) if meta.is_dir() => {
            fs::remove_dir_all(path).with_context(|| format!("Failed to remove {}", path.display()))
        }
        Ok(_) => {
            fs::remove_file(path).with_context(|| format!("Failed to remove {}", path.display()))
        }
    }
}

/// Copy a directory tree of regular files and symlinks (a dylib closure may
/// hold version symlinks), keeping modes.
fn copy_tree(from: &Path, to: &Path) -> Result<()> {
    fs::create_dir_all(to).with_context(|| format!("Failed to create {}", to.display()))?;
    for entry in fs::read_dir(from).with_context(|| format!("Failed to read {}", from.display()))? {
        let entry = entry?;
        let source = entry.path();
        let dest = to.join(entry.file_name());
        let kind = entry.file_type()?;
        if kind.is_symlink() {
            std::os::unix::fs::symlink(fs::read_link(&source)?, &dest)
                .with_context(|| format!("Failed to copy the link {}", source.display()))?;
        } else if kind.is_dir() {
            copy_tree(&source, &dest)?;
        } else {
            fs::copy(&source, &dest)
                .with_context(|| format!("Failed to copy {}", source.display()))?;
        }
    }
    Ok(())
}

fn set_owner_recursive(path: &Path, svc: &mut dyn ServiceManager) -> Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if meta.is_dir() {
        for entry in fs::read_dir(path)? {
            set_owner_recursive(&entry?.path(), svc)?;
        }
    }
    if !meta.file_type().is_symlink() {
        svc.set_root_owner(path)
            .with_context(|| format!("Failed to make {} root-owned", path.display()))?;
    }
    Ok(())
}

/// The first `ProgramArguments` string of a launchd plist (XML), the program
/// launchd runs. Only the shape the bundle's plist has is read: the key,
/// then an `<array>` whose first element is a `<string>`.
pub fn plist_program(plist: &str) -> Option<String> {
    let after_key = plist.split("<key>ProgramArguments</key>").nth(1)?;
    let array = after_key.trim_start().strip_prefix("<array>")?;
    let first = array.trim_start().strip_prefix("<string>")?;
    let end = first.find("</string>")?;
    Some(xml_unescape(&first[..end]))
}

fn xml_unescape(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&amp;", "&")
}

/// The real [`ServiceManager`]: `launchctl` in the system domain and
/// `chown(2)` (the installer runs as root).
pub struct LaunchctlServiceManager;

impl ServiceManager for LaunchctlServiceManager {
    fn is_loaded(&mut self, label: &str) -> io::Result<bool> {
        Ok(launchctl(&["print", &format!("system/{label}")])?.status.success())
    }

    fn is_running(&mut self, label: &str) -> io::Result<bool> {
        let out = launchctl(&["print", &format!("system/{label}")])?;
        if !out.status.success() {
            return Ok(false);
        }
        let text = String::from_utf8_lossy(&out.stdout);
        let running = text.lines().any(|line| line.trim() == "state = running");
        Ok(running && get_daemon_socket_path().exists())
    }

    fn bootout(&mut self, label: &str) -> io::Result<()> {
        let out = launchctl(&["bootout", &format!("system/{label}")])?;
        if out.status.success() {
            Ok(())
        } else {
            Err(io::Error::other(
                String::from_utf8_lossy(&out.stderr).trim().to_string(),
            ))
        }
    }

    fn bootstrap(&mut self, plist: &Path) -> io::Result<()> {
        let plist = plist.to_string_lossy();
        let out = launchctl(&["bootstrap", "system", &plist])?;
        if out.status.success() {
            return Ok(());
        }
        // The legacy verb, for a launchd that refuses `bootstrap`.
        let legacy = launchctl(&["load", &plist])?;
        if legacy.status.success() {
            return Ok(());
        }
        Err(io::Error::other(format!(
            "bootstrap: {}; load: {}",
            String::from_utf8_lossy(&out.stderr).trim(),
            String::from_utf8_lossy(&legacy.stderr).trim()
        )))
    }

    fn set_root_owner(&mut self, path: &Path) -> io::Result<()> {
        std::os::unix::fs::chown(path, Some(0), Some(0))
    }

    fn sleep(&mut self, duration: Duration) {
        std::thread::sleep(duration);
    }
}

fn launchctl(args: &[&str]) -> io::Result<std::process::Output> {
    use ah_process_output::ReliableOutput;
    std::process::Command::new("/bin/launchctl").args(args).reliable_output()
}

/// Install the daemon as a macOS LaunchDaemon system service.
///
/// Exit codes:
/// - 0: Success
/// - non-zero: the step that failed is named on stderr
pub fn install() -> Result<()> {
    eprintln!("Installing Agent Harbor daemon as system service...");
    let exe = std::env::current_exe().context("Failed to get current executable path")?;
    let layout = InstallLayout::system();
    let outcome = install_with(
        &layout,
        &exe,
        env!("CARGO_PKG_VERSION"),
        &mut LaunchctlServiceManager,
        &mut |line| eprintln!("{line}"),
    )?;
    eprintln!("\nInstallation complete.");
    if outcome.restarted {
        eprintln!("The previously running daemon was restarted on this version.");
    }
    eprintln!("The daemon will start automatically on system boot.");
    eprintln!("Logs: {}/daemon.log", LOG_DIR);
    Ok(())
}

/// Uninstall the daemon and remove the LaunchDaemon configuration.
///
/// The app bundle is not touched, and the privileged activation store stays
/// until an explicit cleanup (specs/Packaging.md § "Uninstallation").
///
/// Exit codes:
/// - 0: Success
/// - 2: Uninstallation failed
pub fn uninstall() -> Result<()> {
    use ah_process_output::ReliableOutput;
    eprintln!("Uninstalling Agent Harbor daemon...");

    let plist_dest = InstallLayout::system().installed_plist();

    if !plist_dest.exists() {
        eprintln!("Daemon is not installed (plist not found).");
        return Ok(());
    }

    // Step 1: Bootout the daemon
    eprintln!("Stopping daemon...");

    let bootout_result = std::process::Command::new("launchctl")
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
            let unload_result = std::process::Command::new("launchctl")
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

    eprintln!("\nUninstallation complete.");
    eprintln!("Note: Log directory {} was not removed.", LOG_DIR);
    eprintln!(
        "Note: the staged daemon in {} was not removed.",
        PRIVILEGED_ROOT
    );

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
    let plist_dest = InstallLayout::system().installed_plist();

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
            DAEMON_LABEL
        );
    }

    if !plist_installed {
        eprintln!(
            "\nTo install: sudo \"{}\" install",
            InstallLayout::system().bundled_daemon().display()
        );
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

#[cfg(test)]
mod tests {
    //! Mock justification: [`ServiceManager`] is replaced by a recorder with
    //! a scripted launchd, because the real one is `launchctl` in the system
    //! domain and `chown` to root, which a test must not (and on Linux
    //! cannot) do. Everything else is real: the bundle, the privileged store
    //! and the LaunchDaemons directory are real files under a temporary
    //! root, so the tests check the bytes the installer leaves on disk,
    //! including that the bundle is untouched. The real launchd run is the
    //! post-deploy check on a fleet Mac (BPP-M4 (c)).

    use super::*;
    use std::collections::BTreeMap;

    #[derive(Default)]
    struct FakeLaunchd {
        loaded: bool,
        running: bool,
        /// is_loaded answers true this many more times after a bootout.
        unload_delay: u32,
        calls: Vec<String>,
        owned: Vec<PathBuf>,
        never_starts: bool,
    }

    impl ServiceManager for FakeLaunchd {
        fn is_loaded(&mut self, label: &str) -> io::Result<bool> {
            self.calls.push(format!("is_loaded {label}"));
            if !self.loaded && self.unload_delay > 0 {
                self.unload_delay -= 1;
                return Ok(true);
            }
            Ok(self.loaded)
        }
        fn is_running(&mut self, label: &str) -> io::Result<bool> {
            self.calls.push(format!("is_running {label}"));
            Ok(self.running)
        }
        fn bootout(&mut self, label: &str) -> io::Result<()> {
            self.calls.push(format!("bootout {label}"));
            self.loaded = false;
            self.running = false;
            Ok(())
        }
        fn bootstrap(&mut self, plist: &Path) -> io::Result<()> {
            self.calls.push(format!("bootstrap {}", plist.display()));
            self.loaded = true;
            self.running = !self.never_starts;
            Ok(())
        }
        fn set_root_owner(&mut self, path: &Path) -> io::Result<()> {
            self.owned.push(path.to_path_buf());
            Ok(())
        }
        fn sleep(&mut self, _: Duration) {}
    }

    struct Fixture {
        _root: tempfile::TempDir,
        layout: InstallLayout,
    }

    /// A bundle as both the DMG and the Nix app lay it out: the daemon at
    /// `cli/ah-fs-snapshots-daemon` (no arch suffix) and the plist rendered
    /// for this root.
    fn fixture(with_lib: bool) -> Fixture {
        let root = tempfile::tempdir().expect("tempdir");
        let layout = InstallLayout {
            app_bundle: root.path().join("Applications/Agent Harbor.app"),
            launch_daemons_dir: root.path().join("Library/LaunchDaemons"),
            privileged_root: root
                .path()
                .join("Library/Application Support/Agent Harbor/privileged"),
            log_dir: root.path().join("Library/Logs/AgentHarbor"),
        };
        fs::create_dir_all(layout.cli_dir()).unwrap();
        fs::write(layout.bundled_daemon(), b"signed daemon v2").unwrap();
        fs::set_permissions(layout.bundled_daemon(), fs::Permissions::from_mode(0o755)).unwrap();
        if with_lib {
            fs::create_dir_all(layout.cli_dir().join("lib")).unwrap();
            fs::write(layout.cli_dir().join("lib/libz.1.dylib"), b"zlib").unwrap();
            std::os::unix::fs::symlink("libz.1.dylib", layout.cli_dir().join("lib/libz.dylib"))
                .unwrap();
        }
        fs::create_dir_all(layout.bundled_plist().parent().unwrap()).unwrap();
        fs::write(layout.bundled_plist(), real_plist_for(&layout)).unwrap();
        Fixture {
            _root: root,
            layout,
        }
    }

    /// The real bundled plist with its program path moved under the test root.
    fn real_plist_for(layout: &InstallLayout) -> String {
        let real = fs::read_to_string(real_plist_path()).unwrap();
        let system = InstallLayout::system().current_daemon();
        assert!(real.contains(&*system.to_string_lossy()));
        real.replace(
            &*system.to_string_lossy(),
            &layout.current_daemon().to_string_lossy(),
        )
    }

    fn real_plist_path() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../electron-app/build-resources/daemons")
            .join(DAEMON_PLIST_FILE)
    }

    /// Every file under `dir` with its bytes (symlinks as `-> target`).
    fn snapshot_tree(dir: &Path) -> BTreeMap<PathBuf, String> {
        let mut out = BTreeMap::new();
        fn walk(base: &Path, dir: &Path, out: &mut BTreeMap<PathBuf, String>) {
            for entry in fs::read_dir(dir).unwrap() {
                let entry = entry.unwrap();
                let path = entry.path();
                let rel = path.strip_prefix(base).unwrap().to_path_buf();
                let kind = entry.file_type().unwrap();
                if kind.is_symlink() {
                    out.insert(
                        rel,
                        format!("-> {}", fs::read_link(&path).unwrap().display()),
                    );
                } else if kind.is_dir() {
                    walk(base, &path, out);
                } else {
                    out.insert(
                        rel,
                        String::from_utf8_lossy(&fs::read(&path).unwrap()).into(),
                    );
                }
            }
        }
        walk(dir, dir, &mut out);
        out
    }

    fn run(f: &Fixture, svc: &mut FakeLaunchd) -> Result<InstallOutcome> {
        let exe = f.layout.bundled_daemon();
        install_with(&f.layout, &exe, "0.7.0", svc, &mut |_| {})
    }

    #[test]
    fn the_bundled_plist_runs_the_staged_daemon_not_a_file_in_the_bundle() {
        let text = fs::read_to_string(real_plist_path()).unwrap();
        assert_eq!(
            plist_program(&text).map(PathBuf::from),
            Some(InstallLayout::system().current_daemon()),
            "the LaunchDaemon must run privileged/current, which install stages"
        );
    }

    #[test]
    fn install_uses_the_binary_the_bundle_ships_and_leaves_the_bundle_unchanged() {
        let f = fixture(true);
        let before = snapshot_tree(&f.layout.app_bundle);
        let mut svc = FakeLaunchd::default();

        let outcome = run(&f, &mut svc).expect("install succeeds from the shipped layout");

        assert_eq!(
            snapshot_tree(&f.layout.app_bundle),
            before,
            "install must not modify the signed bundle"
        );
        let staged = f.layout.versions_dir().join("0.7.0/bin").join(DAEMON_BINARY);
        assert_eq!(outcome.version_dir, f.layout.versions_dir().join("0.7.0"));
        assert_eq!(fs::read(&staged).unwrap(), b"signed daemon v2");
        assert_eq!(
            fs::metadata(&staged).unwrap().permissions().mode() & 0o777,
            0o755
        );
        // The loader-relative closure resolves from bin/ as it does from cli/.
        assert_eq!(
            fs::read(f.layout.versions_dir().join("0.7.0/bin/lib/libz.1.dylib")).unwrap(),
            b"zlib"
        );
        assert_eq!(
            fs::read_link(f.layout.versions_dir().join("0.7.0/bin/lib/libz.dylib")).unwrap(),
            PathBuf::from("libz.1.dylib")
        );
        assert_eq!(
            fs::read_link(f.layout.current_link()).unwrap(),
            PathBuf::from("versions/0.7.0")
        );
        assert_eq!(
            fs::read(f.layout.current_daemon()).unwrap(),
            b"signed daemon v2"
        );
        let installed = fs::read_to_string(f.layout.installed_plist()).unwrap();
        assert_eq!(
            plist_program(&installed).map(PathBuf::from),
            Some(f.layout.current_daemon())
        );
        // Ownership is set while staging, before the rename into place.
        let staging =
            f.layout.versions_dir().join(format!(".0.7.0.staging-{}", std::process::id()));
        for path in [
            staging.clone(),
            staging.join("bin").join(DAEMON_BINARY),
            staging.join("bin/lib/libz.1.dylib"),
            f.layout.versions_dir(),
        ] {
            assert!(
                svc.owned.contains(&path),
                "{} is made root-owned",
                path.display()
            );
        }
        let plist_tmp_name = format!(".{DAEMON_PLIST_FILE}.tmp-{}", std::process::id());
        assert!(
            svc.owned.iter().any(|p| p.file_name() == Some(plist_tmp_name.as_ref())),
            "the plist is made root-owned before it is renamed into place"
        );
        assert_eq!(
            svc.calls.iter().filter(|c| c.starts_with("bootstrap")).count(),
            1
        );
        assert!(!outcome.restarted);
    }

    #[test]
    fn install_needs_no_arch_suffixed_binary() {
        // The layout of both bundles has no ah-fs-snapshots-daemon-arm64.
        let f = fixture(false);
        assert!(!f.layout.cli_dir().join("ah-fs-snapshots-daemon-arm64").exists());
        run(&f, &mut FakeLaunchd::default()).expect("install succeeds without an arch suffix");
        assert!(!f.layout.versions_dir().join("0.7.0/bin/lib").exists());
    }

    #[test]
    fn a_reinstall_restarts_the_loaded_daemon_on_the_new_payload() {
        let f = fixture(false);
        let mut svc = FakeLaunchd::default();
        run(&f, &mut svc).unwrap();
        fs::write(f.layout.bundled_daemon(), b"signed daemon v3").unwrap();
        svc.calls.clear();
        svc.unload_delay = 2;

        let outcome = run(&f, &mut svc).expect("reinstall succeeds");

        assert!(outcome.restarted);
        let order: Vec<&str> = svc
            .calls
            .iter()
            .map(String::as_str)
            .filter(|c| c.starts_with("bootout") || c.starts_with("bootstrap"))
            .collect();
        assert_eq!(order.len(), 2);
        assert_eq!(order[0], format!("bootout {DAEMON_LABEL}"));
        assert!(order[1].starts_with("bootstrap"));
        // bootstrap waits until launchd has dropped the old service.
        let bootstrap_at = svc.calls.iter().position(|c| c.starts_with("bootstrap")).unwrap();
        let unloaded_checks =
            svc.calls[..bootstrap_at].iter().filter(|c| c.starts_with("is_loaded")).count();
        assert!(unloaded_checks >= 3, "{:?}", svc.calls);
        assert_eq!(
            fs::read(f.layout.current_daemon()).unwrap(),
            b"signed daemon v3"
        );
    }

    #[test]
    fn earlier_versions_are_pruned_after_the_new_one_runs() {
        let f = fixture(false);
        let mut svc = FakeLaunchd::default();
        install_with(
            &f.layout,
            &f.layout.bundled_daemon(),
            "0.6.17",
            &mut svc,
            &mut |_| {},
        )
        .unwrap();
        run(&f, &mut svc).unwrap();
        let names: Vec<String> = fs::read_dir(f.layout.versions_dir())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["0.7.0".to_string()]);
    }

    #[test]
    fn install_refuses_to_run_from_outside_the_bundle() {
        let f = fixture(false);
        let err = install_with(
            &f.layout,
            Path::new("/Users/someone/Downloads/ah-fs-snapshots-daemon"),
            "0.7.0",
            &mut FakeLaunchd::default(),
            &mut |_| {},
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains("must run from app bundle"));
        assert!(!f.layout.privileged_root.exists());
    }

    #[test]
    fn a_plist_that_runs_the_in_bundle_binary_is_refused_before_anything_changes() {
        let f = fixture(false);
        let old = fs::read_to_string(f.layout.bundled_plist()).unwrap().replace(
            &*f.layout.current_daemon().to_string_lossy(),
            &f.layout.bundled_daemon().to_string_lossy(),
        );
        fs::write(f.layout.bundled_plist(), old).unwrap();
        let mut svc = FakeLaunchd::default();
        let err = run(&f, &mut svc).unwrap_err();
        assert!(
            format!("{err:#}").contains("must not run a file inside the app bundle"),
            "{err:#}"
        );
        assert!(!f.layout.privileged_root.exists());
        assert!(!f.layout.installed_plist().exists());
        assert!(svc.calls.is_empty());
    }

    #[test]
    fn a_missing_or_symlinked_bundle_binary_is_an_error_naming_it() {
        let f = fixture(false);
        fs::remove_file(f.layout.bundled_daemon()).unwrap();
        let err = run(&f, &mut FakeLaunchd::default()).unwrap_err();
        assert!(format!("{err:#}").contains(&*f.layout.bundled_daemon().to_string_lossy()));

        std::os::unix::fs::symlink("ah-fs-snapshots-daemon-arm64", f.layout.bundled_daemon())
            .unwrap();
        let err = run(&f, &mut FakeLaunchd::default()).unwrap_err();
        assert!(format!("{err:#}").contains("not a regular file"), "{err:#}");
    }

    #[test]
    fn a_daemon_that_does_not_start_fails_the_install() {
        let f = fixture(false);
        let mut svc = FakeLaunchd {
            never_starts: true,
            ..FakeLaunchd::default()
        };
        let err = run(&f, &mut svc).unwrap_err();
        assert!(format!("{err:#}").contains("did not start"), "{err:#}");
    }

    #[test]
    fn plist_program_reads_the_first_program_argument() {
        let text = "<dict><key>ProgramArguments</key>\n\t<array>\n\t\t<string>/a/b &amp; c</string>\n\t\t<string>start</string></array></dict>";
        assert_eq!(plist_program(text).as_deref(), Some("/a/b & c"));
        assert_eq!(plist_program("<dict></dict>"), None);
    }
}
