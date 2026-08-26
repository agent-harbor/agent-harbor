// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Login autostart support for the Tier-1 launcher.
//!
//! The renderers are pure so tests can validate platform artifacts without
//! touching the real user session. Installers accept injected paths/runners for
//! the same reason; production wrappers resolve the host paths at the boundary.

use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context, anyhow};

pub const APP_ID: &str = "com.agent-harbor.tier1";
pub const APP_NAME: &str = "Agent Harbor Tier1";
pub const SYSTEMD_UNIT_NAME: &str = "agent-harbor-tier1.service";
pub const WINDOWS_RUN_KEY_PATH: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
pub const WINDOWS_RUN_VALUE_NAME: &str = "Agent Harbor Tier1";

/// Platform-specific login autostart backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutostartPlatform {
    Linux,
    Macos,
    Windows,
}

impl AutostartPlatform {
    pub fn current() -> anyhow::Result<Self> {
        #[cfg(target_os = "linux")]
        {
            Ok(Self::Linux)
        }

        #[cfg(target_os = "macos")]
        {
            Ok(Self::Macos)
        }

        #[cfg(target_os = "windows")]
        {
            Ok(Self::Windows)
        }

        #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
        {
            Err(anyhow!(
                "Tier-1 autostart is not supported on {}",
                env::consts::OS
            ))
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Linux => "linux-systemd-user",
            Self::Macos => "macos-launchd",
            Self::Windows => "windows-run-key",
        }
    }
}

/// Static configuration used to render platform autostart artifacts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutostartSpec {
    pub binary_path: PathBuf,
}

impl AutostartSpec {
    pub fn new(binary_path: impl Into<PathBuf>) -> Self {
        Self {
            binary_path: binary_path.into(),
        }
    }

    pub fn current_exe() -> anyhow::Result<Self> {
        Ok(Self::new(env::current_exe().context(
            "failed to resolve current ah-tier1 executable",
        )?))
    }

    fn binary_path_utf8(&self) -> anyhow::Result<&str> {
        self.binary_path.to_str().ok_or_else(|| {
            anyhow!(
                "ah-tier1 executable path is not valid UTF-8: {}",
                self.binary_path.display()
            )
        })
    }
}

/// Host path roots for file-backed autostart backends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutostartPaths {
    pub home_dir: PathBuf,
    pub xdg_config_home: Option<PathBuf>,
}

impl AutostartPaths {
    pub fn from_env() -> anyhow::Result<Self> {
        // The REAL user home. `home_dir` here feeds two autostart-registration
        // roots — `~/.config/autostart/*.desktop` on Linux and
        // `~/Library/LaunchAgents` on macOS — both read by the desktop session /
        // launchd of the account that owns this machine, not by us. An
        // agent-sandbox `$HOME` (Claude Code sets one) would place the entry
        // where nothing ever looks, so this deliberately resolves past the
        // environment via the passwd database. Tests inject paths through
        // [`AutostartPaths::for_test`] rather than through `$HOME`.
        let home_dir = ah_core::resolve_real_user_home()
            .ok_or_else(|| anyhow!("could not resolve the real user home directory"))?;
        let xdg_config_home = env::var_os("XDG_CONFIG_HOME")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from);
        Ok(Self {
            home_dir,
            xdg_config_home,
        })
    }

    #[doc(hidden)]
    pub fn for_test(home_dir: PathBuf, xdg_config_home: Option<PathBuf>) -> Self {
        Self {
            home_dir,
            xdg_config_home,
        }
    }

    pub fn linux_user_unit_dir(&self) -> PathBuf {
        self.xdg_config_home
            .clone()
            .unwrap_or_else(|| self.home_dir.join(".config"))
            .join("systemd")
            .join("user")
    }

    pub fn linux_unit_path(&self) -> PathBuf {
        self.linux_user_unit_dir().join(SYSTEMD_UNIT_NAME)
    }

    pub fn linux_wants_symlink_path(&self) -> PathBuf {
        self.linux_user_unit_dir().join("default.target.wants").join(SYSTEMD_UNIT_NAME)
    }

    pub fn macos_launch_agents_dir(&self) -> PathBuf {
        self.home_dir.join("Library").join("LaunchAgents")
    }

    pub fn macos_plist_path(&self) -> PathBuf {
        self.macos_launch_agents_dir().join(format!("{APP_ID}.plist"))
    }
}

/// Result emitted after install/uninstall.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutostartReport {
    pub platform: AutostartPlatform,
    pub action: AutostartAction,
    pub target: AutostartTarget,
}

impl AutostartReport {
    pub fn summary(&self) -> String {
        match &self.target {
            AutostartTarget::File(path) => format!(
                "{} {} {}",
                self.action.as_str(),
                self.platform.as_str(),
                path.display()
            ),
            AutostartTarget::WindowsRunKey {
                key_path,
                value_name,
            } => format!(
                "{} {} {}\\{}",
                self.action.as_str(),
                self.platform.as_str(),
                key_path,
                value_name
            ),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutostartAction {
    Installed,
    Uninstalled,
}

impl AutostartAction {
    fn as_str(self) -> &'static str {
        match self {
            Self::Installed => "installed",
            Self::Uninstalled => "uninstalled",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AutostartTarget {
    File(PathBuf),
    WindowsRunKey {
        key_path: String,
        value_name: String,
    },
}

/// Render a systemd user service following `systemd.service(5)`.
///
/// Reference: https://www.freedesktop.org/software/systemd/man/latest/systemd.service.html
pub fn render_linux_systemd_unit(spec: &AutostartSpec) -> anyhow::Result<String> {
    let exec = systemd_quote_exec_arg(spec.binary_path_utf8()?)?;
    Ok(format!(
        "[Unit]\n\
         Description=Agent Harbor Tier-1 launcher\n\
         Documentation=https://github.com/SchellingPoint/agent-harbor\n\
         After=graphical-session.target\n\
         \n\
         [Service]\n\
         Type=simple\n\
         ExecStart={exec}\n\
         Restart=on-failure\n\
         RestartSec=5s\n\
         \n\
         [Install]\n\
         WantedBy=default.target\n"
    ))
}

/// Render a per-user launchd property list for `~/Library/LaunchAgents`.
///
/// Reference: https://www.manpagez.com/man/5/launchd.plist/
pub fn render_macos_launchd_plist(spec: &AutostartSpec) -> anyhow::Result<String> {
    let binary_path = xml_escape(spec.binary_path_utf8()?);
    Ok(format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\">\n\
         <dict>\n\
         \t<key>Label</key>\n\
         \t<string>{APP_ID}</string>\n\
         \t<key>ProgramArguments</key>\n\
         \t<array>\n\
         \t\t<string>{binary_path}</string>\n\
         \t</array>\n\
         \t<key>RunAtLoad</key>\n\
         \t<true/>\n\
         \t<key>KeepAlive</key>\n\
         \t<false/>\n\
         </dict>\n\
         </plist>\n"
    ))
}

/// Windows Run-key command-line value for `HKCU\...\Run`.
///
/// Reference: https://learn.microsoft.com/windows/win32/setupapi/run-and-runonce-registry-keys
pub fn render_windows_run_value(spec: &AutostartSpec) -> anyhow::Result<String> {
    Ok(quote_windows_command_arg(spec.binary_path_utf8()?))
}

pub fn install_for_current_platform(spec: &AutostartSpec) -> anyhow::Result<AutostartReport> {
    let paths = AutostartPaths::from_env()?;
    match AutostartPlatform::current()? {
        AutostartPlatform::Linux => install_linux(spec, &paths),
        AutostartPlatform::Macos => install_macos(spec, &paths),
        AutostartPlatform::Windows => install_windows(spec, &SystemCommandRunner),
    }
}

pub fn uninstall_for_current_platform() -> anyhow::Result<AutostartReport> {
    let paths = AutostartPaths::from_env()?;
    match AutostartPlatform::current()? {
        AutostartPlatform::Linux => uninstall_linux(&paths),
        AutostartPlatform::Macos => uninstall_macos(&paths),
        AutostartPlatform::Windows => uninstall_windows(&SystemCommandRunner),
    }
}

pub fn install_linux(
    spec: &AutostartSpec,
    paths: &AutostartPaths,
) -> anyhow::Result<AutostartReport> {
    ensure_absolute_binary_path(spec)?;
    let unit = render_linux_systemd_unit(spec)?;
    let unit_path = paths.linux_unit_path();
    let wants_path = paths.linux_wants_symlink_path();
    let wants_dir = wants_path
        .parent()
        .ok_or_else(|| anyhow!("systemd wants symlink path has no parent"))?;

    fs::create_dir_all(
        unit_path.parent().ok_or_else(|| anyhow!("systemd unit path has no parent"))?,
    )
    .with_context(|| {
        format!(
            "failed to create systemd user unit directory {}",
            paths.linux_user_unit_dir().display()
        )
    })?;
    fs::write(&unit_path, unit)
        .with_context(|| format!("failed to write systemd user unit {}", unit_path.display()))?;
    fs::create_dir_all(wants_dir).with_context(|| {
        format!(
            "failed to create systemd user wants directory {}",
            wants_dir.display()
        )
    })?;
    recreate_symlink(&unit_path, &wants_path).with_context(|| {
        format!(
            "failed to enable systemd user unit via symlink {} -> {}",
            wants_path.display(),
            unit_path.display()
        )
    })?;

    Ok(AutostartReport {
        platform: AutostartPlatform::Linux,
        action: AutostartAction::Installed,
        target: AutostartTarget::File(unit_path),
    })
}

pub fn uninstall_linux(paths: &AutostartPaths) -> anyhow::Result<AutostartReport> {
    let unit_path = paths.linux_unit_path();
    let wants_path = paths.linux_wants_symlink_path();
    remove_file_if_exists(&wants_path)
        .with_context(|| format!("failed to remove {}", wants_path.display()))?;
    remove_file_if_exists(&unit_path)
        .with_context(|| format!("failed to remove {}", unit_path.display()))?;
    Ok(AutostartReport {
        platform: AutostartPlatform::Linux,
        action: AutostartAction::Uninstalled,
        target: AutostartTarget::File(unit_path),
    })
}

pub fn install_macos(
    spec: &AutostartSpec,
    paths: &AutostartPaths,
) -> anyhow::Result<AutostartReport> {
    ensure_absolute_binary_path(spec)?;
    let plist = render_macos_launchd_plist(spec)?;
    let plist_path = paths.macos_plist_path();
    fs::create_dir_all(paths.macos_launch_agents_dir()).with_context(|| {
        format!(
            "failed to create LaunchAgents directory {}",
            paths.macos_launch_agents_dir().display()
        )
    })?;
    fs::write(&plist_path, plist)
        .with_context(|| format!("failed to write launchd plist {}", plist_path.display()))?;
    Ok(AutostartReport {
        platform: AutostartPlatform::Macos,
        action: AutostartAction::Installed,
        target: AutostartTarget::File(plist_path),
    })
}

pub fn uninstall_macos(paths: &AutostartPaths) -> anyhow::Result<AutostartReport> {
    let plist_path = paths.macos_plist_path();
    remove_file_if_exists(&plist_path)
        .with_context(|| format!("failed to remove {}", plist_path.display()))?;
    Ok(AutostartReport {
        platform: AutostartPlatform::Macos,
        action: AutostartAction::Uninstalled,
        target: AutostartTarget::File(plist_path),
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandSpec {
    pub program: String,
    pub args: Vec<String>,
}

pub trait CommandRunner {
    fn run(&self, command: &CommandSpec) -> anyhow::Result<()>;
}

#[derive(Debug, Default)]
pub struct SystemCommandRunner;

impl CommandRunner for SystemCommandRunner {
    fn run(&self, command: &CommandSpec) -> anyhow::Result<()> {
        let status = Command::new(&command.program)
            .args(&command.args)
            .status()
            .with_context(|| format!("failed to execute {}", command.program))?;
        if status.success() {
            Ok(())
        } else {
            Err(anyhow!("{} exited with status {status}", command.program))
        }
    }
}

pub fn windows_install_command(spec: &AutostartSpec) -> anyhow::Result<CommandSpec> {
    Ok(CommandSpec {
        program: "reg".to_owned(),
        args: vec![
            "add".to_owned(),
            WINDOWS_RUN_KEY_PATH.to_owned(),
            "/v".to_owned(),
            WINDOWS_RUN_VALUE_NAME.to_owned(),
            "/t".to_owned(),
            "REG_SZ".to_owned(),
            "/d".to_owned(),
            render_windows_run_value(spec)?,
            "/f".to_owned(),
        ],
    })
}

pub fn windows_uninstall_command() -> CommandSpec {
    CommandSpec {
        program: "reg".to_owned(),
        args: vec![
            "delete".to_owned(),
            WINDOWS_RUN_KEY_PATH.to_owned(),
            "/v".to_owned(),
            WINDOWS_RUN_VALUE_NAME.to_owned(),
            "/f".to_owned(),
        ],
    }
}

pub fn install_windows(
    spec: &AutostartSpec,
    runner: &dyn CommandRunner,
) -> anyhow::Result<AutostartReport> {
    ensure_absolute_binary_path(spec)?;
    runner.run(&windows_install_command(spec)?)?;
    Ok(windows_report(AutostartAction::Installed))
}

pub fn uninstall_windows(runner: &dyn CommandRunner) -> anyhow::Result<AutostartReport> {
    runner.run(&windows_uninstall_command())?;
    Ok(windows_report(AutostartAction::Uninstalled))
}

fn windows_report(action: AutostartAction) -> AutostartReport {
    AutostartReport {
        platform: AutostartPlatform::Windows,
        action,
        target: AutostartTarget::WindowsRunKey {
            key_path: WINDOWS_RUN_KEY_PATH.to_owned(),
            value_name: WINDOWS_RUN_VALUE_NAME.to_owned(),
        },
    }
}

fn ensure_absolute_binary_path(spec: &AutostartSpec) -> anyhow::Result<()> {
    if spec.binary_path.is_absolute() {
        Ok(())
    } else {
        Err(anyhow!(
            "ah-tier1 autostart requires an absolute executable path, got {}",
            spec.binary_path.display()
        ))
    }
}

fn remove_file_if_exists(path: &Path) -> anyhow::Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err.into()),
    }
}

#[cfg(unix)]
fn recreate_symlink(target: &Path, link: &Path) -> anyhow::Result<()> {
    remove_file_if_exists(link)?;
    std::os::unix::fs::symlink(target, link)?;
    Ok(())
}

#[cfg(not(unix))]
fn recreate_symlink(_target: &Path, _link: &Path) -> anyhow::Result<()> {
    Err(anyhow!(
        "systemd user autostart symlink creation requires a Unix platform"
    ))
}

fn systemd_quote_exec_arg(arg: &str) -> anyhow::Result<String> {
    if arg.is_empty() || arg.contains('\0') || arg.contains('\n') {
        return Err(anyhow!("invalid executable path for systemd ExecStart"));
    }

    let mut quoted = String::with_capacity(arg.len() + 2);
    quoted.push('"');
    for ch in arg.chars() {
        match ch {
            '"' => quoted.push_str("\\\""),
            '\\' => quoted.push_str("\\\\"),
            '%' => quoted.push_str("%%"),
            '$' => quoted.push_str("$$"),
            _ => quoted.push(ch),
        }
    }
    quoted.push('"');
    Ok(quoted)
}

fn quote_windows_command_arg(arg: &str) -> String {
    let mut quoted = String::with_capacity(arg.len() + 2);
    quoted.push('"');
    for ch in arg.chars() {
        match ch {
            '"' => quoted.push_str("\\\""),
            _ => quoted.push(ch),
        }
    }
    quoted.push('"');
    quoted
}

fn xml_escape(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&apos;"),
            _ => escaped.push(ch),
        }
    }
    escaped
}

#[cfg(test)]
mod home_resolution_tests {
    use super::AutostartPaths;

    /// `AutostartPaths::from_env` must resolve the REAL user home, deliberately
    /// ignoring the ambient environment.
    ///
    /// `home_dir` here feeds two registration roots that a *different* process
    /// reads — `~/.config/autostart/*.desktop` (the desktop session) and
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
}
