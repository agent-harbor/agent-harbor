// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Global shortcut registration that degrades instead of ending the process
//! (specs/Slint-Tier1-Launcher-PRD.md, "Platform hotkey diagnostics").
//!
//! A shortcut that cannot be registered becomes a [`ShortcutFailure`]: a typed
//! diagnostic naming the shortcut and the reason. The other shortcuts stay
//! registered, the failures go to the tray model (which lists each one as a
//! disabled menu item) and to the diagnostic sink, and the caller carries on.
//!
//! The OS registrar sits behind [`HotKeyRegistrar`] so that a registrar that
//! conflicts, is denied, or does not exist can be injected.

use std::sync::mpsc;

use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState, hotkey::HotKey};

use crate::{
    LauncherMode,
    fleet_popup::anchor::TrayAnchor,
    tray::{TrayAction, TrayUpdate},
};

/// The launcher's global shortcuts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ShortcutKind {
    Coding,
    WebChat,
    HoldToTalk,
    /// `AH_BACKGROUND_POPUP_HOTKEY`, which toggles the Fleet popup.
    FleetPopup,
}

impl ShortcutKind {
    /// How the shortcut is named in the menu and in diagnostics.
    pub fn label(self) -> &'static str {
        match self {
            Self::Coding => "coding task",
            Self::WebChat => "web chat",
            Self::HoldToTalk => "hold-to-talk",
            Self::FleetPopup => "Fleet popup",
        }
    }
}

/// Why a shortcut could not be registered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShortcutFailureKind {
    /// Another application, or another instance, already owns the shortcut.
    Conflict,
    /// The OS refused the registration for lack of permission.
    PermissionDenied,
    /// Any other registration failure; the detail carries the OS message.
    Other,
}

/// What a registrar reports for one refused registration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegistrarError {
    pub kind: ShortcutFailureKind,
    /// The OS or library message.
    pub detail: String,
}

impl RegistrarError {
    pub fn new(kind: ShortcutFailureKind, detail: impl Into<String>) -> Self {
        Self {
            kind,
            detail: detail.into(),
        }
    }
}

impl From<&global_hotkey::Error> for RegistrarError {
    fn from(err: &global_hotkey::Error) -> Self {
        use global_hotkey::Error;
        let kind = match err {
            Error::AlreadyRegistered(_) => ShortcutFailureKind::Conflict,
            Error::OsError(io) if io.kind() == std::io::ErrorKind::PermissionDenied => {
                ShortcutFailureKind::PermissionDenied
            }
            other => {
                let text = other.to_string().to_lowercase();
                if text.contains("permission") || text.contains("not permitted") {
                    ShortcutFailureKind::PermissionDenied
                } else {
                    ShortcutFailureKind::Other
                }
            }
        };
        Self::new(kind, err.to_string())
    }
}

/// The OS registration boundary.
pub trait HotKeyRegistrar {
    fn register(&self, hotkey: HotKey) -> Result<(), RegistrarError>;
    fn unregister(&self, hotkey: HotKey);
}

impl HotKeyRegistrar for GlobalHotKeyManager {
    fn register(&self, hotkey: HotKey) -> Result<(), RegistrarError> {
        GlobalHotKeyManager::register(self, hotkey).map_err(|err| RegistrarError::from(&err))
    }

    fn unregister(&self, hotkey: HotKey) {
        let _ = GlobalHotKeyManager::unregister(self, hotkey);
    }
}

/// Stands in for the registrar when the OS hotkey manager could not be
/// created: every shortcut fails with that reason.
pub struct UnavailableRegistrar {
    pub reason: String,
}

impl HotKeyRegistrar for UnavailableRegistrar {
    fn register(&self, _hotkey: HotKey) -> Result<(), RegistrarError> {
        let kind =
            RegistrarError::from(&global_hotkey::Error::FailedToRegister(self.reason.clone())).kind;
        Err(RegistrarError::new(kind, self.reason.clone()))
    }

    fn unregister(&self, _hotkey: HotKey) {}
}

/// The configuration key that switches the global shortcuts as a whole
/// (`ah_core::resident::ResidentMode::QuickLaunchShortcuts`).
pub const QUICK_LAUNCH_SHORTCUTS_KEY: &str = "background.quick-launch-shortcuts";

/// Whether the merged configuration leaves quick-launch shortcuts on. An unset
/// key means on: the mode is on by default
/// ([`ah_core::resident::ResidentMode::default_enabled`]).
pub fn quick_launch_from(json: &serde_json::Value) -> bool {
    let pointer = format!("/{}", QUICK_LAUNCH_SHORTCUTS_KEY.replace('.', "/"));
    json.pointer(&pointer).and_then(serde_json::Value::as_bool).unwrap_or(true)
}

/// Read the quick-launch setting from the user's configuration. A
/// configuration that cannot be read leaves the default (on) and says so.
pub fn read_quick_launch() -> bool {
    let paths = config_core::paths::discover_paths(None);
    match config_core::load_all(&paths, None) {
        Ok(resolved) => quick_launch_from(&resolved.json),
        Err(err) => {
            let mut stderr = std::io::stderr();
            let _ = std::io::Write::write_fmt(
                &mut stderr,
                format_args!(
                    "ah-background could not read {QUICK_LAUNCH_SHORTCUTS_KEY}: {err:#}; \
                     leaving the shortcuts on\n"
                ),
            );
            true
        }
    }
}

/// The shortcuts to register at startup: all of `all` when quick-launch is
/// on, none when it is off. Off is a supported configuration: the launcher
/// stays reachable from the tray menu and `ah server show-launcher`.
pub fn requested_shortcuts(
    quick_launch: bool,
    all: Vec<(ShortcutKind, HotKey)>,
) -> Vec<(ShortcutKind, HotKey)> {
    if quick_launch { all } else { Vec::new() }
}

/// The optional global shortcut that toggles the Fleet popup
/// (specs/Fleet-Balance/Fleet-Popup.md § Opening and closing). Unset by
/// default: nothing is registered.
pub const POPUP_HOTKEY_ENV_VAR: &str = "AH_BACKGROUND_POPUP_HOTKEY";

/// The popup hotkey from the variable's value: `Ok(None)` when it is unset
/// or blank, `Err` with the diagnostic when it does not parse (then nothing
/// is registered and the process carries on).
pub fn parse_popup_hotkey(value: Option<&str>) -> Result<Option<HotKey>, String> {
    let Some(value) = value.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    value.parse::<HotKey>().map(Some).map_err(|err| {
        format!(
            "ah-background: {POPUP_HOTKEY_ENV_VAR}={value} is not a shortcut ({err}); \
             the Fleet popup has no global shortcut"
        )
    })
}

/// The startup shortcuts plus the popup hotkey when one is configured. It is
/// opt-in on its own, so it is added whether or not quick-launch is on.
pub fn with_popup_hotkey(
    mut requested: Vec<(ShortcutKind, HotKey)>,
    popup: Option<HotKey>,
) -> Vec<(ShortcutKind, HotKey)> {
    requested.extend(popup.map(|hotkey| (ShortcutKind::FleetPopup, hotkey)));
    requested
}

/// Whether a global-hotkey event is the popup hotkey being pressed (a
/// release does nothing: one press, one toggle).
pub fn popup_hotkey_activates(popup: Option<HotKey>, event_id: u32, state: HotKeyState) -> bool {
    state == HotKeyState::Pressed && popup.is_some_and(|popup| popup.id() == event_id)
}

/// What a global shortcut asks the process to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShortcutCommand {
    /// The coding-task or web-chat shortcut was pressed: open the launcher.
    OpenLauncher(LauncherMode),
    /// The hold-to-talk shortcut went down (`true`) or up (`false`).
    HoldToTalk(bool),
    /// The Fleet popup's shortcut was pressed: the tray action that toggles
    /// the popup, as a click on the icon does.
    Popup(TrayAction),
}

/// The global shortcuts the process registers at start, and what each of
/// their events means. Both the OS hotkey manager (global-hotkey) and the
/// Wayland portal path of `lib.rs` are wired from this one value.
///
/// - The launcher's shortcuts, only when quick-launch is on
///   (specs/Slint-Tier1-Launcher-PRD.md, "Quick-launch mode").
/// - The Fleet popup's, read from [`POPUP_HOTKEY_ENV_VAR`] and opt-in on its
///   own, so quick-launch does not gate it
///   (specs/Fleet-Balance/Fleet-Popup.md § Opening and closing).
#[derive(Debug, Clone, Default)]
pub struct StartupShortcuts {
    requested: Vec<(ShortcutKind, HotKey)>,
}

impl StartupShortcuts {
    /// `env` reads an environment variable (`std::env::var` in the process);
    /// `diagnostics` receives the line for an invalid popup hotkey and the
    /// note that quick-launch is off.
    pub fn new(
        quick_launch: bool,
        launcher: Vec<(ShortcutKind, HotKey)>,
        env: &dyn Fn(&str) -> Option<String>,
        diagnostics: &mut dyn FnMut(String),
    ) -> Self {
        let requested = requested_shortcuts(quick_launch, launcher);
        if requested.is_empty() {
            diagnostics(format!(
                "ah-background: {QUICK_LAUNCH_SHORTCUTS_KEY} is off; no launcher shortcuts are \
                 registered (the tray and `ah server show-launcher` still open the launcher)"
            ));
        }
        let popup =
            parse_popup_hotkey(env(POPUP_HOTKEY_ENV_VAR).as_deref()).unwrap_or_else(|diagnostic| {
                diagnostics(diagnostic);
                None
            });
        Self {
            requested: with_popup_hotkey(requested, popup),
        }
    }

    /// The shortcuts to register, in order.
    pub fn requested(&self) -> &[(ShortcutKind, HotKey)] {
        &self.requested
    }

    /// Registers every requested shortcut (see [`register_startup_shortcuts`]).
    pub fn register(
        &self,
        registrar: &dyn HotKeyRegistrar,
        tray_updates: &mpsc::Sender<TrayUpdate>,
        diagnostics: &mut dyn FnMut(String),
    ) -> ShortcutRegistration {
        register_startup_shortcuts(registrar, &self.requested, tray_updates, diagnostics)
    }

    fn hotkey(&self, kind: ShortcutKind) -> Option<HotKey> {
        self.requested.iter().find(|(have, _)| *have == kind).map(|(_, hotkey)| *hotkey)
    }

    /// What a global-hotkey event asks for; `None` for an event that is not
    /// one of these shortcuts, and for the release of a shortcut that acts on
    /// the press.
    pub fn command_for(&self, event: GlobalHotKeyEvent) -> Option<ShortcutCommand> {
        if popup_hotkey_activates(self.hotkey(ShortcutKind::FleetPopup), event.id, event.state) {
            return Some(ShortcutCommand::Popup(TrayAction::TogglePopup(
                TrayAnchor::default(),
            )));
        }
        let is = |kind| self.hotkey(kind).is_some_and(|hotkey| hotkey.id() == event.id);
        if is(ShortcutKind::HoldToTalk) {
            return Some(ShortcutCommand::HoldToTalk(
                event.state == HotKeyState::Pressed,
            ));
        }
        if event.state != HotKeyState::Pressed {
            return None;
        }
        if is(ShortcutKind::Coding) {
            Some(ShortcutCommand::OpenLauncher(LauncherMode::CodingTask))
        } else if is(ShortcutKind::WebChat) {
            Some(ShortcutCommand::OpenLauncher(LauncherMode::WebChat))
        } else {
            None
        }
    }
}

/// The XDG desktop portal's id and description of each shortcut
/// ([`portal_shortcut_command`] maps the ids back).
#[cfg(target_os = "linux")]
pub fn portal_shortcut(kind: ShortcutKind) -> (&'static str, &'static str) {
    match kind {
        ShortcutKind::Coding => ("coding", "Open Agent Harbor coding task launcher"),
        ShortcutKind::WebChat => ("chat", "Open Agent Harbor web chat launcher"),
        ShortcutKind::HoldToTalk => ("hold-to-talk", "Hold to send Agent Harbor voice message"),
        ShortcutKind::FleetPopup => ("fleet-popup", "Show or hide the Agent Harbor Fleet popup"),
    }
}

/// What a portal shortcut's activation (`true`) or deactivation (`false`)
/// asks for.
#[cfg(target_os = "linux")]
pub fn portal_shortcut_command(shortcut_id: &str, activated: bool) -> Option<ShortcutCommand> {
    match (shortcut_id, activated) {
        ("fleet-popup", true) => Some(ShortcutCommand::Popup(TrayAction::TogglePopup(
            TrayAnchor::default(),
        ))),
        ("coding", true) => Some(ShortcutCommand::OpenLauncher(LauncherMode::CodingTask)),
        ("chat", true) => Some(ShortcutCommand::OpenLauncher(LauncherMode::WebChat)),
        ("hold-to-talk", pressed) => Some(ShortcutCommand::HoldToTalk(pressed)),
        _ => None,
    }
}

/// One shortcut that is not registered, with the reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShortcutFailure {
    pub shortcut: ShortcutKind,
    /// The shortcut as configured, e.g. `shift+super+Space`.
    pub hotkey: String,
    pub kind: ShortcutFailureKind,
    pub detail: String,
}

impl ShortcutFailure {
    /// The reason in words, for the menu and the diagnostic.
    pub fn reason(&self) -> String {
        match self.kind {
            ShortcutFailureKind::Conflict => format!(
                "the shortcut is already in use by another application ({})",
                self.detail
            ),
            ShortcutFailureKind::PermissionDenied => {
                format!("permission denied ({})", self.detail)
            }
            ShortcutFailureKind::Other => self.detail.clone(),
        }
    }

    /// The line written to the diagnostic stream.
    pub fn diagnostic(&self) -> String {
        format!(
            "ah-background could not register the {} shortcut {}: {}",
            self.shortcut.label(),
            self.hotkey,
            self.reason()
        )
    }

    /// The disabled menu item's text.
    pub fn menu_label(&self) -> String {
        format!(
            "Shortcut unavailable: {} ({}), {}",
            self.shortcut.label(),
            self.hotkey,
            self.reason()
        )
    }
}

/// The outcome of registering the launcher's shortcuts.
#[derive(Debug, Clone, Default)]
pub struct ShortcutRegistration {
    /// The shortcuts that are registered.
    pub registered: Vec<(ShortcutKind, HotKey)>,
    /// The shortcuts that are not, in request order.
    pub failures: Vec<ShortcutFailure>,
}

/// Register every requested shortcut. A refused one is recorded and the
/// rest are still attempted; nothing here ends the process. Each failure is
/// written to `diagnostics` and, when there are failures, sent to the tray
/// as one [`TrayUpdate::ShortcutFailures`] so the menu lists them.
pub fn register_startup_shortcuts(
    registrar: &dyn HotKeyRegistrar,
    requested: &[(ShortcutKind, HotKey)],
    tray_updates: &mpsc::Sender<TrayUpdate>,
    diagnostics: &mut dyn FnMut(String),
) -> ShortcutRegistration {
    let mut outcome = ShortcutRegistration::default();
    for (shortcut, hotkey) in requested {
        match registrar.register(*hotkey) {
            Ok(()) => outcome.registered.push((*shortcut, *hotkey)),
            Err(err) => {
                let failure = ShortcutFailure {
                    shortcut: *shortcut,
                    hotkey: hotkey.to_string(),
                    kind: err.kind,
                    detail: err.detail,
                };
                diagnostics(failure.diagnostic());
                outcome.failures.push(failure);
            }
        }
    }
    if !outcome.failures.is_empty() {
        let _ = tray_updates.send(TrayUpdate::ShortcutFailures(outcome.failures.clone()));
    }
    outcome
}
