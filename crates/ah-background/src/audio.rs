// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Desktop audio entry for the Tier-1 launcher.
//!
//! Tier-1 captures audio and reports state, but hands the WAV payload to
//! `ah task --voice-prompt-file` so transcription, domain correction, intent
//! parsing, and Manager Agent routing stay in the same path as the CLI.
//!
//! The WAV files live in [`ah_voice::VoiceCaptureStore`]: an owner-only
//! (`0700`) directory of owner-only (`0600`) clips, tightened at startup and
//! swept periodically. A clip is deleted once it has been transcribed unless
//! `save_audio` keeps recordings for `keep_audio_days`; one whose
//! transcription failed stays only for the store's retry window (issue #571).

use ah_process_output::ReliableOutput;
use std::{
    ffi::OsString,
    num::NonZeroU16,
    path::{Path, PathBuf},
    process::{Command, ExitStatus, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, SystemTime},
};

use ah_voice::voice_captures::VOICE_CAPTURE_SWEEP_INTERVAL;
use ah_voice::{
    AudioDeviceSelection, VadOptions, VoiceCaptureOutcome, VoiceCaptureRetention, VoiceCaptureStore,
};
#[cfg(test)]
use ah_voice::{ThresholdVadBackend, VadBackend, VadStreamChunk};
use anyhow::{Context, anyhow};

use crate::tray::TrayAudioState;

pub const HOLD_TO_TALK_HOTKEY_ENV_VAR: &str = "AH_BACKGROUND_HOLD_TO_TALK_HOTKEY";
pub const ALWAYS_ON_AUDIO_ENV_VAR: &str = "AH_BACKGROUND_ALWAYS_ON_AUDIO";
pub const VOICE_LEADER_ENV_VAR: &str = "AH_BACKGROUND_VOICE_LEADER";
pub const VOICE_LEADER_SUFFIX_ENV_VAR: &str = "AH_BACKGROUND_VOICE_LEADER_SUFFIX";
pub const VOICE_SILENCE_TIMEOUT_MS_ENV_VAR: &str = "AH_BACKGROUND_VOICE_SILENCE_TIMEOUT_MS";
pub const VOICE_MAX_CAPTURE_SECONDS_ENV_VAR: &str = "AH_BACKGROUND_VOICE_MAX_CAPTURE_SECONDS";
pub const VOICE_MICROPHONE_DEVICE_ENV_VAR: &str = "AH_BACKGROUND_VOICE_MICROPHONE_DEVICE";
pub const VOICE_SAVE_AUDIO_ENV_VAR: &str = "AH_BACKGROUND_VOICE_SAVE_AUDIO";
pub const VOICE_KEEP_AUDIO_DAYS_ENV_VAR: &str = "AH_BACKGROUND_VOICE_KEEP_AUDIO_DAYS";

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
    /// Keep recordings after they have been transcribed, for
    /// `keep_audio_days` (debugging). Off by default: each clip is deleted
    /// once transcribed.
    pub save_audio: bool,
    /// How many days `save_audio` keeps a recording.
    pub keep_audio_days: NonZeroU16,
    /// Where clips are written; `None` is
    /// [`VoiceCaptureStore::default_dir`]. Tests point it at a temporary
    /// directory.
    pub capture_dir: Option<PathBuf>,
    /// How often the resident audio loop sweeps the capture directory
    /// while it runs, by the wall clock (see [`SweepSchedule`]):
    /// [`VOICE_CAPTURE_SWEEP_INTERVAL`]. Tests shorten it.
    pub capture_sweep_interval: Duration,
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
            save_audio: false,
            keep_audio_days: ah_voice::voice_captures::default_voice_capture_keep_days(),
            capture_dir: None,
            capture_sweep_interval: VOICE_CAPTURE_SWEEP_INTERVAL,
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
        if let Some(value) = env(VOICE_KEEP_AUDIO_DAYS_ENV_VAR) {
            config.keep_audio_days = parse_days(VOICE_KEEP_AUDIO_DAYS_ENV_VAR, &value)?;
        }
        Ok(config)
    }

    /// The retention policy `save_audio` and `keep_audio_days` select.
    pub fn capture_retention(&self) -> VoiceCaptureRetention {
        VoiceCaptureRetention::from_save_audio(self.save_audio, self.keep_audio_days)
    }

    /// The store hold-to-talk and always-on clips are written to.
    pub fn capture_store(&self) -> VoiceCaptureStore {
        let dir = self.capture_dir.clone().unwrap_or_else(VoiceCaptureStore::default_dir);
        VoiceCaptureStore::new(dir, self.capture_retention())
            .with_upgrade_grace_days(self.keep_audio_days)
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
    /// An always-on clip was delivered and the retention policy keeps it;
    /// the launcher lists it as a retained artifact. A clip deleted once
    /// delivered (the default) is not announced; `State(Sent)` still is.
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
}

pub trait AudioCommandRunner: Send + Sync {
    fn run_voice_prompt_file(&self, wav_path: &Path) -> anyhow::Result<ExitStatus>;

    /// Transcribe a clip with the same pipeline `ah task create
    /// --voice-prompt-file` uses, without creating a task.
    fn transcribe_voice_prompt_file(&self, wav_path: &Path) -> anyhow::Result<String>;

    fn run_voice_prompt_file_with_required_leader(
        &self,
        wav_path: &Path,
        leader_phrase: &str,
    ) -> anyhow::Result<ExitStatus> {
        let _ = leader_phrase;
        self.run_voice_prompt_file(wav_path)
    }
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
        Self {
            ah_bin: std::env::var_os("AH_BACKGROUND_AH_BIN")
                .unwrap_or_else(|| OsString::from("ah")),
        }
    }
}

impl AudioCommandRunner for AhCliAudioCommandRunner {
    fn transcribe_voice_prompt_file(&self, wav_path: &Path) -> anyhow::Result<String> {
        let mut args = voice_prompt_file_args(wav_path, None);
        args.push(OsString::from("--print-voice-prompt"));
        let output = Command::new(&self.ah_bin)
            .args(&args)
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

    fn run_voice_prompt_file(&self, wav_path: &Path) -> anyhow::Result<ExitStatus> {
        Command::new(&self.ah_bin)
            .args(voice_prompt_file_args(wav_path, None))
            .stdin(Stdio::null())
            .status()
            .with_context(|| {
                format!(
                    "failed to run `{} task create --voice-prompt-file {}`",
                    self.ah_bin.to_string_lossy(),
                    wav_path.display()
                )
            })
    }

    fn run_voice_prompt_file_with_required_leader(
        &self,
        wav_path: &Path,
        leader_phrase: &str,
    ) -> anyhow::Result<ExitStatus> {
        Command::new(&self.ah_bin)
            .args(voice_prompt_file_args(wav_path, Some(leader_phrase)))
            .stdin(Stdio::null())
            .status()
            .with_context(|| {
                format!(
                    "failed to run `{} task create --voice-prompt-file {} --voice-required-leader {:?}`",
                    self.ah_bin.to_string_lossy(),
                    wav_path.display(),
                    leader_phrase
                )
            })
    }
}

fn voice_prompt_file_args(wav_path: &Path, required_leader: Option<&str>) -> Vec<OsString> {
    let mut args = vec![
        OsString::from("task"),
        OsString::from("create"),
        OsString::from("--voice-prompt-file"),
        wav_path.as_os_str().to_owned(),
    ];
    if let Some(leader_phrase) = required_leader {
        args.push(OsString::from("--voice-required-leader"));
        args.push(OsString::from(leader_phrase));
    }
    args
}

#[cfg(test)]
pub fn idle_voice_handoff_command(wav_path: &Path, required_leader: Option<&str>) -> Vec<OsString> {
    voice_prompt_file_args(wav_path, required_leader)
}

#[derive(Clone)]
pub struct AudioEntryController {
    tx: mpsc::Sender<AudioEntryCommand>,
    active_hold_to_talk: Arc<Mutex<Option<CaptureControl>>>,
    _thread: Option<Arc<thread::JoinHandle<()>>>,
}

impl AudioEntryController {
    pub fn spawn(
        config: VoiceDesktopConfig,
        event_tx: mpsc::Sender<AudioEntryEvent>,
        runner: Arc<dyn AudioCommandRunner>,
    ) -> Self {
        Self::spawn_with_capture(config, event_tx, runner, Arc::new(RealDesktopAudioCapture))
    }

    fn spawn_with_capture(
        config: VoiceDesktopConfig,
        event_tx: mpsc::Sender<AudioEntryEvent>,
        runner: Arc<dyn AudioCommandRunner>,
        capture: Arc<dyn DesktopAudioCapture>,
    ) -> Self {
        Self::spawn_with_capture_and_hook(config, event_tx, runner, capture, None)
    }

    fn spawn_with_capture_and_hook(
        config: VoiceDesktopConfig,
        event_tx: mpsc::Sender<AudioEntryEvent>,
        runner: Arc<dyn AudioCommandRunner>,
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

fn run_audio_entry_loop(
    config: VoiceDesktopConfig,
    rx: mpsc::Receiver<AudioEntryCommand>,
    event_tx: mpsc::Sender<AudioEntryEvent>,
    runner: Arc<dyn AudioCommandRunner>,
    capture: Arc<dyn DesktopAudioCapture>,
    active_hold_to_talk: Arc<Mutex<Option<CaptureControl>>>,
    before_handoff: Option<BeforeHandoffHook>,
) {
    // The startup pass: clips an older build kept at 0644 in a 0755
    // directory become owner-only, and those past the retention policy go.
    let capture_store = config.capture_store();
    sweep_voice_captures(&capture_store, &event_tx);
    let mut sweeps = SweepSchedule::new(SystemTime::now(), config.capture_sweep_interval);
    let mut active: Option<ActiveCapture> = None;
    let start_always_on = || {
        let control = CaptureControl::new();
        let worker = spawn_always_on_listener_with_capture(
            config.clone(),
            Arc::clone(&control.stop),
            event_tx.clone(),
            Arc::clone(&runner),
            Arc::clone(&capture),
        );
        ActiveCapture { control, worker }
    };
    let mut always_on_stop = config.always_on_enabled.then(start_always_on);

    loop {
        // Checked after every command, not only when the wait times out:
        // see `SweepSchedule`.
        if sweeps.take_due(SystemTime::now()) {
            sweep_voice_captures(&capture_store, &event_tx);
        }
        let command = match rx.recv_timeout(sweeps.wait(SystemTime::now())) {
            Ok(command) => command,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };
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

/// When the resident audio loop sweeps the capture store next: a wall-clock
/// deadline, checked after every command and on every timeout. A bare
/// `recv_timeout(interval)` would start over with each command, and its
/// monotonic clock stops while the machine sleeps, so a launcher in steady
/// use, or suspended every night, could go days without a sweep.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SweepSchedule {
    next: SystemTime,
    interval: Duration,
}

impl SweepSchedule {
    /// The first periodic sweep is one interval after `now`, when the
    /// startup sweep ran.
    fn new(now: SystemTime, interval: Duration) -> Self {
        Self {
            next: now + interval,
            interval,
        }
    }

    /// How long the loop may wait for a command before the next sweep is
    /// due: never more than one interval, even after the clock was set back.
    fn wait(&self, now: SystemTime) -> Duration {
        self.next.duration_since(now).unwrap_or(Duration::ZERO).min(self.interval)
    }

    /// Whether a sweep is due at `now`; when it is, the next one is one
    /// interval later. A deadline more than an interval ahead means the clock
    /// was set back, and the sweep is due at once.
    fn take_due(&mut self, now: SystemTime) -> bool {
        let due = match self.next.duration_since(now) {
            Ok(left) => left.is_zero() || left > self.interval,
            Err(_) => true,
        };
        if due {
            self.next = now + self.interval;
        }
        due
    }
}

/// Tighten the capture directory and its clips and delete the clips past
/// the retention policy, reporting what could not be done as audio errors.
fn sweep_voice_captures(store: &VoiceCaptureStore, event_tx: &mpsc::Sender<AudioEntryEvent>) {
    match store.prepare() {
        Ok(report) => {
            for path in &report.deleted {
                diagnostic(&format!(
                    "ah-background audio: deleted voice capture {} (expired under the retention policy)",
                    path.display()
                ));
            }
            if !report.kept_for_upgrade_grace.is_empty() {
                diagnostic(&format!(
                    "ah-background audio: keeping {} voice capture(s) recorded before this version in {} for {} days, then deleting them",
                    report.kept_for_upgrade_grace.len(),
                    store.dir().display(),
                    store.upgrade_grace().as_secs() / (24 * 60 * 60)
                ));
            }
            for (path, error) in report.errors {
                let _ = event_tx.send(AudioEntryEvent::Error(format!(
                    "voice capture sweep: {}: {error}",
                    path.display()
                )));
            }
        }
        Err(err) => {
            let _ = event_tx.send(AudioEntryEvent::Error(format!(
                "voice capture directory {}: {err}",
                store.dir().display()
            )));
        }
    }
}

/// Write a clip to the private capture store, or report why it could not be.
fn write_capture_file(
    store: &VoiceCaptureStore,
    kind: &str,
    wav_data: &[u8],
) -> anyhow::Result<PathBuf> {
    store
        .write(kind, wav_data)
        .with_context(|| format!("writing {kind} capture in {}", store.dir().display()))
}

/// Apply the retention policy once a clip's hand-off has ended.
fn finish_capture(
    store: &VoiceCaptureStore,
    wav_path: &Path,
    outcome: VoiceCaptureOutcome,
    event_tx: &mpsc::Sender<AudioEntryEvent>,
) {
    match store.finish(wav_path, outcome) {
        Ok(true) => {
            let why = match outcome {
                VoiceCaptureOutcome::Transcribed => "transcribed",
                VoiceCaptureOutcome::Discarded => "discarded",
                VoiceCaptureOutcome::TranscriptionFailed => "transcription failed",
            };
            diagnostic(&format!(
                "ah-background audio: deleted voice capture {} ({why})",
                wav_path.display()
            ));
        }
        Ok(false) => {}
        Err(err) => {
            let _ = event_tx.send(AudioEntryEvent::Error(format!(
                "discarding voice capture {}: {err}",
                wav_path.display()
            )));
        }
    }
}

/// Write one line to the background process's diagnostics (its stderr,
/// where every audio event is logged). Tests record the lines instead, to
/// check what was logged.
#[cfg(not(test))]
fn diagnostic(line: &str) {
    crate::write_diagnostic(format_args!("{line}"));
}

#[cfg(test)]
fn diagnostic(line: &str) {
    tests::record_diagnostic(line);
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
            let store = config.capture_store();
            let wav_path = match write_capture_file(&store, "hold-to-talk", &wav_data) {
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
                finish_capture(&store, &wav_path, VoiceCaptureOutcome::Discarded, &event_tx);
                return;
            }

            // Hold-to-talk is dictation: the transcript lands in the launcher
            // composer, where the user can edit it before sending.
            match runner.transcribe_voice_prompt_file(&wav_path) {
                Ok(text) if !text.trim().is_empty() => {
                    let _ = event_tx.send(AudioEntryEvent::Transcript { text });
                    let _ = event_tx.send(AudioEntryEvent::State(TrayAudioState::Idle));
                    // Deleted now unless `save_audio` keeps recordings.
                    finish_capture(
                        &store,
                        &wav_path,
                        VoiceCaptureOutcome::Transcribed,
                        &event_tx,
                    );
                }
                Ok(_) => {
                    let _ = event_tx.send(AudioEntryEvent::State(TrayAudioState::Cancelled));
                    let _ = event_tx.send(AudioEntryEvent::Error(
                        "no speech was recognized".to_owned(),
                    ));
                    finish_capture(&store, &wav_path, VoiceCaptureOutcome::Discarded, &event_tx);
                }
                Err(err) => {
                    // The clip stays on disk so the failure can be retried,
                    // for the store's retry window only: the sweep deletes
                    // it afterwards.
                    let _ = event_tx.send(AudioEntryEvent::State(TrayAudioState::Failed));
                    let _ = event_tx.send(AudioEntryEvent::Error(format!("{err:#}")));
                    finish_capture(
                        &store,
                        &wav_path,
                        VoiceCaptureOutcome::TranscriptionFailed,
                        &event_tx,
                    );
                }
            }
        })
        .expect("spawn Tier-1 hold-to-talk worker")
}

fn spawn_always_on_listener_with_capture(
    config: VoiceDesktopConfig,
    stop: Arc<AtomicBool>,
    event_tx: mpsc::Sender<AudioEntryEvent>,
    runner: Arc<dyn AudioCommandRunner>,
    capture: Arc<dyn DesktopAudioCapture>,
) -> thread::JoinHandle<()> {
    thread::Builder::new()
        .name("ah-background-always-on-audio".to_owned())
        .spawn(move || {
            let vad_options = always_on_vad_options(&config);
            let leader_phrase = config.leader_phrase();
            let store = config.capture_store();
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
                let wav_path = match write_capture_file(&store, "always-on", &wav_data) {
                    Ok(path) => path,
                    Err(err) => {
                        let _ = event_tx.send(AudioEntryEvent::State(TrayAudioState::Failed));
                        let _ = event_tx.send(AudioEntryEvent::Error(format!("{err:#}")));
                        continue;
                    }
                };

                let _ = event_tx.send(AudioEntryEvent::State(TrayAudioState::Transmitting));
                let mut sent = false;
                match runner.run_voice_prompt_file_with_required_leader(&wav_path, &leader_phrase) {
                    Ok(status) if status.success() => {
                        sent = true;
                        let _ = event_tx.send(AudioEntryEvent::State(TrayAudioState::Sent));
                        // The launcher lists an announced clip as a retained
                        // artifact, so only a clip the policy keeps is.
                        if store.retention().keeps_transcribed_clips() {
                            let _ = event_tx.send(AudioEntryEvent::Sent {
                                wav_path: wav_path.clone(),
                            });
                        }
                    }
                    Ok(_status) => {
                        let _ =
                            event_tx.send(AudioEntryEvent::State(TrayAudioState::ListeningEnabled));
                    }
                    Err(err) => {
                        let _ = event_tx.send(AudioEntryEvent::State(TrayAudioState::Failed));
                        let _ = event_tx.send(AudioEntryEvent::Error(format!("{err:#}")));
                    }
                }
                // The listener hears everything said near the microphone;
                // only speech addressed to Agent Harbor may be kept, and only
                // when `save_audio` keeps recordings.
                let outcome = if sent {
                    VoiceCaptureOutcome::Transcribed
                } else {
                    VoiceCaptureOutcome::Discarded
                };
                finish_capture(&store, &wav_path, outcome, &event_tx);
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

/// Parse a whole number of days, at least one (a keep window of zero days
/// is spelled `save_audio = false`).
pub fn parse_days(flag: &str, value: &str) -> anyhow::Result<NonZeroU16> {
    let days = value.trim().parse::<u16>().with_context(|| {
        format!(
            "{flag} must be a whole number of days from 1 to {}",
            u16::MAX
        )
    })?;
    NonZeroU16::new(days).ok_or_else(|| anyhow!("{flag} must be greater than zero"))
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
    use std::collections::VecDeque;
    use std::fs::{self, File};
    use std::io::Write;
    use std::process::ExitStatus;
    use std::sync::atomic::AtomicUsize;
    use std::sync::{Condvar, Mutex};
    use std::time::UNIX_EPOCH;

    struct RecordingAudioCapture {
        wav_data: Vec<u8>,
        error: Option<String>,
        selections: Mutex<Vec<AudioDeviceSelection>>,
        calls: AtomicUsize,
        block_until_stop: bool,
        block_after_first_call: bool,
    }

    impl RecordingAudioCapture {
        fn new(wav_data: Vec<u8>) -> Self {
            Self {
                wav_data,
                error: None,
                selections: Mutex::new(Vec::new()),
                calls: AtomicUsize::new(0),
                block_until_stop: false,
                block_after_first_call: false,
            }
        }

        fn failing(message: &str) -> Self {
            Self {
                wav_data: Vec::new(),
                error: Some(message.to_owned()),
                selections: Mutex::new(Vec::new()),
                calls: AtomicUsize::new(0),
                block_until_stop: false,
                block_after_first_call: false,
            }
        }

        fn block_until_stop(mut self) -> Self {
            self.block_until_stop = true;
            self
        }

        fn block_after_first_call(mut self) -> Self {
            self.block_after_first_call = true;
            self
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
            if self.block_until_stop || (self.block_after_first_call && call > 0) {
                while !stop_requested() {
                    thread::sleep(Duration::from_millis(5));
                }
            }
            if let Some(error) = &self.error {
                return Err(anyhow!(error.clone()));
            }
            if self.block_after_first_call && call > 0 {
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
            if self.block_until_stop || (self.block_after_first_call && call > 0) {
                while !stop_requested() {
                    thread::sleep(Duration::from_millis(5));
                }
            }
            if let Some(error) = &self.error {
                return Err(anyhow!(error.clone()));
            }
            if self.block_until_stop || (self.block_after_first_call && call > 0) {
                return Ok(None);
            }
            if wav_data_is_effectively_empty_or_silent(&self.wav_data) {
                return Ok(None);
            }
            Ok(Some(self.wav_data.clone()))
        }
    }

    struct RecordingCommandRunner {
        calls: Mutex<Vec<(PathBuf, Option<String>)>>,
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
            Self {
                calls: Mutex::new(Vec::new()),
                outcomes: Mutex::new(VecDeque::new()),
                default_outcome: RunnerOutcome::Exit(success_status()),
            }
        }
    }

    impl RecordingCommandRunner {
        fn failing() -> Self {
            Self {
                calls: Mutex::new(Vec::new()),
                outcomes: Mutex::new(VecDeque::new()),
                default_outcome: RunnerOutcome::Exit(failure_status()),
            }
        }

        fn with_outcomes(outcomes: impl IntoIterator<Item = RunnerOutcome>) -> Self {
            Self {
                calls: Mutex::new(Vec::new()),
                outcomes: Mutex::new(outcomes.into_iter().collect()),
                default_outcome: RunnerOutcome::Exit(success_status()),
            }
        }

        fn calls(&self) -> Vec<(PathBuf, Option<String>)> {
            self.calls.lock().expect("runner calls lock").clone()
        }

        fn record_call(
            &self,
            wav_path: &Path,
            leader_phrase: Option<&str>,
        ) -> anyhow::Result<ExitStatus> {
            assert!(
                wav_path.exists(),
                "runner invoked after capture artifact was removed: {}",
                wav_path.display()
            );
            self.calls
                .lock()
                .expect("runner calls lock")
                .push((wav_path.to_path_buf(), leader_phrase.map(str::to_owned)));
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
        fn run_voice_prompt_file(&self, wav_path: &Path) -> anyhow::Result<ExitStatus> {
            self.record_call(wav_path, None)
        }

        fn transcribe_voice_prompt_file(&self, wav_path: &Path) -> anyhow::Result<String> {
            let status = self.record_call(wav_path, None)?;
            if status.success() {
                Ok(DICTATED_TEXT.to_owned())
            } else {
                Err(anyhow!("transcription exited with {status}"))
            }
        }

        fn run_voice_prompt_file_with_required_leader(
            &self,
            wav_path: &Path,
            leader_phrase: &str,
        ) -> anyhow::Result<ExitStatus> {
            self.record_call(wav_path, Some(leader_phrase))
        }
    }

    /// A runner that records, at the moment `ah task` would read the clip,
    /// who could read it: the clip's and its directory's permission bits.
    #[derive(Default)]
    struct PermissionProbeRunner {
        probes: Mutex<Vec<ClipProbe>>,
    }

    #[derive(Clone, Debug)]
    // The modes are only asserted where POSIX modes exist.
    #[cfg_attr(not(unix), allow(dead_code))]
    struct ClipProbe {
        path: PathBuf,
        /// `st_mode & 0o7777` of the clip, and of its directory (0 where
        /// there are no POSIX modes).
        file_mode: u32,
        dir_mode: u32,
    }

    impl PermissionProbeRunner {
        fn probe(&self, wav_path: &Path) {
            #[cfg(unix)]
            let (file_mode, dir_mode) = {
                use std::os::unix::fs::PermissionsExt;
                let mode = |path: &Path| {
                    fs::metadata(path)
                        .map(|metadata| metadata.permissions().mode() & 0o7777)
                        .unwrap_or(u32::MAX)
                };
                (
                    mode(wav_path),
                    mode(wav_path.parent().expect("clip has a directory")),
                )
            };
            #[cfg(not(unix))]
            let (file_mode, dir_mode) = (0, 0);
            self.probes.lock().expect("probe lock").push(ClipProbe {
                path: wav_path.to_path_buf(),
                file_mode,
                dir_mode,
            });
        }

        fn probes(&self) -> Vec<ClipProbe> {
            self.probes.lock().expect("probe lock").clone()
        }
    }

    impl AudioCommandRunner for PermissionProbeRunner {
        fn run_voice_prompt_file(&self, wav_path: &Path) -> anyhow::Result<ExitStatus> {
            self.probe(wav_path);
            Ok(success_status())
        }

        fn transcribe_voice_prompt_file(&self, wav_path: &Path) -> anyhow::Result<String> {
            self.probe(wav_path);
            Ok(DICTATED_TEXT.to_owned())
        }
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

    /// The diagnostics lines the code under test wrote (see `diagnostic`).
    static DIAGNOSTICS: Mutex<Vec<String>> = Mutex::new(Vec::new());

    pub(super) fn record_diagnostic(line: &str) {
        DIAGNOSTICS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(line.to_owned());
    }

    /// The recorded diagnostics lines that name `path`.
    fn diagnostics_naming(path: &Path) -> Vec<String> {
        let name = path.display().to_string();
        DIAGNOSTICS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .filter(|line| line.contains(&name))
            .cloned()
            .collect()
    }

    fn test_voice_config(always_on_enabled: bool) -> VoiceDesktopConfig {
        VoiceDesktopConfig {
            always_on_enabled,
            max_capture_duration: Duration::from_secs(1),
            save_audio: false,
            capture_dir: Some(test_capture_dir()),
            ..VoiceDesktopConfig::default()
        }
    }

    /// A capture directory of its own for a test. The controller's startup
    /// sweep applies the retention policy to its directory, which must never
    /// be the developer's `<cache>/agent-harbor/voice-captures`, where
    /// `--voice-save-audio` may keep recordings. One temporary root per test
    /// process, left to the system's temporary-file cleanup.
    fn test_capture_dir() -> PathBuf {
        static ROOT: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = ROOT.get_or_init(|| {
            tempfile::Builder::new()
                .prefix("ah-background-voice-captures-")
                .tempdir()
                .expect("temporary root for test capture directories")
                .keep()
        });
        root.join(format!("captures-{}", NEXT.fetch_add(1, Ordering::Relaxed)))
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

    // ---- Issue #571: recordings are private and short-lived ---------------
    //
    // The first two tests use the default configuration and only the seams
    // the pre-fix code already had, so they ran (and failed) against it: the
    // clip was 0644 in a 0755 directory and was kept forever.

    #[test]
    fn voice_hold_to_talk_clip_is_owner_only_and_deleted_once_transcribed_by_default() {
        let runner = Arc::new(PermissionProbeRunner::default());
        let (event_tx, event_rx) = mpsc::channel();
        let config = VoiceDesktopConfig {
            max_capture_duration: Duration::from_secs(1),
            ..VoiceDesktopConfig::default()
        };

        let worker = spawn_hold_to_talk_capture_with_capture(
            config,
            Arc::new(AtomicBool::new(false)),
            event_tx,
            runner.clone(),
            Arc::new(RecordingAudioCapture::new(audible_wav())),
        );
        worker.join().expect("hold-to-talk worker joins");

        let probes = runner.probes();
        assert_eq!(probes.len(), 1, "one transcription of one clip");
        let clip = &probes[0];
        #[cfg(unix)]
        {
            assert_eq!(
                clip.file_mode,
                0o600,
                "clip {} must be owner-only",
                clip.path.display()
            );
            assert_eq!(clip.dir_mode, 0o700, "capture directory must be owner-only");
        }
        assert!(
            event_rx
                .try_iter()
                .any(|event| matches!(event, AudioEntryEvent::Transcript { .. }))
        );
        assert!(
            !clip.path.exists(),
            "a transcribed clip is deleted by default: {}",
            clip.path.display()
        );
    }

    #[test]
    fn voice_always_on_sent_clip_is_owner_only_and_deleted_by_default() {
        let runner = Arc::new(PermissionProbeRunner::default());
        let (event_tx, event_rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let config = VoiceDesktopConfig {
            always_on_enabled: true,
            max_capture_duration: Duration::from_secs(1),
            ..VoiceDesktopConfig::default()
        };

        let worker = spawn_always_on_listener_with_capture(
            config,
            stop.clone(),
            event_tx,
            runner.clone(),
            Arc::new(RecordingAudioCapture::new(audible_wav()).block_after_first_call()),
        );
        let mut events = wait_for_state(&event_rx, TrayAudioState::Sent);
        // The next listening round starts only after the clip was handled.
        events.extend(wait_for_state(&event_rx, TrayAudioState::ListeningEnabled));
        stop.store(true, Ordering::SeqCst);
        worker.join().expect("always-on worker joins");
        events.extend(event_rx.try_iter());

        let probes = runner.probes();
        assert_eq!(probes.len(), 1, "one hand-off of one clip");
        let clip = &probes[0];
        #[cfg(unix)]
        {
            assert_eq!(clip.file_mode, 0o600, "clip {}", clip.path.display());
            assert_eq!(clip.dir_mode, 0o700, "capture directory");
        }
        assert!(
            !clip.path.exists(),
            "a delivered always-on clip is deleted by default: {}",
            clip.path.display()
        );
        assert!(
            !events.iter().any(|event| matches!(event, AudioEntryEvent::Sent { .. })),
            "a deleted clip is not announced as a retained artifact: {events:?}"
        );
    }

    #[test]
    fn voice_desktop_config_deletes_clips_by_default_and_parses_keep_days() {
        let default = VoiceDesktopConfig::default();
        assert!(!default.save_audio);
        assert_eq!(
            default.capture_retention(),
            VoiceCaptureRetention::DeleteAfterTranscription
        );

        let kept = VoiceDesktopConfig::from_env_values(|key| match key {
            VOICE_SAVE_AUDIO_ENV_VAR => Some("true".to_owned()),
            VOICE_KEEP_AUDIO_DAYS_ENV_VAR => Some(" 7 ".to_owned()),
            _ => None,
        })
        .expect("parse keep settings");
        assert_eq!(
            kept.capture_retention(),
            VoiceCaptureRetention::KeepDays(NonZeroU16::new(7).expect("non-zero"))
        );

        for bad in ["0", "-1", "seven", "65536"] {
            let err = VoiceDesktopConfig::from_env_values(|key| {
                (key == VOICE_KEEP_AUDIO_DAYS_ENV_VAR).then(|| bad.to_owned())
            })
            .expect_err("invalid keep days rejected");
            assert!(
                err.to_string().contains(VOICE_KEEP_AUDIO_DAYS_ENV_VAR),
                "{bad}: {err}"
            );
        }
    }

    #[test]
    fn voice_hold_to_talk_keeps_a_transcribed_clip_only_when_save_audio_is_on() {
        let root = tempfile::tempdir().expect("tempdir");
        let runner = Arc::new(PermissionProbeRunner::default());
        let (event_tx, _event_rx) = mpsc::channel();
        let config = VoiceDesktopConfig {
            save_audio: true,
            keep_audio_days: NonZeroU16::new(2).expect("non-zero"),
            capture_dir: Some(root.path().join("voice-captures")),
            max_capture_duration: Duration::from_secs(1),
            ..VoiceDesktopConfig::default()
        };

        spawn_hold_to_talk_capture_with_capture(
            config,
            Arc::new(AtomicBool::new(false)),
            event_tx,
            runner.clone(),
            Arc::new(RecordingAudioCapture::new(audible_wav())),
        )
        .join()
        .expect("hold-to-talk worker joins");

        let probes = runner.probes();
        assert_eq!(probes.len(), 1);
        let clip = &probes[0];
        assert!(
            clip.path.starts_with(root.path()),
            "{}",
            clip.path.display()
        );
        assert!(
            clip.path.exists(),
            "kept for debugging: {}",
            clip.path.display()
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&clip.path).expect("stat clip").permissions().mode();
            assert_eq!(mode & 0o7777, 0o600, "a kept clip stays owner-only");
        }
    }

    #[cfg(unix)]
    #[test]
    fn voice_controller_startup_tightens_legacy_captures_to_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().expect("tempdir");
        let dir = root.path().join("voice-captures");
        fs::create_dir(&dir).expect("create legacy capture dir");
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).expect("chmod legacy dir");
        let legacy = dir.join("hold-to-talk-1-1700000000000.wav");
        fs::write(&legacy, audible_wav()).expect("write legacy clip");
        fs::set_permissions(&legacy, fs::Permissions::from_mode(0o644)).expect("chmod legacy");
        let (event_tx, _event_rx) = mpsc::channel();

        let _controller = AudioEntryController::spawn_with_capture(
            VoiceDesktopConfig {
                capture_dir: Some(dir.clone()),
                ..test_voice_config(false)
            },
            event_tx,
            Arc::new(RecordingCommandRunner::default()),
            Arc::new(RecordingAudioCapture::new(audible_wav())),
        );

        let mode = |path: &Path| fs::metadata(path).expect("stat").permissions().mode() & 0o7777;
        wait_until("startup tightening of legacy captures", || {
            mode(&dir) == 0o700 && mode(&legacy) == 0o600
        });
        assert!(
            legacy.exists(),
            "a clip inside the retry window survives startup"
        );
    }

    #[test]
    fn voice_capture_sweep_schedule_follows_the_wall_clock() {
        let start = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let hour = Duration::from_secs(60 * 60);
        let minutes = |n: u64| Duration::from_secs(n * 60);
        let mut sweeps = SweepSchedule::new(start, hour);
        assert_eq!(sweeps.wait(start), hour);
        // Commands every few minutes do not postpone the sweep.
        for n in [5, 20, 59] {
            assert!(
                !sweeps.take_due(start + minutes(n)),
                "not due after {n} min"
            );
            assert_eq!(sweeps.wait(start + minutes(n)), hour - minutes(n));
        }
        assert!(
            sweeps.take_due(start + hour),
            "due an interval after startup"
        );
        assert!(!sweeps.take_due(start + hour), "and not again at once");
        // A night asleep: due at the first check after waking up.
        let woke = start + hour + minutes(9 * 60);
        assert_eq!(sweeps.wait(woke), Duration::ZERO);
        assert!(sweeps.take_due(woke));
        assert_eq!(sweeps.wait(woke), hour);
        // The clock set back a day: due at once, then hourly again.
        let set_back = woke - minutes(24 * 60);
        assert!(sweeps.wait(set_back) <= hour);
        assert!(sweeps.take_due(set_back));
        assert_eq!(sweeps.wait(set_back), hour);
    }

    #[test]
    fn voice_controller_sweeps_expired_clips_periodically_while_it_runs() {
        let root = tempfile::tempdir().expect("tempdir");
        let dir = root.path().join("voice-captures");
        let (event_tx, _event_rx) = mpsc::channel();
        let _controller = AudioEntryController::spawn_with_capture(
            VoiceDesktopConfig {
                capture_dir: Some(dir.clone()),
                capture_sweep_interval: Duration::from_millis(20),
                ..test_voice_config(false)
            },
            event_tx,
            Arc::new(RecordingCommandRunner::default()),
            Arc::new(RecordingAudioCapture::new(audible_wav())),
        );
        // After the startup sweep, the store is dated as first swept a week
        // ago, and a clip whose transcription failed two days ago appears.
        let marker = dir.join(ah_voice::voice_captures::VOICE_CAPTURE_FIRST_SWEEP_MARKER);
        wait_until("the startup sweep", || marker.is_file());
        File::options()
            .write(true)
            .open(&marker)
            .and_then(|file| {
                file.set_modified(SystemTime::now() - Duration::from_secs(7 * 24 * 60 * 60))
            })
            .expect("date the first sweep");
        let expired = dir.join("hold-to-talk-1-1700000000000-0.wav");
        fs::write(&expired, audible_wav()).expect("write expired clip");
        File::options()
            .write(true)
            .open(&expired)
            .and_then(|file| {
                file.set_modified(SystemTime::now() - Duration::from_secs(2 * 24 * 60 * 60))
            })
            .expect("age the clip");

        wait_until("a periodic sweep of the expired clip", || !expired.exists());
    }

    #[test]
    fn voice_every_deleted_capture_is_logged() {
        let root = tempfile::tempdir().expect("tempdir");
        let (event_tx, _event_rx) = mpsc::channel();

        // A clip deleted once transcribed.
        let runner = Arc::new(PermissionProbeRunner::default());
        let config = VoiceDesktopConfig {
            max_capture_duration: Duration::from_secs(1),
            capture_dir: Some(root.path().join("transcribed")),
            ..VoiceDesktopConfig::default()
        };
        spawn_hold_to_talk_capture_with_capture(
            config,
            Arc::new(AtomicBool::new(false)),
            event_tx.clone(),
            runner.clone(),
            Arc::new(RecordingAudioCapture::new(audible_wav())),
        )
        .join()
        .expect("hold-to-talk worker joins");
        let transcribed = runner.probes()[0].path.clone();
        assert!(!transcribed.exists());
        assert_eq!(diagnostics_naming(&transcribed).len(), 1, "{transcribed:?}");

        // A clip the sweep deleted: its transcription failed two days ago,
        // in a store first swept a week ago.
        let store =
            VoiceCaptureStore::new(root.path().join("swept"), VoiceCaptureRetention::default());
        store
            .sweep_at(SystemTime::now() - Duration::from_secs(7 * 24 * 60 * 60))
            .expect("first sweep");
        let expired = store.write("hold-to-talk", &audible_wav()).expect("write clip");
        File::options()
            .write(true)
            .open(&expired)
            .and_then(|file| {
                file.set_modified(SystemTime::now() - Duration::from_secs(2 * 24 * 60 * 60))
            })
            .expect("age the clip");
        sweep_voice_captures(&store, &event_tx);
        assert!(!expired.exists());
        assert_eq!(diagnostics_naming(&expired).len(), 1, "{expired:?}");

        // The first start after upgrading keeps an older build's clips, and
        // says so.
        let legacy_dir = root.path().join("legacy");
        fs::create_dir(&legacy_dir).expect("create legacy dir");
        let legacy = legacy_dir.join("hold-to-talk-1-1600000000000.wav");
        fs::write(&legacy, audible_wav()).expect("write legacy clip");
        let store = VoiceCaptureStore::new(&legacy_dir, VoiceCaptureRetention::default());
        sweep_voice_captures(&store, &event_tx);
        assert!(legacy.exists(), "kept for the upgrade grace period");
        let grace = diagnostics_naming(&legacy_dir);
        assert!(
            grace.iter().any(|line| line.contains("keeping 1 voice capture(s)")),
            "{grace:?}"
        );
    }

    #[test]
    fn voice_always_on_announces_a_sent_clip_only_when_save_audio_keeps_it() {
        let root = tempfile::tempdir().expect("tempdir");
        let runner = Arc::new(PermissionProbeRunner::default());
        let (event_tx, event_rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let config = VoiceDesktopConfig {
            always_on_enabled: true,
            max_capture_duration: Duration::from_secs(1),
            save_audio: true,
            capture_dir: Some(root.path().join("voice-captures")),
            ..VoiceDesktopConfig::default()
        };

        let worker = spawn_always_on_listener_with_capture(
            config,
            stop.clone(),
            event_tx,
            runner.clone(),
            Arc::new(RecordingAudioCapture::new(audible_wav()).block_after_first_call()),
        );
        let events = wait_for_event(&event_rx, "the kept clip's announcement", |event| {
            matches!(event, AudioEntryEvent::Sent { .. })
        });
        stop.store(true, Ordering::SeqCst);
        worker.join().expect("always-on worker joins");

        let Some(AudioEntryEvent::Sent { wav_path }) = events.last() else {
            panic!("no announcement: {events:?}");
        };
        assert_eq!(runner.probes().len(), 1, "one hand-off of one clip");
        assert_eq!(
            &runner.probes()[0].path,
            wav_path,
            "the delivered clip is announced"
        );
        assert!(wav_path.exists(), "save_audio keeps the announced clip");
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
        let runner = Arc::new(RecordingCommandRunner::default());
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
        );

        let saw_sent = (0..100).any(|_| {
            if event_rx
                .recv_timeout(Duration::from_millis(25))
                .is_ok_and(|event| event == AudioEntryEvent::State(TrayAudioState::Sent))
            {
                return true;
            }
            false
        });
        stop.store(true, Ordering::SeqCst);
        worker.join().expect("always-on worker joins");

        assert!(saw_sent);
        assert_eq!(
            capture.selections().first(),
            Some(&AudioDeviceSelection::Name(
                "Fixture microphone".to_string()
            ))
        );
        assert_eq!(
            runner.calls().first().and_then(|(_, leader)| leader.as_deref()),
            Some("Harbor, please")
        );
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

    #[test]
    fn always_on_leader_rejection_passes_configured_phrase_and_returns_to_listening() {
        let mut log = TestLog::new(
            "always_on_leader_rejection_passes_configured_phrase_and_returns_to_listening",
        );
        let capture = Arc::new(RecordingAudioCapture::new(audible_wav()).block_after_first_call());
        let runner = Arc::new(RecordingCommandRunner::failing());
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
        let worker = spawn_always_on_listener_with_capture(
            config,
            stop.clone(),
            event_tx,
            runner.clone(),
            capture,
        );

        let mut events = wait_for_state(&event_rx, TrayAudioState::ListeningEnabled);
        events.extend(wait_for_state(&event_rx, TrayAudioState::Transmitting));
        events.extend(wait_for_state(&event_rx, TrayAudioState::ListeningEnabled));
        stop.store(true, Ordering::SeqCst);
        worker.join().expect("always-on worker joins");
        log.write(format!("leader_rejection_events={events:?}"));

        assert_eq!(runner.calls().len(), 1);
        assert_eq!(runner.calls()[0].1.as_deref(), Some("Jarvis, please"));
        assert!(
            !runner.calls()[0].0.exists(),
            "a rejected always-on capture must be deleted"
        );
        assert_eq!(
            states(&events),
            vec![
                TrayAudioState::ListeningEnabled,
                TrayAudioState::Processing,
                TrayAudioState::Transmitting,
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
}
