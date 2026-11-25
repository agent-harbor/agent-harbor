// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Login autostart for the Tier-1 launcher.
//!
//! The renderers, the installers, the status probes and the never-elevate rule
//! all live in [`ah_core::resident::autostart`]. This module is the Tier-1
//! launcher's *identity* applied to that one engine — Fleet Connect M4 needed a
//! second registration (the per-user daemon), and a second copy of the three
//! platform backends would have been a second place for "no elevation, ever" to
//! drift.
//!
//! See `specs/Public/Auto-Daemonization.md` §_Resident modes_.

use std::{
    fs, io,
    io::Read as _,
    path::{Path, PathBuf},
};

use ah_core::resident::autostart::{AutostartEngine, AutostartPlatform, AutostartSpec};
use md5::{Digest as _, Md5};

pub use ah_core::resident::autostart::{
    AutostartAction, AutostartApp, AutostartError, AutostartOutcome, AutostartPaths,
    AutostartState, AutostartStatus, BACKGROUND_APP, CommandOutput, CommandRunner, CommandSpec,
    LEGACY_TIER1_APP, LingerState, LinuxStartTarget, StartScope, SystemCommandRunner,
    WINDOWS_RUN_KEY_PATH, render_linux_systemd_unit, render_macos_launchd_plist,
    render_windows_run_value,
};

/// The Tier-1 launcher's launchd label and plist stem.
pub const APP_ID: &str = BACKGROUND_APP.app_id;
/// The Tier-1 launcher's Windows `Run` value name.
pub const APP_NAME: &str = BACKGROUND_APP.display_name;
/// The Tier-1 launcher's `systemd --user` unit file name.
pub const SYSTEMD_UNIT_NAME: &str = BACKGROUND_APP.systemd_unit_name;
/// Retained spelling of [`APP_NAME`]: the Run value name is what the user sees
/// in Task Manager's Startup tab, and it is a distinct concept from the label.
pub const WINDOWS_RUN_VALUE_NAME: &str = BACKGROUND_APP.display_name;

/// The Tier-1 launcher's registration, pointing at `binary_path`.
///
/// Bound to the graphical session on Linux: Tier 1 needs the session's display
/// and must stop at logout while that display still exists
/// (specs/Agent-Harbor-GUI.md § "Background Process Login Start From an
/// AppImage", rule 4).
///
/// Relaunched after a crash on every platform that can be, throttled as the
/// daemon's registration is (STL-M4, operator, 2026-11-18): the one definition
/// is [`ah_core::resident::start_at_startup::background_spec`], which `ah
/// server autostart` registers too.
pub fn background_spec(binary_path: impl Into<PathBuf>) -> AutostartSpec {
    ah_core::resident::start_at_startup::background_spec(binary_path)
}

/// The argument that makes a packaged AppImage start the Background Process
/// instead of the GUI: its dispatcher (electron-app/build-resources/
/// linux-dispatcher.sh) `exec`s the bundled launcher on it.
pub const APPIMAGE_BACKGROUND_PROCESS_ARG: &str = "--background-process";

/// The registration of a packaged AppImage: the image itself, with
/// [`APPIMAGE_BACKGROUND_PROCESS_ARG`], skipped at login while the image is
/// not an executable file (specs/Agent-Harbor-GUI.md § "Background Process
/// Login Start From an AppImage", rules 1, 4 and 6).
///
/// `APPIMAGELAUNCHER_DISABLE=1` keeps AppImageLauncher from asking whether to
/// integrate the image at every login (fact A13), and
/// `APPIMAGE_SILENT_INSTALL=1` skips `AppRun`'s licence dialog, which at
/// login could only fail and be retried (fact A15); the dispatcher removes
/// both again for the app the Background Process opens.
///
/// `extract_base` is for a GUI the runtime extracted (a host without FUSE):
/// the login start extracts too (`APPIMAGE_EXTRACT_AND_RUN=1`), into this
/// private directory (`TMPDIR`), without removing the extraction when Tier 1
/// exits (`NO_CLEANUP=1`, fact A16); `AH_BACKGROUND_OUTER_TMPDIR` is empty so
/// the dispatcher unsets `TMPDIR` for Tier 1 and what it starts (rule 6).
pub fn appimage_background_spec(
    image: impl Into<PathBuf>,
    extract_base: Option<&Path>,
) -> AutostartSpec {
    let image = image.into();
    let mut environment: Vec<(String, String)> = vec![
        ("APPIMAGELAUNCHER_DISABLE".to_owned(), "1".to_owned()),
        ("APPIMAGE_SILENT_INSTALL".to_owned(), "1".to_owned()),
    ];
    if let Some(base) = extract_base {
        environment.extend([
            ("APPIMAGE_EXTRACT_AND_RUN".to_owned(), "1".to_owned()),
            ("NO_CLEANUP".to_owned(), "1".to_owned()),
            ("TMPDIR".to_owned(), base.to_string_lossy().into_owned()),
            ("AH_BACKGROUND_OUTER_TMPDIR".to_owned(), String::new()),
        ]);
    }
    AutostartSpec::new(BACKGROUND_APP, image.clone())
        .with_args([APPIMAGE_BACKGROUND_PROCESS_ARG])
        .with_environment(environment)
        .with_condition_file_is_executable(image)
        .with_graphical_session()
        .with_keep_alive_after_failure(true)
}

/// The directory the AppImage runtime extracts `image` into under `base`:
/// `appimage_extracted_` and the lowercase hex MD5 of the image file, as
/// AppImageKit's and type2-runtime's `runtime.c` name it (fact A16).
pub fn appimage_extraction_dir(base: &Path, image: &Path) -> io::Result<PathBuf> {
    let mut file = fs::File::open(image)?;
    let mut hasher = Md5::new();
    let mut buffer = vec![0u8; 1 << 16];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    let digest = hasher.finalize();
    let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    Ok(base.join(format!("{APPIMAGE_EXTRACTION_PREFIX}{hex}")))
}

/// The name prefix of an AppImage runtime's extraction directory.
const APPIMAGE_EXTRACTION_PREFIX: &str = "appimage_extracted_";

/// Whether `name` is exactly an extraction directory's name: the prefix and
/// 32 lowercase hexadecimal digits.
fn is_extraction_name(name: &str) -> bool {
    name.strip_prefix(APPIMAGE_EXTRACTION_PREFIX).is_some_and(|hex| {
        hex.len() == 32 && hex.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    })
}

/// What [`prune_appimage_extractions`] did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct PruneReport {
    /// Extractions removed.
    pub removed: Vec<PathBuf>,
    /// Extractions kept because a process of this user uses them.
    pub in_use: Vec<PathBuf>,
    /// Extractions, or the base itself, that could not be read or removed,
    /// with the reason.
    pub failed: Vec<(PathBuf, String)>,
}

/// Remove the stale extractions under rule 6's private base `base`: every
/// directory directly in it named like the runtime's extraction directory,
/// except `keep` (the registered image's) and any a process of this user
/// still uses (see [`paths_in_use`]). Nothing else is touched, and symbolic
/// links are neither followed nor removed. Never fails: what could not be
/// done is in [`PruneReport::failed`].
pub fn prune_appimage_extractions(base: &Path, keep: &Path) -> PruneReport {
    let mut report = PruneReport::default();
    let entries = match fs::read_dir(base) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return report,
        Err(error) => {
            report.failed.push((base.to_path_buf(), error.to_string()));
            return report;
        }
    };
    let mut candidates = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let is_directory = entry.file_type().is_ok_and(|kind| kind.is_dir());
        let named = entry.file_name().to_str().is_some_and(is_extraction_name);
        if is_directory && named && path != keep {
            candidates.push(path);
        }
    }
    if candidates.is_empty() {
        return report;
    }
    let used = paths_in_use();
    for path in candidates {
        // /proc names resolved paths; compare against the resolved directory.
        let resolved = path.canonicalize().unwrap_or_else(|_| path.clone());
        if used.iter().any(|used| used.starts_with(&resolved)) {
            report.in_use.push(path);
            continue;
        }
        // `remove_dir_all` does not follow symbolic links inside the tree.
        match fs::remove_dir_all(&path) {
            Ok(()) => report.removed.push(path),
            Err(error) => report.failed.push((path, error.to_string())),
        }
    }
    report
}

/// Every path a process this user can inspect has as its executable, its
/// working directory, an open file or a mapped file (proc(5): `exe`, `cwd`,
/// `fd/*`, `maps`). Other users' entries are unreadable and skipped; they
/// cannot use a directory in a 0700 base anyway.
fn paths_in_use() -> Vec<PathBuf> {
    let mut used = Vec::new();
    let Ok(processes) = fs::read_dir("/proc") else {
        return used;
    };
    for process in processes.flatten() {
        if !process
            .file_name()
            .to_str()
            .is_some_and(|name| name.bytes().all(|b| b.is_ascii_digit()))
        {
            continue;
        }
        let dir = process.path();
        for link in ["exe", "cwd"] {
            if let Ok(target) = fs::read_link(dir.join(link)) {
                used.push(target);
            }
        }
        if let Ok(descriptors) = fs::read_dir(dir.join("fd")) {
            for descriptor in descriptors.flatten() {
                if let Ok(target) = fs::read_link(descriptor.path()) {
                    used.push(target);
                }
            }
        }
        if let Ok(maps) = fs::read_to_string(dir.join("maps")) {
            // `address perms offset dev inode pathname`; only the pathname
            // contains `/`, and it may contain spaces.
            for line in maps.lines() {
                if let Some(at) = line.find('/') {
                    used.push(PathBuf::from(&line[at..]));
                }
            }
        }
    }
    used
}

/// Make rule 6's private base: created if missing, mode 0700.
pub fn prepare_appimage_extract_base(base: &Path) -> io::Result<()> {
    fs::create_dir_all(base)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(base, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// The line `install` prints on stdout (rule 3): `running: yes` when the
/// login supervisor reports the registration running after `install`
/// (systemd `ActiveState=active`, launchd `state = running`), else
/// `running: no`. The GUI starts Tier 1 itself only on `running: no`.
pub fn install_report_line(status: &AutostartStatus) -> &'static str {
    let running = status
        .last_run
        .as_ref()
        .and_then(|run| run.state.as_deref())
        .is_some_and(|state| state == "active" || state == "running");
    if running {
        "running: yes"
    } else {
        "running: no"
    }
}

/// The Tier-1 launcher's registration, pointing at the running executable.
pub fn background_spec_for_current_exe() -> anyhow::Result<AutostartSpec> {
    Ok(background_spec(std::env::current_exe().map_err(|err| {
        anyhow::anyhow!("failed to resolve the current executable: {err}")
    })?))
}

/// An engine bound to the Tier-1 launcher on an explicit platform and path root.
pub fn engine<'r>(
    platform: AutostartPlatform,
    paths: AutostartPaths,
    runner: &'r dyn CommandRunner,
) -> AutostartEngine<'r> {
    AutostartEngine::new(platform, paths, BACKGROUND_APP, runner)
}

/// Install the Tier-1 login registration on this host.
pub fn install_for_current_platform(spec: &AutostartSpec) -> anyhow::Result<AutostartOutcome> {
    let engine = AutostartEngine::for_current_host(BACKGROUND_APP)?;
    let outcome = engine.enable(spec)?;
    remove_legacy_registration();
    Ok(outcome)
}

/// Remove the registration left from when this program was `ah-tier1`.
/// Best effort: a missing legacy registration is the common case.
fn remove_legacy_registration() {
    let Ok(engine) = AutostartEngine::for_current_host(LEGACY_TIER1_APP) else {
        return;
    };
    if let Ok(spec) = AutostartSpec::current_exe(LEGACY_TIER1_APP) {
        let _ = engine.disable(&spec);
    }
}

/// Remove the Tier-1 login registration on this host.
pub fn uninstall_for_current_platform() -> anyhow::Result<AutostartOutcome> {
    let engine = AutostartEngine::for_current_host(BACKGROUND_APP)?;
    // `disable` needs a spec only to describe what *would* be registered, which
    // the removal path never writes.
    let spec = AutostartSpec::current_exe(BACKGROUND_APP)?;
    let outcome = engine.disable(&spec)?;
    remove_legacy_registration();
    Ok(outcome)
}

/// What the platform supervisor says about the Tier-1 registration.
pub fn status_for_current_platform() -> anyhow::Result<AutostartStatus> {
    let engine = AutostartEngine::for_current_host(BACKGROUND_APP)?;
    let spec = AutostartSpec::current_exe(BACKGROUND_APP)?;
    Ok(engine.status(&spec))
}

/// Install through an explicit path root — the seam tests drive.
pub fn install_linux(
    spec: &AutostartSpec,
    paths: &AutostartPaths,
    runner: &dyn CommandRunner,
) -> anyhow::Result<AutostartOutcome> {
    Ok(engine(AutostartPlatform::Linux, paths.clone(), runner).enable(spec)?)
}

pub fn uninstall_linux(
    spec: &AutostartSpec,
    paths: &AutostartPaths,
    runner: &dyn CommandRunner,
) -> anyhow::Result<AutostartOutcome> {
    Ok(engine(AutostartPlatform::Linux, paths.clone(), runner).disable(spec)?)
}

pub fn install_macos(
    spec: &AutostartSpec,
    paths: &AutostartPaths,
    runner: &dyn CommandRunner,
) -> anyhow::Result<AutostartOutcome> {
    Ok(engine(AutostartPlatform::Macos, paths.clone(), runner).enable(spec)?)
}

pub fn uninstall_macos(
    spec: &AutostartSpec,
    paths: &AutostartPaths,
    runner: &dyn CommandRunner,
) -> anyhow::Result<AutostartOutcome> {
    Ok(engine(AutostartPlatform::Macos, paths.clone(), runner).disable(spec)?)
}

pub fn install_windows(
    spec: &AutostartSpec,
    paths: &AutostartPaths,
    runner: &dyn CommandRunner,
) -> anyhow::Result<AutostartOutcome> {
    Ok(engine(AutostartPlatform::Windows, paths.clone(), runner).enable(spec)?)
}

pub fn uninstall_windows(
    spec: &AutostartSpec,
    paths: &AutostartPaths,
    runner: &dyn CommandRunner,
) -> anyhow::Result<AutostartOutcome> {
    Ok(engine(AutostartPlatform::Windows, paths.clone(), runner).disable(spec)?)
}

/// The `reg add` invocation the Windows backend runs, for callers that want to
/// show it rather than run it.
pub fn windows_install_command(
    spec: &AutostartSpec,
    paths: &AutostartPaths,
) -> anyhow::Result<CommandSpec> {
    let value = render_windows_run_value(spec)?;
    Ok(engine(
        AutostartPlatform::Windows,
        paths.clone(),
        &ah_core::resident::autostart::SYSTEM_COMMAND_RUNNER,
    )
    .windows_install_command(&value))
}

/// The `reg delete` invocation the Windows backend runs.
pub fn windows_uninstall_command(paths: &AutostartPaths) -> CommandSpec {
    engine(
        AutostartPlatform::Windows,
        paths.clone(),
        &ah_core::resident::autostart::SYSTEM_COMMAND_RUNNER,
    )
    .windows_uninstall_command()
}

#[cfg(test)]
mod home_resolution_tests {
    use super::AutostartPaths;

    /// `AutostartPaths::from_env` must resolve the REAL user home, deliberately
    /// ignoring the ambient environment.
    ///
    /// `home_dir` here feeds two registration roots that a *different* process
    /// reads — `$XDG_CONFIG_HOME/systemd/user` (the user's systemd instance) and
    /// `~/Library/LaunchAgents` (launchd). Neither of them inherits our `$HOME`,
    /// so honoring an agent-sandbox home (Claude Code sets one;
    /// `ah agent start --home-isolation ah` sets another) would write the
    /// autostart entry where nothing ever looks and report success.
    ///
    /// `dirs::home_dir()` gave the right answer on Windows and the WRONG one on
    /// unix, where it reads `$HOME` first. This pins the contract in the
    /// direction that was actually broken.
    #[test]
    fn from_env_ignores_an_ambient_home_override() {
        let decoy = tempfile::TempDir::new().expect("create decoy home");

        std::env::remove_var(ah_core::AH_TEST_HOME_ENV);
        std::env::set_var("HOME", decoy.path());
        std::env::set_var("USERPROFILE", decoy.path());

        let paths = AutostartPaths::from_env().expect("a real user home must resolve");
        assert_ne!(
            paths.home_dir,
            decoy.path(),
            "autostart registration must not follow an ambient HOME override — \
             the desktop session and launchd read the real profile"
        );
        assert!(
            paths.home_dir.is_dir(),
            "the resolved real home {:?} should be an existing directory",
            paths.home_dir
        );
    }

    /// The explicit test hook still works, so a test that genuinely wants to
    /// redirect this can — via `_AH_TEST_HOME`, not by accident via `$HOME`.
    #[test]
    fn from_env_honors_the_explicit_test_home_override() {
        let isolated = tempfile::TempDir::new().expect("create isolated home");
        let decoy = tempfile::TempDir::new().expect("create decoy home");

        std::env::set_var("HOME", decoy.path());
        std::env::set_var("USERPROFILE", decoy.path());
        std::env::set_var(ah_core::AH_TEST_HOME_ENV, isolated.path());

        let paths = AutostartPaths::from_env().expect("the override must resolve");
        assert_eq!(paths.home_dir, isolated.path());

        std::env::remove_var(ah_core::AH_TEST_HOME_ENV);
    }

    /// Under the test hook, an inherited `XDG_CONFIG_HOME` is ignored too: it
    /// is the developer's, and honouring it put a test's unit into the
    /// developer's own `~/.config/systemd/user`. The unit directory follows the
    /// redirected home, and no system-wide unit directory is consulted.
    #[test]
    fn from_env_under_the_test_home_ignores_an_inherited_xdg_config_home() {
        let isolated = tempfile::TempDir::new().expect("create isolated home");
        let developer_config = tempfile::TempDir::new().expect("create decoy config home");

        std::env::set_var(ah_core::AH_TEST_HOME_ENV, isolated.path());
        std::env::set_var("XDG_CONFIG_HOME", developer_config.path());

        let paths = AutostartPaths::from_env().expect("the override must resolve");
        std::env::remove_var(ah_core::AH_TEST_HOME_ENV);
        std::env::remove_var("XDG_CONFIG_HOME");

        assert_eq!(paths.xdg_config_home, None);
        assert_eq!(
            paths.linux_user_unit_dir(),
            isolated.path().join(".config").join("systemd").join("user"),
            "the unit directory follows the test home, not the inherited XDG_CONFIG_HOME"
        );
        assert!(
            paths.linux_system_unit_dirs.is_empty(),
            "a test never reads the host's system-wide unit directories"
        );
    }
}
