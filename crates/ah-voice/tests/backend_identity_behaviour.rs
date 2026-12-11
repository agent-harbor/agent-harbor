// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Backend identity and resolution behaviour of the default-feature `ah-voice`
//! build: the stable ids backends register and report under (`system-tts` and
//! the `TranscriptionProvider` compatibility id), the bundled Piper voice found
//! through `AH_VOICE_MODELS_DIR`, the Sherpa ONNX TTS expansion of a model
//! directory into the files inside it, the file name a synthesis artifact gets
//! from its backend id, and the errors `VoiceChannel::receive_voice` returns
//! instead of a transcript when it cannot record or cannot use its Whisper
//! model. These tests were added to kill surviving cargo-mutants mutants in the
//! `bundled`, `channel`, `sherpa_onnx_tts`, `transcription` and `tts` modules.

use ah_voice::backend::{BackendAvailability, TtsBackend};
use ah_voice::channel::VoiceChannel;
use ah_voice::config::VoiceBackendDefinition;
use ah_voice::{
    AudioRecorder, KOKORO_TTS_ID, PiperTtsBackend, SYSTEM_TTS_ID, SherpaOnnxTtsBackend,
    SystemTtsBackend, TranscriptionProvider, VOICE_MODELS_DIR_ENV, VoiceBackendRegistry,
    VoiceConfig, VoiceError, bundled_piper_voice_model, default_synthesis_artifact_path,
};
use std::ffi::OsString;
use std::fs::{File, create_dir_all};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(test_name: &str) -> Self {
        let dir = std::env::temp_dir().join("agent-harbor-test-logs/ah-voice-backend-identity");
        create_dir_all(&dir).expect("create test log directory");
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system time after epoch")
            .as_nanos();
        let path = dir.join(format!("{test_name}-{timestamp}.log"));
        let mut file = File::create(&path).expect("create test log");
        writeln!(file, "test={test_name}").expect("write test log header");
        Self { path, file }
    }

    fn record(&mut self, message: impl AsRef<str>) {
        writeln!(self.file, "{}", message.as_ref()).expect("write test log");
    }
}

/// Points `AH_VOICE_MODELS_DIR` at a test bundle while the guard lives and
/// restores the previous value when it is dropped, also when an assertion
/// panics, so the override cannot leak into a later test. Only
/// `#[serial_test::serial]` tests create one: the process environment is global.
struct VoiceModelsDirGuard {
    original: Option<OsString>,
}

impl VoiceModelsDirGuard {
    fn set(bundle_root: &Path) -> Self {
        let original = std::env::var_os(VOICE_MODELS_DIR_ENV);
        std::env::set_var(VOICE_MODELS_DIR_ENV, bundle_root);
        Self { original }
    }
}

impl Drop for VoiceModelsDirGuard {
    fn drop(&mut self) {
        match self.original.take() {
            Some(value) => std::env::set_var(VOICE_MODELS_DIR_ENV, value),
            None => std::env::remove_var(VOICE_MODELS_DIR_ENV),
        }
    }
}

/// Where `bundled_piper_voice_model` documents the provisioned Lessac voice:
/// `voice-models/piper/voices/en_US-lessac-medium.onnx` under the bundle root.
fn lessac_voice_path(bundle_root: &Path) -> PathBuf {
    bundle_root.join("piper").join("voices").join("en_US-lessac-medium.onnx")
}

/// Creates a bundle root whose `piper/voices/` holds the Lessac voice's JSON
/// sidecar and, when `with_voice` is set, the `.onnx` voice itself.
fn piper_bundle(with_voice: bool) -> tempfile::TempDir {
    let bundle = tempfile::tempdir().expect("create bundled voice-models dir");
    let voice = lessac_voice_path(bundle.path());
    let voices_dir = voice.parent().expect("the voice path has a parent directory");
    create_dir_all(voices_dir).expect("create the bundled piper voices dir");
    std::fs::write(voices_dir.join("en_US-lessac-medium.onnx.json"), b"{}")
        .expect("write the voice's JSON sidecar");
    if with_voice {
        std::fs::write(&voice, b"fixture piper voice").expect("write the bundled piper voice");
    }
    bundle
}

/// Writes a placeholder runtime that the TTS availability probe accepts as an
/// executable file. The tests only ask for availability; nothing runs it.
fn write_executable_stub(path: &Path) -> PathBuf {
    std::fs::write(path, b"#!/bin/sh\nexit 1\n").expect("write the runtime stub");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
            .expect("mark the runtime stub executable");
    }
    path.to_path_buf()
}

/// The `kokoro` entry of the checked-in `configs/voice/local-models.toml`,
/// with `model` pointing at `model`.
fn kokoro_definition(model: &Path) -> VoiceBackendDefinition {
    VoiceBackendDefinition {
        id: KOKORO_TTS_ID.to_string(),
        kind: Some("sherpa-onnx-tts".to_string()),
        model_family: Some("kokoro".to_string()),
        model: Some(model.to_str().expect("the temp model path is UTF-8").to_string()),
        voice: Some("af_heart".to_string()),
        speaker_id: Some(3),
        language: Some("en".to_string()),
        ..VoiceBackendDefinition::default()
    }
}

/// A compatibility transcription provider that only implements `transcribe`,
/// as a call site that predates `AsrBackend` would.
struct PlainTextProvider;

impl TranscriptionProvider for PlainTextProvider {
    fn transcribe(&self, _wav_data: &[u8]) -> ah_voice::Result<String> {
        Ok("open the dashboard".to_string())
    }
}

/// `bundled_piper_voice_model` returns the voice only "when present". A bundle
/// root chosen through `AH_VOICE_MODELS_DIR` whose `piper/voices/` holds only
/// the JSON sidecar has no Piper voice, so the resolver must report none and
/// leave the caller to its other model sources.
// Kills: src/bundled.rs:102 bundled_piper_voice_model -> Some(Default::default())
#[test]
#[serial_test::serial]
fn bundled_piper_voice_model_is_none_when_the_bundle_lacks_the_voice() {
    let mut log = TestLog::new("bundled_piper_voice_model_is_none_when_the_bundle_lacks_the_voice");
    let bundle = piper_bundle(false);

    let resolved = {
        let _models_dir = VoiceModelsDirGuard::set(bundle.path());
        bundled_piper_voice_model()
    };
    log.record(format!(
        "bundle={} resolved={resolved:?}",
        bundle.path().display()
    ));

    assert!(
        resolved.is_none(),
        "a bundle without the .onnx voice has no Piper voice, got {resolved:?}, log={}",
        log.path.display()
    );
}

/// With the provisioned voice in the bundle, the resolver returns exactly the
/// documented `voice-models/piper/voices/en_US-lessac-medium.onnx` path.
// Kills: src/bundled.rs:102 bundled_piper_voice_model -> Some(Default::default())
#[test]
#[serial_test::serial]
fn bundled_piper_voice_model_resolves_the_provisioned_lessac_voice() {
    let mut log = TestLog::new("bundled_piper_voice_model_resolves_the_provisioned_lessac_voice");
    let bundle = piper_bundle(true);
    let expected = lessac_voice_path(bundle.path());

    let resolved = {
        let _models_dir = VoiceModelsDirGuard::set(bundle.path());
        bundled_piper_voice_model()
    };
    log.record(format!(
        "expected={} resolved={resolved:?}",
        expected.display()
    ));

    assert_eq!(
        resolved.as_deref(),
        Some(expected.as_path()),
        "the provisioned Lessac voice must be resolved, log={}",
        log.path.display()
    );
}

/// `PiperTtsBackend` falls back to the voice bundled with an installed package
/// when no model is configured, which "lets local TTS work for a fresh
/// installer install with no extra setup": with an explicit runtime and the
/// voice in the bundle, the backend is available.
// Kills: src/bundled.rs:102 bundled_piper_voice_model -> Some(Default::default())
#[test]
#[serial_test::serial]
fn piper_backend_falls_back_to_the_bundled_voice_model() {
    let mut log = TestLog::new("piper_backend_falls_back_to_the_bundled_voice_model");
    let bundle = piper_bundle(true);
    let runtime_dir = tempfile::tempdir().expect("create piper runtime dir");
    let runtime = write_executable_stub(&runtime_dir.path().join("piper"));

    let availability = {
        let _models_dir = VoiceModelsDirGuard::set(bundle.path());
        PiperTtsBackend::from_paths(Some(runtime), None, None).availability()
    };
    log.record(format!(
        "bundle={} availability={availability:?}",
        bundle.path().display()
    ));

    assert_eq!(
        availability,
        BackendAvailability::Available,
        "piper must use the bundled voice when no model is configured, log={}",
        log.path.display()
    );
}

/// `VoiceChannel::receive_voice` returns a transcript of recorded audio. When
/// the recorder rejects the duration (negative or not finite) nothing was
/// recorded, so the call must fail with that recording error, never return
/// text.
// Kills: src/channel.rs:39 VoiceChannel::receive_voice -> Ok("xyzzy".into())
#[test]
fn voice_channel_rejects_invalid_durations_as_recording_errors() {
    let mut log = TestLog::new("voice_channel_rejects_invalid_durations_as_recording_errors");
    let channel = VoiceChannel::new();

    for duration_secs in [-1.0_f32, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let result = channel.receive_voice(duration_secs);
        log.record(format!("duration_secs={duration_secs} result={result:?}"));
        assert!(
            matches!(result, Err(VoiceError::Recording(_))),
            "duration {duration_secs} must fail as a recording error, got {result:?}, log={}",
            log.path.display()
        );
    }
}

/// Before transcribing, `receive_voice` resolves "whichever model the
/// installed package bundled (falling back to tiny for developer builds)" and
/// fails when that model is unusable. A zero-length recording needs no audio
/// device, so only the model step is exercised: an empty bundled `whisper/`
/// directory must report the missing tiny model at its bundled path, and a
/// bundled `ggml-base.bin` that fails its pinned checksum must be reported as
/// that bundled base model.
// Kills: src/channel.rs:39 VoiceChannel::receive_voice -> Ok("xyzzy".into())
#[test]
#[serial_test::serial]
fn voice_channel_reports_the_bundled_whisper_model_it_cannot_use() {
    let mut log = TestLog::new("voice_channel_reports_the_bundled_whisper_model_it_cannot_use");
    let bundle = tempfile::tempdir().expect("create bundled voice-models dir");
    let whisper_dir = bundle.path().join("whisper");
    create_dir_all(&whisper_dir).expect("create the bundled whisper dir");
    let channel = VoiceChannel::new();
    let _models_dir = VoiceModelsDirGuard::set(bundle.path());

    let tiny_path = whisper_dir.join("ggml-tiny.bin").display().to_string();
    let missing = channel.receive_voice(0.0);
    log.record(format!("empty bundle: {missing:?}"));
    assert!(
        matches!(&missing, Err(VoiceError::Model(message)) if message.contains(&tiny_path)),
        "an empty bundle must report the missing tiny model at {tiny_path}, got {missing:?}, \
         log={}",
        log.path.display()
    );

    let base_path = whisper_dir.join("ggml-base.bin");
    std::fs::write(&base_path, b"not a whisper model").expect("write a corrupt bundled model");
    let base_path = base_path.display().to_string();
    let corrupt = channel.receive_voice(0.0);
    log.record(format!("bundled base: {corrupt:?}"));
    assert!(
        matches!(&corrupt, Err(VoiceError::Model(message)) if message.contains(&base_path)),
        "the bundled base model must be the one reported at {base_path}, got {corrupt:?}, \
         log={}",
        log.path.display()
    );
}

/// `TranscriptionProvider::backend_id` is the "stable backend id for
/// structured compatibility results": a provider that implements only
/// `transcribe` inherits the trait's `transcription-provider` id, and
/// `transcribe_structured` attributes its wrapped plain-text result to it.
// Kills: src/transcription.rs:16 TranscriptionProvider::backend_id -> "xyzzy"
#[test]
fn transcription_provider_default_id_is_the_stable_compatibility_id() {
    let mut log = TestLog::new("transcription_provider_default_id_is_the_stable_compatibility_id");
    let wav = AudioRecorder::encode_wav(&[0.0; 160], 16_000).expect("encode a silent WAV");
    let provider = PlainTextProvider;

    let transcript = provider
        .transcribe_structured(&wav)
        .expect("a compatibility provider yields a structured transcript");
    log.record(format!(
        "backend_id={} transcript={transcript:?}",
        provider.backend_id()
    ));

    assert_eq!(
        provider.backend_id(),
        "transcription-provider",
        "log={}",
        log.path.display()
    );
    assert_eq!(
        transcript.backend_id,
        "transcription-provider",
        "log={}",
        log.path.display()
    );
    assert_eq!(transcript.text, "open the dashboard");
    assert_eq!(
        transcript.segments.len(),
        1,
        "plain text becomes one segment, log={}",
        log.path.display()
    );
}

/// `system-tts` is the spec's id for OS speech synthesis
/// (Voice-Backend-System.md § Local TTS Backends) and `TtsBackend::id` is the
/// "stable backend id": a config entry `id = "system-tts"` must be found in the
/// registry under that id, and the backend must report the same id it
/// advertises in its capabilities and voice listing.
// Kills: src/tts.rs:135 <impl TtsBackend for SystemTtsBackend>::id -> ""
#[test]
fn system_tts_backend_registers_under_its_stable_id() {
    let mut log = TestLog::new("system_tts_backend_registers_under_its_stable_id");
    let config = VoiceConfig::from_toml_str(
        r#"
[voice]
enabled = true

[voice.pipeline]
default_asr = "fixture-asr"
default_tts = "system-tts"

[[voice.backends.asr]]
id = "fixture-asr"
kind = "fixture"

[[voice.backends.tts]]
id = "system-tts"
kind = "system"
runtime = "/definitely/missing/espeak-ng"
voice = "en-us"
"#,
    )
    .expect("the system TTS config parses");
    let registry = VoiceBackendRegistry::tts_from_config(&config).expect("TTS registry builds");

    let backend = registry.tts(SYSTEM_TTS_ID);
    log.record(format!(
        "registered under {SYSTEM_TTS_ID}: {}",
        backend.is_some()
    ));
    let backend = backend.unwrap_or_else(|| {
        panic!(
            "system TTS must be registered under {SYSTEM_TTS_ID}, log={}",
            log.path.display()
        )
    });
    let capabilities = backend.capabilities();
    let voices = backend.voices();
    log.record(format!(
        "id={} capabilities={capabilities:?} voices={voices:?}",
        backend.id()
    ));
    assert_eq!(backend.id(), SYSTEM_TTS_ID, "log={}", log.path.display());
    assert_eq!(
        capabilities.backend_id,
        backend.id(),
        "log={}",
        log.path.display()
    );
    assert!(
        !voices.is_empty() && voices.iter().all(|voice| voice.backend_id == backend.id()),
        "voices must be listed under the backend's own id, log={}",
        log.path.display()
    );

    let direct = SystemTtsBackend::with_command("/definitely/missing/espeak-ng", None);
    assert_eq!(direct.id(), SYSTEM_TTS_ID, "log={}", log.path.display());
}

/// The checked-in `configs/voice/local-models.toml` points Kokoro's `model` at
/// the unpacked model directory (`.../tts/kokoro-int8-multi-lang-v1_1/`, the
/// cache layout of docs/Voice-Local-Models.md). Such an extension-less path is
/// a directory: the model, voices, tokens, espeak-ng data and lexicon are the
/// files inside it. A `model` naming an `.onnx` file is used as-is, with the
/// companion files beside it.
// Kills: src/sherpa_onnx_tts.rs:317 model_path_looks_like_file -> true
#[test]
fn sherpa_tts_model_directory_expands_to_the_files_inside_it() {
    let mut log = TestLog::new("sherpa_tts_model_directory_expands_to_the_files_inside_it");
    let models = tempfile::tempdir().expect("create Sherpa TTS models dir");
    let model_dir = models.path().join("kokoro-int8-multi-lang-v1_1");
    create_dir_all(&model_dir).expect("create the Kokoro model dir");

    let from_dir = SherpaOnnxTtsBackend::from_backend_definition(&kokoro_definition(&model_dir));
    let options = from_dir.options();
    log.record(format!("directory model: {options:?}"));
    assert_eq!(
        options.model,
        Some(model_dir.join("model.onnx")),
        "log={}",
        log.path.display()
    );
    assert_eq!(
        options.voices,
        Some(model_dir.join("voices.bin")),
        "log={}",
        log.path.display()
    );
    assert_eq!(
        options.tokens,
        Some(model_dir.join("tokens.txt")),
        "log={}",
        log.path.display()
    );
    assert_eq!(
        options.data_dir,
        Some(model_dir.join("espeak-ng-data")),
        "log={}",
        log.path.display()
    );
    assert_eq!(
        options.lexicon.as_deref().and_then(Path::parent),
        Some(model_dir.as_path()),
        "the lexicon is looked up inside the model directory, log={}",
        log.path.display()
    );

    let model_file = model_dir.join("model.int8.onnx");
    let from_file = SherpaOnnxTtsBackend::from_backend_definition(&kokoro_definition(&model_file));
    let options = from_file.options();
    log.record(format!("file model: {options:?}"));
    assert_eq!(
        options.model.as_deref(),
        Some(model_file.as_path()),
        "log={}",
        log.path.display()
    );
    assert_eq!(
        options.voices,
        Some(model_dir.join("voices.bin")),
        "log={}",
        log.path.display()
    );
}

/// `default_synthesis_artifact_path` builds a "predictable artifact path from
/// text and backend metadata": `synth-<backend id>-<first 16 hex digits of the
/// text's BLAKE3 digest>.wav`, directly inside the artifact directory. Server
/// backend ids are user-chosen, so the id is reduced to one file-name
/// component: ASCII letters, digits, `-` and `_` stay as they are and any other
/// character becomes `-`, which keeps separators and `..` from moving the
/// artifact out of its directory.
// Kills: src/tts.rs:472 replace == with != in sanitize_path_component
#[test]
fn synthesis_artifact_name_keeps_safe_id_characters_inside_its_directory() {
    let mut log =
        TestLog::new("synthesis_artifact_name_keeps_safe_id_characters_inside_its_directory");
    let artifact_dir = tempfile::tempdir().expect("create synthesis artifact dir");
    let text = "Deploy the AgentHarborFS snapshot";
    let digest = blake3::hash(text.as_bytes()).to_hex().to_string();
    let digest_prefix = &digest[..16];

    let safe = default_synthesis_artifact_path(artifact_dir.path(), "gpu_tts-2", text);
    log.record(format!("safe id: {}", safe.display()));
    assert_eq!(
        safe,
        artifact_dir.path().join(format!("synth-gpu_tts-2-{digest_prefix}.wav")),
        "letters, digits, '-' and '_' are kept, log={}",
        log.path.display()
    );

    let separators =
        default_synthesis_artifact_path(artifact_dir.path(), "../shared/gpu tts", text);
    log.record(format!("id with separators: {}", separators.display()));
    assert_eq!(
        separators,
        artifact_dir.path().join(format!("synth----shared-gpu-tts-{digest_prefix}.wav")),
        "every other character becomes '-', log={}",
        log.path.display()
    );
    assert_eq!(
        separators.parent(),
        Some(artifact_dir.path()),
        "the artifact stays directly inside its directory, log={}",
        log.path.display()
    );
}
