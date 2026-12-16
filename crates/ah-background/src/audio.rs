// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Desktop audio entry for the Tier-1 launcher.
//!
//! Tier-1 captures audio and reports state, but hands the WAV payload to
//! `ah task --voice-prompt-file` so transcription, domain correction, intent
//! parsing, and Manager Agent routing stay in the same path as the CLI.
//!
//! Neither entry creates a task from speech by itself. Hold-to-talk puts the
//! transcript into the launcher composer, where Enter is the OK. The
//! always-on listener only transcribes (`--print-voice-prompt`), strips the
//! leader phrase (a parser, never permission), and hands the command to its
//! [`crate::voice_confirm::AmbientRequests`], which reads it back on this
//! device and returns a `ConfirmedAmbientCommit` only when a person's own
//! input there confirmed it. The task is created from that commit alone
//! (specs/Slint-Tier1-Launcher-PRD.md § "Always-On Leader Keyword").

use ah_process_output::ReliableOutput;
use std::{
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    process::{Command, ExitStatus, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use ah_voice::{
    AudioDeviceSelection, ConfirmedAmbientCommit, LeaderPhraseConfig, VadOptions,
    strip_leader_phrase,
};
#[cfg(test)]
use ah_voice::{ThresholdVadBackend, VadBackend, VadStreamChunk};
use anyhow::{Context, anyhow};

use crate::tray::TrayAudioState;
use crate::voice_confirm::{AmbientRequests, ReadBackPresenter, ReadBackSurface, Refused};

pub const HOLD_TO_TALK_HOTKEY_ENV_VAR: &str = "AH_BACKGROUND_HOLD_TO_TALK_HOTKEY";
pub const ALWAYS_ON_AUDIO_ENV_VAR: &str = "AH_BACKGROUND_ALWAYS_ON_AUDIO";
pub const VOICE_LEADER_ENV_VAR: &str = "AH_BACKGROUND_VOICE_LEADER";
pub const VOICE_LEADER_SUFFIX_ENV_VAR: &str = "AH_BACKGROUND_VOICE_LEADER_SUFFIX";
pub const VOICE_SILENCE_TIMEOUT_MS_ENV_VAR: &str = "AH_BACKGROUND_VOICE_SILENCE_TIMEOUT_MS";
pub const VOICE_MAX_CAPTURE_SECONDS_ENV_VAR: &str = "AH_BACKGROUND_VOICE_MAX_CAPTURE_SECONDS";
pub const VOICE_MICROPHONE_DEVICE_ENV_VAR: &str = "AH_BACKGROUND_VOICE_MICROPHONE_DEVICE";
pub const VOICE_SAVE_AUDIO_ENV_VAR: &str = "AH_BACKGROUND_VOICE_SAVE_AUDIO";

const DEFAULT_SILENCE_TIMEOUT: Duration = Duration::from_millis(1_500);
const DEFAULT_MAX_CAPTURE_DURATION: Duration = Duration::from_secs(120);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceDesktopConfig {
    pub hold_to_talk_hotkey: String,
    pub always_on_enabled: bool,
    /// `always_on_enabled` came from a flag or the environment, which wins
    /// over the saved `background.always-on-voice` setting.
    pub always_on_explicit: bool,
    pub leader: String,
    pub leader_suffix: String,
    pub silence_timeout: Duration,
    pub max_capture_duration: Duration,
    pub microphone_device: AudioDeviceSelection,
    pub save_audio: bool,
}

impl Default for VoiceDesktopConfig {
    fn default() -> Self {
        Self {
            hold_to_talk_hotkey: default_hold_to_talk_hotkey_string().to_owned(),
            always_on_enabled: false,
            always_on_explicit: false,
            leader: "Harbor".to_owned(),
            leader_suffix: "please".to_owned(),
            silence_timeout: DEFAULT_SILENCE_TIMEOUT,
            max_capture_duration: DEFAULT_MAX_CAPTURE_DURATION,
            microphone_device: AudioDeviceSelection::Default,
            save_audio: true,
        }
    }
}

impl VoiceDesktopConfig {
    pub fn from_env() -> anyhow::Result<Self> {
        Self::from_env_values(|key| std::env::var(key).ok())
    }

    fn from_env_values<F>(mut env: F) -> anyhow::Result<Self>
    where
        F: FnMut(&str) -> Option<String>,
    {
        let mut config = Self::default();
        if let Some(value) = env(HOLD_TO_TALK_HOTKEY_ENV_VAR) {
            if !value.trim().is_empty() {
                config.hold_to_talk_hotkey = value.trim().to_owned();
            }
        }
        if let Some(value) = env(ALWAYS_ON_AUDIO_ENV_VAR) {
            config.always_on_enabled = parse_bool(ALWAYS_ON_AUDIO_ENV_VAR, &value)?;
            config.always_on_explicit = true;
        }
        if let Some(value) = env(VOICE_LEADER_ENV_VAR) {
            config.set_leader(&value)?;
        }
        if let Some(value) = env(VOICE_LEADER_SUFFIX_ENV_VAR) {
            config.set_leader_suffix(&value)?;
        }
        if let Some(value) = env(VOICE_SILENCE_TIMEOUT_MS_ENV_VAR) {
            config.silence_timeout = parse_millis(VOICE_SILENCE_TIMEOUT_MS_ENV_VAR, &value)?;
        }
        if let Some(value) = env(VOICE_MAX_CAPTURE_SECONDS_ENV_VAR) {
            config.max_capture_duration = parse_seconds(VOICE_MAX_CAPTURE_SECONDS_ENV_VAR, &value)?;
        }
        if let Some(value) = env(VOICE_MICROPHONE_DEVICE_ENV_VAR) {
            config.microphone_device =
                parse_audio_device_selection(VOICE_MICROPHONE_DEVICE_ENV_VAR, &value)?;
        }
        if let Some(value) = env(VOICE_SAVE_AUDIO_ENV_VAR) {
            config.save_audio = parse_bool(VOICE_SAVE_AUDIO_ENV_VAR, &value)?;
        }
        Ok(config)
    }

    pub fn set_leader(&mut self, value: &str) -> anyhow::Result<()> {
        self.leader = validate_non_empty("voice leader", value)?;
        Ok(())
    }

    pub fn set_leader_suffix(&mut self, value: &str) -> anyhow::Result<()> {
        self.leader_suffix = validate_non_empty("voice leader suffix", value)?;
        Ok(())
    }

    pub fn set_microphone_device(&mut self, value: &str) -> anyhow::Result<()> {
        self.microphone_device = parse_audio_device_selection("--voice-microphone-device", value)?;
        Ok(())
    }

    pub fn leader_phrase(&self) -> String {
        format!("{}, {}", self.leader, self.leader_suffix)
    }
}

pub fn default_hold_to_talk_hotkey_string() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "Cmd+Alt+Space"
    }

    #[cfg(not(target_os = "macos"))]
    {
        "Super+Alt+Space"
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioEntryCommand {
    HoldToTalkPressed,
    HoldToTalkReleased,
    HoldToTalkCancelled,
    StopAudioCapture,
    /// Start or stop always-on listening for the leader phrase.
    SetAlwaysOn(bool),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AudioEntryEvent {
    State(TrayAudioState),
    Error(String),
    Sent {
        wav_path: PathBuf,
    },
    /// Hold-to-talk started; the launcher shows itself so the user sees the
    /// capture while speaking.
    DictationStarted,
    /// Hold-to-talk finished: the transcript goes into the launcher composer
    /// for editing instead of being sent.
    Transcript {
        text: String,
    },
    /// The person chose "Edit" on an always-on read-back. The text goes into
    /// the launcher composer only when the composer is empty, never appended
    /// to a draft, and the launcher is neither shown nor focused: the person
    /// opens it to edit and send.
    EditRequested {
        text: String,
    },
    /// An always-on request was not started for a reason the person has to
    /// act on (say it again shorter, or use hold-to-talk or the launcher).
    /// The reason names no words of the request.
    NotStarted {
        reason: String,
    },
    /// A person confirmed an always-on request on this device and its task
    /// is being created: `text` is exactly the confirmed read-back text.
    Starting {
        text: String,
    },
}

/// The audio entry's handoff to the `ah` CLI. Hold-to-talk's transcript goes
/// to the composer; the always-on listener's command creates a task only
/// from a `ConfirmedAmbientCommit`.
pub trait AudioCommandRunner: Send + Sync {
    /// Transcribe a clip with the same pipeline `ah task create
    /// --voice-prompt-file` uses, without creating a task.
    fn transcribe_voice_prompt_file(&self, wav_path: &Path) -> anyhow::Result<String>;

    /// Create a task from an always-on command a person confirmed on its
    /// read-back. This is the only way always-on speech creates anything:
    /// only the ambient commit gate makes a `ConfirmedAmbientCommit`, once
    /// per read-back, and this takes it by value.
    fn create_confirmed_task(&self, commit: ConfirmedAmbientCommit) -> anyhow::Result<ExitStatus>;
}

trait DesktopAudioCapture: Send + Sync {
    fn record_until_stopped(
        &self,
        selection: &AudioDeviceSelection,
        max_duration: Duration,
        stop_requested: &(dyn Fn() -> bool + Send + Sync),
    ) -> anyhow::Result<Vec<u8>>;

    fn record_vad_segment_until_stopped(
        &self,
        selection: &AudioDeviceSelection,
        vad_options: VadOptions,
        stop_requested: &(dyn Fn() -> bool + Send + Sync),
    ) -> anyhow::Result<Option<Vec<u8>>>;
}

type BeforeHandoffHook = Arc<dyn Fn() + Send + Sync>;

#[derive(Debug, Default)]
struct RealDesktopAudioCapture;

impl DesktopAudioCapture for RealDesktopAudioCapture {
    fn record_until_stopped(
        &self,
        selection: &AudioDeviceSelection,
        max_duration: Duration,
        stop_requested: &(dyn Fn() -> bool + Send + Sync),
    ) -> anyhow::Result<Vec<u8>> {
        ah_voice::AudioRecorder::new()
            .record_selected_until_stopped(selection, max_duration, stop_requested)
            .map_err(Into::into)
    }

    fn record_vad_segment_until_stopped(
        &self,
        selection: &AudioDeviceSelection,
        vad_options: VadOptions,
        stop_requested: &(dyn Fn() -> bool + Send + Sync),
    ) -> anyhow::Result<Option<Vec<u8>>> {
        ah_voice::AudioRecorder::new()
            .record_selected_vad_segment_until_stopped(selection, vad_options, stop_requested)
            .map_err(Into::into)
    }
}

#[derive(Debug, Clone)]
pub struct AhCliAudioCommandRunner {
    ah_bin: OsString,
}

impl AhCliAudioCommandRunner {
    pub fn from_env() -> Self {
        let ah_bin = std::env::var_os("AH_BACKGROUND_AH_BIN");
        Self::with_ah_bin(ah_bin.unwrap_or_else(|| OsString::from("ah")))
    }

    /// A runner that invokes `ah_bin` as the `ah` CLI.
    pub fn with_ah_bin(ah_bin: impl Into<OsString>) -> Self {
        Self {
            ah_bin: ah_bin.into(),
        }
    }
}

impl AudioCommandRunner for AhCliAudioCommandRunner {
    fn transcribe_voice_prompt_file(&self, wav_path: &Path) -> anyhow::Result<String> {
        let output = Command::new(&self.ah_bin)
            .args(transcription_args(wav_path))
            .stdin(Stdio::null())
            .reliable_output()
            .with_context(|| {
                format!(
                    "failed to run `{} task create --voice-prompt-file {} --print-voice-prompt`",
                    self.ah_bin.to_string_lossy(),
                    wav_path.display()
                )
            })?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let reason = stderr
                .lines()
                .rev()
                .find(|line| line.trim_start().starts_with("Error"))
                .unwrap_or_else(|| stderr.lines().last().unwrap_or_default())
                .trim()
                .to_owned();
            anyhow::bail!("transcription failed ({}): {reason}", output.status);
        }
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
    }

    fn create_confirmed_task(&self, commit: ConfirmedAmbientCommit) -> anyhow::Result<ExitStatus> {
        let prompt = commit.into_command_text();
        Command::new(&self.ah_bin)
            .args(confirmed_task_args(&prompt))
            .stdin(Stdio::null())
            .status()
            .with_context(|| {
                format!(
                    "failed to run `{} task create --prompt=<a confirmed read-back>`",
                    self.ah_bin.to_string_lossy()
                )
            })
    }
}

/// The transcription-only handoff: the shared CLI pipeline transcribes and
/// corrects, prints the result and exits without creating a task.
fn transcription_args(wav_path: &Path) -> Vec<OsString> {
    vec![
        OsString::from("task"),
        OsString::from("create"),
        OsString::from("--voice-prompt-file"),
        wav_path.as_os_str().to_owned(),
        OsString::from("--print-voice-prompt"),
    ]
}

/// The task a confirmed always-on command creates: the read-back text as a
/// typed prompt. `--prompt=<text>` is one argument, so a command that starts
/// with `-` is still the prompt's value, never a flag.
fn confirmed_task_args(prompt: &str) -> Vec<OsString> {
    let mut prompt_arg = OsString::from("--prompt=");
    prompt_arg.push(prompt);
    vec![OsString::from("task"), OsString::from("create"), prompt_arg]
}

#[cfg(test)]
pub fn idle_voice_handoff_command(wav_path: &Path) -> Vec<OsString> {
    transcription_args(wav_path)
}

#[derive(Clone)]
pub struct AudioEntryController {
    tx: mpsc::Sender<AudioEntryCommand>,
    active_hold_to_talk: Arc<Mutex<Option<CaptureControl>>>,
    _thread: Option<Arc<thread::JoinHandle<()>>>,
}

impl AudioEntryController {
    /// The always-on listener reads every command back on this device
    /// (`ReadBackSurface::desktop`) and creates nothing unless a person
    /// confirms it there. Without the launcher's confirm view
    /// ([`Self::spawn_with_confirm_view`]) there is no read-back where no
    /// allowlisted notification server is, and the request is refused.
    pub fn spawn(
        config: VoiceDesktopConfig,
        event_tx: mpsc::Sender<AudioEntryEvent>,
        runner: Arc<dyn AudioCommandRunner>,
    ) -> Self {
        Self::spawn_with_capture_and_hook(
            config,
            event_tx,
            runner,
            Arc::new(ReadBackSurface::desktop(None)),
            Arc::new(RealDesktopAudioCapture),
            None,
        )
    }

    /// [`Self::spawn`], with the launcher's confirm view as the read-back
    /// wherever no allowlisted notification server is.
    pub(crate) fn spawn_with_confirm_view(
        config: VoiceDesktopConfig,
        event_tx: mpsc::Sender<AudioEntryEvent>,
        runner: Arc<dyn AudioCommandRunner>,
        confirm_view: Arc<dyn ReadBackPresenter>,
    ) -> Self {
        Self::spawn_with_capture_and_hook(
            config,
            event_tx,
            runner,
            Arc::new(ReadBackSurface::desktop(Some(confirm_view))),
            Arc::new(RealDesktopAudioCapture),
            None,
        )
    }

    /// The controller tests drive hold-to-talk; an always-on read-back in
    /// them is refused by a surface that confirms nothing.
    #[cfg(test)]
    fn spawn_with_capture(
        config: VoiceDesktopConfig,
        event_tx: mpsc::Sender<AudioEntryEvent>,
        runner: Arc<dyn AudioCommandRunner>,
        capture: Arc<dyn DesktopAudioCapture>,
    ) -> Self {
        Self::spawn_with_capture_and_hook(
            config,
            event_tx,
            runner,
            Arc::new(ReadBackSurface::refusing()),
            capture,
            None,
        )
    }

    fn spawn_with_capture_and_hook(
        config: VoiceDesktopConfig,
        event_tx: mpsc::Sender<AudioEntryEvent>,
        runner: Arc<dyn AudioCommandRunner>,
        surface: Arc<ReadBackSurface>,
        capture: Arc<dyn DesktopAudioCapture>,
        before_handoff: Option<BeforeHandoffHook>,
    ) -> Self {
        let (tx, rx) = mpsc::channel();
        let active_hold_to_talk = Arc::new(Mutex::new(None));
        let handle = thread::Builder::new()
            .name("ah-background-audio-entry".to_owned())
            .spawn({
                let active_hold_to_talk = Arc::clone(&active_hold_to_talk);
                move || {
                    run_audio_entry_loop(
                        config,
                        rx,
                        event_tx,
                        runner,
                        surface,
                        capture,
                        active_hold_to_talk,
                        before_handoff,
                    )
                }
            })
            .expect("spawn Tier-1 audio entry loop");
        Self {
            tx,
            active_hold_to_talk,
            _thread: Some(Arc::new(handle)),
        }
    }

    #[doc(hidden)]
    pub fn from_sender_for_test(tx: mpsc::Sender<AudioEntryCommand>) -> Self {
        Self {
            tx,
            active_hold_to_talk: Arc::new(Mutex::new(None)),
            _thread: None,
        }
    }

    pub fn send(&self, command: AudioEntryCommand) {
        match command {
            AudioEntryCommand::HoldToTalkReleased => {
                if let Some(control) = self
                    .active_hold_to_talk
                    .lock()
                    .expect("active hold-to-talk mutex poisoned")
                    .as_ref()
                {
                    control.request_stop();
                }
            }
            AudioEntryCommand::HoldToTalkCancelled | AudioEntryCommand::StopAudioCapture => {
                if let Some(control) = self
                    .active_hold_to_talk
                    .lock()
                    .expect("active hold-to-talk mutex poisoned")
                    .as_ref()
                {
                    control.request_cancel();
                }
            }
            AudioEntryCommand::HoldToTalkPressed | AudioEntryCommand::SetAlwaysOn(_) => {}
        }
        let _ = self.tx.send(command);
    }
}

// The loop owns one end of each channel and handle the entry thread was
// given; bundling them into a struct would only rename the same eight.
#[allow(clippy::too_many_arguments)]
fn run_audio_entry_loop(
    config: VoiceDesktopConfig,
    rx: mpsc::Receiver<AudioEntryCommand>,
    event_tx: mpsc::Sender<AudioEntryEvent>,
    runner: Arc<dyn AudioCommandRunner>,
    surface: Arc<ReadBackSurface>,
    capture: Arc<dyn DesktopAudioCapture>,
    active_hold_to_talk: Arc<Mutex<Option<CaptureControl>>>,
    before_handoff: Option<BeforeHandoffHook>,
) {
    let mut active: Option<ActiveCapture> = None;
    let start_always_on = || {
        let control = CaptureControl::new();
        let worker = spawn_always_on_listener_with_capture(
            config.clone(),
            Arc::clone(&control.stop),
            event_tx.clone(),
            Arc::clone(&runner),
            Arc::clone(&capture),
            Arc::clone(&surface),
        );
        ActiveCapture { control, worker }
    };
    let mut always_on_stop = config.always_on_enabled.then(start_always_on);

    while let Ok(command) = rx.recv() {
        match command {
            AudioEntryCommand::HoldToTalkPressed if active.is_some() => {
                let _ = event_tx.send(AudioEntryEvent::Error(
                    "audio capture is already active".to_owned(),
                ));
            }
            AudioEntryCommand::HoldToTalkPressed => {
                let control = CaptureControl::new();
                *active_hold_to_talk.lock().expect("active hold-to-talk mutex poisoned") =
                    Some(control.clone());
                let worker = spawn_hold_to_talk_capture_with_control(
                    config.clone(),
                    control.clone(),
                    event_tx.clone(),
                    Arc::clone(&runner),
                    Arc::clone(&capture),
                    before_handoff.clone(),
                );
                active = Some(ActiveCapture { control, worker });
            }
            AudioEntryCommand::HoldToTalkReleased => {
                if let Some(capture) = active.take() {
                    capture.control.request_stop();
                    let _ = capture.worker.join();
                    clear_active_capture(&active_hold_to_talk, &capture.control);
                    if always_on_stop.is_some() {
                        let _ =
                            event_tx.send(AudioEntryEvent::State(TrayAudioState::ListeningEnabled));
                    }
                }
            }
            AudioEntryCommand::HoldToTalkCancelled => {
                if let Some(capture) = active.take() {
                    capture.control.request_cancel();
                    let _ = capture.worker.join();
                    clear_active_capture(&active_hold_to_talk, &capture.control);
                    let _ = event_tx.send(AudioEntryEvent::State(TrayAudioState::Cancelled));
                    if always_on_stop.is_some() {
                        let _ =
                            event_tx.send(AudioEntryEvent::State(TrayAudioState::ListeningEnabled));
                    }
                }
            }
            AudioEntryCommand::StopAudioCapture => {
                if let Some(capture) = active.take() {
                    capture.control.request_cancel();
                    let _ = capture.worker.join();
                    clear_active_capture(&active_hold_to_talk, &capture.control);
                    let _ = event_tx.send(AudioEntryEvent::State(TrayAudioState::Cancelled));
                }
                if let Some(capture) = always_on_stop.take() {
                    capture.control.request_stop();
                    let _ = capture.worker.join();
                }
                let _ = event_tx.send(AudioEntryEvent::State(TrayAudioState::Idle));
            }
            AudioEntryCommand::SetAlwaysOn(true) => {
                if always_on_stop.is_none() {
                    always_on_stop = Some(start_always_on());
                }
            }
            AudioEntryCommand::SetAlwaysOn(false) => {
                if let Some(capture) = always_on_stop.take() {
                    capture.control.request_stop();
                    let _ = capture.worker.join();
                    if active.is_none() {
                        let _ = event_tx.send(AudioEntryEvent::State(TrayAudioState::Idle));
                    }
                }
            }
        }
    }

    if let Some(capture) = always_on_stop.take() {
        capture.control.request_stop();
        let _ = capture.worker.join();
    }
}

struct ActiveCapture {
    control: CaptureControl,
    worker: thread::JoinHandle<()>,
}

#[derive(Clone)]
struct CaptureControl {
    stop: Arc<AtomicBool>,
    handoff: Arc<Mutex<CaptureHandoffState>>,
}

#[derive(Debug, Default)]
struct CaptureHandoffState {
    status: CaptureHandoffStatus,
}

#[derive(Debug, Default, PartialEq, Eq)]
enum CaptureHandoffStatus {
    #[default]
    Pending,
    Cancelled,
    Started,
}

impl CaptureControl {
    fn new() -> Self {
        Self::with_stop(Arc::new(AtomicBool::new(false)))
    }

    fn with_stop(stop: Arc<AtomicBool>) -> Self {
        Self {
            stop,
            handoff: Arc::new(Mutex::new(CaptureHandoffState::default())),
        }
    }

    fn request_stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }

    fn request_cancel(&self) {
        self.stop.store(true, Ordering::SeqCst);
        let mut handoff = self.handoff.lock().expect("capture handoff mutex poisoned");
        if handoff.status == CaptureHandoffStatus::Pending {
            handoff.status = CaptureHandoffStatus::Cancelled;
        }
    }

    fn stop_requested(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }

    fn is_cancelled(&self) -> bool {
        self.handoff.lock().expect("capture handoff mutex poisoned").status
            == CaptureHandoffStatus::Cancelled
    }

    fn try_begin_handoff(&self) -> bool {
        let mut handoff = self.handoff.lock().expect("capture handoff mutex poisoned");
        match handoff.status {
            CaptureHandoffStatus::Pending => {
                handoff.status = CaptureHandoffStatus::Started;
                true
            }
            CaptureHandoffStatus::Cancelled | CaptureHandoffStatus::Started => false,
        }
    }

    fn same_capture(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.handoff, &other.handoff)
    }
}

fn clear_active_capture(
    active_hold_to_talk: &Arc<Mutex<Option<CaptureControl>>>,
    completed: &CaptureControl,
) {
    let mut active = active_hold_to_talk.lock().expect("active hold-to-talk mutex poisoned");
    if active.as_ref().is_some_and(|control| control.same_capture(completed)) {
        *active = None;
    }
}

#[cfg(test)]
fn spawn_hold_to_talk_capture_with_capture(
    config: VoiceDesktopConfig,
    stop: Arc<AtomicBool>,
    event_tx: mpsc::Sender<AudioEntryEvent>,
    runner: Arc<dyn AudioCommandRunner>,
    capture: Arc<dyn DesktopAudioCapture>,
) -> thread::JoinHandle<()> {
    spawn_hold_to_talk_capture_with_control(
        config,
        CaptureControl::with_stop(stop),
        event_tx,
        runner,
        capture,
        None,
    )
}

fn spawn_hold_to_talk_capture_with_control(
    config: VoiceDesktopConfig,
    control: CaptureControl,
    event_tx: mpsc::Sender<AudioEntryEvent>,
    runner: Arc<dyn AudioCommandRunner>,
    capture: Arc<dyn DesktopAudioCapture>,
    before_handoff: Option<BeforeHandoffHook>,
) -> thread::JoinHandle<()> {
    thread::Builder::new()
        .name("ah-background-hold-to-talk".to_owned())
        .spawn(move || {
            let _ = event_tx.send(AudioEntryEvent::DictationStarted);
            let _ = event_tx.send(AudioEntryEvent::State(TrayAudioState::Capturing));
            let stop_requested = || control.stop_requested();
            let capture_result = capture.record_until_stopped(
                &config.microphone_device,
                config.max_capture_duration,
                &stop_requested,
            );
            if control.is_cancelled() {
                return;
            }
            let wav_data = match capture_result {
                Ok(wav_data) => wav_data,
                Err(err) => {
                    let _ = event_tx.send(AudioEntryEvent::State(TrayAudioState::Failed));
                    let _ = event_tx.send(AudioEntryEvent::Error(format!("{err}")));
                    return;
                }
            };

            if wav_data_is_effectively_empty_or_silent(&wav_data) {
                let _ = event_tx.send(AudioEntryEvent::State(TrayAudioState::Cancelled));
                let _ = event_tx.send(AudioEntryEvent::Error(
                    "audio capture was empty or silent".to_owned(),
                ));
                return;
            }
            if control.is_cancelled() {
                return;
            }

            let _ = event_tx.send(AudioEntryEvent::State(TrayAudioState::Processing));
            if control.is_cancelled() {
                return;
            }
            let wav_path = match write_capture_file("hold-to-talk", &wav_data) {
                Ok(path) => path,
                Err(err) => {
                    let _ = event_tx.send(AudioEntryEvent::State(TrayAudioState::Failed));
                    let _ = event_tx.send(AudioEntryEvent::Error(format!("{err:#}")));
                    return;
                }
            };
            if let Some(hook) = before_handoff.as_ref() {
                hook();
            }
            if !control.try_begin_handoff() {
                let _ = fs::remove_file(&wav_path);
                return;
            }

            // Hold-to-talk is dictation: the transcript lands in the launcher
            // composer, where the user can edit it before sending.
            match runner.transcribe_voice_prompt_file(&wav_path) {
                Ok(text) if !text.trim().is_empty() => {
                    let _ = event_tx.send(AudioEntryEvent::Transcript { text });
                    let _ = event_tx.send(AudioEntryEvent::State(TrayAudioState::Idle));
                    if !config.save_audio {
                        let _ = fs::remove_file(&wav_path);
                    }
                }
                Ok(_) => {
                    let _ = event_tx.send(AudioEntryEvent::State(TrayAudioState::Cancelled));
                    let _ = event_tx.send(AudioEntryEvent::Error(
                        "no speech was recognized".to_owned(),
                    ));
                    let _ = fs::remove_file(&wav_path);
                }
                Err(err) => {
                    // The clip stays on disk so the failure can be retried.
                    let _ = event_tx.send(AudioEntryEvent::State(TrayAudioState::Failed));
                    let _ = event_tx.send(AudioEntryEvent::Error(format!("{err:#}")));
                }
            }
        })
        .expect("spawn Tier-1 hold-to-talk worker")
}

/// What became of one always-on utterance.
enum Heard {
    /// Not addressed to Agent Harbor: dropped unheard.
    NotAddressed,
    /// The transcription could not run.
    Failed(anyhow::Error),
    /// Refused: nothing is created. `Refused::Edited` carries the text the
    /// person chose to edit.
    Refused(Refused),
    /// Confirmed by a person on this device: the only outcome a task is
    /// created from.
    Confirmed(ConfirmedAmbientCommit),
}

/// Take one always-on utterance from its clip to a confirmed commit, or to
/// the reason there is none. Nothing here creates anything.
///
/// The clip is only transcribed (`--print-voice-prompt`); the leader phrase
/// is stripped in process (`ah_voice::strip_leader_phrase`, a parser, never
/// permission); `requests` reads the command back on `surface` and returns a
/// commit only for a person's own confirmation on this device.
fn hear_utterance(
    runner: &dyn AudioCommandRunner,
    requests: &mut AmbientRequests,
    surface: &ReadBackSurface,
    leader: &LeaderPhraseConfig,
    wav_path: &Path,
    cancelled: &(dyn Fn() -> bool + Send + Sync),
) -> Heard {
    let transcribed = runner.transcribe_voice_prompt_file(wav_path);
    // The listener hears everything said near the microphone and keeps none
    // of it once it is transcribed.
    let _ = fs::remove_file(wav_path);
    let transcript = match transcribed {
        Ok(transcript) => transcript,
        Err(err) => return Heard::Failed(err),
    };
    let Some(command) = strip_leader_phrase(&transcript, leader).command else {
        return Heard::NotAddressed;
    };
    match requests.request(&command, surface, cancelled) {
        Ok(commit) => Heard::Confirmed(commit),
        Err(refused) => Heard::Refused(refused),
    }
}

/// The event that tells the person why a request was not started: a notice
/// for what the person has to act on (say it again, or use hold-to-talk or
/// the launcher), an error line otherwise.
fn refusal_event(refused: Refused) -> AudioEntryEvent {
    match refused {
        Refused::Edited(text) => AudioEntryEvent::EditRequested { text },
        Refused::TooLong { .. }
        | Refused::HiddenCharacters
        | Refused::Empty
        | Refused::Unverifiable(_) => AudioEntryEvent::NotStarted {
            reason: refused.to_string(),
        },
        other => AudioEntryEvent::Error(format!("voice request not started: {other}")),
    }
}

/// The always-on listener: capture an utterance and hear it
/// ([`hear_utterance`]). Only a `ConfirmedAmbientCommit` from the listener's
/// own gate reaches [`AudioCommandRunner::create_confirmed_task`]; anything
/// else creates nothing. The gate lives as long as the listener, so only
/// its newest read-back confirms. While a read-back is pending the listener
/// takes no other utterance.
fn spawn_always_on_listener_with_capture(
    config: VoiceDesktopConfig,
    stop: Arc<AtomicBool>,
    event_tx: mpsc::Sender<AudioEntryEvent>,
    runner: Arc<dyn AudioCommandRunner>,
    capture: Arc<dyn DesktopAudioCapture>,
    surface: Arc<ReadBackSurface>,
) -> thread::JoinHandle<()> {
    thread::Builder::new()
        .name("ah-background-always-on-audio".to_owned())
        .spawn(move || {
            let vad_options = always_on_vad_options(&config);
            let leader = LeaderPhraseConfig {
                leader: config.leader.clone(),
                suffix: config.leader_suffix.clone(),
            };
            let mut requests = AmbientRequests::new(&surface);
            while !stop.load(Ordering::SeqCst) {
                let _ = event_tx.send(AudioEntryEvent::State(TrayAudioState::ListeningEnabled));
                let stop_requested = || stop.load(Ordering::SeqCst);
                let wav_data = match capture.record_vad_segment_until_stopped(
                    &config.microphone_device,
                    vad_options.clone(),
                    &stop_requested,
                ) {
                    Ok(Some(wav_data)) => wav_data,
                    Ok(None) => continue,
                    Err(err) => {
                        let _ = event_tx.send(AudioEntryEvent::State(TrayAudioState::Failed));
                        let _ = event_tx.send(AudioEntryEvent::Error(format!("{err}")));
                        sleep_until_stop_or_timeout(&stop, Duration::from_secs(2));
                        continue;
                    }
                };
                if stop.load(Ordering::SeqCst) || wav_data_is_effectively_empty_or_silent(&wav_data)
                {
                    continue;
                }

                let _ = event_tx.send(AudioEntryEvent::State(TrayAudioState::Processing));
                let wav_path = match write_capture_file("always-on", &wav_data) {
                    Ok(path) => path,
                    Err(err) => {
                        let _ = event_tx.send(AudioEntryEvent::State(TrayAudioState::Failed));
                        let _ = event_tx.send(AudioEntryEvent::Error(format!("{err:#}")));
                        continue;
                    }
                };
                let heard = hear_utterance(
                    runner.as_ref(),
                    &mut requests,
                    &surface,
                    &leader,
                    &wav_path,
                    &stop_requested,
                );
                let commit = match heard {
                    Heard::Confirmed(commit) => commit,
                    Heard::NotAddressed => continue,
                    Heard::Failed(err) => {
                        let _ = event_tx.send(AudioEntryEvent::State(TrayAudioState::Failed));
                        let _ = event_tx.send(AudioEntryEvent::Error(format!("{err:#}")));
                        continue;
                    }
                    Heard::Refused(refused) => {
                        let _ = event_tx.send(AudioEntryEvent::State(TrayAudioState::Cancelled));
                        let _ = event_tx.send(refusal_event(refused));
                        continue;
                    }
                };

                // Shown in our own words, only once a person confirmed it.
                let _ = event_tx.send(AudioEntryEvent::Starting {
                    text: commit.command_text().to_owned(),
                });
                let _ = event_tx.send(AudioEntryEvent::State(TrayAudioState::Transmitting));
                match runner.create_confirmed_task(commit) {
                    Ok(status) if status.success() => {
                        let _ = event_tx.send(AudioEntryEvent::State(TrayAudioState::Sent));
                    }
                    Ok(status) => {
                        let _ = event_tx.send(AudioEntryEvent::State(TrayAudioState::Failed));
                        let _ = event_tx.send(AudioEntryEvent::Error(format!(
                            "the confirmed task was not created: `ah task create` exited with \
                             {status}"
                        )));
                    }
                    Err(err) => {
                        let _ = event_tx.send(AudioEntryEvent::State(TrayAudioState::Failed));
                        let _ = event_tx.send(AudioEntryEvent::Error(format!("{err:#}")));
                    }
                }
            }
        })
        .expect("spawn Tier-1 always-on audio worker")
}

fn sleep_until_stop_or_timeout(stop: &AtomicBool, timeout: Duration) {
    let deadline = std::time::Instant::now() + timeout;
    while !stop.load(Ordering::SeqCst) {
        let now = std::time::Instant::now();
        if now >= deadline {
            return;
        }
        thread::sleep(deadline.saturating_duration_since(now).min(Duration::from_millis(25)));
    }
}

fn always_on_vad_options(config: &VoiceDesktopConfig) -> VadOptions {
    VadOptions {
        threshold: 0.01,
        min_speech_ms: 80,
        pre_roll_ms: 0,
        post_roll_ms: 0,
        silence_timeout_ms: duration_ms_u64(config.silence_timeout),
        max_segment_ms: duration_ms_u64(config.max_capture_duration),
    }
}

#[cfg(test)]
fn vad_bounded_wav_from_sample_chunks(
    sample_rate_hz: u32,
    vad_options: VadOptions,
    chunks: impl IntoIterator<Item = Vec<f32>>,
) -> anyhow::Result<Option<Vec<u8>>> {
    let backend = ThresholdVadBackend::default();
    let mut stream = backend.start_stream(sample_rate_hz, vad_options)?;
    let mut sequence = 0;
    for samples in chunks {
        let output = stream.push_chunk(VadStreamChunk {
            samples,
            sample_rate_hz,
            sequence,
            end_of_input: false,
        })?;
        sequence = output.next_sequence;
        if let Some(segment) = output.closed_segments.into_iter().next() {
            return ah_voice::AudioRecorder::encode_wav(&segment.samples, segment.sample_rate_hz)
                .map(Some)
                .map_err(Into::into);
        }
    }
    Ok(None)
}

fn duration_ms_u64(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX).max(1)
}

pub fn wav_data_is_effectively_empty_or_silent(wav_data: &[u8]) -> bool {
    let Ok((samples, _sample_rate)) = ah_voice::AudioRecorder::decode_wav(wav_data) else {
        return true;
    };
    if samples.len() < 800 {
        return true;
    }
    let peak = samples.iter().fold(0.0_f32, |peak, sample| peak.max(sample.abs()));
    peak < 0.003
}

fn write_capture_file(kind: &str, wav_data: &[u8]) -> anyhow::Result<PathBuf> {
    let dir = audio_capture_dir();
    fs::create_dir_all(&dir)
        .with_context(|| format!("creating audio capture directory {}", dir.display()))?;
    let timestamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis();
    let path = dir.join(format!("{kind}-{}-{timestamp}.wav", std::process::id()));
    fs::write(&path, wav_data)
        .with_context(|| format!("writing {kind} capture {}", path.display()))?;
    Ok(path)
}

fn audio_capture_dir() -> PathBuf {
    dirs::cache_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("agent-harbor")
        .join("voice-captures")
}

pub fn always_on_memory_reservation_bytes(config: &VoiceDesktopConfig) -> usize {
    if !config.always_on_enabled {
        return 0;
    }
    let rolling_secs = config
        .silence_timeout
        .saturating_add(Duration::from_secs(2))
        .min(config.max_capture_duration)
        .as_secs_f64();
    (rolling_secs * 16_000.0 * std::mem::size_of::<f32>() as f64).ceil() as usize
}

pub fn parse_bool(flag: &str, value: &str) -> anyhow::Result<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Ok(true),
        "0" | "false" | "no" | "off" => Ok(false),
        _ => Err(anyhow!("{flag} must be true or false")),
    }
}

pub fn parse_millis(flag: &str, value: &str) -> anyhow::Result<Duration> {
    let millis = value
        .trim()
        .parse::<u64>()
        .with_context(|| format!("{flag} must be an integer number of milliseconds"))?;
    if millis == 0 {
        return Err(anyhow!("{flag} must be greater than zero"));
    }
    Ok(Duration::from_millis(millis))
}

pub fn parse_seconds(flag: &str, value: &str) -> anyhow::Result<Duration> {
    let seconds = value
        .trim()
        .parse::<u64>()
        .with_context(|| format!("{flag} must be an integer number of seconds"))?;
    if seconds == 0 {
        return Err(anyhow!("{flag} must be greater than zero"));
    }
    Ok(Duration::from_secs(seconds))
}

pub fn parse_audio_device_selection(
    flag: &str,
    value: &str,
) -> anyhow::Result<AudioDeviceSelection> {
    value
        .parse::<AudioDeviceSelection>()
        .with_context(|| format!("{flag} must be default, id:<device-id>, or name:<device-name>"))
}

fn validate_non_empty(label: &str, value: &str) -> anyhow::Result<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(anyhow!("{label} must not be empty"));
    }
    Ok(trimmed.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop_automation::DesktopAutomation;
    use crate::voice_confirm::tests::{AutomationSwitch, Screen, Shown};
    use crate::voice_confirm::{
        AnswerOutcome, AnswerRoute, ConfirmViewWindow, PendingReadBacks, Presentation, ReadBack,
    };
    use std::collections::VecDeque;
    use std::fs::{self, File};
    use std::io::Write;
    use std::process::ExitStatus;
    use std::sync::atomic::AtomicUsize;
    use std::sync::{Condvar, Mutex};

    struct RecordingAudioCapture {
        wav_data: Vec<u8>,
        error: Option<String>,
        selections: Mutex<Vec<AudioDeviceSelection>>,
        calls: AtomicUsize,
        block_until_stop: bool,
        /// After this many utterances the capture blocks until stopped.
        block_after_calls: Option<usize>,
    }

    impl RecordingAudioCapture {
        fn new(wav_data: Vec<u8>) -> Self {
            Self {
                wav_data,
                error: None,
                selections: Mutex::new(Vec::new()),
                calls: AtomicUsize::new(0),
                block_until_stop: false,
                block_after_calls: None,
            }
        }

        fn failing(message: &str) -> Self {
            Self {
                wav_data: Vec::new(),
                error: Some(message.to_owned()),
                selections: Mutex::new(Vec::new()),
                calls: AtomicUsize::new(0),
                block_until_stop: false,
                block_after_calls: None,
            }
        }

        fn block_until_stop(mut self) -> Self {
            self.block_until_stop = true;
            self
        }

        fn block_after_first_call(self) -> Self {
            self.block_after_calls(1)
        }

        fn block_after_calls(mut self, calls: usize) -> Self {
            self.block_after_calls = Some(calls);
            self
        }

        fn blocks_on_call(&self, call: usize) -> bool {
            self.block_after_calls.is_some_and(|calls| call >= calls)
        }

        fn calls(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }

        fn selections(&self) -> Vec<AudioDeviceSelection> {
            self.selections.lock().expect("selections lock").clone()
        }
    }

    impl DesktopAudioCapture for RecordingAudioCapture {
        fn record_until_stopped(
            &self,
            selection: &AudioDeviceSelection,
            _max_duration: Duration,
            stop_requested: &(dyn Fn() -> bool + Send + Sync),
        ) -> anyhow::Result<Vec<u8>> {
            self.selections.lock().expect("selections lock").push(selection.clone());
            let call = self.calls.fetch_add(1, Ordering::SeqCst);
            if self.block_until_stop || self.blocks_on_call(call) {
                while !stop_requested() {
                    thread::sleep(Duration::from_millis(5));
                }
            }
            if let Some(error) = &self.error {
                return Err(anyhow!(error.clone()));
            }
            if self.blocks_on_call(call) {
                return ah_voice::AudioRecorder::encode_wav(&[], 16_000).map_err(Into::into);
            }
            Ok(self.wav_data.clone())
        }

        fn record_vad_segment_until_stopped(
            &self,
            selection: &AudioDeviceSelection,
            _vad_options: VadOptions,
            stop_requested: &(dyn Fn() -> bool + Send + Sync),
        ) -> anyhow::Result<Option<Vec<u8>>> {
            self.selections.lock().expect("selections lock").push(selection.clone());
            let call = self.calls.fetch_add(1, Ordering::SeqCst);
            if self.block_until_stop || self.blocks_on_call(call) {
                while !stop_requested() {
                    thread::sleep(Duration::from_millis(5));
                }
            }
            if let Some(error) = &self.error {
                return Err(anyhow!(error.clone()));
            }
            if self.block_until_stop || self.blocks_on_call(call) {
                return Ok(None);
            }
            if wav_data_is_effectively_empty_or_silent(&self.wav_data) {
                return Ok(None);
            }
            Ok(Some(self.wav_data.clone()))
        }
    }

    /// A stand-in for the `ah` CLI in the controller tests: it records the
    /// clips it was asked to transcribe and the confirmed commands it was
    /// asked to create. Each transcription answers the next queued
    /// transcript, then `DICTATED_TEXT`.
    struct RecordingCommandRunner {
        calls: Mutex<Vec<(PathBuf, Option<String>)>>,
        created: Mutex<Vec<String>>,
        transcripts: Mutex<VecDeque<String>>,
        outcomes: Mutex<VecDeque<RunnerOutcome>>,
        default_outcome: RunnerOutcome,
    }

    #[derive(Clone)]
    enum RunnerOutcome {
        Exit(ExitStatus),
        CommandError(String),
    }

    impl Default for RecordingCommandRunner {
        fn default() -> Self {
            Self::with_transcripts(Vec::<String>::new())
        }
    }

    impl RecordingCommandRunner {
        fn failing() -> Self {
            Self {
                default_outcome: RunnerOutcome::Exit(failure_status()),
                ..Self::default()
            }
        }

        fn with_outcomes(outcomes: impl IntoIterator<Item = RunnerOutcome>) -> Self {
            Self {
                outcomes: Mutex::new(outcomes.into_iter().collect()),
                ..Self::default()
            }
        }

        fn with_transcripts(transcripts: impl IntoIterator<Item = impl Into<String>>) -> Self {
            Self {
                calls: Mutex::new(Vec::new()),
                created: Mutex::new(Vec::new()),
                transcripts: Mutex::new(transcripts.into_iter().map(Into::into).collect()),
                outcomes: Mutex::new(VecDeque::new()),
                default_outcome: RunnerOutcome::Exit(success_status()),
            }
        }

        fn calls(&self) -> Vec<(PathBuf, Option<String>)> {
            self.calls.lock().expect("runner calls lock").clone()
        }

        fn created(&self) -> Vec<String> {
            self.created.lock().expect("runner created lock").clone()
        }

        fn record_call(&self, wav_path: &Path) -> anyhow::Result<ExitStatus> {
            assert!(
                wav_path.exists(),
                "runner invoked after capture artifact was removed: {}",
                wav_path.display()
            );
            self.calls
                .lock()
                .expect("runner calls lock")
                .push((wav_path.to_path_buf(), None));
            match self
                .outcomes
                .lock()
                .expect("runner outcomes lock")
                .pop_front()
                .unwrap_or_else(|| self.default_outcome.clone())
            {
                RunnerOutcome::Exit(status) => Ok(status),
                RunnerOutcome::CommandError(message) => Err(anyhow!(message)),
            }
        }
    }

    const DICTATED_TEXT: &str = "refactor the launcher";

    impl AudioCommandRunner for RecordingCommandRunner {
        fn transcribe_voice_prompt_file(&self, wav_path: &Path) -> anyhow::Result<String> {
            let status = self.record_call(wav_path)?;
            if !status.success() {
                return Err(anyhow!("transcription exited with {status}"));
            }
            let queued = self.transcripts.lock().expect("runner transcripts lock").pop_front();
            Ok(queued.unwrap_or_else(|| DICTATED_TEXT.to_owned()))
        }

        fn create_confirmed_task(
            &self,
            commit: ConfirmedAmbientCommit,
        ) -> anyhow::Result<ExitStatus> {
            self.created
                .lock()
                .expect("runner created lock")
                .push(commit.into_command_text());
            Ok(success_status())
        }
    }

    /// A clock for the surface's deadline that reads real time on every
    /// platform (Windows has no boot clock).
    fn real_clock() -> Arc<dyn Fn() -> Option<Duration> + Send + Sync> {
        let started = std::time::Instant::now();
        Arc::new(move || Some(started.elapsed()))
    }

    /// The real confirm surface with the screen faked: every read-back it
    /// shows arrives on the returned channel, with the route its input
    /// handlers answer through; automation is off until the test switches
    /// it on.
    fn surface_with_screen(
        ttl: Duration,
    ) -> (
        Arc<ReadBackSurface>,
        mpsc::Receiver<Shown>,
        AutomationSwitch,
    ) {
        let automation = AutomationSwitch::default();
        let (shown_tx, shown) = mpsc::channel();
        let surface = ReadBackSurface::with_presenter(
            Arc::new(PendingReadBacks::new(real_clock())),
            Arc::new(Screen(shown_tx)),
            ttl,
            automation.probe(),
        );
        (Arc::new(surface), shown, automation)
    }

    fn next_shown(shown: &mpsc::Receiver<Shown>) -> Shown {
        // A backstop, not a budget: see `wait_until`.
        shown.recv_timeout(Duration::from_secs(30)).expect("a read-back is shown")
    }

    /// A person who clicks "Run task" in a native Wayland confirm view the
    /// moment a read-back is shown. Only tests can plug a presenter in
    /// (`with_presenter` is `cfg(test)`), and even this one answers only
    /// through the route, which attests the click.
    struct ClickingPerson;

    impl ReadBackPresenter for ClickingPerson {
        fn present(
            &self,
            read_back: &ReadBack,
            route: AnswerRoute,
        ) -> anyhow::Result<Presentation> {
            let window = ConfirmViewWindow::native_wayland_for_test();
            let press = route.press_started();
            match route.run_from_view(&read_back.nonce, press, window) {
                AnswerOutcome::Taken => Ok(Presentation::Shown {
                    close: Box::new(|| {}),
                    note: Box::new(|_| {}),
                }),
                other => Err(anyhow!("the click was not taken: {other:?}")),
            }
        }
    }

    fn confirming_surface() -> Arc<ReadBackSurface> {
        Arc::new(ReadBackSurface::with_presenter(
            Arc::new(PendingReadBacks::new(real_clock())),
            Arc::new(ClickingPerson),
            Duration::from_secs(30),
            Arc::new(|| DesktopAutomation::Inactive),
        ))
    }

    /// A stand-in `ah` CLI for the always-on tests, run by the real
    /// `AhCliAudioCommandRunner` across a real process boundary. It plays the
    /// shared voice pipeline: with `--print-voice-prompt` it prints the next
    /// of `transcripts` (then the last one again) and creates nothing; any
    /// other invocation is a task creation. Each invocation's arguments are
    /// appended to a log, one line per invocation, tab-separated.
    #[cfg(unix)]
    struct StubAh {
        _dir: tempfile::TempDir,
        bin: PathBuf,
        log: PathBuf,
    }

    #[cfg(unix)]
    impl StubAh {
        fn with_transcripts(transcripts: &[&str]) -> Self {
            use std::os::unix::fs::PermissionsExt;

            const SCRIPT: &str = "#!/bin/sh
n=$(grep -c -e '--print-voice-prompt' '@LOG@' 2>/dev/null)
for arg in \"$@\"; do printf '%s\\t' \"$arg\"; done >> '@LOG@'
printf '\\n' >> '@LOG@'
case \" $* \" in *' --print-voice-prompt '*)
  if [ -f \"@DIR@/transcript.${n:-0}\" ]; then cat \"@DIR@/transcript.${n:-0}\";
  else cat '@DIR@/transcript.last'; fi ;;
esac
";
            let dir = tempfile::tempdir().expect("stub ah directory");
            let bin = dir.path().join("ah");
            let log = dir.path().join("invocations.log");
            for (index, transcript) in transcripts.iter().enumerate() {
                fs::write(dir.path().join(format!("transcript.{index}")), transcript)
                    .expect("write a stub transcript");
            }
            let last = transcripts.last().copied().unwrap_or_default();
            fs::write(dir.path().join("transcript.last"), last).expect("write a stub transcript");
            let script = SCRIPT
                .replace("@LOG@", &log.display().to_string())
                .replace("@DIR@", &dir.path().display().to_string());
            fs::write(&bin, script).expect("write stub ah");
            fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).expect("chmod stub ah");
            Self {
                _dir: dir,
                bin,
                log,
            }
        }

        fn runner(&self) -> Arc<dyn AudioCommandRunner> {
            Arc::new(AhCliAudioCommandRunner::with_ah_bin(self.bin.clone()))
        }

        fn invocations(&self) -> Vec<Vec<String>> {
            let log = fs::read_to_string(&self.log).unwrap_or_default();
            log.lines()
                .map(|line| {
                    let line = line.strip_suffix('\t').unwrap_or(line);
                    line.split('\t').map(str::to_owned).collect()
                })
                .collect()
        }

        /// The invocations that create a task: those not transcribing.
        fn task_creations(&self) -> Vec<Vec<String>> {
            let transcribes = |argv: &Vec<String>| argv.iter().any(|a| a == "--print-voice-prompt");
            self.invocations().into_iter().filter(|argv| !transcribes(argv)).collect()
        }
    }

    fn not_started_because(events: &[AudioEntryEvent], why: &str) -> bool {
        events.iter().any(
            |event| matches!(event, AudioEntryEvent::NotStarted { reason } if reason.contains(why)),
        )
    }

    struct TestLog {
        file: File,
        path: PathBuf,
    }

    impl TestLog {
        fn new(test_name: &str) -> Self {
            let dir = std::env::temp_dir().join("agent-harbor-test-logs/ah-background-audio");
            fs::create_dir_all(&dir).expect("create Tier-1 audio test log directory");
            let timestamp =
                SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
            let path = dir.join(format!("{test_name}-{timestamp}.log"));
            let mut file = File::create(&path).expect("create Tier-1 audio test log");
            writeln!(file, "test={test_name}").expect("write Tier-1 audio test log header");
            Self { file, path }
        }

        fn write(&mut self, message: impl AsRef<str>) {
            writeln!(self.file, "{}", message.as_ref()).expect("write Tier-1 audio test log");
        }
    }

    impl Drop for TestLog {
        fn drop(&mut self) {
            if std::thread::panicking() {
                let size = self.file.metadata().map(|metadata| metadata.len()).unwrap_or(0);
                let _ = writeln!(
                    std::io::stderr(),
                    "test log: {} ({size} bytes)",
                    self.path.display()
                );
            }
        }
    }

    #[derive(Default)]
    struct HandoffGate {
        reached: (Mutex<bool>, Condvar),
        proceed: (Mutex<bool>, Condvar),
    }

    impl HandoffGate {
        fn pause_at_handoff(&self) {
            let (reached_lock, reached_cvar) = &self.reached;
            *reached_lock.lock().expect("handoff reached mutex") = true;
            reached_cvar.notify_all();

            let (proceed_lock, proceed_cvar) = &self.proceed;
            let deadline = std::time::Instant::now() + Duration::from_secs(2);
            let mut proceed = proceed_lock.lock().expect("handoff proceed mutex");
            while !*proceed {
                let now = std::time::Instant::now();
                assert!(now < deadline, "timed out waiting to resume handoff");
                let (next_proceed, _) = proceed_cvar
                    .wait_timeout(
                        proceed,
                        deadline.saturating_duration_since(now).min(Duration::from_millis(50)),
                    )
                    .expect("handoff proceed condvar");
                proceed = next_proceed;
            }
        }

        fn wait_until_reached(&self) {
            let (reached_lock, reached_cvar) = &self.reached;
            // A backstop, not a budget: see `wait_until`.
            let deadline = std::time::Instant::now() + Duration::from_secs(30);
            let mut reached = reached_lock.lock().expect("handoff reached mutex");
            while !*reached {
                let now = std::time::Instant::now();
                assert!(now < deadline, "timed out waiting for handoff pause");
                let (next_reached, _) = reached_cvar
                    .wait_timeout(
                        reached,
                        deadline.saturating_duration_since(now).min(Duration::from_millis(50)),
                    )
                    .expect("handoff reached condvar");
                reached = next_reached;
            }
        }

        fn resume(&self) {
            let (proceed_lock, proceed_cvar) = &self.proceed;
            *proceed_lock.lock().expect("handoff proceed mutex") = true;
            proceed_cvar.notify_all();
        }
    }

    fn audible_wav() -> Vec<u8> {
        ah_voice::AudioRecorder::encode_wav(&vec![0.02; 16_000], 16_000).expect("audible wav")
    }

    fn empty_wav() -> Vec<u8> {
        ah_voice::AudioRecorder::encode_wav(&[], 16_000).expect("empty wav")
    }

    fn test_voice_config(always_on_enabled: bool) -> VoiceDesktopConfig {
        VoiceDesktopConfig {
            always_on_enabled,
            max_capture_duration: Duration::from_secs(1),
            save_audio: false,
            ..VoiceDesktopConfig::default()
        }
    }

    fn wait_for_event(
        rx: &mpsc::Receiver<AudioEntryEvent>,
        label: &str,
        mut matches: impl FnMut(&AudioEntryEvent) -> bool,
    ) -> Vec<AudioEntryEvent> {
        // A backstop, not a budget: see `wait_until`.
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        let mut events = Vec::new();
        loop {
            let now = std::time::Instant::now();
            assert!(
                now < deadline,
                "timed out waiting for {label}; events={events:?}"
            );
            match rx.recv_timeout(
                deadline.saturating_duration_since(now).min(Duration::from_millis(50)),
            ) {
                Ok(event) => {
                    let matched = matches(&event);
                    events.push(event);
                    if matched {
                        return events;
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    panic!(
                        "audio event channel disconnected while waiting for {label}; events={events:?}"
                    )
                }
            }
        }
    }

    fn wait_for_state(
        rx: &mpsc::Receiver<AudioEntryEvent>,
        state: TrayAudioState,
    ) -> Vec<AudioEntryEvent> {
        wait_for_event(
            rx,
            state.label(),
            |event| matches!(event, AudioEntryEvent::State(actual) if *actual == state),
        )
    }

    fn drain_events(
        rx: &mpsc::Receiver<AudioEntryEvent>,
        duration: Duration,
    ) -> Vec<AudioEntryEvent> {
        let deadline = std::time::Instant::now() + duration;
        let mut events = Vec::new();
        loop {
            let now = std::time::Instant::now();
            if now >= deadline {
                return events;
            }
            match rx.recv_timeout(
                deadline.saturating_duration_since(now).min(Duration::from_millis(10)),
            ) {
                Ok(event) => events.push(event),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => return events,
            }
        }
    }

    fn states(events: &[AudioEntryEvent]) -> Vec<TrayAudioState> {
        events
            .iter()
            .filter_map(|event| match event {
                AudioEntryEvent::State(state) => Some(*state),
                _ => None,
            })
            .collect()
    }

    fn wait_until(label: &str, mut done: impl FnMut() -> bool) {
        // A backstop, so a broken case fails instead of hanging -- not a budget. Tests
        // that mean to bound a duration assert on it themselves.
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while std::time::Instant::now() < deadline {
            if done() {
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("timed out waiting for {label}");
    }

    #[cfg(unix)]
    fn success_status() -> ExitStatus {
        use std::os::unix::process::ExitStatusExt;
        ExitStatus::from_raw(0)
    }

    #[cfg(unix)]
    fn failure_status() -> ExitStatus {
        use std::os::unix::process::ExitStatusExt;
        ExitStatus::from_raw(1 << 8)
    }

    #[cfg(windows)]
    fn success_status() -> ExitStatus {
        use std::os::windows::process::ExitStatusExt;
        ExitStatus::from_raw(0)
    }

    #[cfg(windows)]
    fn failure_status() -> ExitStatus {
        use std::os::windows::process::ExitStatusExt;
        ExitStatus::from_raw(1)
    }

    #[test]
    fn silent_audio_detection_rejects_empty_short_and_quiet_wav() {
        let empty = ah_voice::AudioRecorder::encode_wav(&[], 16_000).expect("empty wav");
        assert!(wav_data_is_effectively_empty_or_silent(&empty));

        let quiet =
            ah_voice::AudioRecorder::encode_wav(&vec![0.0; 16_000], 16_000).expect("quiet wav");
        assert!(wav_data_is_effectively_empty_or_silent(&quiet));

        let audible =
            ah_voice::AudioRecorder::encode_wav(&vec![0.02; 16_000], 16_000).expect("audible wav");
        assert!(!wav_data_is_effectively_empty_or_silent(&audible));
    }

    #[test]
    fn always_on_memory_reservation_is_zero_unless_enabled() {
        let disabled = VoiceDesktopConfig::default();
        assert_eq!(always_on_memory_reservation_bytes(&disabled), 0);

        let enabled = VoiceDesktopConfig {
            always_on_enabled: true,
            silence_timeout: Duration::from_secs(2),
            max_capture_duration: Duration::from_secs(120),
            ..VoiceDesktopConfig::default()
        };
        assert_eq!(
            always_on_memory_reservation_bytes(&enabled),
            4 * 16_000 * std::mem::size_of::<f32>()
        );
    }

    #[test]
    fn vad_bounded_capture_closes_on_silence_before_max_and_preserves_utterance_audio() {
        let mut log = TestLog::new(
            "vad_bounded_capture_closes_on_silence_before_max_and_preserves_utterance_audio",
        );
        let wav = vad_bounded_wav_from_sample_chunks(
            1_000,
            VadOptions {
                threshold: 0.10,
                min_speech_ms: 1,
                pre_roll_ms: 0,
                post_roll_ms: 0,
                silence_timeout_ms: 40,
                max_segment_ms: 1_000,
            },
            [vec![0.0; 50], vec![0.2; 120], vec![0.0; 40], vec![0.2; 120]],
        )
        .expect("VAD-bounded helper succeeds")
        .expect("speech segment closes");
        let (samples, sample_rate) = ah_voice::AudioRecorder::decode_wav(&wav).expect("decode wav");
        log.write(format!(
            "sample_rate={sample_rate} samples={} peak={:?}",
            samples.len(),
            samples.iter().fold(0.0_f32, |peak, sample| peak.max(sample.abs()))
        ));

        assert_eq!(sample_rate, 1_000);
        assert_eq!(samples.len(), 120, "log={}", log.path.display());
        assert!(samples.iter().all(|sample| sample.abs() > 0.10));
    }

    #[test]
    fn vad_bounded_capture_closes_continuous_speech_at_max_duration() {
        let mut log = TestLog::new("vad_bounded_capture_closes_continuous_speech_at_max_duration");
        let wav = vad_bounded_wav_from_sample_chunks(
            1_000,
            VadOptions {
                threshold: 0.10,
                min_speech_ms: 1,
                pre_roll_ms: 0,
                post_roll_ms: 0,
                silence_timeout_ms: 500,
                max_segment_ms: 75,
            },
            [vec![0.2; 160]],
        )
        .expect("VAD-bounded helper succeeds")
        .expect("speech segment closes at max duration");
        let (samples, sample_rate) = ah_voice::AudioRecorder::decode_wav(&wav).expect("decode wav");
        log.write(format!(
            "sample_rate={sample_rate} samples={}",
            samples.len()
        ));

        assert_eq!(sample_rate, 1_000);
        assert_eq!(samples.len(), 75, "log={}", log.path.display());
    }

    #[test]
    fn voice_desktop_config_defaults_to_default_microphone() {
        assert_eq!(
            VoiceDesktopConfig::default().microphone_device,
            AudioDeviceSelection::Default
        );
    }

    #[test]
    fn voice_desktop_config_parses_microphone_env_override() {
        let config = VoiceDesktopConfig::from_env_values(|key| {
            (key == VOICE_MICROPHONE_DEVICE_ENV_VAR).then(|| "name:Desk Microphone".to_string())
        })
        .expect("parse env microphone device");

        assert_eq!(
            config.microphone_device,
            AudioDeviceSelection::Name("Desk Microphone".to_string())
        );
    }

    #[test]
    fn voice_desktop_config_rejects_invalid_microphone_env_override() {
        let err = VoiceDesktopConfig::from_env_values(|key| {
            (key == VOICE_MICROPHONE_DEVICE_ENV_VAR).then(|| "Desk Microphone".to_string())
        })
        .expect_err("ambiguous microphone device selection should be rejected");

        assert!(err.to_string().contains(VOICE_MICROPHONE_DEVICE_ENV_VAR));
    }

    #[test]
    fn controller_press_release_dictates_audible_capture_into_transcript() {
        let mut log =
            TestLog::new("controller_press_release_dictates_audible_capture_into_transcript");
        let capture = Arc::new(RecordingAudioCapture::new(audible_wav()).block_until_stop());
        let runner = Arc::new(RecordingCommandRunner::default());
        let (event_tx, event_rx) = mpsc::channel();
        let controller = AudioEntryController::spawn_with_capture(
            test_voice_config(false),
            event_tx,
            runner.clone(),
            capture.clone(),
        );

        controller.send(AudioEntryCommand::HoldToTalkPressed);
        let mut events = wait_for_state(&event_rx, TrayAudioState::Capturing);
        assert_eq!(runner.calls().len(), 0);
        assert!(matches!(
            events.first(),
            Some(AudioEntryEvent::DictationStarted)
        ));
        log.write(format!("after_press_events={events:?}"));

        controller.send(AudioEntryCommand::HoldToTalkReleased);
        events.extend(wait_for_state(&event_rx, TrayAudioState::Idle));
        log.write(format!("after_release_events={events:?}"));

        assert_eq!(
            states(&events),
            vec![
                TrayAudioState::Capturing,
                TrayAudioState::Processing,
                TrayAudioState::Idle,
            ]
        );
        assert!(events.iter().any(|event| matches!(
            event,
            AudioEntryEvent::Transcript { text } if text == DICTATED_TEXT
        )));
        assert!(!events.iter().any(|event| matches!(event, AudioEntryEvent::Sent { .. })));
        assert_eq!(capture.calls(), 1);
        let calls = runner.calls();
        assert_eq!(calls.len(), 1);
        let dictated_path = calls[0].0.clone();
        wait_until("dictated capture artifact discard", || {
            !dictated_path.exists()
        });
    }

    #[test]
    fn controller_duplicate_press_reports_active_error_without_second_capture() {
        let mut log =
            TestLog::new("controller_duplicate_press_reports_active_error_without_second_capture");
        let capture = Arc::new(RecordingAudioCapture::new(audible_wav()).block_until_stop());
        let runner = Arc::new(RecordingCommandRunner::default());
        let (event_tx, event_rx) = mpsc::channel();
        let controller = AudioEntryController::spawn_with_capture(
            test_voice_config(false),
            event_tx,
            runner.clone(),
            capture.clone(),
        );

        controller.send(AudioEntryCommand::HoldToTalkPressed);
        let mut events = wait_for_state(&event_rx, TrayAudioState::Capturing);
        controller.send(AudioEntryCommand::HoldToTalkPressed);
        events.extend(wait_for_event(&event_rx, "duplicate active error", |event| {
            matches!(event, AudioEntryEvent::Error(error) if error == "audio capture is already active")
        }));
        log.write(format!("duplicate_events={events:?}"));

        controller.send(AudioEntryCommand::HoldToTalkCancelled);
        events.extend(wait_for_state(&event_rx, TrayAudioState::Cancelled));
        assert_eq!(capture.calls(), 1);
        assert_eq!(runner.calls().len(), 0);
    }

    #[test]
    fn controller_cancel_stops_capture_without_manager_send() {
        let mut log = TestLog::new("controller_cancel_stops_capture_without_manager_send");
        let capture = Arc::new(RecordingAudioCapture::new(audible_wav()).block_until_stop());
        let runner = Arc::new(RecordingCommandRunner::default());
        let (event_tx, event_rx) = mpsc::channel();
        let controller = AudioEntryController::spawn_with_capture(
            test_voice_config(false),
            event_tx,
            runner.clone(),
            capture.clone(),
        );

        controller.send(AudioEntryCommand::HoldToTalkPressed);
        let mut events = wait_for_state(&event_rx, TrayAudioState::Capturing);
        controller.send(AudioEntryCommand::HoldToTalkCancelled);
        events.extend(wait_for_state(&event_rx, TrayAudioState::Cancelled));
        events.extend(drain_events(&event_rx, Duration::from_millis(50)));
        log.write(format!("cancel_events={events:?}"));

        assert_eq!(
            states(&events),
            vec![TrayAudioState::Capturing, TrayAudioState::Cancelled]
        );
        assert_eq!(capture.calls(), 1);
        assert_eq!(runner.calls().len(), 0);
        assert!(!events.iter().any(|event| {
            matches!(
                event,
                AudioEntryEvent::State(
                    TrayAudioState::Processing
                        | TrayAudioState::Transmitting
                        | TrayAudioState::Sent
                ) | AudioEntryEvent::Sent { .. }
            )
        }));
    }

    #[test]
    fn controller_cancel_after_backend_returns_prevents_handoff() {
        let mut log = TestLog::new("controller_cancel_after_backend_returns_prevents_handoff");
        let capture = Arc::new(RecordingAudioCapture::new(audible_wav()).block_until_stop());
        let runner = Arc::new(RecordingCommandRunner::default());
        let gate = Arc::new(HandoffGate::default());
        let before_handoff: BeforeHandoffHook = {
            let gate = Arc::clone(&gate);
            Arc::new(move || gate.pause_at_handoff())
        };
        let (event_tx, event_rx) = mpsc::channel();
        let controller = AudioEntryController::spawn_with_capture_and_hook(
            test_voice_config(false),
            event_tx,
            runner.clone(),
            Arc::new(ReadBackSurface::refusing()),
            capture.clone(),
            Some(before_handoff),
        );

        controller.send(AudioEntryCommand::HoldToTalkPressed);
        let mut events = wait_for_state(&event_rx, TrayAudioState::Capturing);
        controller.send(AudioEntryCommand::HoldToTalkReleased);
        gate.wait_until_reached();
        controller.send(AudioEntryCommand::HoldToTalkCancelled);
        gate.resume();
        events.extend(drain_events(&event_rx, Duration::from_millis(100)));
        log.write(format!("post_backend_cancel_events={events:?}"));

        assert_eq!(capture.calls(), 1);
        assert_eq!(runner.calls().len(), 0);
        assert!(!events.iter().any(|event| {
            matches!(
                event,
                AudioEntryEvent::State(TrayAudioState::Transmitting | TrayAudioState::Sent)
                    | AudioEntryEvent::Sent { .. }
            )
        }));
    }

    #[test]
    fn controller_empty_capture_cancelled_without_manager_send() {
        let mut log = TestLog::new("controller_empty_capture_cancelled_without_manager_send");
        let capture = Arc::new(RecordingAudioCapture::new(empty_wav()).block_until_stop());
        let runner = Arc::new(RecordingCommandRunner::default());
        let (event_tx, event_rx) = mpsc::channel();
        let controller = AudioEntryController::spawn_with_capture(
            test_voice_config(false),
            event_tx,
            runner.clone(),
            capture.clone(),
        );

        controller.send(AudioEntryCommand::HoldToTalkPressed);
        let mut events = wait_for_state(&event_rx, TrayAudioState::Capturing);
        controller.send(AudioEntryCommand::HoldToTalkReleased);
        events.extend(wait_for_state(&event_rx, TrayAudioState::Cancelled));
        events.extend(wait_for_event(&event_rx, "empty capture error", |event| {
            matches!(event, AudioEntryEvent::Error(error) if error == "audio capture was empty or silent")
        }));
        log.write(format!("empty_capture_events={events:?}"));

        assert_eq!(capture.calls(), 1);
        assert_eq!(runner.calls().len(), 0);
        assert_eq!(
            states(&events),
            vec![TrayAudioState::Capturing, TrayAudioState::Cancelled]
        );
        assert!(!events.iter().any(|event| matches!(event, AudioEntryEvent::Sent { .. })));
    }

    #[test]
    fn controller_microphone_denied_reports_failed_without_runner_or_artifact() {
        let mut log =
            TestLog::new("controller_microphone_denied_reports_failed_without_runner_or_artifact");
        let capture = Arc::new(RecordingAudioCapture::failing(
            "microphone permission denied by desktop portal",
        ));
        let runner = Arc::new(RecordingCommandRunner::default());
        let (event_tx, event_rx) = mpsc::channel();
        let controller = AudioEntryController::spawn_with_capture(
            test_voice_config(false),
            event_tx,
            runner.clone(),
            capture.clone(),
        );

        controller.send(AudioEntryCommand::HoldToTalkPressed);
        let mut events = wait_for_state(&event_rx, TrayAudioState::Failed);
        events.extend(wait_for_event(&event_rx, "microphone denied error", |event| {
            matches!(event, AudioEntryEvent::Error(error) if error.contains("microphone permission denied"))
        }));
        controller.send(AudioEntryCommand::HoldToTalkReleased);
        log.write(format!("error_events={events:?}"));

        assert_eq!(
            states(&events),
            vec![TrayAudioState::Capturing, TrayAudioState::Failed]
        );
        assert_eq!(capture.calls(), 1);
        assert_eq!(runner.calls().len(), 0);
        assert!(!events.iter().any(|event| matches!(event, AudioEntryEvent::Sent { .. })));
    }

    #[test]
    fn controller_transcription_failure_retains_failed_artifact_and_next_retry_discards_success() {
        let mut log = TestLog::new(
            "controller_transcription_failure_retains_failed_artifact_and_next_retry_discards_success",
        );
        let capture = Arc::new(RecordingAudioCapture::new(audible_wav()).block_until_stop());
        let runner = Arc::new(RecordingCommandRunner::with_outcomes([
            RunnerOutcome::CommandError("Whisper model not available".to_owned()),
            RunnerOutcome::Exit(success_status()),
        ]));
        let (event_tx, event_rx) = mpsc::channel();
        let controller = AudioEntryController::spawn_with_capture(
            test_voice_config(false),
            event_tx,
            runner.clone(),
            capture.clone(),
        );

        controller.send(AudioEntryCommand::HoldToTalkPressed);
        let mut events = wait_for_state(&event_rx, TrayAudioState::Capturing);
        controller.send(AudioEntryCommand::HoldToTalkReleased);
        events.extend(wait_for_state(&event_rx, TrayAudioState::Failed));
        events.extend(wait_for_event(&event_rx, "transcription failure", |event| {
            matches!(event, AudioEntryEvent::Error(error) if error.contains("Whisper model"))
        }));
        let first_artifact = runner
            .calls()
            .first()
            .map(|(path, _)| path.clone())
            .expect("failed transcription attempt calls runner with artifact");
        assert!(
            first_artifact.exists(),
            "failed transcription artifact must remain retryable at {}",
            first_artifact.display()
        );

        controller.send(AudioEntryCommand::HoldToTalkPressed);
        events.extend(wait_for_state(&event_rx, TrayAudioState::Capturing));
        controller.send(AudioEntryCommand::HoldToTalkReleased);
        events.extend(wait_for_state(&event_rx, TrayAudioState::Idle));
        assert!(events.iter().any(|event| matches!(event, AudioEntryEvent::Transcript { .. })));
        log.write(format!("retry_events={events:?}"));

        let calls = runner.calls();
        assert_eq!(capture.calls(), 2);
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].1, None);
        assert_eq!(calls[1].1, None);
        assert!(calls[0].0.exists());
        wait_until("successful retry artifact discard", || !calls[1].0.exists());
        assert_eq!(
            states(&events),
            vec![
                TrayAudioState::Capturing,
                TrayAudioState::Processing,
                TrayAudioState::Failed,
                TrayAudioState::Capturing,
                TrayAudioState::Processing,
                TrayAudioState::Idle,
            ]
        );
    }

    #[test]
    fn controller_always_on_release_returns_to_listening_enabled() {
        let mut log = TestLog::new("controller_always_on_release_returns_to_listening_enabled");
        let capture = Arc::new(RecordingAudioCapture::new(audible_wav()).block_until_stop());
        let runner = Arc::new(RecordingCommandRunner::default());
        let (event_tx, event_rx) = mpsc::channel();
        let controller = AudioEntryController::spawn_with_capture(
            test_voice_config(true),
            event_tx,
            runner.clone(),
            capture.clone(),
        );

        let mut events = wait_for_state(&event_rx, TrayAudioState::ListeningEnabled);
        controller.send(AudioEntryCommand::HoldToTalkPressed);
        events.extend(wait_for_state(&event_rx, TrayAudioState::Capturing));
        controller.send(AudioEntryCommand::HoldToTalkReleased);
        events.extend(wait_for_state(&event_rx, TrayAudioState::Idle));
        events.extend(wait_for_state(&event_rx, TrayAudioState::ListeningEnabled));
        log.write(format!("always_on_release_events={events:?}"));

        assert_eq!(runner.calls().len(), 1);
        assert!(states(&events).ends_with(&[
            TrayAudioState::Processing,
            TrayAudioState::Idle,
            TrayAudioState::ListeningEnabled,
        ]));

        controller.send(AudioEntryCommand::StopAudioCapture);
        let _ = wait_for_state(&event_rx, TrayAudioState::Idle);
    }

    #[test]
    fn controller_always_on_cancel_returns_to_listening_enabled_without_runner() {
        let mut log =
            TestLog::new("controller_always_on_cancel_returns_to_listening_enabled_without_runner");
        let capture = Arc::new(RecordingAudioCapture::new(audible_wav()).block_until_stop());
        let runner = Arc::new(RecordingCommandRunner::default());
        let (event_tx, event_rx) = mpsc::channel();
        let controller = AudioEntryController::spawn_with_capture(
            test_voice_config(true),
            event_tx,
            runner.clone(),
            capture.clone(),
        );

        let mut events = wait_for_state(&event_rx, TrayAudioState::ListeningEnabled);
        controller.send(AudioEntryCommand::HoldToTalkPressed);
        events.extend(wait_for_state(&event_rx, TrayAudioState::Capturing));
        controller.send(AudioEntryCommand::HoldToTalkCancelled);
        events.extend(wait_for_state(&event_rx, TrayAudioState::Cancelled));
        events.extend(wait_for_state(&event_rx, TrayAudioState::ListeningEnabled));
        log.write(format!("always_on_cancel_events={events:?}"));

        assert!(states(&events).starts_with(&[TrayAudioState::ListeningEnabled]));
        assert!(states(&events).windows(3).any(|window| {
            window
                == [
                    TrayAudioState::Capturing,
                    TrayAudioState::Cancelled,
                    TrayAudioState::ListeningEnabled,
                ]
        }));
        assert_eq!(runner.calls().len(), 0);

        controller.send(AudioEntryCommand::StopAudioCapture);
        let _ = wait_for_state(&event_rx, TrayAudioState::Idle);
    }

    #[test]
    fn hold_to_talk_capture_uses_configured_microphone_device() {
        let wav_data =
            ah_voice::AudioRecorder::encode_wav(&vec![0.02; 16_000], 16_000).expect("audible wav");
        let capture = Arc::new(RecordingAudioCapture::new(wav_data));
        let runner = Arc::new(RecordingCommandRunner::default());
        let (event_tx, event_rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let config = VoiceDesktopConfig {
            microphone_device: AudioDeviceSelection::Id("fixture-mic".to_string()),
            save_audio: false,
            ..VoiceDesktopConfig::default()
        };

        let worker = spawn_hold_to_talk_capture_with_capture(
            config,
            stop,
            event_tx,
            runner.clone(),
            capture.clone(),
        );
        worker.join().expect("hold-to-talk worker joins");

        assert_eq!(
            capture.selections(),
            vec![AudioDeviceSelection::Id("fixture-mic".to_string())]
        );
        assert_eq!(runner.calls().len(), 1);
        assert!(
            event_rx
                .try_iter()
                .any(|event| matches!(event, AudioEntryEvent::Transcript { .. }))
        );
    }

    #[test]
    fn always_on_capture_uses_configured_microphone_device() {
        let wav_data =
            ah_voice::AudioRecorder::encode_wav(&vec![0.02; 16_000], 16_000).expect("audible wav");
        let capture = Arc::new(RecordingAudioCapture::new(wav_data).block_after_first_call());
        let transcript = format!("Harbor, please {DICTATED_TEXT}");
        let runner = Arc::new(RecordingCommandRunner::with_transcripts([transcript]));
        let (event_tx, event_rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let config = VoiceDesktopConfig {
            always_on_enabled: true,
            microphone_device: AudioDeviceSelection::Name("Fixture microphone".to_string()),
            save_audio: false,
            ..VoiceDesktopConfig::default()
        };

        let worker = spawn_always_on_listener_with_capture(
            config,
            stop.clone(),
            event_tx,
            runner.clone(),
            capture.clone(),
            confirming_surface(),
        );

        let _events = wait_for_state(&event_rx, TrayAudioState::Sent);
        stop.store(true, Ordering::SeqCst);
        worker.join().expect("always-on worker joins");

        assert_eq!(
            capture.selections().first(),
            Some(&AudioDeviceSelection::Name(
                "Fixture microphone".to_string()
            ))
        );
        assert_eq!(runner.created(), vec![DICTATED_TEXT.to_owned()]);
    }

    #[test]
    fn always_on_silent_capture_returns_to_listening_without_runner() {
        let mut log = TestLog::new("always_on_silent_capture_returns_to_listening_without_runner");
        let capture = Arc::new(RecordingAudioCapture::new(empty_wav()).block_after_first_call());
        let runner = Arc::new(RecordingCommandRunner::default());
        let (event_tx, event_rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let worker = spawn_always_on_listener_with_capture(
            test_voice_config(true),
            stop.clone(),
            event_tx,
            runner.clone(),
            capture.clone(),
            Arc::new(ReadBackSurface::refusing()),
        );

        let mut events = wait_for_state(&event_rx, TrayAudioState::ListeningEnabled);
        events.extend(wait_for_state(&event_rx, TrayAudioState::ListeningEnabled));
        stop.store(true, Ordering::SeqCst);
        worker.join().expect("always-on worker joins");
        log.write(format!("silent_always_on_events={events:?}"));

        assert!(capture.calls() >= 1);
        assert_eq!(runner.calls().len(), 0);
        assert!(states(&events).iter().all(|state| *state == TrayAudioState::ListeningEnabled));
    }

    /// Speech that does not open with the configured leader phrase is
    /// dropped: not read back, nothing created, its clip deleted even when
    /// recordings are kept.
    /// Falsifying mutation: build the leader from
    /// `LeaderPhraseConfig::default()` ("Harbor, please") instead of the
    /// configuration in `spawn_always_on_listener_with_capture` (a read-back
    /// is then shown).
    #[test]
    fn always_on_leader_rejection_uses_configured_phrase_and_returns_to_listening() {
        let mut log = TestLog::new(
            "always_on_leader_rejection_uses_configured_phrase_and_returns_to_listening",
        );
        let capture = Arc::new(RecordingAudioCapture::new(audible_wav()).block_after_first_call());
        let transcripts = ["Harbor, please run the tests"];
        let runner = Arc::new(RecordingCommandRunner::with_transcripts(transcripts));
        let (event_tx, event_rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let config = VoiceDesktopConfig {
            always_on_enabled: true,
            leader: "Jarvis".to_string(),
            leader_suffix: "please".to_string(),
            // Even when recordings are kept, speech that was not addressed
            // to Agent Harbor is not.
            save_audio: true,
            ..test_voice_config(true)
        };
        let (surface, shown, _automation) = surface_with_screen(Duration::from_secs(30));
        let worker = spawn_always_on_listener_with_capture(
            config,
            stop.clone(),
            event_tx,
            runner.clone(),
            capture,
            surface,
        );

        let mut events = wait_for_state(&event_rx, TrayAudioState::ListeningEnabled);
        events.extend(wait_for_state(&event_rx, TrayAudioState::Processing));
        events.extend(wait_for_state(&event_rx, TrayAudioState::ListeningEnabled));
        stop.store(true, Ordering::SeqCst);
        worker.join().expect("always-on worker joins");
        log.write(format!("leader_rejection_events={events:?}"));

        assert_eq!(runner.calls().len(), 1);
        assert!(
            !runner.calls()[0].0.exists(),
            "a rejected always-on capture must be deleted"
        );
        assert!(
            shown.try_recv().is_err(),
            "speech not addressed to us is not read back"
        );
        assert!(runner.created().is_empty());
        assert_eq!(
            states(&events),
            vec![
                TrayAudioState::ListeningEnabled,
                TrayAudioState::Processing,
                TrayAudioState::ListeningEnabled,
            ]
        );
    }

    #[test]
    fn always_on_switches_on_and_off_at_runtime() {
        let mut log = TestLog::new("always_on_switches_on_and_off_at_runtime");
        let capture = Arc::new(RecordingAudioCapture::new(audible_wav()).block_until_stop());
        let runner = Arc::new(RecordingCommandRunner::default());
        let (event_tx, event_rx) = mpsc::channel();
        let controller = AudioEntryController::spawn_with_capture(
            test_voice_config(false),
            event_tx,
            runner.clone(),
            capture.clone(),
        );

        controller.send(AudioEntryCommand::SetAlwaysOn(true));
        let mut events = wait_for_state(&event_rx, TrayAudioState::ListeningEnabled);
        controller.send(AudioEntryCommand::SetAlwaysOn(false));
        events.extend(wait_for_state(&event_rx, TrayAudioState::Idle));
        // Switching off twice is harmless; switching on again listens again.
        controller.send(AudioEntryCommand::SetAlwaysOn(false));
        controller.send(AudioEntryCommand::SetAlwaysOn(true));
        events.extend(wait_for_state(&event_rx, TrayAudioState::ListeningEnabled));
        log.write(format!("runtime_toggle_events={events:?}"));

        // `spawn_always_on_listener_with_capture` emits ListeningEnabled *before* it
        // calls the capture, so the count lags that event by a thread switch: wait for
        // it rather than sampling it the instant the event arrives. A contended runner
        // measured `left: 1, right: 2` here.
        wait_until("one listening session per switch-on", || {
            capture.calls() >= 2
        });
        assert_eq!(capture.calls(), 2, "one listening session per switch-on");
        assert_eq!(runner.calls().len(), 0);
        controller.send(AudioEntryCommand::StopAudioCapture);
        let _ = wait_for_state(&event_rx, TrayAudioState::Idle);
    }

    #[test]
    fn always_on_stop_exits_listener_promptly() {
        let mut log = TestLog::new("always_on_stop_exits_listener_promptly");
        let capture = Arc::new(RecordingAudioCapture::new(audible_wav()).block_until_stop());
        let runner = Arc::new(RecordingCommandRunner::default());
        let (event_tx, event_rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let worker = spawn_always_on_listener_with_capture(
            test_voice_config(true),
            stop.clone(),
            event_tx,
            runner.clone(),
            capture.clone(),
            Arc::new(ReadBackSurface::refusing()),
        );

        let events = wait_for_state(&event_rx, TrayAudioState::ListeningEnabled);
        let started = std::time::Instant::now();
        stop.store(true, Ordering::SeqCst);
        worker.join().expect("always-on worker joins");
        let elapsed = started.elapsed();
        log.write(format!("stop_events={events:?} elapsed={elapsed:?}"));

        assert!(
            elapsed < Duration::from_millis(500),
            "always-on listener did not stop promptly; elapsed={elapsed:?}, log={}",
            log.path.display()
        );
        assert_eq!(runner.calls().len(), 0);
        assert_eq!(capture.calls(), 1);
    }

    /// Spawn the always-on listener on `utterances` clips, heard by `runner`,
    /// read back on `surface`.
    fn listen(
        runner: Arc<dyn AudioCommandRunner>,
        utterances: usize,
        surface: Arc<ReadBackSurface>,
    ) -> (
        Arc<AtomicBool>,
        mpsc::Receiver<AudioEntryEvent>,
        thread::JoinHandle<()>,
    ) {
        let capture =
            Arc::new(RecordingAudioCapture::new(audible_wav()).block_after_calls(utterances));
        let (event_tx, event_rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let worker = spawn_always_on_listener_with_capture(
            test_voice_config(true),
            stop.clone(),
            event_tx,
            runner,
            capture,
            surface,
        );
        (stop, event_rx, worker)
    }

    #[cfg(unix)]
    fn argv(args: &[&str]) -> Vec<String> {
        args.iter().map(|arg| (*arg).to_owned()).collect()
    }

    #[cfg(unix)]
    fn flag_value<'a>(argv: &'a [String], flag: &str) -> Option<&'a str> {
        let at = argv.iter().position(|arg| arg == flag)?;
        argv.get(at + 1).map(String::as_str)
    }

    /// An always-on utterance that opens with the leader phrase creates
    /// nothing by itself. Through the real listener thread and the real `ah`
    /// runner (a stub `ah` across a process boundary), it is only
    /// transcribed (`--print-voice-prompt`, no `--voice-required-leader`)
    /// and read back; with nobody answering, it expires: no task-creating
    /// invocation, no clip left. Red at e7c6710207, where the listener ran
    /// `ah task create --voice-prompt-file <wav> --voice-required-leader
    /// <phrase>`, which created the task at once.
    /// Falsifying mutations: drop `--print-voice-prompt` from
    /// `transcription_args` (the stub then records a task creation), or in
    /// `ReadBackSurface::wait` return a run where it returns
    /// `Err(Refused::Expired)`.
    #[cfg(unix)]
    #[test]
    fn always_on_utterance_without_confirmation_creates_nothing() {
        let mut log = TestLog::new("always_on_utterance_without_confirmation_creates_nothing");
        let ah = StubAh::with_transcripts(&["Harbor, please run the tests"]);
        let (surface, shown, _automation) = surface_with_screen(Duration::from_millis(300));
        let (stop, event_rx, worker) = listen(ah.runner(), 1, surface);
        let read_back = next_shown(&shown);
        let while_shown = ah.task_creations();
        let mut events = wait_for_state(&event_rx, TrayAudioState::Cancelled);
        events.extend(wait_for_state(&event_rx, TrayAudioState::ListeningEnabled));
        stop.store(true, Ordering::SeqCst);
        worker.join().expect("always-on worker joins");
        let invocations = ah.invocations();
        log.write(format!("read_back={:?}", read_back.read_back));
        log.write(format!("events={events:?} invocations={invocations:?}"));

        assert_eq!(read_back.read_back.body, "run the tests");
        assert_eq!(while_shown, Vec::<Vec<String>>::new());
        assert_eq!(ah.task_creations(), Vec::<Vec<String>>::new());
        assert_eq!(invocations.len(), 1, "one transcription, nothing else");
        let transcription = &invocations[0];
        assert!(transcription.iter().any(|arg| arg == "--print-voice-prompt"));
        assert_eq!(flag_value(transcription, "--voice-required-leader"), None);
        let clip = flag_value(transcription, "--voice-prompt-file").expect("the clip");
        assert!(!Path::new(clip).exists(), "the clip must be deleted");
        assert!(!events.iter().any(|event| {
            matches!(
                event,
                AudioEntryEvent::State(TrayAudioState::Transmitting | TrayAudioState::Sent)
                    | AudioEntryEvent::Starting { .. }
            )
        }));
    }

    /// The positive control: a person's click on "Run task" (a native
    /// Wayland confirm view, no automation) creates exactly one task, after
    /// the click and not before, whose prompt is exactly the read-back
    /// text; the read-back then takes no further click.
    /// Falsifying mutations: drop the `runner.create_confirmed_task` call
    /// from the listener (no task), or build `confirmed_task_args` from
    /// anything but the confirmed command.
    #[cfg(unix)]
    #[test]
    fn always_on_confirmed_read_back_creates_exactly_one_task() {
        let mut log = TestLog::new("always_on_confirmed_read_back_creates_exactly_one_task");
        let ah = StubAh::with_transcripts(&["Harbor, please run the  tests"]);
        let (surface, shown, _automation) = surface_with_screen(Duration::from_secs(30));
        let (stop, event_rx, worker) = listen(ah.runner(), 1, surface);
        let read_back = next_shown(&shown);
        let before_click = ah.task_creations();
        let clicked = read_back.click_run(ConfirmViewWindow::native_wayland_for_test());
        let events = wait_for_state(&event_rx, TrayAudioState::Sent);
        stop.store(true, Ordering::SeqCst);
        worker.join().expect("always-on worker joins");
        let again = read_back.click_run(ConfirmViewWindow::native_wayland_for_test());
        log.write(format!(
            "events={events:?} invocations={:?}",
            ah.invocations()
        ));

        assert_eq!(before_click, Vec::<Vec<String>>::new());
        assert_eq!(clicked, AnswerOutcome::Taken);
        assert_eq!(
            ah.task_creations(),
            vec![argv(&["task", "create", "--prompt=run the tests"])]
        );
        assert!(events.iter().any(|event| {
            matches!(event, AudioEntryEvent::Starting { text } if text == "run the tests")
        }));
        assert_eq!(again, AnswerOutcome::Unknown);
    }

    /// Cloud finding 3, end to end: while Agent Harbor's desktop automation
    /// drives this desktop, a click on "Run task" (as a computer-use agent
    /// would make it, indistinguishable from the person's in a native
    /// Wayland view) creates no task; the read-back stays pending and shows
    /// a note naming the automation. When the automation ends, the person's
    /// click on the same read-back creates exactly one task.
    /// Falsifying mutations: make `ConfirmInputs::automation_hold` return
    /// `None` (both the press-time and the release-time check then pass,
    /// and the automation's click creates the task; dropping only one of
    /// the two checks does not falsify this test, as the click is pressed
    /// and released under automation), or end the read-back on
    /// `ReadBackAnswer::NotAttested` (the person's click then creates
    /// nothing).
    #[test]
    fn always_on_automation_click_leaves_the_read_back_pending() {
        let mut log = TestLog::new("always_on_automation_click_leaves_the_read_back_pending");
        let runner = Arc::new(RecordingCommandRunner::with_transcripts([
            "Harbor, please push every branch",
        ]));
        let (surface, shown, automation) = surface_with_screen(Duration::from_secs(30));
        automation.set(true);
        let (stop, event_rx, worker) = listen(
            Arc::clone(&runner) as Arc<dyn AudioCommandRunner>,
            1,
            surface,
        );
        let read_back = next_shown(&shown);
        let automation_click = read_back.click_run(ConfirmViewWindow::native_wayland_for_test());
        let note = read_back.next_note();
        let created_under_automation = runner.created();
        automation.set(false);
        let person_click = read_back.click_run(ConfirmViewWindow::native_wayland_for_test());
        let events = wait_for_state(&event_rx, TrayAudioState::Sent);
        stop.store(true, Ordering::SeqCst);
        worker.join().expect("always-on worker joins");
        log.write(format!(
            "automation_click={automation_click:?} note={note:?} \
             created_under_automation={created_under_automation:?} \
             person_click={person_click:?} events={events:?}"
        ));

        assert_eq!(automation_click, AnswerOutcome::Taken);
        assert!(note.contains("desktop automation is running"), "{note}");
        assert_eq!(created_under_automation, Vec::<String>::new());
        assert_eq!(person_click, AnswerOutcome::Taken);
        assert_eq!(runner.created(), vec!["push every branch".to_owned()]);
    }

    /// A click the platform cannot report as a person's (the confirm view
    /// under X11, macOS or Windows) creates no task and spends nothing: the
    /// read-back stays pending with a note, and expires unconfirmed.
    /// Falsifying mutation: report `ViewWindowKind::Other` as
    /// `PlatformInputReport::Hardware` in `ConfirmViewWindow::input_report`
    /// (the click then creates the task).
    #[test]
    fn always_on_unreported_click_creates_nothing() {
        let mut log = TestLog::new("always_on_unreported_click_creates_nothing");
        let runner = Arc::new(RecordingCommandRunner::with_transcripts([
            "Harbor, please push every branch",
        ]));
        let (surface, shown, _automation) = surface_with_screen(Duration::from_millis(600));
        let (stop, event_rx, worker) = listen(
            Arc::clone(&runner) as Arc<dyn AudioCommandRunner>,
            1,
            surface,
        );
        let read_back = next_shown(&shown);
        let clicked = read_back.click_run(ConfirmViewWindow::other_for_test());
        let note = read_back.next_note();
        let events = wait_for_event(
            &event_rx,
            "the expiry",
            |event| matches!(event, AudioEntryEvent::Error(error) if error.contains("expired")),
        );
        stop.store(true, Ordering::SeqCst);
        worker.join().expect("always-on worker joins");
        log.write(format!(
            "clicked={clicked:?} note={note:?} events={events:?}"
        ));

        assert_eq!(clicked, AnswerOutcome::Taken);
        assert!(note.contains("still waiting"), "{note}");
        assert_eq!(runner.created(), Vec::<String>::new());
    }

    /// A replayed clip that carries the leader phrase and an "OK" creates
    /// no task: its "OK" is part of the command read back, an "OK" heard
    /// alone is not addressed to Agent Harbor (no read-back), and nothing
    /// heard is ever taken as a confirmation; each request gets a read-back
    /// of its own with a fresh nonce.
    /// Falsifying mutation: in `hear_utterance`, create the task when the
    /// command ends in a confirm word (`ah_voice::is_confirm_utterance` on
    /// its last word) instead of asking `requests.request`.
    #[test]
    fn always_on_replayed_clip_with_leader_and_ok_creates_no_task() {
        let mut log = TestLog::new("always_on_replayed_clip_with_leader_and_ok_creates_no_task");
        let runner = Arc::new(RecordingCommandRunner::with_transcripts([
            "Harbor, please push every branch. OK.",
            "OK",
            "Harbor, please push every branch. OK.",
        ]));
        let (surface, shown, _automation) = surface_with_screen(Duration::from_millis(200));
        let (stop, event_rx, worker) = listen(
            Arc::clone(&runner) as Arc<dyn AudioCommandRunner>,
            3,
            surface,
        );
        let first = next_shown(&shown);
        let second = next_shown(&shown);
        wait_until("three clips heard", || runner.calls().len() >= 3);
        let events = drain_events(&event_rx, Duration::from_millis(400));
        stop.store(true, Ordering::SeqCst);
        worker.join().expect("always-on worker joins");
        log.write(format!(
            "first={:?} second={:?} events={events:?}",
            first.read_back, second.read_back
        ));

        assert_eq!(first.read_back.body, "push every branch. OK.");
        assert_eq!(second.read_back.body, first.read_back.body);
        assert_ne!(second.read_back.nonce, first.read_back.nonce);
        assert!(shown.try_recv().is_err(), "an OK alone is not read back");
        assert_eq!(runner.created(), Vec::<String>::new());
    }

    /// A command wider than a read-back shows in full, or one holding a
    /// bidi override, is refused, not cut or cleaned: no read-back is shown,
    /// nothing is created, and the person is told why.
    /// Falsifying mutations: truncate to `MAX_COMMAND_COLUMNS` in
    /// `confirmable_command` instead of refusing, or strip hidden
    /// characters there (a read-back is then shown).
    #[test]
    fn always_on_command_that_cannot_be_read_back_faithfully_is_refused() {
        let mut log =
            TestLog::new("always_on_command_that_cannot_be_read_back_faithfully_is_refused");
        let long = format!(
            "Harbor, please run the tests{}",
            " and then delete the database".repeat(4)
        );
        let runner = Arc::new(RecordingCommandRunner::with_transcripts([
            long.as_str(),
            "Harbor, please run\u{202E}stset eht\u{202C}",
        ]));
        let (surface, shown, _automation) = surface_with_screen(Duration::from_secs(30));
        let (stop, event_rx, worker) = listen(
            Arc::clone(&runner) as Arc<dyn AudioCommandRunner>,
            2,
            surface,
        );
        let mut events = wait_for_event(&event_rx, "the first refusal", |event| {
            matches!(event, AudioEntryEvent::NotStarted { .. })
        });
        events.extend(wait_for_event(&event_rx, "the second refusal", |event| {
            matches!(event, AudioEntryEvent::NotStarted { .. })
        }));
        stop.store(true, Ordering::SeqCst);
        worker.join().expect("always-on worker joins");
        log.write(format!("events={events:?}"));

        assert!(shown.try_recv().is_err(), "no read-back is shown");
        assert_eq!(runner.created(), Vec::<String>::new());
        assert!(not_started_because(&events, "shorter"));
        assert!(not_started_because(&events, "cannot show"));
    }

    /// "Edit" creates nothing and asks for the command to be placed into
    /// the launcher composer (`EditRequested`, which never appends, shows or
    /// focuses), never as a `Transcript`; "Cancel" creates and places
    /// nothing.
    /// Falsifying mutations: confirm on `ReadBackAnswer::Edit` in
    /// `ReadBackSurface::ask`, or send `Transcript` instead of
    /// `EditRequested` for `Refused::Edited` in `refusal_event`.
    #[test]
    fn always_on_edit_requests_a_placement_and_cancel_drops_it() {
        let mut log = TestLog::new("always_on_edit_requests_a_placement_and_cancel_drops_it");
        let mut placed = Vec::new();
        for edit in [true, false] {
            let transcripts = ["Harbor, please run the tests"];
            let runner = Arc::new(RecordingCommandRunner::with_transcripts(transcripts));
            let (surface, shown, _automation) = surface_with_screen(Duration::from_secs(30));
            let (stop, event_rx, worker) = listen(
                Arc::clone(&runner) as Arc<dyn AudioCommandRunner>,
                1,
                surface,
            );
            let read_back = next_shown(&shown);
            let nonce = read_back.read_back.nonce.clone();
            let answered = if edit {
                read_back.route.edit(&nonce)
            } else {
                read_back.route.cancel(&nonce)
            };
            // The refusal's event follows the Cancelled state; the listener
            // then listens again.
            let mut events = wait_for_state(&event_rx, TrayAudioState::Cancelled);
            events.extend(wait_for_state(&event_rx, TrayAudioState::ListeningEnabled));
            stop.store(true, Ordering::SeqCst);
            worker.join().expect("always-on worker joins");
            log.write(format!(
                "edit={edit} answered={answered:?} events={events:?}"
            ));
            assert_eq!(answered, AnswerOutcome::Taken);
            assert_eq!(runner.created(), Vec::<String>::new());
            let transcript =
                |event: &AudioEntryEvent| matches!(event, AudioEntryEvent::Transcript { .. });
            assert!(!events.iter().any(transcript));
            placed.push(events.iter().find_map(|event| match event {
                AudioEntryEvent::EditRequested { text } => Some(text.clone()),
                _ => None,
            }));
        }
        assert_eq!(placed, vec![Some("run the tests".to_owned()), None]);
    }

    /// Where no surface can report a person's input (macOS, Windows, X11,
    /// a desktop without an allowlisted notification server or the confirm
    /// view), an always-on command creates nothing and never touches the
    /// launcher composer: no `Transcript`, no `EditRequested`; the person is
    /// told to use hold-to-talk or the launcher.
    /// Falsifying mutation: route `Refused::Unverifiable` to `Transcript` or
    /// `EditRequested` in `refusal_event` (ambient text would then reach
    /// the composer).
    #[test]
    fn always_on_without_a_verifiable_surface_creates_nothing() {
        let mut log = TestLog::new("always_on_without_a_verifiable_surface_creates_nothing");
        let runner = Arc::new(RecordingCommandRunner::with_transcripts([
            "Harbor, please run the tests",
        ]));
        let (stop, event_rx, worker) = listen(
            Arc::clone(&runner) as Arc<dyn AudioCommandRunner>,
            1,
            Arc::new(ReadBackSurface::refusing()),
        );
        let mut events = wait_for_state(&event_rx, TrayAudioState::Cancelled);
        events.extend(wait_for_state(&event_rx, TrayAudioState::ListeningEnabled));
        stop.store(true, Ordering::SeqCst);
        worker.join().expect("always-on worker joins");
        log.write(format!("events={events:?}"));

        assert_eq!(runner.created(), Vec::<String>::new());
        assert!(!events.iter().any(|event| {
            matches!(
                event,
                AudioEntryEvent::Transcript { .. } | AudioEntryEvent::EditRequested { .. }
            )
        }));
        assert!(not_started_because(&events, "hold-to-talk"));
    }

    /// A transcription that cannot run is reported, not mistaken for speech
    /// that was not addressed to Agent Harbor, and creates nothing.
    /// Falsifying mutation: map `Heard::Failed` to the `NotAddressed` arm
    /// in the listener (a broken recogniser would then go unnoticed).
    #[test]
    fn always_on_transcription_failure_is_reported() {
        let mut log = TestLog::new("always_on_transcription_failure_is_reported");
        let runner = Arc::new(RecordingCommandRunner::failing());
        let (stop, event_rx, worker) = listen(
            Arc::clone(&runner) as Arc<dyn AudioCommandRunner>,
            1,
            Arc::new(ReadBackSurface::refusing()),
        );
        let mut events = wait_for_state(&event_rx, TrayAudioState::Failed);
        events.extend(wait_for_event(
            &event_rx,
            "the transcription error",
            |event| matches!(event, AudioEntryEvent::Error(_)),
        ));
        stop.store(true, Ordering::SeqCst);
        worker.join().expect("always-on worker joins");
        log.write(format!("events={events:?}"));

        assert_eq!(runner.created(), Vec::<String>::new());
    }
}
