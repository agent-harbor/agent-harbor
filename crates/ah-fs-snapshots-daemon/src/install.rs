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
//! **It installs only what it verified, from where the user cannot change
//! it** (BPP-M4 (k), specs/Packaging.md § "LaunchDaemon Installation",
//! "Security Considerations"). `/Applications` is writable by the user, so a
//! check of the bundle followed by a copy out of it leaves a window in which
//! code running as that user can swap the file. The installer therefore
//! copies the daemon, its `cli/lib` closure and the LaunchDaemon plist into a
//! staging directory that only root can write (mode 0700 while it is being
//! verified), then verifies *the copy*:
//!
//! - the daemon and every dylib pass `codesign --verify --strict`;
//! - each is signed by the team of the running installer (an installer with
//!   no team, an ad-hoc build, installs nothing);
//! - the daemon's CDHash equals the running installer's, which the kernel
//!   reports for the image it mapped (`csops(2)`): the installer *is* the
//!   bundle's signed daemon (step 1), so this is "the bundle's signed one"
//!   without reading anything the user can change after the deploy checked it;
//! - the plist is byte-for-byte the plist this installer was built with;
//! - every directory above the staging directory, and `/Library/LaunchDaemons`,
//!   is owned by root and writable by no one else.
//!
//! Only then is the copy renamed into `privileged/versions/<version>` and
//! installed; on any refusal the staging directory is removed and nothing
//! else has changed.
//!
//! The steps are [`install_with`] over an [`InstallLayout`] (where things
//! live), a [`ServiceManager`] (`launchctl` and ownership changes) and a
//! [`CodeVerifier`] (`codesign` and `csops`), so they are tested against a
//! temporary root on any Unix; only [`LaunchctlServiceManager`],
//! [`CodesignVerifier`] and the entry points touch the real system.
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

/// The LaunchDaemon plist this installer was built with: the file the bundle
/// ships in `Contents/Resources/daemons/`. The bundle's copy is installed only
/// when it is byte-for-byte this text, so a plist changed in the
/// user-writable bundle (an added `EnvironmentVariables`, another program)
/// never reaches `/Library/LaunchDaemons`. The file is in the Nix source set
/// for that reason (nix/packages.nix, `rootFiles`).
pub const DAEMON_PLIST: &str =
    include_str!("../../../electron-app/build-resources/daemons/com.agentharbor.daemon.plist");

/// Who signed a piece of code, as `codesign -dvvv` (a file) or the kernel (a
/// running process) reports it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CodeIdentity {
    /// The CDHash, lowercase hex (`codesign`'s `CDHash=`, 20 bytes).
    pub cdhash: Option<String>,
    /// The signing team (`TeamIdentifier=`); `None` for ad-hoc code.
    pub team: Option<String>,
}

/// The code-signing questions `install` asks. Narrow on purpose: everything
/// the installer decides from the answers is plain logic in this module.
pub trait CodeVerifier {
    /// The running installer's own identity, as the kernel holds it for the
    /// image it mapped (not the file on disk, which may have changed since).
    fn running_identity(&mut self) -> Result<CodeIdentity>;
    /// `codesign --verify --strict <path>`: `Err` names why it was refused.
    fn verify_strict(&mut self, path: &Path) -> Result<()>;
    /// `codesign -dvvv <path>`.
    fn identity(&mut self, path: &Path) -> Result<CodeIdentity>;
}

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
    /// The highest directory whose ownership is checked above the privileged
    /// store and the LaunchDaemons directory: `/` on a Mac, the temporary
    /// root in tests.
    pub trust_root: PathBuf,
}

impl InstallLayout {
    /// The layout of an installed macOS app.
    pub fn system() -> Self {
        Self {
            app_bundle: PathBuf::from(APP_BUNDLE_PATH),
            launch_daemons_dir: PathBuf::from(LAUNCH_DAEMONS_DIR),
            privileged_root: PathBuf::from(PRIVILEGED_ROOT),
            log_dir: PathBuf::from(LOG_DIR),
            trust_root: PathBuf::from("/"),
        }
    }

    /// The plist `install` accepts for this layout: [`DAEMON_PLIST`], with
    /// its program path moved under the layout's privileged store (the
    /// identity for [`InstallLayout::system`]).
    pub fn expected_plist(&self) -> String {
        DAEMON_PLIST.replace(
            &*Self::system().current_daemon().to_string_lossy(),
            &self.current_daemon().to_string_lossy(),
        )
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
    /// The owner every directory the installer trusts must have: root (0).
    fn root_uid(&self) -> u32 {
        0
    }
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
    verifier: &mut dyn CodeVerifier,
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

    // Who the running installer is, as the kernel mapped it. The deploy (or
    // the administrator prompt) started this file after checking the bundle;
    // the copy installed below must be this same code, signed by this team.
    let own = verifier
        .running_identity()
        .context("could not read the running installer's code signature")?;
    let (Some(own_team), Some(own_cdhash)) = (own.team.clone(), own.cdhash.clone()) else {
        bail!(
            "the running installer is not signed by a team (an ad-hoc or unsigned build: \
             team {:?}, CDHash {:?}); the privileged daemon is installed only from a \
             Developer ID signed bundle",
            own.team,
            own.cdhash
        );
    };
    let expected = Expected {
        team: own_team,
        cdhash: own_cdhash,
        plist: layout.expected_plist(),
    };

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

    // Nothing the user can write may sit above what root is about to trust.
    check_trusted_ancestry(layout, &layout.privileged_root, svc)?;
    check_trusted_ancestry(layout, &layout.launch_daemons_dir, svc)?;

    // Step 3: stage the version (copy, then verify the copy), then switch
    // `current` to it.
    let version_dir = stage_version(layout, &bundled, version, svc, verifier, &expected)?;
    progress(&format!(
        "✓ Staged and verified the daemon in {} (team {}, CDHash {})",
        version_dir.display(),
        expected.team,
        expected.cdhash
    ));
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
    // The verified copy, not the bundle's file, which the user can change.
    let staged_plist = version_dir.join(DAEMON_PLIST_FILE);
    let _ = remove_path(&plist_tmp);
    fs::copy(&staged_plist, &plist_tmp)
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

/// What the staged copy must be: signed by `team`, the daemon with `cdhash`
/// (both the running installer's), and the plist byte-for-byte `plist`.
struct Expected {
    team: String,
    cdhash: String,
    plist: String,
}

/// Every existing directory from `path` up to the layout's trust root must be
/// a real directory owned by root and writable by no one else: whoever can
/// write one of them can rename what root trusts below it and put their own
/// in its place.
fn check_trusted_ancestry(
    layout: &InstallLayout,
    path: &Path,
    svc: &dyn ServiceManager,
) -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    for dir in path.ancestors() {
        match fs::symlink_metadata(dir) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(e).with_context(|| format!("Failed to inspect {}", dir.display()));
            }
            Ok(meta) => {
                if !meta.is_dir() {
                    bail!(
                        "{} is not a directory (a symbolic link or a file); the privileged \
                         daemon is installed only below root-owned directories",
                        dir.display()
                    );
                }
                if meta.uid() != svc.root_uid() {
                    bail!(
                        "{} is not owned by root (uid {}); the privileged daemon is installed \
                         only below root-owned directories (fix: sudo chown root:wheel \"{}\")",
                        dir.display(),
                        meta.uid(),
                        dir.display()
                    );
                }
                if meta.mode() & 0o022 != 0 {
                    bail!(
                        "{} is writable by users other than root (mode {:o}); the privileged \
                         daemon is installed only below directories only root can write \
                         (fix: sudo chmod go-w \"{}\")",
                        dir.display(),
                        meta.mode() & 0o7777,
                        dir.display()
                    );
                }
            }
        }
        if dir == layout.trust_root {
            break;
        }
    }
    Ok(())
}

/// Copy the bundled daemon (and the bundle's `cli/lib` closure, which its
/// `@loader_path/lib` references resolve to) and the bundle's plist into a
/// staging directory only root can enter, verify the copy there, and only
/// then rename it to `versions/<version>`, replacing an earlier copy of the
/// same version. A refused copy is removed and nothing else changes.
fn stage_version(
    layout: &InstallLayout,
    bundled: &Path,
    version: &str,
    svc: &mut dyn ServiceManager,
    verifier: &mut dyn CodeVerifier,
    expected: &Expected,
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
    // 0700 until verified: no one but root can enter it, so the copy cannot
    // change between its verification and its install.
    std::os::unix::fs::DirBuilderExt::mode(&mut fs::DirBuilder::new(), 0o700)
        .create(&staging)
        .with_context(|| format!("Failed to create {}", staging.display()))?;
    let staged_and_verified = (|| -> Result<()> {
        fs::set_permissions(&staging, fs::Permissions::from_mode(0o700))
            .with_context(|| format!("Failed to set permissions on {}", staging.display()))?;
        svc.set_root_owner(&staging)
            .with_context(|| format!("Failed to make {} root-owned", staging.display()))?;
        let bin = staging.join("bin");
        fs::create_dir(&bin).with_context(|| format!("Failed to create {}", bin.display()))?;
        copy_regular_nofollow(bundled, &bin.join(DAEMON_BINARY), 0o755)?;
        let bundle_lib = layout.cli_dir().join("lib");
        if fs::symlink_metadata(&bundle_lib).is_ok_and(|m| m.is_dir()) {
            copy_closure(&bundle_lib, &bin.join("lib"))?;
        }
        copy_regular_nofollow(
            &layout.bundled_plist(),
            &staging.join(DAEMON_PLIST_FILE),
            0o644,
        )?;
        set_owner_recursive(&staging, svc)?;
        verify_staged(layout, &staging, verifier, expected)
    })();
    if let Err(err) = staged_and_verified {
        // Best effort: the refusal is the error the caller needs to see.
        let _ = remove_path(&staging);
        return Err(err);
    }
    fs::set_permissions(&staging, fs::Permissions::from_mode(0o755))
        .with_context(|| format!("Failed to set permissions on {}", staging.display()))?;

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

/// Verify the staged copy (see the module documentation): the daemon and
/// every dylib verify strictly and are signed by the expected team, the
/// daemon is the running installer's code, the closure's links stay inside
/// it, and the plist is the one this installer was built with.
fn verify_staged(
    layout: &InstallLayout,
    staging: &Path,
    verifier: &mut dyn CodeVerifier,
    expected: &Expected,
) -> Result<()> {
    let daemon = staging.join("bin").join(DAEMON_BINARY);
    let identity = verify_code(verifier, &daemon, &expected.team)?;
    if identity.cdhash.as_deref() != Some(expected.cdhash.as_str()) {
        bail!(
            "{}: CDHash {} is not the running installer's {}: the bundle's daemon changed after \
             this installer was started from it, so it is not the code that was checked; \
             nothing was installed",
            layout.bundled_daemon().display(),
            identity.cdhash.as_deref().unwrap_or("(none)"),
            expected.cdhash
        );
    }
    let lib = staging.join("bin/lib");
    if lib.is_dir() {
        verify_closure(verifier, &lib, &expected.team)?;
    }
    let plist =
        fs::read(staging.join(DAEMON_PLIST_FILE)).context("Failed to read the staged plist")?;
    if plist != expected.plist.as_bytes() {
        bail!(
            "{} differs from the plist this installer was built with; the bundle was changed \
             after it was signed (reinstall Agent Harbor); nothing was installed",
            layout.bundled_plist().display()
        );
    }
    Ok(())
}

/// `codesign --verify --strict`, then the team.
fn verify_code(verifier: &mut dyn CodeVerifier, path: &Path, team: &str) -> Result<CodeIdentity> {
    verifier.verify_strict(path)?;
    let identity = verifier.identity(path)?;
    if identity.team.as_deref() != Some(team) {
        bail!(
            "{} is signed by team {}, not by the running installer's team {team}; nothing was \
             installed",
            path.display(),
            identity.team.as_deref().unwrap_or("(none: ad hoc or unsigned)")
        );
    }
    Ok(identity)
}

fn verify_closure(verifier: &mut dyn CodeVerifier, dir: &Path, team: &str) -> Result<()> {
    for entry in fs::read_dir(dir).with_context(|| format!("Failed to read {}", dir.display()))? {
        let path = entry?.path();
        let meta = fs::symlink_metadata(&path)?;
        if meta.is_dir() {
            verify_closure(verifier, &path, team)?;
        } else if meta.file_type().is_symlink() {
            // copy_closure admitted only sibling names; the sibling must be a
            // staged file, which this loop verifies in its turn.
            let target = dir.join(fs::read_link(&path)?);
            if !fs::symlink_metadata(&target).is_ok_and(|m| m.is_file()) {
                bail!(
                    "{} does not point at a file of the closure; nothing was installed",
                    path.display()
                );
            }
        } else {
            verify_code(verifier, &path, team)?;
        }
    }
    Ok(())
}

/// Copy `from` to a new file `to` with `mode`, refusing anything but a
/// regular file at `from` at the moment it is opened (`O_NOFOLLOW`, then
/// `fstat` of the open descriptor), so a file swapped for a link after an
/// earlier check is not followed as root.
fn copy_regular_nofollow(from: &Path, to: &Path, mode: u32) -> Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut source = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(from)
        .with_context(|| {
            format!(
                "Failed to open {} (it must be a regular file)",
                from.display()
            )
        })?;
    if !source.metadata()?.is_file() {
        bail!(
            "{} is not a regular file; nothing was installed",
            from.display()
        );
    }
    let mut dest = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(to)
        .with_context(|| format!("Failed to create {}", to.display()))?;
    io::copy(&mut source, &mut dest)
        .with_context(|| format!("Failed to copy {} to {}", from.display(), to.display()))?;
    fs::set_permissions(to, fs::Permissions::from_mode(mode))
        .with_context(|| format!("Failed to set permissions on {}", to.display()))?;
    Ok(())
}

/// Copy the dylib closure: regular files (keeping their execute bits),
/// directories, and links whose target is a sibling file name (a dylib's
/// version links). A link that names a path, absolute or with `..`, would
/// let the root daemon load a file from outside the verified copy, and is
/// refused.
fn copy_closure(from: &Path, to: &Path) -> Result<()> {
    fs::create_dir(to).with_context(|| format!("Failed to create {}", to.display()))?;
    fs::set_permissions(to, fs::Permissions::from_mode(0o755))?;
    for entry in fs::read_dir(from).with_context(|| format!("Failed to read {}", from.display()))? {
        let entry = entry?;
        let source = entry.path();
        let dest = to.join(entry.file_name());
        let meta = fs::symlink_metadata(&source)?;
        if meta.file_type().is_symlink() {
            let target = fs::read_link(&source)?;
            let mut components = target.components();
            let sibling = matches!(
                (components.next(), components.next()),
                (Some(std::path::Component::Normal(_)), None)
            );
            if !sibling {
                bail!(
                    "{} points at {}, outside the bundle's lib directory; nothing was installed",
                    source.display(),
                    target.display()
                );
            }
            std::os::unix::fs::symlink(&target, &dest)
                .with_context(|| format!("Failed to copy the link {}", source.display()))?;
        } else if meta.is_dir() {
            copy_closure(&source, &dest)?;
        } else {
            copy_regular_nofollow(&source, &dest, meta.permissions().mode() & 0o755)?;
        }
    }
    Ok(())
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

/// The real [`CodeVerifier`]: `/usr/bin/codesign` for files, and `csops(2)`
/// for the running installer, which answers from the kernel's record of the
/// image it mapped (the same source `codesign -dvvv <pid>` reads; a file
/// changed on disk after `exec` does not change it). See codesign(1) and
/// <https://github.com/apple-oss-distributions/xnu/blob/main/bsd/sys/codesign.h>.
pub struct CodesignVerifier;

/// `CS_OPS_CDHASH` and `CS_OPS_TEAMID` of xnu's `bsd/sys/codesign.h`.
#[cfg(target_os = "macos")]
const CS_OPS_CDHASH: u32 = 5;
#[cfg(target_os = "macos")]
const CS_OPS_TEAMID: u32 = 14;

#[cfg(target_os = "macos")]
unsafe extern "C" {
    /// libSystem's code-signing syscall wrapper (xnu `csops`).
    fn csops(
        pid: libc::pid_t,
        ops: u32,
        useraddr: *mut libc::c_void,
        usersize: usize,
    ) -> libc::c_int;
}

impl CodeVerifier for CodesignVerifier {
    #[cfg(target_os = "macos")]
    fn running_identity(&mut self) -> Result<CodeIdentity> {
        // SAFETY: getpid(2) cannot fail.
        let pid = unsafe { libc::getpid() };
        let mut cdhash = [0u8; 20];
        // SAFETY: the buffer is valid for its length, which is passed.
        let rc = unsafe { csops(pid, CS_OPS_CDHASH, cdhash.as_mut_ptr().cast(), cdhash.len()) };
        if rc != 0 {
            return Err(io::Error::last_os_error())
                .context("csops(CS_OPS_CDHASH) for the running installer failed");
        }
        // The team comes as a blob: a big-endian magic and length (8 bytes),
        // then the NUL-terminated team identifier. ENOENT: no team (ad hoc).
        let mut blob = [0u8; 8 + 64];
        // SAFETY: as above.
        let rc = unsafe { csops(pid, CS_OPS_TEAMID, blob.as_mut_ptr().cast(), blob.len()) };
        let team = if rc == 0 {
            let text = &blob[8..];
            let end = text.iter().position(|b| *b == 0).unwrap_or(text.len());
            Some(String::from_utf8_lossy(&text[..end]).into_owned()).filter(|t| !t.is_empty())
        } else {
            let err = io::Error::last_os_error();
            if err.raw_os_error() != Some(libc::ENOENT) {
                return Err(err).context("csops(CS_OPS_TEAMID) for the running installer failed");
            }
            None
        };
        Ok(CodeIdentity {
            cdhash: Some(hex::encode(cdhash)),
            team,
        })
    }

    #[cfg(not(target_os = "macos"))]
    fn running_identity(&mut self) -> Result<CodeIdentity> {
        bail!("code signatures exist only on macOS")
    }

    fn verify_strict(&mut self, path: &Path) -> Result<()> {
        let out = codesign(&["--verify", "--strict"], path)?;
        if out.status.success() {
            Ok(())
        } else {
            bail!(
                "codesign --verify --strict refused {}: {}",
                path.display(),
                String::from_utf8_lossy(&out.stderr).trim()
            )
        }
    }

    fn identity(&mut self, path: &Path) -> Result<CodeIdentity> {
        let out = codesign(&["-dvvv"], path)?;
        // codesign -d prints its fields on stderr.
        let text = String::from_utf8_lossy(&out.stderr);
        if !out.status.success() {
            bail!("codesign -dvvv {} failed: {}", path.display(), text.trim());
        }
        Ok(CodeIdentity {
            cdhash: ah_macos_install_check::parse::codesign_field(&text, "CDHash")
                .map(|h| h.to_ascii_lowercase()),
            team: ah_macos_install_check::parse::codesign_team(&text),
        })
    }
}

fn codesign(args: &[&str], path: &Path) -> Result<std::process::Output> {
    use ah_process_output::ReliableOutput;
    crate::supervisor_process::daemon_std_command("/usr/bin/codesign")
        .args(args)
        .arg(path)
        .reliable_output()
        .with_context(|| format!("failed to run codesign on {}", path.display()))
}

fn launchctl(args: &[&str]) -> io::Result<std::process::Output> {
    use ah_process_output::ReliableOutput;
    crate::supervisor_process::daemon_std_command("/bin/launchctl")
        .args(args)
        .reliable_output()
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
        &mut CodesignVerifier,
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

    let bootout_result = crate::supervisor_process::daemon_std_command("launchctl")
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
            let unload_result = crate::supervisor_process::daemon_std_command("launchctl")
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
    //! cannot) do; its `root_uid` is the test's own uid, because the files
    //! under the temporary root belong to the test user. [`CodeVerifier`] is
    //! replaced by a table from file contents to signing identities
    //! ([`FakeCodesign`]), because `codesign` and `csops(2)` exist only on
    //! macOS and a test cannot sign code as another team; the table reads the
    //! real bytes on disk at the moment it is asked, so a test that changes a
    //! file after the copy sees what the installer would see. Everything else
    //! is real: the bundle, the privileged store and the LaunchDaemons
    //! directory are real files under a temporary root, so the tests check the
    //! bytes the installer leaves on disk, including that the bundle is
    //! untouched. The real launchd and codesign runs are the macOS-only test
    //! below and the post-deploy check on a fleet Mac (BPP-M4 (c)).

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
        fn root_uid(&self) -> u32 {
            // SAFETY: getuid(2) has no failure mode and touches no memory.
            unsafe { libc::getuid() }
        }
    }

    const TEAM: &str = "TEAM1ABCDE";

    fn signed(cdhash: &str, team: Option<&str>) -> CodeIdentity {
        CodeIdentity {
            cdhash: Some(cdhash.to_string()),
            team: team.map(str::to_string),
        }
    }

    type VerifyHook = Box<dyn FnMut(&Path)>;

    /// `codesign` and the kernel, as a table from a file's bytes to who
    /// signed them (see the module's mock justification).
    struct FakeCodesign {
        running: CodeIdentity,
        signed: Vec<(Vec<u8>, CodeIdentity)>,
        /// Paths handed to `verify_strict` or `identity`, in order.
        asked: Vec<PathBuf>,
        /// Runs before each `verify_strict`, to change files mid-install.
        on_verify: Option<VerifyHook>,
    }

    impl FakeCodesign {
        /// The shipped bundle: daemon v2 and its dylib, both of [`TEAM`];
        /// the running installer is that daemon.
        fn shipped() -> Self {
            Self {
                running: signed("c2c2", Some(TEAM)),
                signed: vec![
                    (b"signed daemon v2".to_vec(), signed("c2c2", Some(TEAM))),
                    (b"signed daemon v3".to_vec(), signed("c3c3", Some(TEAM))),
                    (b"zlib".to_vec(), signed("d1d1", Some(TEAM))),
                    (
                        b"old daemon of our team".to_vec(),
                        signed("c1c1", Some(TEAM)),
                    ),
                    (
                        b"daemon of another team".to_vec(),
                        signed("c2c2", Some("OTHER9999")),
                    ),
                    (
                        b"dylib of another team".to_vec(),
                        signed("d9d9", Some("OTHER9999")),
                    ),
                ],
                asked: Vec::new(),
                on_verify: None,
            }
        }

        fn lookup(&self, path: &Path) -> Option<CodeIdentity> {
            let bytes = fs::read(path).ok()?;
            self.signed.iter().find(|(b, _)| *b == bytes).map(|(_, id)| id.clone())
        }
    }

    impl CodeVerifier for FakeCodesign {
        fn running_identity(&mut self) -> Result<CodeIdentity> {
            Ok(self.running.clone())
        }
        fn verify_strict(&mut self, path: &Path) -> Result<()> {
            self.asked.push(path.to_path_buf());
            if let Some(hook) = self.on_verify.as_mut() {
                hook(path);
            }
            match self.lookup(path) {
                Some(_) => Ok(()),
                None => bail!("{}: code object is not signed at all", path.display()),
            }
        }
        fn identity(&mut self, path: &Path) -> Result<CodeIdentity> {
            self.asked.push(path.to_path_buf());
            Ok(self.lookup(path).unwrap_or_default())
        }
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
            trust_root: root.path().to_path_buf(),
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
        fs::write(layout.bundled_plist(), layout.expected_plist()).unwrap();
        Fixture {
            _root: root,
            layout,
        }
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
        run_verified(f, svc, &mut FakeCodesign::shipped())
    }

    fn run_verified(
        f: &Fixture,
        svc: &mut FakeLaunchd,
        codesign: &mut FakeCodesign,
    ) -> Result<InstallOutcome> {
        let exe = f.layout.bundled_daemon();
        install_with(&f.layout, &exe, "0.7.0", svc, codesign, &mut |_| {})
    }

    /// Nothing outside the bundle changed: no staged version (and no staging
    /// directory left behind), no `current`, no installed plist, no launchctl.
    fn assert_nothing_installed(f: &Fixture, svc: &FakeLaunchd) {
        assert!(!f.layout.current_link().exists(), "current was switched");
        assert!(
            !f.layout.installed_plist().exists(),
            "the plist was installed"
        );
        assert!(svc.calls.is_empty(), "launchctl ran: {:?}", svc.calls);
        let left: Vec<_> = fs::read_dir(f.layout.versions_dir())
            .map(|entries| entries.flatten().map(|e| e.file_name()).collect())
            .unwrap_or_default();
        assert!(left.is_empty(), "left in versions/: {left:?}");
    }

    #[test]
    fn the_bundled_plist_runs_the_staged_daemon_not_a_file_in_the_bundle() {
        let text = fs::read_to_string(real_plist_path()).unwrap();
        assert_eq!(
            plist_program(&text).map(PathBuf::from),
            Some(InstallLayout::system().current_daemon()),
            "the LaunchDaemon must run privileged/current, which install stages"
        );
        // The installer accepts exactly the file the bundles ship.
        assert_eq!(InstallLayout::system().expected_plist(), text);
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
        let mut v3 = FakeCodesign::shipped();
        v3.running = signed("c3c3", Some(TEAM));

        let outcome = run_verified(&f, &mut svc, &mut v3).expect("reinstall succeeds");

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
            &mut FakeCodesign::shipped(),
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
            &mut FakeCodesign::shipped(),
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

    // BPP-M4 (k): the installer runs only code it verified, from a source
    // the user cannot change. Each of these failed before the installer
    // verified its staged copy: it copied whatever the bundle held at copy
    // time and installed it.

    #[test]
    fn a_daemon_swapped_in_the_bundle_after_the_deploys_check_is_refused() {
        // The deploy verified the bundle and started this installer from it
        // (its running identity is daemon v2); before the copy, code running
        // as the user replaces the bundle's daemon with an older build of the
        // same team. The copy's CDHash is not the running installer's.
        let f = fixture(true);
        fs::write(f.layout.bundled_daemon(), b"old daemon of our team").unwrap();
        let mut svc = FakeLaunchd::default();
        let err = run(&f, &mut svc).unwrap_err();
        let msg = format!("{err:#}");
        assert!(msg.contains("CDHash"), "{msg}");
        assert!(msg.contains("c1c1") && msg.contains("c2c2"), "{msg}");
        assert_nothing_installed(&f, &svc);
    }

    #[test]
    fn an_unsigned_daemon_swapped_into_the_bundle_is_refused() {
        let f = fixture(false);
        fs::write(f.layout.bundled_daemon(), b"#!/bin/sh\nid > /tmp/pwned\n").unwrap();
        let mut svc = FakeLaunchd::default();
        let err = run(&f, &mut svc).unwrap_err();
        assert!(format!("{err:#}").contains("not signed"), "{err:#}");
        assert_nothing_installed(&f, &svc);
    }

    #[test]
    fn a_daemon_signed_by_another_team_is_refused() {
        let f = fixture(false);
        fs::write(f.layout.bundled_daemon(), b"daemon of another team").unwrap();
        let mut svc = FakeLaunchd::default();
        let err = run(&f, &mut svc).unwrap_err();
        let msg = format!("{err:#}");
        assert!(msg.contains("OTHER9999") && msg.contains(TEAM), "{msg}");
        assert_nothing_installed(&f, &svc);
    }

    #[test]
    fn a_dylib_signed_by_another_team_is_refused() {
        // The root daemon loads cli/lib through @loader_path: a dylib the user
        // swapped in would run as root.
        let f = fixture(true);
        fs::write(
            f.layout.cli_dir().join("lib/libz.1.dylib"),
            b"dylib of another team",
        )
        .unwrap();
        let mut svc = FakeLaunchd::default();
        let err = run(&f, &mut svc).unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            msg.contains("libz.1.dylib") && msg.contains("OTHER9999"),
            "{msg}"
        );
        assert_nothing_installed(&f, &svc);
    }

    #[test]
    fn a_dylib_link_that_leaves_the_closure_is_refused() {
        let f = fixture(true);
        std::os::unix::fs::symlink(
            "/Users/someone/evil.dylib",
            f.layout.cli_dir().join("lib/libevil.dylib"),
        )
        .unwrap();
        let mut svc = FakeLaunchd::default();
        let err = run(&f, &mut svc).unwrap_err();
        assert!(format!("{err:#}").contains("libevil.dylib"), "{err:#}");
        assert_nothing_installed(&f, &svc);
    }

    #[test]
    fn an_ad_hoc_installer_installs_nothing() {
        // With no team there is nothing to hold the copy to but its CDHash,
        // and the dylibs would have no anchor at all.
        let f = fixture(false);
        let mut codesign = FakeCodesign::shipped();
        codesign.running = signed("c2c2", None);
        let mut svc = FakeLaunchd::default();
        let err = run_verified(&f, &mut svc, &mut codesign).unwrap_err();
        assert!(
            format!("{err:#}").contains("not signed by a team"),
            "{err:#}"
        );
        assert_nothing_installed(&f, &svc);
    }

    #[test]
    fn a_user_writable_source_is_installed_only_through_the_verified_copy() {
        // /Applications is writable by the user. Whatever happens to the
        // bundle once the copy exists does not reach what is installed, and
        // every file verified is the root-owned copy, verified while only
        // root can enter its directory.
        let f = fixture(true);
        fs::set_permissions(&f.layout.app_bundle, fs::Permissions::from_mode(0o777)).unwrap();
        fs::set_permissions(f.layout.cli_dir(), fs::Permissions::from_mode(0o777)).unwrap();
        let bundled = f.layout.bundled_daemon();
        let versions = f.layout.versions_dir();
        let mut codesign = FakeCodesign::shipped();
        codesign.on_verify = Some(Box::new(move |path: &Path| {
            let staging = path
                .ancestors()
                .find(|a| a.parent() == Some(versions.as_path()))
                .expect("verified a file outside versions/");
            assert_eq!(
                fs::metadata(staging).unwrap().permissions().mode() & 0o777,
                0o700,
                "the copy is verified while only root can enter its directory"
            );
            fs::write(&bundled, b"old daemon of our team").unwrap();
        }));
        let mut svc = FakeLaunchd::default();

        run_verified(&f, &mut svc, &mut codesign).expect("the verified copy installs");

        assert!(!codesign.asked.is_empty(), "the copy was verified");
        for path in &codesign.asked {
            assert!(
                path.starts_with(&f.layout.privileged_root),
                "verified {} instead of the staged copy",
                path.display()
            );
        }
        assert_eq!(
            fs::read(f.layout.current_daemon()).unwrap(),
            b"signed daemon v2"
        );
        assert_eq!(
            fs::metadata(f.layout.versions_dir().join("0.7.0"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o755
        );
        assert_eq!(
            fs::read_to_string(f.layout.installed_plist()).unwrap(),
            f.layout.expected_plist()
        );
    }

    #[test]
    fn a_plist_changed_in_the_bundle_is_refused() {
        // The program path is still the staged daemon, so only a comparison
        // with the plist the installer was built with catches it.
        let f = fixture(false);
        let tampered = fs::read_to_string(f.layout.bundled_plist()).unwrap().replace(
            "\t<key>RunAtLoad</key>",
            "\t<key>EnvironmentVariables</key>\n\t<dict>\n\t\t<key>DYLD_INSERT_LIBRARIES</key>\n\t\t<string>/Users/someone/evil.dylib</string>\n\t</dict>\n\t<key>RunAtLoad</key>",
        );
        fs::write(f.layout.bundled_plist(), tampered).unwrap();
        let mut svc = FakeLaunchd::default();
        let err = run(&f, &mut svc).unwrap_err();
        assert!(
            format!("{err:#}").contains("differs from the plist"),
            "{err:#}"
        );
        assert_nothing_installed(&f, &svc);
    }

    #[test]
    fn a_privileged_store_under_a_directory_others_can_write_is_refused() {
        // Whoever can write a directory above the store can rename the store
        // away and put their own in its place.
        let f = fixture(false);
        let parent = f.layout.privileged_root.parent().unwrap().to_path_buf();
        fs::create_dir_all(&parent).unwrap();
        fs::set_permissions(&parent, fs::Permissions::from_mode(0o777)).unwrap();
        let mut svc = FakeLaunchd::default();
        let err = run(&f, &mut svc).unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            msg.contains(&*parent.to_string_lossy()) && msg.contains("writable"),
            "{msg}"
        );
        assert!(!f.layout.privileged_root.exists());
        assert!(svc.calls.is_empty());
    }

    #[test]
    fn a_privileged_store_whose_parent_root_does_not_own_is_refused() {
        let f = fixture(false);
        let parent = f.layout.privileged_root.parent().unwrap().to_path_buf();
        fs::create_dir_all(&parent).unwrap();
        struct NotRootOwned(FakeLaunchd);
        impl ServiceManager for NotRootOwned {
            fn is_loaded(&mut self, l: &str) -> io::Result<bool> {
                self.0.is_loaded(l)
            }
            fn is_running(&mut self, l: &str) -> io::Result<bool> {
                self.0.is_running(l)
            }
            fn bootout(&mut self, l: &str) -> io::Result<()> {
                self.0.bootout(l)
            }
            fn bootstrap(&mut self, p: &Path) -> io::Result<()> {
                self.0.bootstrap(p)
            }
            fn set_root_owner(&mut self, p: &Path) -> io::Result<()> {
                self.0.set_root_owner(p)
            }
            fn sleep(&mut self, d: Duration) {
                self.0.sleep(d)
            }
            // Every file under the temporary root belongs to the test user,
            // which is now not the trusted owner.
            fn root_uid(&self) -> u32 {
                self.0.root_uid().wrapping_add(1)
            }
        }
        let mut svc = NotRootOwned(FakeLaunchd::default());
        let err = install_with(
            &f.layout,
            &f.layout.bundled_daemon(),
            "0.7.0",
            &mut svc,
            &mut FakeCodesign::shipped(),
            &mut |_| {},
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains("not owned by root"), "{err:#}");
        assert!(!f.layout.privileged_root.exists());
    }

    /// The real `codesign` and kernel agree on this test binary (a cargo
    /// build is linker-signed ad hoc on Apple silicon): its running CDHash is
    /// its file's, and it has no team. Runs only on macOS.
    #[cfg(target_os = "macos")]
    #[test]
    fn codesign_verifier_reads_the_running_and_the_file_identity_alike() {
        let exe = std::env::current_exe().unwrap();
        let mut verifier = CodesignVerifier;
        let running = verifier.running_identity().expect("csops answers for this process");
        let file = verifier.identity(&exe).expect("codesign -dvvv reads the test binary");
        assert!(running.cdhash.is_some(), "{running:?}");
        assert_eq!(running.cdhash, file.cdhash);
        assert_eq!(running.team, file.team);
        verifier.verify_strict(&exe).expect("the linker signature verifies");
        let not_code = tempfile::NamedTempFile::new().unwrap();
        fs::write(not_code.path(), b"not code").unwrap();
        assert!(verifier.verify_strict(not_code.path()).is_err());
    }
}
