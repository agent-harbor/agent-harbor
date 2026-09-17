// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use ah_voice::backend::{
    AudioFormat, AudioInput, AudioOutput, BackendAvailability, TtsBackend, TtsCapabilities,
    TtsOptions, VoicePipeline, VoicePipelineOptions,
};
use ah_voice::fixtures::{FIXTURE_ASR_ID, FIXTURE_TTS_ID, FIXTURE_VAD_ID};
use ah_voice::pipeline::BackendVoicePipeline;
use ah_voice::{
    AudioRecorder, FixtureAsrBackend, FixtureTtsBackend, FixtureVadBackend, LeaderPhraseConfig,
    ManagerAudioCallOptions, VoiceConfig, run_mock_manager_audio_call,
};
use async_trait::async_trait;
use std::fs::{File, create_dir_all};
use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(test_name: &str) -> Self {
        let dir = std::env::temp_dir().join("agent-harbor-test-logs/ah-voice-l7");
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

#[tokio::test]
async fn registry_pipeline_runs_vad_asr_correction_leader_and_artifacts() {
    let mut log = TestLog::new("registry_pipeline_runs_vad_asr_correction_leader_and_artifacts");
    let artifact_dir = tempfile::tempdir().expect("artifact dir");
    let config = fixture_config("Harbor, please check agent office status", true, true);
    let pipeline =
        BackendVoicePipeline::from_config("l7-fixture-pipeline", &config).expect("pipeline");
    let output = pipeline
        .transcribe_prompt(
            speech_wav_input(),
            VoicePipelineOptions {
                correction: ah_voice::VoiceCorrectionOptions {
                    vocabulary: vec!["AgentHarborFS".to_string()],
                    known_corrections: vec![(
                        "agent office".to_string(),
                        "AgentHarborFS".to_string(),
                    )],
                },
                required_leader: Some(LeaderPhraseConfig::default()),
                artifact_dir: Some(artifact_dir.path().to_path_buf()),
                ..VoicePipelineOptions::default()
            },
        )
        .await
        .expect("pipeline completes local voice turn");
    log.record(format!("output={output:?}"));

    assert_eq!(output.transcript.backend_id, FIXTURE_ASR_ID);
    assert_eq!(
        output.corrected_transcript,
        "Harbor, please check AgentHarborFS status"
    );
    assert_eq!(
        output.command_text.as_deref(),
        Some("check AgentHarborFS status"),
        "log={}",
        log.path.display()
    );
    assert!(output.vad.as_ref().is_some_and(|vad| vad.speech_detected));
    assert!(output.artifacts.input_audio_id.is_some());
    assert!(output.artifacts.turn_metadata_id.is_some());
}

#[tokio::test]
async fn manager_audio_call_two_user_turns_and_two_tts_turns_confirm_draft() {
    let mut log = TestLog::new("manager_audio_call_two_user_turns_and_two_tts_turns_confirm_draft");
    let artifact_dir = tempfile::tempdir().expect("artifact dir");
    let asr = FixtureAsrBackend::with_default_text("unused")
        .with_fixture_transcript("turn-1", "Harbor, please draft an AgentHarborFS smoke test")
        .with_fixture_transcript("turn-2", "confirm the draft");
    let pipeline = BackendVoicePipeline::new(
        "manager-call",
        Arc::new(asr),
        Some(Arc::new(FixtureTtsBackend::default())),
        Some(Arc::new(FixtureVadBackend::default())),
    );
    let draft = run_mock_manager_audio_call(
        &pipeline,
        speech_wav_input().with_fixture_id("turn-1"),
        speech_wav_input().with_fixture_id("turn-2"),
        ManagerAudioCallOptions {
            required_leader: Some(LeaderPhraseConfig::default()),
            artifact_dir: Some(artifact_dir.path().to_path_buf()),
            ..ManagerAudioCallOptions::default()
        },
    )
    .await
    .expect("manager audio call confirms draft");
    log.record(format!("draft={draft:?}"));

    assert!(draft.confirmed, "log={}", log.path.display());
    assert_eq!(draft.description, "draft an AgentHarborFS smoke test");
    assert_eq!(draft.user_turns.len(), 2);
    assert_eq!(draft.assistant_turns.len(), 2);
    assert_eq!(draft.artifact_ids.len(), 6);
}

#[tokio::test]
async fn pipeline_failure_cases_are_deterministic() {
    let log = TestLog::new("pipeline_failure_cases_are_deterministic");
    let missing_model_cache = tempfile::tempdir().expect("missing model cache dir");
    let missing_model_config = VoiceConfig::from_toml_str(&format!(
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
        // Escape backslashes so Windows temp paths are valid TOML basic strings.
        missing_model_cache.path().display().to_string().replace('\\', "\\\\")
    ))
    .expect("missing model config parses");
    let missing_model =
        match BackendVoicePipeline::from_config("missing-model", &missing_model_config) {
            Ok(_) => panic!("missing Whisper model should fail during pipeline initialization"),
            Err(err) => err,
        };
    assert!(
        missing_model.to_string().contains("Whisper model"),
        "unexpected missing-model error={missing_model}; log={}",
        log.path.display()
    );

    let pipeline = BackendVoicePipeline::new(
        "failure-pipeline",
        Arc::new(FixtureAsrBackend::with_default_text("Computer, run tests")),
        Some(Arc::new(FixtureTtsBackend::default())),
        Some(Arc::new(FixtureVadBackend::default())),
    );
    let silent = pipeline
        .transcribe_prompt(silence_wav_input(), VoicePipelineOptions::default())
        .await
        .expect_err("silent input should be rejected before task routing");
    assert!(
        silent.to_string().contains("detected speech"),
        "unexpected silent error={silent}; log={}",
        log.path.display()
    );

    let rejected_leader = pipeline
        .transcribe_prompt(
            speech_wav_input(),
            VoicePipelineOptions {
                required_leader: Some(LeaderPhraseConfig::default()),
                ..VoicePipelineOptions::default()
            },
        )
        .await
        .expect_err("wrong leader should be rejected");
    assert!(
        rejected_leader.to_string().contains("leader phrase"),
        "unexpected leader error={rejected_leader}; log={}",
        log.path.display()
    );

    let unavailable_tts_pipeline = BackendVoicePipeline::new(
        "unavailable-tts",
        Arc::new(FixtureAsrBackend::default()),
        Some(Arc::new(UnavailableTtsBackend)),
        Some(Arc::new(FixtureVadBackend::default())),
    );
    let tts_err = unavailable_tts_pipeline
        .synthesize_response("hello", TtsOptions::default(), None)
        .await
        .expect_err("unavailable TTS should fail before synthesis");
    assert!(
        tts_err.to_string().contains("unavailable"),
        "unexpected TTS error={tts_err}; log={}",
        log.path.display()
    );
}

fn fixture_config(transcript: &str, tts: bool, vad: bool) -> VoiceConfig {
    let tts_config = tts.then_some(format!(
        r#"
default_tts = "{FIXTURE_TTS_ID}"
"#
    ));
    let vad_config = vad.then_some(format!(
        r#"
default_vad = "{FIXTURE_VAD_ID}"
"#
    ));
    let tts_backend = tts.then_some(format!(
        r#"
[[voice.backends.tts]]
id = "{FIXTURE_TTS_ID}"
kind = "fixture"
"#
    ));
    let vad_backend = vad.then_some(format!(
        r#"
[[voice.backends.vad]]
id = "{FIXTURE_VAD_ID}"
kind = "fixture"
"#
    ));
    VoiceConfig::from_toml_str(&format!(
        r#"
[voice]
enabled = true

[voice.pipeline]
default_asr = "{FIXTURE_ASR_ID}"
{}{}

[[voice.backends.asr]]
id = "{FIXTURE_ASR_ID}"
kind = "fixture"
transcript = "{}"
{}{}
"#,
        tts_config.unwrap_or_default(),
        vad_config.unwrap_or_default(),
        transcript,
        tts_backend.unwrap_or_default(),
        vad_backend.unwrap_or_default()
    ))
    .expect("fixture config parses")
}

fn speech_wav_input() -> AudioInput {
    let samples = vec![0.2; 1_600];
    AudioInput::wav(AudioRecorder::encode_wav(&samples, 16_000).expect("speech WAV"))
}

fn silence_wav_input() -> AudioInput {
    let samples = vec![0.0; 1_600];
    AudioInput::wav(AudioRecorder::encode_wav(&samples, 16_000).expect("silence WAV"))
}

struct UnavailableTtsBackend;

#[async_trait]
impl TtsBackend for UnavailableTtsBackend {
    fn id(&self) -> &str {
        "unavailable-tts"
    }

    fn capabilities(&self) -> TtsCapabilities {
        TtsCapabilities {
            backend_id: self.id().to_string(),
            voices: vec!["missing".to_string()],
            output_formats: vec![AudioFormat::Wav],
            requires_model: true,
            deterministic: true,
        }
    }

    fn availability(&self) -> BackendAvailability {
        BackendAvailability::Unavailable {
            reason: "test TTS model missing".to_string(),
        }
    }

    async fn synthesize(&self, _text: &str, _options: TtsOptions) -> ah_voice::Result<AudioOutput> {
        unreachable!("availability should be checked before synthesis")
    }
}
