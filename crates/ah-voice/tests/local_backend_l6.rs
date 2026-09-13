// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use ah_voice::backend::{
    AsrBackend, AsrStreamEvent, AsrStreamOptions, AudioInput, BackendAvailability,
    StreamingAsrBackend,
};
use ah_voice::fixtures::FIXTURE_ASR_ID;
use ah_voice::{
    AudioRecorder, FixtureAsrBackend, NVIDIA_NEMOTRON_STREAMING_ASR_ID, NVIDIA_PARAKEET_TDT_ASR_ID,
    SHERPA_ONNX_STREAMING_ASR_ID, SherpaOnnxStreamingAsrBackend, SherpaOnnxStreamingAsrOptions,
    VoiceBackendRegistry, VoiceConfig,
};
use serde_json::json;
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
        let dir = std::env::temp_dir().join("agent-harbor-test-logs/ah-voice-l6");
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
async fn fixture_streaming_asr_contract_emits_partial_and_final_events() {
    let mut log = TestLog::new("fixture_streaming_asr_contract_emits_partial_and_final_events");
    let backend = FixtureAsrBackend::with_default_text("first partial")
        .with_fixture_transcript("manager-turn", "Launch the AgentHarborFS manager call");
    let mut stream = backend
        .start_stream(AsrStreamOptions {
            language: Some("en".to_string()),
            ..AsrStreamOptions::default()
        })
        .await
        .expect("start fixture stream");

    let partial_events = stream
        .push_audio(silence_wav_input().with_fixture_id("manager-turn"))
        .await
        .expect("push fixture audio");
    let final_events = stream.finish().await.expect("finish fixture stream");
    log.record(format!("partial={partial_events:?} final={final_events:?}"));

    assert_eq!(backend.id(), FIXTURE_ASR_ID);
    assert!(
        matches!(partial_events.as_slice(), [AsrStreamEvent::Partial(event)] if event.transcript.text == "Launch the AgentHarborFS manager call"),
        "expected one partial event, log={}",
        log.path.display()
    );
    assert!(
        matches!(final_events.as_slice(), [AsrStreamEvent::Final(event)] if event.transcript.text == "Launch the AgentHarborFS manager call"),
        "expected one final event, log={}",
        log.path.display()
    );
}

#[tokio::test]
async fn streaming_asr_backpressure_rejects_chunks_beyond_bounded_buffer() {
    let log = TestLog::new("streaming_asr_backpressure_rejects_chunks_beyond_bounded_buffer");
    let backend = FixtureAsrBackend::default();
    let mut stream = backend
        .start_stream(AsrStreamOptions {
            max_buffered_audio_bytes: 8,
            ..AsrStreamOptions::default()
        })
        .await
        .expect("start fixture stream");
    let err = stream
        .push_audio(silence_wav_input())
        .await
        .expect_err("oversized chunk should hit bounded-buffer backpressure");

    assert!(
        err.to_string().contains("backpressure"),
        "unexpected error={err}; log={}",
        log.path.display()
    );
}

#[tokio::test]
async fn streaming_asr_cancellation_releases_stream_and_blocks_more_audio() {
    let log = TestLog::new("streaming_asr_cancellation_releases_stream_and_blocks_more_audio");
    let backend = FixtureAsrBackend::default();
    let mut stream = backend
        .start_stream(AsrStreamOptions::default())
        .await
        .expect("start fixture stream");
    stream.cancel().await.expect("cancel stream");

    let push_err = stream
        .push_audio(silence_wav_input())
        .await
        .expect_err("cancelled stream rejects more audio");
    let finish_err = stream.finish().await.expect_err("cancelled stream rejects finish");

    assert!(
        push_err.to_string().contains("cancelled"),
        "unexpected push error={push_err}; log={}",
        log.path.display()
    );
    assert!(
        finish_err.to_string().contains("cancelled"),
        "unexpected finish error={finish_err}; log={}",
        log.path.display()
    );
}

#[tokio::test]
async fn streaming_asr_partial_and_final_ordering_metadata_is_monotonic() {
    let mut log = TestLog::new("streaming_asr_partial_and_final_ordering_metadata_is_monotonic");
    let backend = FixtureAsrBackend::with_default_text("ordered transcript");
    let mut stream = backend
        .start_stream(AsrStreamOptions::default())
        .await
        .expect("start fixture stream");
    let mut events = stream.push_audio(silence_wav_input()).await.expect("push first chunk");
    events.extend(stream.finish().await.expect("finish stream"));
    log.record(format!("events={events:?}"));

    assert_eq!(events.len(), 2, "log={}", log.path.display());
    assert!(!events[0].is_final());
    assert!(events[1].is_final());
    assert_eq!(events[0].sequence(), 0);
    assert_eq!(events[1].sequence(), 0);
    assert!(
        events[0].event_index() < events[1].event_index(),
        "event indexes must be monotonic, log={}",
        log.path.display()
    );
}

#[test]
fn sherpa_onnx_streaming_config_parses_and_reports_unavailable_without_model_files() {
    let mut log = TestLog::new(
        "sherpa_onnx_streaming_config_parses_and_reports_unavailable_without_model_files",
    );
    let config = VoiceConfig::from_toml_str(
        r#"
[voice]
enabled = true

[voice.pipeline]
default_asr = "sherpa-onnx-streaming"

[[voice.backends.asr]]
id = "sherpa-onnx-streaming"
kind = "local"
encoder = "/definitely/missing/sherpa/encoder.onnx"
decoder = "/definitely/missing/sherpa/decoder.onnx"
joiner = "/definitely/missing/sherpa/joiner.onnx"
tokens = "/definitely/missing/sherpa/tokens.txt"
provider = "cpu"
num_threads = 1
sample_rate_hz = 16000
decoding_method = "greedy_search"
"#,
    )
    .expect("Sherpa ONNX streaming config parses");
    let registry = VoiceBackendRegistry::from_config(&config).expect("registry initializes");
    let asr = registry
        .asr(SHERPA_ONNX_STREAMING_ASR_ID)
        .expect("Sherpa ONNX streaming ASR registered");
    let availability = asr.availability();
    log.record(format!("availability={availability:?}"));

    assert!(asr.capabilities().streaming);
    assert!(asr.capabilities().requires_model);
    assert!(matches!(
        availability,
        BackendAvailability::Unavailable { .. }
    ));
}

#[test]
fn nvidia_asr_profiles_register_with_stable_backend_ids_without_model_downloads() {
    let mut log = TestLog::new(
        "nvidia_asr_profiles_register_with_stable_backend_ids_without_model_downloads",
    );
    let config = VoiceConfig::from_toml_str(
        r#"
[voice]
enabled = true

[voice.pipeline]
default_asr = "nvidia-nemotron-speech-streaming"

[[voice.backends.asr]]
id = "nvidia-nemotron-speech-streaming"
kind = "sherpa-onnx-streaming"
model = "/definitely/missing/nvidia/nemotron-speech-streaming-en-0.6b-80ms-int8"
provider = "cpu"
num_threads = 1
sample_rate_hz = 16000
decoding_method = "greedy_search"

[[voice.backends.asr]]
id = "nvidia-parakeet-tdt"
kind = "sherpa-onnx-offline-transducer"
model = "/definitely/missing/nvidia/parakeet-tdt-0.6b-v2-int8"
model_type = "nemo_transducer"
provider = "cpu"
num_threads = 1
sample_rate_hz = 16000
decoding_method = "greedy_search"
"#,
    )
    .expect("NVIDIA Sherpa ONNX ASR config parses");
    let registry = VoiceBackendRegistry::from_config(&config).expect("registry initializes");
    let nemotron = registry
        .asr(NVIDIA_NEMOTRON_STREAMING_ASR_ID)
        .expect("Nemotron streaming ASR is registered");
    let parakeet = registry
        .asr(NVIDIA_PARAKEET_TDT_ASR_ID)
        .expect("Parakeet offline ASR is registered");
    let report = json!({
        "nemotron": {
            "id": nemotron.id(),
            "capabilities": format!("{:?}", nemotron.capabilities()),
            "availability": format!("{:?}", nemotron.availability()),
        },
        "parakeet": {
            "id": parakeet.id(),
            "capabilities": format!("{:?}", parakeet.capabilities()),
            "availability": format!("{:?}", parakeet.availability()),
        },
    });
    log.record(serde_json::to_string_pretty(&report).expect("serialize NVIDIA ASR report"));

    assert_eq!(nemotron.id(), NVIDIA_NEMOTRON_STREAMING_ASR_ID);
    assert_eq!(parakeet.id(), NVIDIA_PARAKEET_TDT_ASR_ID);
    assert!(nemotron.capabilities().streaming);
    assert!(!parakeet.capabilities().streaming);
    assert!(matches!(
        nemotron.availability(),
        BackendAvailability::Unavailable { .. }
    ));
    assert!(matches!(
        parakeet.availability(),
        BackendAvailability::Unavailable { .. }
    ));
}

#[tokio::test]
async fn sherpa_onnx_provisioned_model_lane_emits_artifact_log_and_metrics() {
    let mut log = TestLog::new("sherpa_onnx_provisioned_model_lane_emits_artifact_log_and_metrics");
    let options = provisioned_sherpa_options();
    let backend = SherpaOnnxStreamingAsrBackend::new(options);
    let started_at = std::time::Instant::now();

    #[cfg(feature = "streaming-sherpa-onnx")]
    let lane_result = run_sherpa_lane_when_available(&backend).await;
    #[cfg(not(feature = "streaming-sherpa-onnx"))]
    let lane_result: Result<usize, String> = Err(format!("{:?}", backend.availability()));

    let metrics = json!({
        "backend_id": SHERPA_ONNX_STREAMING_ASR_ID,
        "feature_enabled": cfg!(feature = "streaming-sherpa-onnx"),
        "availability": format!("{:?}", backend.availability()),
        "events": lane_result.as_ref().copied().unwrap_or(0),
        "status": if lane_result.is_ok() { "available" } else { "unavailable" },
        "elapsed_ms": started_at.elapsed().as_millis(),
        "artifact_log": log.path,
    });
    let metrics_text =
        serde_json::to_string_pretty(&metrics).expect("serialize Sherpa lane metrics");
    log.record(metrics_text);

    if provisioned_sherpa_paths_present() && cfg!(feature = "streaming-sherpa-onnx") {
        assert!(
            lane_result.is_ok(),
            "provisioned Sherpa model lane should run, result={lane_result:?}"
        );
    } else {
        assert!(
            lane_result.is_err(),
            "unprovisioned Sherpa lane should be deterministic unavailable without network/downloads"
        );
    }
}

#[cfg(feature = "streaming-sherpa-onnx")]
async fn run_sherpa_lane_when_available(
    backend: &SherpaOnnxStreamingAsrBackend,
) -> Result<usize, String> {
    let mut stream = backend
        .start_stream(AsrStreamOptions::default())
        .await
        .map_err(|err| err.to_string())?;
    let mut events = stream
        .push_audio(pcm_f32_silence_input())
        .await
        .map_err(|err| err.to_string())?;
    events.extend(stream.finish().await.map_err(|err| err.to_string())?);
    Ok(events.len())
}

fn provisioned_sherpa_options() -> SherpaOnnxStreamingAsrOptions {
    let model_dir = provisioned_sherpa_model_dir();
    SherpaOnnxStreamingAsrOptions {
        encoder: Some(model_dir.join("encoder.onnx")),
        decoder: Some(model_dir.join("decoder.onnx")),
        joiner: Some(model_dir.join("joiner.onnx")),
        tokens: Some(model_dir.join("tokens.txt")),
        ..SherpaOnnxStreamingAsrOptions::default()
    }
}

fn provisioned_sherpa_paths_present() -> bool {
    let options = provisioned_sherpa_options();
    options.encoder.as_deref().is_some_and(|path| path.is_file())
        && options.decoder.as_deref().is_some_and(|path| path.is_file())
        && options.joiner.as_deref().is_some_and(|path| path.is_file())
        && options.tokens.as_deref().is_some_and(|path| path.is_file())
}

fn provisioned_sherpa_model_dir() -> PathBuf {
    repo_root()
        .join("resources/voice-models/sherpa/sherpa-onnx-streaming-zipformer-en-20M-2023-02-17")
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn silence_wav_input() -> AudioInput {
    let samples = vec![0.0; 1_600];
    AudioInput::wav(AudioRecorder::encode_wav(&samples, 16_000).expect("encode silence WAV"))
}

#[cfg(feature = "streaming-sherpa-onnx")]
fn pcm_f32_silence_input() -> AudioInput {
    let samples = vec![0.0f32; 1_600];
    let mut data = Vec::with_capacity(samples.len() * 4);
    for sample in samples {
        data.extend_from_slice(&sample.to_le_bytes());
    }
    AudioInput {
        data,
        format: ah_voice::backend::AudioFormat::PcmF32,
        sample_rate_hz: Some(16_000),
        channels: Some(1),
        fixture_id: None,
    }
}
