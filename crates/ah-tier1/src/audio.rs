// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Desktop audio entry for the Tier-1 launcher.
//!
//! Tier-1 captures audio and reports state, but hands the WAV payload to
//! `ah task --voice-prompt-file` so transcription, domain correction, intent
//! parsing, and Manager Agent routing stay in the same path as the CLI.

use std::{
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    process::{Command, ExitStatus, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use ah_voice::AudioDeviceSelection;
use anyhow::{Context, anyhow};

use crate::tray::TrayAudioState;

pub const HOLD_TO_TALK_HOTKEY_ENV_VAR: &str = "AH_TIER1_HOLD_TO_TALK_HOTKEY";
pub const ALWAYS_ON_AUDIO_ENV_VAR: &str = "AH_TIER1_ALWAYS_ON_AUDIO";
pub const VOICE_LEADER_ENV_VAR: &str = "AH_TIER1_VOICE_LEADER";
pub const VOICE_LEADER_SUFFIX_ENV_VAR: &str = "AH_TIER1_VOICE_LEADER_SUFFIX";
pub const VOICE_SILENCE_TIMEOUT_MS_ENV_VAR: &str = "AH_TIER1_VOICE_SILENCE_TIMEOUT_MS";
pub const VOICE_MAX_CAPTURE_SECONDS_ENV_VAR: &str = "AH_TIER1_VOICE_MAX_CAPTURE_SECONDS";
pub const VOICE_MICROPHONE_DEVICE_ENV_VAR: &str = "AH_TIER1_VOICE_MICROPHONE_DEVICE";
pub const VOICE_SAVE_AUDIO_ENV_VAR: &str = "AH_TIER1_VOICE_SAVE_AUDIO";

const DEFAULT_SILENCE_TIMEOUT: Duration = Duration::from_millis(1_500);
const DEFAULT_MAX_CAPTURE_DURATION: Duration = Duration::from_secs(120);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceDesktopConfig {
    pub hold_to_talk_hotkey: String,
    pub always_on_enabled: bool,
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
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AudioEntryEvent {
    State(TrayAudioState),
    Error(String),
    Sent { wav_path: PathBuf },
}

pub trait AudioCommandRunner: Send + Sync {
    fn run_voice_prompt_file(&self, wav_path: &Path) -> anyhow::Result<ExitStatus>;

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
}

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
}

#[derive(Debug, Clone)]
pub struct AhCliAudioCommandRunner {
    ah_bin: OsString,
}

impl AhCliAudioCommandRunner {
    pub fn from_env() -> Self {
        Self {
            ah_bin: std::env::var_os("AH_TIER1_AH_BIN").unwrap_or_else(|| OsString::from("ah")),
        }
    }
}

impl AudioCommandRunner for AhCliAudioCommandRunner {
    fn run_voice_prompt_file(&self, wav_path: &Path) -> anyhow::Result<ExitStatus> {
        Command::new(&self.ah_bin)
            .args(voice_prompt_file_args(wav_path, None))
            .stdin(Stdio::null())
            .status()
            .with_context(|| {
                format!(
                    "failed to run `{} task --voice-prompt-file {}`",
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
                    "failed to run `{} task --voice-prompt-file {} --voice-required-leader {:?}`",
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
    _thread: Option<Arc<thread::JoinHandle<()>>>,
}

impl AudioEntryController {
    pub fn spawn(
        config: VoiceDesktopConfig,
        event_tx: mpsc::Sender<AudioEntryEvent>,
        runner: Arc<dyn AudioCommandRunner>,
    ) -> Self {
        let (tx, rx) = mpsc::channel();
        let handle = thread::Builder::new()
            .name("ah-tier1-audio-entry".to_owned())
            .spawn(move || run_audio_entry_loop(config, rx, event_tx, runner))
            .expect("spawn Tier-1 audio entry loop");
        Self {
            tx,
            _thread: Some(Arc::new(handle)),
        }
    }

    #[doc(hidden)]
    pub fn from_sender_for_test(tx: mpsc::Sender<AudioEntryCommand>) -> Self {
        Self { tx, _thread: None }
    }

    pub fn send(&self, command: AudioEntryCommand) {
        let _ = self.tx.send(command);
    }
}

fn run_audio_entry_loop(
    config: VoiceDesktopConfig,
    rx: mpsc::Receiver<AudioEntryCommand>,
    event_tx: mpsc::Sender<AudioEntryEvent>,
    runner: Arc<dyn AudioCommandRunner>,
) {
    let mut active: Option<ActiveCapture> = None;
    let mut always_on_stop = None;
    if config.always_on_enabled {
        let _ = event_tx.send(AudioEntryEvent::State(TrayAudioState::ListeningEnabled));
        let stop = Arc::new(AtomicBool::new(false));
        let worker = spawn_always_on_listener(
            config.clone(),
            Arc::clone(&stop),
            event_tx.clone(),
            Arc::clone(&runner),
        );
        always_on_stop = Some(ActiveCapture { stop, worker });
    }

    while let Ok(command) = rx.recv() {
        match command {
            AudioEntryCommand::HoldToTalkPressed if active.is_some() => {
                let _ = event_tx.send(AudioEntryEvent::Error(
                    "audio capture is already active".to_owned(),
                ));
            }
            AudioEntryCommand::HoldToTalkPressed => {
                let stop = Arc::new(AtomicBool::new(false));
                let worker = spawn_hold_to_talk_capture(
                    config.clone(),
                    Arc::clone(&stop),
                    event_tx.clone(),
                    Arc::clone(&runner),
                );
                active = Some(ActiveCapture { stop, worker });
            }
            AudioEntryCommand::HoldToTalkReleased => {
                if let Some(capture) = active.take() {
                    capture.stop.store(true, Ordering::SeqCst);
                    let _ = capture.worker.join();
                    if config.always_on_enabled {
                        let _ =
                            event_tx.send(AudioEntryEvent::State(TrayAudioState::ListeningEnabled));
                    }
                }
            }
            AudioEntryCommand::HoldToTalkCancelled => {
                if let Some(capture) = active.take() {
                    capture.stop.store(true, Ordering::SeqCst);
                    let _ = capture.worker.join();
                    let _ = event_tx.send(AudioEntryEvent::State(TrayAudioState::Cancelled));
                    if config.always_on_enabled {
                        let _ =
                            event_tx.send(AudioEntryEvent::State(TrayAudioState::ListeningEnabled));
                    }
                }
            }
            AudioEntryCommand::StopAudioCapture => {
                if let Some(capture) = active.take() {
                    capture.stop.store(true, Ordering::SeqCst);
                    let _ = capture.worker.join();
                    let _ = event_tx.send(AudioEntryEvent::State(TrayAudioState::Cancelled));
                }
                if let Some(capture) = always_on_stop.take() {
                    capture.stop.store(true, Ordering::SeqCst);
                    let _ = capture.worker.join();
                }
                let _ = event_tx.send(AudioEntryEvent::State(TrayAudioState::Idle));
            }
        }
    }

    if let Some(capture) = always_on_stop.take() {
        capture.stop.store(true, Ordering::SeqCst);
        let _ = capture.worker.join();
    }
}

struct ActiveCapture {
    stop: Arc<AtomicBool>,
    worker: thread::JoinHandle<()>,
}

fn spawn_hold_to_talk_capture(
    config: VoiceDesktopConfig,
    stop: Arc<AtomicBool>,
    event_tx: mpsc::Sender<AudioEntryEvent>,
    runner: Arc<dyn AudioCommandRunner>,
) -> thread::JoinHandle<()> {
    spawn_hold_to_talk_capture_with_capture(
        config,
        stop,
        event_tx,
        runner,
        Arc::new(RealDesktopAudioCapture),
    )
}

fn spawn_hold_to_talk_capture_with_capture(
    config: VoiceDesktopConfig,
    stop: Arc<AtomicBool>,
    event_tx: mpsc::Sender<AudioEntryEvent>,
    runner: Arc<dyn AudioCommandRunner>,
    capture: Arc<dyn DesktopAudioCapture>,
) -> thread::JoinHandle<()> {
    thread::Builder::new()
        .name("ah-tier1-hold-to-talk".to_owned())
        .spawn(move || {
            let _ = event_tx.send(AudioEntryEvent::State(TrayAudioState::Capturing));
            let stop_requested = || stop.load(Ordering::SeqCst);
            let capture_result = capture.record_until_stopped(
                &config.microphone_device,
                config.max_capture_duration,
                &stop_requested,
            );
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

            let _ = event_tx.send(AudioEntryEvent::State(TrayAudioState::Processing));
            let wav_path = match write_capture_file(&wav_data) {
                Ok(path) => path,
                Err(err) => {
                    let _ = event_tx.send(AudioEntryEvent::State(TrayAudioState::Failed));
                    let _ = event_tx.send(AudioEntryEvent::Error(format!("{err:#}")));
                    return;
                }
            };

            let _ = event_tx.send(AudioEntryEvent::State(TrayAudioState::Transmitting));
            match runner.run_voice_prompt_file(&wav_path) {
                Ok(status) if status.success() => {
                    let _ = event_tx.send(AudioEntryEvent::State(TrayAudioState::Sent));
                    let _ = event_tx.send(AudioEntryEvent::Sent {
                        wav_path: wav_path.clone(),
                    });
                    if !config.save_audio {
                        let _ = fs::remove_file(&wav_path);
                    }
                }
                Ok(status) => {
                    let _ = event_tx.send(AudioEntryEvent::State(TrayAudioState::Failed));
                    let _ = event_tx.send(AudioEntryEvent::Error(format!(
                        "`ah task --voice-prompt-file` exited with {status}"
                    )));
                }
                Err(err) => {
                    let _ = event_tx.send(AudioEntryEvent::State(TrayAudioState::Failed));
                    let _ = event_tx.send(AudioEntryEvent::Error(format!("{err:#}")));
                }
            }
        })
        .expect("spawn Tier-1 hold-to-talk worker")
}

fn spawn_always_on_listener(
    config: VoiceDesktopConfig,
    stop: Arc<AtomicBool>,
    event_tx: mpsc::Sender<AudioEntryEvent>,
    runner: Arc<dyn AudioCommandRunner>,
) -> thread::JoinHandle<()> {
    spawn_always_on_listener_with_capture(
        config,
        stop,
        event_tx,
        runner,
        Arc::new(RealDesktopAudioCapture),
    )
}

fn spawn_always_on_listener_with_capture(
    config: VoiceDesktopConfig,
    stop: Arc<AtomicBool>,
    event_tx: mpsc::Sender<AudioEntryEvent>,
    runner: Arc<dyn AudioCommandRunner>,
    capture: Arc<dyn DesktopAudioCapture>,
) -> thread::JoinHandle<()> {
    thread::Builder::new()
        .name("ah-tier1-always-on-audio".to_owned())
        .spawn(move || {
            let capture_window = config
                .silence_timeout
                .saturating_add(Duration::from_secs(3))
                .max(Duration::from_secs(3))
                .min(config.max_capture_duration);
            let leader_phrase = config.leader_phrase();
            while !stop.load(Ordering::SeqCst) {
                let _ = event_tx.send(AudioEntryEvent::State(TrayAudioState::ListeningEnabled));
                let stop_requested = || stop.load(Ordering::SeqCst);
                let wav_data = match capture.record_until_stopped(
                    &config.microphone_device,
                    capture_window,
                    &stop_requested,
                ) {
                    Ok(wav_data) => wav_data,
                    Err(err) => {
                        let _ = event_tx.send(AudioEntryEvent::State(TrayAudioState::Failed));
                        let _ = event_tx.send(AudioEntryEvent::Error(format!("{err}")));
                        thread::sleep(Duration::from_secs(2));
                        continue;
                    }
                };
                if stop.load(Ordering::SeqCst) || wav_data_is_effectively_empty_or_silent(&wav_data)
                {
                    continue;
                }

                let _ = event_tx.send(AudioEntryEvent::State(TrayAudioState::Processing));
                let wav_path = match write_capture_file(&wav_data) {
                    Ok(path) => path,
                    Err(err) => {
                        let _ = event_tx.send(AudioEntryEvent::State(TrayAudioState::Failed));
                        let _ = event_tx.send(AudioEntryEvent::Error(format!("{err:#}")));
                        continue;
                    }
                };

                let _ = event_tx.send(AudioEntryEvent::State(TrayAudioState::Transmitting));
                match runner.run_voice_prompt_file_with_required_leader(&wav_path, &leader_phrase) {
                    Ok(status) if status.success() => {
                        let _ = event_tx.send(AudioEntryEvent::State(TrayAudioState::Sent));
                        let _ = event_tx.send(AudioEntryEvent::Sent {
                            wav_path: wav_path.clone(),
                        });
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
                if !config.save_audio {
                    let _ = fs::remove_file(&wav_path);
                }
            }
        })
        .expect("spawn Tier-1 always-on audio worker")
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

fn write_capture_file(wav_data: &[u8]) -> anyhow::Result<PathBuf> {
    let dir = audio_capture_dir();
    fs::create_dir_all(&dir)
        .with_context(|| format!("creating audio capture directory {}", dir.display()))?;
    let timestamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis();
    let path = dir.join(format!(
        "hold-to-talk-{}-{timestamp}.wav",
        std::process::id()
    ));
    fs::write(&path, wav_data)
        .with_context(|| format!("writing hold-to-talk capture {}", path.display()))?;
    Ok(path)
}

fn audio_capture_dir() -> PathBuf {
    dirs::cache_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("agent-harbor")
        .join("voice-captures")
}

pub fn strip_leader_phrase<'a>(transcript: &'a str, leader: &str, suffix: &str) -> Option<&'a str> {
    let normalized = transcript.trim_start();
    let lower = normalized.to_ascii_lowercase();
    let phrase = format!("{}, {}", leader.trim(), suffix.trim()).to_ascii_lowercase();
    let alt_phrase = format!("{} {}", leader.trim(), suffix.trim()).to_ascii_lowercase();

    for candidate in [phrase.as_str(), alt_phrase.as_str()] {
        if lower.starts_with(candidate) {
            let remainder = normalized[candidate.len()..]
                .trim_start_matches(|c: char| c == ',' || c == ':' || c == '-' || c.is_whitespace())
                .trim();
            return Some(remainder);
        }
    }

    None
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
    use std::process::ExitStatus;
    use std::sync::Mutex;
    use std::sync::atomic::AtomicUsize;

    struct RecordingAudioCapture {
        wav_data: Vec<u8>,
        selections: Mutex<Vec<AudioDeviceSelection>>,
        calls: AtomicUsize,
        block_after_first_call: bool,
    }

    impl RecordingAudioCapture {
        fn new(wav_data: Vec<u8>) -> Self {
            Self {
                wav_data,
                selections: Mutex::new(Vec::new()),
                calls: AtomicUsize::new(0),
                block_after_first_call: false,
            }
        }

        fn block_after_first_call(mut self) -> Self {
            self.block_after_first_call = true;
            self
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
            if self.block_after_first_call && call > 0 {
                while !stop_requested() {
                    thread::sleep(Duration::from_millis(5));
                }
                return ah_voice::AudioRecorder::encode_wav(&[], 16_000).map_err(Into::into);
            }
            Ok(self.wav_data.clone())
        }
    }

    #[derive(Default)]
    struct RecordingCommandRunner {
        calls: Mutex<Vec<(PathBuf, Option<String>)>>,
    }

    impl RecordingCommandRunner {
        fn calls(&self) -> Vec<(PathBuf, Option<String>)> {
            self.calls.lock().expect("runner calls lock").clone()
        }
    }

    impl AudioCommandRunner for RecordingCommandRunner {
        fn run_voice_prompt_file(&self, wav_path: &Path) -> anyhow::Result<ExitStatus> {
            self.calls
                .lock()
                .expect("runner calls lock")
                .push((wav_path.to_path_buf(), None));
            Ok(success_status())
        }

        fn run_voice_prompt_file_with_required_leader(
            &self,
            wav_path: &Path,
            leader_phrase: &str,
        ) -> anyhow::Result<ExitStatus> {
            self.calls
                .lock()
                .expect("runner calls lock")
                .push((wav_path.to_path_buf(), Some(leader_phrase.to_string())));
            Ok(success_status())
        }
    }

    #[cfg(unix)]
    fn success_status() -> ExitStatus {
        use std::os::unix::process::ExitStatusExt;
        ExitStatus::from_raw(0)
    }

    #[cfg(windows)]
    fn success_status() -> ExitStatus {
        use std::os::windows::process::ExitStatusExt;
        ExitStatus::from_raw(0)
    }

    #[test]
    fn strips_configurable_leader_phrase() {
        assert_eq!(
            strip_leader_phrase("Harbor, please check the build", "Harbor", "please"),
            Some("check the build")
        );
        assert_eq!(
            strip_leader_phrase("Jarvis please run tests", "Jarvis", "please"),
            Some("run tests")
        );
        assert_eq!(
            strip_leader_phrase("Computer, deploy", "Harbor", "please"),
            None
        );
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
        assert!(event_rx.try_iter().any(|event| matches!(event, AudioEntryEvent::Sent { .. })));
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
                .is_ok_and(|event| matches!(event, AudioEntryEvent::Sent { .. }))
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
}
