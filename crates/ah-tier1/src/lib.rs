// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tier-1 launcher control logic and Slint shell.
//!
//! M12 intentionally starts with the empty launcher window, hotkey plumbing,
//! dismissal behavior, and explicit measurement modes. Later M12 milestones add
//! the form, tray, and Tier-2 RPC integration.

use std::{
    cell::RefCell,
    collections::VecDeque,
    env,
    ffi::OsString,
    future::Future,
    path::PathBuf,
    pin::Pin,
    process::Command,
    rc::Rc,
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
use slint::{CloseRequestResponse, ComponentHandle, Model, ModelRc, SharedString, VecModel};

mod animation;
mod audio;
pub mod autostart;
pub mod tray;
mod view_model;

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
    parse_audio_device_selection, strip_leader_phrase, wav_data_is_effectively_empty_or_silent,
};
pub use autostart::{
    AutostartAction, AutostartPaths, AutostartPlatform, AutostartReport, AutostartSpec,
    AutostartTarget, CommandRunner, CommandSpec, SystemCommandRunner, install_for_current_platform,
    install_linux, install_macos, install_windows, render_linux_systemd_unit,
    render_macos_launchd_plist, render_windows_run_value, uninstall_for_current_platform,
    uninstall_linux, uninstall_macos, uninstall_windows, windows_install_command,
    windows_uninstall_command,
};
pub use tray::{
    RgbaColor, TRAY_ICON_SIZE, TRAY_MENU_QUIT_ID, TRAY_MENU_SHOW_ID, TrayAction, TrayAudioState,
    TrayIconImage, TrayInput, TrayMouseButton, TrayMouseButtonState, action_for_tray_input,
    render_constellation_icon, render_tray_icon,
};
pub use view_model::{
    AdvancedDelivery, AdvancedOptions, AdvancedSplitMode, AdvancedWorkspaceMode, AgentDefinition,
    AgentOptionView, AutocompleteKind, AutocompleteOptionView, AutocompleteSnapshot,
    BranchDefinition, BrowserProfileDefinition, ChatOptions, ChatResultHandling,
    ChatServiceAvailability, ChatServiceDefinition, ChatServiceOptionView, ChatServiceRunStatus,
    DesktopAudioCaptureMode, DesktopAudioCaptureState, DesktopCaptureArtifactView,
    DesktopCaptureEventView, DesktopScreenContextMode, FileAutocompleteDefinition,
    LaunchParamsValidationError, LauncherMode, LauncherViewModel, PromptEnterResult,
    RepoDefinition, SelectedAgentView, SelectorOptionView, ValidationState,
    VoiceLocalBackendAvailability, VoiceLocalBackendDefinition, VoiceLocalBackendOptionView,
    WorkflowAutocompleteDefinition,
};

slint::include_modules!();

/// Default window width required by M12a.
pub const DEFAULT_WINDOW_WIDTH: u32 = 800;

/// Default window height required by M12a.
pub const DEFAULT_WINDOW_HEIGHT: u32 = 600;

/// Visual configuration applied to the Slint launcher window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LauncherVisualConfig {
    /// Width in logical screen pixels; the backend maps this through the
    /// platform scale factor for high-DPI displays.
    pub logical_width: u32,
    /// Height in logical screen pixels; the backend maps this through the
    /// platform scale factor for high-DPI displays.
    pub logical_height: u32,
    /// Platform-native font family preferred by the launcher. Slint and the
    /// renderer retain their normal fallback chain when the family is absent.
    pub font_family: &'static str,
}

impl LauncherVisualConfig {
    /// Expected physical backing size for a scale factor. This mirrors Slint's
    /// logical-to-physical sizing contract and is kept as testable policy.
    pub fn physical_size_for_scale_factor(&self, scale_factor: f32) -> (u32, u32) {
        let scale_factor = if scale_factor.is_finite() && scale_factor > 0.0 {
            scale_factor
        } else {
            1.0
        };
        (
            (self.logical_width as f32 * scale_factor).round().max(1.0) as u32,
            (self.logical_height as f32 * scale_factor).round().max(1.0) as u32,
        )
    }
}

/// Default visual configuration for the launcher window.
pub fn launcher_visual_config() -> LauncherVisualConfig {
    LauncherVisualConfig {
        logical_width: DEFAULT_WINDOW_WIDTH,
        logical_height: DEFAULT_WINDOW_HEIGHT,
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
pub const HOTKEY_ENV_VAR: &str = "AH_TIER1_HOTKEY";
/// Environment variable used to configure the coding-task launcher hotkey.
pub const CODING_HOTKEY_ENV_VAR: &str = "AH_TIER1_CODING_HOTKEY";
/// Environment variable used to configure the web-chat launcher hotkey.
pub const CHAT_HOTKEY_ENV_VAR: &str = "AH_TIER1_CHAT_HOTKEY";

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
    /// Install per-user login autostart for this Tier-1 binary.
    Install { binary_path: Option<PathBuf> },
    /// Remove per-user login autostart for this Tier-1 binary.
    Uninstall,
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
            mode: Tier1Mode::Run,
        }
    }
}

impl Tier1Config {
    /// Build launcher configuration from command-line arguments and the
    /// `AH_TIER1_HOTKEY` environment variable.
    pub fn from_args_and_env<I, S>(args: I) -> anyhow::Result<Self>
    where
        I: IntoIterator<Item = S>,
        S: Into<OsString>,
    {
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
            mode: Tier1Mode::Run,
        };

        let mut args = args.into_iter().map(Into::into);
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
            } else if arg == "--always-on-audio" {
                config.voice.always_on_enabled = true;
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
                let binary_path = parse_install_args(&mut args)?;
                config.set_mode(Tier1Mode::Install { binary_path })?;
                return Ok(config);
            } else if arg == "uninstall" {
                ensure_no_command_args("uninstall", &mut args)?;
                config.set_mode(Tier1Mode::Uninstall)?;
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

        let weak_for_prompt = ui.as_weak();
        let view_model_for_prompt = Arc::clone(&view_model);
        ui.on_prompt_changed(move |prompt| {
            view_model_for_prompt
                .lock()
                .expect("launcher view model mutex poisoned")
                .update_prompt_autocomplete(prompt.as_str());
            if let Some(ui) = weak_for_prompt.upgrade() {
                sync_view_model_to_ui(
                    &ui,
                    &view_model_for_prompt.lock().expect("launcher view model mutex poisoned"),
                );
            }
        });

        let weak_for_autocomplete_nav = ui.as_weak();
        let view_model_for_autocomplete_nav = Arc::clone(&view_model);
        ui.on_autocomplete_navigate(move |delta| {
            view_model_for_autocomplete_nav
                .lock()
                .expect("launcher view model mutex poisoned")
                .navigate_autocomplete(delta);
            if let Some(ui) = weak_for_autocomplete_nav.upgrade() {
                sync_view_model_to_ui(
                    &ui,
                    &view_model_for_autocomplete_nav
                        .lock()
                        .expect("launcher view model mutex poisoned"),
                );
            }
        });

        let weak_for_autocomplete_accept = ui.as_weak();
        let view_model_for_autocomplete_accept = Arc::clone(&view_model);
        ui.on_autocomplete_accept(move |prompt| {
            let next_prompt = view_model_for_autocomplete_accept
                .lock()
                .expect("launcher view model mutex poisoned")
                .accept_autocomplete(prompt.as_str())
                .unwrap_or_else(|| prompt.to_string());
            if let Some(ui) = weak_for_autocomplete_accept.upgrade() {
                sync_view_model_to_ui(
                    &ui,
                    &view_model_for_autocomplete_accept
                        .lock()
                        .expect("launcher view model mutex poisoned"),
                );
            }
            shared(next_prompt)
        });

        let weak_for_autocomplete_dismiss = ui.as_weak();
        let view_model_for_autocomplete_dismiss = Arc::clone(&view_model);
        ui.on_autocomplete_dismiss(move || {
            view_model_for_autocomplete_dismiss
                .lock()
                .expect("launcher view model mutex poisoned")
                .dismiss_autocomplete();
            if let Some(ui) = weak_for_autocomplete_dismiss.upgrade() {
                sync_view_model_to_ui(
                    &ui,
                    &view_model_for_autocomplete_dismiss
                        .lock()
                        .expect("launcher view model mutex poisoned"),
                );
            }
        });

        let weak_for_filter = ui.as_weak();
        let view_model_for_filter = Arc::clone(&view_model);
        ui.on_agent_filter_changed(move |filter| {
            view_model_for_filter
                .lock()
                .expect("launcher view model mutex poisoned")
                .set_agent_filter(filter.as_str());
            if let Some(ui) = weak_for_filter.upgrade() {
                sync_view_model_to_ui(
                    &ui,
                    &view_model_for_filter.lock().expect("launcher view model mutex poisoned"),
                );
            }
        });

        let weak_for_nav = ui.as_weak();
        let view_model_for_nav = Arc::clone(&view_model);
        ui.on_agent_navigate(move |delta| {
            view_model_for_nav
                .lock()
                .expect("launcher view model mutex poisoned")
                .navigate_agent(delta);
            if let Some(ui) = weak_for_nav.upgrade() {
                sync_view_model_to_ui(
                    &ui,
                    &view_model_for_nav.lock().expect("launcher view model mutex poisoned"),
                );
            }
        });

        let weak_for_add = ui.as_weak();
        let view_model_for_add = Arc::clone(&view_model);
        ui.on_agent_add_highlighted(move || {
            view_model_for_add
                .lock()
                .expect("launcher view model mutex poisoned")
                .add_highlighted_agent();
            if let Some(ui) = weak_for_add.upgrade() {
                sync_view_model_to_ui(
                    &ui,
                    &view_model_for_add.lock().expect("launcher view model mutex poisoned"),
                );
            }
        });

        let weak_for_adjust = ui.as_weak();
        let view_model_for_adjust = Arc::clone(&view_model);
        ui.on_agent_adjust_highlighted_count(move |delta| {
            view_model_for_adjust
                .lock()
                .expect("launcher view model mutex poisoned")
                .adjust_highlighted_agent_count(delta);
            if let Some(ui) = weak_for_adjust.upgrade() {
                sync_view_model_to_ui(
                    &ui,
                    &view_model_for_adjust.lock().expect("launcher view model mutex poisoned"),
                );
            }
        });

        let weak_for_repo = ui.as_weak();
        let view_model_for_repo = Arc::clone(&view_model);
        ui.on_repo_selected(move |repo_id| {
            view_model_for_repo
                .lock()
                .expect("launcher view model mutex poisoned")
                .select_repo(repo_id.as_str());
            if let Some(ui) = weak_for_repo.upgrade() {
                sync_view_model_to_ui(
                    &ui,
                    &view_model_for_repo.lock().expect("launcher view model mutex poisoned"),
                );
            }
        });

        let weak_for_repo_nav = ui.as_weak();
        let view_model_for_repo_nav = Arc::clone(&view_model);
        ui.on_repo_navigate(move |delta| {
            lock_view_model(&view_model_for_repo_nav).navigate_repo(delta);
            if let Some(ui) = weak_for_repo_nav.upgrade() {
                sync_view_model_to_ui(&ui, &lock_view_model(&view_model_for_repo_nav));
            }
        });

        let weak_for_branch = ui.as_weak();
        let view_model_for_branch = Arc::clone(&view_model);
        ui.on_branch_selected(move |branch_id| {
            view_model_for_branch
                .lock()
                .expect("launcher view model mutex poisoned")
                .select_branch(branch_id.as_str());
            if let Some(ui) = weak_for_branch.upgrade() {
                sync_view_model_to_ui(
                    &ui,
                    &view_model_for_branch.lock().expect("launcher view model mutex poisoned"),
                );
            }
        });

        let weak_for_branch_nav = ui.as_weak();
        let view_model_for_branch_nav = Arc::clone(&view_model);
        ui.on_branch_navigate(move |delta| {
            lock_view_model(&view_model_for_branch_nav).navigate_branch(delta);
            if let Some(ui) = weak_for_branch_nav.upgrade() {
                sync_view_model_to_ui(&ui, &lock_view_model(&view_model_for_branch_nav));
            }
        });

        let weak_for_advanced_open = ui.as_weak();
        let view_model_for_advanced_open = Arc::clone(&view_model);
        ui.on_advanced_open(move || {
            lock_view_model(&view_model_for_advanced_open).show_advanced_options();
            if let Some(ui) = weak_for_advanced_open.upgrade() {
                sync_view_model_to_ui(&ui, &lock_view_model(&view_model_for_advanced_open));
                ui.invoke_focus_advanced_context_for_test();
            }
        });

        let weak_for_advanced_close = ui.as_weak();
        let view_model_for_advanced_close = Arc::clone(&view_model);
        ui.on_advanced_close(move || {
            lock_view_model(&view_model_for_advanced_close).hide_advanced_options();
            if let Some(ui) = weak_for_advanced_close.upgrade() {
                sync_view_model_to_ui(&ui, &lock_view_model(&view_model_for_advanced_close));
            }
        });

        let weak_for_split = ui.as_weak();
        let view_model_for_split = Arc::clone(&view_model);
        ui.on_advanced_cycle_split(move || {
            lock_view_model(&view_model_for_split).cycle_split_mode();
            if let Some(ui) = weak_for_split.upgrade() {
                sync_view_model_to_ui(&ui, &lock_view_model(&view_model_for_split));
            }
        });

        let weak_for_workspace = ui.as_weak();
        let view_model_for_workspace = Arc::clone(&view_model);
        ui.on_advanced_cycle_workspace(move || {
            lock_view_model(&view_model_for_workspace).cycle_workspace_mode();
            if let Some(ui) = weak_for_workspace.upgrade() {
                sync_view_model_to_ui(&ui, &lock_view_model(&view_model_for_workspace));
            }
        });

        let weak_for_timeout = ui.as_weak();
        let view_model_for_timeout = Arc::clone(&view_model);
        ui.on_advanced_timeout_adjust(move |delta| {
            lock_view_model(&view_model_for_timeout).adjust_timeout_minutes(delta);
            if let Some(ui) = weak_for_timeout.upgrade() {
                sync_view_model_to_ui(&ui, &lock_view_model(&view_model_for_timeout));
            }
        });

        let weak_for_record = ui.as_weak();
        let view_model_for_record = Arc::clone(&view_model);
        ui.on_advanced_record_mode_changed(move |enabled| {
            lock_view_model(&view_model_for_record).set_record_mode(enabled);
            if let Some(ui) = weak_for_record.upgrade() {
                sync_view_model_to_ui(&ui, &lock_view_model(&view_model_for_record));
            }
        });

        let weak_for_delivery = ui.as_weak();
        let view_model_for_delivery = Arc::clone(&view_model);
        ui.on_advanced_cycle_delivery(move || {
            lock_view_model(&view_model_for_delivery).cycle_delivery();
            if let Some(ui) = weak_for_delivery.upgrade() {
                sync_view_model_to_ui(&ui, &lock_view_model(&view_model_for_delivery));
            }
        });

        let weak_for_web_search = ui.as_weak();
        let view_model_for_web_search = Arc::clone(&view_model);
        ui.on_advanced_web_search_changed(move |enabled| {
            lock_view_model(&view_model_for_web_search).set_allow_web_search(enabled);
            if let Some(ui) = weak_for_web_search.upgrade() {
                sync_view_model_to_ui(&ui, &lock_view_model(&view_model_for_web_search));
            }
        });

        let weak_for_network = ui.as_weak();
        let view_model_for_network = Arc::clone(&view_model);
        ui.on_advanced_network_changed(move |enabled| {
            lock_view_model(&view_model_for_network).set_allow_network(enabled);
            if let Some(ui) = weak_for_network.upgrade() {
                sync_view_model_to_ui(&ui, &lock_view_model(&view_model_for_network));
            }
        });

        let weak_for_containers = ui.as_weak();
        let view_model_for_containers = Arc::clone(&view_model);
        ui.on_advanced_containers_changed(move |enabled| {
            lock_view_model(&view_model_for_containers).set_allow_containers(enabled);
            if let Some(ui) = weak_for_containers.upgrade() {
                sync_view_model_to_ui(&ui, &lock_view_model(&view_model_for_containers));
            }
        });

        let weak_for_context = ui.as_weak();
        let view_model_for_context = Arc::clone(&view_model);
        ui.on_advanced_context_summary_changed(move |value| {
            lock_view_model(&view_model_for_context).set_context_summary(value.as_str());
            if let Some(ui) = weak_for_context.upgrade() {
                sync_view_model_to_ui(&ui, &lock_view_model(&view_model_for_context));
            }
        });

        let weak_for_attachments = ui.as_weak();
        let view_model_for_attachments = Arc::clone(&view_model);
        ui.on_advanced_attachments_changed(move |value| {
            lock_view_model(&view_model_for_attachments).set_attachments(value.as_str());
            if let Some(ui) = weak_for_attachments.upgrade() {
                sync_view_model_to_ui(&ui, &lock_view_model(&view_model_for_attachments));
            }
        });

        let weak_for_chat_service = ui.as_weak();
        let view_model_for_chat_service = Arc::clone(&view_model);
        ui.on_chat_service_selected(move |service_id| {
            lock_view_model(&view_model_for_chat_service).toggle_chat_service(service_id.as_str());
            if let Some(ui) = weak_for_chat_service.upgrade() {
                sync_view_model_to_ui(&ui, &lock_view_model(&view_model_for_chat_service));
            }
        });

        let weak_for_chat_service_nav = ui.as_weak();
        let view_model_for_chat_service_nav = Arc::clone(&view_model);
        ui.on_chat_service_navigate(move |delta| {
            lock_view_model(&view_model_for_chat_service_nav).navigate_chat_service(delta);
            if let Some(ui) = weak_for_chat_service_nav.upgrade() {
                sync_view_model_to_ui(&ui, &lock_view_model(&view_model_for_chat_service_nav));
                ui.set_chat_service_focus_visible(true);
            }
        });

        let weak_for_chat_service_toggle = ui.as_weak();
        let view_model_for_chat_service_toggle = Arc::clone(&view_model);
        ui.on_chat_service_toggle_highlighted(move || {
            lock_view_model(&view_model_for_chat_service_toggle).toggle_highlighted_chat_service();
            if let Some(ui) = weak_for_chat_service_toggle.upgrade() {
                sync_view_model_to_ui(&ui, &lock_view_model(&view_model_for_chat_service_toggle));
                ui.set_chat_service_focus_visible(true);
            }
        });

        let weak_for_chat_profile = ui.as_weak();
        let view_model_for_chat_profile = Arc::clone(&view_model);
        ui.on_chat_profile_selected(move |profile_id| {
            lock_view_model(&view_model_for_chat_profile)
                .select_browser_profile(profile_id.as_str());
            if let Some(ui) = weak_for_chat_profile.upgrade() {
                sync_view_model_to_ui(&ui, &lock_view_model(&view_model_for_chat_profile));
            }
        });

        let weak_for_chat_profile_nav = ui.as_weak();
        let view_model_for_chat_profile_nav = Arc::clone(&view_model);
        ui.on_chat_profile_navigate(move |delta| {
            lock_view_model(&view_model_for_chat_profile_nav).navigate_browser_profile(delta);
            if let Some(ui) = weak_for_chat_profile_nav.upgrade() {
                sync_view_model_to_ui(&ui, &lock_view_model(&view_model_for_chat_profile_nav));
            }
        });

        let weak_for_chat_research = ui.as_weak();
        let view_model_for_chat_research = Arc::clone(&view_model);
        ui.on_chat_deep_research_changed(move |enabled| {
            lock_view_model(&view_model_for_chat_research).set_chat_deep_research(enabled);
            if let Some(ui) = weak_for_chat_research.upgrade() {
                sync_view_model_to_ui(&ui, &lock_view_model(&view_model_for_chat_research));
            }
        });

        let weak_for_chat_think = ui.as_weak();
        let view_model_for_chat_think = Arc::clone(&view_model);
        ui.on_chat_deep_think_changed(move |enabled| {
            lock_view_model(&view_model_for_chat_think).set_chat_deep_think(enabled);
            if let Some(ui) = weak_for_chat_think.upgrade() {
                sync_view_model_to_ui(&ui, &lock_view_model(&view_model_for_chat_think));
            }
        });

        let weak_for_chat_streaming = ui.as_weak();
        let view_model_for_chat_streaming = Arc::clone(&view_model);
        ui.on_chat_streaming_changed(move |enabled| {
            lock_view_model(&view_model_for_chat_streaming).set_chat_streaming(enabled);
            if let Some(ui) = weak_for_chat_streaming.upgrade() {
                sync_view_model_to_ui(&ui, &lock_view_model(&view_model_for_chat_streaming));
            }
        });

        let weak_for_chat_timeout = ui.as_weak();
        let view_model_for_chat_timeout = Arc::clone(&view_model);
        ui.on_chat_timeout_adjust(move |delta| {
            lock_view_model(&view_model_for_chat_timeout).adjust_chat_timeout_minutes(delta);
            if let Some(ui) = weak_for_chat_timeout.upgrade() {
                sync_view_model_to_ui(&ui, &lock_view_model(&view_model_for_chat_timeout));
            }
        });

        let weak_for_chat_results = ui.as_weak();
        let view_model_for_chat_results = Arc::clone(&view_model);
        ui.on_chat_cycle_result_handling(move || {
            lock_view_model(&view_model_for_chat_results).cycle_chat_result_handling();
            if let Some(ui) = weak_for_chat_results.upgrade() {
                sync_view_model_to_ui(&ui, &lock_view_model(&view_model_for_chat_results));
            }
        });

        let weak_for_stop_audio = ui.as_weak();
        let view_model_for_stop_audio = Arc::clone(&view_model);
        let audio_controller_for_stop = Arc::clone(&audio_controller);
        ui.on_desktop_stop_audio(move || {
            if let Some(controller) = audio_controller_for_stop
                .lock()
                .expect("audio controller mutex poisoned")
                .clone()
            {
                controller.send(AudioEntryCommand::StopAudioCapture);
            }
            lock_view_model(&view_model_for_stop_audio).stop_desktop_audio_capture();
            if let Some(ui) = weak_for_stop_audio.upgrade() {
                sync_view_model_to_ui(&ui, &lock_view_model(&view_model_for_stop_audio));
            }
        });

        let weak_for_stop_screen = ui.as_weak();
        let view_model_for_stop_screen = Arc::clone(&view_model);
        ui.on_desktop_stop_screen_context(move || {
            lock_view_model(&view_model_for_stop_screen).stop_desktop_screen_context();
            if let Some(ui) = weak_for_stop_screen.upgrade() {
                sync_view_model_to_ui(&ui, &lock_view_model(&view_model_for_stop_screen));
            }
        });

        let weak_for_delete_artifact = ui.as_weak();
        let view_model_for_delete_artifact = Arc::clone(&view_model);
        ui.on_desktop_delete_artifact(move |artifact_id| {
            lock_view_model(&view_model_for_delete_artifact)
                .delete_desktop_capture_artifact(artifact_id.as_str());
            if let Some(ui) = weak_for_delete_artifact.upgrade() {
                sync_view_model_to_ui(&ui, &lock_view_model(&view_model_for_delete_artifact));
            }
        });

        Ok(Self {
            ui,
            view_model,
            animation,
            visible,
            audio_controller,
            configure_native_window,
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
    pub fn autocomplete_visible_for_test(&self) -> bool {
        self.ui.get_autocomplete_visible()
    }

    #[doc(hidden)]
    pub fn autocomplete_ghost_text_for_test(&self) -> String {
        self.ui.get_autocomplete_ghost_text().to_string()
    }

    #[doc(hidden)]
    pub fn invoke_agent_filter_changed_for_test(&self, filter: &str) {
        self.ui.invoke_agent_filter_changed(filter.into());
    }

    #[doc(hidden)]
    pub fn invoke_agent_navigate_for_test(&self, delta: i32) {
        self.ui.invoke_agent_navigate(delta);
    }

    #[doc(hidden)]
    pub fn invoke_agent_add_highlighted_for_test(&self) {
        self.ui.invoke_agent_add_highlighted();
    }

    #[doc(hidden)]
    pub fn invoke_agent_adjust_highlighted_count_for_test(&self, delta: i32) {
        self.ui.invoke_agent_adjust_highlighted_count(delta);
    }

    #[doc(hidden)]
    pub fn agent_row_ids_for_test(&self) -> Vec<String> {
        collect_model(self.ui.get_agent_rows())
            .into_iter()
            .map(|agent| agent.id.to_string())
            .collect()
    }

    #[doc(hidden)]
    pub fn selected_agent_badges_for_test(&self) -> Vec<(String, i32)> {
        collect_model(self.ui.get_selected_agent_badges())
            .into_iter()
            .map(|agent| (agent.id.to_string(), agent.count))
            .collect()
    }

    #[doc(hidden)]
    pub fn invoke_repo_selected_for_test(&self, repo_id: &str) {
        self.ui.invoke_repo_selected(repo_id.into());
    }

    #[doc(hidden)]
    pub fn invoke_repo_navigate_for_test(&self, delta: i32) {
        self.ui.invoke_repo_navigate(delta);
    }

    #[doc(hidden)]
    pub fn invoke_branch_selected_for_test(&self, branch_id: &str) {
        self.ui.invoke_branch_selected(branch_id.into());
    }

    #[doc(hidden)]
    pub fn invoke_branch_navigate_for_test(&self, delta: i32) {
        self.ui.invoke_branch_navigate(delta);
    }

    #[doc(hidden)]
    pub fn selected_repo_for_test(&self) -> Option<String> {
        collect_model(self.ui.get_repo_options())
            .into_iter()
            .find(|repo| repo.selected)
            .map(|repo| repo.id.to_string())
    }

    #[doc(hidden)]
    pub fn selected_branch_for_test(&self) -> Option<String> {
        collect_model(self.ui.get_branch_options())
            .into_iter()
            .find(|branch| branch.selected)
            .map(|branch| branch.id.to_string())
    }

    #[doc(hidden)]
    pub fn selected_repo_validation_for_test(&self) -> Option<String> {
        collect_model(self.ui.get_repo_options())
            .into_iter()
            .find(|repo| repo.selected)
            .map(|repo| repo.validation_state.to_string())
    }

    #[doc(hidden)]
    pub fn selected_branch_validation_for_test(&self) -> Option<String> {
        collect_model(self.ui.get_branch_options())
            .into_iter()
            .find(|branch| branch.selected)
            .map(|branch| branch.validation_state.to_string())
    }

    #[doc(hidden)]
    pub fn invoke_request_submit_for_test(&self, prompt: &str) {
        self.ui.invoke_request_submit(prompt.into());
    }

    #[doc(hidden)]
    pub fn invoke_advanced_open_for_test(&self) {
        self.ui.invoke_advanced_open();
    }

    #[doc(hidden)]
    pub fn invoke_advanced_cycle_split_for_test(&self) {
        self.ui.invoke_advanced_cycle_split();
    }

    #[doc(hidden)]
    pub fn invoke_advanced_cycle_workspace_for_test(&self) {
        self.ui.invoke_advanced_cycle_workspace();
    }

    #[doc(hidden)]
    pub fn invoke_advanced_timeout_adjust_for_test(&self, delta: i32) {
        self.ui.invoke_advanced_timeout_adjust(delta);
    }

    #[doc(hidden)]
    pub fn invoke_advanced_record_mode_changed_for_test(&self, enabled: bool) {
        self.ui.invoke_advanced_record_mode_changed(enabled);
    }

    #[doc(hidden)]
    pub fn invoke_advanced_cycle_delivery_for_test(&self) {
        self.ui.invoke_advanced_cycle_delivery();
    }

    #[doc(hidden)]
    pub fn invoke_advanced_web_search_changed_for_test(&self, enabled: bool) {
        self.ui.invoke_advanced_web_search_changed(enabled);
    }

    #[doc(hidden)]
    pub fn invoke_advanced_network_changed_for_test(&self, enabled: bool) {
        self.ui.invoke_advanced_network_changed(enabled);
    }

    #[doc(hidden)]
    pub fn invoke_advanced_containers_changed_for_test(&self, enabled: bool) {
        self.ui.invoke_advanced_containers_changed(enabled);
    }

    #[doc(hidden)]
    pub fn set_advanced_context_summary_for_test(&self, value: &str) {
        self.ui.set_advanced_context_summary(value.into());
        self.ui.invoke_advanced_context_summary_changed(value.into());
    }

    #[doc(hidden)]
    pub fn set_advanced_attachments_for_test(&self, value: &str) {
        self.ui.set_advanced_attachments(value.into());
        self.ui.invoke_advanced_attachments_changed(value.into());
    }

    #[doc(hidden)]
    pub fn advanced_summary_for_test(
        &self,
    ) -> (bool, String, String, i32, bool, String, bool, bool, bool) {
        (
            self.ui.get_advanced_visible(),
            self.ui.get_advanced_split_label().to_string(),
            self.ui.get_advanced_workspace_label().to_string(),
            self.ui.get_advanced_timeout_minutes(),
            self.ui.get_advanced_record_mode(),
            self.ui.get_advanced_delivery_label().to_string(),
            self.ui.get_advanced_allow_web_search(),
            self.ui.get_advanced_allow_network(),
            self.ui.get_advanced_allow_containers(),
        )
    }

    #[doc(hidden)]
    pub fn invoke_chat_service_navigate_for_test(&self, delta: i32) {
        self.ui.invoke_chat_service_navigate(delta);
    }

    #[doc(hidden)]
    pub fn focus_chat_service_selector_for_test(&self) {
        self.ui.invoke_focus_chat_service_selector_for_test();
    }

    #[doc(hidden)]
    pub fn invoke_chat_service_toggle_highlighted_for_test(&self) {
        self.ui.invoke_chat_service_toggle_highlighted();
    }

    #[doc(hidden)]
    pub fn invoke_chat_profile_navigate_for_test(&self, delta: i32) {
        self.ui.invoke_chat_profile_navigate(delta);
    }

    #[doc(hidden)]
    pub fn selected_chat_services_for_test(&self) -> Vec<String> {
        collect_model(self.ui.get_chat_service_rows())
            .into_iter()
            .filter(|service| service.selected)
            .map(|service| service.id.to_string())
            .collect()
    }

    #[doc(hidden)]
    pub fn highlighted_chat_service_for_test(&self) -> Option<String> {
        collect_model(self.ui.get_chat_service_rows())
            .into_iter()
            .find(|service| service.highlighted)
            .map(|service| service.id.to_string())
    }

    #[doc(hidden)]
    pub fn selected_chat_profile_for_test(&self) -> Option<String> {
        collect_model(self.ui.get_chat_profile_options())
            .into_iter()
            .find(|profile| profile.selected)
            .map(|profile| profile.id.to_string())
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
        {
            let mut view_model = lock_view_model(&self.view_model);
            view_model.apply_audio_entry_event(&event);
            sync_view_model_to_ui(&self.ui, &view_model);
        }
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

fn configure_launcher_visuals(ui: &LauncherWindow) {
    let visual_config = launcher_visual_config();
    ui.set_launcher_font_family(visual_config.font_family.into());
    ui.window().set_size(slint::LogicalSize::new(
        visual_config.logical_width as f32,
        visual_config.logical_height as f32,
    ));
}

fn sync_view_model_to_ui(ui: &LauncherWindow, view_model: &LauncherViewModel) {
    ui.set_launcher_mode(view_model.launcher_mode().as_str().into());
    ui.set_agent_filter(view_model.agent_filter().into());
    ui.set_agent_rows(to_model(
        view_model.agent_options().into_iter().map(to_agent_row).collect(),
    ));
    ui.set_selected_agent_badges(to_model(
        view_model
            .selected_agent_badges()
            .into_iter()
            .map(to_selected_agent_badge)
            .collect(),
    ));
    ui.set_selected_agent_summary(view_model.selected_agent_summary().into());
    ui.set_repo_options(to_model(
        view_model.repo_options().into_iter().map(to_selector_option).collect(),
    ));
    ui.set_branch_options(to_model(
        view_model.branch_options().into_iter().map(to_selector_option).collect(),
    ));
    ui.set_autocomplete_visible(view_model.autocomplete_visible());
    ui.set_autocomplete_rows(to_model(
        view_model.autocomplete_options().into_iter().map(to_autocomplete_row).collect(),
    ));
    ui.set_autocomplete_ghost_text(
        view_model.autocomplete_ghost_text(ui.get_prompt_text().as_str()).into(),
    );
    let advanced = view_model.advanced_options();
    ui.set_advanced_visible(view_model.advanced_options_visible());
    ui.set_advanced_split_label(advanced.split_mode.label().into());
    ui.set_advanced_workspace_label(advanced.workspace_mode.label().into());
    ui.set_advanced_timeout_minutes(advanced.timeout_minutes);
    ui.set_advanced_record_mode(advanced.record_mode);
    ui.set_advanced_delivery_label(advanced.delivery.label().into());
    ui.set_advanced_allow_web_search(advanced.allow_web_search);
    ui.set_advanced_allow_network(advanced.allow_network);
    ui.set_advanced_allow_containers(advanced.allow_containers);
    ui.set_advanced_context_summary(advanced.context_summary.clone().into());
    ui.set_advanced_attachments(advanced.attachments.clone().into());
    ui.set_chat_service_rows(to_model(
        view_model.chat_service_options().into_iter().map(to_chat_service_row).collect(),
    ));
    ui.set_chat_profile_options(to_model(
        view_model
            .browser_profile_options()
            .into_iter()
            .map(to_selector_option)
            .collect(),
    ));
    let chat = view_model.chat_options();
    let research_supported = view_model.chat_deep_research_supported();
    let think_supported = view_model.chat_deep_think_supported();
    let streaming_supported = view_model.chat_streaming_supported();
    ui.set_chat_deep_research(chat.deep_research && research_supported);
    ui.set_chat_deep_research_supported(research_supported);
    ui.set_chat_deep_think(chat.deep_think && think_supported);
    ui.set_chat_deep_think_supported(think_supported);
    ui.set_chat_streaming(chat.streaming && streaming_supported);
    ui.set_chat_streaming_supported(streaming_supported);
    ui.set_chat_launch_wired(view_model.chat_launch_wired());
    ui.set_chat_service_focus_visible(false);
    ui.set_chat_timeout_minutes(chat.timeout_minutes);
    ui.set_chat_result_handling_label(chat.result_handling.label().into());
    ui.set_chat_capability_summary(view_model.chat_capability_summary().into());
    ui.set_chat_fanout_summary(view_model.chat_fanout_summary().into());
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
    ui.set_submission_notice(view_model.launch_notice().unwrap_or_default().into());
    ui.set_submission_notice_tone(view_model.launch_notice_tone().into());
    ui.set_submitting(view_model.submitting());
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
                Ok(()) => view_model.mark_submission_succeeded(),
                Err(err) => view_model.mark_submission_failed(err.clone()),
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
    let pid_file_path = tier1_daemon_pid_file_path();
    let control_sock_path = tier1_daemon_control_socket_path();
    let ah_bin = env::var_os("AH_TIER1_AH_BIN").unwrap_or_else(|| OsString::from("ah"));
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

    let opts = ah_daemon::EnsureDaemonOptions {
        pid_file_path,
        control_sock_path,
        spawn_args: vec![
            ah_bin,
            OsString::from("--log-file"),
            log_file.into_os_string(),
            OsString::from("daemon"),
            OsString::from("serve"),
            OsString::from("--daemon-child"),
        ],
        spawn_env,
        overall_timeout: Duration::from_secs(10),
    };

    let stream = ah_daemon::ensure_daemon_running(opts)
        .await
        .map_err(|err| format!("ensuring unified daemon is running: {err}"))?;
    let task_manager = ah_daemon::rpc::client::RpcTaskManager::connect(stream)
        .await
        .map_err(|err| format!("connecting RpcTaskManager to daemon control socket: {err}"))?;
    let session_launcher = build_tier1_session_launcher()?;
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

#[cfg(unix)]
fn tier1_daemon_pid_file_path() -> PathBuf {
    env::var_os("AH_DAEMON_PID_FILE")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(ah_daemon::paths::default_pid_file_path)
}

#[cfg(unix)]
fn tier1_daemon_control_socket_path() -> PathBuf {
    env::var_os("AH_DAEMON_CONTROL_SOCK")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(ah_daemon::paths::default_control_socket_path)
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

fn to_agent_row(agent: AgentOptionView) -> AgentRow {
    AgentRow {
        id: shared(agent.id),
        name: shared(agent.name),
        detail: shared(agent.detail),
        selected_count: agent.selected_count,
        highlighted: agent.highlighted,
    }
}

fn to_selected_agent_badge(agent: SelectedAgentView) -> SelectedAgentBadge {
    SelectedAgentBadge {
        id: shared(agent.id),
        label: shared(agent.label),
        count: agent.count,
    }
}

fn to_selector_option(option: SelectorOptionView) -> SelectorOption {
    SelectorOption {
        id: shared(option.id),
        label: shared(option.label),
        detail: shared(option.detail),
        selected: option.selected,
        validation_state: shared(option.validation_state.as_str().to_owned()),
    }
}

fn to_autocomplete_row(option: AutocompleteOptionView) -> AutocompleteRow {
    AutocompleteRow {
        label: shared(option.label),
        detail: shared(option.detail),
        replacement: shared(option.replacement),
        kind: shared(option.kind.as_str().to_owned()),
        highlighted: option.highlighted,
    }
}

fn to_chat_service_row(option: ChatServiceOptionView) -> ChatServiceRow {
    ChatServiceRow {
        id: shared(option.id),
        name: shared(option.name),
        detail: shared(option.detail),
        selected: option.selected,
        availability_state: shared(option.availability.as_str().to_owned()),
        capability_detail: shared(option.capability_detail),
        supports_research: option.supports_deep_research,
        supports_think: option.supports_deep_think,
        supports_streaming: option.supports_streaming,
        launch_wired: option.launch_wired,
        status_label: shared(option.status_label),
        status_tone: shared(option.status_tone),
        highlighted: option.highlighted,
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
            "ah-tier1 failed to hide launcher window: {err:#}"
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
            "ah-tier1 failed to hide launcher window: {err:#}"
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
            configure_launcher_visuals(ui);
            if configure_native_window {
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
            "ah-tier1 failed to recover hidden launcher state: {err:#}"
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
pub fn run(config: Tier1Config) -> anyhow::Result<()> {
    match config.mode.clone() {
        Tier1Mode::Run => run_until_quit(config),
        Tier1Mode::VerifyHotkeyX11 { timeout } => verify_hotkey_x11(config, timeout),
        Tier1Mode::MeasureIdleCpu { duration } => measure_idle_cpu(config, duration),
        Tier1Mode::MeasureAudioFootprint { duration } => measure_audio_footprint(config, duration),
        Tier1Mode::MeasureTtfp { cycles, timeout } => measure_ttfp(config, cycles, timeout),
        Tier1Mode::CaptureVisuals { output_dir } => capture_visuals(output_dir),
        Tier1Mode::Install { binary_path } => install_autostart(binary_path),
        Tier1Mode::Uninstall => uninstall_autostart(),
    }
}

fn run_until_quit(config: Tier1Config) -> anyhow::Result<()> {
    let controller = LauncherController::new()?;
    let (audio_event_tx, audio_event_rx) = mpsc::channel();
    let (audio_state_tx, audio_state_rx) = mpsc::channel();
    let audio_controller = AudioEntryController::spawn(
        config.voice.clone(),
        audio_event_tx,
        Arc::new(AhCliAudioCommandRunner::from_env()),
    );
    controller.set_audio_controller(audio_controller.clone());
    let _audio_event_thread = spawn_audio_event_dispatcher(
        audio_event_rx,
        audio_state_tx.clone(),
        controller.weak(),
        controller.view_model_state(),
    );

    let _hotkeys = RegisteredLauncherShortcuts::new(
        config.coding_hotkey()?,
        config.chat_hotkey()?,
        config.hold_to_talk_hotkey()?,
        LauncherShortcutContext {
            launcher: controller.weak(),
            view_model: controller.view_model_state(),
            visible: controller.visible_state(),
            animation: controller.animation_state(),
            audio_controller,
        },
    )?;

    let (tray_action_tx, tray_action_rx) = mpsc::channel();
    let _tray_action_thread = spawn_tray_action_dispatcher(
        tray_action_rx,
        controller.weak(),
        controller.visible_state(),
        controller.animation_state(),
    );

    #[cfg(feature = "tray")]
    let _system_tray =
        tray::SystemTray::install_with_audio_state(tray_action_tx, Some(audio_state_rx))?;

    #[cfg(not(feature = "tray"))]
    let _system_tray = {
        let _ = tray_action_tx;
        let _ = audio_state_rx;
        None::<()>
    };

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
    CodingError,
    CodingLoading,
    CodingSuccess,
    CodingDaemonFailure,
    CodingLongPrompt,
    CodingAgentFocus,
    CodingAdvanced,
    ChatEmpty,
    ChatFilled,
    ChatLaunchReady,
    ChatValidation,
    ChatLoading,
    ChatDraftReady,
    ChatPartialFanout,
    ChatServiceFocus,
    ChatModeSwitchDraft,
    ChatUnsupportedCapability,
    ChatUnavailable,
}

fn capture_visuals(output_dir: PathBuf) -> anyhow::Result<()> {
    std::fs::create_dir_all(&output_dir)
        .with_context(|| format!("creating visual capture directory {}", output_dir.display()))?;

    let scenarios = visual_capture_scenarios();

    let controller = Rc::new(LauncherController::new_for_test()?);
    controller.show()?;
    controller.ui.set_animation_duration(0);
    controller.ui.set_animation_opacity(1.0);
    controller.ui.set_animation_scale(1.0);
    controller.ui.window().request_redraw();

    let backend = visual_capture_backend_label();
    let scenarios = Rc::new(RefCell::new(scenarios));
    let captured_paths = Rc::new(RefCell::new(Vec::<PathBuf>::new()));
    let result = Rc::new(RefCell::new(None::<Result<Vec<PathBuf>, String>>));

    schedule_visual_capture(
        Rc::clone(&controller),
        output_dir,
        backend,
        Rc::clone(&scenarios),
        Rc::clone(&captured_paths),
        Rc::clone(&result),
    );

    slint::run_event_loop_until_quit().context("Slint event loop failed during visual capture")?;

    let capture_result = result.borrow_mut().take();
    match capture_result {
        Some(Ok(paths)) => {
            write_diagnostic(format_args!(
                "ah-tier1 capture-visuals: wrote {} screenshots",
                paths.len()
            ));
            for path in paths {
                write_diagnostic(format_args!("ah-tier1 capture-visuals: {}", path.display()));
            }
            Ok(())
        }
        Some(Err(err)) => Err(anyhow!(err)),
        None => Err(anyhow!("visual capture event loop exited without a result")),
    }
}

fn visual_capture_scenarios() -> VecDeque<VisualCaptureScenario> {
    VecDeque::from([
        VisualCaptureScenario {
            slug: "coding-empty",
            kind: VisualCaptureScenarioKind::CodingEmpty,
        },
        VisualCaptureScenario {
            slug: "coding-filled",
            kind: VisualCaptureScenarioKind::CodingFilled,
        },
        VisualCaptureScenario {
            slug: "coding-error",
            kind: VisualCaptureScenarioKind::CodingError,
        },
        VisualCaptureScenario {
            slug: "coding-loading",
            kind: VisualCaptureScenarioKind::CodingLoading,
        },
        VisualCaptureScenario {
            slug: "coding-success",
            kind: VisualCaptureScenarioKind::CodingSuccess,
        },
        VisualCaptureScenario {
            slug: "coding-daemon-failure",
            kind: VisualCaptureScenarioKind::CodingDaemonFailure,
        },
        VisualCaptureScenario {
            slug: "coding-long-prompt",
            kind: VisualCaptureScenarioKind::CodingLongPrompt,
        },
        VisualCaptureScenario {
            slug: "coding-agent-focus",
            kind: VisualCaptureScenarioKind::CodingAgentFocus,
        },
        VisualCaptureScenario {
            slug: "coding-advanced",
            kind: VisualCaptureScenarioKind::CodingAdvanced,
        },
        VisualCaptureScenario {
            slug: "chat-empty",
            kind: VisualCaptureScenarioKind::ChatEmpty,
        },
        VisualCaptureScenario {
            slug: "chat-filled",
            kind: VisualCaptureScenarioKind::ChatFilled,
        },
        VisualCaptureScenario {
            slug: "chat-launch-ready",
            kind: VisualCaptureScenarioKind::ChatLaunchReady,
        },
        VisualCaptureScenario {
            slug: "chat-validation",
            kind: VisualCaptureScenarioKind::ChatValidation,
        },
        VisualCaptureScenario {
            slug: "chat-loading",
            kind: VisualCaptureScenarioKind::ChatLoading,
        },
        VisualCaptureScenario {
            slug: "chat-draft-ready",
            kind: VisualCaptureScenarioKind::ChatDraftReady,
        },
        VisualCaptureScenario {
            slug: "chat-partial-fanout",
            kind: VisualCaptureScenarioKind::ChatPartialFanout,
        },
        VisualCaptureScenario {
            slug: "chat-service-focus",
            kind: VisualCaptureScenarioKind::ChatServiceFocus,
        },
        VisualCaptureScenario {
            slug: "chat-mode-switch-draft",
            kind: VisualCaptureScenarioKind::ChatModeSwitchDraft,
        },
        VisualCaptureScenario {
            slug: "chat-unsupported-capability",
            kind: VisualCaptureScenarioKind::ChatUnsupportedCapability,
        },
        VisualCaptureScenario {
            slug: "chat-unavailable",
            kind: VisualCaptureScenarioKind::ChatUnavailable,
        },
    ])
}

type VisualCaptureResultCell = Rc<RefCell<Option<Result<Vec<PathBuf>, String>>>>;

fn schedule_visual_capture(
    controller: Rc<LauncherController>,
    output_dir: PathBuf,
    backend: &'static str,
    scenarios: Rc<RefCell<VecDeque<VisualCaptureScenario>>>,
    captured_paths: Rc<RefCell<Vec<PathBuf>>>,
    result: VisualCaptureResultCell,
) {
    slint::Timer::single_shot(Duration::from_millis(120), move || {
        let Some(scenario) = scenarios.borrow_mut().pop_front() else {
            let paths = captured_paths.borrow().clone();
            *result.borrow_mut() = Some(Ok(paths));
            let _ = slint::quit_event_loop();
            return;
        };

        if let Err(err) = apply_visual_capture_scenario(&controller, scenario.kind) {
            *result.borrow_mut() = Some(Err(format!("{err:#}")));
            let _ = slint::quit_event_loop();
            return;
        }
        controller.ui.window().request_redraw();

        let snapshot_controller = Rc::clone(&controller);
        let snapshot_output_dir = output_dir.clone();
        let snapshot_scenarios = Rc::clone(&scenarios);
        let snapshot_paths = Rc::clone(&captured_paths);
        let snapshot_result = Rc::clone(&result);
        slint::Timer::single_shot(Duration::from_millis(160), move || {
            let file_name = visual_capture_file_name(scenario.slug, backend);
            let path = snapshot_output_dir.join(file_name);
            match write_window_snapshot(snapshot_controller.ui.window(), &path) {
                Ok(()) => snapshot_paths.borrow_mut().push(path),
                Err(err) => {
                    *snapshot_result.borrow_mut() = Some(Err(format!("{err:#}")));
                    let _ = slint::quit_event_loop();
                    return;
                }
            }

            schedule_visual_capture(
                snapshot_controller,
                snapshot_output_dir,
                backend,
                snapshot_scenarios,
                snapshot_paths,
                snapshot_result,
            );
        });
    });
}

fn visual_capture_file_name(slug: &str, backend: &str) -> String {
    format!(
        "slint-{}-{}x{}-{}-dark.png",
        slug, DEFAULT_WINDOW_WIDTH, DEFAULT_WINDOW_HEIGHT, backend
    )
}

fn apply_visual_capture_scenario(
    controller: &LauncherController,
    kind: VisualCaptureScenarioKind,
) -> anyhow::Result<()> {
    let prompt = match kind {
        VisualCaptureScenarioKind::CodingEmpty
        | VisualCaptureScenarioKind::CodingError
        | VisualCaptureScenarioKind::ChatValidation
        | VisualCaptureScenarioKind::ChatEmpty => "",
        VisualCaptureScenarioKind::CodingFilled
        | VisualCaptureScenarioKind::CodingLoading
        | VisualCaptureScenarioKind::CodingSuccess
        | VisualCaptureScenarioKind::CodingDaemonFailure
        | VisualCaptureScenarioKind::CodingAgentFocus
        | VisualCaptureScenarioKind::CodingAdvanced => {
            "Refactor the Tier-1 launcher visual capture path, then run /test-rust and update @crates/ah-tier1/src/lib.rs"
        }
        VisualCaptureScenarioKind::CodingLongPrompt => {
            "Refactor the Tier-1 launcher visual capture path with deterministic headless screenshots, capture both shortcuts, preserve keyboard-first behavior, document the review loop, and keep all Rust tests passing before handoff."
        }
        VisualCaptureScenarioKind::ChatFilled
        | VisualCaptureScenarioKind::ChatLaunchReady
        | VisualCaptureScenarioKind::ChatLoading
        | VisualCaptureScenarioKind::ChatDraftReady
        | VisualCaptureScenarioKind::ChatPartialFanout
        | VisualCaptureScenarioKind::ChatServiceFocus
        | VisualCaptureScenarioKind::ChatUnsupportedCapability
        | VisualCaptureScenarioKind::ChatUnavailable => {
            "Compare the current Rust GUI automation options and identify which approach is safest for native Slint visual review."
        }
        VisualCaptureScenarioKind::ChatModeSwitchDraft => {
            "Preserved chat draft after switching between the coding and web chat shortcuts."
        }
    };

    controller.ui.set_prompt_text(prompt.into());

    {
        let mut view_model = lock_view_model(&controller.view_model);
        view_model.reset_visual_capture_state();
        match kind {
            VisualCaptureScenarioKind::CodingEmpty => {}
            VisualCaptureScenarioKind::CodingFilled => {
                view_model.set_agent_count_for_visual_capture("codex", 1);
                view_model.set_agent_count_for_visual_capture("claude-code", 1);
                view_model.update_prompt_autocomplete(prompt);
            }
            VisualCaptureScenarioKind::CodingError => {
                view_model.mark_submission_failed("Prompt cannot be empty");
            }
            VisualCaptureScenarioKind::CodingLoading => {
                view_model.set_agent_count_for_visual_capture("codex", 1);
                view_model.set_agent_count_for_visual_capture("claude-code", 1);
                view_model.mark_submission_started();
            }
            VisualCaptureScenarioKind::CodingSuccess => {
                view_model.set_agent_count_for_visual_capture("codex", 1);
                view_model.set_agent_count_for_visual_capture("claude-code", 1);
                view_model.set_submission_notice_for_visual_capture(
                    "Task handed to daemon; opening session in the multiplexer",
                );
            }
            VisualCaptureScenarioKind::CodingDaemonFailure => {
                view_model.set_agent_count_for_visual_capture("codex", 1);
                view_model.set_agent_count_for_visual_capture("claude-code", 1);
                view_model.mark_submission_failed(
                    "Daemon socket unavailable; start the background service and retry",
                );
            }
            VisualCaptureScenarioKind::CodingLongPrompt => {
                view_model.set_agent_count_for_visual_capture("codex", 1);
                view_model.set_agent_count_for_visual_capture("claude-code", 1);
            }
            VisualCaptureScenarioKind::CodingAgentFocus => {
                view_model.set_agent_count_for_visual_capture("codex", 1);
                view_model.set_agent_count_for_visual_capture("claude-code", 1);
                view_model.set_agent_filter("codex");
            }
            VisualCaptureScenarioKind::CodingAdvanced => {
                view_model.set_agent_count_for_visual_capture("codex", 1);
                view_model.set_agent_count_for_visual_capture("claude-code", 1);
                view_model.show_advanced_options();
                view_model.cycle_split_mode();
                view_model.set_allow_web_search(true);
                view_model.set_allow_containers(true);
                view_model.set_context_summary("Keep public API stable; prefer narrow patches.");
                view_model.set_attachments("specs/Public/Slint-Tier1-Launcher-PRD.md");
                view_model.update_prompt_autocomplete(prompt);
            }
            VisualCaptureScenarioKind::ChatEmpty => {
                view_model.set_launcher_mode(LauncherMode::WebChat);
            }
            VisualCaptureScenarioKind::ChatFilled => {
                view_model.set_launcher_mode(LauncherMode::WebChat);
                view_model.set_chat_deep_research(true);
                view_model.set_chat_deep_think(true);
                view_model.select_browser_profile("research");
            }
            VisualCaptureScenarioKind::ChatLaunchReady => {
                view_model.set_launcher_mode(LauncherMode::WebChat);
                view_model.set_chat_launch_wired_for_visual_capture(true);
                view_model.set_chat_deep_research(true);
                view_model.set_chat_deep_think(true);
                view_model.set_chat_streaming(true);
                view_model.select_browser_profile("research");
                view_model.set_submission_notice_for_visual_capture(
                    "Web chat fanout ready for ChatGPT and Claude",
                );
            }
            VisualCaptureScenarioKind::ChatValidation => {
                view_model.set_launcher_mode(LauncherMode::WebChat);
                view_model.toggle_chat_service("chatgpt");
                view_model.toggle_chat_service("claude");
                view_model.mark_submission_failed("Select at least one available web chat service");
            }
            VisualCaptureScenarioKind::ChatLoading => {
                view_model.set_launcher_mode(LauncherMode::WebChat);
                view_model.set_chat_deep_research(true);
                view_model.set_chat_deep_think(true);
                view_model.mark_submission_started();
            }
            VisualCaptureScenarioKind::ChatDraftReady => {
                view_model.set_launcher_mode(LauncherMode::WebChat);
                view_model.set_chat_deep_research(true);
                view_model.set_chat_deep_think(true);
                view_model.set_submission_notice_for_visual_capture(
                    "Draft validated; web chat adapter fanout is still not wired",
                );
            }
            VisualCaptureScenarioKind::ChatPartialFanout => {
                view_model.set_launcher_mode(LauncherMode::WebChat);
                view_model.set_chat_launch_wired_for_visual_capture(true);
                view_model.set_chat_service_availability_for_visual_capture(
                    "claude",
                    ChatServiceAvailability::AuthNeeded,
                );
                view_model.set_chat_service_run_status_for_visual_capture(
                    "chatgpt",
                    ChatServiceRunStatus::Completed,
                );
                view_model.set_chat_service_run_status_for_visual_capture(
                    "claude",
                    ChatServiceRunStatus::Failed,
                );
                view_model.set_chat_deep_research(true);
                view_model.set_chat_deep_think(true);
                view_model.set_chat_streaming(true);
                view_model.set_submission_notice_for_visual_capture_with_tone(
                    "Partial fanout result: ChatGPT completed; Claude sign-in failed",
                    "warning",
                );
            }
            VisualCaptureScenarioKind::ChatServiceFocus => {
                view_model.set_launcher_mode(LauncherMode::WebChat);
                view_model.set_chat_deep_research(true);
                view_model.set_chat_deep_think(true);
            }
            VisualCaptureScenarioKind::ChatModeSwitchDraft => {
                view_model.set_launcher_mode(LauncherMode::CodingTask);
                view_model.set_launcher_mode(LauncherMode::WebChat);
                view_model.select_browser_profile("research");
                view_model.set_chat_deep_research(true);
                view_model.set_submission_notice_for_visual_capture(
                    "Draft preserved after switching shortcuts",
                );
            }
            VisualCaptureScenarioKind::ChatUnsupportedCapability => {
                view_model.set_launcher_mode(LauncherMode::WebChat);
                view_model.toggle_chat_service("chatgpt");
                view_model.toggle_chat_service("claude");
                view_model.set_chat_service_availability_for_visual_capture(
                    "gemini",
                    ChatServiceAvailability::Available,
                );
                view_model.toggle_chat_service("gemini");
                view_model.set_chat_deep_research(true);
                view_model.set_chat_deep_think(true);
                view_model.set_chat_streaming(true);
            }
            VisualCaptureScenarioKind::ChatUnavailable => {
                view_model.set_launcher_mode(LauncherMode::WebChat);
                view_model.set_chat_service_availability_for_visual_capture(
                    "chatgpt",
                    ChatServiceAvailability::AuthNeeded,
                );
                view_model.set_chat_service_availability_for_visual_capture(
                    "claude",
                    ChatServiceAvailability::AuthNeeded,
                );
                view_model.set_chat_service_availability_for_visual_capture(
                    "gemini",
                    ChatServiceAvailability::Unavailable,
                );
                view_model.set_chat_service_availability_for_visual_capture(
                    "grok",
                    ChatServiceAvailability::Unavailable,
                );
                view_model.set_chat_deep_research(true);
                view_model.mark_submission_failed("No ready web chat services for this profile");
            }
        }
        sync_view_model_to_ui(&controller.ui, &view_model);
    }

    match kind {
        VisualCaptureScenarioKind::CodingAgentFocus => {
            controller.ui.invoke_focus_agent_filter_for_test();
        }
        VisualCaptureScenarioKind::CodingAdvanced => {
            controller.ui.invoke_focus_advanced_context_for_test();
        }
        VisualCaptureScenarioKind::ChatServiceFocus => {
            controller.ui.set_chat_service_focus_visible(true);
            controller.ui.invoke_focus_chat_service_selector_for_test();
        }
        _ => {
            controller.ui.invoke_focus_prompt_for_test();
        }
    }

    controller.ui.set_animation_duration(0);
    controller.ui.set_animation_opacity(1.0);
    controller.ui.set_animation_scale(1.0);
    Ok(())
}

fn write_window_snapshot(window: &slint::Window, path: &PathBuf) -> anyhow::Result<()> {
    let buffer = window.take_snapshot().context("taking Slint window snapshot")?;
    let resized_bytes;
    let (snapshot_bytes, width, height) = if buffer.width() == DEFAULT_WINDOW_WIDTH
        && buffer.height() == DEFAULT_WINDOW_HEIGHT
    {
        (buffer.as_bytes(), buffer.width(), buffer.height())
    } else {
        let image =
            image::RgbaImage::from_raw(buffer.width(), buffer.height(), buffer.as_bytes().to_vec())
                .ok_or_else(|| {
                    anyhow!("Slint snapshot buffer dimensions do not match RGBA byte length")
                })?;
        let resized = image::imageops::resize(
            &image,
            DEFAULT_WINDOW_WIDTH,
            DEFAULT_WINDOW_HEIGHT,
            image::imageops::FilterType::Lanczos3,
        );
        resized_bytes = resized.into_raw();
        (
            resized_bytes.as_slice(),
            DEFAULT_WINDOW_WIDTH,
            DEFAULT_WINDOW_HEIGHT,
        )
    };
    image::save_buffer_with_format(
        path,
        snapshot_bytes,
        width,
        height,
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

fn install_autostart(binary_path: Option<PathBuf>) -> anyhow::Result<()> {
    let spec = match binary_path {
        Some(path) => AutostartSpec::new(path),
        None => AutostartSpec::current_exe()?,
    };
    let report = install_for_current_platform(&spec)?;
    write_diagnostic(format_args!("ah-tier1 install: {}", report.summary()));
    Ok(())
}

fn uninstall_autostart() -> anyhow::Result<()> {
    let report = uninstall_for_current_platform()?;
    write_diagnostic(format_args!("ah-tier1 uninstall: {}", report.summary()));
    Ok(())
}

fn spawn_tray_action_dispatcher(
    rx: mpsc::Receiver<TrayAction>,
    launcher: slint::Weak<LauncherWindow>,
    visible: Arc<AtomicBool>,
    animation: Arc<Mutex<LauncherAnimationController>>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        while let Ok(action) = rx.recv() {
            queue_launcher_action(
                action,
                launcher.clone(),
                Arc::clone(&visible),
                Arc::clone(&animation),
            );
        }
    })
}

fn spawn_audio_event_dispatcher(
    rx: mpsc::Receiver<AudioEntryEvent>,
    tray_state_tx: mpsc::Sender<TrayAudioState>,
    launcher: slint::Weak<LauncherWindow>,
    view_model: Arc<Mutex<LauncherViewModel>>,
) -> std::thread::JoinHandle<()> {
    std::thread::Builder::new()
        .name("ah-tier1-audio-events".to_owned())
        .spawn(move || {
            while let Ok(event) = rx.recv() {
                match &event {
                    AudioEntryEvent::State(state) => {
                        let _ = tray_state_tx.send(*state);
                        write_diagnostic(format_args!("ah-tier1 audio: state={}", state.label()));
                    }
                    AudioEntryEvent::Error(error) => {
                        write_diagnostic(format_args!("ah-tier1 audio: error={error}"));
                    }
                    AudioEntryEvent::Sent { wav_path } => {
                        write_diagnostic(format_args!(
                            "ah-tier1 audio: sent wav={}",
                            wav_path.display()
                        ));
                    }
                }
                let launcher = launcher.clone();
                let view_model = Arc::clone(&view_model);
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = launcher.upgrade() {
                        let mut view_model = lock_view_model(&view_model);
                        view_model.apply_audio_entry_event(&event);
                        sync_view_model_to_ui(&ui, &view_model);
                    }
                });
            }
        })
        .expect("spawn Tier-1 audio event dispatcher")
}

fn queue_launcher_action(
    action: TrayAction,
    launcher: slint::Weak<LauncherWindow>,
    visible: Arc<AtomicBool>,
    animation: Arc<Mutex<LauncherAnimationController>>,
) {
    if let Err(err) = slint::invoke_from_event_loop(move || {
        let Some(ui) = launcher.upgrade() else {
            return;
        };
        if let Err(err) = apply_launcher_action(&ui, &visible, &animation, action) {
            write_diagnostic(format_args!("ah-tier1 launcher action failed: {err:#}"));
        }
    }) {
        write_diagnostic(format_args!(
            "ah-tier1 failed to queue launcher action: {err:#}"
        ));
    }
}

fn apply_launcher_action(
    ui: &LauncherWindow,
    visible: &AtomicBool,
    animation: &Arc<Mutex<LauncherAnimationController>>,
    action: TrayAction,
) -> anyhow::Result<()> {
    match action {
        TrayAction::ShowWindow => show_launcher(ui, visible, animation, true),
        TrayAction::ToggleWindow => toggle_launcher(ui, visible, animation, true),
        TrayAction::Quit => {
            hide_launcher_immediately(ui, visible, animation);
            slint::quit_event_loop().context("failed to quit Slint event loop")
        }
    }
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
        "ah-tier1 verify-hotkey-x11: registered hotkey={} hidden=true size={}x{}",
        hotkey, DEFAULT_WINDOW_WIDTH, DEFAULT_WINDOW_HEIGHT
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

    write_diagnostic(format_args!("ah-tier1 verify-hotkey-x11: visible=true"));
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
        "ah-tier1 measure-idle-cpu: registered hotkey={} hidden=true duration_s={:.3}",
        hotkey,
        duration.as_secs_f64()
    ));

    std::thread::sleep(duration);
    let measurement = platform::CpuSample::read()
        .map(|end| start.measure(end, duration))
        .context("failed to read final CPU sample")?;

    write_diagnostic(format_args!(
        "ah-tier1 measure-idle-cpu: elapsed_s={:.3} process_cpu_s={:.6} cpu_percent={:.4}",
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
        "ah-tier1 measure-audio-footprint: duration_s={:.3} hold_to_talk_hotkey={} always_on_leader={:?}",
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
                "ah-tier1 measure-audio-footprint: baseline rss_bytes={} threads={} fds={}",
                self.baseline.rss_bytes, self.baseline.threads, self.baseline.fds
            ),
            format!(
                "ah-tier1 measure-audio-footprint: hold_to_talk_idle rss_bytes={} delta_bytes={} threads={} delta_threads={} fds={} delta_fds={} cpu_percent={:.4}",
                self.hold_to_talk_idle.sample.rss_bytes,
                self.hold_to_talk_idle.rss_delta_bytes,
                self.hold_to_talk_idle.sample.threads,
                self.hold_to_talk_idle.thread_delta,
                self.hold_to_talk_idle.sample.fds,
                self.hold_to_talk_idle.fd_delta,
                self.hold_to_talk_idle.cpu_percent
            ),
            format!(
                "ah-tier1 measure-audio-footprint: always_on_enabled rss_bytes={} delta_bytes={} reserved_bytes={} threads={} delta_threads={} fds={} delta_fds={} cpu_percent={:.4}",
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
    fn run_voice_prompt_file(
        &self,
        _wav_path: &std::path::Path,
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
        "ah-tier1 measure-ttfp: registered hotkey={} backend={} hidden=true cycles={} timeout_ms={} timestamp={}",
        hotkey,
        measurement_hotkey.backend_name(),
        cycles,
        timeout.as_millis(),
        measurement_hotkey.timestamp_label()
    ));
    write_diagnostic(format_args!(
        "ah-tier1 measure-ttfp: limitation=Slint 1.13.1 exposes Window::set_rendering_notifier AfterRendering, which timestamps after scene rendering but before presentation/swap completion"
    ));
    if measurement_hotkey.needs_manual_trigger() {
        write_diagnostic(format_args!(
            "ah-tier1 measure-ttfp: manual_trigger_required=true limitation=macOS synthetic key events would require Accessibility permission, so this diagnostic waits for real user hotkey presses"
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
                "ah-tier1 measure-ttfp: cycle={cycle} waiting_for_manual_hotkey=true"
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
            "ah-tier1 measure-ttfp: cycle={cycle} hotkey_to_first_frame_us={}",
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
        "ah-tier1 measure-ttfp: cycles={} median_us={} p95_us={} p99_us={}",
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

    let size = controller.window().size();
    if size.width != DEFAULT_WINDOW_WIDTH || size.height != DEFAULT_WINDOW_HEIGHT {
        return Err(anyhow!(
            "launcher window size is {}x{}, expected {}x{}",
            size.width,
            size.height,
            DEFAULT_WINDOW_WIDTH,
            DEFAULT_WINDOW_HEIGHT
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
}

impl RegisteredLauncherShortcuts {
    fn new(
        coding_hotkey: HotKey,
        chat_hotkey: HotKey,
        hold_to_talk_hotkey: HotKey,
        context: LauncherShortcutContext,
    ) -> anyhow::Result<Self> {
        #[cfg(target_os = "linux")]
        if env::var_os("WAYLAND_DISPLAY").is_some() {
            match LinuxPortalLauncherHotKeys::new(
                coding_hotkey,
                chat_hotkey,
                hold_to_talk_hotkey,
                context.clone(),
            ) {
                Ok(portal) => return Ok(Self::Portal(portal)),
                Err(err) => {
                    write_diagnostic(format_args!(
                        "ah-tier1 wayland global shortcuts portal unavailable: {err:#}; falling back to global-hotkey"
                    ));
                }
            }
        }

        RegisteredLauncherHotKeys::new(coding_hotkey, chat_hotkey, hold_to_talk_hotkey, context)
            .map(Self::Global)
    }
}

struct RegisteredLauncherHotKeys {
    manager: GlobalHotKeyManager,
    coding_hotkey: HotKey,
    chat_hotkey: HotKey,
    hold_to_talk_hotkey: HotKey,
}

impl RegisteredLauncherHotKeys {
    fn new(
        coding_hotkey: HotKey,
        chat_hotkey: HotKey,
        hold_to_talk_hotkey: HotKey,
        context: LauncherShortcutContext,
    ) -> anyhow::Result<Self> {
        let manager =
            GlobalHotKeyManager::new().context("failed to create global hotkey manager")?;
        manager
            .register(coding_hotkey)
            .with_context(|| format!("failed to register coding hotkey {coding_hotkey}"))?;
        manager
            .register(chat_hotkey)
            .with_context(|| format!("failed to register web chat hotkey {chat_hotkey}"))?;
        manager.register(hold_to_talk_hotkey).with_context(|| {
            format!("failed to register hold-to-talk hotkey {hold_to_talk_hotkey}")
        })?;

        let coding_hotkey_id = coding_hotkey.id();
        let chat_hotkey_id = chat_hotkey.id();
        let hold_to_talk_hotkey_id = hold_to_talk_hotkey.id();
        let launcher = Arc::new(context.launcher);
        let view_model = context.view_model;
        let visible = context.visible;
        let animation = context.animation;
        let audio_controller = context.audio_controller;
        GlobalHotKeyEvent::set_event_handler(Some({
            let launcher = Arc::clone(&launcher);
            let view_model = Arc::clone(&view_model);
            let visible = Arc::clone(&visible);
            let animation = Arc::clone(&animation);
            move |event: GlobalHotKeyEvent| {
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
                                "ah-tier1 direct hotkey activation failed: {err:#}"
                            ));
                        }
                    }
                });
            }
        }));

        Ok(Self {
            manager,
            coding_hotkey,
            chat_hotkey,
            hold_to_talk_hotkey,
        })
    }
}

impl Drop for RegisteredLauncherHotKeys {
    fn drop(&mut self) {
        GlobalHotKeyEvent::set_event_handler::<fn(GlobalHotKeyEvent)>(None);
        let _ = self.manager.unregister(self.coding_hotkey);
        let _ = self.manager.unregister(self.chat_hotkey);
        let _ = self.manager.unregister(self.hold_to_talk_hotkey);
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
            .name("ah-tier1-wayland-global-shortcuts".to_owned())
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
                        "ah-tier1 wayland global shortcuts portal stopped: {err:#}"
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
        "ah-tier1 wayland global shortcuts portal: version={} shortcuts={}",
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
                    "ah-tier1 portal hotkey activation failed: {err:#}"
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

    fn trigger(&self) -> anyhow::Result<()> {
        match self {
            #[cfg(target_os = "macos")]
            Self::GlobalHotKey(_) => Ok(()),
            #[cfg(not(target_os = "macos"))]
            Self::GlobalHotKey(registration) => platform::trigger_hotkey(registration.hotkey),
            #[cfg(target_os = "linux")]
            Self::KwinWayland(registration) => registration.trigger(),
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
        let action_name = format!("ah-tier1-measure-ttfp-{process_id}");
        let plugin_name = format!("ah-tier1-ttfp-{process_id}");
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
            "ah-tier1 measure-ttfp: kwin_wayland_shortcut={} activation=org.kde.kglobalaccel.Component.invokeShortcut",
            action_name
        ));
        write_diagnostic(format_args!(
            "ah-tier1 measure-ttfp: diagnostic_only=true limitation=KGlobalAccel invokeShortcut bypasses compositor key-event matching and is not an M12b L2c validation"
        ));

        Ok(Self {
            action_name,
            plugin_name,
            script_path,
            monitor,
        })
    }

    fn trigger(&self) -> anyhow::Result<()> {
        run_qdbus([
            "org.kde.kglobalaccel",
            "/component/kwin",
            "org.kde.kglobalaccel.Component.invokeShortcut",
            &self.action_name,
        ])
        .with_context(|| format!("failed to invoke KWin shortcut {}", self.action_name))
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
    let output = Command::new("qdbus").args(args).output().context("failed to execute qdbus")?;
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

fn parse_install_args<I>(args: &mut I) -> anyhow::Result<Option<PathBuf>>
where
    I: Iterator<Item = OsString>,
{
    let mut binary_path = None;
    while let Some(arg) = args.next() {
        let arg = arg
            .into_string()
            .map_err(|_| anyhow!("install arguments must be valid UTF-8"))?;
        let value = if let Some(value) = arg.strip_prefix("--binary=") {
            value.to_owned()
        } else if arg == "--binary" {
            args.next()
                .ok_or_else(|| anyhow!("install --binary requires a value"))?
                .into_string()
                .map_err(|_| anyhow!("install --binary value must be valid UTF-8"))?
        } else {
            return Err(anyhow!("unsupported install argument: {arg}"));
        };

        if binary_path.replace(PathBuf::from(value)).is_some() {
            return Err(anyhow!("install --binary may only be provided once"));
        }
    }

    Ok(binary_path)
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
        runtime::{NO, Object},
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

    #[test]
    fn parses_cli_hotkey_override() {
        let config = Tier1Config::from_args_and_env(["ah-tier1", "--hotkey", "Ctrl+Shift+Space"])
            .expect("valid hotkey");

        assert_eq!(config.coding_hotkey, "Ctrl+Shift+Space");
        assert_eq!(config.chat_hotkey, default_chat_hotkey_string());
    }

    #[test]
    fn parses_direct_entry_hotkey_overrides() {
        let config = Tier1Config::from_args_and_env([
            "ah-tier1",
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
            "ah-tier1",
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
            "ah-tier1",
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
            "ah-tier1",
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
            "ah-tier1",
            "--voice-microphone-device",
            "Desk Microphone",
        ])
        .expect_err("microphone device selection requires an explicit form");

        assert!(err.to_string().contains("--voice-microphone-device"));
    }

    #[test]
    fn resident_idle_does_not_load_asr_or_tts_models() {
        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system time after epoch")
            .as_nanos();
        let log_path = std::env::temp_dir().join(format!(
            "ah-tier1-resident-idle-does-not-load-asr-or-tts-models-{}-{timestamp}.log",
            std::process::id()
        ));
        std::fs::write(
            &log_path,
            "test=resident_idle_does_not_load_asr_or_tts_models\n",
        )
        .expect("write resident idle test log");

        let wav_path = PathBuf::from("/tmp/agent-harbor-idle-contract.wav");
        assert_eq!(
            audio::idle_voice_handoff_command(&wav_path, Some("Harbor, please")),
            vec![
                OsString::from("task"),
                OsString::from("--voice-prompt-file"),
                wav_path.into_os_string(),
                OsString::from("--voice-required-leader"),
                OsString::from("Harbor, please"),
            ],
            "resident idle must only hand WAVs to the short-lived CLI task path; log={}",
            log_path.display()
        );
    }

    #[test]
    fn parses_measure_ttfp_options() {
        let config = Tier1Config::from_args_and_env([
            "ah-tier1",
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
        let config =
            Tier1Config::from_args_and_env(["ah-tier1", "--measure-audio-footprint-seconds", "3"])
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
        let config =
            Tier1Config::from_args_and_env(["ah-tier1", "--capture-visuals", "target/captures"])
                .expect("valid capture options");

        assert_eq!(
            config.mode,
            Tier1Mode::CaptureVisuals {
                output_dir: PathBuf::from("target/captures"),
            }
        );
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
            "ah-tier1-{test_name}-{}-{timestamp}.log",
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
