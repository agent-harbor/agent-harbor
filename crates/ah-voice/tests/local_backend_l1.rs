// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use ah_voice::backend::{
    AsrBackend, AsrOptions, AsrStreamEvent, AsrStreamOptions, AudioFormat, AudioInput,
    StreamingAsrBackend, TtsBackend, TtsOptions, VadBackend, VadOptions, VoicePipeline,
    VoicePipelineOptions,
};
use ah_voice::config::VoiceConfigError;
use ah_voice::fixtures::{FIXTURE_ASR_ID, FIXTURE_TTS_ID, FIXTURE_VAD_ID};
use ah_voice::pipeline::BackendVoicePipeline;
use ah_voice::{
    AudioRecorder, FixtureAsrBackend, FixtureTtsBackend, FixtureVadBackend, VoiceBackendRegistry,
    VoiceConfig,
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
        let dir = std::env::temp_dir().join("agent-harbor-test-logs/ah-voice-l1");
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

#[tokio::test]
async fn fixture_asr_contract_returns_structured_transcript() {
    let mut log = TestLog::new("fixture_asr_contract_returns_structured_transcript");
    let backend = FixtureAsrBackend::with_default_text("Run AgentHarborFS tests")
        .with_fixture_transcript("task-memo", "Create an ACP bridge task");
    assert_asr_contract(&backend, &mut log).await;
    assert_streaming_asr_contract(&backend, &mut log).await;
}

#[tokio::test]
async fn fixture_tts_contract_returns_deterministic_wav() {
    let mut log = TestLog::new("fixture_tts_contract_returns_deterministic_wav");
    let backend = FixtureTtsBackend::default();
    assert_tts_contract(&backend, &mut log).await;
}

#[tokio::test]
async fn fixture_vad_contract_detects_speech_segments() {
    let mut log = TestLog::new("fixture_vad_contract_detects_speech_segments");
    let backend = FixtureVadBackend::default();
    assert_vad_contract(&backend, &mut log).await;
}

#[tokio::test]
async fn fixture_pipeline_contract_composes_asr_and_vad() {
    let mut log = TestLog::new("fixture_pipeline_contract_composes_asr_and_vad");
    let registry = VoiceBackendRegistry::with_fixture_backends();
    let asr = registry.asr(FIXTURE_ASR_ID).expect("fixture ASR registered");
    let vad = registry.vad(FIXTURE_VAD_ID).expect("fixture VAD registered");
    let pipeline = BackendVoicePipeline::new("fixture-pipeline", asr, None, Some(vad));
    let input = speech_wav_input().with_fixture_id("task-memo");
    let output = pipeline
        .transcribe_prompt(input, VoicePipelineOptions::default())
        .await
        .expect("pipeline transcribes fixture prompt");

    log.record(format!("pipeline transcript={}", output.transcript.text));
    assert_eq!(pipeline.id(), "fixture-pipeline");
    assert_eq!(output.transcript.backend_id, FIXTURE_ASR_ID);
    assert!(
        output.vad.as_ref().is_some_and(|vad| vad.speech_detected),
        "pipeline should include VAD speech detection, log={}",
        log.path.display()
    );
}

#[test]
fn config_parsing_accepts_valid_fixture_backends() {
    let mut log = TestLog::new("config_parsing_accepts_valid_fixture_backends");
    let config = VoiceConfig::from_toml_str(valid_fixture_config())
        .expect("valid fixture voice config parses");
    log.record(format!("default_asr={}", config.pipeline.default_asr));

    assert!(config.enabled);
    assert_eq!(config.pipeline.default_asr, FIXTURE_ASR_ID);
    assert_eq!(config.pipeline.default_tts.as_deref(), Some(FIXTURE_TTS_ID));
    assert_eq!(config.pipeline.default_vad.as_deref(), Some(FIXTURE_VAD_ID));
}

#[test]
fn config_parsing_rejects_missing_default_asr_backend_id() {
    let log = TestLog::new("config_parsing_rejects_missing_default_asr_backend_id");
    let err = VoiceConfig::from_toml_str(
        r#"
[voice]
enabled = true

[voice.pipeline]
default_tts = "fixture-tts"

[[voice.backends.asr]]
id = "fixture-asr"
kind = "fixture"
"#,
    )
    .expect_err("missing default ASR backend id is rejected");

    assert_eq!(
        err,
        VoiceConfigError::MissingBackendId { role: "asr" },
        "unexpected error, log={}",
        log.path.display()
    );
}

#[test]
fn config_parsing_rejects_undeclared_default_backend_id() {
    let log = TestLog::new("config_parsing_rejects_undeclared_default_backend_id");
    let err = VoiceConfig::from_toml_str(
        r#"
[voice]
enabled = true

[voice.pipeline]
default_asr = "fixture-asr"
"#,
    )
    .expect_err("undeclared default backend is rejected");

    assert_eq!(
        err,
        VoiceConfigError::BackendNotConfigured {
            role: "asr",
            backend_id: FIXTURE_ASR_ID.to_string(),
        },
        "unexpected error, log={}",
        log.path.display()
    );
}

#[test]
fn config_parsing_rejects_unsupported_backend_id() {
    let log = TestLog::new("config_parsing_rejects_unsupported_backend_id");
    let err = VoiceConfig::from_toml_str(
        r#"
[voice]
enabled = true

[voice.pipeline]
default_asr = "unsupported-asr"

[[voice.backends.asr]]
id = "unsupported-asr"
kind = "local"
"#,
    )
    .expect_err("unsupported default backend id is rejected");

    assert_eq!(
        err,
        VoiceConfigError::UnsupportedBackendId {
            role: "asr",
            backend_id: "unsupported-asr".to_string(),
        },
        "unexpected error, log={}",
        log.path.display()
    );
}

async fn assert_asr_contract(backend: &dyn AsrBackend, log: &mut TestLog) {
    let capabilities = backend.capabilities();
    log.record(format!("asr capabilities={capabilities:?}"));
    assert_eq!(capabilities.backend_id, backend.id());
    assert!(capabilities.deterministic);
    assert!(!capabilities.requires_model);

    let transcript = backend
        .transcribe(
            silence_wav_input().with_fixture_id("task-memo"),
            AsrOptions {
                language: Some("en".to_string()),
                prompt: Some("Agent Harbor task memo".to_string()),
            },
        )
        .await
        .expect("fixture ASR transcribes deterministic input");

    log.record(format!("asr transcript={transcript:?}"));
    assert_eq!(transcript.backend_id, backend.id());
    assert_eq!(transcript.text, "Create an ACP bridge task");
    assert_eq!(transcript.language.as_deref(), Some("en"));
    assert_eq!(transcript.confidence, Some(1.0));
    assert!(
        transcript.segments.iter().all(|segment| segment.start_ms <= segment.end_ms),
        "ASR segments must have monotonic timing, log={}",
        log.path.display()
    );
}

async fn assert_streaming_asr_contract(backend: &dyn StreamingAsrBackend, log: &mut TestLog) {
    let mut stream = backend
        .start_stream(AsrStreamOptions {
            language: Some("en".to_string()),
            prompt: None,
            ..AsrStreamOptions::default()
        })
        .await
        .expect("fixture ASR starts stream");
    let events = stream
        .push_audio(silence_wav_input().with_fixture_id("task-memo"))
        .await
        .expect("fixture ASR accepts stream chunk");
    let final_events = stream.finish().await.expect("fixture ASR finishes stream");

    log.record(format!("stream events={events:?}"));
    assert!(
        matches!(events.as_slice(), [AsrStreamEvent::Partial(partial)] if partial.transcript.text == "Create an ACP bridge task"),
        "stream should emit deterministic partial transcript, log={}",
        log.path.display()
    );
    assert!(
        matches!(final_events.as_slice(), [AsrStreamEvent::Final(final_event)] if final_event.transcript.text == "Create an ACP bridge task"),
        "stream should emit deterministic final transcript, log={}",
        log.path.display()
    );
}

async fn assert_tts_contract(backend: &dyn TtsBackend, log: &mut TestLog) {
    let capabilities = backend.capabilities();
    log.record(format!("tts capabilities={capabilities:?}"));
    assert_eq!(capabilities.backend_id, backend.id());
    assert!(capabilities.output_formats.contains(&AudioFormat::Wav));
    assert!(capabilities.deterministic);
    assert!(!capabilities.requires_model);

    let first = backend
        .synthesize("Create an AgentHarborFS task", TtsOptions::default())
        .await
        .expect("fixture TTS synthesizes text");
    let second = backend
        .synthesize("Create an AgentHarborFS task", TtsOptions::default())
        .await
        .expect("fixture TTS synthesizes deterministically");
    let (samples, sample_rate) =
        AudioRecorder::decode_wav(&first.data).expect("decode fixture WAV");

    log.record(format!(
        "tts bytes={} samples={} sample_rate={sample_rate}",
        first.data.len(),
        samples.len()
    ));
    assert_eq!(first, second);
    assert_eq!(first.backend_id, backend.id());
    assert_eq!(first.format, AudioFormat::Wav);
    assert_eq!(first.channels, 1);
    assert_eq!(sample_rate, first.sample_rate_hz);
    assert!(
        !samples.is_empty(),
        "fixture TTS must emit audio, log={}",
        log.path.display()
    );
}

async fn assert_vad_contract(backend: &dyn VadBackend, log: &mut TestLog) {
    let capabilities = backend.capabilities();
    log.record(format!("vad capabilities={capabilities:?}"));
    assert_eq!(capabilities.backend_id, backend.id());
    assert!(capabilities.segment_timestamps);
    assert!(capabilities.deterministic);
    assert!(!capabilities.requires_model);

    let result = backend
        .detect(
            speech_wav_input(),
            VadOptions {
                threshold: 0.05,
                min_speech_ms: 10,
                ..VadOptions::default()
            },
        )
        .await
        .expect("fixture VAD detects speech");

    log.record(format!("vad result={result:?}"));
    assert_eq!(result.backend_id, backend.id());
    assert!(
        result.speech_detected,
        "fixture VAD should detect speech, log={}",
        log.path.display()
    );
    assert_eq!(result.segments.len(), 1);
    assert_eq!(result.segments[0].start_ms, 100);
    assert_eq!(result.segments[0].end_ms, 300);
}

fn silence_wav_input() -> AudioInput {
    let samples = vec![0.0; 1_600];
    AudioInput::wav(AudioRecorder::encode_wav(&samples, 16_000).expect("encode silence WAV"))
}

fn speech_wav_input() -> AudioInput {
    let mut samples = vec![0.0; 1_600];
    samples.extend(vec![0.2; 3_200]);
    samples.extend(vec![0.0; 1_600]);
    AudioInput::wav(AudioRecorder::encode_wav(&samples, 16_000).expect("encode speech WAV"))
}

fn valid_fixture_config() -> &'static str {
    r#"
[voice]
enabled = true

[voice.pipeline]
default_asr = "fixture-asr"
default_tts = "fixture-tts"
default_vad = "fixture-vad"

[[voice.backends.asr]]
id = "fixture-asr"
kind = "fixture"

[[voice.backends.tts]]
id = "fixture-tts"
kind = "fixture"
voice = "fixture-voice"

[[voice.backends.vad]]
id = "fixture-vad"
kind = "fixture"
"#
}
