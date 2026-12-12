// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The per-user login registration that backs the "Start Agent Harbor
//! automatically when this computer starts" mode.
//!
//! This is the generalization of the backend `crates/ah-background/src/autostart.rs`
//! grew for the Tier-1 launcher. There is exactly **one** template per platform;
//! the app that gets registered (Tier-1 launcher, per-user daemon, …) is a
//! parameter — see [`AutostartApp`]. Fleet Connect M4 needs a *daemon*
//! registration alongside the launcher one, and a second copy-pasted set of
//! renderers would be a second place for the "no elevation, ever" rule to drift.
//!
//! Four properties are normative
//! (`specs/Public/Auto-Daemonization.md` §_Resident modes_):
//!
//! * **No privilege escalation, ever.** Every mechanism below writes into the
//!   user's own login items. A platform with no non-elevating mechanism reports
//!   [`AutostartState::Unsupported`] and [`AutostartEngine::enable`] returns
//!   [`AutostartError::UnsupportedPlatform`] — it never falls back to `sudo`,
//!   `osascript … with administrator privileges`, or an SCM service.
//! * **Idempotent and self-healing.** `enable` rewrites a registration whose
//!   program path went stale (an upgrade, a new Nix generation) **in place**,
//!   leaving one registration rather than two.
//! * **Honest status.** [`AutostartEngine::status`] reports what the platform
//!   supervisor holds, not what Agent Harbor last wrote. A registration removed
//!   behind our back reads `disabled`; a build that ships no resident unit reads
//!   `unmanaged`.
//! * **Off is supported.** Nothing here treats "disabled" as an error.
//!
//! On Linux, user lingering is *detected and explained*, never applied:
//! `loginctl enable-linger` is a system-level policy change and not this
//! command's to make. See [`LingerState`] and [`AutostartStatus::start_scope`].
//!
//! References:
//! * systemd.service(5) — <https://www.freedesktop.org/software/systemd/man/latest/systemd.service.html>
//! * systemd.unit(5) `[Install]`/`WantedBy` — <https://www.freedesktop.org/software/systemd/man/latest/systemd.unit.html>
//! * loginctl(1) `enable-linger` — <https://www.freedesktop.org/software/systemd/man/latest/loginctl.html>
//! * launchd.plist(5) — <https://www.manpagez.com/man/5/launchd.plist/>
//! * launchctl(1) `print-disabled` — <https://ss64.com/mac/launchctl.html>
//! * Run and RunOnce registry keys — <https://learn.microsoft.com/windows/win32/setupapi/run-and-runonce-registry-keys>

use ah_process_output::ReliableOutput;
use std::{
    env, fs,
    path::{Component, Path, PathBuf},
    process::Command,
};

use anyhow::{Context, anyhow};
use serde::{Deserialize, Serialize};

/// The `HKCU` Run key. Per-user by construction: writing here needs no
/// elevation, unlike registering a Windows service with the SCM.
pub const WINDOWS_RUN_KEY_PATH: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";

/// Identity of the program a login registration starts.
///
/// Everything that differs between the Tier-1 launcher's registration and the
/// per-user daemon's registration lives here, so the renderers below stay
/// single-copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AutostartApp {
    /// Reverse-DNS identifier. Doubles as the launchd `Label` and the plist
    /// file stem.
    pub app_id: &'static str,
    /// Human-facing name. Doubles as the Windows Run **value name**, which is
    /// what the user sees in Task Manager's Startup tab.
    pub display_name: &'static str,
    /// systemd `Description=`.
    pub description: &'static str,
    /// systemd user unit file name, including the `.service` suffix.
    pub systemd_unit_name: &'static str,
}

/// The background process's identity (`ah-background`: the Tier-1 tray,
/// launcher hotkeys and voice entry).
pub const BACKGROUND_APP: AutostartApp = AutostartApp {
    app_id: "com.agent-harbor.background",
    display_name: "Agent Harbor Background Process",
    description: "Agent Harbor background process",
    systemd_unit_name: "agent-harbor-background.service",
};

/// The identity the background process registered under while it was named
/// `ah-tier1`. Installing or removing the current registration also removes
/// this one, so an upgraded login never starts two copies.
pub const LEGACY_TIER1_APP: AutostartApp = AutostartApp {
    app_id: "com.agent-harbor.tier1",
    display_name: "Agent Harbor Tier1",
    description: "Agent Harbor Tier-1 launcher",
    systemd_unit_name: "agent-harbor-tier1.service",
};

/// The per-user daemon's identity — what `ah server autostart` registers.
///
/// Deliberately distinct from [`BACKGROUND_APP`]: the two are independent
/// registrations for two independent programs, and collapsing them onto one
/// label would make disabling either one disable both.
pub const DAEMON_APP: AutostartApp = AutostartApp {
    app_id: "com.agent-harbor.daemon",
    display_name: "Agent Harbor",
    description: "Agent Harbor per-user daemon",
    systemd_unit_name: "agent-harbor-daemon.service",
};

/// The environment variable an installer sets in the startup-service
/// registration it owns, naming itself (`home-manager`, `nixos`,
/// `nix-darwin`, …).
///
/// Packaging.md §_Installed Services vs. Activated Modes_: installing Agent
/// Harbor always registers the per-user startup service, under the same
/// identity as [`DAEMON_APP`], so the CLI and the installers manage one job.
/// A registration that names an installer is that installer's to update:
/// [`AutostartEngine::enable`] and [`AutostartEngine::disable`] leave it
/// alone and report [`AutostartAction::ManagedElsewhere`], and
/// [`AutostartStatus::managed_by`] names the owner. An environment variable
/// rather than a custom key, because it is the one free-form field every
/// backend's artifact already carries and parses (`Environment=` /
/// `EnvironmentVariables`); launchd has no documented place for metadata.
pub const STARTUP_SERVICE_MANAGER_ENV: &str = "AH_STARTUP_SERVICE_MANAGER";

/// The `systemd --user` units' start limit: at most
/// [`STARTUP_SERVICE_START_LIMIT_BURST`] starts in this many seconds, after
/// which systemd stops restarting the unit and marks it failed
/// (`Result=start-limit-hit`, which `status` reports). The Nix modules use the
/// same values.
pub const STARTUP_SERVICE_START_LIMIT_INTERVAL_SECS: u32 = 300;

/// See [`STARTUP_SERVICE_START_LIMIT_INTERVAL_SECS`].
pub const STARTUP_SERVICE_START_LIMIT_BURST: u32 = 5;

/// `ThrottleInterval` of a LaunchAgent that is kept alive after failures
/// ([`AutostartSpec::keep_alive_after_failure`]); launchd's default is 10.
pub const LAUNCHD_THROTTLE_INTERVAL_SECS: u32 = 300;

/// Platform-specific login autostart backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AutostartPlatform {
    Linux,
    Macos,
    Windows,
    /// No non-elevating per-user mechanism exists here.
    ///
    /// This is a first-class value rather than an error so that `status` can
    /// *report* `unsupported` instead of failing, which is what
    /// Auto-Daemonization.md §_Resident modes_ requires: onboarding omits the
    /// checkbox, and nothing degrades into a privilege prompt.
    Unsupported,
}

impl AutostartPlatform {
    /// The backend for the host this process is running on.
    ///
    /// Infallible on purpose. An unsupported OS is a *reportable state*, not an
    /// error: the caller has to be able to render "not available on this
    /// system" without a failure path that might tempt a fallback.
    pub fn current() -> Self {
        #[cfg(target_os = "linux")]
        {
            Self::Linux
        }

        #[cfg(target_os = "macos")]
        {
            Self::Macos
        }

        #[cfg(target_os = "windows")]
        {
            Self::Windows
        }

        #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
        {
            Self::Unsupported
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Linux => "linux-systemd-user",
            Self::Macos => "macos-launchd",
            Self::Windows => "windows-run-key",
            Self::Unsupported => "unsupported",
        }
    }

    pub fn is_supported(self) -> bool {
        !matches!(self, Self::Unsupported)
    }
}

/// What gets registered: the program, its argv, and the environment the
/// supervisor must hand it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutostartSpec {
    pub app: AutostartApp,
    /// Absolute path to the program. Relative paths are rejected: a login
    /// supervisor has no meaningful working directory.
    pub program: PathBuf,
    /// Arguments after the program, in order.
    pub args: Vec<String>,
    /// Environment the registration carries, in order.
    ///
    /// A login-started daemon must end up being *the same daemon* every `ah`
    /// command talks to. The variables that decide that (`AH_HOME`, the socket
    /// and PID-file overrides, the XDG roots) live in the user's shell, which a
    /// login supervisor does not read — so the registration has to carry them.
    /// [`daemon_identity_environment`] is the production capture rule.
    pub environment: Vec<(String, String)>,
    /// Exit statuses besides 0 that mean the program ended as intended, so a
    /// supervisor that restarts a failed program must not restart it.
    ///
    /// Only the `systemd --user` unit needs them (`SuccessExitStatus=`, read by
    /// its `Restart=on-failure`). launchd has no equivalent, which is why
    /// [`AutostartSpec::keep_alive_after_failure`] requires every deliberate
    /// end to be exit 0; the Run key starts the program once. The launchd
    /// last-run probe also reads these, so a deliberate status is not
    /// reported as a failure.
    pub success_exit_statuses: Vec<i32>,
    /// Whether [`AutostartEngine::enable`] also starts the registration in the
    /// session that is already running (`systemctl --user start`, `launchctl
    /// bootstrap`), besides registering it for the next login. Default true.
    ///
    /// The daemon's startup service sets it false when a daemon is already
    /// serving: starting the service beside it would only find the instance
    /// lock held and exit, which reads as a spurious start in the supervisor's
    /// log (issue 2026-11-04, "enable starts the unit beside a running
    /// daemon"). Not part of the artifact, so it never makes one stale.
    pub start_now: bool,
    /// Whether the launchd job is restarted after an unsuccessful exit
    /// (`KeepAlive = { SuccessfulExit = false; }`, launchd.plist(5)) rather
    /// than not kept alive at all. Default false.
    ///
    /// Only sound for a program whose every deliberate end is exit 0, because
    /// launchd cannot exempt a status the way systemd's `SuccessExitStatus=`
    /// does. The daemon's startup service qualifies: under `--at-startup` both
    /// "run at startup is off" and "a daemon is already serving" exit 0, so
    /// only a crash is restarted — the parity of the unit's
    /// `Restart=on-failure`.
    pub keep_alive_after_failure: bool,
    /// A path that must be an executable regular file for the supervisor to
    /// start the registration at all (`ConditionFileIsExecutable=`,
    /// systemd.unit(5)). Linux only.
    ///
    /// A packaged AppImage registers the image itself, whose file the user may
    /// move, delete or replace; with this condition systemd skips the unit at
    /// login with one journal line instead of failing it five times with
    /// `203/EXEC`, also when the file at that path has lost its execute bit
    /// (specs/Agent-Harbor-GUI.md § "Background Process Login Start From an
    /// AppImage", rules 1 and 4). launchd and the Windows Run key have no
    /// equivalent, so their renderers refuse a spec that sets it rather than
    /// drop it. Absolute; part of the artifact, so a different one is stale.
    /// <https://www.freedesktop.org/software/systemd/man/latest/systemd.unit.html#ConditionFileIsExecutable=>
    pub condition_file_is_executable: Option<PathBuf>,
    /// Whether the `systemd --user` unit belongs to the graphical session.
    /// Linux only; the launchd and Run-key renderers ignore it.
    ///
    /// Such a unit carries `PartOf=graphical-session.target`, so it stops with
    /// the session, and is installed into `graphical-session.target` when the
    /// user's session has one, so it starts once the session's display is
    /// exported. A session without that target (Ubuntu 24.04's own sway, Xfce,
    /// MATE, ...) keeps `default.target`
    /// (specs/Agent-Harbor-GUI.md § "Background Process Login Start From an
    /// AppImage", rule 4; systemd.special(7), `graphical-session.target`:
    /// <https://www.freedesktop.org/software/systemd/man/latest/systemd.special.html#graphical-session.target>).
    /// The engine decides which target with [`LinuxStartTarget`]. Part of the
    /// artifact, so a unit in the other target is stale.
    pub graphical_session: bool,
}

/// The target a `systemd --user` registration is installed into (`WantedBy=`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinuxStartTarget {
    /// `default.target`: reached as soon as the user manager starts.
    Default,
    /// `graphical-session.target`: started by a desktop's session target with
    /// `BindsTo=` once its display is up (systemd.special(7)).
    GraphicalSession,
}

impl LinuxStartTarget {
    /// The target's unit name.
    pub fn unit_name(self) -> &'static str {
        match self {
            Self::Default => "default.target",
            Self::GraphicalSession => "graphical-session.target",
        }
    }

    fn other(self) -> Self {
        match self {
            Self::Default => Self::GraphicalSession,
            Self::GraphicalSession => Self::Default,
        }
    }
}

impl AutostartSpec {
    pub fn new(app: AutostartApp, program: impl Into<PathBuf>) -> Self {
        Self {
            app,
            program: program.into(),
            args: Vec::new(),
            environment: Vec::new(),
            success_exit_statuses: Vec::new(),
            start_now: true,
            keep_alive_after_failure: false,
            condition_file_is_executable: None,
            graphical_session: false,
        }
    }

    /// See [`AutostartSpec::graphical_session`].
    #[must_use]
    pub fn with_graphical_session(mut self) -> Self {
        self.graphical_session = true;
        self
    }

    /// The target this spec asks for when the session has a graphical one.
    pub fn preferred_linux_start_target(&self) -> LinuxStartTarget {
        if self.graphical_session {
            LinuxStartTarget::GraphicalSession
        } else {
            LinuxStartTarget::Default
        }
    }

    /// See [`AutostartSpec::condition_file_is_executable`].
    #[must_use]
    pub fn with_condition_file_is_executable(mut self, path: impl Into<PathBuf>) -> Self {
        self.condition_file_is_executable = Some(path.into());
        self
    }

    /// Refuse a spec whose condition a non-systemd renderer cannot express.
    fn ensure_no_condition(&self, mechanism: &str) -> anyhow::Result<()> {
        match &self.condition_file_is_executable {
            Some(path) => Err(anyhow!(
                "{mechanism} cannot express ConditionFileIsExecutable={}",
                path.display()
            )),
            None => Ok(()),
        }
    }

    /// See [`AutostartSpec::keep_alive_after_failure`].
    #[must_use]
    pub fn with_keep_alive_after_failure(mut self, keep_alive: bool) -> Self {
        self.keep_alive_after_failure = keep_alive;
        self
    }

    /// See [`AutostartSpec::start_now`].
    #[must_use]
    pub fn with_start_now(mut self, start_now: bool) -> Self {
        self.start_now = start_now;
        self
    }

    /// The running executable, registered under `app`.
    pub fn current_exe(app: AutostartApp) -> anyhow::Result<Self> {
        Ok(Self::new(
            app,
            env::current_exe().context("failed to resolve the current executable")?,
        ))
    }

    #[must_use]
    pub fn with_args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.args = args.into_iter().map(Into::into).collect();
        self
    }

    #[must_use]
    pub fn with_environment<I, K, V>(mut self, environment: I) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<String>,
        V: Into<String>,
    {
        self.environment = environment.into_iter().map(|(k, v)| (k.into(), v.into())).collect();
        self
    }

    /// The exit statuses, besides 0, that a restarting supervisor must accept
    /// as a deliberate end ([`AutostartSpec::success_exit_statuses`]).
    #[must_use]
    pub fn with_success_exit_statuses<I>(mut self, statuses: I) -> Self
    where
        I: IntoIterator<Item = i32>,
    {
        self.success_exit_statuses = statuses.into_iter().collect();
        self
    }

    fn program_utf8(&self) -> anyhow::Result<&str> {
        self.program.to_str().ok_or_else(|| {
            anyhow!(
                "autostart program path is not valid UTF-8: {}",
                self.program.display()
            )
        })
    }

    /// Program plus arguments, as the supervisor will execute them.
    pub fn argv(&self) -> anyhow::Result<Vec<String>> {
        let mut argv = Vec::with_capacity(self.args.len() + 1);
        argv.push(self.program_utf8()?.to_owned());
        argv.extend(self.args.iter().cloned());
        Ok(argv)
    }
}

/// Environment variables that decide **which** per-user daemon a process talks
/// to, in the order they are captured.
///
/// A login registration that ignored these would start a daemon against a
/// different home, PID file and control socket than every CLI command uses —
/// two daemons, one of which nothing can reach. Capturing them is therefore
/// part of the registration being correct, not a convenience.
///
/// Deliberately an allowlist rather than "every `AH_*` variable in scope". A
/// developer shell, a Nix dev shell or a test runner exports a great many
/// `AH_*` variables that describe the *current session* (installed agent
/// versions, sandbox staging roots, proxy toggles). Freezing those into a login
/// item would write a registration that is large, stale the moment the
/// environment moves on, and — because a changed environment is exactly what
/// [`AutostartStatus::stale`] reports — permanently in need of rewriting.
pub const DAEMON_IDENTITY_ENV: &[&str] = &[
    "HOME",
    "AH_HOME",
    "XDG_CONFIG_HOME",
    "XDG_STATE_HOME",
    "XDG_DATA_HOME",
    "XDG_RUNTIME_DIR",
    // Which binary the daemon re-execs and spawns helpers as.
    "AH_BIN",
    // The daemon's own endpoints. A registration that let these default while
    // the user's shell overrides them would produce a second daemon.
    "AH_DAEMON_PID_FILE",
    "AH_DAEMON_CONTROL_SOCK",
    "AH_DAEMON_DB_PATH",
    "AH_SOCKET_DIR",
    "AH_REST_HOST",
    "AH_REST_PORT",
];

/// The identity variables that decide **whose** daemon a registration starts.
///
/// [`DAEMON_IDENTITY_ENV`] minus [`AUTOSTART_HEALABLE_ENV`]: every variable that
/// names a *location* — the home, the XDG roots, the PID file, the control
/// socket, the database, the REST endpoint. Two registrations that agree on all
/// of these start the same daemon; two that disagree on any of them start two
/// different daemons against two different profiles.
///
/// This exists for the daemon-start self-heal, which must be able to ask "is the
/// registration I am looking at the one *I* was started from?" before it
/// rewrites it. The user's own `ah server autostart enable` needs no such
/// question — a user running that command in a scoped shell is asking for the
/// scoped registration on purpose — but a *daemon* resolves the login items of
/// the real OS user (see [`AutostartPaths::from_env`]) while capturing its own,
/// possibly `AH_HOME`-scoped, environment. Without this partition a daemon
/// running under an AH-managed profile would read the human's login item, decide
/// it was stale, and repoint it at the sandbox.
///
/// See [`AUTOSTART_HEALABLE_ENV`] for the other half, and
/// `daemon_identity_env_is_partitioned_into_profile_and_healable` in
/// `tests/resident_autostart.rs` for the invariant that keeps the two lists
/// exhaustive — a variable belonging to neither would be silently ignored by
/// the ownership check.
pub const DAEMON_PROFILE_ENV: &[&str] = &[
    "HOME",
    "AH_HOME",
    "XDG_CONFIG_HOME",
    "XDG_STATE_HOME",
    "XDG_DATA_HOME",
    "XDG_RUNTIME_DIR",
    "AH_DAEMON_PID_FILE",
    "AH_DAEMON_CONTROL_SOCK",
    "AH_DAEMON_DB_PATH",
    "AH_SOCKET_DIR",
    "AH_REST_HOST",
    "AH_REST_PORT",
];

/// The identity variables a self-heal is allowed to *change*.
///
/// `AH_BIN` names which build of Agent Harbor the registration starts, and it
/// moves for exactly the reason the self-heal exists: a new Nix generation
/// exports a new `/nix/store/…/bin/ah` and the old path is garbage-collected.
/// It says nothing about *which profile* the daemon serves, so a mismatch here
/// is a stale registration rather than somebody else's registration.
pub const AUTOSTART_HEALABLE_ENV: &[&str] = &["AH_BIN"];

/// The [`DAEMON_PROFILE_ENV`] subset of `environment`, in declaration order.
///
/// Normalizing the order is what makes this a usable comparison: a registration
/// written by an older release, or parsed out of an artifact a human edited, may
/// list the same variables in a different order without naming a different
/// daemon. Variables that are absent on one side are absent from its answer, so
/// "unset" compares equal to "unset" and unequal to any value.
pub fn daemon_profile_environment(environment: &[(String, String)]) -> Vec<(String, String)> {
    DAEMON_PROFILE_ENV
        .iter()
        .filter_map(|name| {
            environment
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| ((*name).to_owned(), value.clone()))
        })
        .collect()
}

/// Per-invocation variables that must never be frozen into a registration.
///
/// `AH_DAEMON_PAYLOAD_VERSION` is derived from the executable at spawn time and
/// a stale copy would make every future start look like a version mismatch;
/// `AH_DAEMON_READY_TOKEN` names a one-shot readiness channel that is gone by
/// the next login; `_AH_TEST_HOME` is a test hook that must not outlive the
/// test that set it.
pub const AUTOSTART_ENV_DENYLIST: &[&str] = &[
    "AH_DAEMON_PAYLOAD_VERSION",
    "AH_DAEMON_READY_TOKEN",
    "_AH_TEST_HOME",
];

/// Capture the environment a per-user daemon registration must carry.
///
/// [`DAEMON_IDENTITY_ENV`] in declaration order — so the rendered artifact is
/// deterministic and a re-`enable` is a byte-identical no-op — minus
/// [`AUTOSTART_ENV_DENYLIST`] and minus anything set to the empty string, which
/// every resolver in this workspace already treats as unset.
pub fn daemon_identity_environment() -> Vec<(String, String)> {
    daemon_identity_environment_from(env::vars().collect::<Vec<_>>())
}

/// [`daemon_identity_environment`] over an explicit environment, so the capture
/// rule is testable without mutating the process environment.
pub fn daemon_identity_environment_from(
    vars: impl IntoIterator<Item = (String, String)>,
) -> Vec<(String, String)> {
    let vars: Vec<(String, String)> = vars.into_iter().collect();
    DAEMON_IDENTITY_ENV
        .iter()
        .filter(|name| !AUTOSTART_ENV_DENYLIST.contains(*name))
        .filter_map(|name| {
            vars.iter()
                .find(|(key, _)| key == name)
                .filter(|(_, value)| !value.is_empty())
                .map(|(_, value)| ((*name).to_owned(), value.clone()))
        })
        .collect()
}

/// `spec` with `program` as its program and, when `spec` carries an `AH_BIN`,
/// that `AH_BIN` naming `program` too.
///
/// A bundle daemon identifies itself by `AH_BIN` when it is set
/// (`specs/Live-Upgrades.md` § Daemon identity (LU-M1)) and starts its
/// sessions with it. The `AH_BIN` a spec captures is the one of the process
/// that wrote it (a wrapper on that process's `PATH`, say), so kept beside the
/// bundle's program it would start a bundle daemon that names the wrapper as
/// its build, which clients do not recognise as the bundle's daemon and
/// replace (`specs/Computer-Use/Computer-Use.md` beside decision D6).
fn with_ah_bin_naming(spec: &AutostartSpec, program: PathBuf) -> AutostartSpec {
    let mut kept = spec.clone();
    let program_text = program.display().to_string();
    for (key, value) in &mut kept.environment {
        if key == "AH_BIN" {
            value.clone_from(&program_text);
        }
    }
    kept.program = program;
    kept
}

/// The system-wide `systemd --user` unit directories a registration may live
/// in, besides the user's own, in systemd's precedence order
/// (systemd.unit(5) "User Unit Search Path",
/// <https://www.freedesktop.org/software/systemd/man/latest/systemd.unit.html#User%20Unit%20Search%20Path>).
/// The NixOS module installs the startup service under `/etc/systemd/user`; a
/// distribution package would use `/usr/lib/systemd/user`.
pub const LINUX_SYSTEM_USER_UNIT_DIRS: &[&str] = &[
    "/etc/systemd/user",
    "/usr/local/lib/systemd/user",
    "/usr/lib/systemd/user",
];

/// The name of Agent Harbor's signed macOS app bundle.
pub const MACOS_APP_BUNDLE_NAME: &str = "Agent Harbor.app";

/// The daemon binary inside an app bundle, relative to the bundle: the
/// program the LaunchAgent registration names when the app is installed.
pub const MACOS_APP_BUNDLE_DAEMON: &str = "Contents/Resources/cli/ah";

/// The directories an installed app bundle is looked for in on a real host
/// (the system's and the user's `Applications`, the latter under the home).
pub const MACOS_APP_BUNDLE_SYSTEM_DIR: &str = "/Applications";

/// Whether `path` is an app bundle's daemon binary
/// (`<anything>.app/Contents/Resources/cli/ah`).
///
/// On macOS the desktop grants follow the code identity of the signed app
/// bundle, so the operator's decision of 2026-11-21 ("never displace the
/// bundle", `specs/Computer-Use/Computer-Use.md` beside decision D6) keeps a
/// registration and a daemon on this binary whenever the app is installed.
pub fn is_app_bundle_daemon_binary(path: &Path) -> bool {
    let names: Vec<&std::ffi::OsStr> = path.iter().collect();
    let n = names.len();
    n >= 5
        && names[n - 1] == "ah"
        && names[n - 2] == "cli"
        && names[n - 3] == "Resources"
        && names[n - 4] == "Contents"
        && Path::new(names[n - 5]).extension().is_some_and(|ext| ext == "app")
}

/// The daemon binary of an Agent Harbor app bundle installed in one of
/// `dirs` ([`MACOS_APP_BUNDLE_NAME`] there, the first found), when one is.
pub fn installed_macos_app_bundle_daemon_in(dirs: &[PathBuf]) -> Option<PathBuf> {
    dirs.iter()
        .map(|dir| dir.join(MACOS_APP_BUNDLE_NAME).join(MACOS_APP_BUNDLE_DAEMON))
        .find(|daemon| fs::metadata(daemon).is_ok_and(|meta| meta.is_file()))
}

/// Host path roots for the file-backed backends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutostartPaths {
    pub home_dir: PathBuf,
    pub xdg_config_home: Option<PathBuf>,
    /// System-wide user-unit directories searched, after the user's own, for a
    /// registration an installer put there ([`LINUX_SYSTEM_USER_UNIT_DIRS`] on
    /// a real host; empty or a temp directory in tests). A unit found only
    /// here is never written or removed by the engine: it is the installer's.
    pub linux_system_unit_dirs: Vec<PathBuf>,
    /// The directories an installed app bundle ([`MACOS_APP_BUNDLE_NAME`]) is
    /// looked for in: [`MACOS_APP_BUNDLE_SYSTEM_DIR`] and `~/Applications` on
    /// a real host; empty or a temp directory in tests.
    pub macos_app_bundle_dirs: Vec<PathBuf>,
}

impl AutostartPaths {
    /// Resolve the roots the platform supervisor actually reads.
    ///
    /// `home_dir` is the REAL user home. `~/.config/systemd/user` and
    /// `~/Library/LaunchAgents` are read by the desktop session and by launchd —
    /// neither inherits our `$HOME`, so an agent-sandbox home (Claude Code sets
    /// one) would place the registration where nothing ever looks and report
    /// success. Tests inject paths through [`AutostartPaths::for_test`] rather
    /// than through `$HOME`.
    pub fn from_env() -> anyhow::Result<Self> {
        let home_dir = crate::user_home::resolve_real_user_home()
            .ok_or_else(|| anyhow!("could not resolve the real user home directory"))?;
        // A test that redirected the real home (`_AH_TEST_HOME`) is isolated
        // from every other root this resolves, not only the home:
        //
        // * an inherited `XDG_CONFIG_HOME` is the developer's (a shell, a dev
        //   environment or a test runner exports it), and honouring it would
        //   put the test's unit into the developer's own
        //   `~/.config/systemd/user`; the unit directory follows the
        //   redirected home instead;
        // * the host's system-wide unit directories would show the
        //   developer's own NixOS-installed unit.
        let test_home = test_home_redirected();
        let xdg_config_home = if test_home {
            None
        } else {
            env::var_os("XDG_CONFIG_HOME")
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
        };
        let linux_system_unit_dirs = if test_home {
            Vec::new()
        } else {
            LINUX_SYSTEM_USER_UNIT_DIRS.iter().map(PathBuf::from).collect()
        };
        // The same isolation for an installed app bundle: the developer's own
        // `/Applications` must not decide a test's registration.
        let macos_app_bundle_dirs = if test_home {
            Vec::new()
        } else {
            vec![
                PathBuf::from(MACOS_APP_BUNDLE_SYSTEM_DIR),
                home_dir.join("Applications"),
            ]
        };
        Ok(Self {
            home_dir,
            xdg_config_home,
            linux_system_unit_dirs,
            macos_app_bundle_dirs,
        })
    }

    /// Paths for a test: no system-wide unit directory unless the test adds
    /// one with [`AutostartPaths::with_linux_system_unit_dirs`], so a host's
    /// own `/etc/systemd/user` never leaks into an assertion.
    #[doc(hidden)]
    pub fn for_test(home_dir: PathBuf, xdg_config_home: Option<PathBuf>) -> Self {
        Self {
            home_dir,
            xdg_config_home,
            linux_system_unit_dirs: Vec::new(),
            macos_app_bundle_dirs: Vec::new(),
        }
    }

    #[must_use]
    pub fn with_linux_system_unit_dirs(mut self, dirs: Vec<PathBuf>) -> Self {
        self.linux_system_unit_dirs = dirs;
        self
    }

    /// Paths that look for an installed app bundle in `dirs`.
    #[must_use]
    pub fn with_macos_app_bundle_dirs(mut self, dirs: Vec<PathBuf>) -> Self {
        self.macos_app_bundle_dirs = dirs;
        self
    }

    /// The daemon binary of an installed app bundle, when one is installed in
    /// one of [`Self::macos_app_bundle_dirs`] (the first found).
    pub fn installed_macos_app_bundle_daemon(&self) -> Option<PathBuf> {
        installed_macos_app_bundle_daemon_in(&self.macos_app_bundle_dirs)
    }

    pub fn linux_user_unit_dir(&self) -> PathBuf {
        self.xdg_config_home
            .clone()
            .unwrap_or_else(|| self.home_dir.join(".config"))
            .join("systemd")
            .join("user")
    }

    pub fn linux_unit_path(&self, app: &AutostartApp) -> PathBuf {
        self.linux_user_unit_dir().join(app.systemd_unit_name)
    }

    /// The `default.target.wants` symlink.
    ///
    /// This is not decoration: it is exactly what `systemctl --user enable`
    /// creates, and its presence or absence is what systemd itself consults at
    /// login. Writing it directly means enablement works on a host where the
    /// user bus is not reachable from this process.
    pub fn linux_wants_symlink_path(&self, app: &AutostartApp) -> PathBuf {
        self.linux_wants_symlink_path_for(app, LinuxStartTarget::Default)
    }

    /// The `<target>.wants` symlink for `target` (what `systemctl --user
    /// enable` creates from the unit's `WantedBy=`).
    pub fn linux_wants_symlink_path_for(
        &self,
        app: &AutostartApp,
        target: LinuxStartTarget,
    ) -> PathBuf {
        self.linux_user_unit_dir()
            .join(format!("{}.wants", target.unit_name()))
            .join(app.systemd_unit_name)
    }

    pub fn macos_launch_agents_dir(&self) -> PathBuf {
        self.home_dir.join("Library").join("LaunchAgents")
    }

    pub fn macos_plist_path(&self, app: &AutostartApp) -> PathBuf {
        self.macos_launch_agents_dir().join(format!("{}.plist", app.app_id))
    }
}

// =============================================================================
// Command execution seam
// =============================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandSpec {
    pub program: String,
    pub args: Vec<String>,
}

impl CommandSpec {
    pub fn new(
        program: impl Into<String>,
        args: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        Self {
            program: program.into(),
            args: args.into_iter().map(Into::into).collect(),
        }
    }

    /// `program arg arg` — for logs and for the never-elevate assertions.
    pub fn rendered(&self) -> String {
        if self.args.is_empty() {
            self.program.clone()
        } else {
            format!("{} {}", self.program, self.args.join(" "))
        }
    }
}

/// What a probe command answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandOutput {
    /// `None` when the process was terminated by a signal.
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

impl CommandOutput {
    pub fn success(&self) -> bool {
        self.code == Some(0)
    }
}

/// The seam every external command goes through.
///
/// `capture` is the primitive so that *status probes* — which need the
/// supervisor's answer, not just its exit code — go through the same injectable
/// seam as the mutations. That is what lets
/// `test_resident_mode_toggles_never_elevate` see every command either
/// direction runs on every platform.
pub trait CommandRunner {
    fn capture(&self, command: &CommandSpec) -> anyhow::Result<CommandOutput>;

    /// Run for effect, turning a non-zero exit into an error.
    fn run(&self, command: &CommandSpec) -> anyhow::Result<()> {
        let output = self.capture(command)?;
        if output.success() {
            Ok(())
        } else {
            Err(anyhow!(
                "{} exited with status {:?}: {}",
                command.rendered(),
                output.code,
                output.stderr.trim()
            ))
        }
    }
}

/// Why running `command` would ask the user for administrator privileges.
///
/// `None` means it would not. This is the machine-checkable form of
/// Auto-Daemonization.md §_Resident modes_' first non-negotiable property, "no
/// privilege escalation, ever": [`AutostartEngine`] refuses to execute anything
/// this function names, in either direction, on every platform. A guard rather
/// than a convention, because the failure mode it prevents — a backend that
/// "just" shells out to `sudo` on some path nobody tested — is exactly the kind
/// that survives review.
///
/// The list covers the mechanisms that actually raise a credential prompt:
/// the unix elevation wrappers, AppleScript's `with administrator privileges`,
/// the Windows SCM and `runas`/`RunAs`, the system domains of `launchctl` and
/// `systemctl`, and the machine hive of the registry.
pub fn elevation_reason(command: &CommandSpec) -> Option<String> {
    let program = Path::new(&command.program)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(&command.program)
        .to_ascii_lowercase();
    let program = program.strip_suffix(".exe").unwrap_or(&program).to_owned();
    let args: Vec<String> = command.args.iter().map(|a| a.to_ascii_lowercase()).collect();

    // The unix elevation wrappers, plus `su`.
    if matches!(
        program.as_str(),
        "sudo" | "doas" | "pkexec" | "su" | "runas" | "gsudo" | "elevate"
    ) {
        return Some(format!("{program} asks for another user's credentials"));
    }
    // AppleScript's elevation escape hatch.
    if program == "osascript"
        && args.iter().any(|arg| arg.contains("with administrator privileges"))
    {
        return Some(
            "osascript `with administrator privileges` raises the macOS authorization prompt"
                .to_owned(),
        );
    }
    // The Windows Service Control Manager.
    if program == "sc" {
        return Some("sc.exe registers a machine-wide service through the SCM".to_owned());
    }
    // PowerShell's elevation verb.
    if matches!(program.as_str(), "powershell" | "pwsh")
        && args.iter().any(|arg| arg.contains("runas"))
    {
        return Some("Start-Process -Verb RunAs raises the Windows UAC prompt".to_owned());
    }
    // A scheduled task running as SYSTEM.
    if program == "schtasks" && args.iter().any(|arg| arg.contains("system")) {
        return Some(
            "a scheduled task running as SYSTEM is a machine-wide registration".to_owned(),
        );
    }
    // launchd's system domain — as opposed to `gui/<uid>`, which is per-user.
    if program == "launchctl"
        && args.iter().any(|arg| arg == "system" || arg.starts_with("system/"))
    {
        return Some("launchctl's system domain requires root".to_owned());
    }
    // systemd's system manager — as opposed to `--user`. `--global` is *not*
    // an exemption: systemctl(1) says it "operates on the global user
    // configuration directory", i.e. `/etc/systemd/user`, which is root-owned
    // and is a decision about every account on the machine rather than about
    // this one. It is the closest thing systemd has to the per-user mechanism
    // and is exactly the substitution a future backend would reach for.
    // <https://www.freedesktop.org/software/systemd/man/latest/systemctl.html>
    if program == "systemctl" && !args.iter().any(|arg| arg == "--user") {
        return Some(
            "systemctl without --user drives the system manager (or, with --global, the \
             machine-wide user configuration), which requires root"
                .to_owned(),
        );
    }
    // The machine hive of the registry.
    if program == "reg"
        && args
            .iter()
            .any(|arg| arg.starts_with("hklm") || arg.starts_with("hkey_local_machine"))
    {
        return Some("HKLM is the machine hive and requires elevation".to_owned());
    }
    None
}

#[derive(Debug, Default, Clone, Copy)]
pub struct SystemCommandRunner;

impl CommandRunner for SystemCommandRunner {
    fn capture(&self, command: &CommandSpec) -> anyhow::Result<CommandOutput> {
        let output = Command::new(&command.program)
            .args(&command.args)
            .reliable_output()
            .with_context(|| format!("failed to execute {}", command.rendered()))?;
        Ok(CommandOutput {
            code: output.status.code(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }
}

/// The shared [`SystemCommandRunner`], so callers that do not inject one can
/// borrow a `'static` reference.
pub static SYSTEM_COMMAND_RUNNER: SystemCommandRunner = SystemCommandRunner;

// =============================================================================
// Status
// =============================================================================

/// What the platform supervisor says about the registration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AutostartState {
    /// The supervisor holds a registration and has not disabled it.
    Enabled,
    /// No registration, or the supervisor has it disabled. Not an error.
    Disabled,
    /// This build ships no resident unit to register.
    Unmanaged,
    /// No non-elevating per-user mechanism exists on this platform.
    Unsupported,
}

impl AutostartState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Enabled => "enabled",
            Self::Disabled => "disabled",
            Self::Unmanaged => "unmanaged",
            Self::Unsupported => "unsupported",
        }
    }
}

/// When the registration takes effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum StartScope {
    /// The daemon comes up when the user logs in, and goes away at logout.
    Login,
    /// The daemon comes up at boot, before any login.
    Boot,
}

impl StartScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Login => "login",
            Self::Boot => "boot",
        }
    }
}

/// systemd user lingering, as `loginctl` reports it.
///
/// Detected and explained; never changed. `loginctl enable-linger` is a
/// system-level policy change and not this command's to make.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LingerState {
    Enabled,
    Disabled,
    /// `loginctl` could not be reached or did not answer.
    Unknown,
}

impl LingerState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Enabled => "enabled",
            Self::Disabled => "disabled",
            Self::Unknown => "unknown",
        }
    }
}

/// What the platform supervisor last recorded about the registration's own
/// runs — the "is it failing?" half of an honest status (issue 2026-11-04,
/// "status does not report that the unit is failing").
///
/// Read, never inferred: on Linux from `systemctl --user show`
/// (`ActiveState`, `Result`, `ExecMainStatus`; org.freedesktop.systemd1(5),
/// <https://www.freedesktop.org/software/systemd/man/latest/org.freedesktop.systemd1.html>),
/// on macOS from `launchctl print gui/<uid>/<label>` (`state`, `last exit
/// code`). `None` in [`AutostartStatus::last_run`] when the supervisor did not
/// answer or the platform keeps no such record (the Windows Run key).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceRun {
    /// systemd `ActiveState` (`active`, `inactive`, `failed`, …) or launchd
    /// `state` (`running`, `not running`, …).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    /// systemd `Result` (`success`, `exit-code`, `signal`, `start-limit-hit`,
    /// …). launchd has no equivalent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<String>,
    /// The exit status of the last run, when the supervisor reports one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_exit_status: Option<i32>,
    /// Whether the supervisor counts the last run as a failure: systemd's
    /// `failed` state or a `Result` other than `success`; on launchd a last
    /// exit status that is neither 0 nor one of the registration's success
    /// statuses.
    pub failed: bool,
}

/// The honest answer to `ah server autostart status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutostartStatus {
    pub platform: AutostartPlatform,
    pub state: AutostartState,
    /// The registration the supervisor holds — a file path, or the Run key and
    /// value name. `None` when there is none.
    pub registration: Option<String>,
    /// The program the *existing* registration starts, read back out of the
    /// artifact. `None` when there is no registration.
    pub program: Option<PathBuf>,
    /// The registration exists but points somewhere other than the program this
    /// build would register. The next `enable` rewrites it in place.
    pub stale: bool,
    pub start_scope: Option<StartScope>,
    pub linger: Option<LingerState>,
    /// User-facing explanations — the `loginctl enable-linger` command, a note
    /// that the supervisor could not be queried, and so on. Never a record of
    /// something that was run on the user's behalf.
    pub notes: Vec<String>,
    /// Why the state is `unmanaged` or `unsupported`.
    pub reason: Option<String>,
    /// The installer that owns the registration, when it is not Agent
    /// Harbor's own: the [`STARTUP_SERVICE_MANAGER_ENV`] value it carries, or a
    /// description of where it was found (a symlink into a package store, a
    /// system-wide unit directory). `None` when AH wrote it, or there is none.
    /// A managed registration is never rewritten or removed by the engine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub managed_by: Option<String>,
    /// What the supervisor last recorded about the registration's runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run: Option<ServiceRun>,
}

impl AutostartStatus {
    pub fn enabled(&self) -> bool {
        self.state == AutostartState::Enabled
    }

    /// One line for a terminal.
    pub fn summary(&self) -> String {
        let mut line = format!("autostart: {}", self.state.as_str());
        if let Some(registration) = &self.registration {
            line.push_str(&format!(" ({registration})"));
        }
        if let Some(scope) = self.start_scope {
            line.push_str(&format!(" [starts at {}]", scope.as_str()));
        }
        if let Some(manager) = &self.managed_by {
            line.push_str(&format!(" [managed by {manager}]"));
        }
        if let Some(reason) = &self.reason {
            line.push_str(&format!(" — {reason}"));
        }
        line
    }
}

/// What `enable` / `disable` did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AutostartAction {
    /// A registration was created where there was none.
    Installed,
    /// A registration already existed and was already correct.
    Unchanged,
    /// A registration existed but pointed at a different program or carried a
    /// different environment; it was rewritten in place.
    Rewritten,
    /// The registration was removed.
    Uninstalled,
    /// There was nothing to remove.
    AlreadyAbsent,
    /// The registration belongs to an installer ([`AutostartStatus::managed_by`])
    /// and was left as it is.
    ManagedElsewhere,
}

impl AutostartAction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Installed => "installed",
            Self::Unchanged => "unchanged",
            Self::Rewritten => "rewritten",
            Self::Uninstalled => "uninstalled",
            Self::AlreadyAbsent => "already-absent",
            Self::ManagedElsewhere => "managed-elsewhere",
        }
    }
}

/// The result of a mutation, together with the status it produced.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutostartOutcome {
    pub action: AutostartAction,
    pub status: AutostartStatus,
}

/// Why a mutation could not happen.
#[derive(Debug, thiserror::Error)]
pub enum AutostartError {
    /// The platform offers no non-elevating per-user registration.
    ///
    /// Deliberately a *naming* error rather than a fallback: "a convenience
    /// that costs an admin prompt is not a convenience".
    #[error(
        "start at startup is not available on {os}: this platform has no per-user \
         login registration that works without administrator privileges, and Agent \
         Harbor will not request elevation for it"
    )]
    UnsupportedPlatform { os: String },

    /// The build ships no resident unit for this app.
    #[error("start at startup is unmanaged on this install: {detail}")]
    Unmanaged { detail: String },

    /// A test process asked the engine for the real host to change the real
    /// user's login registration ([`RealHostGuard`]).
    ///
    /// Never a silent success: a test that reached this would otherwise have
    /// left a unit whose `ExecStart` names a test executable in a cargo target
    /// directory, enabled at every login and shadowing the installed one.
    #[error(
        "refusing to {operation} the real user's login registration ({registration}) from a \
         test process: a test must redirect it. Set {test_home_env} to a per-test directory \
         (ah_core::user_home::AH_TEST_HOME_ENV), or drive the engine through \
         AutostartPaths::for_test with an injected CommandRunner",
        test_home_env = crate::user_home::AH_TEST_HOME_ENV
    )]
    RealHostUnderTest {
        operation: &'static str,
        registration: String,
    },

    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

// =============================================================================
// Renderers — one per platform, parameterized by app identity
// =============================================================================

/// Render a `systemd --user` service following systemd.service(5).
pub fn render_linux_systemd_unit(spec: &AutostartSpec) -> anyhow::Result<String> {
    render_linux_systemd_unit_for(spec, spec.preferred_linux_start_target())
}

/// [`render_linux_systemd_unit`] installed into `target`, which the engine
/// chooses for the session it runs in ([`AutostartSpec::graphical_session`]).
pub fn render_linux_systemd_unit_for(
    spec: &AutostartSpec,
    target: LinuxStartTarget,
) -> anyhow::Result<String> {
    // systemd.unit(5) `PartOf=`: stopping or restarting graphical-session.target
    // stops or restarts this unit too, so Tier 1 stops at logout while the
    // session's display still exists. Harmless when the session never starts
    // that target (the default.target fallback).
    let part_of = if spec.graphical_session {
        "PartOf=graphical-session.target\n"
    } else {
        ""
    };
    let condition = match &spec.condition_file_is_executable {
        None => String::new(),
        Some(path) => format!(
            "ConditionFileIsExecutable={}\n",
            systemd_condition_path(path)?
        ),
    };
    let exec = spec
        .argv()?
        .iter()
        .map(|arg| systemd_quote_exec_arg(arg))
        .collect::<anyhow::Result<Vec<_>>>()?
        .join(" ");
    let mut environment = String::new();
    for (key, value) in &spec.environment {
        // systemd.exec(5) `Environment=`: one `"KEY=VALUE"` per line, with the
        // C-style escapes systemd's quoting understands.
        environment.push_str(&format!(
            "Environment=\"{}={}\"\n",
            systemd_escape_env(key),
            systemd_escape_env(value)
        ));
    }
    // systemd.service(5) `SuccessExitStatus=`: `Restart=on-failure` does not
    // restart a program that exits with one of these.
    // <https://www.freedesktop.org/software/systemd/man/latest/systemd.service.html#SuccessExitStatus=>
    let success_exit_status = if spec.success_exit_statuses.is_empty() {
        String::new()
    } else {
        let statuses: Vec<String> =
            spec.success_exit_statuses.iter().map(ToString::to_string).collect();
        format!("SuccessExitStatus={}\n", statuses.join(" "))
    };
    // systemd.resource-control(5) `Delegate=`: the daemon's unit hands its
    // cgroup subtree to the daemon, which moves itself into a `daemon` leaf so
    // that a runner it forks can create the session cgroup its agent runs in
    // (Agent Session Supervision §5, §9.2;
    // `ah_proc_contain::linux::delegation`). Only the daemon's unit: the
    // background process starts no session.
    // <https://www.freedesktop.org/software/systemd/man/latest/systemd.resource-control.html#Delegate=>
    let delegate = if linux_unit_delegates(&spec.app) {
        "Delegate=yes\n"
    } else {
        ""
    };
    // systemd.unit(5) `StartLimitIntervalSec=`/`StartLimitBurst=`: with
    // `RestartSec=5s`, systemd's default limit (5 starts in 10s) is never
    // reached, so a start that fails every time would be retried forever.
    // <https://www.freedesktop.org/software/systemd/man/latest/systemd.unit.html#StartLimitIntervalSec=interval>
    Ok(format!(
        "[Unit]\n\
         Description={description}\n\
         Documentation=https://github.com/agent-harbor/agent-harbor\n\
         After=graphical-session.target\n\
         {part_of}\
         StartLimitIntervalSec={STARTUP_SERVICE_START_LIMIT_INTERVAL_SECS}\n\
         StartLimitBurst={STARTUP_SERVICE_START_LIMIT_BURST}\n\
         {condition}\
         \n\
         [Service]\n\
         Type=simple\n\
         ExecStart={exec}\n\
         {environment}\
         {success_exit_status}\
         {delegate}\
         Restart=on-failure\n\
         RestartSec=5s\n\
         \n\
         [Install]\n\
         WantedBy={wanted_by}\n",
        description = spec.app.description,
        wanted_by = target.unit_name(),
    ))
}

/// Render a per-user launchd property list for `~/Library/LaunchAgents`.
pub fn render_macos_launchd_plist(spec: &AutostartSpec) -> anyhow::Result<String> {
    spec.ensure_no_condition("a launchd property list")?;
    let mut program_arguments = String::new();
    for arg in spec.argv()? {
        program_arguments.push_str(&format!("\t\t<string>{}</string>\n", xml_escape(&arg)));
    }
    let mut environment = String::new();
    if !spec.environment.is_empty() {
        environment.push_str("\t<key>EnvironmentVariables</key>\n\t<dict>\n");
        for (key, value) in &spec.environment {
            environment.push_str(&format!(
                "\t\t<key>{}</key>\n\t\t<string>{}</string>\n",
                xml_escape(key),
                xml_escape(value)
            ));
        }
        environment.push_str("\t</dict>\n");
    }
    // launchd.plist(5) `KeepAlive`: a dictionary with `SuccessfulExit = false`
    // restarts the job only when it exited unsuccessfully.
    // launchd has no start limit, only `ThrottleInterval`: the least time
    // between two spawns of the job (launchd.plist(5)). A crash after the job
    // ran longer than that restarts at once; a start that fails every time is
    // retried at that pace rather than every 10 seconds.
    let keep_alive = if spec.keep_alive_after_failure {
        format!(
            "\t<dict>\n\t\t<key>SuccessfulExit</key>\n\t\t<false/>\n\t</dict>\n\
             \t<key>ThrottleInterval</key>\n\
             \t<integer>{LAUNCHD_THROTTLE_INTERVAL_SECS}</integer>\n"
        )
    } else {
        "\t<false/>\n".to_owned()
    };
    Ok(format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\">\n\
         <dict>\n\
         \t<key>Label</key>\n\
         \t<string>{label}</string>\n\
         \t<key>ProgramArguments</key>\n\
         \t<array>\n\
         {program_arguments}\
         \t</array>\n\
         {environment}\
         \t<key>RunAtLoad</key>\n\
         \t<true/>\n\
         \t<key>KeepAlive</key>\n\
         {keep_alive}\
         </dict>\n\
         </plist>\n",
        label = xml_escape(spec.app.app_id),
    ))
}

/// The `HKCU\…\Run` command-line value.
///
/// The Run key holds a single command string and carries no environment; the
/// spec's `environment` is therefore not representable here. That is a property
/// of the mechanism, so [`AutostartEngine::enable`] records it as a note rather
/// than silently dropping it.
pub fn render_windows_run_value(spec: &AutostartSpec) -> anyhow::Result<String> {
    spec.ensure_no_condition("the Windows Run key")?;
    Ok(spec
        .argv()?
        .iter()
        .map(|arg| quote_windows_command_arg(arg))
        .collect::<Vec<_>>()
        .join(" "))
}

// =============================================================================
// Parsers — read a registration back out of the artifact
// =============================================================================

/// The argv an existing systemd user unit starts, parsed from `ExecStart=`.
pub fn parse_linux_unit_argv(unit: &str) -> Option<Vec<String>> {
    let line = unit.lines().find_map(|line| line.trim().strip_prefix("ExecStart="))?;
    Some(systemd_split_exec(line))
}

/// The `ConditionFileIsExecutable=` an existing systemd user unit carries, if
/// any. A unit with the first implementation's `ConditionPathExists=` has
/// none, so it reads as stale and is rewritten.
pub fn parse_linux_unit_condition_file_is_executable(unit: &str) -> Option<PathBuf> {
    unit.lines()
        .find_map(|line| line.trim().strip_prefix("ConditionFileIsExecutable="))
        .map(|value| PathBuf::from(value.replace("%%", "%")))
}

/// The `WantedBy=` target of an existing systemd user unit, if it is one of
/// the two Agent Harbor installs into.
pub fn parse_linux_unit_start_target(unit: &str) -> Option<LinuxStartTarget> {
    match unit.lines().find_map(|line| line.trim().strip_prefix("WantedBy="))?.trim() {
        "default.target" => Some(LinuxStartTarget::Default),
        "graphical-session.target" => Some(LinuxStartTarget::GraphicalSession),
        _ => None,
    }
}

/// Whether an existing systemd user unit hands its cgroup subtree to its
/// program (`Delegate=yes`). A daemon unit written before the daemon needed
/// it has none, so it reads as stale and is rewritten.
pub fn parse_linux_unit_delegates(unit: &str) -> bool {
    unit.lines().any(|line| line.trim() == "Delegate=yes")
}

/// Whether the unit of `app` must delegate its cgroup subtree: only the
/// daemon's (see `render_linux_systemd_unit_for`).
#[must_use]
pub fn linux_unit_delegates(app: &AutostartApp) -> bool {
    *app == DAEMON_APP
}

/// Whether an existing systemd user unit is `PartOf=graphical-session.target`.
pub fn parse_linux_unit_part_of_graphical_session(unit: &str) -> bool {
    unit.lines().any(|line| line.trim() == "PartOf=graphical-session.target")
}

/// The environment an existing systemd user unit carries.
pub fn parse_linux_unit_environment(unit: &str) -> Vec<(String, String)> {
    unit.lines()
        .filter_map(|line| line.trim().strip_prefix("Environment="))
        .filter_map(|value| {
            let value = value.trim();
            let unquoted =
                value.strip_prefix('"').and_then(|rest| rest.strip_suffix('"')).unwrap_or(value);
            let (key, val) = unquoted.split_once('=')?;
            Some((systemd_unescape_env(key), systemd_unescape_env(val)))
        })
        .collect()
}

/// The numeric `SuccessExitStatus=` values of an existing systemd user unit, in
/// order (systemd.service(5)). Symbolic names and signals, which Agent Harbor
/// never writes, are skipped.
pub fn parse_linux_unit_success_exit_statuses(unit: &str) -> Vec<i32> {
    unit.lines()
        .filter_map(|line| line.trim().strip_prefix("SuccessExitStatus="))
        .flat_map(str::split_whitespace)
        .filter_map(|value| value.parse().ok())
        .collect()
}

/// The argv an existing launchd plist starts, parsed from `ProgramArguments`.
pub fn parse_macos_plist_argv(plist: &str) -> Option<Vec<String>> {
    let array = plist_array_after_key(plist, "ProgramArguments")?;
    let argv: Vec<String> = plist_strings(array);
    (!argv.is_empty()).then_some(argv)
}

/// The environment an existing launchd plist carries.
pub fn parse_macos_plist_environment(plist: &str) -> Vec<(String, String)> {
    let Some(dict) = plist_dict_after_key(plist, "EnvironmentVariables") else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut rest = dict;
    while let Some(key_start) = rest.find("<key>") {
        let after_key = &rest[key_start + "<key>".len()..];
        let Some(key_end) = after_key.find("</key>") else {
            break;
        };
        let key = xml_unescape(&after_key[..key_end]);
        let after = &after_key[key_end + "</key>".len()..];
        let Some(value_start) = after.find("<string>") else {
            break;
        };
        let after_value = &after[value_start + "<string>".len()..];
        let Some(value_end) = after_value.find("</string>") else {
            break;
        };
        out.push((key, xml_unescape(&after_value[..value_end])));
        rest = &after_value[value_end + "</string>".len()..];
    }
    out
}

/// The argv a `HKCU\…\Run` value starts.
pub fn parse_windows_run_argv(value: &str) -> Option<Vec<String>> {
    let argv = split_windows_command(value);
    (!argv.is_empty()).then_some(argv)
}

/// Extract the REG_SZ payload from `reg query … /v <name>` output.
///
/// Shape (`reg.exe` pads with spaces or tabs):
/// ```text
/// HKEY_CURRENT_USER\Software\Microsoft\Windows\CurrentVersion\Run
///     Agent Harbor    REG_SZ    "C:\Program Files\ah.exe" server start
/// ```
pub fn parse_reg_query_value(stdout: &str, value_name: &str) -> Option<String> {
    for line in stdout.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with(value_name) {
            continue;
        }
        if let Some((_, rest)) = trimmed.split_once("REG_SZ") {
            return Some(rest.trim().to_owned());
        }
        if let Some((_, rest)) = trimmed.split_once("REG_EXPAND_SZ") {
            return Some(rest.trim().to_owned());
        }
    }
    None
}

/// Whether `launchctl print-disabled gui/<uid>` reports this label disabled.
///
/// Output shape:
/// ```text
/// disabled services = {
///     "com.agent-harbor.daemon" => disabled
///     "com.example.other" => enabled
/// }
/// ```
/// Older releases print `=> true` / `=> false` instead of the words.
pub fn parse_launchctl_disabled(stdout: &str, label: &str) -> Option<bool> {
    let needle = format!("\"{label}\"");
    for line in stdout.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with(&needle) {
            continue;
        }
        let (_, verdict) = trimmed.split_once("=>")?;
        return match verdict.trim().trim_end_matches(',') {
            "disabled" | "true" => Some(true),
            "enabled" | "false" => Some(false),
            _ => None,
        };
    }
    None
}

/// Whether `loginctl show-user … --property=Linger` reports lingering on.
pub fn parse_loginctl_linger(stdout: &str) -> Option<bool> {
    stdout.lines().find_map(|line| match line.trim() {
        "Linger=yes" => Some(true),
        "Linger=no" => Some(false),
        _ => None,
    })
}

// =============================================================================
// Test isolation of the real host
// =============================================================================

/// What the engine for the real host ([`AutostartEngine::for_current_host`])
/// checks before it changes anything: a test process may change the login
/// registration only once its home is redirected.
///
/// [`AutostartPaths::from_env`] resolves the REAL user home on purpose (the
/// desktop session and launchd never see our `$HOME`), so a test that drove
/// `ah server autostart`, the onboarding backend or the engine itself without
/// `_AH_TEST_HOME` wrote the developer's own `~/.config/systemd/user` unit —
/// with `ExecStart` naming the test executable — and enabled it. This guard
/// makes that impossible for every caller, rather than relying on each test
/// remembering the variable: the refusal happens before any file is written
/// or supervisor command runs.
///
/// An engine built with [`AutostartEngine::new`] (injected paths and runner,
/// what tests use) carries no guard: its paths are whatever the test chose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RealHostGuard {
    /// The process is a test ([`ah_domain_types::test_harness::under_test_process`]).
    pub under_test: bool,
    /// `_AH_TEST_HOME` redirects the paths [`AutostartPaths::from_env`]
    /// resolves into a per-test home.
    pub home_redirected: bool,
}

impl RealHostGuard {
    /// The guard for this process, from its environment and executable.
    pub fn from_process() -> Self {
        Self {
            under_test: ah_domain_types::test_harness::under_test_process(),
            home_redirected: test_home_redirected(),
        }
    }

    /// Refuse `operation` on `registration` when a test process has not
    /// redirected the home. Outside a test, and in a redirected test, `Ok`.
    pub fn check(
        &self,
        operation: &'static str,
        registration: impl FnOnce() -> String,
    ) -> Result<(), AutostartError> {
        if self.under_test && !self.home_redirected {
            return Err(AutostartError::RealHostUnderTest {
                operation,
                registration: registration(),
            });
        }
        Ok(())
    }
}

/// Whether `_AH_TEST_HOME` is set (non-empty), which is what makes
/// [`AutostartPaths::from_env`] resolve a per-test home and no system unit
/// directory.
fn test_home_redirected() -> bool {
    env::var_os(crate::user_home::AH_TEST_HOME_ENV).is_some_and(|value| !value.is_empty())
}

// =============================================================================
// The engine
// =============================================================================

/// Drives one app's login registration on one platform through one command
/// runner.
///
/// Every field is injectable so that the three backends, both directions, and
/// the unsupported case are all reachable from a test on any host — which is
/// what `test_resident_mode_toggles_never_elevate` and
/// `test_autostart_reports_unsupported_without_failing_open` need.
pub struct AutostartEngine<'r> {
    platform: AutostartPlatform,
    paths: AutostartPaths,
    app: AutostartApp,
    runner: &'r dyn CommandRunner,
    /// The uid the per-user supervisor is addressed by (`gui/<uid>`,
    /// `show-user <uid>`).
    uid: u32,
    /// Set for the engine of the real host; checked before every mutation.
    real_host_guard: Option<RealHostGuard>,
}

impl<'r> AutostartEngine<'r> {
    pub fn new(
        platform: AutostartPlatform,
        paths: AutostartPaths,
        app: AutostartApp,
        runner: &'r dyn CommandRunner,
    ) -> Self {
        Self {
            platform,
            paths,
            app,
            runner,
            uid: current_uid(),
            real_host_guard: None,
        }
    }

    /// Check `guard` before every mutation, as the engine for the real host
    /// does. Tests use it to exercise the guard over paths of their own.
    #[doc(hidden)]
    #[must_use]
    pub fn with_real_host_guard(mut self, guard: RealHostGuard) -> Self {
        self.real_host_guard = Some(guard);
        self
    }

    /// The guard this engine checks before a mutation, if any.
    pub fn real_host_guard(&self) -> Option<RealHostGuard> {
        self.real_host_guard
    }

    #[must_use]
    pub fn with_uid(mut self, uid: u32) -> Self {
        self.uid = uid;
        self
    }

    /// The engine for this host, driving the real supervisor.
    ///
    /// It refuses every mutation from a test process whose home is not
    /// redirected ([`RealHostGuard`]); reading the status stays allowed.
    pub fn for_current_host(app: AutostartApp) -> anyhow::Result<AutostartEngine<'static>> {
        Ok(AutostartEngine::new(
            AutostartPlatform::current(),
            AutostartPaths::from_env()?,
            app,
            &SYSTEM_COMMAND_RUNNER,
        )
        .with_real_host_guard(RealHostGuard::from_process()))
    }

    pub fn platform(&self) -> AutostartPlatform {
        self.platform
    }

    pub fn paths(&self) -> &AutostartPaths {
        &self.paths
    }

    pub fn app(&self) -> &AutostartApp {
        &self.app
    }

    /// The registration identifier for this platform — a path, or the Run key.
    pub fn registration_id(&self) -> Option<String> {
        match self.platform {
            AutostartPlatform::Linux => {
                Some(self.paths.linux_unit_path(&self.app).display().to_string())
            }
            AutostartPlatform::Macos => {
                Some(self.paths.macos_plist_path(&self.app).display().to_string())
            }
            AutostartPlatform::Windows => {
                Some(format!("{WINDOWS_RUN_KEY_PATH}\\{}", self.app.display_name))
            }
            AutostartPlatform::Unsupported => None,
        }
    }

    /// Run a supervisor command, refusing anything that would elevate.
    ///
    /// Every external command the engine issues goes through here or through
    /// [`Self::capture`]. That is what makes "no privilege escalation, ever" a
    /// property of the code rather than of everyone who edits it: a future
    /// backend that reached for `sudo` would fail here instead of prompting the
    /// user.
    fn exec(&self, command: &CommandSpec) -> anyhow::Result<()> {
        self.guard_elevation(command)?;
        self.runner.run(command)
    }

    fn capture(&self, command: &CommandSpec) -> anyhow::Result<CommandOutput> {
        self.guard_elevation(command)?;
        self.runner.capture(command)
    }

    /// The target `spec`'s unit is installed into in this session.
    ///
    /// A graphical-session unit goes into `graphical-session.target` when the
    /// user manager reports that target active (or starting): the session the
    /// registering program runs in is one whose desktop starts it, as GNOME's
    /// `gnome-session.target` and Plasma's `plasma-workspace.target` do with
    /// `BindsTo=graphical-session.target`. Otherwise (a desktop that never
    /// starts it, or no reachable user bus) it keeps `default.target`, because a
    /// unit wanted only by a target nothing starts would never run
    /// (specs/Agent-Harbor-GUI.md § "Background Process Login Start From an
    /// AppImage", rule 4). Every registration asks again, so the unit follows
    /// the desktop the user last started the app from.
    pub fn linux_start_target(&self, spec: &AutostartSpec) -> LinuxStartTarget {
        if !spec.graphical_session {
            return LinuxStartTarget::Default;
        }
        // `is-active` prints the state and exits non-zero unless it is active;
        // the word on stdout is what counts (systemctl(1)).
        match self.capture(&CommandSpec::new(
            "systemctl",
            [
                "--user",
                "is-active",
                LinuxStartTarget::GraphicalSession.unit_name(),
            ],
        )) {
            Ok(output) if matches!(output.stdout.trim(), "active" | "activating" | "reloading") => {
                LinuxStartTarget::GraphicalSession
            }
            _ => LinuxStartTarget::Default,
        }
    }

    fn guard_elevation(&self, command: &CommandSpec) -> anyhow::Result<()> {
        match elevation_reason(command) {
            None => Ok(()),
            Some(reason) => Err(anyhow!(
                "refusing to run `{}` while activating a resident mode: {reason}. \
                 Resident modes are per-user registrations and never escalate.",
                command.rendered()
            )),
        }
    }

    /// Report what the platform supervisor actually holds.
    ///
    /// `desired` is the registration this build *would* write. It decides two
    /// things status cannot know otherwise: whether the build ships a resident
    /// unit at all (`unmanaged` when the program it names is not on disk), and
    /// whether an existing registration has gone stale.
    pub fn status(&self, desired: &AutostartSpec) -> AutostartStatus {
        let mut status = AutostartStatus {
            platform: self.platform,
            state: AutostartState::Disabled,
            registration: None,
            program: None,
            stale: false,
            start_scope: None,
            linger: None,
            notes: Vec::new(),
            reason: None,
            managed_by: None,
            last_run: None,
        };

        if !self.platform.is_supported() {
            status.state = AutostartState::Unsupported;
            status.reason = Some(format!(
                "{} offers no per-user login registration that works without \
                 administrator privileges",
                env::consts::OS
            ));
            return status;
        }

        // "Unmanaged" is a property of the *build*, not of the user's choices:
        // a package that shipped no resident unit has nothing to register, and
        // saying "disabled" there would invite the user to enable something
        // that does not exist.
        if !desired.program.exists() {
            status.state = AutostartState::Unmanaged;
            status.reason = Some(format!(
                "this build ships no resident unit: {} is not present",
                desired.program.display()
            ));
            return status;
        }

        match self.platform {
            AutostartPlatform::Linux => self.status_linux(desired, &mut status),
            AutostartPlatform::Macos => self.status_macos(desired, &mut status),
            AutostartPlatform::Windows => self.status_windows(desired, &mut status),
            AutostartPlatform::Unsupported => unreachable!("handled above"),
        }
        status
    }

    fn status_linux(&self, desired: &AutostartSpec, status: &mut AutostartStatus) {
        let unit_path = self.paths.linux_unit_path(&self.app);

        // Lingering is reported whatever the registration state is: the user
        // asking "will this start at boot?" deserves an answer before they
        // enable, not only after.
        let linger = self.probe_linger(status);
        status.linger = Some(linger);

        // The user's own unit directory wins over the system-wide ones, as it
        // does for systemd itself (systemd.unit(5) "User Unit Search Path"):
        // a unit of the same name there shadows the one the NixOS module or a
        // package installed.
        let user_unit = fs::read_to_string(&unit_path).ok();
        let system_unit = if user_unit.is_none() {
            self.paths.linux_system_unit_dirs.iter().find_map(|dir| {
                let path = dir.join(self.app.systemd_unit_name);
                fs::read_to_string(&path).ok().map(|unit| (dir.clone(), path, unit))
            })
        } else {
            None
        };
        let (unit, found_path, system_dir) = match (user_unit, system_unit) {
            (Some(unit), _) => (unit, unit_path.clone(), None),
            (None, Some((dir, path, unit))) => (unit, path, Some(dir)),
            (None, None) => {
                // No unit file: systemd has nothing to start. This is the
                // externally-removed case, and it reads `disabled` rather than
                // echoing whatever Agent Harbor last wrote.
                status.state = AutostartState::Disabled;
                return;
            }
        };
        status.registration = Some(found_path.display().to_string());
        let argv = parse_linux_unit_argv(&unit).unwrap_or_default();
        status.program = argv.first().map(PathBuf::from);
        let environment = parse_linux_unit_environment(&unit);
        // Who owns it. The installer's own marker first; otherwise where it
        // was found says enough: AH writes regular files into the user's own
        // directory, so a symlink there (Home Manager links into the Nix store)
        // or a unit in a system-wide directory is somebody else's.
        status.managed_by = startup_service_manager(&environment).or_else(|| {
            if let Some(dir) = &system_dir {
                Some(format!("the system-wide unit directory {}", dir.display()))
            } else if unit_path.symlink_metadata().is_ok_and(|meta| meta.file_type().is_symlink()) {
                Some("an external installer (the unit file is a symlink)".to_owned())
            } else {
                None
            }
        });
        // A unit without the success statuses this build declares restarts
        // its daemon in a loop beside a running one, so it is stale too, and
        // the daemon's self-heal rewrites it like a moved binary. Staleness is
        // only reported for a registration AH owns: "stale" promises that the
        // next `enable` rewrites it, which is untrue for an installer's unit.
        status.stale = status.managed_by.is_none()
            && (!registration_matches(desired, &argv, &environment)
                || parse_linux_unit_success_exit_statuses(&unit) != desired.success_exit_statuses
                || parse_linux_unit_condition_file_is_executable(&unit)
                    != desired.condition_file_is_executable
                || parse_linux_unit_part_of_graphical_session(&unit) != desired.graphical_session
                || parse_linux_unit_delegates(&unit) != linux_unit_delegates(&desired.app)
                || parse_linux_unit_start_target(&unit) != Some(self.linux_start_target(desired)));

        // The `<target>.wants` symlink is what `systemctl --user enable`
        // creates and what systemd consults at login, so its presence is the
        // on-disk truth. `systemctl --user is-enabled` is preferred when the
        // user bus answers, because it also sees a masked or runtime-disabled
        // unit that the symlink alone cannot express.
        // The link lives under the target the unit itself names.
        let wants_dir = format!(
            "{}.wants",
            parse_linux_unit_start_target(&unit)
                .unwrap_or(LinuxStartTarget::Default)
                .unit_name()
        );
        let symlink_enabled = match &system_dir {
            None => self.paths.linux_user_unit_dir().join(&wants_dir),
            Some(dir) => dir.join(&wants_dir),
        }
        .join(self.app.systemd_unit_name)
        .symlink_metadata()
        .is_ok();
        match self.capture(&CommandSpec::new(
            "systemctl",
            ["--user", "is-enabled", self.app.systemd_unit_name],
        )) {
            Ok(output) => match output.stdout.trim() {
                "enabled" | "enabled-runtime" | "static" | "alias" | "indirect" => {
                    status.state = AutostartState::Enabled;
                }
                "disabled" | "masked" | "masked-runtime" | "linked" | "linked-runtime" => {
                    status.state = AutostartState::Disabled;
                }
                // `systemctl is-enabled` exits 1 for a disabled unit, so the
                // word on stdout is authoritative whatever the exit code was.
                // An empty answer means the command did not run usefully at
                // all (no user bus, no systemd), which is the fallback case.
                "" => {
                    status.notes.push(format!(
                        "systemd did not answer whether this unit is enabled; reporting the \
                         {wants_dir} symlink, which is what systemd reads at login"
                    ));
                    status.state = enabled_if(symlink_enabled);
                }
                other => {
                    status.notes.push(format!(
                        "systemctl --user is-enabled answered {other:?}; falling back to the \
                         {wants_dir} symlink, which is what systemd reads at login"
                    ));
                    status.state = enabled_if(symlink_enabled);
                }
            },
            Err(err) => {
                status.notes.push(format!(
                    "could not ask systemd about this unit ({err:#}); reporting the \
                     {wants_dir} symlink, which is what systemd reads at login"
                ));
                status.state = enabled_if(symlink_enabled);
            }
        }

        if status.state == AutostartState::Enabled {
            status.start_scope = Some(match linger {
                LingerState::Enabled => StartScope::Boot,
                _ => StartScope::Login,
            });
        }
        self.probe_linux_last_run(status);
    }

    /// Ask systemd what the unit's last run came to. Never changes anything.
    fn probe_linux_last_run(&self, status: &mut AutostartStatus) {
        let Ok(output) = self.capture(&CommandSpec::new(
            "systemctl",
            [
                "--user",
                "show",
                self.app.systemd_unit_name,
                "--property=LoadState,ActiveState,Result,ExecMainStatus",
            ],
        )) else {
            return;
        };
        if !output.success() {
            return;
        }
        let Some(run) = parse_systemctl_show_run(&output.stdout) else {
            return;
        };
        if run.failed {
            status.notes.push(format!(
                "the startup service's last run failed ({}); `journalctl --user -u {}` shows why",
                describe_run(&run),
                self.app.systemd_unit_name
            ));
        }
        status.last_run = Some(run);
    }

    /// Ask `loginctl` about user lingering. Never changes it.
    fn probe_linger(&self, status: &mut AutostartStatus) -> LingerState {
        match self.capture(&CommandSpec::new(
            "loginctl",
            [
                "show-user".to_owned(),
                self.uid.to_string(),
                "--property=Linger".to_owned(),
            ],
        )) {
            Ok(output) if output.success() => match parse_loginctl_linger(&output.stdout) {
                Some(true) => LingerState::Enabled,
                Some(false) => {
                    status.notes.push(self.linger_explanation());
                    LingerState::Disabled
                }
                None => {
                    status.notes.push(
                        "loginctl did not report a Linger property; assuming Agent Harbor \
                         starts at login rather than at boot"
                            .to_owned(),
                    );
                    LingerState::Unknown
                }
            },
            Ok(_) | Err(_) => {
                status.notes.push(
                    "could not ask loginctl whether lingering is enabled; assuming Agent \
                     Harbor starts at login rather than at boot"
                        .to_owned(),
                );
                LingerState::Unknown
            }
        }
    }

    /// The explanation printed when lingering is off, with the command a system
    /// administrator may choose to run. Agent Harbor never runs it: enabling
    /// lingering is a system-level policy change. The text deliberately names
    /// no elevation wrapper: resident-mode output must not even suggest
    /// elevation (fleet_connect_m4's never-elevate guard).
    pub fn linger_explanation(&self) -> String {
        format!(
            "User lingering is disabled, so Agent Harbor starts when you log in rather \
             than when the computer boots, and stops when you log out. To start it at \
             boot instead, ask your system administrator to enable lingering for your \
             user — it is a system-level policy change, so Agent Harbor will not make \
             it for you:\n    \
             loginctl enable-linger {}",
            self.uid
        )
    }

    fn status_macos(&self, desired: &AutostartSpec, status: &mut AutostartStatus) {
        let plist_path = self.paths.macos_plist_path(&self.app);
        let Ok(plist) = fs::read_to_string(&plist_path) else {
            status.state = AutostartState::Disabled;
            return;
        };
        status.registration = Some(plist_path.display().to_string());
        let argv = parse_macos_plist_argv(&plist).unwrap_or_default();
        status.program = argv.first().map(PathBuf::from);
        let environment = parse_macos_plist_environment(&plist);
        // nix-darwin copies its LaunchAgent to this very path as a regular
        // file, so only the installer's own marker tells the two apart.
        status.managed_by = startup_service_manager(&environment);
        status.stale =
            status.managed_by.is_none() && !registration_matches(desired, &argv, &environment);

        // A plist that launchd has been told to disable (`launchctl disable
        // gui/<uid>/<label>`) is on disk but will not start. The override
        // database is the supervisor's own answer, so it wins over file
        // existence when it can be read.
        let mut state = AutostartState::Enabled;
        if !plist_run_at_load(&plist) {
            status.notes.push(
                "the registration is present but does not set RunAtLoad, so launchd will \
                 not start it at login"
                    .to_owned(),
            );
            state = AutostartState::Disabled;
        }
        match self.capture(&CommandSpec::new(
            "launchctl",
            ["print-disabled".to_owned(), format!("gui/{}", self.uid)],
        )) {
            Ok(output) if output.success() => {
                if parse_launchctl_disabled(&output.stdout, self.app.app_id) == Some(true) {
                    status.notes.push(format!(
                        "launchd has {} disabled for this user; `launchctl enable gui/{}/{}` \
                         would re-enable it",
                        self.app.app_id, self.uid, self.app.app_id
                    ));
                    state = AutostartState::Disabled;
                }
            }
            Ok(_) | Err(_) => {
                status.notes.push(
                    "could not ask launchd whether this label is disabled; reporting the \
                     LaunchAgent on disk, which is what launchd loads at login"
                        .to_owned(),
                );
            }
        }
        status.state = state;
        if state == AutostartState::Enabled {
            // launchd LaunchAgents are inherently login-scoped: a per-user
            // agent has no pre-login existence.
            status.start_scope = Some(StartScope::Login);
        }
        self.probe_macos_last_run(desired, status);
    }

    /// Ask launchd what the job's last run came to. Never changes anything.
    fn probe_macos_last_run(&self, desired: &AutostartSpec, status: &mut AutostartStatus) {
        let Ok(output) = self.capture(&CommandSpec::new(
            "launchctl",
            [
                "print".to_owned(),
                format!("gui/{}/{}", self.uid, self.app.app_id),
            ],
        )) else {
            return;
        };
        if !output.success() {
            // Not loaded in this session: launchd has no record to report.
            return;
        }
        let Some(run) = parse_launchctl_print_run(&output.stdout, &desired.success_exit_statuses)
        else {
            return;
        };
        if run.failed {
            status.notes.push(format!(
                "the startup service's last run failed ({}); its log is in the daemon log",
                describe_run(&run)
            ));
        }
        status.last_run = Some(run);
    }

    /// The `HKCU\…\Run` command line this app is registered under, if any.
    ///
    /// Shared by the status probe and [`Self::registration_environment`] so the
    /// two cannot disagree about whether a registration exists.
    fn windows_run_value(&self) -> anyhow::Result<Option<String>> {
        let query = CommandSpec::new(
            "reg",
            [
                "query".to_owned(),
                WINDOWS_RUN_KEY_PATH.to_owned(),
                "/v".to_owned(),
                self.app.display_name.to_owned(),
            ],
        );
        let output = self.capture(&query)?;
        if !output.success() {
            // `reg query` exits non-zero when the value is absent. That is the
            // registry telling us there is no registration.
            return Ok(None);
        }
        Ok(parse_reg_query_value(&output.stdout, self.app.display_name))
    }

    /// The environment the registration the supervisor currently holds carries.
    ///
    /// `None` when there is no registration at all, which is a different answer
    /// from `Some(vec![])` — "a registration that carries no environment". The
    /// distinction matters to the daemon-start self-heal: the `HKCU\…\Run` key
    /// holds a command line and *cannot* carry an environment, so on Windows the
    /// answer for an existing registration is always the empty set, and only a
    /// daemon that is itself running with no profile scoping can claim it.
    pub fn registration_environment(&self) -> Option<Vec<(String, String)>> {
        match self.platform {
            AutostartPlatform::Linux => fs::read_to_string(self.paths.linux_unit_path(&self.app))
                .ok()
                .map(|unit| parse_linux_unit_environment(&unit)),
            AutostartPlatform::Macos => fs::read_to_string(self.paths.macos_plist_path(&self.app))
                .ok()
                .map(|plist| parse_macos_plist_environment(&plist)),
            AutostartPlatform::Windows => {
                self.windows_run_value().ok().flatten().map(|_| Vec::new())
            }
            AutostartPlatform::Unsupported => None,
        }
    }

    fn status_windows(&self, desired: &AutostartSpec, status: &mut AutostartStatus) {
        match self.windows_run_value() {
            Ok(Some(value)) => {
                status.registration = self.registration_id();
                let argv = parse_windows_run_argv(&value).unwrap_or_default();
                status.program = argv.first().map(PathBuf::from);
                // The Run key cannot carry an environment, so only the argv
                // participates in the staleness comparison.
                status.stale = !argv_matches(desired, &argv);
                status.state = AutostartState::Enabled;
                status.start_scope = Some(StartScope::Login);
            }
            // The registry says there is no such value, which is exactly
            // `disabled`.
            Ok(None) => status.state = AutostartState::Disabled,
            Err(err) => {
                status.notes.push(format!(
                    "could not read {WINDOWS_RUN_KEY_PATH} ({err:#}); reporting disabled"
                ));
                status.state = AutostartState::Disabled;
            }
        }
    }

    /// Activate the registration.
    ///
    /// Idempotent: enabling twice writes the same bytes and reports
    /// [`AutostartAction::Unchanged`]. Self-healing: a registration pointing at
    /// a moved binary is rewritten **in place**, so the user ends with one
    /// registration rather than a duplicate.
    pub fn enable(&self, spec: &AutostartSpec) -> Result<AutostartOutcome, AutostartError> {
        self.guard_real_host("register")?;
        let (kept, bundle_note) = self.keep_app_bundle(spec);
        let spec = &kept;
        self.guard_mutation(spec)?;
        let before = self.status(spec);
        let action = match self.platform {
            AutostartPlatform::Linux => self.enable_linux(spec, &before)?,
            AutostartPlatform::Macos => self.enable_macos(spec, &before)?,
            AutostartPlatform::Windows => self.enable_windows(spec, &before)?,
            AutostartPlatform::Unsupported => unreachable!("guarded above"),
        };
        let mut status = self.status(spec);
        status.notes.extend(bundle_note);
        if self.platform == AutostartPlatform::Windows && !spec.environment.is_empty() {
            status.notes.push(format!(
                "{WINDOWS_RUN_KEY_PATH} holds a command line and no environment, so the \
                 {} variables this session would have passed are not part of the \
                 registration; the daemon will inherit the login session's environment",
                spec.environment.len()
            ));
        }
        Ok(AutostartOutcome { action, status })
    }

    /// Deactivate the registration. Removing something that is not there is a
    /// success, not an error.
    pub fn disable(&self, spec: &AutostartSpec) -> Result<AutostartOutcome, AutostartError> {
        self.guard_real_host("remove")?;
        if !self.platform.is_supported() {
            return Err(AutostartError::UnsupportedPlatform {
                os: env::consts::OS.to_owned(),
            });
        }
        let before = self.status(spec);
        let action = match self.platform {
            AutostartPlatform::Linux => self.disable_linux(&before)?,
            AutostartPlatform::Macos => self.disable_macos(&before)?,
            AutostartPlatform::Windows => self.disable_windows(&before)?,
            AutostartPlatform::Unsupported => unreachable!("guarded above"),
        };
        Ok(AutostartOutcome {
            action,
            status: self.status(spec),
        })
    }

    /// Refuse a test's change to the real host's login registration
    /// ([`RealHostGuard`]). First in every mutation, before anything is read,
    /// written or run.
    fn guard_real_host(&self, operation: &'static str) -> Result<(), AutostartError> {
        match self.real_host_guard {
            Some(guard) => guard.check(operation, || {
                self.registration_id()
                    .unwrap_or_else(|| "no registration on this platform".into())
            }),
            None => Ok(()),
        }
    }

    /// The registration to write on macOS under the operator's decision of
    /// 2026-11-21, "never displace the bundle"
    /// (`specs/Computer-Use/Computer-Use.md` beside decision D6): when the
    /// Agent Harbor app bundle is installed (the registration already names
    /// an app bundle's daemon binary that exists, or one is installed in
    /// [`AutostartPaths::macos_app_bundle_dirs`]), a registration is never
    /// written or rewritten to name another program (a Nix-store or
    /// activation-store build): `spec` is kept with the bundle's daemon binary
    /// as its program, and the note says so. With no bundle installed there is
    /// nothing to displace, and `spec` is returned as it is. Elsewhere than
    /// macOS `spec` is returned as it is.
    pub fn keep_app_bundle(&self, spec: &AutostartSpec) -> (AutostartSpec, Option<String>) {
        if self.platform != AutostartPlatform::Macos {
            return (spec.clone(), None);
        }
        if is_app_bundle_daemon_binary(&spec.program) {
            return (with_ah_bin_naming(spec, spec.program.clone()), None);
        }
        let registered = fs::read_to_string(self.paths.macos_plist_path(&self.app))
            .ok()
            .and_then(|plist| parse_macos_plist_argv(&plist))
            .and_then(|argv| argv.into_iter().next())
            .map(PathBuf::from)
            .filter(|program| {
                is_app_bundle_daemon_binary(program)
                    && fs::metadata(program).is_ok_and(|meta| meta.is_file())
            });
        let Some(bundle) = registered.or_else(|| self.paths.installed_macos_app_bundle_daemon())
        else {
            return (spec.clone(), None);
        };
        let note = format!(
            "the Agent Harbor app bundle is installed, so the LaunchAgent names its daemon binary \
             {} and not {}: a registration never displaces the bundle, whose code identity the \
             macOS desktop grants follow",
            bundle.display(),
            spec.program.display()
        );
        (with_ah_bin_naming(spec, bundle), Some(note))
    }

    /// The two refusals that must never become a fallback.
    fn guard_mutation(&self, spec: &AutostartSpec) -> Result<(), AutostartError> {
        if !self.platform.is_supported() {
            return Err(AutostartError::UnsupportedPlatform {
                os: env::consts::OS.to_owned(),
            });
        }
        if !spec.program.is_absolute() {
            return Err(AutostartError::Other(anyhow!(
                "a login registration needs an absolute program path, got {}",
                spec.program.display()
            )));
        }
        if !spec.program.exists() {
            return Err(AutostartError::Unmanaged {
                detail: format!(
                    "{} is not present, so there is no resident unit to register",
                    spec.program.display()
                ),
            });
        }
        Ok(())
    }

    fn enable_linux(
        &self,
        spec: &AutostartSpec,
        before: &AutostartStatus,
    ) -> Result<AutostartAction, AutostartError> {
        if before.managed_by.is_some() {
            // The installer's unit, same name: writing ours would shadow it.
            // Starting it is still this command's to do.
            if spec.start_now {
                let _ = self.exec(&CommandSpec::new(
                    "systemctl",
                    ["--user", "start", self.app.systemd_unit_name],
                ));
            }
            return Ok(AutostartAction::ManagedElsewhere);
        }
        let unit_path = self.paths.linux_unit_path(&self.app);
        let target = self.linux_start_target(spec);
        let wants_path = self.paths.linux_wants_symlink_path_for(&self.app, target);
        // The link an earlier registration made under the other target, e.g.
        // `default.target.wants` from before the unit was bound to the
        // graphical session: left behind it would start the unit there too.
        let other_wants_path = self.paths.linux_wants_symlink_path_for(&self.app, target.other());
        let unit = render_linux_systemd_unit_for(spec, target)?;

        let existing = fs::read_to_string(&unit_path).ok();
        let wants_present = wants_path.symlink_metadata().is_ok();
        let other_present = other_wants_path.symlink_metadata().is_ok();
        let action = classify(
            before,
            existing.as_deref() == Some(unit.as_str()) && wants_present && !other_present,
        );

        let unit_dir =
            unit_path.parent().ok_or_else(|| anyhow!("systemd unit path has no parent"))?;
        fs::create_dir_all(unit_dir)
            .with_context(|| format!("create {}", unit_dir.display()))
            .map_err(AutostartError::Other)?;
        // Write in place: one unit file, whatever it used to contain. This is
        // the self-healing rewrite — never a second unit under a new name.
        fs::write(&unit_path, &unit)
            .with_context(|| format!("write {}", unit_path.display()))
            .map_err(AutostartError::Other)?;

        let wants_dir = wants_path
            .parent()
            .ok_or_else(|| anyhow!("systemd wants symlink path has no parent"))?;
        fs::create_dir_all(wants_dir)
            .with_context(|| format!("create {}", wants_dir.display()))
            .map_err(AutostartError::Other)?;
        recreate_symlink(&unit_path, &wants_path)
            .with_context(|| format!("link {} -> {}", wants_path.display(), unit_path.display()))
            .map_err(AutostartError::Other)?;
        remove_file_if_exists(&other_wants_path)
            .with_context(|| format!("remove {}", other_wants_path.display()))
            .map_err(AutostartError::Other)?;

        // Best effort, and deliberately so: the symlink above *is* the
        // enablement systemd reads at login. These two only make it take effect
        // in the session that is already running, and a host without a
        // reachable user bus (a container, a non-systemd distro) must still end
        // up enabled for the next login.
        let _ = self.exec(&CommandSpec::new("systemctl", ["--user", "daemon-reload"]));
        if spec.start_now {
            let _ = self.exec(&CommandSpec::new(
                "systemctl",
                ["--user", "start", self.app.systemd_unit_name],
            ));
        }
        Ok(action)
    }

    fn disable_linux(&self, before: &AutostartStatus) -> Result<AutostartAction, AutostartError> {
        if before.managed_by.is_some() {
            return Ok(AutostartAction::ManagedElsewhere);
        }
        let unit_path = self.paths.linux_unit_path(&self.app);
        let wants_paths = [
            LinuxStartTarget::Default,
            LinuxStartTarget::GraphicalSession,
        ]
        .map(|target| self.paths.linux_wants_symlink_path_for(&self.app, target));
        let present =
            unit_path.exists() || wants_paths.iter().any(|path| path.symlink_metadata().is_ok());
        let _ = before;

        let _ = self.exec(&CommandSpec::new(
            "systemctl",
            ["--user", "stop", self.app.systemd_unit_name],
        ));
        for wants_path in &wants_paths {
            remove_file_if_exists(wants_path)
                .with_context(|| format!("remove {}", wants_path.display()))
                .map_err(AutostartError::Other)?;
        }
        remove_file_if_exists(&unit_path)
            .with_context(|| format!("remove {}", unit_path.display()))
            .map_err(AutostartError::Other)?;
        let _ = self.exec(&CommandSpec::new("systemctl", ["--user", "daemon-reload"]));
        Ok(if present {
            AutostartAction::Uninstalled
        } else {
            AutostartAction::AlreadyAbsent
        })
    }

    fn enable_macos(
        &self,
        spec: &AutostartSpec,
        before: &AutostartStatus,
    ) -> Result<AutostartAction, AutostartError> {
        let domain = format!("gui/{}", self.uid);
        if before.managed_by.is_some() {
            if spec.start_now {
                let _ = self.exec(&CommandSpec::new(
                    "launchctl",
                    [
                        "kickstart".to_owned(),
                        format!("{domain}/{}", self.app.app_id),
                    ],
                ));
            }
            return Ok(AutostartAction::ManagedElsewhere);
        }
        let plist_path = self.paths.macos_plist_path(&self.app);
        let plist = render_macos_launchd_plist(spec)?;
        let existing = fs::read_to_string(&plist_path).ok();
        let action = classify(before, existing.as_deref() == Some(plist.as_str()));

        let dir = self.paths.macos_launch_agents_dir();
        fs::create_dir_all(&dir)
            .with_context(|| format!("create {}", dir.display()))
            .map_err(AutostartError::Other)?;
        fs::write(&plist_path, &plist)
            .with_context(|| format!("write {}", plist_path.display()))
            .map_err(AutostartError::Other)?;

        // `bootstrap gui/<uid>` is the per-user domain — no `system` domain, no
        // elevation. Best effort for the same reason as the Linux pair: the
        // plist in ~/Library/LaunchAgents is what launchd loads at the next
        // login regardless.
        let _ = self.exec(&CommandSpec::new(
            "launchctl",
            ["enable".to_owned(), format!("{domain}/{}", self.app.app_id)],
        ));
        if spec.start_now {
            let _ = self.exec(&CommandSpec::new(
                "launchctl",
                [
                    "bootstrap".to_owned(),
                    domain,
                    plist_path.display().to_string(),
                ],
            ));
        }
        Ok(action)
    }

    /// launchd's own answer to "which process is this app's job": the `pid`
    /// that `launchctl print gui/<uid>/<label>` reports, or `None` when the
    /// job is not loaded, not running, or the answer cannot be read.
    ///
    /// The answer comes from launchd, not from anything the job wrote, so a
    /// process that merely claims to be the job is never taken for it
    /// (DMI-AREQ1 decision D6, `specs/Computer-Use/Computer-Use.md`: the
    /// daemon that serves desktop requests is the one launchd started).
    /// Read-only. Meaningful on macOS only; elsewhere it is `None`.
    pub fn macos_job_pid(&self) -> Option<u32> {
        if self.platform != AutostartPlatform::Macos {
            return None;
        }
        let output = self
            .capture(&CommandSpec::new(
                "launchctl",
                [
                    "print".to_owned(),
                    format!("gui/{}/{}", self.uid, self.app.app_id),
                ],
            ))
            .ok()?;
        if !output.success() {
            return None;
        }
        parse_launchctl_print_pid(&output.stdout)
    }

    /// Start this app's LaunchAgent now, through launchd (DMI-AREQ1 decision
    /// D6: on macOS the CLI never starts the daemon as its own child).
    ///
    /// In order:
    ///
    /// 1. **Register if needed.** No registration: `spec` is written, as
    ///    [`Self::enable`] writes it, without starting it from there. An Agent
    ///    Harbor registration that is stale (another program path, another
    ///    argv) is rewritten in place, but only when it names the same daemon
    ///    profile as `spec` ([`daemon_profile_environment`]): starting a
    ///    registration of another profile would start another daemon than the
    ///    one the caller waits for, so that is refused with the path named. An
    ///    installer's registration ([`STARTUP_SERVICE_MANAGER_ENV`]) is the
    ///    installer's and is started as it is. With the app bundle installed,
    ///    what is written names the bundle's daemon binary, whatever program
    ///    `spec` names ([`Self::keep_app_bundle`]).
    /// 2. **Load if needed.** A job launchd does not hold is loaded with
    ///    `launchctl bootstrap gui/<uid> <plist>`; one whose plist was just
    ///    rewritten is unloaded first (`bootout`), because launchd keeps the
    ///    definition it loaded.
    /// 3. **Start.** `launchctl kickstart gui/<uid>/<label>`, which starts a
    ///    job that is not running and leaves a running one alone.
    ///
    /// Every command goes through the engine's runner and its elevation guard
    /// and stays in the per-user `gui/<uid>` domain. A failure of the load or
    /// the start is an error that names the command and launchd's answer;
    /// nothing here starts the program any other way.
    ///
    /// launchctl(1): <https://ss64.com/mac/launchctl.html>;
    /// launchd.plist(5): <https://www.manpagez.com/man/5/launchd.plist/>.
    pub fn macos_start_now(&self, spec: &AutostartSpec) -> Result<(), AutostartError> {
        if self.platform != AutostartPlatform::Macos {
            return Err(AutostartError::Other(anyhow!(
                "a launchd start is available on macOS only (this engine drives {})",
                self.platform.as_str()
            )));
        }
        // A test never loads or starts a job in the real host's launchd
        // domain ([`RealHostGuard`]), as for every other mutation.
        self.guard_real_host("start")?;
        // Never displace the bundle: with the app installed, the registration
        // written or rewritten here names its daemon binary.
        let (kept, _) = self.keep_app_bundle(spec);
        let spec = &kept;
        let status = self.status(spec);
        let mut rewritten = false;
        match (&status.registration, &status.managed_by) {
            (None, _) => {
                self.enable(&spec.clone().with_start_now(false))?;
            }
            (Some(_), Some(_)) => {}
            (Some(path), None) if status.stale => {
                let registered = self.registration_environment().unwrap_or_default();
                if daemon_profile_environment(&registered)
                    != daemon_profile_environment(&spec.environment)
                {
                    return Err(AutostartError::Other(anyhow!(
                        "the LaunchAgent {path} starts the Agent Harbor daemon of another profile \
                         (its AH_HOME and socket settings differ from this command's), so starting \
                         it would not start the daemon this command needs; run `ah server autostart \
                         enable` or `disable` from the profile this command uses to register it for \
                         that profile"
                    )));
                }
                self.enable(&spec.clone().with_start_now(false))?;
                rewritten = true;
            }
            (Some(_), None) => {}
        }

        self.macos_load_and_kickstart(rewritten)
    }

    /// [`Self::macos_start_now`] for a caller that does not know the
    /// registration to write (a process outside the `ah` CLI, which owns the
    /// recipe): the registration on disk is loaded and kickstarted as it is.
    /// With none on disk this is an error that names the command that writes
    /// one; nothing is started any other way.
    pub fn macos_start_registered(&self) -> Result<(), AutostartError> {
        if self.platform != AutostartPlatform::Macos {
            return Err(AutostartError::Other(anyhow!(
                "a launchd start is available on macOS only (this engine drives {})",
                self.platform.as_str()
            )));
        }
        let plist_path = self.paths.macos_plist_path(&self.app);
        if !plist_path.exists() {
            return Err(AutostartError::Other(anyhow!(
                "the Agent Harbor LaunchAgent {} is not registered, and this process cannot \
                 write it; run any `ah` command (or `ah server autostart disable`, which registers \
                 it without turning run at startup on), then try again",
                plist_path.display()
            )));
        }
        self.macos_load_and_kickstart(false)
    }

    /// Load the registered job when launchd does not hold it (reloading one
    /// whose plist was `rewritten`), then kickstart it.
    fn macos_load_and_kickstart(&self, rewritten: bool) -> Result<(), AutostartError> {
        let domain = format!("gui/{}", self.uid);
        let target = format!("{domain}/{}", self.app.app_id);
        let loaded = self
            .capture(&CommandSpec::new(
                "launchctl",
                ["print".to_owned(), target.clone()],
            ))
            .map(|output| output.success())
            .unwrap_or(false);
        if loaded && rewritten {
            // launchd runs the definition it loaded, not the file on disk.
            let _ = self.exec(&CommandSpec::new(
                "launchctl",
                ["bootout".to_owned(), target.clone()],
            ));
        }
        if !loaded || rewritten {
            let plist_path = self.paths.macos_plist_path(&self.app);
            self.exec(&CommandSpec::new(
                "launchctl",
                [
                    "bootstrap".to_owned(),
                    domain,
                    plist_path.display().to_string(),
                ],
            ))
            .context("launchd did not load the Agent Harbor LaunchAgent")
            .map_err(AutostartError::Other)?;
        }
        self.exec(&CommandSpec::new(
            "launchctl",
            ["kickstart".to_owned(), target],
        ))
        .context("launchd did not start the Agent Harbor LaunchAgent")
        .map_err(AutostartError::Other)?;
        Ok(())
    }

    fn disable_macos(&self, before: &AutostartStatus) -> Result<AutostartAction, AutostartError> {
        if before.managed_by.is_some() {
            return Ok(AutostartAction::ManagedElsewhere);
        }
        let plist_path = self.paths.macos_plist_path(&self.app);
        let present = plist_path.exists();
        let _ = before;
        let domain = format!("gui/{}", self.uid);
        let _ = self.exec(&CommandSpec::new(
            "launchctl",
            [
                "bootout".to_owned(),
                format!("{domain}/{}", self.app.app_id),
            ],
        ));
        remove_file_if_exists(&plist_path)
            .with_context(|| format!("remove {}", plist_path.display()))
            .map_err(AutostartError::Other)?;
        Ok(if present {
            AutostartAction::Uninstalled
        } else {
            AutostartAction::AlreadyAbsent
        })
    }

    fn enable_windows(
        &self,
        spec: &AutostartSpec,
        before: &AutostartStatus,
    ) -> Result<AutostartAction, AutostartError> {
        let value = render_windows_run_value(spec)?;
        let already = before.registration.is_some() && !before.stale;
        // `reg add … /f` overwrites the single value in place, so a stale
        // command line becomes the current one rather than a second entry.
        self.exec(&self.windows_install_command(&value))
            .map_err(AutostartError::Other)?;
        Ok(classify(before, already))
    }

    fn disable_windows(&self, before: &AutostartStatus) -> Result<AutostartAction, AutostartError> {
        let present = before.registration.is_some();
        if present {
            self.exec(&self.windows_uninstall_command()).map_err(AutostartError::Other)?;
            Ok(AutostartAction::Uninstalled)
        } else {
            Ok(AutostartAction::AlreadyAbsent)
        }
    }

    pub fn windows_install_command(&self, value: &str) -> CommandSpec {
        CommandSpec::new(
            "reg",
            [
                "add".to_owned(),
                WINDOWS_RUN_KEY_PATH.to_owned(),
                "/v".to_owned(),
                self.app.display_name.to_owned(),
                "/t".to_owned(),
                "REG_SZ".to_owned(),
                "/d".to_owned(),
                value.to_owned(),
                "/f".to_owned(),
            ],
        )
    }

    pub fn windows_uninstall_command(&self) -> CommandSpec {
        CommandSpec::new(
            "reg",
            [
                "delete".to_owned(),
                WINDOWS_RUN_KEY_PATH.to_owned(),
                "/v".to_owned(),
                self.app.display_name.to_owned(),
                "/f".to_owned(),
            ],
        )
    }
}

/// The installer named by a registration's [`STARTUP_SERVICE_MANAGER_ENV`],
/// if it names one.
fn startup_service_manager(environment: &[(String, String)]) -> Option<String> {
    environment
        .iter()
        .find(|(key, _)| key == STARTUP_SERVICE_MANAGER_ENV)
        .map(|(_, value)| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

/// `result: exit-code, exit status 1` and the like, for a note.
fn describe_run(run: &ServiceRun) -> String {
    let mut parts = Vec::new();
    if let Some(state) = &run.state {
        parts.push(format!("state: {state}"));
    }
    if let Some(result) = &run.result {
        parts.push(format!("result: {result}"));
    }
    if let Some(code) = run.last_exit_status {
        parts.push(format!("exit status {code}"));
    }
    parts.join(", ")
}

/// Parse `systemctl --user show --property=LoadState,ActiveState,Result,ExecMainStatus`.
///
/// `None` when none of the properties is present (no user bus, an old
/// systemd), so a supervisor that did not answer is not reported as a run, and
/// when `LoadState` is anything but `loaded`: `systemctl show` answers for a
/// unit it never loaded (`not-found`, a unit file systemd has not read yet)
/// with `ActiveState=inactive` and `Result=success`, which would read as a
/// clean last run that never happened.
/// An `ExecMainStatus` of 0 with no process ever started is still reported:
/// `Result` and `ActiveState` are what decide `failed`.
pub fn parse_systemctl_show_run(stdout: &str) -> Option<ServiceRun> {
    let mut load_state = None;
    let mut state = None;
    let mut result = None;
    let mut last_exit_status = None;
    for line in stdout.lines() {
        let Some((key, value)) = line.trim().split_once('=') else {
            continue;
        };
        let value = value.trim();
        if value.is_empty() {
            continue;
        }
        match key {
            "LoadState" => load_state = Some(value.to_owned()),
            "ActiveState" => state = Some(value.to_owned()),
            "Result" => result = Some(value.to_owned()),
            "ExecMainStatus" => last_exit_status = value.parse::<i32>().ok(),
            _ => {}
        }
    }
    if load_state.as_deref().is_some_and(|load_state| load_state != "loaded") {
        return None;
    }
    if state.is_none() && result.is_none() && last_exit_status.is_none() {
        return None;
    }
    let failed = state.as_deref() == Some("failed")
        || result.as_deref().is_some_and(|result| result != "success");
    Some(ServiceRun {
        state,
        result,
        last_exit_status,
        failed,
    })
}

/// The `last exit code = N` line of `launchctl print gui/<uid>/<label>`:
/// `0`, `1`, or `78: EX_CONFIG` (launchd appends the sysexits(3) name). `None`
/// for `(never exited)` and when the line is absent.
///
/// Scans every line: `launchctl print` emits about a hundred and this one is in
/// the middle, so a parser that stopped at the first unrecognised line would
/// read every finished job as "not finished yet".
pub fn parse_launchctl_last_exit_code(printed: &str) -> Option<i32> {
    for line in printed.lines() {
        let Some(rest) = line.trim().strip_prefix("last exit code = ") else {
            continue;
        };
        // `(never exited)` is what launchd prints for a job that has not run
        // yet — explicitly not a status.
        if rest.starts_with("(never") {
            return None;
        }
        return rest
            .split(|c: char| !c.is_ascii_digit() && c != '-')
            .find(|s| !s.is_empty())
            .and_then(|s| s.parse::<i32>().ok());
    }
    None
}

/// Parse `launchctl print gui/<uid>/<label>` for the job's `state`, `last exit
/// code` and `last terminating signal`. launchctl(1) documents `print` as
/// human-readable and unstable, so only these well-known lines are read and
/// anything else is ignored.
///
/// A last exit code that is 0 or one of `success_exit_statuses` is not a
/// failure: launchd has no notion of "success statuses", the registration
/// does. A `last terminating signal` line means the job was killed by a signal
/// (launchd prints it instead of an exit code), which is a failure.
pub fn parse_launchctl_print_run(
    stdout: &str,
    success_exit_statuses: &[i32],
) -> Option<ServiceRun> {
    let mut state = None;
    let mut signal = None;
    for line in stdout.lines() {
        let Some((key, value)) = line.trim().split_once(" = ") else {
            continue;
        };
        match key.trim() {
            "state" if state.is_none() => state = Some(value.trim().to_owned()),
            "last terminating signal" => signal = Some(value.trim().to_owned()),
            _ => {}
        }
    }
    let last_exit_status = parse_launchctl_last_exit_code(stdout);
    if state.is_none() && last_exit_status.is_none() && signal.is_none() {
        return None;
    }
    let failed = signal.is_some()
        || last_exit_status.is_some_and(|code| code != 0 && !success_exit_statuses.contains(&code));
    Some(ServiceRun {
        state,
        result: signal.map(|signal| format!("signal: {signal}")),
        last_exit_status,
        failed,
    })
}

/// Whether the Agent Harbor daemon is started through launchd (DMI-AREQ1
/// decision D6): on macOS, outside the test harness (`NEXTEST`,
/// `AH_TEST_HARNESS`), so no test process reaches the user's launchd domain.
/// The rule every daemon start consults (`ah_server::launchd_start`, and the
/// refusal of [`crate::server_lifecycle`]'s direct spawn).
pub fn launchd_route_applies(macos: bool, under_test_harness: bool) -> bool {
    macos && !under_test_harness
}

/// [`launchd_route_applies`] for this process.
pub fn launchd_route_applies_here() -> bool {
    launchd_route_applies(
        cfg!(target_os = "macos"),
        ah_domain_types::test_harness::under_test_harness(),
    )
}

/// The `pid = <n>` line of `launchctl print gui/<uid>/<label>`: the process
/// launchd runs for the job, absent when the job is loaded but not running.
/// Like [`parse_launchctl_print_run`] this reads one well-known line of a
/// human-readable output and ignores the rest; a nested block is never read,
/// because only the first `pid` line is taken and the job's own comes first.
pub fn parse_launchctl_print_pid(stdout: &str) -> Option<u32> {
    stdout.lines().find_map(|line| {
        let (key, value) = line.trim().split_once(" = ")?;
        (key.trim() == "pid").then(|| value.trim().parse::<u32>().ok()).flatten()
    })
}

/// `Installed` when nothing was there, `Unchanged` when it was already right,
/// `Rewritten` when it was there and wrong.
fn classify(before: &AutostartStatus, already_correct: bool) -> AutostartAction {
    if before.registration.is_none() {
        AutostartAction::Installed
    } else if already_correct {
        AutostartAction::Unchanged
    } else {
        AutostartAction::Rewritten
    }
}

fn enabled_if(value: bool) -> AutostartState {
    if value {
        AutostartState::Enabled
    } else {
        AutostartState::Disabled
    }
}

fn argv_matches(desired: &AutostartSpec, found: &[String]) -> bool {
    desired.argv().map(|want| want == found).unwrap_or(false)
}

fn registration_matches(
    desired: &AutostartSpec,
    found_argv: &[String],
    found_env: &[(String, String)],
) -> bool {
    argv_matches(desired, found_argv) && desired.environment == found_env
}

fn current_uid() -> u32 {
    #[cfg(unix)]
    {
        // SAFETY: `getuid(2)` takes no arguments and cannot fail.
        unsafe { libc::getuid() }
    }
    #[cfg(not(unix))]
    {
        0
    }
}

// =============================================================================
// Escaping / quoting helpers
// =============================================================================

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

/// Quote one `ExecStart=` word per systemd.service(5) §Command lines.
fn systemd_quote_exec_arg(arg: &str) -> anyhow::Result<String> {
    if arg.is_empty() || arg.contains('\0') || arg.contains('\n') {
        return Err(anyhow!("invalid word for systemd ExecStart: {arg:?}"));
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

/// A `ConditionFileIsExecutable=` value. systemd takes the rest of the line as the
/// path, unquoted, and expands `%` specifiers in it, so `%` is doubled; a path
/// must be absolute and a newline cannot be written at all.
///
/// The unit-file parser strips trailing whitespace from the value and joins a
/// line that ends in `\` with the next one, and systemd ignores (with only a
/// warning) a condition path that is not normalized, such as one with a `..`
/// component, so the unit would start without the condition. Those paths
/// cannot be written faithfully and are refused.
/// <https://www.freedesktop.org/software/systemd/man/latest/systemd.syntax.html>
fn systemd_condition_path(path: &Path) -> anyhow::Result<String> {
    let value = path.to_str().ok_or_else(|| {
        anyhow!(
            "ConditionFileIsExecutable path is not valid UTF-8: {}",
            path.display()
        )
    })?;
    let not_normalized = path.components().any(|component| component == Component::ParentDir);
    if !path.is_absolute()
        || value.contains(['\0', '\n', '\r'])
        || value.ends_with([' ', '\t', '\\'])
        || not_normalized
    {
        return Err(anyhow!(
            "invalid path for systemd ConditionFileIsExecutable: {value:?}"
        ));
    }
    // A leading `!` or `|` would change the condition's meaning; an absolute
    // path cannot start with either.
    Ok(value.replace('%', "%%"))
}

/// Inverse of [`systemd_quote_exec_arg`] over a whole `ExecStart=` value.
fn systemd_split_exec(line: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut started = false;
    let mut chars = line.trim().chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '"' => {
                in_quotes = !in_quotes;
                started = true;
            }
            '\\' => match chars.next() {
                Some('"') => current.push('"'),
                Some('\\') => current.push('\\'),
                Some(other) => {
                    current.push('\\');
                    current.push(other);
                }
                None => current.push('\\'),
            },
            '%' if chars.peek() == Some(&'%') => {
                chars.next();
                current.push('%');
            }
            '$' if chars.peek() == Some(&'$') => {
                chars.next();
                current.push('$');
            }
            c if c.is_whitespace() && !in_quotes => {
                if started || !current.is_empty() {
                    words.push(std::mem::take(&mut current));
                    started = false;
                }
            }
            c => {
                current.push(c);
                started = true;
            }
        }
    }
    if started || !current.is_empty() {
        words.push(current);
    }
    words
}

/// Escape one half of a systemd `Environment="K=V"` assignment.
///
/// systemd.exec(5) `Environment=`: the value is quoted with C-style escapes,
/// `%` specifiers are expanded, and "variable expansion is not performed
/// inside the strings and the `$` character has no special meaning". So `"`
/// and `\` are escaped and `%` is doubled, and `$` is written as it is
/// (unlike in `ExecStart=`, which does expand `$VAR`).
/// <https://www.freedesktop.org/software/systemd/man/latest/systemd.exec.html#Environment=>
fn systemd_escape_env(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '"' => escaped.push_str("\\\""),
            '\\' => escaped.push_str("\\\\"),
            '%' => escaped.push_str("%%"),
            _ => escaped.push(ch),
        }
    }
    escaped
}

fn systemd_unescape_env(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => match chars.next() {
                Some('"') => out.push('"'),
                Some('\\') => out.push('\\'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            },
            '%' if chars.peek() == Some(&'%') => {
                chars.next();
                out.push('%');
            }
            // `$$` stays `$$`: that is what systemd passes on, so a unit
            // written by the earlier escaping, which doubled `$`, reads back
            // as different from the desired value and is rewritten.
            c => out.push(c),
        }
    }
    out
}

/// Quote one word for a Windows command line (MSDN `CommandLineToArgvW` rules,
/// simplified to the cases a program path and its flags can produce).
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

/// Inverse of [`quote_windows_command_arg`] over a whole command line.
fn split_windows_command(value: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut started = false;
    let mut chars = value.trim().chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '"' => {
                in_quotes = !in_quotes;
                started = true;
            }
            '\\' if chars.peek() == Some(&'"') => {
                chars.next();
                current.push('"');
                started = true;
            }
            c if c.is_whitespace() && !in_quotes => {
                if started || !current.is_empty() {
                    words.push(std::mem::take(&mut current));
                    started = false;
                }
            }
            c => {
                current.push(c);
                started = true;
            }
        }
    }
    if started || !current.is_empty() {
        words.push(current);
    }
    words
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

fn xml_unescape(value: &str) -> String {
    value
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

/// The text between `<array>` and `</array>` following `<key>name</key>`.
fn plist_array_after_key<'a>(plist: &'a str, name: &str) -> Option<&'a str> {
    plist_block_after_key(plist, name, "<array>", "</array>")
}

/// The text between `<dict>` and `</dict>` following `<key>name</key>`.
fn plist_dict_after_key<'a>(plist: &'a str, name: &str) -> Option<&'a str> {
    plist_block_after_key(plist, name, "<dict>", "</dict>")
}

fn plist_block_after_key<'a>(
    plist: &'a str,
    name: &str,
    open: &str,
    close: &str,
) -> Option<&'a str> {
    let key = format!("<key>{name}</key>");
    let after = &plist[plist.find(&key)? + key.len()..];
    let start = after.find(open)? + open.len();
    let end = after[start..].find(close)? + start;
    Some(&after[start..end])
}

fn plist_strings(block: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = block;
    while let Some(start) = rest.find("<string>") {
        let after = &rest[start + "<string>".len()..];
        let Some(end) = after.find("</string>") else {
            break;
        };
        out.push(xml_unescape(&after[..end]));
        rest = &after[end + "</string>".len()..];
    }
    out
}

/// Whether the plist asks launchd to start the job at load.
///
/// A plist without `RunAtLoad` is present but inert — a real state a user can
/// reach by hand-editing, and one `status` must not report as `enabled`.
fn plist_run_at_load(plist: &str) -> bool {
    let key = "<key>RunAtLoad</key>";
    let Some(index) = plist.find(key) else {
        return false;
    };
    let after = plist[index + key.len()..].trim_start();
    after.starts_with("<true/>") || after.starts_with("<true />")
}
