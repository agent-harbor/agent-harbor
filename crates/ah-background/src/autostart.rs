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

use std::path::PathBuf;

use ah_core::resident::autostart::{AutostartEngine, AutostartPlatform, AutostartSpec};

pub use ah_core::resident::autostart::{
    AutostartAction, AutostartApp, AutostartError, AutostartOutcome, AutostartPaths,
    AutostartState, AutostartStatus, BACKGROUND_APP, CommandOutput, CommandRunner, CommandSpec,
    LEGACY_TIER1_APP, LingerState, StartScope, SystemCommandRunner, WINDOWS_RUN_KEY_PATH,
    render_linux_systemd_unit, render_macos_launchd_plist, render_windows_run_value,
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
pub fn background_spec(binary_path: impl Into<PathBuf>) -> AutostartSpec {
    AutostartSpec::new(BACKGROUND_APP, binary_path)
}

/// The argument that makes a packaged AppImage start the Background Process
/// instead of the GUI: its dispatcher (electron-app/build-resources/
/// linux-dispatcher.sh) `exec`s the bundled launcher on it.
pub const APPIMAGE_BACKGROUND_PROCESS_ARG: &str = "--background-process";

/// The registration of a packaged AppImage: the image itself, with
/// [`APPIMAGE_BACKGROUND_PROCESS_ARG`], skipped at login while the image does
/// not exist (specs/Agent-Harbor-GUI.md § "Background Process Login Start
/// From an AppImage", rules 1 and 4).
///
/// `APPIMAGELAUNCHER_DISABLE=1` keeps AppImageLauncher from asking whether to
/// integrate the image at every login (fact A13); the dispatcher removes it
/// again for the app the Background Process opens. `extract_and_run` is for a
/// GUI that was itself started with `APPIMAGE_EXTRACT_AND_RUN` (a host without
/// FUSE): the login start then extracts the image the same way.
pub fn appimage_background_spec(image: impl Into<PathBuf>, extract_and_run: bool) -> AutostartSpec {
    let image = image.into();
    let mut environment = vec![("APPIMAGELAUNCHER_DISABLE", "1")];
    if extract_and_run {
        environment.push(("APPIMAGE_EXTRACT_AND_RUN", "1"));
    }
    AutostartSpec::new(BACKGROUND_APP, image.clone())
        .with_args([APPIMAGE_BACKGROUND_PROCESS_ARG])
        .with_environment(environment)
        .with_condition_path_exists(image)
}

/// The Tier-1 launcher's registration, pointing at the running executable.
pub fn background_spec_for_current_exe() -> anyhow::Result<AutostartSpec> {
    AutostartSpec::current_exe(BACKGROUND_APP)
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
