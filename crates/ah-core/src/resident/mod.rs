// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Resident modes — the switches over software the installer already put on the
//! machine.
//!
//! Agent Harbor's background process is **not** something onboarding installs.
//! The service artifacts are laid down once, by the installer or the OS package,
//! using the privileges that step already has. What the CLI, the TUI and the GUI
//! toggle afterwards is *which modes of that already-installed software are
//! live* — a per-user login registration and a couple of configuration keys,
//! none of which prompts for a password.
//!
//! This module is the single shared surface all three front-ends talk to. The
//! shapes are normative in `specs/Public/User-Onboarding.md`
//! (`ResidentModes` / `ModeStatus` / `ModeUnavailable`) and the model is
//! normative in `specs/Public/Auto-Daemonization.md` §_Resident modes_.
//!
//! Two rules the type system is doing real work to keep:
//!
//! * **Unavailable is not hidden.** [`ModeStatus::unavailable_reason`] exists so
//!   a front-end can render the control in its *disabled* form with the reason
//!   attached, rather than omitting it and leaving the capability
//!   undiscoverable.
//! * **Off is a supported configuration.** There is no `Degraded` state and no
//!   error variant for "the user turned it off". Nothing in the product may
//!   treat both-modes-off as something to nag about.

pub mod autostart;
pub mod launcher_control;
pub mod start_at_startup;

use serde::{Deserialize, Serialize};

pub use autostart::{
    AUTOSTART_ENV_DENYLIST, AUTOSTART_HEALABLE_ENV, AutostartAction, AutostartApp, AutostartEngine,
    AutostartError, AutostartOutcome, AutostartPaths, AutostartPlatform, AutostartSpec,
    AutostartState, AutostartStatus, BACKGROUND_APP, CommandOutput, CommandRunner, CommandSpec,
    DAEMON_APP, DAEMON_IDENTITY_ENV, DAEMON_PROFILE_ENV, LINUX_SYSTEM_USER_UNIT_DIRS, LingerState,
    RealHostGuard, STARTUP_SERVICE_MANAGER_ENV, SYSTEM_COMMAND_RUNNER, ServiceRun, StartScope,
    SystemCommandRunner, WINDOWS_RUN_KEY_PATH, daemon_identity_environment,
    daemon_identity_environment_from, daemon_profile_environment, elevation_reason,
    launchd_route_applies, launchd_route_applies_here, render_linux_systemd_unit,
    render_macos_launchd_plist, render_windows_run_value,
};

/// The four user-facing resident modes.
///
/// Onboarding only asks about the first two; the other two are real modes with
/// their own surfaces (the Tier-1 launcher's settings) and belong here so that
/// "report every mode" has one definition rather than one per caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResidentMode {
    /// "Start Agent Harbor automatically when this computer starts."
    Autostart,
    /// "Let me start tasks on this computer from anywhere."
    AcceptRemoteTasks,
    /// Global hotkeys for the coding-task and web-chat launchers.
    QuickLaunchShortcuts,
    /// Leader-keyword listening. Off by default, explicit opt-in.
    AlwaysOnVoice,
}

impl ResidentMode {
    pub const ALL: [ResidentMode; 4] = [
        ResidentMode::Autostart,
        ResidentMode::AcceptRemoteTasks,
        ResidentMode::QuickLaunchShortcuts,
        ResidentMode::AlwaysOnVoice,
    ];

    /// The wire name, matching the `ResidentModes` field names.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Autostart => "autostart",
            Self::AcceptRemoteTasks => "accept_remote_tasks",
            Self::QuickLaunchShortcuts => "quick_launch_shortcuts",
            Self::AlwaysOnVoice => "always_on_voice",
        }
    }

    /// The configuration key that records the user's *intent* for this mode.
    ///
    /// Intent and effect are deliberately different things: for `Autostart` the
    /// platform supervisor's registration is the source of truth for whether the
    /// mode is in effect, and for `AcceptRemoteTasks` the live enrollment is.
    /// The key is what a fresh daemon start reads to know what the user asked
    /// for.
    pub fn config_key(self) -> &'static str {
        match self {
            Self::Autostart => "daemon.autostart",
            Self::AcceptRemoteTasks => "daemon.accept-remote-tasks",
            Self::QuickLaunchShortcuts => "background.quick-launch-shortcuts",
            Self::AlwaysOnVoice => "background.always-on-voice",
        }
    }

    /// Whether the mode is on by default once onboarding has run.
    ///
    /// `AlwaysOnVoice` is the one explicit opt-in: it has a standing footprint
    /// cost (Auto-Daemonization.md §_The mode matrix_).
    pub fn default_enabled(self) -> bool {
        !matches!(self, Self::AlwaysOnVoice)
    }
}

/// Why a mode cannot be switched right now.
///
/// Rendered as the disabled-state explanation, never as a reason to hide the
/// control.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", tag = "kind")]
pub enum ModeUnavailable {
    /// No non-elevating per-user mechanism exists on this platform.
    UnsupportedPlatform,
    /// This build ships nothing to activate for this mode.
    Unmanaged,
    /// Requires a platform session that does not exist yet.
    NotSignedIn,
    /// Tenant policy withholds the capability (e.g. `executor.self_enroll`).
    PolicyDenied { detail: String },
}

impl ModeUnavailable {
    /// The short string a checkbox renders next to its disabled control.
    ///
    /// These are the exact strings User-Onboarding.md names for the two cases it
    /// specifies; keeping them here rather than in each front-end is what stops
    /// the TUI and the GUI from disagreeing about the same state.
    pub fn message(&self) -> String {
        match self {
            Self::UnsupportedPlatform => "Not available on this system".to_owned(),
            Self::Unmanaged => "Not available in this installation".to_owned(),
            Self::NotSignedIn => "Sign in to enable".to_owned(),
            Self::PolicyDenied { detail } => detail.clone(),
        }
    }
}

/// The state and availability of one mode.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModeStatus {
    /// Whether the mode is in effect right now — observed, not remembered.
    pub enabled: bool,
    /// `None` means the mode can be switched.
    #[serde(default)]
    pub unavailable_reason: Option<ModeUnavailable>,
    /// For [`ResidentMode::Autostart`], the login registration the platform
    /// supervisor holds (LaunchAgent plist / systemd user unit / Run key).
    /// `None` for every other mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registration: Option<String>,
}

impl ModeStatus {
    pub fn enabled(enabled: bool) -> Self {
        Self {
            enabled,
            unavailable_reason: None,
            registration: None,
        }
    }

    pub fn unavailable(reason: ModeUnavailable) -> Self {
        Self {
            enabled: false,
            unavailable_reason: Some(reason),
            registration: None,
        }
    }

    #[must_use]
    pub fn with_registration(mut self, registration: Option<String>) -> Self {
        self.registration = registration;
        self
    }

    /// Whether a front-end may offer this control in its interactive form.
    pub fn available(&self) -> bool {
        self.unavailable_reason.is_none()
    }
}

/// Every resident mode's resolved state.
///
/// `POST /api/onboard/modes` answers with this rather than echoing the request,
/// so a partially-applied change is visible rather than assumed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResidentModes {
    pub autostart: ModeStatus,
    pub accept_remote_tasks: ModeStatus,
    pub quick_launch_shortcuts: ModeStatus,
    pub always_on_voice: ModeStatus,
}

impl ResidentModes {
    pub fn get(&self, mode: ResidentMode) -> &ModeStatus {
        match mode {
            ResidentMode::Autostart => &self.autostart,
            ResidentMode::AcceptRemoteTasks => &self.accept_remote_tasks,
            ResidentMode::QuickLaunchShortcuts => &self.quick_launch_shortcuts,
            ResidentMode::AlwaysOnVoice => &self.always_on_voice,
        }
    }

    pub fn set(&mut self, mode: ResidentMode, status: ModeStatus) {
        match mode {
            ResidentMode::Autostart => self.autostart = status,
            ResidentMode::AcceptRemoteTasks => self.accept_remote_tasks = status,
            ResidentMode::QuickLaunchShortcuts => self.quick_launch_shortcuts = status,
            ResidentMode::AlwaysOnVoice => self.always_on_voice = status,
        }
    }

    /// Whether the onboarding run-modes step has anything to ask about.
    ///
    /// The step is skipped only when **both** of its checkboxes would be
    /// unavailable — never because one of them is.
    pub fn onboarding_step_has_a_question(&self) -> bool {
        self.autostart.available() || self.accept_remote_tasks.available()
    }
}

/// Translate an autostart status into the shared [`ModeStatus`] shape.
///
/// One conversion, used by the CLI, the TUI and the REST surface alike: a second
/// copy is a second opinion about whether `unmanaged` renders as available.
impl From<&AutostartStatus> for ModeStatus {
    fn from(status: &AutostartStatus) -> Self {
        let unavailable_reason = match status.state {
            AutostartState::Unsupported => Some(ModeUnavailable::UnsupportedPlatform),
            AutostartState::Unmanaged => Some(ModeUnavailable::Unmanaged),
            AutostartState::Enabled | AutostartState::Disabled => None,
        };
        Self {
            enabled: status.state == AutostartState::Enabled,
            unavailable_reason,
            registration: status.registration.clone(),
        }
    }
}
