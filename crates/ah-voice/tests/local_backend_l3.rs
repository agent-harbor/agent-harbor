// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use ah_voice::backend::{AsrOptions, AudioInput};
use ah_voice::config::VoiceConfigError;
use ah_voice::fixtures::FIXTURE_ASR_ID;
use ah_voice::model_manager::{self, WhisperModel};
use ah_voice::whisper_local::{
    WHISPER_LOCAL_BACKEND_ID, WhisperLocalOptions, WhisperLocalProvider,
};
use ah_voice::{
    FixtureAsrBackend, FixtureTtsBackend, SyntheticVoiceManifest, VoiceBackendRegistry,
    VoiceConfig, generate_synthetic_voice_fixtures, word_error_rate,
};
use std::fs::{File, create_dir_all};
use std::io::Write;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(test_name: &str) -> Self {
        let dir = std::env::temp_dir().join("agent-harbor-test-logs/ah-voice-l3");
        create_dir_all(&dir).expect("create test log directory");
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system time after epoch")
            .as_nanos();
        let path = dir.join(format!(
            "{test_name}-{}-{timestamp}.log",
            std::process::id()
        ));
        let mut file = File::create(&path).expect("create test log");
        writeln!(file, "test={test_name}").expect("write test log header");
        Self { path, file }
    }

    fn record(&mut self, message: impl AsRef<str>) {
        writeln!(self.file, "{}", message.as_ref()).expect("write test log");
    }
}

#[test]
fn whisper_manifest_pins_default_and_opt_in_models() {
    let mut log = TestLog::new("whisper_manifest_pins_default_and_opt_in_models");
    let manifest = model_manager::model_manifest();

    for metadata in manifest {
        log.record(format!(
            "{} {} {} {}",
            metadata.id, metadata.filename, metadata.size_bytes, metadata.sha256
        ));
        assert_eq!(metadata.sha256.len(), 64);
        assert!(metadata.source_url.starts_with("https://huggingface.co/"));
        assert!(metadata.source_url.ends_with(metadata.filename));
    }

    let default_ids: Vec<_> =
        WhisperModel::developer_defaults().iter().map(WhisperModel::id).collect();
    assert_eq!(default_ids, ["tiny", "base"], "log={}", log.path.display());
    assert!(WhisperModel::Tiny.metadata().developer_default);
    assert!(WhisperModel::Base.metadata().developer_default);
    assert!(
        !WhisperModel::Small.metadata().developer_default,
        "larger models must stay opt-in, log={}",
        log.path.display()
    );
}

#[test]
fn whisper_cache_path_uses_explicit_directory_without_env_dependency() {
    let log = TestLog::new("whisper_cache_path_uses_explicit_directory_without_env_dependency");
    let temp_dir = tempfile::tempdir().expect("create whisper cache temp dir");
    let expected = temp_dir.path().join("ggml-base.bin");

    assert_eq!(
        model_manager::model_path_in(WhisperModel::Base, temp_dir.path()),
        expected
    );
    assert!(
        model_manager::cached_model_path_in(WhisperModel::Base, temp_dir.path()).is_none(),
        "empty explicit cache should not report a cached model, log={}",
        log.path.display()
    );
}

#[test]
fn whisper_missing_model_error_is_deterministic_and_actionable() {
    let log = TestLog::new("whisper_missing_model_error_is_deterministic_and_actionable");
    let temp_dir = tempfile::tempdir().expect("create whisper cache temp dir");
    let err = model_manager::ensure_model_in(WhisperModel::Tiny, temp_dir.path())
        .expect_err("missing tiny model should be a deterministic error");
    let message = err.to_string();

    assert!(message.contains("Whisper model 'tiny' not found"));
    assert!(message.contains("ggml-tiny.bin"));
    assert!(message.contains(WhisperModel::Tiny.metadata().sha256));
    assert!(
        message.contains(WhisperModel::Tiny.download_url()),
        "missing-model error should include source URL, log={}",
        log.path.display()
    );
}

#[test]
fn whisper_options_parse_from_registry_definition() {
    let log = TestLog::new("whisper_options_parse_from_registry_definition");
    let config = VoiceConfig::from_toml_str(
        r#"
[voice]
enabled = true

[voice.pipeline]
default_asr = "whisper-local"

[[voice.backends.asr]]
id = "whisper-local"
kind = "local"
model = "base"
cache_dir = "/tmp/agent-harbor-l3-whisper-cache"
language = "auto"
prompt = "Prefer Agent Harbor project terms."
context_hints = ["AgentFS", "ACP bridge"]
"#,
    )
    .expect("whisper-local config parses");
    let definition = config.backends.asr.first().expect("whisper ASR definition is present");
    let options = WhisperLocalOptions::from_backend_definition(definition)
        .expect("whisper options parse from backend definition");

    assert_eq!(options.model, WhisperModel::Base);
    assert_eq!(options.language.as_deref(), Some("auto"));
    assert_eq!(
        options.prompt.as_deref(),
        Some("Prefer Agent Harbor project terms.")
    );
    assert_eq!(options.context_hints, ["AgentFS", "ACP bridge"]);
    assert!(
        options
            .cache_dir
            .as_ref()
            .is_some_and(|path| path.ends_with("agent-harbor-l3-whisper-cache")),
        "cache dir should parse as a PathBuf, log={}",
        log.path.display()
    );
}

#[test]
fn registry_reports_missing_whisper_model_deterministically() {
    let log = TestLog::new("registry_reports_missing_whisper_model_deterministically");
    let temp_dir = tempfile::tempdir().expect("create whisper cache temp dir");
    let config = VoiceConfig::from_toml_str(&format!(
        r#"
[voice]
enabled = true

[voice.pipeline]
default_asr = "whisper-local"

[[voice.backends.asr]]
id = "whisper-local"
kind = "local"
model = "tiny"
cache_dir = "{}"
"#,
        temp_dir.path().display()
    ))
    .expect("whisper-local config parses");
    let err = match VoiceBackendRegistry::from_config(&config) {
        Ok(_) => panic!(
            "missing configured model should prevent registry initialization, log={}",
            log.path.display()
        ),
        Err(err) => err,
    };

    match err {
        VoiceConfigError::BackendInitialization {
            role,
            backend_id,
            message,
        } => {
            assert_eq!(role, "asr");
            assert_eq!(backend_id, WHISPER_LOCAL_BACKEND_ID);
            assert!(message.contains("Whisper model 'tiny' not found"));
            assert!(message.contains("ggml-tiny.bin"));
        }
        other => panic!(
            "unexpected registry error {other:?}, log={}",
            log.path.display()
        ),
    }
}

#[tokio::test]
async fn generated_clean_voice_wav_transcribes_with_configured_fixture_model() {
    let mut log =
        TestLog::new("generated_clean_voice_wav_transcribes_with_configured_fixture_model");
    let manifest = SyntheticVoiceManifest::l2_default();
    let tts = FixtureTtsBackend::default();
    let output_dir = tempfile::tempdir().expect("create fixture output dir");
    let evidence = generate_synthetic_voice_fixtures(&manifest, &tts, output_dir.path())
        .await
        .expect("generate deterministic clean voice WAV fixtures");

    let mut asr = FixtureAsrBackend::with_default_text("unexpected fixture transcript");
    for phrase in &manifest.phrases {
        asr = asr.with_fixture_transcript(&phrase.id, &phrase.text);
    }
    let mut registry = VoiceBackendRegistry::new();
    registry.register_asr(asr);
    let asr = registry.asr(FIXTURE_ASR_ID).expect("fixture ASR registered");

    let artifact = evidence
        .artifacts
        .first()
        .expect("synthetic manifest should produce at least one artifact");
    let wav = std::fs::read(output_dir.path().join(&artifact.relative_path))
        .expect("read generated fixture audio");
    let transcript = asr
        .transcribe(
            AudioInput::wav(wav).with_fixture_id(&artifact.fixture_id),
            AsrOptions::default(),
        )
        .await
        .expect("configured fixture model transcribes generated clean WAV");
    let wer = word_error_rate(&artifact.text, &transcript.text);

    log.record(format!(
        "fixture_id={} transcript={} wer={}",
        artifact.fixture_id, transcript.text, wer.rate
    ));
    assert_eq!(transcript.text, artifact.text);
    assert_eq!(wer.distance, 0, "log={}", log.path.display());
}

#[tokio::test]
async fn real_whisper_slow_lane_is_explicit_opt_in() {
    let mut log = TestLog::new("real_whisper_slow_lane_is_explicit_opt_in");
    let Some(model_path) = std::env::var_os("AH_VOICE_L3_REAL_WHISPER_MODEL").map(PathBuf::from)
    else {
        log.record(
            "skipped real Whisper slow lane: set AH_VOICE_L3_REAL_WHISPER_MODEL to a local GGML model path",
        );
        return;
    };

    let wav_data = ah_voice::AudioRecorder::encode_wav(&[0.0; 1_600], 16_000)
        .expect("encode deterministic slow-lane WAV");
    let provider = WhisperLocalProvider::new(&model_path)
        .expect("initialize explicitly configured real Whisper model");
    let transcript = ah_voice::AsrBackend::transcribe(
        &provider,
        AudioInput::wav(wav_data),
        AsrOptions {
            language: Some("en".to_string()),
            prompt: Some("clean silence fixture".to_string()),
        },
    )
    .await
    .expect("real Whisper transcribes explicit slow-lane WAV");

    log.record(format!(
        "model={} transcript_len={} segments={}",
        model_path.display(),
        transcript.text.len(),
        transcript.segments.len()
    ));
    assert_eq!(transcript.backend_id, WHISPER_LOCAL_BACKEND_ID);
    assert!(transcript.timing.audio_duration_ms.is_some());
}
