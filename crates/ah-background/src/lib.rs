// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tier-1 launcher control logic and Slint shell.
//!
//! M12 intentionally starts with the empty launcher window, hotkey plumbing,
//! dismissal behavior, and explicit measurement modes. Later M12 milestones add
//! the form, tray, and Tier-2 RPC integration.

#[cfg(target_os = "linux")]
use ah_process_output::ReliableOutput;
use std::{
    env,
    ffi::{OsStr, OsString},
    future::Future,
    path::{Path, PathBuf},
    pin::Pin,
    process::Command,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

#[cfg(target_os = "linux")]
use std::{
    io::{BufRead, BufReader},
    process::{Child, Stdio},
};

use ah_core::task_manager::{TaskLaunchParams, TaskLaunchResult, TaskManager};
use anyhow::{Context, anyhow};
#[cfg(target_os = "linux")]
use futures::StreamExt;
#[cfg(target_os = "linux")]
use global_hotkey::hotkey::{Code, Modifiers};
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState, hotkey::HotKey};
use shortcuts::{HotKeyRegistrar, ShortcutKind, UnavailableRegistrar, register_startup_shortcuts};
use slint::{CloseRequestResponse, ComponentHandle, Model, ModelRc, SharedString, VecModel};

#[doc(hidden)]
pub mod activity_feed;
mod always_on;
mod animation;
mod audio;
pub mod autostart;
mod desktop_automation;
pub mod fleet_popup;
pub mod l10n;
mod mentions;
mod notifications;
pub mod quit_request;
pub mod self_relaunch;
pub mod shortcuts;
pub mod tray;
pub mod tray_activity;
pub mod tray_feedback;
mod view_model;
mod voice_confirm;

pub use ah_core::resident::autostart::{AutostartPlatform, AutostartSpec, SYSTEM_COMMAND_RUNNER};
pub use animation::{
    HIDE_ANIMATION_DURATION, LauncherAnimationController, LauncherAnimationEffect,
    LauncherAnimationEffectKind, LauncherAnimationPhase, MAX_HIDE_ANIMATION_DURATION,
    MIN_HIDE_ANIMATION_DURATION, SHOW_ANIMATION_DURATION,
};
pub use audio::{
    ALWAYS_ON_AUDIO_ENV_VAR, AhCliAudioCommandRunner, AudioCommandRunner, AudioEntryCommand,
    AudioEntryController, AudioEntryEvent, HOLD_TO_TALK_HOTKEY_ENV_VAR, VOICE_LEADER_ENV_VAR,
    VOICE_LEADER_SUFFIX_ENV_VAR, VOICE_MAX_CAPTURE_SECONDS_ENV_VAR,
    VOICE_MICROPHONE_DEVICE_ENV_VAR, VOICE_SAVE_AUDIO_ENV_VAR, VOICE_SILENCE_TIMEOUT_MS_ENV_VAR,
    VoiceDesktopConfig, always_on_memory_reservation_bytes, default_hold_to_talk_hotkey_string,
    parse_audio_device_selection, wav_data_is_effectively_empty_or_silent,
};
pub use autostart::{
    APP_ID, APP_NAME, APPIMAGE_BACKGROUND_PROCESS_ARG, AutostartAction, AutostartError,
    AutostartOutcome, AutostartPaths, AutostartState, AutostartStatus, BACKGROUND_APP,
    CommandOutput, CommandRunner, CommandSpec, LingerState, LinuxStartTarget, PruneReport,
    SYSTEMD_UNIT_NAME, StartScope, SystemCommandRunner, WINDOWS_RUN_KEY_PATH,
    WINDOWS_RUN_VALUE_NAME, appimage_background_spec, appimage_extraction_dir, background_spec,
    background_spec_for_current_exe, install_for_current_platform, install_linux, install_macos,
    install_report_line, install_windows, prepare_appimage_extract_base,
    prune_appimage_extractions, render_linux_systemd_unit, render_macos_launchd_plist,
    render_windows_run_value, status_for_current_platform, uninstall_for_current_platform,
    uninstall_linux, uninstall_macos, uninstall_windows, windows_install_command,
    windows_uninstall_command,
};
pub use fleet_popup::{
    DEFAULT_POPUP_KEEP, FLEET_POPUP_CAPTURE_THEMES, FleetPopupController, MAX_POPUP_KEEP,
    POPUP_KEEP_SECS_ENV_VAR, apply_popup_view, fleet_popup_capture_file_name, parse_popup_keep,
    popup_keep_from_env, popup_metrics, popup_width,
    reads::{PopupInput, fixtures_root, fleet_popup_case, fleet_popup_case_names},
    view_model::{
        Indicator, LineWeight, PlotLine, PopupMetrics, PopupRow, PopupTarget, PopupView, Role,
        RowKind, build_popup_view,
    },
};
pub use tray::{
    RgbaColor, TRAY_ICON_SIZE, TRAY_MENU_NEW_CHAT_ID, TRAY_MENU_NEW_TASK_ID, TRAY_MENU_OPEN_APP_ID,
    TRAY_MENU_QUIT_ID, TrayAction, TrayAudioState, TrayIconImage, TrayInput, TrayMouseButton,
    TrayMouseButtonState, action_for_tray_input, render_constellation_icon, render_tray_icon,
};
pub use view_model::{
    AdvancedDelivery, AdvancedOptions, AdvancedSplitMode, AdvancedWorkspaceMode, AgentDefinition,
    AutocompleteKind, AutocompleteOptionView, AutocompleteSnapshot, BranchDefinition,
    BrowserProfileDefinition, ChatCapability, ChatOptions, ChatResultHandling,
    ChatServiceAvailability, ChatServiceDefinition, ChatServiceOptionView, ChatServiceRunStatus,
    DesktopAudioCaptureMode, DesktopAudioCaptureState, DesktopCaptureArtifactView,
    DesktopCaptureEventView, DesktopScreenContextMode, FileAutocompleteDefinition,
    LaunchParamsValidationError, LauncherMode, LauncherPanel, LauncherViewModel, MentionChipView,
    PanelRowKind, PanelRowView, PromptEnterResult, RepoDefinition, SelectorOptionView,
    ValidationState, VoiceLocalBackendAvailability, VoiceLocalBackendDefinition,
    VoiceLocalBackendOptionView, WorkflowAutocompleteDefinition,
};

slint::include_modules!();

/// Launcher window width in logical pixels. The height follows the content:
/// the composer grows with the prompt, autocomplete and open panels.
pub const DEFAULT_WINDOW_WIDTH: u32 = 640;

/// Bounds for the content-driven launcher height, in logical pixels.
pub const MIN_WINDOW_HEIGHT: u32 = 90;
pub const MAX_WINDOW_HEIGHT: u32 = 760;

/// Visual configuration applied to the Slint launcher window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LauncherVisualConfig {
    /// Width in logical screen pixels; the backend maps this through the
    /// platform scale factor for high-DPI displays. The height is driven by
    /// the composer content.
    pub logical_width: u32,
    /// Platform-native font family preferred by the launcher. Slint and the
    /// renderer retain their normal fallback chain when the family is absent.
    pub font_family: &'static str,
}

impl LauncherVisualConfig {
    /// Expected physical backing width for a scale factor. This mirrors
    /// Slint's logical-to-physical sizing contract and is kept as testable
    /// policy.
    pub fn physical_width_for_scale_factor(&self, scale_factor: f32) -> u32 {
        let scale_factor = if scale_factor.is_finite() && scale_factor > 0.0 {
            scale_factor
        } else {
            1.0
        };
        (self.logical_width as f32 * scale_factor).round().max(1.0) as u32
    }
}

/// Default visual configuration for the launcher window.
pub fn launcher_visual_config() -> LauncherVisualConfig {
    LauncherVisualConfig {
        logical_width: DEFAULT_WINDOW_WIDTH,
        font_family: default_launcher_font_family(),
    }
}

/// Platform-native font family used by the Slint launcher.
pub fn default_launcher_font_family() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "SF Pro Text"
    }

    #[cfg(target_os = "windows")]
    {
        "Segoe UI"
    }

    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    {
        "Noto Sans"
    }
}

/// Compatibility environment variable used to configure the coding-task hotkey.
pub const HOTKEY_ENV_VAR: &str = "AH_BACKGROUND_HOTKEY";
/// Environment variable used to configure the coding-task launcher hotkey.
pub const CODING_HOTKEY_ENV_VAR: &str = "AH_BACKGROUND_CODING_HOTKEY";
/// Environment variable used to configure the web-chat launcher hotkey.
pub const CHAT_HOTKEY_ENV_VAR: &str = "AH_BACKGROUND_CHAT_HOTKEY";

/// Diagnostic label for the global hotkey backend selected by this build.
///
/// On macOS this intentionally records the local `global-hotkey` 0.8.0
/// implementation detail verified in
/// `platform_impl/macos/{ffi.rs,mod.rs}`: the crate links Carbon.framework and
/// calls `RegisterEventHotKey`.
pub fn global_hotkey_backend_name() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "global-hotkey-carbon-register-event-hotkey"
    }

    #[cfg(not(target_os = "macos"))]
    {
        "global-hotkey"
    }
}

/// Platform-window backend labels used by diagnostics and cfg-safety tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LauncherPlatformBackend {
    pub native_window_backend: &'static str,
    pub hotkey_backend: &'static str,
}

/// Return the launcher platform backend labels compiled into this binary.
pub fn launcher_platform_backend() -> LauncherPlatformBackend {
    LauncherPlatformBackend {
        native_window_backend: native_window::backend_name(),
        hotkey_backend: global_hotkey_backend_name(),
    }
}

/// Runtime configuration for the Tier-1 launcher.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tier1Config {
    /// Coding-task global hotkey in `global-hotkey` string syntax, for example
    /// `Super+Shift+Space` or `Cmd+Shift+Space`.
    pub coding_hotkey: String,
    /// Web-chat global hotkey in `global-hotkey` string syntax.
    pub chat_hotkey: String,
    /// Desktop voice-entry configuration.
    pub voice: VoiceDesktopConfig,
    /// Tray icon settings.
    pub tray: tray_activity::TraySettings,
    /// Runtime mode. Production uses [`Tier1Mode::Run`]; diagnostic modes are
    /// explicit verification helpers for the M12 acceptance checks.
    pub mode: Tier1Mode,
}

/// Top-level Tier-1 runtime mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Tier1Mode {
    /// Run the hidden launcher daemon until the process is terminated.
    Run,
    /// Register the OS global hotkey, synthesize it through X11 XTEST, and
    /// exit once the real hotkey event has made the window visible.
    VerifyHotkeyX11 { timeout: Duration },
    /// Run the real hidden launcher and measure process CPU usage while idle.
    MeasureIdleCpu { duration: Duration },
    /// Measure resident memory and CPU impact for idle hold-to-talk wiring and
    /// opt-in always-on audio bookkeeping.
    MeasureAudioFootprint { duration: Duration },
    /// Repeatedly synthesize the OS hotkey and measure from the runtime
    /// global-hotkey callback to Slint's first rendered frame.
    MeasureTtfp { cycles: usize, timeout: Duration },
    /// Render the deterministic Slint visual review matrix to PNG files.
    CaptureVisuals { output_dir: PathBuf },
    /// Show the real launcher window with one visual-review scenario applied
    /// and keep it on screen, for checking it on the actual desktop.
    Preview { scenario: String },
    /// Post a sample feedback-request notification through the real
    /// notification path; clicking it opens `link`. Runs until quit.
    PreviewNotification { link: String },
    /// Render every tray activity state into one PNG sprite sheet.
    CaptureTrayGallery { output: PathBuf },
    /// Render every Fleet popup case of the shared fixtures, dark and light,
    /// to PNG files (STL-M12).
    CaptureFleetPopup { output_dir: PathBuf },
    /// Install per-user login autostart: for `binary_path` (default: this
    /// executable), or for a packaged AppImage, `appimage`
    /// ([`autostart::appimage_background_spec`]). At most one is set.
    /// `extract_base`, only with `appimage`, is the private extraction base
    /// of a GUI the AppImage runtime extracted (rule 6).
    Install {
        binary_path: Option<PathBuf>,
        appimage: Option<PathBuf>,
        extract_base: Option<PathBuf>,
    },
    /// Remove per-user login autostart for this Tier-1 binary.
    Uninstall,
    /// Ask the instance running in this logon session to quit through the
    /// tray's Quit path (Windows only; [`quit_request`]). The executable
    /// exits 0 when it asked one and 3 when none runs.
    Quit,
    /// Print [`USAGE`] to stdout and exit successfully, without starting the
    /// tray or hotkeys and without touching the login item.
    Help,
}

type LaunchFuture = Pin<Box<dyn Future<Output = Result<(), String>> + Send>>;
pub type SessionLaunchFuture<'a> = Pin<Box<dyn Future<Output = TaskLaunchResult> + Send + 'a>>;

/// Injectable launch boundary used by Tier-1 UI tests and production RPC.
pub trait Tier1LaunchClient: Send + Sync {
    fn launch_task(&self, params: TaskLaunchParams) -> LaunchFuture;
}

/// Injectable M13c session-launcher boundary used after Tier-1 has connected
/// a task manager to the daemon.
#[doc(hidden)]
pub trait Tier1SessionLauncher: Send + Sync {
    fn launch_via_task_manager<'a>(
        &'a self,
        task_manager: &'a dyn TaskManager,
        params: TaskLaunchParams,
    ) -> SessionLaunchFuture<'a>;
}

impl<M> Tier1SessionLauncher for ah_tui_multiplexer::SessionLauncher<M>
where
    M: ah_mux_core::Multiplexer + Send + Sync + 'static,
{
    fn launch_via_task_manager<'a>(
        &'a self,
        task_manager: &'a dyn TaskManager,
        params: TaskLaunchParams,
    ) -> SessionLaunchFuture<'a> {
        Box::pin(async move {
            ah_tui_multiplexer::SessionLauncher::launch_via_task_manager(self, task_manager, params)
                .await
        })
    }
}

#[derive(Debug, Default)]
struct DaemonRpcLaunchClient;

impl Tier1LaunchClient for DaemonRpcLaunchClient {
    fn launch_task(&self, params: TaskLaunchParams) -> LaunchFuture {
        Box::pin(async move { submit_task_to_daemon(params).await })
    }
}

#[derive(Debug, Default)]
struct TestNoopLaunchClient;

impl Tier1LaunchClient for TestNoopLaunchClient {
    fn launch_task(&self, _params: TaskLaunchParams) -> LaunchFuture {
        Box::pin(async { Err("test launch client not configured".to_owned()) })
    }
}

impl Default for Tier1Config {
    fn default() -> Self {
        Self {
            coding_hotkey: default_coding_hotkey_string().to_owned(),
            chat_hotkey: default_chat_hotkey_string().to_owned(),
            voice: VoiceDesktopConfig::default(),
            tray: tray_activity::TraySettings::default(),
            mode: Tier1Mode::Run,
        }
    }
}

/// Tray settings from `AH_BACKGROUND_TRAY_ANIMATION` and
/// `AH_BACKGROUND_TRAY_TARGET_TOKENS_PER_SEC`.
fn tray_settings_from_env() -> anyhow::Result<tray_activity::TraySettings> {
    tray_settings_from_env_values(|key| env::var(key).ok())
}

fn tray_settings_from_env_values(
    mut env: impl FnMut(&str) -> Option<String>,
) -> anyhow::Result<tray_activity::TraySettings> {
    let mut settings = tray_activity::TraySettings::default();
    if let Some(value) = env(tray_activity::TRAY_ANIMATION_ENV_VAR).filter(|v| !v.trim().is_empty())
    {
        settings.animation_enabled =
            audio::parse_bool(tray_activity::TRAY_ANIMATION_ENV_VAR, &value)?;
    }
    if let Some(value) =
        env(tray_activity::TRAY_TARGET_TOKENS_PER_SEC_ENV_VAR).filter(|v| !v.trim().is_empty())
    {
        settings.target_tokens_per_sec = Some(tray_activity::parse_target_tokens_per_sec(
            tray_activity::TRAY_TARGET_TOKENS_PER_SEC_ENV_VAR,
            &value,
        )?);
    }
    Ok(settings)
}

/// Command-line usage printed by `ah-background --help`.
///
/// This text documents [`Tier1Config::from_args_and_env`] and must stay in
/// sync with it: add, rename or remove an argument there and change it here
/// in the same commit. `usage_lists_every_accepted_argument` checks that every
/// flag the parser accepts is mentioned.
pub const USAGE: &str = "\
Agent Harbor Background Process: the resident launcher that owns the tray
icon and the global task-entry and voice shortcuts.

Usage:
  ah-background [OPTIONS]                  Run the launcher until quit
  ah-background [OPTIONS] <DIAGNOSTIC>     Run one diagnostic mode instead
  ah-background install [--binary <PATH>]  Register per-user login autostart
                                           (default: this executable)
  ah-background install --appimage <PATH> [--extract-base <DIR>]
                                           Register <PATH> --background-process
                                           for a packaged AppImage; with
                                           --extract-base, one the runtime
                                           extracts under <DIR>
  install prints \"running: yes\" on stdout when the login supervisor runs
  the registration afterwards, and \"running: no\" otherwise.
  ah-background uninstall                  Remove per-user login autostart
  ah-background quit                       Ask the running instance to quit
                                           as the tray's Quit does (Windows
                                           only); exits 0 when it asked one,
                                           3 when none runs in this session
  ah-background -h | --help                Print this help and exit

Shortcut options (global-hotkey syntax, e.g. Cmd+Shift+Space; the three
shortcuts must be distinct):
  --coding-hotkey <KEYS>, --hotkey <KEYS>
      Coding-task launcher. Env: AH_BACKGROUND_CODING_HOTKEY, then
      AH_BACKGROUND_HOTKEY. Default: Cmd+Shift+Space on macOS,
      Super+Shift+Space elsewhere.
  --chat-hotkey <KEYS>
      Web-chat launcher. Env: AH_BACKGROUND_CHAT_HOTKEY. Default:
      Cmd+Alt+Shift+Space on macOS, Super+Alt+Shift+Space elsewhere.
  --hold-to-talk-hotkey <KEYS>
      Hold-to-talk voice entry. Env: AH_BACKGROUND_HOLD_TO_TALK_HOTKEY.
      Default: Cmd+Alt+Space on macOS, Super+Alt+Space elsewhere.

Voice options (<BOOL> is true/false, yes/no, on/off or 1/0):
  --always-on-audio[=<BOOL>]
      Listen for the leader phrase continuously. Env:
      AH_BACKGROUND_ALWAYS_ON_AUDIO. Default: off.
  --voice-leader <WORD>
      Leader word. Env: AH_BACKGROUND_VOICE_LEADER. Default: Harbor.
  --voice-leader-suffix <WORD>
      Word after the leader. Env: AH_BACKGROUND_VOICE_LEADER_SUFFIX.
      Default: please.
  --voice-silence-timeout-ms <MS>
      Silence that ends a capture. Env:
      AH_BACKGROUND_VOICE_SILENCE_TIMEOUT_MS. Default: 1500.
  --voice-max-capture-seconds <SECONDS>
      Longest capture. Env: AH_BACKGROUND_VOICE_MAX_CAPTURE_SECONDS.
      Default: 120.
  --voice-microphone-device <DEVICE>
      default, id:<device-id> or name:<device-name>. Env:
      AH_BACKGROUND_VOICE_MICROPHONE_DEVICE. Default: default.
  --voice-save-audio[=<BOOL>], --no-voice-save-audio
      Keep captured audio. Env: AH_BACKGROUND_VOICE_SAVE_AUDIO. Default: on.

Tray options:
  --tray-animation=<BOOL>, --no-tray-animation
      Animate the tray icon. Env: AH_BACKGROUND_TRAY_ANIMATION. Default: on.
  --tray-target-tokens-per-sec <RATE>
      Target rate for activity grading; 0 turns grading off. Env:
      AH_BACKGROUND_TRAY_TARGET_TOKENS_PER_SEC. Default: the daemon's.

The shortcut, voice and tray options, --capture-visuals, install --binary,
install --appimage and install --extract-base also accept --option=<VALUE>.
The other diagnostic options take their value as the next argument only.

Diagnostic modes (at most one):
  --verify-hotkey-x11 [--verify-hotkey-x11-timeout-ms <MS>]
      Synthesize the coding hotkey through X11 XTEST and wait for the
      launcher to show. Default timeout: 5000 ms.
  --measure-idle-cpu-seconds <SECONDS>
      Run the hidden launcher and report its idle CPU usage.
  --measure-audio-footprint-seconds <SECONDS>
      Report the memory and CPU cost of the voice-entry wiring.
  --measure-ttfp [--measure-ttfp-cycles <N>] [--measure-ttfp-timeout-ms <MS>]
      Measure hotkey-to-first-frame latency. Defaults: 100 cycles, 5000 ms.
  --capture-visuals <DIR>
      Render the visual review matrix to PNG files in DIR.
  --capture-tray-gallery <PNG>
      Render every tray activity state into one PNG sprite sheet.
  --capture-fleet-popup <DIR>
      Render every Fleet popup case of specs/Fleet-Balance/fixtures (under
      the current directory), dark and light, to PNG files in DIR.
  --preview <SCENARIO>
      Show the launcher with one visual review scenario applied.
  --preview-notification <LINK>
      Post a sample feedback-request notification that opens LINK.

Other environment:
  AH_BACKGROUND_APP_BIN  The Agent Harbor app executable that the tray's
                         \"Open Agent Harbor\" starts (set by the app).
  AH_BACKGROUND_POPUP_KEEP_SECS
                         Seconds a hidden Fleet popup window is kept before it
                         is destroyed. Default: 300.

-h or --help anywhere on the command line prints this help and exits 0,
ignoring every other argument.
";

/// Whether a raw command-line argument asks for [`USAGE`].
fn is_help_flag(arg: &OsStr) -> bool {
    arg == "--help" || arg == "-h"
}

impl Tier1Config {
    /// Build launcher configuration from command-line arguments and the
    /// `AH_BACKGROUND_HOTKEY` environment variable.
    ///
    /// `-h`/`--help` anywhere after the program name selects
    /// [`Tier1Mode::Help`] and wins over everything else on the command line:
    /// the other arguments are not parsed, so an invalid or conflicting one
    /// cannot turn a help request into an error, and `install --help` or
    /// `uninstall --help` prints help instead of changing the login item. The
    /// environment is not read either, so a malformed `AH_BACKGROUND_*`
    /// variable cannot break `--help`. The scan does not know which arguments
    /// are option values, so a value spelled exactly `-h` or `--help` (for
    /// example `--voice-leader -h`) is also read as a help request; use
    /// `--option=<VALUE>` for such a value.
    pub fn from_args_and_env<I, S>(args: I) -> anyhow::Result<Self>
    where
        I: IntoIterator<Item = S>,
        S: Into<OsString>,
    {
        let args: Vec<OsString> = args.into_iter().map(Into::into).collect();
        if args.iter().skip(1).any(|arg| is_help_flag(arg)) {
            return Ok(Self {
                mode: Tier1Mode::Help,
                ..Self::default()
            });
        }

        let mut config = Self {
            coding_hotkey: env::var(CODING_HOTKEY_ENV_VAR)
                .ok()
                .filter(|value| !value.trim().is_empty())
                .or_else(|| env::var(HOTKEY_ENV_VAR).ok())
                .filter(|value| !value.trim().is_empty())
                .unwrap_or_else(|| default_coding_hotkey_string().to_owned()),
            chat_hotkey: env::var(CHAT_HOTKEY_ENV_VAR)
                .ok()
                .filter(|value| !value.trim().is_empty())
                .unwrap_or_else(|| default_chat_hotkey_string().to_owned()),
            voice: VoiceDesktopConfig::from_env()?,
            tray: tray_settings_from_env()?,
            mode: Tier1Mode::Run,
        };

        let mut args = args.into_iter();
        let _program = args.next();
        while let Some(arg) = args.next() {
            let arg = arg.into_string().map_err(|_| anyhow!("arguments must be valid UTF-8"))?;
            if let Some(value) = arg.strip_prefix("--hotkey=") {
                config.coding_hotkey = validate_hotkey_value(value)?;
            } else if arg == "--hotkey" {
                let value = args
                    .next()
                    .ok_or_else(|| anyhow!("--hotkey requires a value"))?
                    .into_string()
                    .map_err(|_| anyhow!("--hotkey value must be valid UTF-8"))?;
                config.coding_hotkey = validate_hotkey_value(&value)?;
            } else if let Some(value) = arg.strip_prefix("--coding-hotkey=") {
                config.coding_hotkey = validate_hotkey_value(value)?;
            } else if arg == "--coding-hotkey" {
                let value = args
                    .next()
                    .ok_or_else(|| anyhow!("--coding-hotkey requires a value"))?
                    .into_string()
                    .map_err(|_| anyhow!("--coding-hotkey value must be valid UTF-8"))?;
                config.coding_hotkey = validate_hotkey_value(&value)?;
            } else if let Some(value) = arg.strip_prefix("--chat-hotkey=") {
                config.chat_hotkey = validate_hotkey_value(value)?;
            } else if arg == "--chat-hotkey" {
                let value = args
                    .next()
                    .ok_or_else(|| anyhow!("--chat-hotkey requires a value"))?
                    .into_string()
                    .map_err(|_| anyhow!("--chat-hotkey value must be valid UTF-8"))?;
                config.chat_hotkey = validate_hotkey_value(&value)?;
            } else if let Some(value) = arg.strip_prefix("--hold-to-talk-hotkey=") {
                config.voice.hold_to_talk_hotkey = validate_hotkey_value(value)?;
            } else if arg == "--hold-to-talk-hotkey" {
                let value = args
                    .next()
                    .ok_or_else(|| anyhow!("--hold-to-talk-hotkey requires a value"))?
                    .into_string()
                    .map_err(|_| anyhow!("--hold-to-talk-hotkey value must be valid UTF-8"))?;
                config.voice.hold_to_talk_hotkey = validate_hotkey_value(&value)?;
            } else if let Some(value) = arg.strip_prefix("--always-on-audio=") {
                config.voice.always_on_enabled = audio::parse_bool("--always-on-audio", value)?;
                config.voice.always_on_explicit = true;
            } else if arg == "--always-on-audio" {
                config.voice.always_on_enabled = true;
                config.voice.always_on_explicit = true;
            } else if let Some(value) = arg.strip_prefix("--voice-leader=") {
                config.voice.set_leader(value)?;
            } else if arg == "--voice-leader" {
                let value = args
                    .next()
                    .ok_or_else(|| anyhow!("--voice-leader requires a value"))?
                    .into_string()
                    .map_err(|_| anyhow!("--voice-leader value must be valid UTF-8"))?;
                config.voice.set_leader(&value)?;
            } else if let Some(value) = arg.strip_prefix("--voice-leader-suffix=") {
                config.voice.set_leader_suffix(value)?;
            } else if arg == "--voice-leader-suffix" {
                let value = args
                    .next()
                    .ok_or_else(|| anyhow!("--voice-leader-suffix requires a value"))?
                    .into_string()
                    .map_err(|_| anyhow!("--voice-leader-suffix value must be valid UTF-8"))?;
                config.voice.set_leader_suffix(&value)?;
            } else if let Some(value) = arg.strip_prefix("--voice-silence-timeout-ms=") {
                config.voice.silence_timeout =
                    audio::parse_millis("--voice-silence-timeout-ms", value)?;
            } else if arg == "--voice-silence-timeout-ms" {
                let value = args
                    .next()
                    .ok_or_else(|| anyhow!("--voice-silence-timeout-ms requires a value"))?
                    .into_string()
                    .map_err(|_| anyhow!("--voice-silence-timeout-ms value must be valid UTF-8"))?;
                config.voice.silence_timeout =
                    audio::parse_millis("--voice-silence-timeout-ms", &value)?;
            } else if let Some(value) = arg.strip_prefix("--voice-max-capture-seconds=") {
                config.voice.max_capture_duration =
                    audio::parse_seconds("--voice-max-capture-seconds", value)?;
            } else if arg == "--voice-max-capture-seconds" {
                let value = args
                    .next()
                    .ok_or_else(|| anyhow!("--voice-max-capture-seconds requires a value"))?
                    .into_string()
                    .map_err(|_| {
                        anyhow!("--voice-max-capture-seconds value must be valid UTF-8")
                    })?;
                config.voice.max_capture_duration =
                    audio::parse_seconds("--voice-max-capture-seconds", &value)?;
            } else if let Some(value) = arg.strip_prefix("--voice-microphone-device=") {
                config.voice.microphone_device =
                    audio::parse_audio_device_selection("--voice-microphone-device", value)?;
            } else if arg == "--voice-microphone-device" {
                let value = args
                    .next()
                    .ok_or_else(|| anyhow!("--voice-microphone-device requires a value"))?
                    .into_string()
                    .map_err(|_| anyhow!("--voice-microphone-device value must be valid UTF-8"))?;
                config.voice.microphone_device =
                    audio::parse_audio_device_selection("--voice-microphone-device", &value)?;
            } else if let Some(value) = arg.strip_prefix("--voice-save-audio=") {
                config.voice.save_audio = audio::parse_bool("--voice-save-audio", value)?;
            } else if arg == "--voice-save-audio" {
                config.voice.save_audio = true;
            } else if arg == "--no-voice-save-audio" {
                config.voice.save_audio = false;
            } else if let Some(value) = arg.strip_prefix("--tray-animation=") {
                config.tray.animation_enabled = audio::parse_bool("--tray-animation", value)?;
            } else if arg == "--no-tray-animation" {
                config.tray.animation_enabled = false;
            } else if let Some(value) = arg.strip_prefix("--tray-target-tokens-per-sec=") {
                config.tray.target_tokens_per_sec =
                    Some(tray_activity::parse_target_tokens_per_sec(
                        "--tray-target-tokens-per-sec",
                        value,
                    )?);
            } else if arg == "--tray-target-tokens-per-sec" {
                let value = args
                    .next()
                    .ok_or_else(|| anyhow!("--tray-target-tokens-per-sec requires a value"))?
                    .into_string()
                    .map_err(|_| {
                        anyhow!("--tray-target-tokens-per-sec value must be valid UTF-8")
                    })?;
                config.tray.target_tokens_per_sec =
                    Some(tray_activity::parse_target_tokens_per_sec(
                        "--tray-target-tokens-per-sec",
                        &value,
                    )?);
            } else if arg == "--verify-hotkey-x11" {
                config.set_mode(Tier1Mode::VerifyHotkeyX11 {
                    timeout: Duration::from_secs(5),
                })?;
            } else if arg == "--verify-hotkey-x11-timeout-ms" {
                let value = args
                    .next()
                    .ok_or_else(|| anyhow!("--verify-hotkey-x11-timeout-ms requires a value"))?
                    .into_string()
                    .map_err(|_| {
                        anyhow!("--verify-hotkey-x11-timeout-ms value must be valid UTF-8")
                    })?;
                let timeout = parse_duration_millis(
                    "--verify-hotkey-x11-timeout-ms",
                    &value,
                    Duration::from_millis(1),
                )?;
                config.set_verify_hotkey_timeout(timeout)?;
            } else if arg == "--measure-idle-cpu-seconds" {
                let value = args
                    .next()
                    .ok_or_else(|| anyhow!("--measure-idle-cpu-seconds requires a value"))?
                    .into_string()
                    .map_err(|_| anyhow!("--measure-idle-cpu-seconds value must be valid UTF-8"))?;
                let duration = parse_duration_seconds(
                    "--measure-idle-cpu-seconds",
                    &value,
                    Duration::from_secs(1),
                )?;
                config.set_mode(Tier1Mode::MeasureIdleCpu { duration })?;
            } else if arg == "--measure-audio-footprint-seconds" {
                let value = args
                    .next()
                    .ok_or_else(|| anyhow!("--measure-audio-footprint-seconds requires a value"))?
                    .into_string()
                    .map_err(|_| {
                        anyhow!("--measure-audio-footprint-seconds value must be valid UTF-8")
                    })?;
                let duration = parse_duration_seconds(
                    "--measure-audio-footprint-seconds",
                    &value,
                    Duration::from_secs(1),
                )?;
                config.set_mode(Tier1Mode::MeasureAudioFootprint { duration })?;
            } else if arg == "--measure-ttfp" {
                config.set_mode(Tier1Mode::MeasureTtfp {
                    cycles: 100,
                    timeout: Duration::from_secs(5),
                })?;
            } else if arg == "--measure-ttfp-cycles" {
                let value = args
                    .next()
                    .ok_or_else(|| anyhow!("--measure-ttfp-cycles requires a value"))?
                    .into_string()
                    .map_err(|_| anyhow!("--measure-ttfp-cycles value must be valid UTF-8"))?;
                let cycles = parse_usize("--measure-ttfp-cycles", &value, 1)?;
                config.set_measure_ttfp_cycles(cycles)?;
            } else if arg == "--measure-ttfp-timeout-ms" {
                let value = args
                    .next()
                    .ok_or_else(|| anyhow!("--measure-ttfp-timeout-ms requires a value"))?
                    .into_string()
                    .map_err(|_| anyhow!("--measure-ttfp-timeout-ms value must be valid UTF-8"))?;
                let timeout = parse_duration_millis(
                    "--measure-ttfp-timeout-ms",
                    &value,
                    Duration::from_millis(1),
                )?;
                config.set_measure_ttfp_timeout(timeout)?;
            } else if arg == "--capture-tray-gallery" {
                let value = args
                    .next()
                    .ok_or_else(|| anyhow!("--capture-tray-gallery requires an output PNG path"))?;
                config.set_mode(Tier1Mode::CaptureTrayGallery {
                    output: PathBuf::from(value),
                })?;
            } else if arg == "--capture-fleet-popup" {
                let value = args
                    .next()
                    .ok_or_else(|| anyhow!("--capture-fleet-popup requires an output directory"))?;
                config.set_mode(Tier1Mode::CaptureFleetPopup {
                    output_dir: PathBuf::from(value),
                })?;
            } else if arg == "--preview-notification" {
                let value = args
                    .next()
                    .ok_or_else(|| anyhow!("--preview-notification requires a link"))?
                    .into_string()
                    .map_err(|_| anyhow!("--preview-notification value must be valid UTF-8"))?;
                config.set_mode(Tier1Mode::PreviewNotification { link: value })?;
            } else if arg == "--preview" {
                let value = args
                    .next()
                    .ok_or_else(|| anyhow!("--preview requires a scenario slug"))?
                    .into_string()
                    .map_err(|_| anyhow!("--preview value must be valid UTF-8"))?;
                config.set_mode(Tier1Mode::Preview { scenario: value })?;
            } else if arg == "--capture-visuals" {
                let value = args
                    .next()
                    .ok_or_else(|| anyhow!("--capture-visuals requires an output directory"))?
                    .into_string()
                    .map_err(|_| anyhow!("--capture-visuals value must be valid UTF-8"))?;
                config.set_mode(Tier1Mode::CaptureVisuals {
                    output_dir: PathBuf::from(value),
                })?;
            } else if let Some(value) = arg.strip_prefix("--capture-visuals=") {
                config.set_mode(Tier1Mode::CaptureVisuals {
                    output_dir: PathBuf::from(value),
                })?;
            } else if arg == "install" {
                let (binary_path, appimage, extract_base) = parse_install_args(&mut args)?;
                config.set_mode(Tier1Mode::Install {
                    binary_path,
                    appimage,
                    extract_base,
                })?;
                return Ok(config);
            } else if arg == "uninstall" {
                ensure_no_command_args("uninstall", &mut args)?;
                config.set_mode(Tier1Mode::Uninstall)?;
                return Ok(config);
            } else if arg == "quit" {
                ensure_no_command_args("quit", &mut args)?;
                config.set_mode(Tier1Mode::Quit)?;
                return Ok(config);
            } else {
                return Err(anyhow!("unsupported argument: {arg}"));
            }
        }

        // Validate the environment-provided default too.
        config.coding_hotkey = validate_hotkey_value(&config.coding_hotkey)?;
        config.chat_hotkey = validate_hotkey_value(&config.chat_hotkey)?;
        config.voice.hold_to_talk_hotkey =
            validate_hotkey_value(&config.voice.hold_to_talk_hotkey)?;
        ensure_distinct_hotkeys(
            &config.coding_hotkey,
            &config.chat_hotkey,
            &config.voice.hold_to_talk_hotkey,
        )?;
        Ok(config)
    }

    fn set_mode(&mut self, mode: Tier1Mode) -> anyhow::Result<()> {
        if self.mode != Tier1Mode::Run {
            return Err(anyhow!("only one Tier-1 runtime mode may be selected"));
        }
        self.mode = mode;
        Ok(())
    }

    fn set_verify_hotkey_timeout(&mut self, timeout: Duration) -> anyhow::Result<()> {
        match self.mode {
            Tier1Mode::Run | Tier1Mode::VerifyHotkeyX11 { .. } => {
                self.mode = Tier1Mode::VerifyHotkeyX11 { timeout };
                Ok(())
            }
            _ => Err(anyhow!(
                "--verify-hotkey-x11-timeout-ms cannot be combined with another diagnostic mode"
            )),
        }
    }

    fn set_measure_ttfp_cycles(&mut self, cycles: usize) -> anyhow::Result<()> {
        match self.mode {
            Tier1Mode::Run => {
                self.mode = Tier1Mode::MeasureTtfp {
                    cycles,
                    timeout: Duration::from_secs(5),
                };
                Ok(())
            }
            Tier1Mode::MeasureTtfp { timeout, .. } => {
                self.mode = Tier1Mode::MeasureTtfp { cycles, timeout };
                Ok(())
            }
            _ => Err(anyhow!(
                "--measure-ttfp-cycles cannot be combined with another diagnostic mode"
            )),
        }
    }

    fn set_measure_ttfp_timeout(&mut self, timeout: Duration) -> anyhow::Result<()> {
        match self.mode {
            Tier1Mode::Run => {
                self.mode = Tier1Mode::MeasureTtfp {
                    cycles: 100,
                    timeout,
                };
                Ok(())
            }
            Tier1Mode::MeasureTtfp { cycles, .. } => {
                self.mode = Tier1Mode::MeasureTtfp { cycles, timeout };
                Ok(())
            }
            _ => Err(anyhow!(
                "--measure-ttfp-timeout-ms cannot be combined with another diagnostic mode"
            )),
        }
    }

    fn coding_hotkey(&self) -> anyhow::Result<HotKey> {
        self.coding_hotkey
            .parse::<HotKey>()
            .with_context(|| format!("invalid coding hotkey '{}'", self.coding_hotkey))
    }

    fn chat_hotkey(&self) -> anyhow::Result<HotKey> {
        self.chat_hotkey
            .parse::<HotKey>()
            .with_context(|| format!("invalid web chat hotkey '{}'", self.chat_hotkey))
    }

    fn hold_to_talk_hotkey(&self) -> anyhow::Result<HotKey> {
        self.voice.hold_to_talk_hotkey.parse::<HotKey>().with_context(|| {
            format!(
                "invalid hold-to-talk hotkey '{}'",
                self.voice.hold_to_talk_hotkey
            )
        })
    }
}

/// Main-thread controller for the Slint launcher window.
pub struct LauncherController {
    ui: LauncherWindow,
    view_model: Arc<Mutex<LauncherViewModel>>,
    animation: Arc<Mutex<LauncherAnimationController>>,
    visible: Arc<AtomicBool>,
    audio_controller: Arc<Mutex<Option<AudioEntryController>>>,
    configure_native_window: bool,
    window_drag_requests: Arc<std::sync::atomic::AtomicUsize>,
}

#[doc(hidden)]
pub type DesktopDisclosureSnapshotForTest = (
    String,
    String,
    String,
    String,
    Vec<(String, String)>,
    Vec<(String, bool)>,
);

impl LauncherController {
    /// Create the hidden 800x600 launcher window and install local dismissal
    /// handlers. The window is not shown until [`Self::show`] or
    /// [`Self::toggle`] is called.
    pub fn new() -> anyhow::Result<Self> {
        Self::with_view_model_and_client(
            LauncherViewModel::current_workspace_fixture(),
            Arc::new(DaemonRpcLaunchClient),
            false,
            true,
        )
    }

    #[doc(hidden)]
    pub fn new_for_test() -> anyhow::Result<Self> {
        Self::with_view_model_and_client(
            LauncherViewModel::fixture(),
            Arc::new(TestNoopLaunchClient),
            true,
            false,
        )
    }

    #[doc(hidden)]
    pub fn new_for_test_with_client(client: Arc<dyn Tier1LaunchClient>) -> anyhow::Result<Self> {
        Self::with_view_model_and_client(LauncherViewModel::fixture(), client, true, false)
    }

    fn with_view_model_and_client(
        view_model: LauncherViewModel,
        launch_client: Arc<dyn Tier1LaunchClient>,
        submit_inline: bool,
        configure_native_window: bool,
    ) -> anyhow::Result<Self> {
        let ui = LauncherWindow::new().context("failed to create Slint launcher window")?;
        // The `.slint` text follows the process's interface language, and the
        // layouts its direction (specs/Localization.md § Slint launcher).
        crate::l10n::select_slint_translation();
        ui.global::<Locale>().set_right_to_left(
            crate::l10n::localizer().direction() == ah_l10n::Direction::RightToLeft,
        );
        let view_model = Arc::new(Mutex::new(view_model));
        configure_launcher_visuals(&ui);
        sync_view_model_to_ui(&ui, &lock_view_model(&view_model));

        let visible = Arc::new(AtomicBool::new(false));
        let animation = Arc::new(Mutex::new(LauncherAnimationController::new()));
        let audio_controller: Arc<Mutex<Option<AudioEntryController>>> = Arc::new(Mutex::new(None));
        let window = ui.window();

        let weak_for_hide = ui.as_weak();
        let visible_for_hide = Arc::clone(&visible);
        let animation_for_hide = Arc::clone(&animation);
        ui.on_request_hide(move || {
            if let Some(ui) = weak_for_hide.upgrade() {
                hide_launcher(&ui, &visible_for_hide, &animation_for_hide);
            }
        });

        let weak_for_mode = ui.as_weak();
        let view_model_for_mode = Arc::clone(&view_model);
        ui.on_mode_selected(move |mode| {
            if let Ok(mode) = mode.as_str().parse::<LauncherMode>() {
                lock_view_model(&view_model_for_mode).set_launcher_mode(mode);
            }
            if let Some(ui) = weak_for_mode.upgrade() {
                sync_view_model_to_ui(&ui, &lock_view_model(&view_model_for_mode));
            }
        });

        let weak_for_close = ui.as_weak();
        let visible_for_close = Arc::clone(&visible);
        let animation_for_close = Arc::clone(&animation);
        window.on_close_requested(move || {
            if let Some(ui) = weak_for_close.upgrade() {
                hide_launcher(&ui, &visible_for_close, &animation_for_close);
            }
            CloseRequestResponse::KeepWindowShown
        });

        let weak_for_submit = ui.as_weak();
        let view_model_for_submit = Arc::clone(&view_model);
        let launch_client_for_submit = Arc::clone(&launch_client);
        let visible_for_submit = Arc::clone(&visible);
        let animation_for_submit = Arc::clone(&animation);
        ui.on_request_submit(move |prompt| {
            let params = {
                let mut view_model = lock_view_model(&view_model_for_submit);
                view_model.request_submit(prompt.as_str());
                if view_model.launcher_mode() == LauncherMode::WebChat {
                    let message = match view_model.validate_web_chat_submit(prompt.as_str()) {
                        Ok(()) => "Web chat launch is waiting for ask-expert adapter fanout wiring"
                            .to_owned(),
                        Err(err) => err,
                    };
                    view_model.mark_submission_failed(message);
                    Err(())
                } else {
                    match view_model.build_task_launch_params(prompt.as_str()) {
                        Ok(params) => {
                            view_model.mark_submission_started();
                            Ok(params)
                        }
                        Err(err) => {
                            view_model.mark_submission_failed(err.to_string());
                            Err(())
                        }
                    }
                }
            };
            if let Some(ui) = weak_for_submit.upgrade() {
                sync_view_model_to_ui(&ui, &lock_view_model(&view_model_for_submit));
            }
            if let Ok(params) = params {
                if submit_inline {
                    complete_submission(
                        block_on_launch(Arc::clone(&launch_client_for_submit), params),
                        Arc::clone(&view_model_for_submit),
                        weak_for_submit.clone(),
                        Arc::clone(&visible_for_submit),
                        Arc::clone(&animation_for_submit),
                    );
                } else {
                    spawn_submission(
                        params,
                        Arc::clone(&launch_client_for_submit),
                        Arc::clone(&view_model_for_submit),
                        weak_for_submit.clone(),
                        Arc::clone(&visible_for_submit),
                        Arc::clone(&animation_for_submit),
                    );
                }
            }
        });

        let weak = ui.as_weak();
        let vm = Arc::clone(&view_model);
        ui.on_prompt_changed(move |prompt| {
            sync_after(&weak, &vm, |model| {
                model.update_prompt_autocomplete(prompt.as_str())
            });
        });

        let weak = ui.as_weak();
        let vm = Arc::clone(&view_model);
        ui.on_autocomplete_navigate(move |delta| {
            sync_after(&weak, &vm, |model| model.navigate_autocomplete(delta));
        });

        let weak = ui.as_weak();
        let vm = Arc::clone(&view_model);
        ui.on_autocomplete_select(move |index| {
            sync_after(&weak, &vm, |model| {
                model.select_autocomplete_row(index.max(0) as usize)
            });
        });

        let weak = ui.as_weak();
        let vm = Arc::clone(&view_model);
        ui.on_autocomplete_accept(move |prompt| {
            let next = sync_after(&weak, &vm, |model| {
                model.accept_autocomplete(prompt.as_str())
            });
            shared(next.unwrap_or_else(|| prompt.to_string()))
        });

        let weak = ui.as_weak();
        let vm = Arc::clone(&view_model);
        ui.on_autocomplete_adjust_count(move |delta| {
            sync_after(&weak, &vm, |model| model.adjust_autocomplete_count(delta))
        });

        let weak = ui.as_weak();
        let vm = Arc::clone(&view_model);
        ui.on_autocomplete_dismiss(move || {
            sync_after(&weak, &vm, LauncherViewModel::dismiss_autocomplete);
        });

        let weak = ui.as_weak();
        let vm = Arc::clone(&view_model);
        ui.on_mention_remove(move |index| {
            let next = sync_after(&weak, &vm, |model| {
                model.remove_mention(index.max(0) as usize)
            });
            match next {
                Some(prompt) => shared(prompt),
                None => weak.upgrade().map(|ui| ui.get_prompt_text()).unwrap_or_default(),
            }
        });

        let weak = ui.as_weak();
        let vm = Arc::clone(&view_model);
        ui.on_panel_toggle(move |kind| {
            sync_after(&weak, &vm, |model| {
                if let Ok(panel) = kind.as_str().parse::<LauncherPanel>() {
                    model.toggle_panel(panel);
                }
            });
        });

        let weak = ui.as_weak();
        let vm = Arc::clone(&view_model);
        ui.on_panel_close(move || {
            sync_after(&weak, &vm, LauncherViewModel::close_panel);
        });

        let weak = ui.as_weak();
        let vm = Arc::clone(&view_model);
        ui.on_panel_back(move || {
            sync_after(&weak, &vm, LauncherViewModel::panel_back);
        });

        let weak = ui.as_weak();
        let vm = Arc::clone(&view_model);
        ui.on_panel_navigate(move |delta| {
            sync_after(&weak, &vm, |model| model.navigate_panel(delta));
        });

        let weak = ui.as_weak();
        let vm = Arc::clone(&view_model);
        ui.on_panel_activate(move |id| {
            sync_after(&weak, &vm, |model| model.activate_panel_row(id.as_str()));
        });

        let weak = ui.as_weak();
        let vm = Arc::clone(&view_model);
        ui.on_panel_adjust(move |id, delta| {
            sync_after(&weak, &vm, |model| {
                model.adjust_panel_row(id.as_str(), delta)
            });
        });

        let weak = ui.as_weak();
        let vm = Arc::clone(&view_model);
        ui.on_panel_activate_highlighted(move || {
            sync_after(
                &weak,
                &vm,
                LauncherViewModel::activate_highlighted_panel_row,
            );
        });

        let weak = ui.as_weak();
        let vm = Arc::clone(&view_model);
        ui.on_panel_adjust_highlighted(move |delta| {
            sync_after(&weak, &vm, |model| {
                model.adjust_highlighted_panel_row(delta)
            });
        });

        let audio_controller_for_press = Arc::clone(&audio_controller);
        ui.on_hold_to_talk_pressed(move || {
            // Without a running audio entry controller (tests, or audio
            // disabled in config) the button has nothing to drive.
            if let Some(controller) = audio_controller_for_press
                .lock()
                .expect("audio controller mutex poisoned")
                .clone()
            {
                controller.send(AudioEntryCommand::HoldToTalkPressed);
            }
        });

        let audio_controller_for_release = Arc::clone(&audio_controller);
        ui.on_hold_to_talk_released(move || {
            if let Some(controller) = audio_controller_for_release
                .lock()
                .expect("audio controller mutex poisoned")
                .clone()
            {
                controller.send(AudioEntryCommand::HoldToTalkReleased);
            }
        });

        let weak_for_drag = ui.as_weak();
        let window_drag_requests = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let drag_requests = Arc::clone(&window_drag_requests);
        ui.on_begin_window_drag(move || {
            use slint::winit_030::WinitWindowAccessor;
            drag_requests.fetch_add(1, Ordering::Relaxed);
            if let Some(ui) = weak_for_drag.upgrade() {
                ui.window().with_winit_window(|window| {
                    // Unsupported on some platforms; the window then stays
                    // put.
                    let _ = window.drag_window();
                });
            }
        });

        ui.on_show_error_details(|| {
            // TODO(launch-error-details): show the full failure (daemon
            // startup output, RPC error chain, log path) behind the concise
            // status-row message. specs/Slint-Tier1-Launcher-PRD.md "Coding
            // Launch Behavior" requires a concise error with a retry path;
            // the detail view is not specified yet. Until then the button is
            // inert.
        });

        let weak = ui.as_weak();
        let vm = Arc::clone(&view_model);
        let audio_controller_for_stop = Arc::clone(&audio_controller);
        ui.on_desktop_stop_audio(move || {
            if let Some(controller) = audio_controller_for_stop
                .lock()
                .expect("audio controller mutex poisoned")
                .clone()
            {
                controller.send(AudioEntryCommand::StopAudioCapture);
            }
            sync_after(&weak, &vm, LauncherViewModel::stop_desktop_audio_capture);
        });

        let weak = ui.as_weak();
        let vm = Arc::clone(&view_model);
        ui.on_desktop_stop_screen_context(move || {
            sync_after(&weak, &vm, LauncherViewModel::stop_desktop_screen_context);
        });

        let weak = ui.as_weak();
        let vm = Arc::clone(&view_model);
        ui.on_desktop_delete_artifact(move |artifact_id| {
            sync_after(&weak, &vm, |model| {
                model.delete_desktop_capture_artifact(artifact_id.as_str());
            });
        });

        Ok(Self {
            ui,
            view_model,
            animation,
            visible,
            audio_controller,
            configure_native_window,
            window_drag_requests,
        })
    }

    /// Return true when the underlying Slint window is visible.
    pub fn is_visible(&self) -> bool {
        self.ui.window().is_visible()
    }

    /// Expose the underlying Slint window for smoke tests and future host
    /// integrations that need platform-window metadata.
    pub fn window(&self) -> &slint::Window {
        self.ui.window()
    }

    /// The launcher's Slint component, for tests that read its element tree.
    #[doc(hidden)]
    pub fn ui_for_test(&self) -> &LauncherWindow {
        &self.ui
    }

    /// Show the launcher window.
    pub fn show(&self) -> anyhow::Result<()> {
        show_launcher(
            &self.ui,
            &self.visible,
            &self.animation,
            self.configure_native_window,
        )
    }

    /// Show the launcher directly in the requested entry mode.
    pub fn show_entry_mode(&self, mode: LauncherMode) -> anyhow::Result<()> {
        set_launcher_mode_and_focus_prompt(&self.ui, &self.view_model, mode);
        show_launcher(
            &self.ui,
            &self.visible,
            &self.animation,
            self.configure_native_window,
        )
    }

    /// Hide the launcher window.
    pub fn hide(&self) -> anyhow::Result<()> {
        hide_launcher(&self.ui, &self.visible, &self.animation);
        Ok(())
    }

    /// Finish any in-progress hide animation immediately.
    #[doc(hidden)]
    pub fn complete_hide_animation_for_test(&self) {
        hide_launcher_immediately(&self.ui, &self.visible, &self.animation);
    }

    /// Toggle visibility. This is the action bound to the global hotkey.
    pub fn toggle(&self) -> anyhow::Result<()> {
        toggle_launcher(
            &self.ui,
            &self.visible,
            &self.animation,
            self.configure_native_window,
        )
    }

    /// Synthetic hotkey entry point used by tests and by the global hotkey
    /// event bridge.
    pub fn handle_hotkey_activated(&self) -> anyhow::Result<()> {
        self.handle_entry_hotkey_activated(LauncherMode::CodingTask)
    }

    /// Synthetic direct-entry hotkey used by tests for the web-chat shortcut.
    #[doc(hidden)]
    pub fn handle_entry_hotkey_activated(&self, mode: LauncherMode) -> anyhow::Result<()> {
        apply_launcher_hotkey_activation(
            &self.ui,
            &self.view_model,
            &self.visible,
            &self.animation,
            mode,
            self.configure_native_window,
        )
    }

    #[doc(hidden)]
    pub fn animation_phase_for_test(&self) -> LauncherAnimationPhase {
        self.animation.lock().expect("launcher animation mutex poisoned").phase()
    }

    #[doc(hidden)]
    pub fn animation_values_for_test(&self) -> (f32, f32, i64) {
        (
            self.ui.get_animation_opacity(),
            self.ui.get_animation_scale(),
            self.ui.get_animation_duration(),
        )
    }

    #[doc(hidden)]
    pub fn launcher_font_family_for_test(&self) -> String {
        self.ui.get_launcher_font_family().to_string()
    }

    /// How many times a launcher window was placed on this thread (the
    /// first show of each window, never a later one).
    #[doc(hidden)]
    pub fn launcher_placements_for_test(&self) -> u32 {
        LAUNCHER_PLACEMENTS.with(std::cell::Cell::get)
    }

    #[doc(hidden)]
    pub fn launcher_mode_for_test(&self) -> LauncherMode {
        lock_view_model(&self.view_model).launcher_mode()
    }

    /// Exercise a Slint `FocusScope.focus-lost` path under the testing backend,
    /// which does not provide a desktop compositor to take focus away.
    #[doc(hidden)]
    pub fn drive_focus_loss_for_test(&self) {
        self.ui.invoke_drive_focus_loss_for_test();
    }

    /// Return how many prompt submit requests the UI has emitted.
    #[doc(hidden)]
    pub fn submit_count_for_test(&self) -> u64 {
        self.view_model
            .lock()
            .expect("launcher view model mutex poisoned")
            .submit_count()
    }

    /// Return the last prompt submitted through the UI skeleton.
    #[doc(hidden)]
    pub fn last_submitted_prompt_for_test(&self) -> Option<String> {
        self.view_model
            .lock()
            .expect("launcher view model mutex poisoned")
            .last_submitted_prompt()
            .map(str::to_owned)
    }

    #[doc(hidden)]
    pub fn set_prompt_text_for_test(&self, prompt: &str) {
        self.ui.set_prompt_text(prompt.into());
        let mut view_model = lock_view_model(&self.view_model);
        view_model.update_prompt_autocomplete(prompt);
        sync_view_model_to_ui(&self.ui, &view_model);
    }

    #[doc(hidden)]
    pub fn prompt_text_for_test(&self) -> String {
        self.ui.get_prompt_text().to_string()
    }

    #[doc(hidden)]
    pub fn invoke_prompt_changed_for_test(&self, prompt: &str) {
        self.ui.invoke_prompt_changed(prompt.into());
    }

    #[doc(hidden)]
    pub fn invoke_autocomplete_navigate_for_test(&self, delta: i32) {
        self.ui.invoke_autocomplete_navigate(delta);
    }

    #[doc(hidden)]
    pub fn invoke_autocomplete_adjust_count_for_test(&self, delta: i32) -> bool {
        self.ui.invoke_autocomplete_adjust_count(delta)
    }

    #[doc(hidden)]
    pub fn invoke_autocomplete_accept_for_test(&self, prompt: &str) -> String {
        self.ui.invoke_autocomplete_accept(prompt.into()).to_string()
    }

    #[doc(hidden)]
    pub fn autocomplete_row_replacements_for_test(&self) -> Vec<String> {
        collect_model(self.ui.get_autocomplete_rows())
            .into_iter()
            .map(|row| row.replacement.to_string())
            .collect()
    }

    #[doc(hidden)]
    pub fn autocomplete_rows_for_test(&self) -> Vec<(String, String, bool)> {
        collect_model(self.ui.get_autocomplete_rows())
            .into_iter()
            .map(|row| (row.label.to_string(), row.kind.to_string(), row.highlighted))
            .collect()
    }

    #[doc(hidden)]
    pub fn autocomplete_visible_for_test(&self) -> bool {
        self.ui.get_autocomplete_visible()
    }

    #[doc(hidden)]
    pub fn autocomplete_ghost_text_for_test(&self) -> String {
        let prompt = self.ui.get_prompt_text();
        lock_view_model(&self.view_model).autocomplete_ghost_text(prompt.as_str())
    }

    #[doc(hidden)]
    pub fn mention_chips_for_test(&self) -> Vec<(String, String)> {
        collect_model(self.ui.get_mention_chips())
            .into_iter()
            .map(|chip| (chip.kind.to_string(), chip.label.to_string()))
            .collect()
    }

    #[doc(hidden)]
    pub fn invoke_mention_remove_for_test(&self, index: i32) -> String {
        let next = self.ui.invoke_mention_remove(index);
        self.ui.set_prompt_text(next.clone());
        next.to_string()
    }

    /// `(agents, agents_from_prompt, services, services_from_prompt, profile)`.
    #[doc(hidden)]
    pub fn toolbar_summary_for_test(&self) -> (String, bool, String, bool, String) {
        let (agents, agents_from_prompt) = lock_view_model(&self.view_model).agent_summary();
        (
            agents,
            agents_from_prompt,
            self.ui.get_service_summary().to_string(),
            self.ui.get_service_summary_from_prompt(),
            self.ui.get_profile_label().to_string(),
        )
    }

    /// `(workspace, manager model)` shown in the task-mode toolbar.
    #[doc(hidden)]
    pub fn task_toolbar_for_test(&self) -> (String, String) {
        (
            self.ui.get_workspace_label().to_string(),
            self.ui.get_manager_label().to_string(),
        )
    }

    #[doc(hidden)]
    pub fn window_drag_requests_for_test(&self) -> usize {
        self.window_drag_requests.load(Ordering::Relaxed)
    }

    #[doc(hidden)]
    pub fn invoke_hold_to_talk_for_test(&self, pressed: bool) {
        if pressed {
            self.ui.invoke_hold_to_talk_pressed();
        } else {
            self.ui.invoke_hold_to_talk_released();
        }
    }

    #[doc(hidden)]
    pub fn invoke_panel_toggle_for_test(&self, kind: &str) {
        self.ui.invoke_panel_toggle(kind.into());
    }

    #[doc(hidden)]
    pub fn invoke_panel_navigate_for_test(&self, delta: i32) {
        self.ui.invoke_panel_navigate(delta);
    }

    #[doc(hidden)]
    pub fn invoke_panel_activate_for_test(&self, id: &str) {
        self.ui.invoke_panel_activate(id.into());
    }

    #[doc(hidden)]
    pub fn invoke_panel_adjust_for_test(&self, id: &str, delta: i32) {
        self.ui.invoke_panel_adjust(id.into(), delta);
    }

    #[doc(hidden)]
    pub fn invoke_panel_activate_highlighted_for_test(&self) {
        self.ui.invoke_panel_activate_highlighted();
    }

    #[doc(hidden)]
    pub fn invoke_panel_adjust_highlighted_for_test(&self, delta: i32) {
        self.ui.invoke_panel_adjust_highlighted(delta);
    }

    #[doc(hidden)]
    pub fn invoke_panel_back_for_test(&self) {
        self.ui.invoke_panel_back();
    }

    #[doc(hidden)]
    pub fn invoke_panel_close_for_test(&self) {
        self.ui.invoke_panel_close();
    }

    #[doc(hidden)]
    pub fn focus_panel_for_test(&self) {
        self.ui.invoke_focus_panel_for_test();
    }

    #[doc(hidden)]
    pub fn panel_kind_for_test(&self) -> String {
        self.ui.get_panel_kind().to_string()
    }

    /// `(id, value, checked, enabled, highlighted)` for each panel row.
    #[doc(hidden)]
    pub fn panel_rows_for_test(&self) -> Vec<(String, String, bool, bool, bool)> {
        collect_model(self.ui.get_panel_rows())
            .into_iter()
            .map(|row| {
                (
                    row.id.to_string(),
                    row.value.to_string(),
                    row.checked,
                    row.enabled,
                    row.highlighted,
                )
            })
            .collect()
    }

    #[doc(hidden)]
    pub fn selected_repo_for_test(&self) -> String {
        lock_view_model(&self.view_model).selected_repo_id().to_owned()
    }

    #[doc(hidden)]
    pub fn selected_branch_for_test(&self) -> String {
        lock_view_model(&self.view_model).selected_branch_id().to_owned()
    }

    #[doc(hidden)]
    pub fn advanced_options_for_test(&self) -> AdvancedOptions {
        lock_view_model(&self.view_model).advanced_options().clone()
    }

    #[doc(hidden)]
    pub fn chat_options_for_test(&self) -> ChatOptions {
        lock_view_model(&self.view_model).chat_options().clone()
    }

    #[doc(hidden)]
    pub fn invoke_request_submit_for_test(&self, prompt: &str) {
        self.ui.invoke_request_submit(prompt.into());
    }

    #[doc(hidden)]
    pub fn submission_retryable_for_test(&self) -> bool {
        self.ui.get_submission_retryable()
    }

    #[doc(hidden)]
    pub fn window_logical_height_for_test(&self) -> f32 {
        self.ui.get_preferred_window_height()
    }

    #[doc(hidden)]
    pub fn submission_error_for_test(&self) -> String {
        self.ui.get_submission_error().to_string()
    }

    #[doc(hidden)]
    pub fn submitting_for_test(&self) -> bool {
        self.ui.get_submitting()
    }

    #[doc(hidden)]
    pub fn set_audio_controller_for_test(&self, audio_controller: AudioEntryController) {
        *self.audio_controller.lock().expect("audio controller mutex poisoned") =
            Some(audio_controller);
    }

    fn set_audio_controller(&self, audio_controller: AudioEntryController) {
        *self.audio_controller.lock().expect("audio controller mutex poisoned") =
            Some(audio_controller);
    }

    #[doc(hidden)]
    pub fn apply_audio_entry_event_for_test(&self, event: AudioEntryEvent) {
        apply_audio_event_to_launcher(
            &self.ui,
            &self.view_model,
            &self.visible,
            &self.animation,
            self.configure_native_window,
            &event,
        );
    }

    #[doc(hidden)]
    pub fn set_desktop_screen_context_for_test(
        &self,
        mode: DesktopScreenContextMode,
        target_label: &str,
    ) {
        {
            let mut view_model = lock_view_model(&self.view_model);
            view_model.set_desktop_screen_context_for_visual_capture(mode, target_label);
            sync_view_model_to_ui(&self.ui, &view_model);
        }
    }

    #[doc(hidden)]
    pub fn add_desktop_capture_artifact_for_test(
        &self,
        id: &str,
        label: &str,
        detail: &str,
        delete_eligible: bool,
    ) {
        {
            let mut view_model = lock_view_model(&self.view_model);
            view_model.add_desktop_capture_artifact_for_visual_capture(
                id,
                label,
                detail,
                delete_eligible,
            );
            sync_view_model_to_ui(&self.ui, &view_model);
        }
    }

    #[doc(hidden)]
    pub fn invoke_desktop_stop_audio_for_test(&self) {
        self.ui.invoke_desktop_stop_audio();
    }

    #[doc(hidden)]
    pub fn invoke_desktop_stop_screen_context_for_test(&self) {
        self.ui.invoke_desktop_stop_screen_context();
    }

    #[doc(hidden)]
    pub fn invoke_desktop_delete_artifact_for_test(&self, artifact_id: &str) {
        self.ui.invoke_desktop_delete_artifact(artifact_id.into());
    }

    #[doc(hidden)]
    pub fn desktop_disclosure_for_test(&self) -> DesktopDisclosureSnapshotForTest {
        (
            self.ui.get_desktop_audio_mode_label().to_string(),
            self.ui.get_desktop_audio_state_label().to_string(),
            self.ui.get_desktop_screen_mode_label().to_string(),
            self.ui.get_desktop_context_target_label().to_string(),
            collect_model(self.ui.get_desktop_capture_events())
                .into_iter()
                .map(|event| (event.label.to_string(), event.detail.to_string()))
                .collect(),
            collect_model(self.ui.get_desktop_capture_artifacts())
                .into_iter()
                .map(|artifact| (artifact.id.to_string(), artifact.delete_eligible))
                .collect(),
        )
    }

    fn weak(&self) -> slint::Weak<LauncherWindow> {
        self.ui.as_weak()
    }

    fn view_model_state(&self) -> Arc<Mutex<LauncherViewModel>> {
        Arc::clone(&self.view_model)
    }

    fn visible_state(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.visible)
    }

    fn animation_state(&self) -> Arc<Mutex<LauncherAnimationController>> {
        Arc::clone(&self.animation)
    }
}

/// Fraction of the monitor height above the composer's top edge. The window
/// grows downward with its content, so it starts high, like other launchers.
const LAUNCHER_TOP_FRACTION: f64 = 0.2;

thread_local! {
    /// How many times this thread placed a launcher window; read by tests.
    static LAUNCHER_PLACEMENTS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// Center the composer horizontally and pin its top edge near the top of the
/// monitor, so growing content (autocomplete, panels) has room below.
/// Wayland compositors ignore client positioning; there the compositor
/// decides.
fn place_launcher_window(window: &slint::Window) {
    use slint::winit_030::{WinitWindowAccessor, winit::dpi::LogicalPosition};

    window.with_winit_window(|winit_window| {
        let Some(monitor) =
            winit_window.current_monitor().or_else(|| winit_window.primary_monitor())
        else {
            return;
        };
        let scale = monitor.scale_factor();
        let origin = monitor.position().to_logical::<f64>(scale);
        let size = monitor.size().to_logical::<f64>(scale);
        let x = origin.x + (size.width - DEFAULT_WINDOW_WIDTH as f64) / 2.0;
        let y = origin.y + size.height * LAUNCHER_TOP_FRACTION;
        winit_window.set_outer_position(LogicalPosition::new(x, y));
    });
}

fn configure_launcher_visuals(ui: &LauncherWindow) {
    let visual_config = launcher_visual_config();
    ui.set_launcher_font_family(visual_config.font_family.into());
    // The window follows the system appearance; AH_BACKGROUND_THEME=dark|light
    // pins it.
    if let Ok(theme) = env::var("AH_BACKGROUND_THEME") {
        ui.global::<Theme>().set_override(theme.into());
    }
}

fn sync_view_model_to_ui(ui: &LauncherWindow, view_model: &LauncherViewModel) {
    ui.set_launcher_mode(view_model.launcher_mode().as_str().into());
    ui.set_autocomplete_visible(view_model.autocomplete_visible());
    ui.set_autocomplete_rows(to_model(
        view_model.autocomplete_options().into_iter().map(to_autocomplete_row).collect(),
    ));
    ui.set_mention_chips(to_model(
        view_model.mention_chips().into_iter().map(to_mention_chip).collect(),
    ));
    ui.set_workspace_label(view_model.workspace_label().into());
    ui.set_manager_label(view_model.manager_model_label().into());
    let (service_summary, services_from_prompt) = view_model.service_summary();
    ui.set_service_summary(service_summary.into());
    ui.set_service_summary_from_prompt(services_from_prompt);
    ui.set_profile_label(view_model.profile_label().into());
    ui.set_panel_kind(view_model.panel().map(LauncherPanel::as_str).unwrap_or_default().into());
    ui.set_panel_title(view_model.panel_title().into());
    ui.set_panel_can_back(view_model.panel_can_go_back());
    ui.set_panel_footer(view_model.panel_footer().into());
    ui.set_panel_rows(to_model(
        view_model.panel_rows().into_iter().map(to_panel_row).collect(),
    ));
    ui.set_desktop_audio_mode_label(view_model.desktop_audio_mode().label().into());
    ui.set_desktop_audio_state_label(view_model.desktop_audio_state().label().into());
    ui.set_desktop_audio_state_tone(view_model.desktop_audio_state().tone().into());
    ui.set_desktop_audio_stop_enabled(view_model.desktop_audio_stop_enabled());
    ui.set_desktop_screen_mode_label(view_model.desktop_screen_context_mode().label().into());
    ui.set_desktop_context_target_label(view_model.desktop_context_target_label().into());
    ui.set_desktop_screen_stop_enabled(view_model.desktop_screen_context_stop_enabled());
    ui.set_desktop_capture_events(to_model(
        view_model
            .desktop_capture_events()
            .into_iter()
            .map(to_desktop_capture_event_row)
            .collect(),
    ));
    ui.set_desktop_capture_artifacts(to_model(
        view_model
            .desktop_capture_artifacts()
            .into_iter()
            .map(to_desktop_capture_artifact_row)
            .collect(),
    ));
    ui.set_submission_error(view_model.launch_error().unwrap_or_default().into());
    ui.set_submission_retryable(view_model.launch_error_retryable());
    ui.set_submission_notice(view_model.launch_notice().unwrap_or_default().into());
    ui.set_submission_notice_tone(view_model.launch_notice_tone().into());
    ui.set_submitting(view_model.submitting());
}

/// Apply a view-model change from a UI callback and push the result back to
/// the window.
fn sync_after<R>(
    weak: &slint::Weak<LauncherWindow>,
    view_model: &Arc<Mutex<LauncherViewModel>>,
    update: impl FnOnce(&mut LauncherViewModel) -> R,
) -> R {
    let mut view_model = lock_view_model(view_model);
    let result = update(&mut view_model);
    if let Some(ui) = weak.upgrade() {
        sync_view_model_to_ui(&ui, &view_model);
    }
    result
}

fn lock_view_model(
    view_model: &Arc<Mutex<LauncherViewModel>>,
) -> std::sync::MutexGuard<'_, LauncherViewModel> {
    view_model.lock().expect("launcher view model mutex poisoned")
}

fn spawn_submission(
    params: TaskLaunchParams,
    launch_client: Arc<dyn Tier1LaunchClient>,
    view_model: Arc<Mutex<LauncherViewModel>>,
    weak: slint::Weak<LauncherWindow>,
    visible: Arc<AtomicBool>,
    animation: Arc<Mutex<LauncherAnimationController>>,
) {
    std::thread::spawn(move || {
        let result = block_on_launch(launch_client, params);
        let _ = slint::invoke_from_event_loop(move || {
            complete_submission(result, view_model, weak, visible, animation);
        });
    });
}

fn complete_submission(
    result: Result<(), String>,
    view_model: Arc<Mutex<LauncherViewModel>>,
    weak: slint::Weak<LauncherWindow>,
    visible: Arc<AtomicBool>,
    animation: Arc<Mutex<LauncherAnimationController>>,
) {
    if let Some(ui) = weak.upgrade() {
        {
            let mut view_model = lock_view_model(&view_model);
            match &result {
                Ok(()) => {
                    view_model.mark_submission_succeeded();
                    view_model.update_prompt_autocomplete("");
                    ui.set_prompt_text(SharedString::new());
                }
                Err(err) => view_model.mark_launch_failed(err.clone()),
            }
            sync_view_model_to_ui(&ui, &view_model);
        }
        if result.is_ok() {
            hide_launcher(&ui, &visible, &animation);
        }
    }
}

fn block_on_launch(
    launch_client: Arc<dyn Tier1LaunchClient>,
    params: TaskLaunchParams,
) -> Result<(), String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|err| format!("failed to create Tier-1 submission runtime: {err}"))?;
    runtime.block_on(launch_client.launch_task(params))
}

#[doc(hidden)]
pub async fn submit_task_via_session_launcher(
    task_manager: &dyn TaskManager,
    session_launcher: &dyn Tier1SessionLauncher,
    params: TaskLaunchParams,
) -> Result<(), String> {
    let result = session_launcher.launch_via_task_manager(task_manager, params).await;
    session_launch_result_to_submission_result(result)
}

fn session_launch_result_to_submission_result(result: TaskLaunchResult) -> Result<(), String> {
    match result {
        TaskLaunchResult::Success { session_ids, .. } if session_ids.is_empty() => {
            Err("Tier-2 session launcher succeeded without reporting a session id".to_owned())
        }
        TaskLaunchResult::Success { .. } => Ok(()),
        TaskLaunchResult::Failure { error } => {
            Err(format!("Tier-2 session launch failed: {error}"))
        }
    }
}

#[cfg(unix)]
async fn submit_task_to_daemon(params: TaskLaunchParams) -> Result<(), String> {
    let config = DaemonSubmitConfig {
        pid_file_path: tier1_daemon_pid_file_path(),
        control_sock_path: tier1_daemon_control_socket_path(),
        ah_bin: env::var_os("AH_BACKGROUND_AH_BIN").unwrap_or_else(|| OsString::from("ah")),
    };
    submit_task_to_daemon_with(&config, params, build_tier1_session_launcher).await
}

/// Where the on-demand daemon spawn looks for and starts the daemon.
#[cfg(unix)]
#[doc(hidden)]
#[derive(Debug, Clone)]
pub struct DaemonSubmitConfig {
    pub pid_file_path: PathBuf,
    pub control_sock_path: PathBuf,
    /// The `ah` executable the spawn runs.
    pub ah_bin: OsString,
}

/// Submit `params` through the real `ensure_daemon_running` (which spawns the
/// hidden `ah daemon serve --daemon-child` when no daemon runs) and the
/// control-socket RPC. `build_launcher` makes the terminal-multiplexer side,
/// which tests replace.
#[cfg(unix)]
#[doc(hidden)]
pub async fn submit_task_to_daemon_with(
    config: &DaemonSubmitConfig,
    params: TaskLaunchParams,
    build_launcher: impl FnOnce() -> Result<Box<dyn Tier1SessionLauncher>, String>,
) -> Result<(), String> {
    let pid_file_path = config.pid_file_path.clone();
    let control_sock_path = config.control_sock_path.clone();
    let ah_bin = config.ah_bin.clone();
    let log_file = pid_file_path.with_extension("log");
    let mut spawn_env: Vec<(OsString, OsString)> = env::vars_os().collect();
    spawn_env.push((
        OsString::from("AH_DAEMON_PID_FILE"),
        pid_file_path.clone().into_os_string(),
    ));
    spawn_env.push((
        OsString::from("AH_DAEMON_CONTROL_SOCK"),
        control_sock_path.clone().into_os_string(),
    ));

    let opts = ah_server::EnsureDaemonOptions {
        pid_file_path,
        control_sock_path,
        spawn_args: vec![
            ah_bin,
            OsString::from("--log-file"),
            log_file.into_os_string(),
            // The on-demand spawn's argv, shared by every internal spawner:
            // the hidden `ah daemon serve`, whose `--daemon-child` keeps the
            // deprecation banner meant for a person out of the daemon's log
            // (specs/Auto-Daemonization.md AD-AREQ7).
            OsString::from("daemon"),
            OsString::from("serve"),
            OsString::from("--daemon-child"),
        ],
        spawn_env,
        expected_version: None,
        version_match: ah_server::client::PayloadVersionMatch::Exact,
        overall_timeout: Duration::from_secs(10),
        launchd_registration: None,
    };

    let stream = ah_server::ensure_daemon_running(opts)
        .await
        .map_err(|err| format!("ensuring unified daemon is running: {err}"))?;
    let task_manager = ah_server::rpc::client::RpcTaskManager::connect(stream)
        .await
        .map_err(|err| format!("connecting RpcTaskManager to daemon control socket: {err}"))?;
    let session_launcher = build_launcher()?;
    submit_task_via_session_launcher(&*task_manager, session_launcher.as_ref(), params).await
}

#[cfg(unix)]
fn build_tier1_session_launcher() -> Result<Box<dyn Tier1SessionLauncher>, String> {
    let terminal_envs = ah_mux::detection::detect_terminal_environments();
    let multiplexer_preference =
        match ah_tui_multiplexer::determine_multiplexer_choice(&terminal_envs) {
            ah_tui_multiplexer::MultiplexerChoice::InSupportedMultiplexer(mux) => mux,
            ah_tui_multiplexer::MultiplexerChoice::InSupportedTerminal
            | ah_tui_multiplexer::MultiplexerChoice::UnsupportedEnvironment => {
                ah_domain_types::MultiplexerType::Tmux
            }
        };
    let multiplexer_label = format!("{multiplexer_preference:?}");
    let mux = ah_tui_multiplexer::build_multiplexer(multiplexer_preference).map_err(|err| {
        format!("building Tier-1 session launcher multiplexer {multiplexer_label}: {err}")
    })?;
    if !mux.is_available() {
        return Err(format!(
            "Tier-1 session launcher multiplexer '{}' is not available",
            mux.id()
        ));
    }
    Ok(Box::new(ah_tui_multiplexer::SessionLauncher::new(
        mux, None,
    )))
}

// Every platform: the PID file's directory also anchors the instance lock,
// the activity feeds and the app-path record, which run everywhere. Only the
// control socket (below) is Unix-only.
fn tier1_daemon_pid_file_path() -> PathBuf {
    env::var_os("AH_DAEMON_PID_FILE")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(ah_server::paths::default_pid_file_path)
}

#[cfg(unix)]
fn tier1_daemon_control_socket_path() -> PathBuf {
    env::var_os("AH_DAEMON_CONTROL_SOCK")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(ah_server::paths::default_control_socket_path)
}

#[cfg(not(unix))]
async fn submit_task_to_daemon(_params: TaskLaunchParams) -> Result<(), String> {
    Err("Tier-1 daemon submission is only supported on Unix platforms".to_owned())
}

fn to_model<T: Clone + 'static>(items: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(items))
}

fn collect_model<T: Clone + 'static>(model: ModelRc<T>) -> Vec<T> {
    (0..model.row_count()).filter_map(|index| model.row_data(index)).collect()
}

fn to_autocomplete_row(option: AutocompleteOptionView) -> AutocompleteRow {
    AutocompleteRow {
        label: shared(option.label),
        detail: shared(option.detail),
        replacement: shared(option.replacement),
        kind: option.kind.as_str().into(),
        kind_label: option.kind.label().into(),
        highlighted: option.highlighted,
    }
}

fn to_mention_chip(chip: MentionChipView) -> MentionChip {
    MentionChip {
        label: shared(chip.label),
        kind: chip.kind.as_str().into(),
    }
}

fn to_panel_row(row: PanelRowView) -> PanelRow {
    PanelRow {
        id: shared(row.id),
        label: shared(row.label),
        value: shared(row.value),
        detail: shared(row.detail),
        kind: row.kind.as_str().into(),
        checked: row.checked,
        enabled: row.enabled,
        tone: row.tone.into(),
        highlighted: row.highlighted,
    }
}

fn to_desktop_capture_event_row(event: DesktopCaptureEventView) -> DesktopCaptureEventRow {
    DesktopCaptureEventRow {
        label: shared(event.label),
        detail: shared(event.detail),
        tone: shared(event.tone),
    }
}

fn to_desktop_capture_artifact_row(
    artifact: DesktopCaptureArtifactView,
) -> DesktopCaptureArtifactRow {
    DesktopCaptureArtifactRow {
        id: shared(artifact.id),
        label: shared(artifact.label),
        detail: shared(artifact.detail),
        retention_label: shared(artifact.retention_label),
        delete_eligible: artifact.delete_eligible,
    }
}

fn shared(value: String) -> SharedString {
    value.into()
}

fn hide_launcher(
    ui: &LauncherWindow,
    visible: &AtomicBool,
    animation: &Arc<Mutex<LauncherAnimationController>>,
) {
    let effect = animation.lock().expect("launcher animation mutex poisoned").hide();
    if let Err(err) = apply_launcher_animation_effect(ui, visible, animation, effect, false) {
        write_diagnostic(format_args!(
            "ah-background failed to hide launcher window: {err:#}"
        ));
    }
}

fn hide_launcher_immediately(
    ui: &LauncherWindow,
    visible: &AtomicBool,
    animation: &Arc<Mutex<LauncherAnimationController>>,
) {
    let effect = animation.lock().expect("launcher animation mutex poisoned").complete_hide_now();
    if let Err(err) = apply_launcher_animation_effect(ui, visible, animation, effect, false) {
        write_diagnostic(format_args!(
            "ah-background failed to hide launcher window: {err:#}"
        ));
    }
}

fn toggle_launcher(
    ui: &LauncherWindow,
    visible: &AtomicBool,
    animation: &Arc<Mutex<LauncherAnimationController>>,
    configure_native_window: bool,
) -> anyhow::Result<()> {
    let effect = animation.lock().expect("launcher animation mutex poisoned").toggle();
    apply_launcher_animation_effect(ui, visible, animation, effect, configure_native_window)
}

fn show_launcher(
    ui: &LauncherWindow,
    visible: &AtomicBool,
    animation: &Arc<Mutex<LauncherAnimationController>>,
    configure_native_window: bool,
) -> anyhow::Result<()> {
    let effect = animation.lock().expect("launcher animation mutex poisoned").show();
    apply_launcher_animation_effect(ui, visible, animation, effect, configure_native_window)
}

fn set_launcher_mode_and_focus_prompt(
    ui: &LauncherWindow,
    view_model: &Arc<Mutex<LauncherViewModel>>,
    mode: LauncherMode,
) {
    {
        let mut view_model = lock_view_model(view_model);
        view_model.set_launcher_mode(mode);
        sync_view_model_to_ui(ui, &view_model);
    }
    ui.invoke_focus_prompt_for_test();
}

fn apply_launcher_hotkey_activation(
    ui: &LauncherWindow,
    view_model: &Arc<Mutex<LauncherViewModel>>,
    visible: &AtomicBool,
    animation: &Arc<Mutex<LauncherAnimationController>>,
    mode: LauncherMode,
    configure_native_window: bool,
) -> anyhow::Result<()> {
    if visible.load(Ordering::SeqCst) && lock_view_model(view_model).launcher_mode() == mode {
        hide_launcher(ui, visible, animation);
        return Ok(());
    }

    set_launcher_mode_and_focus_prompt(ui, view_model, mode);
    show_launcher(ui, visible, animation, configure_native_window)
}

fn apply_launcher_animation_effect(
    ui: &LauncherWindow,
    visible: &AtomicBool,
    animation: &Arc<Mutex<LauncherAnimationController>>,
    effect: LauncherAnimationEffect,
    configure_native_window: bool,
) -> anyhow::Result<()> {
    visible.store(effect.logical_visible, Ordering::SeqCst);
    match effect.kind {
        LauncherAnimationEffectKind::None => {}
        LauncherAnimationEffectKind::CompleteShow => {}
        LauncherAnimationEffectKind::ShowWindow => {
            ui.set_animation_duration(0);
            ui.set_animation_opacity(effect.start_opacity);
            ui.set_animation_scale(effect.start_scale);
            if let Err(err) = ui.show() {
                recover_hidden_after_animation_error(ui, visible, animation);
                return Err(err).context("failed to show launcher window");
            }
            // The window (re)appears: a read-back confirm view it shows arms
            // again from now, and a press begun before counts for nothing.
            ui.invoke_read_back_rearm();
            configure_launcher_visuals(ui);
            // Placed once: later shows keep wherever the user dragged it.
            if !ui.get_window_placed() {
                if configure_native_window {
                    place_launcher_window(ui.window());
                }
                LAUNCHER_PLACEMENTS.with(|count| count.set(count.get() + 1));
                ui.set_window_placed(true);
            }
            if configure_native_window {
                let translucent = native_window::supports_vibrancy();
                ui.global::<Theme>().set_translucent(translucent);
                if translucent {
                    use slint::winit_030::WinitWindowAccessor;
                    // Blur what is behind the window, as Spotlight does; the
                    // card is drawn translucent on top of it.
                    ui.window().with_winit_window(|window| window.set_blur(true));
                }
                if let Err(err) = native_window::configure_launcher_window(ui.window()) {
                    recover_hidden_after_animation_error(ui, visible, animation);
                    return Err(err);
                }
            }
            ui.window().request_redraw();
            ui.set_animation_duration(duration_to_slint_ms(effect.duration));
            ui.set_animation_opacity(effect.target_opacity);
            ui.set_animation_scale(effect.target_scale);
            if let Some(deadline) = effect.deadline_after {
                schedule_show_animation_completion(
                    ui.as_weak(),
                    Arc::clone(animation),
                    deadline,
                    effect.transition_id,
                );
            }
        }
        LauncherAnimationEffectKind::StartHide => {
            // Going away: no press begun before counts after.
            ui.invoke_read_back_rearm();
            ui.set_animation_duration(duration_to_slint_ms(effect.duration));
            ui.set_animation_opacity(effect.target_opacity);
            ui.set_animation_scale(effect.target_scale);
            if let Some(deadline) = effect.deadline_after {
                schedule_hide_animation_completion(
                    ui.as_weak(),
                    Arc::clone(animation),
                    deadline,
                    effect.transition_id,
                );
            }
        }
        LauncherAnimationEffectKind::CompleteHide => {
            ui.set_animation_duration(0);
            ui.set_animation_opacity(effect.target_opacity);
            ui.set_animation_scale(effect.target_scale);
            ui.hide().context("failed to hide launcher window")?;
        }
    }
    Ok(())
}

fn recover_hidden_after_animation_error(
    ui: &LauncherWindow,
    visible: &AtomicBool,
    animation: &Arc<Mutex<LauncherAnimationController>>,
) {
    let recovery = animation.lock().expect("launcher animation mutex poisoned").complete_hide_now();
    if let Err(err) = apply_launcher_animation_effect(ui, visible, animation, recovery, false) {
        write_diagnostic(format_args!(
            "ah-background failed to recover hidden launcher state: {err:#}"
        ));
    }
}

fn duration_to_slint_ms(duration: Duration) -> i64 {
    i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
}

fn schedule_show_animation_completion(
    ui: slint::Weak<LauncherWindow>,
    animation: Arc<Mutex<LauncherAnimationController>>,
    deadline: Duration,
    transition_id: u64,
) {
    slint::Timer::single_shot(deadline, move || {
        let Some(ui) = ui.upgrade() else {
            return;
        };
        let effect = animation
            .lock()
            .expect("launcher animation mutex poisoned")
            .finish_show(transition_id);
        if effect.kind == LauncherAnimationEffectKind::CompleteShow {
            ui.set_animation_duration(0);
            ui.set_animation_opacity(effect.target_opacity);
            ui.set_animation_scale(effect.target_scale);
        }
    });
}

fn schedule_hide_animation_completion(
    ui: slint::Weak<LauncherWindow>,
    animation: Arc<Mutex<LauncherAnimationController>>,
    deadline: Duration,
    transition_id: u64,
) {
    slint::Timer::single_shot(deadline, move || {
        let Some(ui) = ui.upgrade() else {
            return;
        };
        let effect = animation
            .lock()
            .expect("launcher animation mutex poisoned")
            .finish_hide(transition_id);
        if effect.kind == LauncherAnimationEffectKind::CompleteHide {
            ui.set_animation_duration(0);
            ui.set_animation_opacity(effect.target_opacity);
            ui.set_animation_scale(effect.target_scale);
            let _ = ui.hide();
        }
    });
}

/// Run the Tier-1 launcher until the Slint event loop exits.
///
/// On Linux, native GUI modes require an entered, independently driven Tokio
/// runtime: Slint's main-thread appearance watcher uses the Tokio-backed zbus
/// selected by this application's features. The executable owns a bounded
/// runtime for this lifetime; library callers retain control of their runtime.
pub fn run(config: Tier1Config) -> anyhow::Result<()> {
    match config.mode.clone() {
        Tier1Mode::Run => {
            record_full_app_binary();
            run_until_quit(config)
        }
        Tier1Mode::VerifyHotkeyX11 { timeout } => verify_hotkey_x11(config, timeout),
        Tier1Mode::MeasureIdleCpu { duration } => measure_idle_cpu(config, duration),
        Tier1Mode::MeasureAudioFootprint { duration } => measure_audio_footprint(config, duration),
        Tier1Mode::MeasureTtfp { cycles, timeout } => measure_ttfp(config, cycles, timeout),
        Tier1Mode::CaptureVisuals { output_dir } => capture_visuals(output_dir),
        Tier1Mode::Preview { scenario } => preview_scenario(&scenario),
        Tier1Mode::PreviewNotification { link } => preview_notification(link),
        Tier1Mode::CaptureTrayGallery { output } => capture_tray_gallery(&output),
        Tier1Mode::CaptureFleetPopup { output_dir } => fleet_popup::capture_fleet_popup(output_dir),
        Tier1Mode::Install {
            binary_path,
            appimage,
            extract_base,
        } => {
            record_full_app_binary();
            install_autostart(binary_path, appimage, extract_base)
        }
        Tier1Mode::Uninstall => uninstall_autostart(),
        Tier1Mode::Quit => match quit_request::request_quit()? {
            quit_request::QuitRequestOutcome::Signalled => Ok(()),
            outcome @ quit_request::QuitRequestOutcome::NoInstance => {
                Err(anyhow!("{}", outcome.message()))
            }
        },
        Tier1Mode::Help => print_usage(),
    }
}

/// Write [`USAGE`] to stdout. A write failure (for example a closed pipe) is
/// returned rather than panicking, as `println!` would.
fn print_usage() -> anyhow::Result<()> {
    use std::io::Write;

    let mut stdout = std::io::stdout().lock();
    stdout
        .write_all(USAGE.as_bytes())
        .context("failed to write ah-background usage to stdout")?;
    stdout.flush().context("failed to flush ah-background usage to stdout")
}

#[cfg(feature = "tray")]
fn installed_dark_appearance(launcher: &slint::Weak<LauncherWindow>) -> bool {
    launcher.upgrade().is_some_and(|ui| ui.get_system_dark())
}

/// Run as a menu-bar app on macOS: the tray icon is the only presence, with
/// no Dock icon, app switcher entry, or app menu (and so no stray Cmd-Q).
/// Must run before the first window is created.
fn select_resident_launcher_backend() -> anyhow::Result<()> {
    #[cfg(target_os = "macos")]
    {
        use slint::winit_030::{
            SlintEvent,
            winit::{
                event_loop::EventLoop,
                platform::macos::{ActivationPolicy, EventLoopBuilderExtMacOS},
            },
        };
        let mut event_loop = EventLoop::<SlintEvent>::with_user_event();
        event_loop
            .with_activation_policy(ActivationPolicy::Accessory)
            .with_default_menu(false);
        slint::BackendSelector::new()
            .backend_name("winit".into())
            .with_winit_event_loop_builder(event_loop)
            .select()
            .map_err(|err| anyhow!("failed to select the Slint winit backend: {err}"))?;
    }
    Ok(())
}

/// Where the tray records the feedback requests it has announced: next to the
/// daemon's PID file.
fn tier1_announced_feedback_path() -> PathBuf {
    tier1_daemon_pid_file_path().with_file_name("ah-background-announced-feedback.json")
}

/// Where the resident launcher records that an instance is running: next
/// to the daemon's PID file, or `AH_BACKGROUND_INSTANCE_LOCK`.
fn tier1_instance_lock_path() -> PathBuf {
    ah_server::paths::background_instance_lock_path()
}

/// Take the resident launcher's instance lock, or `None` when another
/// instance holds it. One instance owns the hotkeys and the only tray icon,
/// so the GUI, login autostart and a terminal can all start Tier 1 safely.
fn acquire_tier1_instance_lock(path: &std::path::Path) -> anyhow::Result<Option<std::fs::File>> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
    }
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)
        .with_context(|| format!("opening the instance lock {}", path.display()))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(err)) => {
            Err(err).with_context(|| format!("locking {}", path.display()))
        }
    }
}

fn run_until_quit(config: Tier1Config) -> anyhow::Result<()> {
    let lock_path = tier1_instance_lock_path();
    let Some(_instance_lock) = acquire_tier1_instance_lock(&lock_path)? else {
        write_diagnostic(format_args!(
            "ah-background is already running (instance lock {})",
            lock_path.display()
        ));
        return Ok(());
    };
    select_resident_launcher_backend()?;
    let controller = LauncherController::new()?;
    let (audio_event_tx, audio_event_rx) = mpsc::channel();
    let (tray_update_tx, tray_update_rx) = mpsc::channel::<tray::TrayUpdate>();
    let saved_always_on = always_on::read_saved();
    let mut voice = config.voice.clone();
    voice.always_on_enabled = always_on::initially_enabled(
        voice.always_on_explicit.then_some(voice.always_on_enabled),
        saved_always_on,
    );
    // An always-on command is read back on this device and creates a task
    // only on a person's own "Run task" there: in a notification of an
    // allowlisted server, or else in the launcher's confirm view.
    let confirm_view = Arc::new(LauncherConfirmPresenter::new(&controller));
    confirm_view.install(&controller.ui);
    let audio_controller = AudioEntryController::spawn_with_confirm_view(
        voice.clone(),
        audio_event_tx,
        Arc::new(AhCliAudioCommandRunner::from_env()),
        confirm_view,
    );
    controller.set_audio_controller(audio_controller.clone());
    let always_on_switch = always_on::AlwaysOnSwitch::new(
        tray::ListeningMenu {
            enabled: voice.always_on_enabled,
            phrase: voice.leader_phrase(),
            managed: saved_always_on.managed,
        },
        audio_controller.clone(),
        tray_update_tx.clone(),
    );
    // What the user is doing, for the self-relaunch's idle decision.
    let activity = self_relaunch::ActivityTracker::default();
    let _audio_event_thread = spawn_audio_event_dispatcher(
        audio_event_rx,
        activity.clone(),
        tray_update_tx.clone(),
        controller.weak(),
        controller.view_model_state(),
        controller.visible_state(),
        controller.animation_state(),
    );

    let _hotkeys = RegisteredLauncherShortcuts::new(
        shortcuts::read_quick_launch(),
        config.coding_hotkey()?,
        config.chat_hotkey()?,
        config.hold_to_talk_hotkey()?,
        LauncherShortcutContext {
            launcher: controller.weak(),
            view_model: controller.view_model_state(),
            visible: controller.visible_state(),
            animation: controller.animation_state(),
            audio_controller,
            activity: activity.clone(),
        },
        &tray_update_tx,
    );

    // `ah server show-launcher` (the GNOME keybinding fallback, and the way in
    // when quick-launch shortcuts are off). Not fatal: without it the tray and
    // the shortcuts still open the launcher.
    let _launcher_control = match ah_core::resident::launcher_control::LauncherControlServer::start(
        &ah_server::paths::background_launcher_socket_path(),
        launcher_show_handler(
            controller.weak(),
            controller.visible_state(),
            controller.animation_state(),
        ),
    ) {
        Ok(server) => Some(server),
        Err(err) => {
            write_diagnostic(format_args!(
                "ah-background could not open its launcher control endpoint: {err}; \
                 `ah server show-launcher` will not reach this process"
            ));
            None
        }
    };

    let (tray_action_tx, tray_action_rx) = mpsc::channel();
    // Windows: another process (the app's updater, `ah-background quit`) asks
    // this instance to quit through the tray's own Quit path
    // (specs/Packaging.md § "Windows Updates"). Not fatal: without it the
    // tray's Quit and logoff still end the instance, and the updater reports
    // the instance as still running instead of closing it.
    #[cfg(windows)]
    {
        let quit_tx = tray_action_tx.clone();
        if let Err(err) = quit_request::listen_for_quit_requests(
            move || {
                let _ = quit_tx.send(TrayAction::Quit);
            },
            |err| {
                write_diagnostic(format_args!(
                    "ah-background stopped listening for quit requests: {err}"
                ))
            },
        ) {
            write_diagnostic(format_args!(
                "ah-background could not listen for quit requests: {err:#}; \
                 `ah-background quit` will not reach this process"
            ));
        }
    }
    let _tray_action_thread = spawn_tray_action_dispatcher(
        tray_action_rx,
        activity.clone(),
        always_on_switch,
        controller.weak(),
        controller.view_model_state(),
        controller.visible_state(),
        controller.animation_state(),
    );

    // The tray follows the system appearance (macOS draws the constellation
    // black or white, as the menu bar does).
    let appearance_tx = tray_update_tx.clone();
    controller.ui.on_system_appearance_changed(move |dark| {
        let _ = appearance_tx.send(tray::TrayUpdate::DarkAppearance(dark));
    });
    // The animated icon follows the daemon's activity feed while the daemon
    // runs; Tier 1 never starts it for the tray.
    let _activity_feed =
        activity_feed::spawn_activity_feed(tier1_daemon_pid_file_path(), tray_update_tx.clone())
            .context("failed to start the tray activity feed")?;
    notifications::install(open_clicked_link);
    // Feedback requests delivered to the tray channel: listed in the menu and
    // announced with a notification.
    let _feedback_feed = activity_feed::spawn_feedback_feed(
        tier1_daemon_pid_file_path(),
        tier1_announced_feedback_path(),
        tray_update_tx,
        |entry| {
            let notification = tray_feedback::feedback_notification(entry, "Click to open it.");
            notifications::post(
                &notification.title,
                &notification.body,
                Some(entry.link.clone()),
            );
        },
    )
    .context("failed to start the tray feedback feed")?;

    // Status items only appear when created after the application has
    // finished launching, so the tray is installed from inside the loop.
    #[cfg(feature = "tray")]
    let _system_tray = {
        let tray_settings = config.tray;
        let tray_activity = activity.clone();
        let launcher_for_tray = controller.weak();
        let slot = std::rc::Rc::new(std::cell::RefCell::new(None));
        let installed = std::rc::Rc::clone(&slot);
        slint::Timer::single_shot(Duration::ZERO, move || {
            let dark = installed_dark_appearance(&launcher_for_tray);
            match tray::SystemTray::install(
                tray_action_tx,
                Some(tray_update_rx),
                dark,
                tray_settings,
                tray_activity,
            ) {
                Ok(tray) => *installed.borrow_mut() = Some(tray),
                Err(err) => write_diagnostic(format_args!(
                    "ah-background failed to install the tray icon: {err:#}"
                )),
            }
        });
        slot
    };

    #[cfg(not(feature = "tray"))]
    let _system_tray = {
        let _ = tray_action_tx;
        let _ = tray_update_rx;
        None::<()>
    };

    // PKG-AREQ8 item 13: relaunch onto a replaced bundle once idle.
    #[cfg(target_os = "macos")]
    let _relaunch_watch = start_self_relaunch_watch(
        activity,
        controller.weak(),
        controller.visible_state(),
        controller.animation_state(),
    );
    #[cfg(not(target_os = "macos"))]
    let _ = activity;

    slint::run_event_loop_until_quit().context("Slint event loop failed")
}

#[derive(Debug, Clone, Copy)]
struct VisualCaptureScenario {
    slug: &'static str,
    kind: VisualCaptureScenarioKind,
}

#[derive(Debug, Clone, Copy)]
enum VisualCaptureScenarioKind {
    CodingEmpty,
    CodingFilled,
    CodingAgentAutocomplete,
    CodingFileAutocomplete,
    CodingAgentsPanel,
    CodingManagerPicker,
    CodingOptions,
    CodingRepositoryPicker,
    CodingLoading,
    CodingDaemonFailure,
    CodingLongPrompt,
    CodingHoldToTalk,
    ChatEmpty,
    ChatFilled,
    ChatServiceAutocomplete,
    ChatCapabilityAutocomplete,
    ChatServicesPanel,
    ChatOptions,
    ChatValidation,
    ChatUnsupportedCapability,
    ChatPartialFanout,
}

/// Slugs written by `--capture-visuals`, one dark and one light PNG each.
pub const VISUAL_CAPTURE_SLUGS: &[&str] = &[
    "coding-empty",
    "coding-filled",
    "coding-agent-autocomplete",
    "coding-file-autocomplete",
    "coding-agents-panel",
    "coding-manager-picker",
    "coding-options",
    "coding-repository-picker",
    "coding-loading",
    "coding-daemon-failure",
    "coding-long-prompt",
    "coding-hold-to-talk",
    "chat-empty",
    "chat-filled",
    "chat-service-autocomplete",
    "chat-capability-autocomplete",
    "chat-services-panel",
    "chat-options",
    "chat-validation",
    "chat-unsupported-capability",
    "chat-partial-fanout",
];

const VISUAL_CAPTURE_THEMES: &[&str] = &["dark", "light"];

fn capture_visuals(output_dir: PathBuf) -> anyhow::Result<()> {
    std::fs::create_dir_all(&output_dir)
        .with_context(|| format!("creating visual capture directory {}", output_dir.display()))?;

    let controller = LauncherController::new_for_test()?;
    controller.show()?;
    controller.ui.set_animation_duration(0);
    controller.ui.set_animation_opacity(1.0);
    controller.ui.set_animation_scale(1.0);

    let backend = visual_capture_backend_label();
    let mut captured_paths = Vec::new();
    for theme in VISUAL_CAPTURE_THEMES {
        controller.ui.global::<Theme>().set_override((*theme).into());
        for scenario in visual_capture_scenarios() {
            apply_visual_capture_scenario(&controller, scenario.kind)
                .with_context(|| format!("applying visual capture scenario {}", scenario.slug))?;
            settle_window_size(&controller)?;
            controller.ui.window().request_redraw();

            let height = controller.ui.get_preferred_window_height().round() as u32;
            let path = output_dir.join(visual_capture_file_name(
                scenario.slug,
                height,
                backend,
                theme,
            ));
            write_window_snapshot(controller.ui.window(), &path)?;
            captured_paths.push(path);
        }
    }

    write_diagnostic(format_args!(
        "ah-background capture-visuals: wrote {} screenshots",
        captured_paths.len()
    ));
    for path in captured_paths {
        write_diagnostic(format_args!(
            "ah-background capture-visuals: {}",
            path.display()
        ));
    }
    Ok(())
}

/// Representative snapshot for each activity state in the tray gallery.
fn tray_gallery_activity(
    state: tray_activity::ActivityState,
    now_ms: u64,
) -> tray_activity::TrayActivity {
    use tray_activity::{ActivityState, TrayActivity};
    let idle = |seconds: u64| TrayActivity {
        idle_since_ms: Some(now_ms - seconds * 1000),
        target_tokens_per_sec: 100.0,
        ..TrayActivity::default()
    };
    let active = |rate: f64| TrayActivity {
        active_agents: 3,
        tokens_per_sec: rate,
        target_tokens_per_sec: 100.0,
        ..TrayActivity::default()
    };
    match state {
        ActivityState::IdleFresh => idle(10),
        ActivityState::IdleSettling => idle(5 * 60),
        ActivityState::IdleCalm => idle(20 * 60),
        ActivityState::Stalled => active(0.2),
        ActivityState::Low => active(15.0),
        ActivityState::BelowTarget => active(50.0),
        ActivityState::NearTarget => active(100.0),
        ActivityState::AboveTarget => active(200.0),
    }
}

/// specs/Agent-Harbor-GUI.md "Testing": every state × animation phase ×
/// agent-count variant, plus the macOS monochrome rows, on a split light and
/// dark background, rendered at the Retina size.
fn capture_tray_gallery(output: &std::path::Path) -> anyhow::Result<()> {
    use tray_activity::{ActivityState, RenderOptions, render_activity_icon};

    const ICON: u32 = 44;
    const CELL: u32 = 60;
    const PHASES: [f64; 4] = [0.0, 0.25, 0.5, 0.75];
    const COUNTS: [u32; 3] = [1, 9, 12];
    let now_ms = 1_800_000_000_000;
    let columns = (PHASES.len() + COUNTS.len()) as u32;
    let rows = ActivityState::ALL.len() as u32 * 2;
    let panel_width = columns * CELL;
    let mut sheet = image::RgbaImage::new(panel_width * 2, rows * CELL);
    for (x, _, pixel) in sheet.enumerate_pixels_mut() {
        *pixel = if x < panel_width {
            image::Rgba([0xf5, 0xf5, 0xf7, 0xff])
        } else {
            image::Rgba([0x1e, 0x1e, 0x22, 0xff])
        };
    }

    for (panel, ink) in [(0, RgbaColor::BLACK), (1, RgbaColor::WHITE)] {
        for (state_index, state) in ActivityState::ALL.into_iter().enumerate() {
            for monochrome in [false, true] {
                let row = state_index as u32
                    + if monochrome {
                        ActivityState::ALL.len() as u32
                    } else {
                        0
                    };
                let base = tray_gallery_activity(state, now_ms);
                let mut cells =
                    PHASES.iter().map(|phase| (base.clone(), *phase)).collect::<Vec<_>>();
                if base.active_agents > 0 {
                    cells.extend(COUNTS.iter().map(|count| {
                        let mut activity = base.clone();
                        activity.active_agents = *count;
                        (activity, 0.0)
                    }));
                }
                for (column, (activity, phase)) in cells.into_iter().enumerate() {
                    let icon = render_activity_icon(
                        &activity,
                        state,
                        RenderOptions {
                            size: ICON,
                            phase,
                            monochrome: monochrome.then_some(ink),
                        },
                    );
                    let left = panel * panel_width + column as u32 * CELL + (CELL - ICON) / 2;
                    let top = row * CELL + (CELL - ICON) / 2;
                    blend_icon_into(&mut sheet, &icon, left, top);
                }
            }
        }
    }

    sheet
        .save(output)
        .with_context(|| format!("writing tray gallery {}", output.display()))?;
    write_diagnostic(format_args!(
        "ah-background tray gallery: {}",
        output.display()
    ));
    Ok(())
}

fn blend_icon_into(sheet: &mut image::RgbaImage, icon: &TrayIconImage, left: u32, top: u32) {
    for y in 0..icon.height {
        for x in 0..icon.width {
            let offset = ((y * icon.width + x) * 4) as usize;
            let alpha = f32::from(icon.rgba[offset + 3]) / 255.0;
            if alpha <= 0.0 {
                continue;
            }
            let dst = sheet.get_pixel_mut(left + x, top + y);
            for channel in 0..3 {
                let src = f32::from(icon.rgba[offset + channel]);
                let under = f32::from(dst[channel]);
                dst[channel] = (src * alpha + under * (1.0 - alpha)).round() as u8;
            }
        }
    }
}

fn preview_scenario(slug: &str) -> anyhow::Result<()> {
    select_resident_launcher_backend()?;
    let scenario = visual_capture_scenarios()
        .into_iter()
        .find(|scenario| scenario.slug == slug)
        .ok_or_else(|| {
            anyhow!("unknown preview scenario {slug}; expected one of {VISUAL_CAPTURE_SLUGS:?}")
        })?;
    let controller = LauncherController::with_view_model_and_client(
        LauncherViewModel::fixture(),
        Arc::new(TestNoopLaunchClient),
        false,
        true,
    )?;
    // Keep the window up while it is inspected or screenshotted from another
    // app; quit the process to close it.
    controller.ui.on_request_hide(|| {});
    // The native window handle exists only once the event loop runs.
    let controller = std::rc::Rc::new(controller);
    let shown = std::rc::Rc::clone(&controller);
    let slug = slug.to_owned();
    slint::Timer::single_shot(Duration::from_millis(300), move || {
        let result =
            shown.show().and_then(|()| apply_visual_capture_scenario(&shown, scenario.kind));
        match result {
            Ok(()) => write_diagnostic(format_args!("ah-background preview: showing {slug}")),
            Err(err) => {
                write_diagnostic(format_args!("ah-background preview failed: {err:#}"));
                let _ = slint::quit_event_loop();
            }
        }
    });
    slint::run_event_loop_until_quit().context("Slint event loop failed")?;
    drop(controller);
    Ok(())
}

fn preview_notification(link: String) -> anyhow::Result<()> {
    select_resident_launcher_backend()?;
    // macOS delivers notification clicks through the main run loop, which the
    // Slint event loop drives.
    let controller = LauncherController::new()?;
    notifications::install(open_clicked_link);
    slint::Timer::single_shot(Duration::from_millis(300), move || {
        let entry = tray_feedback::FeedbackEntry {
            feedback_id: "preview".to_owned(),
            question: "Should the migration keep the old column?".to_owned(),
            link: link.clone(),
            missing: vec!["the diff view".to_owned()],
            live: true,
            derived_mockup: false,
        };
        let notification = tray_feedback::feedback_notification(&entry, "Click to open it.");
        notifications::post(&notification.title, &notification.body, Some(link));
        write_diagnostic(format_args!("ah-background preview: notification posted"));
    });
    slint::run_event_loop_until_quit().context("Slint event loop failed")?;
    drop(controller);
    Ok(())
}

/// The platform window follows the composer's height constraints on the next
/// event-loop turn; capture runs without one, so apply the size directly.
fn settle_window_size(controller: &LauncherController) -> anyhow::Result<()> {
    controller.ui.window().set_size(slint::LogicalSize::new(
        DEFAULT_WINDOW_WIDTH as f32,
        controller.ui.get_preferred_window_height(),
    ));
    Ok(())
}

fn visual_capture_scenarios() -> Vec<VisualCaptureScenario> {
    use VisualCaptureScenarioKind as Kind;
    let kinds = [
        Kind::CodingEmpty,
        Kind::CodingFilled,
        Kind::CodingAgentAutocomplete,
        Kind::CodingFileAutocomplete,
        Kind::CodingAgentsPanel,
        Kind::CodingManagerPicker,
        Kind::CodingOptions,
        Kind::CodingRepositoryPicker,
        Kind::CodingLoading,
        Kind::CodingDaemonFailure,
        Kind::CodingLongPrompt,
        Kind::CodingHoldToTalk,
        Kind::ChatEmpty,
        Kind::ChatFilled,
        Kind::ChatServiceAutocomplete,
        Kind::ChatCapabilityAutocomplete,
        Kind::ChatServicesPanel,
        Kind::ChatOptions,
        Kind::ChatValidation,
        Kind::ChatUnsupportedCapability,
        Kind::ChatPartialFanout,
    ];
    VISUAL_CAPTURE_SLUGS
        .iter()
        .zip(kinds)
        .map(|(slug, kind)| VisualCaptureScenario { slug, kind })
        .collect()
}

fn visual_capture_file_name(slug: &str, height: u32, backend: &str, theme: &str) -> String {
    format!("slint-{slug}-{DEFAULT_WINDOW_WIDTH}x{height}-{backend}-{theme}.png")
}

fn apply_visual_capture_scenario(
    controller: &LauncherController,
    kind: VisualCaptureScenarioKind,
) -> anyhow::Result<()> {
    use VisualCaptureScenarioKind as Kind;
    let filled_task = "Refactor the Tier-1 launcher capture path in @agent-harbor with @codex*3. Start from @crates/ah-background/src/lib.rs, then /test-rust";
    let filled_chat = "@claude @chatgpt /research Which Rust GUI automation approach is safest for reviewing native Slint windows?";
    let prompt = match kind {
        Kind::CodingEmpty | Kind::ChatEmpty | Kind::CodingHoldToTalk => "",
        Kind::CodingFilled
        | Kind::CodingAgentsPanel
        | Kind::CodingManagerPicker
        | Kind::CodingOptions
        | Kind::CodingRepositoryPicker
        | Kind::CodingLoading
        | Kind::CodingDaemonFailure => filled_task,
        Kind::CodingAgentAutocomplete => "Refactor the launcher capture path with @c",
        Kind::CodingFileAutocomplete => "Refactor the launcher capture path, start from @lib",
        Kind::CodingLongPrompt => {
            "Refactor the Tier-1 launcher visual capture path with deterministic headless screenshots, capture both shortcuts in dark and light themes, preserve keyboard-first behavior everywhere, document the review loop in the visual design guide, make sure the composer grows with the prompt but scrolls after a comfortable height, and keep all Rust tests passing before handoff. Use @claude*2 and start from @crates/ah-background/ui/launcher.slint"
        }
        Kind::ChatFilled
        | Kind::ChatServicesPanel
        | Kind::ChatOptions
        | Kind::ChatPartialFanout => filled_chat,
        Kind::ChatServiceAutocomplete => "Compare GUI automation options @",
        Kind::ChatCapabilityAutocomplete => "@claude Compare GUI automation options /re",
        Kind::ChatValidation => "Compare GUI automation options for native Slint review",
        Kind::ChatUnsupportedCapability => "@grok /research Compare GUI automation options",
    };

    controller.ui.set_prompt_text(prompt.into());

    {
        let mut view_model = lock_view_model(&controller.view_model);
        view_model.reset_visual_capture_state();
        if matches!(
            kind,
            Kind::ChatEmpty
                | Kind::ChatFilled
                | Kind::ChatServiceAutocomplete
                | Kind::ChatCapabilityAutocomplete
                | Kind::ChatServicesPanel
                | Kind::ChatOptions
                | Kind::ChatValidation
                | Kind::ChatUnsupportedCapability
                | Kind::ChatPartialFanout
        ) {
            view_model.set_launcher_mode(LauncherMode::WebChat);
        }
        view_model.update_prompt_autocomplete(prompt);
        match kind {
            Kind::CodingAgentsPanel => {
                view_model.toggle_panel(LauncherPanel::TaskOptions);
                view_model.activate_panel_row("agents");
            }
            Kind::CodingManagerPicker => view_model.toggle_panel(LauncherPanel::Manager),
            Kind::CodingOptions => view_model.toggle_panel(LauncherPanel::TaskOptions),
            Kind::CodingRepositoryPicker => {
                view_model.toggle_panel(LauncherPanel::TaskOptions);
                view_model.activate_panel_row("repository");
            }
            Kind::CodingLoading => view_model.mark_submission_started(),
            Kind::CodingDaemonFailure => view_model
                .mark_launch_failed("Couldn't reach the Agent Harbor daemon. Your prompt is kept."),
            Kind::CodingHoldToTalk => {
                view_model
                    .apply_audio_entry_event(&AudioEntryEvent::State(TrayAudioState::Capturing));
            }
            Kind::ChatServicesPanel => view_model.toggle_panel(LauncherPanel::Services),
            Kind::ChatOptions => view_model.toggle_panel(LauncherPanel::ChatOptions),
            Kind::ChatValidation => {
                view_model.toggle_chat_service("chatgpt");
                view_model.toggle_chat_service("claude");
                if let Err(err) = view_model.validate_web_chat_submit(prompt) {
                    view_model.mark_submission_failed(err);
                }
            }
            Kind::ChatUnsupportedCapability => {
                if let Err(err) = view_model.validate_web_chat_submit(prompt) {
                    view_model.mark_submission_failed(err);
                }
            }
            Kind::ChatPartialFanout => {
                view_model.set_chat_launch_wired_for_visual_capture(true);
                view_model.set_chat_service_run_status_for_visual_capture(
                    "chatgpt",
                    ChatServiceRunStatus::Completed,
                );
                view_model.set_chat_service_run_status_for_visual_capture(
                    "claude",
                    ChatServiceRunStatus::Failed,
                );
                view_model.toggle_panel(LauncherPanel::Services);
                view_model.set_submission_notice_for_visual_capture_with_tone(
                    "ChatGPT answered; Claude failed. Results stay open until you dismiss them.",
                    "warning",
                );
            }
            _ => {}
        }
        sync_view_model_to_ui(&controller.ui, &view_model);
    }

    if matches!(
        kind,
        Kind::CodingAgentsPanel
            | Kind::CodingManagerPicker
            | Kind::CodingOptions
            | Kind::CodingRepositoryPicker
            | Kind::ChatServicesPanel
            | Kind::ChatOptions
            | Kind::ChatPartialFanout
    ) {
        controller.ui.invoke_focus_panel_for_test();
    } else {
        controller.ui.invoke_focus_prompt_for_test();
    }

    controller.ui.set_animation_duration(0);
    controller.ui.set_animation_opacity(1.0);
    controller.ui.set_animation_scale(1.0);
    Ok(())
}

fn write_window_snapshot(window: &slint::Window, path: &PathBuf) -> anyhow::Result<()> {
    let buffer = window.take_snapshot().context("taking Slint window snapshot")?;
    let scale = window.scale_factor();
    let logical_width = (buffer.width() as f32 / scale).round().max(1.0) as u32;
    let logical_height = (buffer.height() as f32 / scale).round().max(1.0) as u32;
    let resized_bytes;
    let snapshot_bytes = if logical_width == buffer.width() && logical_height == buffer.height() {
        buffer.as_bytes()
    } else {
        let image =
            image::RgbaImage::from_raw(buffer.width(), buffer.height(), buffer.as_bytes().to_vec())
                .ok_or_else(|| {
                    anyhow!("Slint snapshot buffer dimensions do not match RGBA byte length")
                })?;
        let resized = image::imageops::resize(
            &image,
            logical_width,
            logical_height,
            image::imageops::FilterType::Lanczos3,
        );
        resized_bytes = resized.into_raw();
        resized_bytes.as_slice()
    };
    image::save_buffer_with_format(
        path,
        snapshot_bytes,
        logical_width,
        logical_height,
        image::ExtendedColorType::Rgba8,
        image::ImageFormat::Png,
    )
    .with_context(|| format!("writing Slint visual capture {}", path.display()))
}

fn visual_capture_backend_label() -> &'static str {
    if env::var_os("WAYLAND_DISPLAY").is_some() {
        "wayland"
    } else if env::var_os("DISPLAY").is_some() {
        "x11"
    } else {
        "headless"
    }
}

fn install_autostart(
    binary_path: Option<PathBuf>,
    appimage: Option<PathBuf>,
    extract_base: Option<PathBuf>,
) -> anyhow::Result<()> {
    let spec = match (binary_path, &appimage) {
        // The GUI says whether the runtime extracted it (rule 6): a runtime
        // started with --appimage-extract-and-run leaves no variable to read.
        (_, Some(image)) => autostart::appimage_background_spec(image, extract_base.as_deref()),
        (Some(path), None) => autostart::background_spec(path),
        (None, None) => autostart::background_spec_for_current_exe()?,
    };
    if let (Some(image), Some(base)) = (&appimage, &extract_base) {
        // Before the unit starts, so a prune never races the start it makes.
        prepare_appimage_extractions(image, base);
    }
    let outcome = install_for_current_platform(&spec)?;
    write_diagnostic(format_args!(
        "ah-background install: {} — {}",
        outcome.action.as_str(),
        outcome.status.summary()
    ));
    // Rule 3: the GUI starts Tier 1 itself only when this says "no". It
    // reads stdout; the diagnostics above go to stderr.
    {
        use std::io::Write;

        let mut stdout = std::io::stdout().lock();
        writeln!(stdout, "{}", install_report_line(&outcome.status))
            .and_then(|()| stdout.flush())
            .context("failed to write the install report to stdout")?;
    }
    Ok(())
}

/// Rule 6: make the private extraction base and prune the extractions in it
/// that nothing uses, keeping the registered image's. Only logged on failure:
/// the registration does not depend on it.
fn prepare_appimage_extractions(image: &Path, base: &Path) {
    if let Err(error) = prepare_appimage_extract_base(base) {
        write_diagnostic(format_args!(
            "ah-background install: could not prepare {}: {error}",
            base.display()
        ));
    }
    let keep = match appimage_extraction_dir(base, image) {
        Ok(keep) => keep,
        Err(error) => {
            write_diagnostic(format_args!(
                "ah-background install: not pruning {}: cannot read {}: {error}",
                base.display(),
                image.display()
            ));
            return;
        }
    };
    let report = prune_appimage_extractions(base, &keep);
    for removed in &report.removed {
        write_diagnostic(format_args!(
            "ah-background install: removed the unused extraction {}",
            removed.display()
        ));
    }
    for (path, error) in &report.failed {
        write_diagnostic(format_args!(
            "ah-background install: could not prune {}: {error}",
            path.display()
        ));
    }
}

fn uninstall_autostart() -> anyhow::Result<()> {
    let outcome = uninstall_for_current_platform()?;
    write_diagnostic(format_args!(
        "ah-background uninstall: {} — {}",
        outcome.action.as_str(),
        outcome.status.summary()
    ));
    Ok(())
}

fn spawn_tray_action_dispatcher(
    rx: mpsc::Receiver<TrayAction>,
    activity: self_relaunch::ActivityTracker,
    always_on: always_on::AlwaysOnSwitch,
    launcher: slint::Weak<LauncherWindow>,
    view_model: Arc<Mutex<LauncherViewModel>>,
    visible: Arc<AtomicBool>,
    animation: Arc<Mutex<LauncherAnimationController>>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        while let Ok(action) = rx.recv() {
            activity.note_tray_interaction(tray::unix_now_ms());
            if action == TrayAction::ToggleAlwaysOnListening {
                always_on.toggle();
                continue;
            }
            queue_launcher_action(
                action,
                launcher.clone(),
                Arc::clone(&view_model),
                Arc::clone(&visible),
                Arc::clone(&animation),
            );
        }
    })
}

fn spawn_audio_event_dispatcher(
    rx: mpsc::Receiver<AudioEntryEvent>,
    activity: self_relaunch::ActivityTracker,
    tray_update_tx: mpsc::Sender<tray::TrayUpdate>,
    launcher: slint::Weak<LauncherWindow>,
    view_model: Arc<Mutex<LauncherViewModel>>,
    visible: Arc<AtomicBool>,
    animation: Arc<Mutex<LauncherAnimationController>>,
) -> std::thread::JoinHandle<()> {
    std::thread::Builder::new()
        .name("ah-background-audio-events".to_owned())
        .spawn(move || {
            while let Ok(event) = rx.recv() {
                match &event {
                    AudioEntryEvent::State(state) => {
                        activity.note_voice_state(*state);
                        let _ = tray_update_tx.send(tray::TrayUpdate::Audio(*state));
                        write_diagnostic(format_args!(
                            "ah-background audio: state={}",
                            state.label()
                        ));
                    }
                    AudioEntryEvent::Error(error) => {
                        write_diagnostic(format_args!("ah-background audio: error={error}"));
                    }
                    AudioEntryEvent::Sent { wav_path } => {
                        write_diagnostic(format_args!(
                            "ah-background audio: sent wav={}",
                            wav_path.display()
                        ));
                    }
                    AudioEntryEvent::DictationStarted => {
                        write_diagnostic(format_args!("ah-background audio: dictation started"));
                    }
                    AudioEntryEvent::Transcript { text } => {
                        write_diagnostic(format_args!(
                            "ah-background audio: transcript chars={}",
                            text.chars().count()
                        ));
                    }
                    AudioEntryEvent::EditRequested { text } => {
                        write_diagnostic(format_args!(
                            "ah-background audio: edit requested chars={}",
                            text.chars().count()
                        ));
                    }
                    AudioEntryEvent::Starting { text } => {
                        write_diagnostic(format_args!(
                            "ah-background audio: starting a confirmed request chars={}",
                            text.chars().count()
                        ));
                        // What runs, in our own words, once a person
                        // confirmed it.
                        notifications::post_plain("Starting this task", text);
                    }
                    AudioEntryEvent::NotStarted { reason } => {
                        write_diagnostic(format_args!(
                            "ah-background audio: not started: {reason}"
                        ));
                        // The launcher may be hidden, so this notice (which
                        // has no action) is how the person learns of it.
                        notifications::post_plain("Agent Harbor did not start that", reason);
                    }
                }
                let launcher = launcher.clone();
                let view_model = Arc::clone(&view_model);
                let visible = Arc::clone(&visible);
                let animation = Arc::clone(&animation);
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = launcher.upgrade() {
                        apply_audio_event_to_launcher(
                            &ui,
                            &view_model,
                            &visible,
                            &animation,
                            true,
                            &event,
                        );
                    }
                    if let AudioEntryEvent::EditRequested { text } = &event {
                        announce_edit_request(&view_model, text);
                    }
                });
            }
        })
        .expect("spawn Tier-1 audio event dispatcher")
}

/// How long the confirm view's "Run task" stays unarmed after the view
/// appears or changes (a new read-back, a note, a layout change, the button
/// moving, the window moving, resizing or gaining or losing focus): a press
/// that begins sooner is ignored, whenever it is released. A page or app that
/// plays the leader phrase and baits a click where the launcher appears, or
/// a layout shift under a pointer already on its way, then confirms nothing
/// (Firefox's `security.dialog_enable_delay` pattern, 1 s).
const READ_BACK_ARMING_DELAY: Duration = Duration::from_secs(1);

/// The clock the confirm view arms on.
type ArmingClock = Arc<dyn Fn() -> Instant + Send + Sync>;

/// The read-back the launcher's confirm view shows, and the state of its
/// "Run task" button. Set and cleared on the UI thread together with what
/// the view shows, so a click always answers the read-back whose text the
/// view displays.
struct ShownReadBack {
    nonce: String,
    route: voice_confirm::AnswerRoute,
    /// When "Run task" arms: [`READ_BACK_ARMING_DELAY`] after the view last
    /// appeared or changed.
    armed_at: Instant,
    /// Bumped on every re-arm: a press counts only for the arming it began
    /// in. A re-arm leaves a press in progress recorded; this is what voids
    /// it.
    arming: u64,
    /// The press in progress on "Run task": its arming, whether it began
    /// armed, and whether desktop automation held attestation as it began.
    press: Option<(u64, bool, voice_confirm::RunPress)>,
}

type ShownReadBackState = Arc<Mutex<Option<ShownReadBack>>>;

fn lock_shown(
    shown: &Mutex<Option<ShownReadBack>>,
) -> std::sync::MutexGuard<'_, Option<ShownReadBack>> {
    shown.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The launcher's confirm view as the read-back of an always-on request
/// wherever no allowlisted notification server is. It shows the read-back
/// text with "Cancel" and "Run task" buttons in a section of its own above
/// the composer. "Run task" takes only a pointer click whose press began
/// after the button armed ([`READ_BACK_ARMING_DELAY`]); the buttons take no
/// keyboard focus; while the view shows, the composer neither sends (Enter
/// does nothing) nor changes. It never puts the read-back text into the
/// composer or reads the draft.
///
/// The click is attested in its handler from the view's own window
/// (`voice_confirm::ConfirmViewWindow::of`): only as a native Wayland client
/// can the view report a person's click, so it is offered only where its
/// window will be one.
pub(crate) struct LauncherConfirmPresenter {
    launcher: Mutex<slint::Weak<LauncherWindow>>,
    visible: Arc<AtomicBool>,
    animation: Arc<Mutex<LauncherAnimationController>>,
    configure_native_window: bool,
    shown: ShownReadBackState,
    clock: ArmingClock,
}

impl LauncherConfirmPresenter {
    fn new(controller: &LauncherController) -> Self {
        Self::with_clock(controller, Arc::new(Instant::now))
    }

    fn with_clock(controller: &LauncherController, clock: ArmingClock) -> Self {
        Self {
            launcher: Mutex::new(controller.weak()),
            visible: Arc::clone(&controller.visible),
            animation: Arc::clone(&controller.animation),
            configure_native_window: controller.configure_native_window,
            shown: Arc::new(Mutex::new(None)),
            clock,
        }
    }

    /// Route the view's buttons and re-arm triggers to the shown read-back.
    /// Call once, on the UI thread.
    fn install(&self, ui: &LauncherWindow) {
        let (shown, clock) = (Arc::clone(&self.shown), Arc::clone(&self.clock));
        ui.on_read_back_run_pressed(move || read_back_run_pressed(&shown, clock()));
        let shown = Arc::clone(&self.shown);
        let weak = ui.as_weak();
        ui.on_read_back_run(move || {
            if let Some(ui) = weak.upgrade() {
                // Attested in the handler of the click itself, from the
                // window it landed in.
                let window = voice_confirm::ConfirmViewWindow::of(ui.window());
                read_back_run_clicked(&shown, window);
            }
        });
        let shown = Arc::clone(&self.shown);
        ui.on_read_back_cancel(move || {
            read_back_cancel(&shown);
        });
        let (shown, clock) = (Arc::clone(&self.shown), Arc::clone(&self.clock));
        ui.on_read_back_rearm(move || rearm_read_back(&shown, clock()));
    }
}

/// Show `text` as the read-back `nonce` answered through `route`, with "Run
/// task" unarmed until [`READ_BACK_ARMING_DELAY`] after `now`.
fn show_read_back(
    ui: &LauncherWindow,
    shown: &Mutex<Option<ShownReadBack>>,
    nonce: String,
    route: voice_confirm::AnswerRoute,
    text: &str,
    now: Instant,
) {
    {
        let mut shown = lock_shown(shown);
        let arming = shown.as_ref().map_or(0, |previous| previous.arming).wrapping_add(1);
        *shown = Some(ShownReadBack {
            nonce,
            route,
            armed_at: now + READ_BACK_ARMING_DELAY,
            arming,
            press: None,
        });
    }
    ui.set_read_back_note(SharedString::new());
    set_read_back_view(ui, Some(text));
}

/// Something about the view changed, or the window (re)appeared: "Run
/// task" arms again only [`READ_BACK_ARMING_DELAY`] after `now`, and a press
/// already in progress counts for nothing (its arming is no longer the
/// current one).
fn rearm_read_back(shown: &Mutex<Option<ShownReadBack>>, now: Instant) {
    if let Some(shown) = lock_shown(shown).as_mut() {
        shown.arming = shown.arming.wrapping_add(1);
        shown.armed_at = now + READ_BACK_ARMING_DELAY;
    }
}

/// A pointer press began on "Run task" at `now`. Desktop automation is
/// checked now too (`AnswerRoute::press_started`), so a press that began
/// while it ran confirms nothing, whenever it is released.
fn read_back_run_pressed(shown: &Mutex<Option<ShownReadBack>>, now: Instant) {
    let Some((nonce, route, arming)) = lock_shown(shown)
        .as_ref()
        .map(|shown| (shown.nonce.clone(), shown.route.clone(), shown.arming))
    else {
        return;
    };
    // Outside the lock: this reads the automation registry.
    let press = route.press_started();
    if let Some(shown) = lock_shown(shown).as_mut() {
        if shown.nonce == nonce && shown.arming == arming {
            shown.press = Some((arming, now >= shown.armed_at, press));
        }
    }
}

/// "Run task" was clicked (released over the button after a press on it):
/// answered only when the press began armed and nothing re-armed the view
/// since. Returns how the answer was taken, or `None` when it was ignored.
fn read_back_run_clicked(
    shown: &Mutex<Option<ShownReadBack>>,
    window: voice_confirm::ConfirmViewWindow,
) -> Option<voice_confirm::AnswerOutcome> {
    let (nonce, route, press) = {
        let mut guard = lock_shown(shown);
        let shown = guard.as_mut()?;
        let (arming, armed, press) = shown.press.take()?;
        if !armed || arming != shown.arming {
            return None;
        }
        (shown.nonce.clone(), shown.route.clone(), press)
    };
    Some(route.run_from_view(&nonce, press, window))
}

/// "Cancel": answers the shown read-back once; it needs no arming, as it
/// commits nothing.
fn read_back_cancel(shown: &Mutex<Option<ShownReadBack>>) -> Option<voice_confirm::AnswerOutcome> {
    let shown = lock_shown(shown).take()?;
    Some(shown.route.cancel(&shown.nonce))
}

/// Show or hide the confirm view; the composer's draft is left alone.
fn set_read_back_view(ui: &LauncherWindow, text: Option<&str>) {
    if text.is_none() {
        ui.set_read_back_note(SharedString::new());
    }
    ui.set_read_back_text(text.unwrap_or_default().into());
    ui.set_read_back_visible(text.is_some());
}

/// Re-arm "Run task" whenever the window moves, resizes, changes scale or
/// visibility, or gains or loses focus. Slint replaces an earlier filter, so
/// installing it on every read-back is harmless; a window that winit does
/// not back ignores it.
fn rearm_read_back_on_window_changes(
    ui: &LauncherWindow,
    shown: &ShownReadBackState,
    clock: &ArmingClock,
) {
    use slint::winit_030::{EventResult, WinitWindowAccessor, winit::event::WindowEvent};
    let (shown, clock) = (Arc::clone(shown), Arc::clone(clock));
    ui.window().on_winit_window_event(move |_, event| {
        if matches!(
            event,
            WindowEvent::Focused(_)
                | WindowEvent::Moved(_)
                | WindowEvent::Resized(_)
                | WindowEvent::Occluded(_)
                | WindowEvent::ScaleFactorChanged { .. }
        ) {
            rearm_read_back(&shown, clock());
        }
        EventResult::Propagate
    });
}

impl voice_confirm::ReadBackPresenter for LauncherConfirmPresenter {
    fn present(
        &self,
        read_back: &voice_confirm::ReadBack,
        route: voice_confirm::AnswerRoute,
    ) -> anyhow::Result<voice_confirm::Presentation> {
        if !voice_confirm::ConfirmViewWindow::may_report_a_person_here() {
            return Ok(voice_confirm::Presentation::Unverifiable(
                "this desktop does not report whether a click in the launcher is yours",
            ));
        }
        let launcher = lock_launcher_weak(&self.launcher);
        let text = read_back.body.clone();
        let nonce = read_back.nonce.clone();
        let visible = Arc::clone(&self.visible);
        let animation = Arc::clone(&self.animation);
        let configure_native_window = self.configure_native_window;
        let shown = Arc::clone(&self.shown);
        let clock = Arc::clone(&self.clock);
        let to_show = launcher.clone();
        slint::invoke_from_event_loop(move || {
            let Some(ui) = to_show.upgrade() else {
                return;
            };
            if !visible.load(Ordering::SeqCst) {
                if let Err(err) = show_launcher(&ui, &visible, &animation, configure_native_window)
                {
                    write_diagnostic(format_args!(
                        "ah-background could not show the read-back: {err:#}"
                    ));
                }
            }
            // Armed from now: once the launcher is asked to show.
            show_read_back(&ui, &shown, nonce, route, &text, clock());
            rearm_read_back_on_window_changes(&ui, &shown, &clock);
        })?;
        let closing = Arc::clone(&self.shown);
        let to_hide = launcher.clone();
        Ok(voice_confirm::Presentation::Shown {
            close: Box::new(move || {
                lock_shown(&closing).take();
                let _ = slint::invoke_from_event_loop(move || {
                    // Also after a show that was still queued.
                    lock_shown(&closing).take();
                    if let Some(ui) = to_hide.upgrade() {
                        set_read_back_view(&ui, None);
                    }
                });
            }),
            note: Box::new(move |note| {
                let note = SharedString::from(note);
                let launcher = launcher.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = launcher.upgrade() {
                        ui.set_read_back_note(note);
                    }
                });
            }),
        })
    }
}

fn lock_launcher_weak(
    launcher: &Mutex<slint::Weak<LauncherWindow>>,
) -> slint::Weak<LauncherWindow> {
    launcher.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
}

/// Tell the person where the text of an always-on request they chose to
/// edit went: into the (hidden, unfocused) launcher composer, or nowhere
/// because the composer already held a draft.
fn announce_edit_request(view_model: &Arc<Mutex<LauncherViewModel>>, text: &str) {
    let placed = lock_view_model(view_model).prompt() == text;
    if placed {
        notifications::post(
            "Your request is in the launcher",
            "Open the launcher to edit and send it.",
            None,
        );
    } else {
        notifications::post(
            "Agent Harbor did not place that request",
            "The launcher already holds a draft. Use hold-to-talk or the launcher.",
            None,
        );
    }
}

/// Apply an audio event; dictation shows the launcher and fills its prompt.
/// An always-on "Edit" (`EditRequested`) fills only an empty prompt and
/// neither shows nor focuses the launcher.
fn apply_audio_event_to_launcher(
    ui: &LauncherWindow,
    view_model: &Arc<Mutex<LauncherViewModel>>,
    visible: &Arc<AtomicBool>,
    animation: &Arc<Mutex<LauncherAnimationController>>,
    configure_native_window: bool,
    event: &AudioEntryEvent,
) {
    let dictation = matches!(
        event,
        AudioEntryEvent::DictationStarted | AudioEntryEvent::Transcript { .. }
    );
    {
        let mut view_model = lock_view_model(view_model);
        view_model.apply_audio_entry_event(event);
        if matches!(
            event,
            AudioEntryEvent::Transcript { .. } | AudioEntryEvent::EditRequested { .. }
        ) {
            ui.set_prompt_text(view_model.prompt().into());
        }
        sync_view_model_to_ui(ui, &view_model);
    }
    if dictation {
        if !visible.load(Ordering::SeqCst) {
            if let Err(err) = show_launcher(ui, visible, animation, configure_native_window) {
                write_diagnostic(format_args!(
                    "ah-background failed to show launcher for dictation: {err:#}"
                ));
            }
        }
        ui.invoke_focus_prompt_for_test();
    }
}

fn queue_launcher_action(
    action: TrayAction,
    launcher: slint::Weak<LauncherWindow>,
    view_model: Arc<Mutex<LauncherViewModel>>,
    visible: Arc<AtomicBool>,
    animation: Arc<Mutex<LauncherAnimationController>>,
) {
    if let Err(err) = slint::invoke_from_event_loop(move || {
        let Some(ui) = launcher.upgrade() else {
            return;
        };
        if let Err(err) = apply_launcher_action(&ui, &view_model, &visible, &animation, action) {
            write_diagnostic(format_args!(
                "ah-background launcher action failed: {err:#}"
            ));
        }
    }) {
        write_diagnostic(format_args!(
            "ah-background failed to queue launcher action: {err:#}"
        ));
    }
}

fn apply_launcher_action(
    ui: &LauncherWindow,
    view_model: &Arc<Mutex<LauncherViewModel>>,
    visible: &AtomicBool,
    animation: &Arc<Mutex<LauncherAnimationController>>,
    action: TrayAction,
) -> anyhow::Result<()> {
    match action {
        TrayAction::ToggleWindow => toggle_launcher(ui, visible, animation, true),
        TrayAction::NewTask | TrayAction::NewChat => {
            let mode = if action == TrayAction::NewTask {
                LauncherMode::CodingTask
            } else {
                LauncherMode::WebChat
            };
            set_launcher_mode_and_focus_prompt(ui, view_model, mode);
            if visible.load(Ordering::SeqCst) {
                Ok(())
            } else {
                show_launcher(ui, visible, animation, true)
            }
        }
        TrayAction::OpenApp => open_full_app(),
        TrayAction::OpenAccountLimits => open_account_limits(),
        TrayAction::OpenLink(url) => open_link(&url),
        // Handled by the dispatcher, off the UI thread.
        TrayAction::ToggleAlwaysOnListening => Ok(()),
        TrayAction::Quit => {
            hide_launcher_immediately(ui, visible, animation);
            slint::quit_event_loop().context("failed to quit Slint event loop")
        }
    }
}

/// The app's link to its account limits dashboard (the `account-limits`
/// command of electron-app/src/main/protocol-handler.ts).
const ACCOUNT_LIMITS_DEEP_LINK: &str = "agent-harbor://account-limits";

/// "Account limits": the app on its account limits dashboard when it is
/// installed to handle `agent-harbor://` links, otherwise the app as "Open
/// Agent Harbor" opens it (a development build registers no handler).
fn open_account_limits() -> anyhow::Result<()> {
    if app_handles_url(ACCOUNT_LIMITS_DEEP_LINK) {
        open_url(ACCOUNT_LIMITS_DEEP_LINK)
    } else {
        open_full_app()
    }
}

/// Open a feedback request: in the Agent Harbor app when one is installed to
/// handle `agent-harbor://` links (it serves the request in full,
/// specs/Communication-Channels.md "Tray Channel"), otherwise on the WebUI
/// page in the browser.
fn open_link(url: &str) -> anyhow::Result<()> {
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err(anyhow!(
            "refusing to open a non-web link from the tray: {url}"
        ));
    }
    match tray_feedback::app_deep_link(url) {
        Some(deep_link) if app_handles_url(&deep_link) => open_url(&deep_link),
        _ => open_url(url),
    }
}

fn open_url(url: &str) -> anyhow::Result<()> {
    #[cfg(target_os = "macos")]
    let mut command = Command::new("open");
    #[cfg(target_os = "linux")]
    let mut command = Command::new("xdg-open");
    // Not `cmd /C start`: cmd would split the URL at `&`.
    #[cfg(windows)]
    let mut command = {
        let mut command = Command::new("rundll32");
        command.arg("url.dll,FileProtocolHandler");
        command
    };
    command.arg(url).spawn().with_context(|| format!("failed to open {url}"))?;
    Ok(())
}

/// Whether some application is registered to open `url` (used for the
/// `agent-harbor://` scheme, which only the installed app handles).
#[cfg(target_os = "macos")]
fn app_handles_url(url: &str) -> bool {
    use objc::{class, msg_send, runtime::Object, sel, sel_impl};

    let Ok(url) = std::ffi::CString::new(url) else {
        return false;
    };
    // SAFETY: Foundation/AppKit class methods on valid, NUL-terminated input;
    // every object is autoreleased into the pool drained below.
    unsafe {
        let pool: *mut Object = msg_send![class!(NSAutoreleasePool), new];
        let string: *mut Object = msg_send![class!(NSString), stringWithUTF8String: url.as_ptr()];
        let ns_url: *mut Object = msg_send![class!(NSURL), URLWithString: string];
        let handles = if ns_url.is_null() {
            false
        } else {
            let workspace: *mut Object = msg_send![class!(NSWorkspace), sharedWorkspace];
            let app: *mut Object = msg_send![workspace, URLForApplicationToOpenURL: ns_url];
            !app.is_null()
        };
        let _: () = msg_send![pool, drain];
        handles
    }
}

#[cfg(target_os = "linux")]
fn app_handles_url(url: &str) -> bool {
    let Some((scheme, _)) = url.split_once(':') else {
        return false;
    };
    Command::new("xdg-mime")
        .args(["query", "default", &format!("x-scheme-handler/{scheme}")])
        .reliable_output()
        .is_ok_and(|output| output.status.success() && !output.stdout.trim_ascii().is_empty())
}

#[cfg(windows)]
fn app_handles_url(url: &str) -> bool {
    use ah_process_output::ReliableOutput;
    let Some((scheme, _)) = url.split_once(':') else {
        return false;
    };
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    Command::new("reg")
        .args(["query", &format!("HKCR\\{scheme}"), "/v", "URL Protocol"])
        .creation_flags(CREATE_NO_WINDOW)
        .reliable_output()
        .is_ok_and(|output| output.status.success())
}

/// The app's identity, shared with Tier 1's notifications: its bundle id on
/// macOS and its AppUserModelID on Windows (electron-builder `appId`).
#[cfg(any(target_os = "macos", windows))]
const FULL_APP_ID: &str = "com.agentharbor.AgentHarbor";

fn open_clicked_link(link: &str) {
    if let Err(err) = open_link(link) {
        write_diagnostic(format_args!("ah-background could not open {link}: {err:#}"));
    }
}

/// The Agent Harbor app that ships this process:
/// `Agent Harbor.app/Contents/Library/LoginItems/`
/// `Agent Harbor Background Process.app/Contents/MacOS/ah-background`.
#[cfg(target_os = "macos")]
fn enclosing_full_app() -> Option<PathBuf> {
    enclosing_full_app_of(&env::current_exe().ok()?)
}

#[cfg(any(target_os = "macos", test))]
fn enclosing_full_app_of(exe: &std::path::Path) -> Option<PathBuf> {
    let launcher_app = exe.parent()?.parent()?.parent()?;
    let login_items = launcher_app.parent()?;
    let library = login_items.parent()?;
    let full_app = library.parent()?.parent()?;
    let shape_matches = launcher_app.extension().is_some_and(|ext| ext == "app")
        && login_items.file_name().is_some_and(|name| name == "LoginItems")
        && library.file_name().is_some_and(|name| name == "Library")
        && full_app.extension().is_some_and(|ext| ext == "app");
    shape_matches.then(|| full_app.to_path_buf())
}

/// PKG-AREQ8 item 13 (BPP-M4 (j)): watch the bundle this process was
/// launched from and, once it has been replaced and nothing is in use,
/// relaunch onto it through launchd (see `self_relaunch` for the rules).
/// Returns the repeating timer, which must be kept alive; `None` for a run
/// outside an `Agent Harbor.app` (a development build), where there is no
/// bundle to follow.
#[cfg(target_os = "macos")]
fn start_self_relaunch_watch(
    activity: self_relaunch::ActivityTracker,
    launcher: slint::Weak<LauncherWindow>,
    visible: Arc<AtomicBool>,
    animation: Arc<Mutex<LauncherAnimationController>>,
) -> Option<slint::Timer> {
    use ah_process_output::ReliableOutput as _;
    use self_relaunch::{
        FileId, InstalledNow, JobState, LaunchRecord, RelaunchDecision, RevisionRead,
    };
    use std::os::unix::process::CommandExt as _;

    let exe = env::current_exe().ok()?;
    let app = enclosing_full_app_of(&exe)?;
    let Some(exe_id) = FileId::of_executable(&exe) else {
        write_diagnostic(format_args!(
            "ah-background: cannot stat its own executable {}; it will not follow bundle upgrades",
            exe.display()
        ));
        return None;
    };
    let revision = match self_relaunch::read_bundle_revision(&app) {
        RevisionRead::Found(revision) => Some(revision),
        other => {
            write_diagnostic(format_args!(
                "ah-background: no {} in {} ({other:?}); a bundle upgrade is noticed by its \
                 executable only",
                self_relaunch::REVISION_KEY,
                app.display()
            ));
            None
        }
    };
    let launch = LaunchRecord {
        exe,
        exe_id,
        app,
        revision,
    };
    // SAFETY: getuid(2) and getpid(2) take no arguments and cannot fail.
    let uid = unsafe { libc::getuid() };
    let own_pid = std::process::id();
    let label = ah_core::resident::autostart::BACKGROUND_APP.app_id;
    let mut last_reported: Option<RelaunchDecision> = None;

    let timer = slint::Timer::default();
    timer.start(
        slint::TimerMode::Repeated,
        self_relaunch::CHECK_INTERVAL,
        move || {
            let now = InstalledNow {
                exe_id: FileId::of_executable(&launch.exe),
                revision: self_relaunch::read_bundle_revision(&launch.app),
            };
            let change = self_relaunch::detect_bundle_change(&launch, &now);
            let snapshot = activity.snapshot(visible.load(Ordering::SeqCst));
            let busy = self_relaunch::busy_reason(
                &snapshot,
                tray::unix_now_ms(),
                self_relaunch::QUIET_PERIOD,
            );
            let decision = self_relaunch::decide(&launch, &change, busy, own_pid, || {
                let target = format!("gui/{uid}/{label}");
                let output = Command::new("/bin/launchctl")
                    .args(["print", &target])
                    .reliable_output()
                    .map_err(|err| format!("launchctl print {target}: {err}"))?;
                if !output.status.success() {
                    return Err(format!(
                        "launchctl print {target}: {}",
                        String::from_utf8_lossy(&output.stderr).trim()
                    ));
                }
                let service = ah_macos_install_check::parse::parse_launchctl_print(
                    &String::from_utf8_lossy(&output.stdout),
                );
                Ok(JobState {
                    pid: service.pid,
                    program: service.program,
                })
            });
            if decision == RelaunchDecision::Relaunch {
                let (program, args) = self_relaunch::relauncher_command(own_pid, uid, label);
                // Its own process group, so launchd's clean-up of this job's
                // group when this process exits does not reach it.
                let spawned = Command::new(program)
                    .args(args)
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .process_group(0)
                    .spawn();
                match spawned {
                    Ok(_) => {
                        write_diagnostic(format_args!(
                            "ah-background: {} was replaced ({change:?}); relaunching through \
                             launchd job gui/{uid}/{label}",
                            launch.app.display()
                        ));
                        if let Some(ui) = launcher.upgrade() {
                            hide_launcher_immediately(&ui, &visible, &animation);
                        }
                        // A clean exit (code 0) that releases the instance
                        // lock; the helper starts the job once it is gone.
                        if let Err(err) = slint::quit_event_loop() {
                            write_diagnostic(format_args!(
                                "ah-background: could not quit for the relaunch: {err}"
                            ));
                        }
                    }
                    Err(err) => write_diagnostic(format_args!(
                        "ah-background: could not start the relaunch helper: {err}; keeps \
                         running the old bundle"
                    )),
                }
                return;
            }
            // Report each new state once, not every interval.
            if decision != RelaunchDecision::Stay && last_reported.as_ref() != Some(&decision) {
                match &decision {
                    RelaunchDecision::WaitForIdle(busy) => write_diagnostic(format_args!(
                        "ah-background: {} was replaced; relaunching once idle ({})",
                        launch.app.display(),
                        busy.describe()
                    )),
                    RelaunchDecision::CannotRelaunch(why) => write_diagnostic(format_args!(
                        "ah-background: {} was replaced, but it does not relaunch itself: {why}",
                        launch.app.display()
                    )),
                    RelaunchDecision::Stay | RelaunchDecision::Relaunch => {}
                }
            }
            last_reported = Some(decision);
        },
    );
    Some(timer)
}

/// Open (or bring forward) the full Agent Harbor app.
fn open_full_app() -> anyhow::Result<()> {
    #[cfg(target_os = "macos")]
    {
        // The copy this launcher shipped in, else whichever copy Launch
        // Services knows.
        let mut command = Command::new("open");
        match enclosing_full_app() {
            Some(app) => command.arg(app),
            None => command.args(["-b", FULL_APP_ID]),
        };
        command.spawn().context("failed to open the Agent Harbor app")?;
        Ok(())
    }
    #[cfg(not(target_os = "macos"))]
    {
        // The app holds a single-instance lock, so starting it again brings
        // the running window forward.
        let Some(binary) = full_app_binary() else {
            write_diagnostic(format_args!(
                "ah-background: the Agent Harbor app has not told Tier 1 where it is installed yet; \
                 start it once from the desktop"
            ));
            return Ok(());
        };
        Command::new(&binary)
            .spawn()
            .with_context(|| format!("failed to start {}", binary.display()))?;
        Ok(())
    }
}

/// Environment variable through which the app tells Tier 1 its own
/// executable (src/main/background-process.ts), for "Open Agent Harbor".
pub const APP_BIN_ENV_VAR: &str = "AH_BACKGROUND_APP_BIN";

/// Where the app executable is remembered, so a Tier 1 started at login
/// (without the app's environment) can still open the app.
fn full_app_record_path() -> PathBuf {
    tier1_daemon_pid_file_path().with_file_name("ah-background-app-path")
}

fn record_full_app_binary() {
    let Some(binary) = env::var_os(APP_BIN_ENV_VAR).filter(|value| !value.is_empty()) else {
        return;
    };
    if let Err(err) = write_full_app_record(&full_app_record_path(), std::path::Path::new(&binary))
    {
        write_diagnostic(format_args!(
            "ah-background could not remember the app location: {err:#}"
        ));
    }
}

fn write_full_app_record(record: &std::path::Path, binary: &std::path::Path) -> anyhow::Result<()> {
    if let Some(parent) = record.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
    }
    let text = binary
        .to_str()
        .ok_or_else(|| anyhow!("app path is not valid UTF-8: {}", binary.display()))?;
    std::fs::write(record, text).with_context(|| format!("writing {}", record.display()))
}

#[cfg_attr(target_os = "macos", allow(dead_code))]
fn full_app_binary() -> Option<PathBuf> {
    env::var_os(APP_BIN_ENV_VAR)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| read_full_app_record(&full_app_record_path()))
}

fn read_full_app_record(record: &std::path::Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(record).ok()?;
    let binary = PathBuf::from(text.trim());
    binary.is_file().then_some(binary)
}

fn verify_hotkey_x11(config: Tier1Config, timeout: Duration) -> anyhow::Result<()> {
    let controller = LauncherController::new()?;
    ensure_hidden_default_size(&controller)?;
    let hotkey = config.coding_hotkey()?;
    let (hidden_hotkey_tx, hidden_hotkey_rx) = mpsc::channel();
    let _registered_hotkey = RegisteredHotKey::new(
        hotkey,
        controller.weak(),
        controller.visible_state(),
        controller.animation_state(),
        hidden_hotkey_tx,
    )?;

    write_diagnostic(format_args!(
        "ah-background verify-hotkey-x11: registered hotkey={} hidden=true width={}",
        hotkey, DEFAULT_WINDOW_WIDTH
    ));

    let (trigger_result_tx, trigger_result_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let result = platform::trigger_hotkey(hotkey);
        let _ = trigger_result_tx.send(result);
    });

    hidden_hotkey_rx.recv_timeout(timeout).with_context(|| {
        format!(
            "hotkey did not reach runtime global-hotkey handler within {} ms",
            timeout.as_millis()
        )
    })?;

    trigger_result_rx
        .recv_timeout(Duration::from_secs(1))
        .context("hotkey trigger did not report completion")?
        .context("failed to synthesize global hotkey")?;

    controller.show()?;

    if !controller.is_visible() {
        return Err(anyhow!(
            "hotkey did not show launcher window within {} ms",
            timeout.as_millis()
        ));
    }

    write_diagnostic(format_args!(
        "ah-background verify-hotkey-x11: visible=true"
    ));
    Ok(())
}

fn measure_idle_cpu(config: Tier1Config, duration: Duration) -> anyhow::Result<()> {
    let controller = LauncherController::new()?;
    ensure_hidden_default_size(&controller)?;
    let hotkey = config.coding_hotkey()?;
    let (hidden_hotkey_tx, _hidden_hotkey_rx) = mpsc::channel();
    let _registered_hotkey = RegisteredHotKey::new(
        hotkey,
        controller.weak(),
        controller.visible_state(),
        controller.animation_state(),
        hidden_hotkey_tx,
    )?;
    let start = platform::CpuSample::read().context("failed to read initial CPU sample")?;

    write_diagnostic(format_args!(
        "ah-background measure-idle-cpu: registered hotkey={} hidden=true duration_s={:.3}",
        hotkey,
        duration.as_secs_f64()
    ));

    std::thread::sleep(duration);
    let measurement = platform::CpuSample::read()
        .map(|end| start.measure(end, duration))
        .context("failed to read final CPU sample")?;

    write_diagnostic(format_args!(
        "ah-background measure-idle-cpu: elapsed_s={:.3} process_cpu_s={:.6} cpu_percent={:.4}",
        measurement.elapsed.as_secs_f64(),
        measurement.process_cpu_seconds,
        measurement.cpu_percent
    ));

    if measurement.cpu_percent >= 0.1 {
        return Err(anyhow!(
            "idle CPU {:.4}% exceeds M12a L1d threshold < 0.1%",
            measurement.cpu_percent
        ));
    }

    Ok(())
}

fn measure_audio_footprint(config: Tier1Config, duration: Duration) -> anyhow::Result<()> {
    let baseline = AudioFootprintSample::read().context("failed to read baseline footprint")?;
    let baseline_cpu = platform::CpuSample::read().context("failed to read baseline CPU sample")?;

    let (hold_event_tx, hold_event_rx) = mpsc::channel();
    let hold_controller = AudioEntryController::spawn(
        VoiceDesktopConfig {
            always_on_enabled: false,
            ..config.voice.clone()
        },
        hold_event_tx,
        Arc::new(FootprintAudioRunner),
    );
    let _ = hold_event_rx;
    std::thread::sleep(duration);
    let hold_sample =
        AudioFootprintSample::read().context("failed to read hold-to-talk idle footprint")?;
    let hold_cpu = baseline_cpu
        .measure(
            platform::CpuSample::read().context("failed to read hold-to-talk CPU sample")?,
            duration,
        )
        .cpu_percent;

    let mut always_on_config = config.voice.clone();
    always_on_config.always_on_enabled = true;
    let reservation_bytes = always_on_memory_reservation_bytes(&always_on_config);
    let always_on_reservation = vec![0_u8; reservation_bytes];
    std::hint::black_box(&always_on_reservation);

    let always_on_cpu_start =
        platform::CpuSample::read().context("failed to read always-on CPU sample")?;
    let (always_event_tx, always_event_rx) = mpsc::channel();
    let always_controller = AudioEntryController::spawn(
        always_on_config,
        always_event_tx,
        Arc::new(FootprintAudioRunner),
    );
    let _ = always_event_rx;
    std::thread::sleep(duration);
    let always_sample =
        AudioFootprintSample::read().context("failed to read always-on footprint")?;
    let always_cpu = always_on_cpu_start
        .measure(
            platform::CpuSample::read().context("failed to read always-on final CPU sample")?,
            duration,
        )
        .cpu_percent;
    let report = AudioFootprintReport::new(
        baseline,
        hold_sample,
        hold_cpu,
        always_sample,
        always_cpu,
        reservation_bytes as u64,
    );

    write_diagnostic(format_args!(
        "ah-background measure-audio-footprint: duration_s={:.3} hold_to_talk_hotkey={} always_on_leader={:?}",
        duration.as_secs_f64(),
        config.voice.hold_to_talk_hotkey,
        config.voice.leader_phrase()
    ));
    for line in report.diagnostic_lines() {
        write_diagnostic(format_args!("{line}"));
    }

    drop(hold_controller);
    drop(always_controller);
    report.validate(AudioFootprintPlatform::current())
}

const MIB_BYTES: u64 = 1024 * 1024;
const AUDIO_FOOTPRINT_UNIX_BASELINE_RSS_BUDGET_BYTES: u64 = 50 * MIB_BYTES;
const AUDIO_FOOTPRINT_WINDOWS_BASELINE_RSS_BUDGET_BYTES: u64 = 120 * MIB_BYTES;
const HOLD_TO_TALK_IDLE_RSS_DELTA_BUDGET_BYTES: i128 = (8 * MIB_BYTES) as i128;
const HOLD_TO_TALK_IDLE_THREAD_DELTA_BUDGET: i128 = 2;
const HOLD_TO_TALK_IDLE_FD_DELTA_BUDGET: i128 = 0;
const HOLD_TO_TALK_IDLE_CPU_PERCENT_BUDGET: f64 = 1.0;

/// Platform policy used by the Tier-1 audio footprint gate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioFootprintPlatform {
    /// Linux resident baseline gate.
    Linux,
    /// macOS resident baseline gate.
    Macos,
    /// Windows resident baseline gate.
    Windows,
    /// Conservative fallback for other Unix-like targets.
    OtherUnix,
}

impl AudioFootprintPlatform {
    fn current() -> Self {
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
            Self::OtherUnix
        }
    }

    fn baseline_rss_budget_bytes(self) -> u64 {
        match self {
            Self::Linux | Self::Macos | Self::OtherUnix => {
                AUDIO_FOOTPRINT_UNIX_BASELINE_RSS_BUDGET_BYTES
            }
            Self::Windows => AUDIO_FOOTPRINT_WINDOWS_BASELINE_RSS_BUDGET_BYTES,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Linux => "Linux",
            Self::Macos => "macOS",
            Self::Windows => "Windows",
            Self::OtherUnix => "Unix",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct AudioFootprintReport {
    baseline: AudioFootprintSample,
    hold_to_talk_idle: AudioFootprintModeReport,
    always_on: AudioFootprintModeReport,
}

impl AudioFootprintReport {
    fn new(
        baseline: AudioFootprintSample,
        hold_to_talk_idle: AudioFootprintSample,
        hold_to_talk_idle_cpu_percent: f64,
        always_on: AudioFootprintSample,
        always_on_cpu_percent: f64,
        always_on_reserved_bytes: u64,
    ) -> Self {
        Self {
            baseline,
            hold_to_talk_idle: AudioFootprintModeReport::new(
                hold_to_talk_idle,
                baseline,
                hold_to_talk_idle_cpu_percent,
                None,
            ),
            always_on: AudioFootprintModeReport::new(
                always_on,
                baseline,
                always_on_cpu_percent,
                Some(always_on_reserved_bytes),
            ),
        }
    }

    fn diagnostic_lines(&self) -> Vec<String> {
        vec![
            format!(
                "ah-background measure-audio-footprint: baseline rss_bytes={} threads={} fds={}",
                self.baseline.rss_bytes, self.baseline.threads, self.baseline.fds
            ),
            format!(
                "ah-background measure-audio-footprint: hold_to_talk_idle rss_bytes={} delta_bytes={} threads={} delta_threads={} fds={} delta_fds={} cpu_percent={:.4}",
                self.hold_to_talk_idle.sample.rss_bytes,
                self.hold_to_talk_idle.rss_delta_bytes,
                self.hold_to_talk_idle.sample.threads,
                self.hold_to_talk_idle.thread_delta,
                self.hold_to_talk_idle.sample.fds,
                self.hold_to_talk_idle.fd_delta,
                self.hold_to_talk_idle.cpu_percent
            ),
            format!(
                "ah-background measure-audio-footprint: always_on_enabled rss_bytes={} delta_bytes={} reserved_bytes={} threads={} delta_threads={} fds={} delta_fds={} cpu_percent={:.4}",
                self.always_on.sample.rss_bytes,
                self.always_on.rss_delta_bytes,
                self.always_on.reserved_bytes.unwrap_or(0),
                self.always_on.sample.threads,
                self.always_on.thread_delta,
                self.always_on.sample.fds,
                self.always_on.fd_delta,
                self.always_on.cpu_percent
            ),
        ]
    }

    fn validate(self, platform: AudioFootprintPlatform) -> anyhow::Result<()> {
        let mut violations = Vec::new();
        let baseline_budget = platform.baseline_rss_budget_bytes();

        if self.baseline.rss_bytes > baseline_budget {
            violations.push(format!(
                "{} baseline RSS {} exceeds {} budget {}; resident Tier-1 must not preload ASR/TTS models, semantic-index data, or large audio buffers",
                platform.label(),
                format_bytes(self.baseline.rss_bytes),
                platform.label(),
                format_bytes(baseline_budget)
            ));
        }

        if self.hold_to_talk_idle.rss_delta_bytes > HOLD_TO_TALK_IDLE_RSS_DELTA_BUDGET_BYTES {
            violations.push(format!(
                "hold-to-talk idle RSS delta {} exceeds budget {}; idle audio wiring must stay below model-sized resident growth",
                format_signed_bytes(self.hold_to_talk_idle.rss_delta_bytes),
                format_signed_bytes(HOLD_TO_TALK_IDLE_RSS_DELTA_BUDGET_BYTES)
            ));
        }

        if self.hold_to_talk_idle.thread_delta > HOLD_TO_TALK_IDLE_THREAD_DELTA_BUDGET {
            violations.push(format!(
                "hold-to-talk idle thread delta {} exceeds budget {}; idle path should add only lightweight control threads",
                self.hold_to_talk_idle.thread_delta,
                HOLD_TO_TALK_IDLE_THREAD_DELTA_BUDGET
            ));
        }

        if self.hold_to_talk_idle.fd_delta > HOLD_TO_TALK_IDLE_FD_DELTA_BUDGET {
            violations.push(format!(
                "hold-to-talk idle FD delta {} exceeds budget {}; idle path must not keep audio devices open",
                self.hold_to_talk_idle.fd_delta, HOLD_TO_TALK_IDLE_FD_DELTA_BUDGET
            ));
        }

        if !self.hold_to_talk_idle.cpu_percent.is_finite()
            || self.hold_to_talk_idle.cpu_percent > HOLD_TO_TALK_IDLE_CPU_PERCENT_BUDGET
        {
            violations.push(format!(
                "hold-to-talk idle CPU {:.4}% exceeds budget {:.4}%; idle audio wiring must remain near-zero CPU",
                self.hold_to_talk_idle.cpu_percent, HOLD_TO_TALK_IDLE_CPU_PERCENT_BUDGET
            ));
        }

        if violations.is_empty() {
            Ok(())
        } else {
            Err(anyhow!(
                "audio footprint gate failed: {}",
                violations.join("; ")
            ))
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct AudioFootprintModeReport {
    sample: AudioFootprintSample,
    rss_delta_bytes: i128,
    thread_delta: i128,
    fd_delta: i128,
    cpu_percent: f64,
    reserved_bytes: Option<u64>,
}

impl AudioFootprintModeReport {
    fn new(
        sample: AudioFootprintSample,
        baseline: AudioFootprintSample,
        cpu_percent: f64,
        reserved_bytes: Option<u64>,
    ) -> Self {
        Self {
            sample,
            rss_delta_bytes: sample.rss_delta_from(baseline),
            thread_delta: sample.thread_delta_from(baseline),
            fd_delta: sample.fd_delta_from(baseline),
            cpu_percent,
            reserved_bytes,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct AudioFootprintSample {
    rss_bytes: u64,
    threads: u64,
    fds: u64,
}

impl AudioFootprintSample {
    fn read() -> anyhow::Result<Self> {
        Ok(Self {
            rss_bytes: read_linux_proc_status_kib("VmRSS")?.saturating_mul(1024),
            threads: read_linux_proc_status_count("Threads")?,
            fds: std::fs::read_dir("/proc/self/fd")
                .context("failed to read /proc/self/fd")?
                .count() as u64,
        })
    }

    fn rss_delta_from(self, baseline: Self) -> i128 {
        i128::from(self.rss_bytes) - i128::from(baseline.rss_bytes)
    }

    fn thread_delta_from(self, baseline: Self) -> i128 {
        i128::from(self.threads) - i128::from(baseline.threads)
    }

    fn fd_delta_from(self, baseline: Self) -> i128 {
        i128::from(self.fds) - i128::from(baseline.fds)
    }
}

fn format_bytes(bytes: u64) -> String {
    format!("{bytes} bytes ({:.1} MiB)", bytes as f64 / MIB_BYTES as f64)
}

fn format_signed_bytes(bytes: i128) -> String {
    let sign = if bytes < 0 { "-" } else { "" };
    let magnitude = bytes.unsigned_abs() as f64;
    format!(
        "{sign}{} bytes ({sign}{:.1} MiB)",
        bytes.unsigned_abs(),
        magnitude / MIB_BYTES as f64
    )
}

#[derive(Debug)]
struct FootprintAudioRunner;

impl AudioCommandRunner for FootprintAudioRunner {
    fn transcribe_voice_prompt_file(&self, _wav_path: &std::path::Path) -> anyhow::Result<String> {
        Ok("footprint measurement".to_owned())
    }

    /// Never called: the transcript above does not open with a leader
    /// phrase, so nothing is read back.
    fn create_confirmed_task(
        &self,
        _commit: ah_voice::ConfirmedAmbientCommit,
    ) -> anyhow::Result<std::process::ExitStatus> {
        Command::new("true")
            .status()
            .context("failed to run footprint no-op audio command")
    }
}

fn read_linux_proc_status_kib(field: &str) -> anyhow::Result<u64> {
    let status =
        std::fs::read_to_string("/proc/self/status").context("failed to read /proc/self/status")?;
    for line in status.lines() {
        if let Some(value) = line.strip_prefix(field).and_then(|line| line.strip_prefix(':')) {
            let value = value.split_whitespace().next().ok_or_else(|| {
                anyhow!("malformed /proc/self/status field {field}: missing value")
            })?;
            return value
                .parse::<u64>()
                .with_context(|| format!("failed to parse /proc/self/status {field}"));
        }
    }
    Err(anyhow!("missing /proc/self/status field {field}"))
}

fn read_linux_proc_status_count(field: &str) -> anyhow::Result<u64> {
    let status =
        std::fs::read_to_string("/proc/self/status").context("failed to read /proc/self/status")?;
    for line in status.lines() {
        if let Some(value) = line.strip_prefix(field).and_then(|line| line.strip_prefix(':')) {
            return value
                .trim()
                .parse::<u64>()
                .with_context(|| format!("failed to parse /proc/self/status {field}"));
        }
    }
    Err(anyhow!("missing /proc/self/status field {field}"))
}

fn measure_ttfp(config: Tier1Config, cycles: usize, timeout: Duration) -> anyhow::Result<()> {
    let controller = LauncherController::new()?;
    ensure_hidden_default_size(&controller)?;
    let hotkey = config.coding_hotkey()?;
    let (hidden_hotkey_tx, hidden_hotkey_rx) = mpsc::channel();
    let measurement_hotkey = MeasurementHotKey::new(
        hotkey,
        controller.weak(),
        controller.visible_state(),
        controller.animation_state(),
        hidden_hotkey_tx,
    )?;

    let pending_hotkey_at = Arc::new(std::sync::Mutex::new(None::<Instant>));
    let (frame_tx, frame_rx) = mpsc::channel();
    // Slint 1.13.1 does not expose a public "frame presented" callback.
    // `AfterRendering` is the closest public signal: the scene is rendered,
    // but the backend may not have completed buffer presentation/swap yet.
    controller
        .window()
        .set_rendering_notifier({
            let pending_hotkey_at = Arc::clone(&pending_hotkey_at);
            move |state, _graphics_api| {
                if !matches!(state, slint::RenderingState::AfterRendering) {
                    return;
                }

                let Some(hotkey_at) =
                    pending_hotkey_at.lock().expect("TTFP pending timestamp mutex poisoned").take()
                else {
                    return;
                };

                let _ = frame_tx.send(TtfpFrameMeasurement {
                    hotkey_at,
                    frame_at: Instant::now(),
                });
            }
        })
        .map_err(|err| {
            anyhow!("Slint renderer does not expose a usable rendering notifier for TTFP: {err}")
        })?;

    write_diagnostic(format_args!(
        "ah-background measure-ttfp: registered hotkey={} backend={} hidden=true cycles={} timeout_ms={} timestamp={}",
        hotkey,
        measurement_hotkey.backend_name(),
        cycles,
        timeout.as_millis(),
        measurement_hotkey.timestamp_label()
    ));
    write_diagnostic(format_args!(
        "ah-background measure-ttfp: limitation=Slint 1.13.1 exposes Window::set_rendering_notifier AfterRendering, which timestamps after scene rendering but before presentation/swap completion"
    ));
    if measurement_hotkey.needs_manual_trigger() {
        write_diagnostic(format_args!(
            "ah-background measure-ttfp: manual_trigger_required=true limitation=macOS synthetic key events would require Accessibility permission, so this diagnostic waits for real user hotkey presses"
        ));
    }

    let (result_tx, result_rx) = mpsc::channel();
    // `measurement_hotkey` deliberately stays on this (main) thread: its
    // `GlobalHotKeyManager` is thread-affine and must be dropped here. The
    // driver thread gets only a `Send` trigger closure; the registration
    // stays alive because `measurement_hotkey` lives until this fn returns,
    // which is after the driver thread has finished and reported its result.
    let trigger = measurement_hotkey.trigger_fn();
    let needs_manual_trigger = measurement_hotkey.needs_manual_trigger();
    std::thread::spawn({
        let launcher = controller.weak();
        let visible = controller.visible_state();
        let animation = controller.animation_state();
        move || {
            let result = run_ttfp_driver(TtfpDriver {
                trigger,
                needs_manual_trigger,
                cycles,
                timeout,
                hidden_hotkey_rx,
                pending_hotkey_at,
                frame_rx,
                launcher,
                visible,
                animation,
            });
            let _ = result_tx.send(result);
            let _ = slint::invoke_from_event_loop(|| {
                let _ = slint::quit_event_loop();
            });
        }
    });

    slint::run_event_loop_until_quit().context("Slint event loop failed")?;
    result_rx.recv().context("TTFP driver stopped without reporting a result")?
}

struct TtfpDriver {
    /// Re-triggers the measurement hotkey. A `Send` closure rather than the
    /// `MeasurementHotKey` itself, whose `GlobalHotKeyManager` is `!Send` and
    /// thread-affine — see [`MeasurementHotKey::trigger_fn`].
    trigger: Box<dyn Fn() -> anyhow::Result<()> + Send + 'static>,
    needs_manual_trigger: bool,
    cycles: usize,
    timeout: Duration,
    hidden_hotkey_rx: mpsc::Receiver<HotkeyActivation>,
    pending_hotkey_at: Arc<std::sync::Mutex<Option<Instant>>>,
    frame_rx: mpsc::Receiver<TtfpFrameMeasurement>,
    launcher: slint::Weak<LauncherWindow>,
    visible: Arc<AtomicBool>,
    animation: Arc<Mutex<LauncherAnimationController>>,
}

fn run_ttfp_driver(driver: TtfpDriver) -> anyhow::Result<()> {
    let mut samples = Vec::with_capacity(driver.cycles);
    for cycle in 1..=driver.cycles {
        if driver.needs_manual_trigger {
            write_diagnostic(format_args!(
                "ah-background measure-ttfp: cycle={cycle} waiting_for_manual_hotkey=true"
            ));
        }
        (driver.trigger)().context("failed to trigger registered global hotkey")?;
        let activation = driver
            .hidden_hotkey_rx
            .recv_timeout(driver.timeout)
            .with_context(|| {
                format!(
                    "hotkey did not reach runtime global-hotkey handler for cycle {cycle} within {} ms",
                    driver.timeout.as_millis()
                )
            })?;

        {
            let mut pending =
                driver.pending_hotkey_at.lock().expect("TTFP pending timestamp mutex poisoned");
            *pending = Some(activation.hotkey_at);
        }

        invoke_show_for_measurement(
            &driver.launcher,
            &driver.visible,
            &driver.animation,
            driver.timeout,
        )
        .with_context(|| format!("failed to show launcher for cycle {cycle}"))?;
        let frame = driver.frame_rx.recv_timeout(driver.timeout).with_context(|| {
            format!(
                "first rendered frame was not observed for cycle {cycle} within {} ms",
                driver.timeout.as_millis()
            )
        })?;

        let elapsed = frame.elapsed();
        write_diagnostic(format_args!(
            "ah-background measure-ttfp: cycle={cycle} hotkey_to_first_frame_us={}",
            elapsed.as_micros()
        ));
        samples.push(elapsed);

        invoke_hide_for_measurement(
            &driver.launcher,
            &driver.visible,
            &driver.animation,
            driver.timeout,
        )
        .with_context(|| format!("failed to hide launcher after cycle {cycle}"))?;
        while driver.hidden_hotkey_rx.try_recv().is_ok() {}
    }

    let stats = TtfpStats::from_samples(&samples)?;
    write_diagnostic(format_args!(
        "ah-background measure-ttfp: cycles={} median_us={} p95_us={} p99_us={}",
        stats.cycles, stats.median_us, stats.p95_us, stats.p99_us
    ));

    if stats.median_us > 10_000 {
        return Err(anyhow!(
            "TTFP median {} us exceeds M12b L2b/L2c target <= 10000 us",
            stats.median_us
        ));
    }

    Ok(())
}

/// What a `show-launcher` request does: queue the show on Slint's event loop
/// and wait for it, so the answer says whether the window was shown.
fn launcher_show_handler(
    launcher: slint::Weak<LauncherWindow>,
    visible: Arc<AtomicBool>,
    animation: Arc<Mutex<LauncherAnimationController>>,
) -> Arc<ah_core::resident::launcher_control::ShowHandler> {
    Arc::new(move || {
        invoke_show_for_measurement(&launcher, &visible, &animation, Duration::from_secs(5))
            .map_err(|err| format!("{err:#}"))
    })
}

fn invoke_show_for_measurement(
    launcher: &slint::Weak<LauncherWindow>,
    visible: &Arc<AtomicBool>,
    animation: &Arc<Mutex<LauncherAnimationController>>,
    timeout: Duration,
) -> anyhow::Result<()> {
    let (tx, rx) = mpsc::channel();
    let launcher = launcher.clone();
    let visible = Arc::clone(visible);
    let animation = Arc::clone(animation);
    slint::invoke_from_event_loop(move || {
        let result = launcher
            .upgrade()
            .ok_or_else(|| "launcher window was dropped".to_owned())
            .and_then(|ui| {
                show_launcher(&ui, &visible, &animation, true).map_err(|err| format!("{err:#}"))?;
                ui.window().request_redraw();
                Ok(())
            });
        let _ = tx.send(result);
    })
    .context("failed to queue launcher show on Slint event loop")?;
    rx.recv_timeout(timeout)
        .context("timed out waiting for launcher show on Slint event loop")?
        .map_err(anyhow::Error::msg)
}

fn invoke_hide_for_measurement(
    launcher: &slint::Weak<LauncherWindow>,
    visible: &Arc<AtomicBool>,
    animation: &Arc<Mutex<LauncherAnimationController>>,
    timeout: Duration,
) -> anyhow::Result<()> {
    let (tx, rx) = mpsc::channel();
    let launcher = launcher.clone();
    let visible = Arc::clone(visible);
    let animation = Arc::clone(animation);
    slint::invoke_from_event_loop(move || {
        let result = launcher
            .upgrade()
            .ok_or_else(|| "launcher window was dropped".to_owned())
            .map(|ui| hide_launcher_immediately(&ui, &visible, &animation));
        let _ = tx.send(result);
    })
    .context("failed to queue launcher hide on Slint event loop")?;
    rx.recv_timeout(timeout)
        .context("timed out waiting for launcher hide on Slint event loop")?
        .map_err(anyhow::Error::msg)
}

fn ensure_hidden_default_size(controller: &LauncherController) -> anyhow::Result<()> {
    if controller.is_visible() {
        return Err(anyhow!("launcher window must start hidden"));
    }

    let logical_width =
        controller.window().size().width as f32 / controller.window().scale_factor();
    if (logical_width - DEFAULT_WINDOW_WIDTH as f32).abs() > 0.5 {
        return Err(anyhow!(
            "launcher window width is {logical_width}, expected {DEFAULT_WINDOW_WIDTH}"
        ));
    }

    Ok(())
}

fn write_diagnostic(args: std::fmt::Arguments<'_>) {
    use std::io::Write;

    let mut stderr = std::io::stderr();
    let _ = stderr.write_fmt(args);
    let _ = stderr.write_all(b"\n");
}

#[allow(dead_code)]
enum RegisteredLauncherShortcuts {
    /// `background.quick-launch-shortcuts` is off: nothing is registered. The
    /// launcher stays reachable from the tray and `ah server show-launcher`.
    Off,
    Global(RegisteredLauncherHotKeys),
    #[cfg(target_os = "linux")]
    Portal(LinuxPortalLauncherHotKeys),
}

#[derive(Clone)]
struct LauncherShortcutContext {
    launcher: slint::Weak<LauncherWindow>,
    view_model: Arc<Mutex<LauncherViewModel>>,
    visible: Arc<AtomicBool>,
    animation: Arc<Mutex<LauncherAnimationController>>,
    audio_controller: AudioEntryController,
    /// Shortcut use, for the idle decision of the self-relaunch (PKG-AREQ8
    /// item 13).
    activity: self_relaunch::ActivityTracker,
}

impl RegisteredLauncherShortcuts {
    fn new(
        quick_launch: bool,
        coding_hotkey: HotKey,
        chat_hotkey: HotKey,
        hold_to_talk_hotkey: HotKey,
        context: LauncherShortcutContext,
        tray_updates: &mpsc::Sender<tray::TrayUpdate>,
    ) -> Self {
        // Off registers nothing: no OS hotkey manager, no Wayland portal
        // session (specs/Slint-Tier1-Launcher-PRD.md, "Quick-launch mode").
        let requested = shortcuts::requested_shortcuts(
            quick_launch,
            vec![
                (ShortcutKind::Coding, coding_hotkey),
                (ShortcutKind::WebChat, chat_hotkey),
                (ShortcutKind::HoldToTalk, hold_to_talk_hotkey),
            ],
        );
        if requested.is_empty() {
            write_diagnostic(format_args!(
                "ah-background: {} is off; no global shortcuts are registered \
                 (the tray and `ah server show-launcher` still open the launcher)",
                shortcuts::QUICK_LAUNCH_SHORTCUTS_KEY
            ));
            return Self::Off;
        }
        #[cfg(target_os = "linux")]
        if env::var_os("WAYLAND_DISPLAY").is_some() {
            match LinuxPortalLauncherHotKeys::new(
                coding_hotkey,
                chat_hotkey,
                hold_to_talk_hotkey,
                context.clone(),
            ) {
                Ok(portal) => return Self::Portal(portal),
                Err(err) => {
                    write_diagnostic(format_args!(
                        "ah-background wayland global shortcuts portal unavailable: {err:#}; falling back to global-hotkey"
                    ));
                }
            }
        }

        Self::Global(RegisteredLauncherHotKeys::new(
            coding_hotkey,
            chat_hotkey,
            hold_to_talk_hotkey,
            context,
            tray_updates,
        ))
    }
}

struct RegisteredLauncherHotKeys {
    registrar: Box<dyn HotKeyRegistrar>,
    /// The shortcuts the registrar accepted; the others are in the tray menu.
    registered: Vec<HotKey>,
}

impl RegisteredLauncherHotKeys {
    fn new(
        coding_hotkey: HotKey,
        chat_hotkey: HotKey,
        hold_to_talk_hotkey: HotKey,
        context: LauncherShortcutContext,
        tray_updates: &mpsc::Sender<tray::TrayUpdate>,
    ) -> Self {
        // A shortcut that cannot be registered degrades: the failure goes to
        // the tray menu and the diagnostic stream, and the launcher runs on.
        let registrar: Box<dyn HotKeyRegistrar> = match GlobalHotKeyManager::new() {
            Ok(manager) => Box::new(manager),
            Err(err) => Box::new(UnavailableRegistrar {
                reason: format!("failed to create global hotkey manager: {err}"),
            }),
        };
        let outcome = register_startup_shortcuts(
            registrar.as_ref(),
            &[
                (ShortcutKind::Coding, coding_hotkey),
                (ShortcutKind::WebChat, chat_hotkey),
                (ShortcutKind::HoldToTalk, hold_to_talk_hotkey),
            ],
            tray_updates,
            &mut |line| write_diagnostic(format_args!("{line}")),
        );

        let coding_hotkey_id = coding_hotkey.id();
        let chat_hotkey_id = chat_hotkey.id();
        let hold_to_talk_hotkey_id = hold_to_talk_hotkey.id();
        let launcher = Arc::new(context.launcher);
        let view_model = context.view_model;
        let visible = context.visible;
        let animation = context.animation;
        let audio_controller = context.audio_controller;
        let activity = context.activity;
        GlobalHotKeyEvent::set_event_handler(Some({
            let launcher = Arc::clone(&launcher);
            let view_model = Arc::clone(&view_model);
            let visible = Arc::clone(&visible);
            let animation = Arc::clone(&animation);
            move |event: GlobalHotKeyEvent| {
                // Held until the action below has run on the event loop.
                let action = activity.begin_shortcut_action(tray::unix_now_ms());
                if event.id() == hold_to_talk_hotkey_id {
                    match event.state() {
                        HotKeyState::Pressed => {
                            audio_controller.send(AudioEntryCommand::HoldToTalkPressed);
                        }
                        HotKeyState::Released => {
                            audio_controller.send(AudioEntryCommand::HoldToTalkReleased);
                        }
                    }
                    return;
                }
                if event.state() != HotKeyState::Pressed {
                    return;
                }

                let mode = if event.id() == coding_hotkey_id {
                    LauncherMode::CodingTask
                } else if event.id() == chat_hotkey_id {
                    LauncherMode::WebChat
                } else {
                    return;
                };

                let launcher = Arc::clone(&launcher);
                let view_model = Arc::clone(&view_model);
                let visible = Arc::clone(&visible);
                let animation = Arc::clone(&animation);
                let _ = slint::invoke_from_event_loop(move || {
                    let _action = action;
                    if let Some(ui) = launcher.upgrade() {
                        if let Err(err) = apply_launcher_hotkey_activation(
                            &ui,
                            &view_model,
                            &visible,
                            &animation,
                            mode,
                            true,
                        ) {
                            write_diagnostic(format_args!(
                                "ah-background direct hotkey activation failed: {err:#}"
                            ));
                        }
                    }
                });
            }
        }));

        Self {
            registrar,
            registered: outcome.registered.into_iter().map(|(_, hotkey)| hotkey).collect(),
        }
    }
}

impl Drop for RegisteredLauncherHotKeys {
    fn drop(&mut self) {
        GlobalHotKeyEvent::set_event_handler::<fn(GlobalHotKeyEvent)>(None);
        for hotkey in &self.registered {
            self.registrar.unregister(*hotkey);
        }
    }
}

#[cfg(target_os = "linux")]
struct LinuxPortalLauncherHotKeys {
    _thread: std::thread::JoinHandle<()>,
}

#[cfg(target_os = "linux")]
impl LinuxPortalLauncherHotKeys {
    fn new(
        coding_hotkey: HotKey,
        chat_hotkey: HotKey,
        hold_to_talk_hotkey: HotKey,
        context: LauncherShortcutContext,
    ) -> anyhow::Result<Self> {
        let (ready_tx, ready_rx) = mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("ah-background-wayland-global-shortcuts".to_owned())
            .spawn(move || {
                let runtime =
                    match tokio::runtime::Builder::new_current_thread().enable_all().build() {
                        Ok(runtime) => runtime,
                        Err(err) => {
                            let _ = ready_tx.send(Err(anyhow!(
                                "failed to create Wayland shortcuts runtime: {err}"
                            )));
                            return;
                        }
                    };

                let result = runtime.block_on(run_linux_global_shortcuts_portal(
                    coding_hotkey,
                    chat_hotkey,
                    hold_to_talk_hotkey,
                    context,
                    ready_tx,
                ));
                if let Err(err) = result {
                    write_diagnostic(format_args!(
                        "ah-background wayland global shortcuts portal stopped: {err:#}"
                    ));
                }
            })
            .context("failed to spawn Wayland global shortcuts portal thread")?;

        ready_rx
            .recv_timeout(Duration::from_secs(8))
            .context("timed out waiting for Wayland global shortcuts portal registration")??;
        Ok(Self { _thread: thread })
    }
}

#[cfg(target_os = "linux")]
async fn run_linux_global_shortcuts_portal(
    coding_hotkey: HotKey,
    chat_hotkey: HotKey,
    hold_to_talk_hotkey: HotKey,
    context: LauncherShortcutContext,
    ready_tx: mpsc::Sender<anyhow::Result<()>>,
) -> anyhow::Result<()> {
    use ashpd::desktop::{
        CreateSessionOptions,
        global_shortcuts::{BindShortcutsOptions, GlobalShortcuts, NewShortcut},
    };

    let proxy = GlobalShortcuts::new()
        .await
        .context("creating org.freedesktop.portal.GlobalShortcuts proxy")?;
    let session = proxy
        .create_session(CreateSessionOptions::default())
        .await
        .context("creating XDG global shortcuts session")?;
    let shortcuts = [
        NewShortcut::new("coding", "Open Agent Harbor coding task launcher").preferred_trigger(
            Some(xdg_shortcut_trigger_for_hotkey(coding_hotkey)?.as_str()),
        ),
        NewShortcut::new("chat", "Open Agent Harbor web chat launcher")
            .preferred_trigger(Some(xdg_shortcut_trigger_for_hotkey(chat_hotkey)?.as_str())),
        NewShortcut::new("hold-to-talk", "Hold to send Agent Harbor voice message")
            .preferred_trigger(Some(
                xdg_shortcut_trigger_for_hotkey(hold_to_talk_hotkey)?.as_str(),
            )),
    ];
    let request = proxy
        .bind_shortcuts(&session, &shortcuts, None, BindShortcutsOptions::default())
        .await
        .context("binding XDG global shortcuts")?;
    let response = request.response().context("XDG global shortcuts bind response")?;
    write_diagnostic(format_args!(
        "ah-background wayland global shortcuts portal: version={} shortcuts={}",
        proxy.version(),
        response.shortcuts().len()
    ));

    let mut activated = Box::pin(
        proxy
            .receive_activated()
            .await
            .context("subscribing to XDG global shortcut activations")?,
    );
    let mut deactivated = Box::pin(
        proxy
            .receive_deactivated()
            .await
            .context("subscribing to XDG global shortcut deactivations")?,
    );
    let _ = ready_tx.send(Ok(()));

    loop {
        tokio::select! {
            event = activated.next() => {
                let Some(event) = event else {
                    return Err(anyhow!("XDG global shortcut activation stream ended"));
                };
                handle_portal_shortcut(
                    event.shortcut_id(),
                    true,
                    &context,
                );
            }
            event = deactivated.next() => {
                let Some(event) = event else {
                    return Err(anyhow!("XDG global shortcut deactivation stream ended"));
                };
                handle_portal_shortcut(
                    event.shortcut_id(),
                    false,
                    &context,
                );
            }
        }
    }
}

#[cfg(target_os = "linux")]
fn handle_portal_shortcut(shortcut_id: &str, activated: bool, context: &LauncherShortcutContext) {
    let _action = context.activity.begin_shortcut_action(tray::unix_now_ms());
    match (shortcut_id, activated) {
        ("coding", true) => queue_direct_entry_activation(
            context.launcher.clone(),
            Arc::clone(&context.view_model),
            Arc::clone(&context.visible),
            Arc::clone(&context.animation),
            LauncherMode::CodingTask,
        ),
        ("chat", true) => queue_direct_entry_activation(
            context.launcher.clone(),
            Arc::clone(&context.view_model),
            Arc::clone(&context.visible),
            Arc::clone(&context.animation),
            LauncherMode::WebChat,
        ),
        ("hold-to-talk", true) => {
            context.audio_controller.send(AudioEntryCommand::HoldToTalkPressed);
        }
        ("hold-to-talk", false) => {
            context.audio_controller.send(AudioEntryCommand::HoldToTalkReleased);
        }
        _ => {}
    }
}

#[cfg(target_os = "linux")]
fn queue_direct_entry_activation(
    launcher: slint::Weak<LauncherWindow>,
    view_model: Arc<Mutex<LauncherViewModel>>,
    visible: Arc<AtomicBool>,
    animation: Arc<Mutex<LauncherAnimationController>>,
    mode: LauncherMode,
) {
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(ui) = launcher.upgrade() {
            if let Err(err) =
                apply_launcher_hotkey_activation(&ui, &view_model, &visible, &animation, mode, true)
            {
                write_diagnostic(format_args!(
                    "ah-background portal hotkey activation failed: {err:#}"
                ));
            }
        }
    });
}

#[cfg(target_os = "linux")]
fn xdg_shortcut_trigger_for_hotkey(hotkey: HotKey) -> anyhow::Result<String> {
    let mut parts = Vec::new();
    if hotkey.mods.contains(Modifiers::CONTROL) {
        parts.push("CTRL".to_owned());
    }
    if hotkey.mods.contains(Modifiers::ALT) {
        parts.push("ALT".to_owned());
    }
    if hotkey.mods.contains(Modifiers::SHIFT) {
        parts.push("SHIFT".to_owned());
    }
    if hotkey.mods.intersects(Modifiers::SUPER | Modifiers::META) {
        parts.push("LOGO".to_owned());
    }

    parts.push(xdg_key_identifier_for_code(hotkey.key)?.to_owned());
    Ok(parts.join("+"))
}

#[cfg(target_os = "linux")]
fn xdg_key_identifier_for_code(code: Code) -> anyhow::Result<&'static str> {
    let key = match code {
        Code::Space => "space",
        Code::Enter => "Return",
        Code::Tab => "Tab",
        Code::Escape => "Escape",
        Code::KeyA => "a",
        Code::KeyB => "b",
        Code::KeyC => "c",
        Code::KeyD => "d",
        Code::KeyE => "e",
        Code::KeyF => "f",
        Code::KeyG => "g",
        Code::KeyH => "h",
        Code::KeyI => "i",
        Code::KeyJ => "j",
        Code::KeyK => "k",
        Code::KeyL => "l",
        Code::KeyM => "m",
        Code::KeyN => "n",
        Code::KeyO => "o",
        Code::KeyP => "p",
        Code::KeyQ => "q",
        Code::KeyR => "r",
        Code::KeyS => "s",
        Code::KeyT => "t",
        Code::KeyU => "u",
        Code::KeyV => "v",
        Code::KeyW => "w",
        Code::KeyX => "x",
        Code::KeyY => "y",
        Code::KeyZ => "z",
        _ => {
            return Err(anyhow!(
                "XDG global shortcuts portal does not support registering key {:?}",
                code
            ));
        }
    };
    Ok(key)
}

struct RegisteredHotKey {
    manager: GlobalHotKeyManager,
    hotkey: HotKey,
}

impl RegisteredHotKey {
    fn new(
        hotkey: HotKey,
        launcher: slint::Weak<LauncherWindow>,
        visible: Arc<AtomicBool>,
        animation: Arc<Mutex<LauncherAnimationController>>,
        hidden_hotkey_tx: mpsc::Sender<HotkeyActivation>,
    ) -> anyhow::Result<Self> {
        let manager =
            GlobalHotKeyManager::new().context("failed to create global hotkey manager")?;
        manager
            .register(hotkey)
            .with_context(|| format!("failed to register global hotkey {hotkey}"))?;

        let hotkey_id = hotkey.id();
        let launcher = Arc::new(launcher);
        GlobalHotKeyEvent::set_event_handler(Some({
            let launcher = Arc::clone(&launcher);
            let visible = Arc::clone(&visible);
            let animation = Arc::clone(&animation);
            move |event: GlobalHotKeyEvent| {
                if event.id() != hotkey_id || event.state() != HotKeyState::Pressed {
                    return;
                }

                if visible.load(Ordering::SeqCst) {
                    let launcher = Arc::clone(&launcher);
                    let visible = Arc::clone(&visible);
                    let animation = Arc::clone(&animation);
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = launcher.upgrade() {
                            hide_launcher(&ui, &visible, &animation);
                        }
                    });
                } else {
                    let _ = hidden_hotkey_tx.send(HotkeyActivation {
                        hotkey_at: Instant::now(),
                    });
                }
            }
        }));

        Ok(Self { manager, hotkey })
    }
}

impl Drop for RegisteredHotKey {
    fn drop(&mut self) {
        GlobalHotKeyEvent::set_event_handler::<fn(GlobalHotKeyEvent)>(None);
        let _ = self.manager.unregister(self.hotkey);
    }
}

enum MeasurementHotKey {
    // Field held purely for its Drop side effect (unregisters the hotkey).
    GlobalHotKey(#[allow(dead_code)] RegisteredHotKey),
    #[cfg(target_os = "linux")]
    KwinWayland(KwinWaylandMeasurementHotKey),
}

impl MeasurementHotKey {
    fn new(
        hotkey: HotKey,
        launcher: slint::Weak<LauncherWindow>,
        visible: Arc<AtomicBool>,
        animation: Arc<Mutex<LauncherAnimationController>>,
        hidden_hotkey_tx: mpsc::Sender<HotkeyActivation>,
    ) -> anyhow::Result<Self> {
        #[cfg(target_os = "linux")]
        {
            if KwinWaylandMeasurementHotKey::is_available() {
                return KwinWaylandMeasurementHotKey::new(hotkey, hidden_hotkey_tx)
                    .map(Self::KwinWayland);
            }
        }

        RegisteredHotKey::new(hotkey, launcher, visible, animation, hidden_hotkey_tx)
            .map(Self::GlobalHotKey)
    }

    fn backend_name(&self) -> &'static str {
        match self {
            Self::GlobalHotKey(_) => global_hotkey_backend_name(),
            #[cfg(target_os = "linux")]
            Self::KwinWayland(_) => "kwin-kglobalaccel-dbus-diagnostic",
        }
    }

    fn timestamp_label(&self) -> &'static str {
        match self {
            Self::GlobalHotKey(_) => "global-hotkey-pressed-to-slint-after-rendering",
            #[cfg(target_os = "linux")]
            Self::KwinWayland(_) => "kglobalaccel-invokeShortcut-signal-to-slint-after-rendering",
        }
    }

    fn needs_manual_trigger(&self) -> bool {
        #[cfg(target_os = "macos")]
        {
            matches!(self, Self::GlobalHotKey(_))
        }

        #[cfg(not(target_os = "macos"))]
        {
            false
        }
    }

    /// Build a `Send` closure that re-triggers the measurement hotkey.
    ///
    /// `MeasurementHotKey` itself owns thread-affine OS resources — on Windows
    /// `GlobalHotKeyManager` holds a message-only window that must be created
    /// on, used by, and destroyed on a single thread (it is `!Send`). The TTFP
    /// driver runs on its own thread, so it receives only this `Send` trigger
    /// closure; the `MeasurementHotKey` value stays on, and is dropped by, the
    /// thread that created it. The closure captures only `Send` data (a
    /// `Copy` `HotKey`, or the KWin action name), never the manager.
    fn trigger_fn(&self) -> Box<dyn Fn() -> anyhow::Result<()> + Send + 'static> {
        match self {
            #[cfg(target_os = "macos")]
            Self::GlobalHotKey(_) => Box::new(|| Ok(())),
            #[cfg(not(target_os = "macos"))]
            Self::GlobalHotKey(registration) => {
                let hotkey = registration.hotkey;
                Box::new(move || platform::trigger_hotkey(hotkey))
            }
            #[cfg(target_os = "linux")]
            Self::KwinWayland(registration) => {
                let action_name = registration.action_name.clone();
                Box::new(move || {
                    run_qdbus([
                        "org.kde.kglobalaccel",
                        "/component/kwin",
                        "org.kde.kglobalaccel.Component.invokeShortcut",
                        &action_name,
                    ])
                    .with_context(|| format!("failed to invoke KWin shortcut {action_name}"))
                })
            }
        }
    }
}

#[cfg(target_os = "linux")]
struct KwinWaylandMeasurementHotKey {
    action_name: String,
    plugin_name: String,
    script_path: PathBuf,
    monitor: Child,
}

#[cfg(target_os = "linux")]
impl KwinWaylandMeasurementHotKey {
    fn is_available() -> bool {
        env::var_os("WAYLAND_DISPLAY").is_some()
            && command_status_ok(Command::new("qdbus").args([
                "org.kde.KWin",
                "/Scripting",
                "org.freedesktop.DBus.Peer.Ping",
            ]))
            && command_status_ok(Command::new("qdbus").args([
                "org.kde.kglobalaccel",
                "/kglobalaccel",
                "org.freedesktop.DBus.Peer.Ping",
            ]))
    }

    fn new(
        hotkey: HotKey,
        hidden_hotkey_tx: mpsc::Sender<HotkeyActivation>,
    ) -> anyhow::Result<Self> {
        let process_id = std::process::id();
        let action_name = format!("ah-background-measure-ttfp-{process_id}");
        let plugin_name = format!("ah-background-ttfp-{process_id}");
        let script_path = env::temp_dir().join(format!("{plugin_name}.js"));
        std::fs::write(
            &script_path,
            format!(
                "registerShortcut({:?}, {:?}, {:?}, function() {{}});\n",
                action_name,
                "Agent Harbor TTFP",
                kwin_key_sequence(hotkey)?
            ),
        )
        .with_context(|| {
            format!(
                "failed to write KWin measurement script {}",
                script_path.display()
            )
        })?;

        run_qdbus([
            "org.kde.KWin",
            "/Scripting",
            "org.kde.kwin.Scripting.loadScript",
            script_path
                .to_str()
                .ok_or_else(|| anyhow!("KWin script path is not valid UTF-8"))?,
            &plugin_name,
        ])
        .context("failed to load KWin measurement shortcut script")?;
        run_qdbus(["org.kde.KWin", "/Scripting", "org.kde.kwin.Scripting.start"])
            .context("failed to start KWin measurement shortcut script")?;

        let (ready_tx, ready_rx) = mpsc::channel();
        let mut monitor = Command::new("dbus-monitor")
            .arg("type='signal',interface='org.kde.kglobalaccel.Component',member='globalShortcutPressed'")
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .context("failed to start dbus-monitor for KGlobalAccel shortcut events")?;
        let stdout = monitor
            .stdout
            .take()
            .ok_or_else(|| anyhow!("dbus-monitor stdout was not captured"))?;
        std::thread::spawn({
            let action_name = action_name.clone();
            move || {
                monitor_kglobalaccel_shortcut(stdout, &action_name, hidden_hotkey_tx, ready_tx);
            }
        });

        ready_rx
            .recv_timeout(Duration::from_secs(2))
            .context("timed out waiting for dbus-monitor to attach to KGlobalAccel")?;

        write_diagnostic(format_args!(
            "ah-background measure-ttfp: kwin_wayland_shortcut={} activation=org.kde.kglobalaccel.Component.invokeShortcut",
            action_name
        ));
        write_diagnostic(format_args!(
            "ah-background measure-ttfp: diagnostic_only=true limitation=KGlobalAccel invokeShortcut bypasses compositor key-event matching and is not an M12b L2c validation"
        ));

        Ok(Self {
            action_name,
            plugin_name,
            script_path,
            monitor,
        })
    }
}

#[cfg(target_os = "linux")]
impl Drop for KwinWaylandMeasurementHotKey {
    fn drop(&mut self) {
        let _ = self.monitor.kill();
        let _ = self.monitor.wait();
        let _ = run_qdbus([
            "org.kde.KWin",
            "/Scripting",
            "org.kde.kwin.Scripting.unloadScript",
            &self.plugin_name,
        ]);
        let _ = std::fs::remove_file(&self.script_path);
    }
}

#[cfg(target_os = "linux")]
fn monitor_kglobalaccel_shortcut(
    stdout: impl std::io::Read,
    action_name: &str,
    hidden_hotkey_tx: mpsc::Sender<HotkeyActivation>,
    ready_tx: mpsc::Sender<()>,
) {
    let reader = BufReader::new(stdout);
    let action_marker = format!("string \"{action_name}\"");
    let mut ready_sent = false;
    let mut in_shortcut_signal = false;
    let mut saw_kwin_component = false;

    for line in reader.lines().map_while(Result::ok) {
        if !ready_sent {
            let _ = ready_tx.send(());
            ready_sent = true;
        }

        if line.contains("member=globalShortcutPressed") {
            in_shortcut_signal = true;
            saw_kwin_component = false;
            continue;
        }

        if !in_shortcut_signal {
            continue;
        }

        if line.contains("string \"kwin\"") {
            saw_kwin_component = true;
            continue;
        }

        if saw_kwin_component && line.contains(&action_marker) {
            let _ = hidden_hotkey_tx.send(HotkeyActivation {
                hotkey_at: Instant::now(),
            });
            in_shortcut_signal = false;
        }
    }
}

#[cfg(target_os = "linux")]
fn kwin_key_sequence(hotkey: HotKey) -> anyhow::Result<String> {
    let mut parts = Vec::new();
    if hotkey.mods.contains(Modifiers::CONTROL) {
        parts.push("Ctrl");
    }
    if hotkey.mods.contains(Modifiers::ALT) {
        parts.push("Alt");
    }
    if hotkey.mods.contains(Modifiers::SHIFT) {
        parts.push("Shift");
    }
    if hotkey.mods.intersects(Modifiers::SUPER | Modifiers::META) {
        parts.push("Meta");
    }

    parts.push(match hotkey.key {
        Code::Space => "Space",
        Code::KeyA => "A",
        Code::KeyB => "B",
        Code::KeyC => "C",
        Code::KeyD => "D",
        Code::KeyE => "E",
        Code::KeyF => "F",
        Code::KeyG => "G",
        Code::KeyH => "H",
        Code::KeyI => "I",
        Code::KeyJ => "J",
        Code::KeyK => "K",
        Code::KeyL => "L",
        Code::KeyM => "M",
        Code::KeyN => "N",
        Code::KeyO => "O",
        Code::KeyP => "P",
        Code::KeyQ => "Q",
        Code::KeyR => "R",
        Code::KeyS => "S",
        Code::KeyT => "T",
        Code::KeyU => "U",
        Code::KeyV => "V",
        Code::KeyW => "W",
        Code::KeyX => "X",
        Code::KeyY => "Y",
        Code::KeyZ => "Z",
        _ => {
            return Err(anyhow!(
                "KWin TTFP measurement does not support registering key {:?}",
                hotkey.key
            ));
        }
    });

    Ok(parts.join("+"))
}

#[cfg(target_os = "linux")]
fn command_status_ok(command: &mut Command) -> bool {
    command
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

#[cfg(target_os = "linux")]
fn run_qdbus<const N: usize>(args: [&str; N]) -> anyhow::Result<()> {
    let output = Command::new("qdbus")
        .args(args)
        .reliable_output()
        .context("failed to execute qdbus")?;
    if output.status.success() {
        return Ok(());
    }

    Err(anyhow!(
        "qdbus exited with status {}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr).trim()
    ))
}

fn default_coding_hotkey_string() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "Cmd+Shift+Space"
    }

    #[cfg(not(target_os = "macos"))]
    {
        "Super+Shift+Space"
    }
}

fn default_chat_hotkey_string() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "Cmd+Alt+Shift+Space"
    }

    #[cfg(not(target_os = "macos"))]
    {
        "Super+Alt+Shift+Space"
    }
}

fn validate_hotkey_value(value: &str) -> anyhow::Result<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(anyhow!("hotkey must not be empty"));
    }
    trimmed
        .parse::<HotKey>()
        .with_context(|| format!("invalid hotkey '{trimmed}'"))?;
    Ok(trimmed.to_owned())
}

fn ensure_distinct_hotkeys(
    coding_hotkey: &str,
    chat_hotkey: &str,
    hold_to_talk_hotkey: &str,
) -> anyhow::Result<()> {
    let coding = coding_hotkey
        .parse::<HotKey>()
        .with_context(|| format!("invalid coding hotkey '{coding_hotkey}'"))?;
    let chat = chat_hotkey
        .parse::<HotKey>()
        .with_context(|| format!("invalid web chat hotkey '{chat_hotkey}'"))?;
    let hold_to_talk = hold_to_talk_hotkey
        .parse::<HotKey>()
        .with_context(|| format!("invalid hold-to-talk hotkey '{hold_to_talk_hotkey}'"))?;
    if coding.id() == chat.id() {
        return Err(anyhow!(
            "coding and web chat hotkeys must be different; both resolve to {coding_hotkey}"
        ));
    }
    if coding.id() == hold_to_talk.id() {
        return Err(anyhow!(
            "coding and hold-to-talk hotkeys must be different; both resolve to {coding_hotkey}"
        ));
    }
    if chat.id() == hold_to_talk.id() {
        return Err(anyhow!(
            "web chat and hold-to-talk hotkeys must be different; both resolve to {chat_hotkey}"
        ));
    }
    Ok(())
}

/// `install [--binary <PATH> | --appimage <PATH> [--extract-base <DIR>]]`: the
/// binary to register, or the AppImage whose `--background-process` start is
/// registered, and for an extracted one its private extraction base (rule 6).
type InstallArgs = (Option<PathBuf>, Option<PathBuf>, Option<PathBuf>);

fn parse_install_args<I>(args: &mut I) -> anyhow::Result<InstallArgs>
where
    I: Iterator<Item = OsString>,
{
    let mut binary_path = None;
    let mut appimage = None;
    let mut extract_base = None;
    while let Some(arg) = args.next() {
        let arg = arg
            .into_string()
            .map_err(|_| anyhow!("install arguments must be valid UTF-8"))?;
        let (option, inline) = match arg.split_once('=') {
            Some((option, value)) => (option.to_owned(), Some(value.to_owned())),
            None => (arg.clone(), None),
        };
        let slot = match option.as_str() {
            "--binary" => &mut binary_path,
            "--appimage" => &mut appimage,
            "--extract-base" => &mut extract_base,
            _ => return Err(anyhow!("unsupported install argument: {arg}")),
        };
        let value = match inline {
            Some(value) => value,
            None => args
                .next()
                .ok_or_else(|| anyhow!("install {option} requires a value"))?
                .into_string()
                .map_err(|_| anyhow!("install {option} value must be valid UTF-8"))?,
        };
        if slot.replace(PathBuf::from(value)).is_some() {
            return Err(anyhow!("install {option} may only be provided once"));
        }
    }
    if binary_path.is_some() && appimage.is_some() {
        return Err(anyhow!("install takes --binary or --appimage, not both"));
    }
    // A login supervisor has no working directory to resolve it against.
    if appimage.as_ref().is_some_and(|image| !image.is_absolute()) {
        return Err(anyhow!("install --appimage requires an absolute path"));
    }
    if let Some(base) = &extract_base {
        if appimage.is_none() {
            return Err(anyhow!("install --extract-base requires --appimage"));
        }
        if !base.is_absolute() {
            return Err(anyhow!("install --extract-base requires an absolute path"));
        }
        // It becomes a quoted Environment= value of the unit, which cannot
        // hold a line break (systemd.syntax(7)).
        if base.to_string_lossy().chars().any(char::is_control) {
            return Err(anyhow!(
                "install --extract-base must not contain a control character"
            ));
        }
    }

    Ok((binary_path, appimage, extract_base))
}

fn ensure_no_command_args<I>(command: &str, args: &mut I) -> anyhow::Result<()>
where
    I: Iterator<Item = OsString>,
{
    if let Some(arg) = args.next() {
        let arg = arg.into_string().unwrap_or_else(|_| "<non-utf8>".to_owned());
        return Err(anyhow!("{command} does not accept arguments: {arg}"));
    }
    Ok(())
}

fn parse_duration_millis(flag: &str, value: &str, minimum: Duration) -> anyhow::Result<Duration> {
    let millis = value
        .parse::<u64>()
        .with_context(|| format!("{flag} must be an integer number of milliseconds"))?;
    let duration = Duration::from_millis(millis);
    if duration < minimum {
        return Err(anyhow!(
            "{flag} must be at least {} ms",
            minimum.as_millis()
        ));
    }
    Ok(duration)
}

fn parse_duration_seconds(flag: &str, value: &str, minimum: Duration) -> anyhow::Result<Duration> {
    let seconds = value
        .parse::<u64>()
        .with_context(|| format!("{flag} must be an integer number of seconds"))?;
    let duration = Duration::from_secs(seconds);
    if duration < minimum {
        return Err(anyhow!("{flag} must be at least {} s", minimum.as_secs()));
    }
    Ok(duration)
}

fn parse_usize(flag: &str, value: &str, minimum: usize) -> anyhow::Result<usize> {
    let parsed = value.parse::<usize>().with_context(|| format!("{flag} must be an integer"))?;
    if parsed < minimum {
        return Err(anyhow!("{flag} must be at least {minimum}"));
    }
    Ok(parsed)
}

#[derive(Debug, Clone, Copy)]
struct HotkeyActivation {
    hotkey_at: Instant,
}

#[derive(Debug, Clone, Copy)]
struct TtfpFrameMeasurement {
    hotkey_at: Instant,
    frame_at: Instant,
}

impl TtfpFrameMeasurement {
    fn elapsed(self) -> Duration {
        self.frame_at.saturating_duration_since(self.hotkey_at)
    }
}

/// Summary statistics for a TTFP measurement run, expressed in microseconds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TtfpStats {
    pub cycles: usize,
    pub median_us: u128,
    pub p95_us: u128,
    pub p99_us: u128,
}

impl TtfpStats {
    pub fn from_samples(samples: &[Duration]) -> anyhow::Result<Self> {
        if samples.is_empty() {
            return Err(anyhow!("TTFP samples must not be empty"));
        }

        let mut micros = samples.iter().map(Duration::as_micros).collect::<Vec<_>>();
        micros.sort_unstable();
        Ok(Self {
            cycles: micros.len(),
            median_us: median(&micros),
            p95_us: nearest_rank_percentile(&micros, 95),
            p99_us: nearest_rank_percentile(&micros, 99),
        })
    }
}

fn median(sorted: &[u128]) -> u128 {
    let len = sorted.len();
    if len % 2 == 1 {
        sorted[len / 2]
    } else {
        let upper = len / 2;
        (sorted[upper - 1] + sorted[upper]) / 2
    }
}

fn nearest_rank_percentile(sorted: &[u128], percentile: usize) -> u128 {
    debug_assert!(!sorted.is_empty());
    debug_assert!((1..=100).contains(&percentile));
    let rank = (percentile * sorted.len()).div_ceil(100);
    sorted[rank.saturating_sub(1)]
}

#[cfg(target_os = "macos")]
mod native_window {
    use anyhow::{Context, anyhow};
    use objc::{
        msg_send,
        runtime::{NO, Object, YES},
        sel, sel_impl,
    };
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    type NSInteger = isize;
    type NSUInteger = usize;

    // https://developer.apple.com/documentation/appkit/nswindow/stylemask/nonactivatingpanel
    const NS_WINDOW_STYLE_MASK_NONACTIVATING_PANEL: NSUInteger = 1 << 7;

    // https://developer.apple.com/documentation/appkit/nswindow/collectionbehavior
    const NS_WINDOW_COLLECTION_BEHAVIOR_CAN_JOIN_ALL_SPACES: NSUInteger = 1 << 0;
    const NS_WINDOW_COLLECTION_BEHAVIOR_TRANSIENT: NSUInteger = 1 << 3;
    const NS_WINDOW_COLLECTION_BEHAVIOR_IGNORES_CYCLE: NSUInteger = 1 << 6;
    const NS_WINDOW_COLLECTION_BEHAVIOR_FULL_SCREEN_AUXILIARY: NSUInteger = 1 << 8;

    // Matches CoreGraphics' kCGFloatingWindowLevel; winit uses the same value
    // for WindowLevel::AlwaysOnTop on macOS.
    // https://developer.apple.com/documentation/coregraphics/cgwindowlevelkey/kcgfloatingwindowlevelkey
    const NS_FLOATING_WINDOW_LEVEL: NSInteger = 3;

    pub fn backend_name() -> &'static str {
        "slint-winit-appkit-nonactivating-panel"
    }

    pub fn configure_launcher_window(window: &slint::Window) -> anyhow::Result<()> {
        let slint_handle = window.window_handle();
        let handle =
            slint_handle.window_handle().context("failed to read Slint raw window handle")?;
        let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
            return Err(anyhow!(
                "expected AppKit raw window handle for macOS launcher window"
            ));
        };

        let ns_view = appkit.ns_view.as_ptr().cast::<Object>();
        let ns_window: *mut Object = unsafe { msg_send![ns_view, window] };
        if ns_window.is_null() {
            return Err(anyhow!("AppKit NSView is not attached to an NSWindow"));
        }

        unsafe {
            configure_ns_window(ns_window);
        }
        Ok(())
    }

    /// Whether the launcher draws a translucent card over a native blur.
    pub fn supports_vibrancy() -> bool {
        true
    }

    unsafe fn configure_ns_window(ns_window: *mut Object) {
        let style_mask: NSUInteger = msg_send![ns_window, styleMask];
        let _: () = msg_send![
            ns_window,
            setStyleMask: style_mask | NS_WINDOW_STYLE_MASK_NONACTIVATING_PANEL
        ];

        let collection_behavior: NSUInteger = msg_send![ns_window, collectionBehavior];
        let launcher_collection_behavior = collection_behavior
            | NS_WINDOW_COLLECTION_BEHAVIOR_CAN_JOIN_ALL_SPACES
            | NS_WINDOW_COLLECTION_BEHAVIOR_TRANSIENT
            | NS_WINDOW_COLLECTION_BEHAVIOR_IGNORES_CYCLE
            | NS_WINDOW_COLLECTION_BEHAVIOR_FULL_SCREEN_AUXILIARY;
        let _: () = msg_send![ns_window, setCollectionBehavior: launcher_collection_behavior];

        let _: () = msg_send![ns_window, setLevel: NS_FLOATING_WINDOW_LEVEL];
        let _: () = msg_send![ns_window, setCanHide: NO];
        // The composer has no title bar and a transparent backing, so the
        // system shadow (which follows the drawn rounded card) is what lifts
        // it off the windows underneath.
        let _: () = msg_send![ns_window, setHasShadow: YES];
        let _: () = msg_send![ns_window, invalidateShadow];
    }
}

#[cfg(not(target_os = "macos"))]
mod native_window {
    pub fn backend_name() -> &'static str {
        "slint-winit-standard-window"
    }

    pub fn configure_launcher_window(_window: &slint::Window) -> anyhow::Result<()> {
        Ok(())
    }

    // TODO(launcher-blur): Windows 11 (Mica/acrylic through DWM) and KDE
    // (org_kde_kwin_blur) can blur behind the window too; until wired, the
    // card stays opaque there (specs/Slint-Tier1-Launcher-PRD.md, Visual
    // Requirements).
    pub fn supports_vibrancy() -> bool {
        false
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use super::*;
    use x11rb::{
        connection::Connection,
        protocol::{
            xproto::{
                ConnectionExt as XprotoConnectionExt, KEY_PRESS_EVENT, KEY_RELEASE_EVENT, Keycode,
            },
            xtest::ConnectionExt as XtestConnectionExt,
        },
        rust_connection::RustConnection,
    };

    const XK_SPACE: u32 = 0x0020;
    const XK_SHIFT_L: u32 = 0xffe1;
    const XK_CONTROL_L: u32 = 0xffe3;
    const XK_ALT_L: u32 = 0xffe9;
    const XK_SUPER_L: u32 = 0xffeb;

    pub fn trigger_hotkey(hotkey: HotKey) -> anyhow::Result<()> {
        let (conn, screen) = RustConnection::connect(None)
            .context("failed to connect to X11 display for XTEST hotkey synthesis")?;
        conn.xtest_get_version(2, 2)
            .context("failed to query XTEST extension")?
            .reply()
            .context("XTEST extension is unavailable")?;

        let root = conn.setup().roots[screen].root;
        let mut modifiers = Vec::new();
        if hotkey.mods.contains(Modifiers::CONTROL) {
            modifiers.push(XK_CONTROL_L);
        }
        if hotkey.mods.contains(Modifiers::SHIFT) {
            modifiers.push(XK_SHIFT_L);
        }
        if hotkey.mods.contains(Modifiers::ALT) {
            modifiers.push(XK_ALT_L);
        }
        if hotkey.mods.intersects(Modifiers::SUPER | Modifiers::META) {
            modifiers.push(XK_SUPER_L);
        }

        let mut pressed = Vec::new();
        for keysym in modifiers {
            let keycode = keycode_for_keysym(&conn, keysym)?;
            fake_key(&conn, root, KEY_PRESS_EVENT, keycode)?;
            pressed.push(keycode);
        }

        let main_keycode = keycode_for_keysym(&conn, keysym_for_code(hotkey.key)?)?;
        fake_key(&conn, root, KEY_PRESS_EVENT, main_keycode)?;
        fake_key(&conn, root, KEY_RELEASE_EVENT, main_keycode)?;

        for keycode in pressed.into_iter().rev() {
            fake_key(&conn, root, KEY_RELEASE_EVENT, keycode)?;
        }

        conn.flush().context("failed to flush XTEST events")?;
        Ok(())
    }

    fn fake_key(
        conn: &RustConnection,
        root: u32,
        event_type: u8,
        keycode: Keycode,
    ) -> anyhow::Result<()> {
        conn.xtest_fake_input(event_type, keycode, 0, root, 0, 0, 0)
            .context("failed to submit XTEST key event")?
            .check()
            .context("XTEST key event failed")
    }

    fn keysym_for_code(code: Code) -> anyhow::Result<u32> {
        let keysym = match code {
            Code::Space => XK_SPACE,
            Code::KeyA => b'A'.into(),
            Code::KeyB => b'B'.into(),
            Code::KeyC => b'C'.into(),
            Code::KeyD => b'D'.into(),
            Code::KeyE => b'E'.into(),
            Code::KeyF => b'F'.into(),
            Code::KeyG => b'G'.into(),
            Code::KeyH => b'H'.into(),
            Code::KeyI => b'I'.into(),
            Code::KeyJ => b'J'.into(),
            Code::KeyK => b'K'.into(),
            Code::KeyL => b'L'.into(),
            Code::KeyM => b'M'.into(),
            Code::KeyN => b'N'.into(),
            Code::KeyO => b'O'.into(),
            Code::KeyP => b'P'.into(),
            Code::KeyQ => b'Q'.into(),
            Code::KeyR => b'R'.into(),
            Code::KeyS => b'S'.into(),
            Code::KeyT => b'T'.into(),
            Code::KeyU => b'U'.into(),
            Code::KeyV => b'V'.into(),
            Code::KeyW => b'W'.into(),
            Code::KeyX => b'X'.into(),
            Code::KeyY => b'Y'.into(),
            Code::KeyZ => b'Z'.into(),
            _ => {
                return Err(anyhow!(
                    "X11 hotkey verification does not support synthesizing key {:?}",
                    code
                ));
            }
        };
        Ok(keysym)
    }

    fn keycode_for_keysym(conn: &RustConnection, keysym: u32) -> anyhow::Result<Keycode> {
        let setup = conn.setup();
        let min_keycode = setup.min_keycode;
        let keycode_count = setup.max_keycode - min_keycode + 1;
        let mapping = conn
            .get_keyboard_mapping(min_keycode, keycode_count)
            .context("failed to read X11 keyboard mapping")?
            .reply()
            .context("failed to receive X11 keyboard mapping")?;

        let keysyms_per_keycode = mapping.keysyms_per_keycode as usize;
        mapping
            .keysyms
            .chunks(keysyms_per_keycode)
            .position(|keysyms| keysyms.contains(&keysym))
            .map(|index| min_keycode + index as u8)
            .ok_or_else(|| anyhow!("X11 keysym 0x{keysym:x} is not mapped to a keycode"))
    }

    pub struct CpuSample {
        process_ticks: u64,
        ticks_per_second: u64,
    }

    impl CpuSample {
        pub fn read() -> anyhow::Result<Self> {
            let stat = std::fs::read_to_string("/proc/self/stat")
                .context("failed to read /proc/self/stat")?;
            let process_ticks = process_ticks_from_stat(&stat)?;
            let ticks_per_second = ticks_per_second()?;
            Ok(Self {
                process_ticks,
                ticks_per_second,
            })
        }

        pub fn measure(self, end: Self, elapsed: Duration) -> CpuMeasurement {
            let delta_ticks = end.process_ticks.saturating_sub(self.process_ticks);
            let process_cpu_seconds = delta_ticks as f64 / self.ticks_per_second as f64;
            let cpu_percent = process_cpu_seconds / elapsed.as_secs_f64() * 100.0;
            CpuMeasurement {
                elapsed,
                process_cpu_seconds,
                cpu_percent,
            }
        }
    }

    pub struct CpuMeasurement {
        pub elapsed: Duration,
        pub process_cpu_seconds: f64,
        pub cpu_percent: f64,
    }

    fn process_ticks_from_stat(stat: &str) -> anyhow::Result<u64> {
        let after_comm = stat
            .rfind(") ")
            .and_then(|index| stat.get(index + 2..))
            .ok_or_else(|| anyhow!("malformed /proc/self/stat: missing comm terminator"))?;
        let fields = after_comm.split_whitespace().collect::<Vec<_>>();
        let utime = fields
            .get(11)
            .ok_or_else(|| anyhow!("malformed /proc/self/stat: missing utime"))?
            .parse::<u64>()
            .context("failed to parse /proc/self/stat utime")?;
        let stime = fields
            .get(12)
            .ok_or_else(|| anyhow!("malformed /proc/self/stat: missing stime"))?
            .parse::<u64>()
            .context("failed to parse /proc/self/stat stime")?;
        Ok(utime + stime)
    }

    fn ticks_per_second() -> anyhow::Result<u64> {
        // POSIX exposes process CPU accounting in clock ticks; Linux reports
        // the tick frequency through sysconf(_SC_CLK_TCK).
        let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
        if ticks <= 0 {
            return Err(anyhow!("sysconf(_SC_CLK_TCK) returned {ticks}"));
        }
        Ok(ticks as u64)
    }
}

#[cfg(not(target_os = "linux"))]
mod platform {
    use super::*;

    pub fn trigger_hotkey(_hotkey: HotKey) -> anyhow::Result<()> {
        Err(anyhow!(
            "--verify-hotkey-x11 is only available on Linux/X11"
        ))
    }

    pub struct CpuSample;

    impl CpuSample {
        pub fn read() -> anyhow::Result<Self> {
            Err(anyhow!(
                "--measure-idle-cpu-seconds is currently implemented with Linux /proc"
            ))
        }

        pub fn measure(self, _end: Self, _elapsed: Duration) -> CpuMeasurement {
            unreachable!("non-Linux CPU samples cannot be constructed")
        }
    }

    pub struct CpuMeasurement {
        pub elapsed: Duration,
        pub process_cpu_seconds: f64,
        pub cpu_percent: f64,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A hand-moved clock for the confirm view's arming.
    #[derive(Clone)]
    struct ArmingTestClock(Arc<Mutex<Instant>>);

    impl ArmingTestClock {
        fn new() -> Self {
            Self(Arc::new(Mutex::new(Instant::now())))
        }

        fn clock(&self) -> ArmingClock {
            let now = Arc::clone(&self.0);
            Arc::new(move || *now.lock().expect("arming clock"))
        }

        fn now(&self) -> Instant {
            *self.0.lock().expect("arming clock")
        }

        fn advance(&self, by: Duration) {
            *self.0.lock().expect("arming clock") += by;
        }
    }

    /// A launcher on the testing backend with its confirm view installed,
    /// a route to `pending`, and the view's arming clock.
    struct ConfirmViewHarness {
        controller: LauncherController,
        presenter: LauncherConfirmPresenter,
        pending: Arc<voice_confirm::PendingReadBacks>,
        route: voice_confirm::AnswerRoute,
        clock: ArmingTestClock,
        /// Whether the route's automation probe reports a session.
        automation: Arc<AtomicBool>,
    }

    impl ConfirmViewHarness {
        fn new() -> Self {
            i_slint_backend_testing::init_no_event_loop();
            let controller = LauncherController::new_for_test().expect("create launcher");
            controller.show().expect("show launcher");
            let clock = ArmingTestClock::new();
            let presenter = LauncherConfirmPresenter::with_clock(&controller, clock.clock());
            presenter.install(&controller.ui);
            let pending = Arc::new(voice_confirm::PendingReadBacks::new(Arc::new(|| {
                Some(Duration::ZERO)
            })));
            let automation = Arc::new(AtomicBool::new(false));
            let probe_flag = Arc::clone(&automation);
            let route = voice_confirm::AnswerRoute::for_test(
                Arc::clone(&pending),
                Arc::new(move || {
                    if probe_flag.load(Ordering::SeqCst) {
                        desktop_automation::DesktopAutomation::Active(vec![
                            "agent-desktop-1".to_owned(),
                        ])
                    } else {
                        desktop_automation::DesktopAutomation::Inactive
                    }
                }),
            );
            Self {
                controller,
                presenter,
                pending,
                route,
                clock,
                automation,
            }
        }

        /// Show the read-back `nonce` now, and let Slint run the change
        /// handlers that showing it triggers (they re-arm at this same
        /// instant).
        fn show(&self, nonce: &str) -> mpsc::Receiver<voice_confirm::ReadBackAnswer> {
            let answers = self.pending.expect_answer(nonce);
            show_read_back(
                &self.controller.ui,
                &self.presenter.shown,
                nonce.to_owned(),
                self.route.clone(),
                "delete the staging database",
                self.clock.now(),
            );
            slint::platform::update_timers_and_animations();
            answers
        }

        /// A pointer press on "Run task" now, released `held` later.
        fn click_run(&self, held: Duration) {
            self.controller.ui.invoke_read_back_run_pressed();
            self.clock.advance(held);
            self.controller.ui.invoke_read_back_run();
        }
    }

    fn ran(answers: &mpsc::Receiver<voice_confirm::ReadBackAnswer>) -> Option<String> {
        answers.try_recv().ok().map(|answer| match answer {
            voice_confirm::ReadBackAnswer::Run(proof) => format!("run:{:?}", proof.origin()),
            voice_confirm::ReadBackAnswer::NotAttested(_) => "not-attested".to_owned(),
            other => format!("{other:?}"),
        })
    }

    /// Re-showing a hidden launcher re-arms its confirm view: a read-back
    /// that stayed pending while the launcher was hidden takes no press
    /// sooner than `READ_BACK_ARMING_DELAY` after the launcher shows again,
    /// even though the view itself last changed long before; a press after
    /// that is taken.
    /// Falsifying mutation: drop `ui.invoke_read_back_rearm()` from the
    /// `ShowWindow` arm of `apply_launcher_animation_effect` (the early
    /// press after the re-show is then taken).
    #[test]
    fn re_showing_the_launcher_re_arms_the_confirm_view() {
        let log_path = std::env::temp_dir().join(format!(
            "ah-background-confirm-view-reshow-{}.log",
            std::process::id()
        ));
        let harness = ConfirmViewHarness::new();
        let answers = harness.show("pending");
        harness.clock.advance(Duration::from_secs(2));
        harness.controller.hide().expect("hide the launcher");
        harness.controller.complete_hide_animation_for_test();
        let hidden = !harness.controller.is_visible();
        harness.clock.advance(Duration::from_secs(5));
        harness.controller.show().expect("show the launcher again");
        slint::platform::update_timers_and_animations();
        harness.clock.advance(Duration::from_millis(300));
        harness.click_run(Duration::from_millis(80));
        let early_after_reshow = ran(&answers);
        harness.clock.advance(Duration::from_millis(1_100));
        harness.click_run(Duration::from_millis(80));
        let armed_after_reshow = ran(&answers);
        std::fs::write(
            &log_path,
            format!(
                "hidden={hidden} early_after_reshow={early_after_reshow:?} \
                 armed_after_reshow={armed_after_reshow:?}\n"
            ),
        )
        .expect("write the test log");

        let log = log_path.display();
        assert!(hidden, "log={log}");
        assert_eq!(early_after_reshow, None, "log={log}");
        assert_eq!(
            armed_after_reshow.as_deref(),
            Some("run:Undetermined"),
            "log={log}"
        );
    }

    /// The press handler checks desktop automation too: an armed press that
    /// began while automation drove the desktop, released after it ended,
    /// is answered as not attested (the read-back stays pending), never as a
    /// run; a press that begins afterwards is taken.
    /// Falsifying mutations: call `run_from_view` with a fresh
    /// `route.press_started()` taken at release in `read_back_run_clicked`
    /// instead of the press's own, or ignore `press.held` in
    /// `ConfirmInputs::attest_view_click` (the first click is then a run).
    #[test]
    fn a_press_begun_under_automation_does_not_confirm_in_the_view() {
        let log_path = std::env::temp_dir().join(format!(
            "ah-background-confirm-view-press-automation-{}.log",
            std::process::id()
        ));
        let harness = ConfirmViewHarness::new();
        let answers = harness.show("pending");
        harness.clock.advance(Duration::from_secs(2));
        harness.automation.store(true, Ordering::SeqCst);
        harness.controller.ui.invoke_read_back_run_pressed();
        harness.automation.store(false, Ordering::SeqCst);
        harness.clock.advance(Duration::from_millis(80));
        harness.controller.ui.invoke_read_back_run();
        let begun_under_automation = ran(&answers);
        harness.click_run(Duration::from_millis(80));
        let after_automation = ran(&answers);
        std::fs::write(
            &log_path,
            format!(
                "begun_under_automation={begun_under_automation:?} \
                 after_automation={after_automation:?}\n"
            ),
        )
        .expect("write the test log");

        let log = log_path.display();
        assert_eq!(
            begun_under_automation.as_deref(),
            Some("not-attested"),
            "log={log}"
        );
        assert_eq!(
            after_automation.as_deref(),
            Some("run:Undetermined"),
            "log={log}"
        );
    }

    /// N2: the confirm view's "Run task" takes only a press that began
    /// after the view had shown for `READ_BACK_ARMING_DELAY`, unchanged:
    /// - a press 0.5 s after showing, released after arming: ignored;
    /// - a press after arming: taken;
    /// - a click with no press behind it (an action-only invocation): ignored;
    /// - a re-show (a new read-back) re-arms: a press 0.5 s later is ignored,
    ///   one 1.1 s later taken;
    /// - a re-arm between press and release (the `read-back-rearm` callback,
    ///   which window focus, move and resize, the button moving, and the
    ///   window showing or starting to hide call) voids the press: the press
    ///   stays recorded, but for an arming that is no longer current;
    /// - a change of what the view shows (a note) re-arms through the
    ///   view's own `changed` handler.
    ///
    /// Under the testing backend the window is no native Wayland client, so
    /// a taken click is attested `Undetermined`, honestly.
    /// Falsifying mutations: record `armed` as `true` in
    /// `read_back_run_pressed` (the early press is taken); compare the
    /// release time instead of the press time (the early press, released
    /// after arming, is taken); drop the `arming != shown.arming` check in
    /// `read_back_run_clicked` (the voided press is taken: `rearm_read_back`
    /// no longer clears the press, so the arming check is the only thing
    /// that voids it); answer in `read_back_run_clicked` without a recorded
    /// press (the press-less click is taken); or drop the `changed
    /// read-back-note` handler from launcher.slint (the press after the note
    /// is taken).
    #[test]
    fn the_confirm_views_run_task_takes_only_a_press_that_began_armed() {
        let log_path = std::env::temp_dir().join(format!(
            "ah-background-confirm-view-arming-{}.log",
            std::process::id()
        ));
        let harness = ConfirmViewHarness::new();
        let half = Duration::from_millis(500);

        let first = harness.show("first");
        harness.clock.advance(half);
        harness.click_run(Duration::from_secs(1));
        let early = ran(&first);
        harness.clock.advance(Duration::from_millis(100));
        harness.click_run(Duration::from_millis(80));
        let armed = ran(&first);
        harness.controller.ui.invoke_read_back_run();
        let without_press = ran(&first);

        let second = harness.show("second");
        harness.clock.advance(half);
        harness.click_run(Duration::from_millis(80));
        let early_after_reshow = ran(&second);
        harness.clock.advance(Duration::from_millis(1_100));
        harness.click_run(Duration::from_millis(80));
        let armed_after_reshow = ran(&second);

        harness.clock.advance(Duration::from_secs(2));
        harness.controller.ui.invoke_read_back_run_pressed();
        harness.controller.ui.invoke_read_back_rearm();
        harness.controller.ui.invoke_read_back_run();
        let voided_by_rearm = ran(&second);

        harness.clock.advance(Duration::from_secs(2));
        harness.controller.ui.set_read_back_note("That click did not count.".into());
        slint::platform::update_timers_and_animations();
        harness.clock.advance(half);
        harness.click_run(Duration::from_millis(80));
        let after_note = ran(&second);
        std::fs::write(
            &log_path,
            format!(
                "early={early:?} armed={armed:?} without_press={without_press:?} \
                 early_after_reshow={early_after_reshow:?} \
                 armed_after_reshow={armed_after_reshow:?} \
                 voided_by_rearm={voided_by_rearm:?} after_note={after_note:?}\n"
            ),
        )
        .expect("write the test log");

        let log = log_path.display();
        assert_eq!(early, None, "log={log}");
        assert_eq!(armed.as_deref(), Some("run:Undetermined"), "log={log}");
        assert_eq!(without_press, None, "log={log}");
        assert_eq!(early_after_reshow, None, "log={log}");
        assert_eq!(
            armed_after_reshow.as_deref(),
            Some("run:Undetermined"),
            "log={log}"
        );
        assert_eq!(voided_by_rearm, None, "log={log}");
        assert_eq!(after_note, None, "log={log}");
    }

    /// The launcher's confirm view shows the read-back apart from the
    /// composer: while it shows, typing and Enter neither change nor send
    /// the draft; "Cancel" answers the shown read-back once; and closing
    /// hides the view and stops its buttons answering.
    /// Falsifying mutations: drop `!root.read-back-visible` from `submit()`
    /// in launcher.slint (Enter then sends the draft) or from the prompt's
    /// `read-only` (typing then changes it); route `read-back-cancel` to
    /// `run_from_view` in `LauncherConfirmPresenter::install`; or keep the
    /// shown read-back in `read_back_cancel` (`as_ref` for `take`: the second
    /// cancel is answered too).
    #[test]
    fn the_launcher_confirm_view_leaves_the_draft_and_answers_once() {
        use slint::platform::{Key, WindowEvent};

        let log_path = std::env::temp_dir().join(format!(
            "ah-background-launcher-confirm-view-{}.log",
            std::process::id()
        ));
        let harness = ConfirmViewHarness::new();
        let controller = &harness.controller;
        controller.set_prompt_text_for_test("my draft");
        let answers = harness.show("first");
        let view_shown = controller.ui.get_read_back_visible();
        controller.ui.invoke_focus_prompt_for_test();
        for key in [SharedString::from("x"), Key::Return.into()] {
            controller.window().dispatch_event(WindowEvent::KeyPressed { text: key });
        }
        let draft = controller.prompt_text_for_test();
        let submitted = controller.submit_count_for_test();
        controller.ui.invoke_read_back_cancel();
        controller.ui.invoke_read_back_cancel();
        let cancelled = ran(&answers);
        let again = ran(&answers);
        set_read_back_view(&controller.ui, None);
        let view_hidden = !controller.ui.get_read_back_visible();
        std::fs::write(
            &log_path,
            format!(
                "view_shown={view_shown} draft={draft:?} submitted={submitted} \
                 cancelled={cancelled:?} again={again:?} view_hidden={view_hidden}\n"
            ),
        )
        .expect("write the test log");

        let log = log_path.display();
        assert!(view_shown, "log={log}");
        assert_eq!(draft, "my draft", "log={log}");
        assert_eq!(submitted, 0, "log={log}");
        assert_eq!(cancelled.as_deref(), Some("Cancel"), "log={log}");
        assert_eq!(again, None, "log={log}");
        assert!(view_hidden, "log={log}");
    }

    #[test]
    fn parses_cli_hotkey_override() {
        let config =
            Tier1Config::from_args_and_env(["ah-background", "--hotkey", "Ctrl+Shift+Space"])
                .expect("valid hotkey");

        assert_eq!(config.coding_hotkey, "Ctrl+Shift+Space");
        assert_eq!(config.chat_hotkey, default_chat_hotkey_string());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn finds_the_handler_registered_for_a_url() {
        assert!(
            app_handles_url("https://example.com/"),
            "a browser opens web links"
        );
        assert!(!app_handles_url("ah-background-no-such-scheme://x"));
    }

    #[test]
    fn remembers_the_app_location_for_later_launches() {
        let dir = tempfile::tempdir().expect("temp dir");
        let record = dir.path().join("state").join("ah-background-app-path");
        let app = dir.path().join("agent-harbor");
        std::fs::write(&app, b"").expect("fake app");

        assert_eq!(read_full_app_record(&record), None);
        write_full_app_record(&record, &app).expect("record");
        assert_eq!(read_full_app_record(&record), Some(app.clone()));

        // An uninstalled app is forgotten rather than launched.
        std::fs::remove_file(&app).expect("uninstall");
        assert_eq!(read_full_app_record(&record), None);
    }

    #[test]
    fn finds_the_app_bundle_that_ships_the_launcher() {
        let exe = std::path::Path::new(
            "/Applications/Agent Harbor.app/Contents/Library/LoginItems/\
             Agent Harbor Background Process.app/Contents/MacOS/ah-background",
        );
        assert_eq!(
            enclosing_full_app_of(exe),
            Some(PathBuf::from("/Applications/Agent Harbor.app"))
        );
        for elsewhere in [
            "/Users/me/target/debug/ah-background",
            "/Applications/Agent Harbor.app/Contents/Resources/cli/ah-background",
            "/tmp/Agent Harbor Background Process.app/Contents/MacOS/ah-background",
        ] {
            assert_eq!(
                enclosing_full_app_of(std::path::Path::new(elsewhere)),
                None,
                "{elsewhere}"
            );
        }
    }

    #[test]
    fn parses_tray_settings() {
        let config = Tier1Config::from_args_and_env([
            "ah-background",
            "--no-tray-animation",
            "--tray-target-tokens-per-sec",
            "250",
        ])
        .expect("valid tray settings");
        assert!(!config.tray.animation_enabled);
        assert_eq!(config.tray.target_tokens_per_sec, Some(250.0));

        let config = Tier1Config::from_args_and_env([
            "ah-background",
            "--tray-animation=on",
            "--tray-target-tokens-per-sec=0",
        ])
        .expect("valid tray settings");
        assert!(config.tray.animation_enabled);
        assert_eq!(config.tray.target_tokens_per_sec, Some(0.0));

        for bad in ["-1", "NaN", "inf", "fast"] {
            Tier1Config::from_args_and_env(["ah-background", "--tray-target-tokens-per-sec", bad])
                .expect_err("invalid target rate");
        }
    }

    #[test]
    fn reads_tray_settings_from_env() {
        let settings = tray_settings_from_env_values(|key| match key {
            "AH_BACKGROUND_TRAY_ANIMATION" => Some("false".to_owned()),
            "AH_BACKGROUND_TRAY_TARGET_TOKENS_PER_SEC" => Some("120.5".to_owned()),
            _ => None,
        })
        .expect("valid env");
        assert!(!settings.animation_enabled);
        assert_eq!(settings.target_tokens_per_sec, Some(120.5));

        let defaults = tray_settings_from_env_values(|_| None).expect("no env");
        assert_eq!(defaults, tray_activity::TraySettings::default());
    }

    #[test]
    fn parses_direct_entry_hotkey_overrides() {
        let config = Tier1Config::from_args_and_env([
            "ah-background",
            "--coding-hotkey",
            "Ctrl+Shift+Space",
            "--chat-hotkey=Ctrl+Alt+Shift+Space",
            "--hold-to-talk-hotkey=Ctrl+Alt+Space",
        ])
        .expect("valid direct-entry hotkeys");

        assert_eq!(config.coding_hotkey, "Ctrl+Shift+Space");
        assert_eq!(config.chat_hotkey, "Ctrl+Alt+Shift+Space");
        assert_eq!(config.voice.hold_to_talk_hotkey, "Ctrl+Alt+Space");
    }

    #[test]
    fn rejects_duplicate_direct_entry_hotkeys() {
        let err = Tier1Config::from_args_and_env([
            "ah-background",
            "--coding-hotkey",
            "Ctrl+Shift+Space",
            "--chat-hotkey",
            "Ctrl+Shift+Space",
        ])
        .expect_err("duplicate direct-entry hotkeys are invalid");

        assert!(err.to_string().contains("coding and web chat hotkeys must be different"));
    }

    #[test]
    fn rejects_duplicate_hold_to_talk_hotkey() {
        let err = Tier1Config::from_args_and_env([
            "ah-background",
            "--coding-hotkey",
            "Ctrl+Shift+Space",
            "--chat-hotkey",
            "Ctrl+Alt+Shift+Space",
            "--hold-to-talk-hotkey",
            "Ctrl+Shift+Space",
        ])
        .expect_err("duplicate hold-to-talk hotkey is invalid");

        assert!(err.to_string().contains("coding and hold-to-talk hotkeys must be different"));
    }

    #[test]
    fn parses_audio_options() {
        let config = Tier1Config::from_args_and_env([
            "ah-background",
            "--always-on-audio",
            "--voice-leader",
            "Jarvis",
            "--voice-leader-suffix=please",
            "--voice-silence-timeout-ms",
            "2500",
            "--voice-max-capture-seconds=30",
            "--voice-microphone-device=name:Desk Microphone",
            "--no-voice-save-audio",
        ])
        .expect("valid audio options");

        assert!(config.voice.always_on_enabled);
        assert_eq!(config.voice.leader_phrase(), "Jarvis, please");
        assert_eq!(config.voice.silence_timeout, Duration::from_millis(2500));
        assert_eq!(config.voice.max_capture_duration, Duration::from_secs(30));
        assert_eq!(
            config.voice.microphone_device,
            ah_voice::AudioDeviceSelection::Name("Desk Microphone".to_string())
        );
        assert!(!config.voice.save_audio);
    }

    #[test]
    fn rejects_ambiguous_voice_microphone_device() {
        let err = Tier1Config::from_args_and_env([
            "ah-background",
            "--voice-microphone-device",
            "Desk Microphone",
        ])
        .expect_err("microphone device selection requires an explicit form");

        assert!(err.to_string().contains("--voice-microphone-device"));
    }

    #[test]
    fn a_second_resident_launcher_finds_the_instance_lock_taken() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("nested").join("ah-background.lock");
        let first = acquire_tier1_instance_lock(&path).expect("lock").expect("first instance");
        assert!(acquire_tier1_instance_lock(&path).expect("lock").is_none());
        drop(first);
        assert!(acquire_tier1_instance_lock(&path).expect("lock").is_some());
    }

    #[test]
    fn resident_idle_does_not_load_asr_or_tts_models() {
        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system time after epoch")
            .as_nanos();
        let log_path = std::env::temp_dir().join(format!(
            "ah-background-resident-idle-does-not-load-asr-or-tts-models-{}-{timestamp}.log",
            std::process::id()
        ));
        std::fs::write(
            &log_path,
            "test=resident_idle_does_not_load_asr_or_tts_models\n",
        )
        .expect("write resident idle test log");

        let wav_path = PathBuf::from("/tmp/agent-harbor-idle-contract.wav");
        assert_eq!(
            audio::idle_voice_handoff_command(&wav_path),
            vec![
                OsString::from("task"),
                OsString::from("create"),
                OsString::from("--voice-prompt-file"),
                wav_path.into_os_string(),
                OsString::from("--print-voice-prompt"),
            ],
            "resident idle must only hand WAVs to the short-lived CLI transcription path, \
             which creates no task; log={}",
            log_path.display()
        );
    }

    #[test]
    fn parses_measure_ttfp_options() {
        let config = Tier1Config::from_args_and_env([
            "ah-background",
            "--measure-ttfp",
            "--measure-ttfp-cycles",
            "7",
            "--measure-ttfp-timeout-ms",
            "250",
        ])
        .expect("valid TTFP options");

        assert_eq!(
            config.mode,
            Tier1Mode::MeasureTtfp {
                cycles: 7,
                timeout: Duration::from_millis(250),
            }
        );
    }

    #[test]
    fn parses_measure_audio_footprint_options() {
        let config = Tier1Config::from_args_and_env([
            "ah-background",
            "--measure-audio-footprint-seconds",
            "3",
        ])
        .expect("valid audio footprint options");

        assert_eq!(
            config.mode,
            Tier1Mode::MeasureAudioFootprint {
                duration: Duration::from_secs(3),
            }
        );
    }

    #[test]
    fn audio_footprint_baseline_budget_matches_platforms() {
        let log_path =
            audio_footprint_test_log("audio_footprint_baseline_budget_matches_platforms");

        assert_eq!(
            AudioFootprintPlatform::Linux.baseline_rss_budget_bytes(),
            50 * MIB_BYTES,
            "Linux budget should remain sub-50 MiB; log={}",
            log_path.display()
        );
        assert_eq!(
            AudioFootprintPlatform::Macos.baseline_rss_budget_bytes(),
            50 * MIB_BYTES,
            "macOS budget should remain sub-50 MiB; log={}",
            log_path.display()
        );
        assert_eq!(
            AudioFootprintPlatform::Windows.baseline_rss_budget_bytes(),
            120 * MIB_BYTES,
            "Windows budget should remain sub-120 MiB; log={}",
            log_path.display()
        );
    }

    #[test]
    fn audio_footprint_report_passes_small_hold_to_talk_delta() {
        let log_path =
            audio_footprint_test_log("audio_footprint_report_passes_small_hold_to_talk_delta");
        let report = audio_footprint_report(
            20,
            audio_footprint_delta(2, 2, 0, 0.05),
            audio_footprint_delta(12, 6, 26, 3.0),
        );

        report.validate(AudioFootprintPlatform::Linux).unwrap_or_else(|err| {
            panic!(
                "small hold-to-talk idle footprint should pass; err={err}; log={}",
                log_path.display()
            )
        });
    }

    #[test]
    fn audio_footprint_report_rejects_baseline_rss_over_budget() {
        let log_path =
            audio_footprint_test_log("audio_footprint_report_rejects_baseline_rss_over_budget");
        let report = audio_footprint_report(
            51,
            audio_footprint_delta(0, 0, 0, 0.0),
            audio_footprint_delta(0, 0, 0, 0.0),
        );

        let err = report
            .validate(AudioFootprintPlatform::Linux)
            .expect_err("baseline above Linux budget should fail");
        let message = err.to_string();
        assert!(
            message.contains("baseline RSS") && message.contains("50.0 MiB"),
            "baseline error should name the RSS budget; err={message}; log={}",
            log_path.display()
        );
    }

    #[test]
    fn audio_footprint_report_rejects_hold_to_talk_model_sized_rss_delta() {
        let log_path = audio_footprint_test_log(
            "audio_footprint_report_rejects_hold_to_talk_model_sized_rss_delta",
        );
        let report = audio_footprint_report(
            20,
            audio_footprint_delta(96, 1, 0, 0.0),
            audio_footprint_delta(0, 0, 0, 0.0),
        );

        let err = report
            .validate(AudioFootprintPlatform::Linux)
            .expect_err("model-sized hold-to-talk RSS delta should fail");
        let message = err.to_string();
        assert!(
            message.contains("hold-to-talk idle RSS delta")
                && message.contains("model-sized resident growth"),
            "RSS delta error should explain model-sized resident growth; err={message}; log={}",
            log_path.display()
        );
    }

    #[test]
    fn audio_footprint_report_rejects_hold_to_talk_open_fds() {
        let log_path =
            audio_footprint_test_log("audio_footprint_report_rejects_hold_to_talk_open_fds");
        let report = audio_footprint_report(
            20,
            audio_footprint_delta(1, 1, 1, 0.0),
            audio_footprint_delta(0, 0, 0, 0.0),
        );

        let err = report
            .validate(AudioFootprintPlatform::Linux)
            .expect_err("hold-to-talk idle FD growth should fail");
        let message = err.to_string();
        assert!(
            message.contains("hold-to-talk idle FD delta")
                && message.contains("must not keep audio devices open"),
            "FD error should name idle open-device budget; err={message}; log={}",
            log_path.display()
        );
    }

    #[test]
    fn audio_footprint_report_rejects_hold_to_talk_excess_threads() {
        let log_path =
            audio_footprint_test_log("audio_footprint_report_rejects_hold_to_talk_excess_threads");
        let report = audio_footprint_report(
            20,
            audio_footprint_delta(1, 3, 0, 0.0),
            audio_footprint_delta(0, 0, 0, 0.0),
        );

        let err = report
            .validate(AudioFootprintPlatform::Linux)
            .expect_err("hold-to-talk idle thread growth should fail");
        let message = err.to_string();
        assert!(
            message.contains("hold-to-talk idle thread delta")
                && message.contains("lightweight control threads"),
            "thread error should name lightweight idle-thread budget; err={message}; log={}",
            log_path.display()
        );
    }

    #[test]
    fn audio_footprint_report_rejects_hold_to_talk_high_cpu() {
        let log_path =
            audio_footprint_test_log("audio_footprint_report_rejects_hold_to_talk_high_cpu");
        let report = audio_footprint_report(
            20,
            audio_footprint_delta(1, 1, 0, 2.5),
            audio_footprint_delta(0, 0, 0, 0.0),
        );

        let err = report
            .validate(AudioFootprintPlatform::Linux)
            .expect_err("hold-to-talk idle CPU above budget should fail");
        let message = err.to_string();
        assert!(
            message.contains("hold-to-talk idle CPU") && message.contains("near-zero CPU"),
            "CPU error should name near-zero idle budget; err={message}; log={}",
            log_path.display()
        );
    }

    #[test]
    fn audio_footprint_report_includes_always_on_without_gating_baseline_idle() {
        let log_path = audio_footprint_test_log(
            "audio_footprint_report_includes_always_on_without_gating_baseline_idle",
        );
        let report = audio_footprint_report(
            20,
            audio_footprint_delta(1, 1, 0, 0.05),
            audio_footprint_delta(256, 64, 32, 42.0),
        );

        report
            .validate(AudioFootprintPlatform::Linux)
            .unwrap_or_else(|err| {
                panic!(
                    "always-on diagnostic deltas should not fail baseline/hold-to-talk gate; err={err}; log={}",
                    log_path.display()
                )
            });
        let diagnostics = report.diagnostic_lines().join("\n");
        assert!(
            diagnostics.contains("always_on_enabled")
                && diagnostics.contains("reserved_bytes=")
                && diagnostics.contains("delta_fds=32")
                && diagnostics.contains("cpu_percent=42.0000"),
            "always-on deltas should remain visible in diagnostics; diagnostics={diagnostics}; log={}",
            log_path.display()
        );
    }

    #[test]
    fn parses_capture_visuals_options() {
        let config = Tier1Config::from_args_and_env([
            "ah-background",
            "--capture-visuals",
            "target/captures",
        ])
        .expect("valid capture options");

        assert_eq!(
            config.mode,
            Tier1Mode::CaptureVisuals {
                output_dir: PathBuf::from("target/captures"),
            }
        );
    }

    #[test]
    fn help_flags_select_help_mode() {
        for flag in ["--help", "-h"] {
            let config = Tier1Config::from_args_and_env(["ah-background", flag])
                .unwrap_or_else(|err| panic!("{flag} should parse: {err:#}"));

            assert_eq!(
                config,
                Tier1Config {
                    mode: Tier1Mode::Help,
                    ..Tier1Config::default()
                },
                "{flag}"
            );
        }
    }

    /// Help wins over everything else on the command line (see
    /// `Tier1Config::from_args_and_env`): invalid values, unknown or
    /// conflicting arguments and a missing option value are not reported, and
    /// a help flag after `install`/`uninstall` prints help instead of changing
    /// the login item.
    #[test]
    fn help_wins_over_other_arguments() {
        let cases: &[&[&str]] = &[
            &["--hotkey", "not-a-hotkey", "--help"],
            &["--no-such-flag", "-h"],
            &["--measure-ttfp", "--capture-visuals", "out", "--help"],
            &["-h", "--hotkey"],
            &["--chat-hotkey", "Ctrl+Shift+Space", "-h"],
            &["install", "--binary", "/opt/ah-background", "--help"],
            &["install", "-h"],
            &["uninstall", "--help"],
            &["quit", "--help"],
        ];
        for case in cases {
            let args = std::iter::once("ah-background").chain(case.iter().copied());
            let config = Tier1Config::from_args_and_env(args)
                .unwrap_or_else(|err| panic!("{case:?} should select help: {err:#}"));

            assert_eq!(config.mode, Tier1Mode::Help, "{case:?}");
        }
    }

    /// `quit` selects the quit request and takes no arguments, as
    /// `uninstall` does.
    #[test]
    fn quit_selects_the_quit_request() {
        let config =
            Tier1Config::from_args_and_env(["ah-background", "quit"]).expect("quit parses");
        assert_eq!(config.mode, Tier1Mode::Quit);

        let err = Tier1Config::from_args_and_env(["ah-background", "quit", "--now"])
            .expect_err("quit takes no arguments");
        assert_eq!(err.to_string(), "quit does not accept arguments: --now");

        let err = Tier1Config::from_args_and_env(["ah-background", "--measure-ttfp", "quit"])
            .expect_err("quit is a mode of its own");
        assert_eq!(
            err.to_string(),
            "only one Tier-1 runtime mode may be selected"
        );
    }

    #[test]
    fn unknown_arguments_still_error() {
        // Only the exact spellings `-h` and `--help` request help; near
        // misses stay unsupported arguments.
        for arg in [
            "--no-such-flag",
            "-x",
            "--helpme",
            "--help=yes",
            "help",
            "-help",
        ] {
            let err = Tier1Config::from_args_and_env(["ah-background", arg])
                .expect_err("unknown argument must be rejected");

            assert_eq!(err.to_string(), format!("unsupported argument: {arg}"));
        }
    }

    #[test]
    fn usage_lists_every_accepted_argument() {
        // Every argument `Tier1Config::from_args_and_env` and
        // `parse_install_args` accept. Adding one to the parser without
        // documenting it in `USAGE` fails here.
        let accepted = [
            "--help",
            "-h",
            "--hotkey",
            "--coding-hotkey",
            "--chat-hotkey",
            "--hold-to-talk-hotkey",
            "--always-on-audio",
            "--voice-leader",
            "--voice-leader-suffix",
            "--voice-silence-timeout-ms",
            "--voice-max-capture-seconds",
            "--voice-microphone-device",
            "--voice-save-audio",
            "--no-voice-save-audio",
            "--tray-animation",
            "--no-tray-animation",
            "--tray-target-tokens-per-sec",
            "--verify-hotkey-x11",
            "--verify-hotkey-x11-timeout-ms",
            "--measure-idle-cpu-seconds",
            "--measure-audio-footprint-seconds",
            "--measure-ttfp",
            "--measure-ttfp-cycles",
            "--measure-ttfp-timeout-ms",
            "--capture-tray-gallery",
            "--preview-notification",
            "--preview",
            "--capture-visuals",
            "install",
            "--binary",
            "--appimage",
            "--extract-base",
            "uninstall",
            "quit",
        ];
        for arg in accepted {
            assert!(USAGE.contains(arg), "USAGE does not mention {arg}");
        }
        for line in USAGE.lines() {
            assert!(line.len() <= 80, "USAGE line over 80 columns: {line:?}");
        }
    }

    fn audio_footprint_report(
        baseline_rss_mib: u64,
        hold_to_talk_idle_delta: AudioFootprintDeltaFixture,
        always_on_delta: AudioFootprintDeltaFixture,
    ) -> AudioFootprintReport {
        let baseline = AudioFootprintSample {
            rss_bytes: baseline_rss_mib * MIB_BYTES,
            threads: 10,
            fds: 4,
        };
        let hold_to_talk_idle = AudioFootprintSample {
            rss_bytes: baseline.rss_bytes + hold_to_talk_idle_delta.rss_delta_mib * MIB_BYTES,
            threads: baseline.threads + hold_to_talk_idle_delta.thread_delta,
            fds: baseline.fds + hold_to_talk_idle_delta.fd_delta,
        };
        let always_on_sample = AudioFootprintSample {
            rss_bytes: baseline.rss_bytes + always_on_delta.rss_delta_mib * MIB_BYTES,
            threads: baseline.threads + always_on_delta.thread_delta,
            fds: baseline.fds + always_on_delta.fd_delta,
        };

        AudioFootprintReport::new(
            baseline,
            hold_to_talk_idle,
            hold_to_talk_idle_delta.cpu_percent,
            always_on_sample,
            always_on_delta.cpu_percent,
            4 * MIB_BYTES,
        )
    }

    #[derive(Clone, Copy)]
    struct AudioFootprintDeltaFixture {
        rss_delta_mib: u64,
        thread_delta: u64,
        fd_delta: u64,
        cpu_percent: f64,
    }

    fn audio_footprint_delta(
        rss_delta_mib: u64,
        thread_delta: u64,
        fd_delta: u64,
        cpu_percent: f64,
    ) -> AudioFootprintDeltaFixture {
        AudioFootprintDeltaFixture {
            rss_delta_mib,
            thread_delta,
            fd_delta,
            cpu_percent,
        }
    }

    fn audio_footprint_test_log(test_name: &str) -> PathBuf {
        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system time after epoch")
            .as_nanos();
        let log_path = std::env::temp_dir().join(format!(
            "ah-background-{test_name}-{}-{timestamp}.log",
            std::process::id()
        ));
        std::fs::write(&log_path, format!("test={test_name}\n"))
            .expect("write audio footprint test log");
        log_path
    }

    #[test]
    fn computes_ttfp_stats() {
        let samples = [1, 10, 20, 30, 40, 50, 60, 70, 80, 100]
            .into_iter()
            .map(Duration::from_micros)
            .collect::<Vec<_>>();

        let stats = TtfpStats::from_samples(&samples).expect("stats");

        assert_eq!(
            stats,
            TtfpStats {
                cycles: 10,
                median_us: 45,
                p95_us: 100,
                p99_us: 100,
            }
        );
    }

    #[test]
    fn reports_compiled_platform_backends() {
        let backend = launcher_platform_backend();

        #[cfg(target_os = "macos")]
        assert_eq!(
            backend,
            LauncherPlatformBackend {
                native_window_backend: "slint-winit-appkit-nonactivating-panel",
                hotkey_backend: "global-hotkey-carbon-register-event-hotkey",
            }
        );

        #[cfg(not(target_os = "macos"))]
        assert_eq!(
            backend,
            LauncherPlatformBackend {
                native_window_backend: "slint-winit-standard-window",
                hotkey_backend: "global-hotkey",
            }
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn formats_default_hotkey_for_kwin() {
        let hotkey = "Super+Shift+Space".parse::<HotKey>().expect("hotkey");

        assert_eq!(
            kwin_key_sequence(hotkey).expect("sequence"),
            "Shift+Meta+Space"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn formats_default_hotkeys_for_xdg_global_shortcuts_portal() {
        let coding = "Super+Shift+Space".parse::<HotKey>().expect("coding hotkey");
        let hold = "Super+Alt+Space".parse::<HotKey>().expect("hold hotkey");

        assert_eq!(
            xdg_shortcut_trigger_for_hotkey(coding).expect("coding shortcut"),
            "SHIFT+LOGO+space"
        );
        assert_eq!(
            xdg_shortcut_trigger_for_hotkey(hold).expect("hold shortcut"),
            "ALT+LOGO+space"
        );
    }
}
