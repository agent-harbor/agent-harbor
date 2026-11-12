// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Local TTS backends and artifact persistence.

use crate::backend::{
    AudioFormat, AudioOutput, BackendAvailability, TtsBackend, TtsCapabilities, TtsOptions,
    TtsVoiceInfo,
};
use crate::config::VoiceBackendDefinition;
use crate::recorder::AudioRecorder;
use crate::{Result, VoiceError};
use ah_process_output::ReliableOutput;
use ah_process_output::ReliableWaitWithOutput;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::ffi::OsStr;
use std::fs;
use std::io::Cursor;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

pub const SYSTEM_TTS_ID: &str = "system-tts";
pub const PIPER_TTS_ID: &str = "piper";

/// Metadata for a persisted synthesized audio artifact.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SynthesisArtifact {
    pub backend_id: String,
    pub path: PathBuf,
    pub bytes: usize,
    pub sample_rate_hz: u32,
    pub channels: u16,
    pub duration_ms: u64,
    pub voice: Option<String>,
    pub original_text_hash: String,
    pub adapted_text_hash: String,
}

/// Persist synthesized WAV audio and return deterministic debug metadata.
pub fn persist_synthesis_artifact(
    output: &AudioOutput,
    path: &Path,
    original_text: &str,
    adapted_text: &str,
    voice: Option<String>,
) -> Result<SynthesisArtifact> {
    if output.format != AudioFormat::Wav {
        return Err(VoiceError::Recording(
            "only WAV synthesis artifacts are currently supported".to_string(),
        ));
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, &output.data)?;
    Ok(SynthesisArtifact {
        backend_id: output.backend_id.clone(),
        path: path.to_path_buf(),
        bytes: output.data.len(),
        sample_rate_hz: output.sample_rate_hz,
        channels: output.channels,
        duration_ms: output.duration_ms,
        voice,
        original_text_hash: blake3::hash(original_text.as_bytes()).to_hex().to_string(),
        adapted_text_hash: blake3::hash(adapted_text.as_bytes()).to_hex().to_string(),
    })
}

/// Build a predictable artifact path from text and backend metadata.
pub fn default_synthesis_artifact_path(
    artifact_dir: &Path,
    backend_id: &str,
    adapted_text: &str,
) -> PathBuf {
    let hash = blake3::hash(adapted_text.as_bytes()).to_hex().to_string();
    artifact_dir.join(format!(
        "synth-{}-{}.wav",
        sanitize_path_component(backend_id),
        &hash[..16]
    ))
}

/// TTS backend that shells out to an artifact-capable platform synthesizer.
#[derive(Debug, Clone)]
pub struct SystemTtsBackend {
    voice: Option<String>,
    command: Option<PathBuf>,
}

impl Default for SystemTtsBackend {
    fn default() -> Self {
        Self {
            voice: None,
            command: detect_system_tts_command(),
        }
    }
}

impl SystemTtsBackend {
    /// Create a backend from validated voice config.
    pub fn from_backend_definition(definition: &VoiceBackendDefinition) -> Self {
        let command = definition
            .runtime
            .as_deref()
            .map(PathBuf::from)
            .or_else(detect_system_tts_command);
        Self {
            voice: definition.voice.clone(),
            command,
        }
    }

    /// Create a backend for tests or direct CLI flags.
    pub fn with_command(command: impl Into<PathBuf>, voice: Option<String>) -> Self {
        Self {
            voice,
            command: Some(command.into()),
        }
    }

    fn command_kind(&self) -> Option<SystemTtsCommandKind> {
        self.command.as_deref().and_then(SystemTtsCommandKind::from_path)
    }
}

#[async_trait]
impl TtsBackend for SystemTtsBackend {
    fn id(&self) -> &str {
        SYSTEM_TTS_ID
    }

    fn capabilities(&self) -> TtsCapabilities {
        TtsCapabilities {
            backend_id: SYSTEM_TTS_ID.to_string(),
            voices: vec![self.voice.clone().unwrap_or_else(|| "system-default".to_string())],
            output_formats: vec![AudioFormat::Wav],
            requires_model: false,
            deterministic: false,
        }
    }

    fn availability(&self) -> BackendAvailability {
        let Some(command) = self.command.as_deref() else {
            return BackendAvailability::Unavailable {
                reason: "no artifact-capable system TTS command found on PATH".to_string(),
            };
        };
        if !command_exists(command) {
            return BackendAvailability::Unavailable {
                reason: format!("system TTS command not found: {}", command.display()),
            };
        }
        if self.command_kind().is_none() {
            return BackendAvailability::Unavailable {
                reason: format!(
                    "unsupported system TTS command for WAV artifacts: {}",
                    command.display()
                ),
            };
        }
        BackendAvailability::Available
    }

    async fn synthesize(&self, text: &str, options: TtsOptions) -> Result<AudioOutput> {
        ensure_available(&self.availability())?;
        let command = self.command.as_deref().expect("availability checked command");
        let kind = self.command_kind().expect("availability checked command kind");
        let output_path = temp_wav_path(SYSTEM_TTS_ID);
        run_system_tts_command(
            kind,
            command,
            &output_path,
            text,
            options.voice.or(self.voice.clone()),
        )?;
        read_synthesized_wav(SYSTEM_TTS_ID, &output_path)
    }
}

/// Piper command-line TTS backend.
#[derive(Debug, Clone)]
pub struct PiperTtsBackend {
    binary: Option<PathBuf>,
    model_path: Option<PathBuf>,
    voice: Option<String>,
}

impl PiperTtsBackend {
    /// Create a backend from validated voice config.
    ///
    /// The Piper executable and voice model are resolved with this precedence:
    ///   1. The explicit `runtime` / `model` paths from the voice config.
    ///   2. `piper` on `PATH` / a configured model path.
    ///   3. The Piper runtime and voice model bundled with an installed
    ///      Agent Harbor package (see [`crate::bundled`]). This lets local TTS
    ///      work for a fresh installer install with no extra setup.
    pub fn from_backend_definition(definition: &VoiceBackendDefinition) -> Self {
        Self {
            binary: definition
                .runtime
                .as_deref()
                .map(PathBuf::from)
                .or_else(|| find_on_path("piper"))
                .or_else(crate::bundled::bundled_piper_executable),
            model_path: definition
                .model
                .as_deref()
                .map(PathBuf::from)
                .or_else(crate::bundled::bundled_piper_voice_model),
            voice: definition.voice.clone(),
        }
    }

    /// Create a backend for tests or direct CLI flags.
    pub fn from_paths(
        binary: Option<PathBuf>,
        model_path: Option<PathBuf>,
        voice: Option<String>,
    ) -> Self {
        Self {
            binary: binary
                .or_else(|| find_on_path("piper"))
                .or_else(crate::bundled::bundled_piper_executable),
            model_path: model_path.or_else(crate::bundled::bundled_piper_voice_model),
            voice,
        }
    }
}

#[async_trait]
impl TtsBackend for PiperTtsBackend {
    fn id(&self) -> &str {
        PIPER_TTS_ID
    }

    fn capabilities(&self) -> TtsCapabilities {
        TtsCapabilities {
            backend_id: PIPER_TTS_ID.to_string(),
            voices: vec![self.voice.clone().unwrap_or_else(|| "piper-model".to_string())],
            output_formats: vec![AudioFormat::Wav],
            requires_model: true,
            deterministic: true,
        }
    }

    fn availability(&self) -> BackendAvailability {
        let Some(binary) = self.binary.as_deref() else {
            return BackendAvailability::Unavailable {
                reason: "piper binary not found on PATH and no runtime path configured".to_string(),
            };
        };
        if !command_exists(binary) {
            return BackendAvailability::Unavailable {
                reason: format!("piper binary not found: {}", binary.display()),
            };
        }
        let Some(model_path) = self.model_path.as_deref() else {
            return BackendAvailability::Unavailable {
                reason: "piper model path is not configured".to_string(),
            };
        };
        if !model_path.exists() {
            return BackendAvailability::Unavailable {
                reason: format!("piper model file not found: {}", model_path.display()),
            };
        }
        BackendAvailability::Available
    }

    async fn synthesize(&self, text: &str, _options: TtsOptions) -> Result<AudioOutput> {
        ensure_available(&self.availability())?;
        let binary = self.binary.as_deref().expect("availability checked binary");
        let model_path = self.model_path.as_deref().expect("availability checked model");
        let output_path = temp_wav_path(PIPER_TTS_ID);
        let mut child = Command::new(binary)
            .arg("--model")
            .arg(model_path)
            .arg("--output_file")
            .arg(&output_path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        child
            .stdin
            .as_mut()
            .expect("piper stdin configured")
            .write_all(text.as_bytes())?;
        let output = child.reliable_wait_with_output()?;
        if !output.status.success() {
            return Err(VoiceError::Recording(format!(
                "piper synthesis failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        read_synthesized_wav(PIPER_TTS_ID, &output_path)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SystemTtsCommandKind {
    Say,
    Espeak,
    Pico2Wave,
}

impl SystemTtsCommandKind {
    fn from_path(path: &Path) -> Option<Self> {
        match path.file_name().and_then(OsStr::to_str) {
            Some("say") => Some(Self::Say),
            Some("espeak") | Some("espeak-ng") => Some(Self::Espeak),
            Some("pico2wave") => Some(Self::Pico2Wave),
            _ => None,
        }
    }
}

fn run_system_tts_command(
    kind: SystemTtsCommandKind,
    command: &Path,
    output_path: &Path,
    text: &str,
    voice: Option<String>,
) -> Result<()> {
    let mut cmd = Command::new(command);
    match kind {
        SystemTtsCommandKind::Say => {
            cmd.args(["--file-format=WAVE", "-o"]).arg(output_path);
            if let Some(voice) = voice {
                cmd.args(["-v", &voice]);
            }
            cmd.arg(text);
        }
        SystemTtsCommandKind::Espeak => {
            cmd.arg("-w").arg(output_path);
            if let Some(voice) = voice {
                cmd.args(["-v", &voice]);
            }
            cmd.arg(text);
        }
        SystemTtsCommandKind::Pico2Wave => {
            cmd.arg("-w").arg(output_path);
            if let Some(voice) = voice {
                cmd.args(["-l", &voice]);
            }
            cmd.arg(text);
        }
    }

    let output = cmd.reliable_output()?;
    if output.status.success() {
        Ok(())
    } else {
        Err(VoiceError::Recording(format!(
            "system TTS command failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )))
    }
}

fn read_synthesized_wav(backend_id: &str, path: &Path) -> Result<AudioOutput> {
    let data = fs::read(path)?;
    let spec = hound::WavReader::new(Cursor::new(&data))
        .map_err(|e| VoiceError::Recording(format!("WAV decode error: {e}")))?
        .spec();
    let (samples, sample_rate_hz) = AudioRecorder::decode_wav(&data)?;
    let _ = fs::remove_file(path);
    let channels = spec.channels.max(1);
    let frame_count = samples.len() / usize::from(channels);
    let duration_ms = if sample_rate_hz == 0 {
        0
    } else {
        ((frame_count as u128 * 1_000) / u128::from(sample_rate_hz)) as u64
    };
    Ok(AudioOutput {
        data,
        format: AudioFormat::Wav,
        sample_rate_hz,
        channels,
        duration_ms,
        backend_id: backend_id.to_string(),
    })
}

fn ensure_available(availability: &BackendAvailability) -> Result<()> {
    match availability {
        BackendAvailability::Available => Ok(()),
        BackendAvailability::Unavailable { reason } => Err(VoiceError::Config(format!(
            "TTS backend unavailable: {reason}"
        ))),
    }
}

fn detect_system_tts_command() -> Option<PathBuf> {
    ["say", "espeak-ng", "espeak", "pico2wave"].into_iter().find_map(find_on_path)
}

fn command_exists(path: &Path) -> bool {
    if path.components().count() > 1 {
        is_executable_file(path)
    } else {
        path.file_name().and_then(OsStr::to_str).and_then(find_on_path).is_some()
    }
}

/// Resolve a bare program name on `PATH`, or accept an explicit path as-is.
///
/// # Why `which` rather than a hand-rolled `PATH` join
///
/// This used to walk `PATH` itself with `dir.join(binary)`. That silently
/// assumes the file on disk is named exactly like the program, which is true
/// on Unix and false on Windows, where the executable is `piper.exe` while the
/// configured backend still names it `piper`. A join-based walk therefore
/// reported "piper binary not found on PATH" on a Windows host with Piper
/// installed — the backend was unavailable for a reason that had nothing to do
/// with Piper. The old walk's Windows executability check was also vacuous
/// (`is_executable_metadata` returned `true` for any file, including a
/// `piper.txt` sitting next to the real binary).
///
/// [`which::which`] applies `%PATHEXT%` on Windows and the mode-bit check on
/// Unix, so the same call is correct on both.
fn find_on_path(binary: &str) -> Option<PathBuf> {
    let path = Path::new(binary);
    if path.components().count() > 1 {
        return path.exists().then(|| path.to_path_buf());
    }
    which::which(binary).ok()
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(metadata) = fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    is_executable_metadata(&metadata)
}

#[cfg(unix)]
fn is_executable_metadata(metadata: &fs::Metadata) -> bool {
    metadata.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn is_executable_metadata(_metadata: &fs::Metadata) -> bool {
    true
}

fn temp_wav_path(backend_id: &str) -> PathBuf {
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    std::env::temp_dir().join(format!(
        "agent-harbor-{}-{}-{timestamp}.wav",
        sanitize_path_component(backend_id),
        std::process::id()
    ))
}

fn sanitize_path_component(input: &str) -> String {
    input
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                ch
            } else {
                '-'
            }
        })
        .collect()
}

#[allow(dead_code)]
fn _assert_voice_info_send_sync(_: &TtsVoiceInfo) {}

#[cfg(test)]
mod path_resolution_tests {
    use super::*;

    /// Restores an environment variable when dropped, so a test that has to
    /// rewrite `PATH` cannot leak that into any test that follows.
    struct EnvVarGuard {
        key: &'static str,
        original: Option<std::ffi::OsString>,
    }

    impl EnvVarGuard {
        fn set(key: &'static str, value: impl AsRef<OsStr>) -> Self {
            let original = std::env::var_os(key);
            std::env::set_var(key, value);
            Self { key, original }
        }
    }

    impl Drop for EnvVarGuard {
        fn drop(&mut self) {
            match &self.original {
                Some(value) => std::env::set_var(self.key, value),
                None => std::env::remove_var(self.key),
            }
        }
    }

    /// REGRESSION: a bare backend name must resolve to the platform's real
    /// executable file name, and a non-executable file must never be mistaken
    /// for the backend.
    ///
    /// `find_on_path` used to walk `PATH` with `dir.join(binary)`, which
    /// assumes the on-disk name equals the program name. Two consequences,
    /// both exercised here:
    ///
    /// 1. On Windows the Piper install is `piper.exe` while the backend asks
    ///    for `piper`, so the join found nothing and `PiperBackend::availability`
    ///    reported "piper binary not found on PATH" with Piper installed.
    /// 2. The walk's executability test was `is_executable_metadata`, which on
    ///    Windows returns `true` for *any* file — so a stray extension-less
    ///    `piper` data file on `PATH` was accepted as the backend.
    ///
    /// Both assertions hold on every platform for the fixed code. The old code
    /// fails both on Windows; on Unix, where the file name *is* the program
    /// name and mode bits are checked, it satisfied them already — the defect
    /// was Windows-specific, and this test is the cross-platform statement of
    /// the contract it violated.
    #[test]
    #[serial_test::serial]
    fn bare_backend_name_resolves_to_the_platform_executable() {
        let tmp = tempfile::tempdir().expect("temp hermetic PATH dir");

        // Plant a real, executable file under the name a Piper install would
        // have on this platform. Copying the running test binary carries the
        // Unix mode bits, so the fixture needs no platform-specific chmod.
        let planted = tmp.path().join(format!("piper{}", std::env::consts::EXE_SUFFIX));
        fs::copy(std::env::current_exe().expect("test binary path"), &planted)
            .expect("plant fake piper on the hermetic PATH");

        // A same-named, non-executable decoy: bytes on disk, not a program.
        fs::write(tmp.path().join("piper-decoy"), b"not an executable")
            .expect("plant non-executable decoy");

        let _path = EnvVarGuard::set("PATH", tmp.path());

        let resolved = find_on_path("piper")
            .expect("`piper` must resolve from the hermetic PATH by its bare name");
        assert_eq!(
            resolved.file_name().expect("resolved path has a file name"),
            planted.file_name().expect("planted path has a file name"),
            "the bare name must resolve to the real on-disk executable"
        );
        assert!(
            command_exists(Path::new("piper")),
            "`command_exists` must agree that the planted piper is present"
        );

        assert!(
            find_on_path("piper-decoy").is_none(),
            "a non-executable file must not be accepted as a TTS backend"
        );
    }

    /// An absent backend stays absent — the probe must distinguish "not
    /// installed" from "could not look".
    #[test]
    #[serial_test::serial]
    fn absent_backend_does_not_resolve() {
        let tmp = tempfile::tempdir().expect("temp empty PATH dir");
        let _path = EnvVarGuard::set("PATH", tmp.path());

        assert!(find_on_path("piper").is_none(), "empty PATH has no piper");
        assert!(
            detect_system_tts_command().is_none(),
            "empty PATH has no system TTS command"
        );
    }
}
