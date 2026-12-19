// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::{
    collections::HashMap,
    fs::{self, File, metadata},
    io::Write,
    path::PathBuf,
    sync::Arc,
    time::Duration,
};

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_local_db::{CreateTaskParams, TaskId, TaskStore, TenantContext, TenantId};
use ah_rest_api_contract::{
    CreateTaskRequest, OutputConfig, RepoConfig, RepoMode, RuntimeConfig, RuntimeType,
    SessionStatus,
};
use ah_rest_server::{Server, ServerConfig, dependencies::DefaultServerDependencies};
use base64::Engine;
use reqwest::StatusCode;
use serde_json::{Value, json};
use serial_test::serial;
use tokio::sync::Mutex as AsyncMutex;
use tokio::task::JoinHandle;
use uuid::Uuid;

const RESPONSE_TEXT: &str = "Approved from server always-on voice input";

struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let mut path = std::env::temp_dir();
        path.push(format!("ah-rest-voice-{name}-{}.log", Uuid::new_v4()));
        let file = File::create(&path).expect("create log file");
        Self { path, file }
    }

    fn record(&mut self, msg: impl AsRef<str>) {
        writeln!(self.file, "{}", msg.as_ref()).expect("write log line");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            let mut stderr = std::io::stderr().lock();
            let _ = writeln!(stderr, "test log: {} ({} bytes)", self.path.display(), size);
        }
    }
}

struct EnvVarGuard {
    key: &'static str,
    previous: Option<std::ffi::OsString>,
}

impl EnvVarGuard {
    fn set(key: &'static str, value: &std::path::Path) -> Self {
        let previous = std::env::var_os(key);
        std::env::set_var(key, value);
        Self { key, previous }
    }

    fn unset(key: &'static str) -> Self {
        let previous = std::env::var_os(key);
        std::env::remove_var(key);
        Self { key, previous }
    }
}

impl Drop for EnvVarGuard {
    fn drop(&mut self) {
        if let Some(previous) = &self.previous {
            std::env::set_var(self.key, previous);
        } else {
            std::env::remove_var(self.key);
        }
    }
}

struct RunningServer {
    base_url: String,
    handle: JoinHandle<()>,
}

impl RunningServer {
    async fn stop(self) {
        self.handle.abort();
        let _ = self.handle.await;
    }
}

struct CapturedLlmServer {
    base_url: String,
    captured: Arc<AsyncMutex<Vec<Value>>>,
    handle: JoinHandle<()>,
}

impl CapturedLlmServer {
    async fn stop(self) {
        self.handle.abort();
        let _ = self.handle.await;
    }
}

#[tokio::test]
#[serial]
async fn voice_tts_backends_report_configured_engines_and_unavailable_paths() -> anyhow::Result<()>
{
    let mut log = TestLog::new("tts-backends-configured");
    let temp_dir = tempfile::tempdir()?;
    let config_path = temp_dir.path().join("voice.toml");
    fs::write(
        &config_path,
        r#"
[voice]
enabled = true

[voice.pipeline]
default_asr = "fixture-asr"
default_tts = "fixture-tts"

[[voice.backends.asr]]
id = "fixture-asr"
kind = "fixture"

[[voice.backends.tts]]
id = "fixture-tts"
kind = "fixture"

[[voice.backends.tts]]
id = "piper"
kind = "local"
runtime = "/definitely/missing/piper"
model = "/definitely/missing/piper-model.onnx"
voice = "missing-piper-model"
"#,
    )?;
    let _config_guard = EnvVarGuard::set("AH_VOICE_REST_CONFIG", &config_path);
    let server = start_server().await?;
    let client = reqwest::Client::new();

    let response: Value = client
        .get(format!("{}/api/v1/voice/tts/backends", server.base_url))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    log.record(format!("response={response}"));

    assert_eq!(response["configSource"], "env:AH_VOICE_REST_CONFIG");
    assert_eq!(response["defaultTtsEngineId"], "fixture-tts");
    let engines = response["engines"].as_array().expect("engines array");
    let fixture = engines
        .iter()
        .find(|engine| engine["id"] == "fixture-tts")
        .expect("fixture engine reported");
    assert_eq!(fixture["availability"], "available");
    assert_eq!(fixture["voices"][0]["id"], "fixture-voice");
    assert_eq!(fixture["voices"][0]["availability"], "available");

    let piper = engines
        .iter()
        .find(|engine| engine["id"] == "piper")
        .expect("piper engine reported");
    assert_eq!(piper["availability"], "unavailable");
    assert!(
        piper["reason"].as_str().expect("piper unavailable reason").contains("piper"),
        "piper reason should explain unavailable runtime, log={}",
        log.path.display()
    );
    assert_eq!(piper["voices"][0]["id"], "missing-piper-model");
    assert_eq!(piper["voices"][0]["availability"], "unavailable");

    server.stop().await;
    Ok(())
}

#[tokio::test]
#[serial]
async fn voice_tts_backends_fall_back_to_fixture_defaults_without_runtime_config()
-> anyhow::Result<()> {
    let mut log = TestLog::new("tts-backends-fixture-default");
    let _config_guard = EnvVarGuard::unset("AH_VOICE_REST_CONFIG");
    let server = start_server().await?;
    let client = reqwest::Client::new();

    let response: Value = client
        .get(format!("{}/api/v1/voice/tts/backends", server.base_url))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    log.record(format!("response={response}"));

    assert_eq!(response["configSource"], "fixture-default");
    assert_eq!(response["defaultTtsEngineId"], "fixture-tts");
    assert!(
        response["engines"]
            .as_array()
            .expect("engines array")
            .iter()
            .any(|engine| engine["id"] == "fixture-tts" && engine["availability"] == "available"),
        "fixture fallback should expose available fixture TTS, log={}",
        log.path.display()
    );

    server.stop().await;
    Ok(())
}

#[tokio::test]
#[serial]
async fn voice_tts_preview_synthesizes_fixture_wav_without_audio_hardware() -> anyhow::Result<()> {
    let mut log = TestLog::new("tts-preview-fixture");
    let _config_guard = EnvVarGuard::unset("AH_VOICE_REST_CONFIG");
    let server = start_server().await?;
    let client = reqwest::Client::new();

    let response: Value = client
        .post(format!("{}/api/v1/voice/tts/preview", server.base_url))
        .json(&json!({
            "backendId": "fixture-tts",
            "voiceId": "fixture-voice",
            "text": "Preview this code:\n```rust\nfn main() {}\n```\nNow.",
            "sampleRateHz": 16000
        }))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    log.record(format!("response={response}"));

    assert_eq!(response["backendId"], "fixture-tts");
    assert_eq!(response["voiceId"], "fixture-voice");
    assert_eq!(response["contentType"], "audio/wav");
    assert_eq!(response["sampleRateHz"], 16000);
    assert_eq!(response["adapted"], true);
    assert!(
        response["text"].as_str().expect("adapted text").contains("Code block in rust"),
        "preview should apply content adaptation by default, log={}",
        log.path.display()
    );
    let audio = base64::engine::general_purpose::STANDARD
        .decode(response["audioBase64"].as_str().expect("base64 preview audio"))?;
    assert!(
        audio.starts_with(b"RIFF"),
        "preview should return a WAV RIFF header"
    );
    assert_eq!(response["audioBytes"], audio.len());
    assert_eq!(
        response["audioBlake3"],
        blake3::hash(&audio).to_hex().to_string()
    );
    assert!(
        response["durationMs"].as_u64().expect("duration") > 0,
        "fixture preview should have duration, log={}",
        log.path.display()
    );

    server.stop().await;
    Ok(())
}

#[tokio::test]
#[serial]
async fn voice_tts_preview_rejects_unavailable_backend_and_too_long_text() -> anyhow::Result<()> {
    let mut log = TestLog::new("tts-preview-errors");
    let temp_dir = tempfile::tempdir()?;
    let config_path = temp_dir.path().join("voice.toml");
    fs::write(
        &config_path,
        r#"
[voice]
enabled = true

[voice.pipeline]
default_asr = "fixture-asr"
default_tts = "fixture-tts"

[[voice.backends.asr]]
id = "fixture-asr"
kind = "fixture"

[[voice.backends.tts]]
id = "fixture-tts"
kind = "fixture"

[[voice.backends.tts]]
id = "piper"
kind = "local"
runtime = "/definitely/missing/piper"
model = "/definitely/missing/piper-model.onnx"
voice = "missing-piper-model"
"#,
    )?;
    let _config_guard = EnvVarGuard::set("AH_VOICE_REST_CONFIG", &config_path);
    let server = start_server().await?;
    let client = reqwest::Client::new();

    let unknown_backend_response = client
        .post(format!("{}/api/v1/voice/tts/preview", server.base_url))
        .json(&json!({
            "backendId": "not-a-configured-backend",
            "voiceId": "fixture-voice"
        }))
        .send()
        .await?;
    assert_eq!(unknown_backend_response.status(), StatusCode::NOT_FOUND);
    let unknown_backend: Value = unknown_backend_response.json().await?;
    log.record(format!("unknown-backend={unknown_backend}"));
    assert!(
        unknown_backend["detail"]
            .as_str()
            .expect("problem detail")
            .contains("not-a-configured-backend"),
        "unknown backend error should identify the rejected backend, log={}",
        log.path.display()
    );

    let unavailable_response = client
        .post(format!("{}/api/v1/voice/tts/preview", server.base_url))
        .json(&json!({
            "backendId": "piper",
            "voiceId": "missing-piper-model"
        }))
        .send()
        .await?;
    assert_eq!(unavailable_response.status(), StatusCode::BAD_REQUEST);
    let unavailable: Value = unavailable_response.json().await?;
    log.record(format!("unavailable={unavailable}"));
    assert!(
        unavailable["detail"].as_str().expect("problem detail").contains("unavailable"),
        "unavailable backend error should be clear, log={}",
        log.path.display()
    );

    let invalid_voice_response = client
        .post(format!("{}/api/v1/voice/tts/preview", server.base_url))
        .json(&json!({
            "backendId": "fixture-tts",
            "voiceId": "not-a-configured-voice"
        }))
        .send()
        .await?;
    assert_eq!(invalid_voice_response.status(), StatusCode::NOT_FOUND);
    let invalid_voice: Value = invalid_voice_response.json().await?;
    log.record(format!("invalid-voice={invalid_voice}"));
    assert!(
        invalid_voice["detail"]
            .as_str()
            .expect("problem detail")
            .contains("not-a-configured-voice"),
        "invalid voice error should identify the rejected voice, log={}",
        log.path.display()
    );

    let too_long_text = "x".repeat(600);
    let too_long = client
        .post(format!("{}/api/v1/voice/tts/preview", server.base_url))
        .json(&json!({
            "backendId": "fixture-tts",
            "voiceId": "fixture-voice",
            "text": too_long_text
        }))
        .send()
        .await?;
    assert_eq!(too_long.status(), StatusCode::PAYLOAD_TOO_LARGE);
    let too_long_body: Value = too_long.json().await?;
    log.record(format!("too-long={too_long_body}"));
    assert!(
        too_long_body["detail"].as_str().expect("problem detail").contains("at most"),
        "too-long text error should include limit, log={}",
        log.path.display()
    );

    server.stop().await;
    Ok(())
}

#[tokio::test]
#[serial]
async fn voice_always_on_stream_segments_and_transcribes_real_wav_chunks() -> anyhow::Result<()> {
    let mut log = TestLog::new("always-on-stream");
    std::env::set_var("AH_VOICE_TRANSCRIPTION_FIXTURE_TEXT", RESPONSE_TEXT);
    let server = start_server().await?;
    let client = reqwest::Client::new();

    let start: Value = client
        .post(format!("{}/api/v1/voice/always-on", server.base_url))
        .json(&json!({ "threshold": 0.02, "silenceMs": 20 }))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    log.record(format!("start: {start}"));
    let stream_id = start["streamId"].as_str().expect("stream id");

    let voiced = wav_bytes(16_000, 1600, 0.25);
    let voiced_hash = blake3::hash(&voiced).to_hex().to_string();
    let first: Value = client
        .post(format!(
            "{}/api/v1/voice/always-on/{stream_id}/chunks",
            server.base_url
        ))
        .header("content-type", "audio/wav")
        .header("x-agent-harbor-voice-sequence", "0")
        .body(voiced.clone())
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    log.record(format!("first chunk: {first}"));
    assert_eq!(first["audioBytes"], voiced.len());
    assert_eq!(first["audioBlake3"], voiced_hash);
    assert_eq!(first["openSegment"], true);
    assert_eq!(first["transcriptions"].as_array().unwrap().len(), 0);

    let silence = wav_bytes(16_000, 800, 0.0);
    let silence_hash = blake3::hash(&silence).to_hex().to_string();
    let second: Value = client
        .post(format!(
            "{}/api/v1/voice/always-on/{stream_id}/chunks",
            server.base_url
        ))
        .json(&json!({
            "audioBase64": base64::engine::general_purpose::STANDARD.encode(&silence),
            "contentType": "audio/wav",
            "sequence": 1,
            "last": true
        }))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    log.record(format!("second chunk: {second}"));
    assert_eq!(second["audioBytes"], silence.len());
    assert_eq!(second["audioBlake3"], silence_hash);
    assert_eq!(second["openSegment"], false);
    assert_eq!(second["vad"]["mode"], "threshold-vad");
    assert_eq!(
        second["transcriptions"][0]["correctedTranscript"],
        RESPONSE_TEXT
    );
    assert!(
        second["segments"][0]["startSample"].as_u64().unwrap() <= 1,
        "sine fixture should start voice at the first non-zero sample: {second}"
    );
    assert_eq!(second["segments"][0]["endSample"], 1600);
    let segment_samples = second["segments"][0]["endSample"].as_u64().unwrap()
        - second["segments"][0]["startSample"].as_u64().unwrap();
    assert_eq!(
        second["transcriptions"][0]["audioBytes"],
        44 + segment_samples * 2,
        "closed segment transcription must use the voiced segment WAV, not the silence chunk"
    );
    assert_ne!(second["transcriptions"][0]["audioBytes"], silence.len());

    let finalized: Value = client
        .delete(format!(
            "{}/api/v1/voice/always-on/{stream_id}",
            server.base_url
        ))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    log.record(format!("finalized: {finalized}"));
    assert_eq!(finalized["closedSegments"], 1);
    assert_eq!(finalized["openSegment"], false);

    let missing = client
        .delete(format!(
            "{}/api/v1/voice/always-on/{stream_id}",
            server.base_url
        ))
        .send()
        .await?;
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);

    server.stop().await;
    Ok(())
}

#[tokio::test]
#[serial]
async fn voice_endpoints_reject_bad_inputs_and_bound_streams() -> anyhow::Result<()> {
    std::env::set_var("AH_VOICE_TRANSCRIPTION_FIXTURE_TEXT", RESPONSE_TEXT);
    let server = start_server().await?;
    let client = reqwest::Client::new();

    let bad_content_type = client
        .post(format!("{}/api/v1/voice/transcriptions", server.base_url))
        .header("content-type", "text/plain")
        .body(wav_bytes(16_000, 8, 0.25))
        .send()
        .await?;
    assert_eq!(
        bad_content_type.status(),
        StatusCode::UNSUPPORTED_MEDIA_TYPE
    );

    let invalid_wav = client
        .post(format!("{}/api/v1/voice/transcriptions", server.base_url))
        .header("content-type", "audio/wav")
        .body("not wav")
        .send()
        .await?;
    assert_eq!(invalid_wav.status(), StatusCode::BAD_REQUEST);

    let empty_audio = client
        .post(format!("{}/api/v1/voice/transcriptions", server.base_url))
        .header("content-type", "audio/wav")
        .body(Vec::new())
        .send()
        .await?;
    assert_eq!(empty_audio.status(), StatusCode::BAD_REQUEST);

    let oversized_audio = client
        .post(format!("{}/api/v1/voice/transcriptions", server.base_url))
        .header("content-type", "audio/wav")
        .body(vec![0_u8; 16 * 1024 * 1024 + 1])
        .send()
        .await?;
    assert_eq!(oversized_audio.status(), StatusCode::PAYLOAD_TOO_LARGE);

    let missing_stream = client
        .post(format!(
            "{}/api/v1/voice/always-on/missing-stream/chunks",
            server.base_url
        ))
        .header("content-type", "audio/wav")
        .body(wav_bytes(16_000, 8, 0.25))
        .send()
        .await?;
    assert_eq!(missing_stream.status(), StatusCode::NOT_FOUND);

    let start: Value = client
        .post(format!("{}/api/v1/voice/always-on", server.base_url))
        .json(&json!({ "threshold": 0.02, "silenceMs": 20 }))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let stream_id = start["streamId"].as_str().expect("stream id");
    client
        .delete(format!(
            "{}/api/v1/voice/always-on/{stream_id}",
            server.base_url
        ))
        .send()
        .await?
        .error_for_status()?;
    let deleted_stream = client
        .post(format!(
            "{}/api/v1/voice/always-on/{stream_id}/chunks",
            server.base_url
        ))
        .header("content-type", "audio/wav")
        .body(wav_bytes(16_000, 8, 0.25))
        .send()
        .await?;
    assert_eq!(deleted_stream.status(), StatusCode::NOT_FOUND);

    let mut stream_ids = Vec::new();
    for _ in 0..64 {
        let response: Value = client
            .post(format!("{}/api/v1/voice/always-on", server.base_url))
            .json(&json!({}))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        stream_ids.push(response["streamId"].as_str().expect("stream id").to_string());
    }
    let too_many = client
        .post(format!("{}/api/v1/voice/always-on", server.base_url))
        .json(&json!({}))
        .send()
        .await?;
    assert_eq!(too_many.status(), StatusCode::BAD_REQUEST);
    for stream_id in stream_ids {
        client
            .delete(format!(
                "{}/api/v1/voice/always-on/{stream_id}",
                server.base_url
            ))
            .send()
            .await?
            .error_for_status()?;
    }

    server.stop().await;
    Ok(())
}

#[tokio::test]
#[serial]
async fn voice_transcription_uses_registry_pipeline_and_returns_artifact_metadata()
-> anyhow::Result<()> {
    let mut log = TestLog::new("registry-pipeline-transcription");
    let temp_dir = tempfile::tempdir()?;
    let config_path = temp_dir.path().join("voice.toml");
    let artifact_dir = temp_dir.path().join("artifacts");
    fs::write(
        &config_path,
        r#"
[voice]
enabled = true

[voice.pipeline]
default_asr = "fixture-asr"
default_vad = "fixture-vad"

[[voice.backends.asr]]
id = "fixture-asr"
kind = "fixture"
transcript = "check agent office metadata"

[[voice.backends.vad]]
id = "fixture-vad"
kind = "fixture"
"#,
    )?;
    let _config_guard = EnvVarGuard::set("AH_VOICE_REST_CONFIG", &config_path);
    let _artifact_guard = EnvVarGuard::set("AH_VOICE_REST_ARTIFACT_DIR", &artifact_dir);
    let server = start_server().await?;
    let client = reqwest::Client::new();

    let response: Value = client
        .post(format!("{}/api/v1/voice/transcriptions", server.base_url))
        .header("content-type", "audio/wav")
        .body(wav_bytes(16_000, 1_600, 0.25))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    log.record(format!("response={response}"));

    assert_eq!(response["transcript"], "check agent office metadata");
    assert_eq!(
        response["correctedTranscript"],
        "check AgentHarborFS metadata"
    );
    assert_eq!(response["backendId"], "fixture-asr");
    assert_eq!(response["correction"]["applied"], true);
    assert!(response["artifacts"]["inputAudioId"].as_str().is_some());
    assert!(response["artifacts"]["turnMetadataId"].as_str().is_some());
    assert!(
        artifact_dir.read_dir()?.next().is_some(),
        "expected persisted artifacts, log={}",
        log.path.display()
    );

    server.stop().await;
    Ok(())
}

#[tokio::test]
#[serial]
async fn voice_call_bridge_streams_turns_and_returns_assistant_audio() -> anyhow::Result<()> {
    let mut log = TestLog::new("persistent-call-bridge");
    let temp_dir = tempfile::tempdir()?;
    let config_path = temp_dir.path().join("voice-call.toml");
    let artifact_dir = temp_dir.path().join("call-artifacts");
    fs::write(
        &config_path,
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
transcript = "Harbor please draft dashboard smoke test"

[[voice.backends.tts]]
id = "fixture-tts"
kind = "fixture"

[[voice.backends.vad]]
id = "fixture-vad"
kind = "fixture"
"#,
    )?;
    let _config_guard = EnvVarGuard::set("AH_VOICE_REST_CONFIG", &config_path);
    let _artifact_guard = EnvVarGuard::set("AH_VOICE_REST_ARTIFACT_DIR", &artifact_dir);
    let server = start_server().await?;
    let client = reqwest::Client::new();

    let started: Value = client
        .post(format!("{}/api/v1/voice/calls", server.base_url))
        .json(&json!({
            "source": "alwaysOn",
            "threshold": 0.02,
            "silenceMs": 20,
            "scriptedReplies": ["Confirmed. Starting the dashboard smoke test task."]
        }))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    log.record(format!("started={started}"));
    let call_id = started["callId"].as_str().expect("call id");
    assert_eq!(started["source"], "alwaysOn");

    let voiced = wav_bytes(16_000, 1_600, 0.25);
    let first: Value = client
        .post(format!(
            "{}/api/v1/voice/calls/{call_id}/chunks",
            server.base_url
        ))
        .header("content-type", "audio/wav")
        .header("x-agent-harbor-voice-sequence", "0")
        .body(voiced)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    log.record(format!("first={first}"));
    assert_eq!(first["accepted"], true);
    assert_eq!(first["closed"], false);
    assert_eq!(first["events"].as_array().unwrap().len(), 0);

    let silence = wav_bytes(16_000, 800, 0.0);
    let second: Value = client
        .post(format!(
            "{}/api/v1/voice/calls/{call_id}/chunks",
            server.base_url
        ))
        .json(&json!({
            "audioBase64": base64::engine::general_purpose::STANDARD.encode(&silence),
            "contentType": "audio/wav",
            "sequence": 1
        }))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    log.record(format!("second={second}"));
    assert_eq!(second["accepted"], true);
    assert_eq!(second["closed"], true);
    let events = second["events"].as_array().expect("events");
    assert_eq!(
        events.len(),
        3,
        "expected user, assistant, ended events: {second}"
    );
    assert_eq!(events[0]["type"], "userTurn");
    assert_eq!(events[0]["source"], "alwaysOn");
    assert_eq!(events[0]["commandText"], "draft dashboard smoke test");
    assert_eq!(events[1]["type"], "assistantAudio");
    assert_eq!(
        events[1]["text"],
        "Confirmed. Starting the dashboard smoke test task."
    );
    assert!(events[1]["audioBytes"].as_u64().unwrap() > 44);
    assert_eq!(events[1]["contentType"], "audio/wav");
    assert_eq!(events[2]["type"], "ended");
    assert_eq!(events[2]["reason"], "agentCompleted");
    assert!(
        artifact_dir.read_dir()?.next().is_some(),
        "expected call artifacts, log={}",
        log.path.display()
    );

    let missing = client
        .delete(format!("{}/api/v1/voice/calls/{call_id}", server.base_url))
        .send()
        .await?;
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);

    server.stop().await;
    Ok(())
}

#[tokio::test]
#[serial]
async fn vmc6_webrtc_call_sends_live_manager_prompt_to_llm_and_returns_audio() -> anyhow::Result<()>
{
    let mut log = TestLog::new("vmc6-webrtc-llm-prompt");
    let temp_dir = tempfile::tempdir()?;
    let config_path = temp_dir.path().join("voice-call.toml");
    fs::write(
        &config_path,
        voice_call_config("What is blocking the current task"),
    )?;
    let _config_guard = EnvVarGuard::set("AH_VOICE_REST_CONFIG", &config_path);
    let llm = start_capture_llm_server().await?;
    let server = start_server().await?;
    let client = reqwest::Client::new();

    let started: Value = client
        .post(format!("{}/api/v1/voice/calls", server.base_url))
        .json(&json!({
            "source": "webRtcBridge",
            "threshold": 0.02,
            "silenceMs": 20,
            "workspaceId": "workspace-vmc6",
            "projectId": "project-vmc6",
            "taskId": "task-vmc6",
            "sessionId": "session-vmc6",
            "webUi": {
                "route": "/tasks/task-vmc6",
                "selectedTextSummary": "Current task shows a release blocker.",
                "focusedArtifactUri": "ah://tasks/task-vmc6/context-files/status"
            },
            "sourceContext": [{
                "key": "current-task",
                "source": "webui",
                "summary": "Task task-vmc6 is waiting on dependency review.",
                "resourceUri": "ah://tasks/task-vmc6"
            }],
            "assistantReports": [{
                "assistantId": "thinking-vmc6",
                "objective": "Find the highest risk blocker",
                "status": "completed",
                "summary": "Finding: dependency review blocks release.",
                "blockers": ["dependency review"]
            }],
            "consent": {
                "policyId": "vmc6-webui",
                "readCallContext": true,
                "readSourceContext": true,
                "exposeContextOutsideCall": false,
                "mutateTasksOrSessions": false,
                "launchOrStopAgents": false,
                "useScreenOrChannelContext": true
            },
            "llmProvider": {
                "apiStyle": "anthropic",
                "baseUrl": llm.base_url.clone(),
                "apiKey": "test-key",
                "model": "capture-model"
            }
        }))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    log.record(format!("started={started}"));
    let call_id = started["callId"].as_str().expect("call id");
    assert_eq!(started["source"], "webRtcBridge");

    client
        .post(format!(
            "{}/api/v1/voice/calls/{call_id}/chunks",
            server.base_url
        ))
        .header("content-type", "audio/wav")
        .header("x-agent-harbor-voice-sequence", "0")
        .body(wav_bytes(16_000, 1_600, 0.25))
        .send()
        .await?
        .error_for_status()?;

    let turn: Value = client
        .post(format!(
            "{}/api/v1/voice/calls/{call_id}/chunks",
            server.base_url
        ))
        .json(&json!({
            "audioBase64": base64::engine::general_purpose::STANDARD.encode(wav_bytes(16_000, 800, 0.0)),
            "contentType": "audio/wav",
            "sequence": 1
        }))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    log.record(format!("turn={turn}"));
    assert_eq!(turn["events"][0]["type"], "userTurn");
    assert_eq!(turn["events"][1]["type"], "assistantAudio");
    assert!(turn["events"][1]["audioBytes"].as_u64().unwrap() > 44);
    assert_eq!(turn["events"][1]["contentType"], "audio/wav");

    let captured = llm.captured.lock().await;
    assert_eq!(captured.len(), 1, "captured LLM requests: {captured:?}");
    let request = &captured[0];
    log.record(format!("captured_llm={request}"));
    assert_eq!(request["model"], "capture-model");
    assert_eq!(
        request["messages"][0]["content"],
        "What is blocking the current task"
    );
    let system = request["system"].as_str().expect("system prompt");
    assert!(system.contains("Response contract: keep spoken answers brief"));
    assert!(system.contains("latency-first"));
    assert!(system.contains("Clarification contract: only answer clear audio or text"));
    assert!(system.contains("vague or incomplete"));
    assert!(
        system.contains("deeper reasoning belongs in asynchronous Manager Thinking Assistants")
    );
    assert!(system.contains("live responder stays available for real-time speech"));
    assert!(system.contains("call-specific to-do/context file"));
    assert!(system.contains("Agent Harbor REST/API resources as ground truth"));
    assert!(system.contains("concise ranked findings"));
    assert!(system.contains("stale or missing reports must remain visible"));
    assert!(system.contains("Consent contract: ask before mutating tasks"));
    assert!(
        system.contains(
            "exposing captured screen, page, desktop, or channel context outside this call"
        )
    );
    assert!(system.contains("task=task-vmc6"));
    assert!(system.contains("Task task-vmc6 is waiting on dependency review."));
    assert!(system.contains("thinking-vmc6 [Completed]"));
    assert!(system.contains("Finding: dependency review blocks release."));
    drop(captured);

    server.stop().await;
    llm.stop().await;
    Ok(())
}

#[tokio::test]
#[serial]
async fn vmc6_telegram_call_redacts_channel_history_without_consent() -> anyhow::Result<()> {
    let mut log = TestLog::new("vmc6-telegram-redaction");
    let temp_dir = tempfile::tempdir()?;
    let config_path = temp_dir.path().join("voice-call.toml");
    fs::write(
        &config_path,
        voice_call_config("Review the Telegram request"),
    )?;
    let _config_guard = EnvVarGuard::set("AH_VOICE_REST_CONFIG", &config_path);
    let server = start_server().await?;
    let client = reqwest::Client::new();

    let started: Value = client
        .post(format!("{}/api/v1/voice/calls", server.base_url))
        .json(&json!({
            "source": "telegram",
            "participant": {
                "userId": "tg-user-vmc6",
                "displayName": "Telegram User"
            },
            "channel": {
                "channelId": "chat-vmc6",
                "threadId": "thread-vmc6",
                "displayName": "release"
            },
            "telegram": {
                "chatId": "chat-vmc6",
                "threadId": "thread-vmc6",
                "userId": "tg-user-vmc6",
                "username": "vmc6-user",
                "recentThreadSummary": "private deployment token appears in channel history"
            },
            "sourceContext": [{
                "key": "telegram-thread",
                "source": "telegram",
                "summary": "private thread history should not be exposed",
                "resourceUri": "ah://channels/telegram/chat-vmc6/threads/thread-vmc6",
                "requiresScreenOrChannelConsent": true
            }],
            "consent": {
                "policyId": "telegram-no-history",
                "readCallContext": true,
                "readSourceContext": true,
                "useScreenOrChannelContext": false
            },
            "scriptedReplies": ["Acknowledged."]
        }))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let call_id = started["callId"].as_str().expect("call id");

    let snapshot: Value = client
        .get(format!(
            "{}/api/v1/voice/calls/{call_id}/context",
            server.base_url
        ))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    log.record(format!("snapshot={snapshot}"));
    assert_eq!(snapshot["call"]["source"], "telegram");
    assert_eq!(snapshot["call"]["channel"]["channel_id"], "chat-vmc6");
    let prompt_text = snapshot["prompt"]["text"].as_str().expect("prompt text");
    assert!(prompt_text.contains("Telegram chat_id=chat-vmc6"));
    assert!(prompt_text.contains("thread=thread-vmc6"));
    assert!(prompt_text.contains("recent_thread=redacted: consent required"));
    assert!(!prompt_text.contains("private deployment token"));
    assert!(!prompt_text.contains("private thread history should not be exposed"));
    let channel = snapshot["channel"].as_array().unwrap();
    assert!(channel.iter().any(|item| {
        item["resourceUri"] == "ah://channels/telegram/chat-vmc6/threads/thread-vmc6"
            && item["redaction"]["redacted"] == true
            && item["summary"] == "redacted: consent required"
    }));

    server.stop().await;
    Ok(())
}

#[tokio::test]
#[serial]
async fn vmc6_desktop_always_on_redacts_screen_and_hangup_is_user_requested() -> anyhow::Result<()>
{
    let mut log = TestLog::new("vmc6-desktop-always-on");
    let temp_dir = tempfile::tempdir()?;
    let config_path = temp_dir.path().join("voice-call.toml");
    fs::write(
        &config_path,
        voice_call_sequence_config(&["Harbor please inspect desktop status", "hang up"]),
    )?;
    let _config_guard = EnvVarGuard::set("AH_VOICE_REST_CONFIG", &config_path);
    let server = start_server().await?;
    let client = reqwest::Client::new();

    let started: Value = client
        .post(format!("{}/api/v1/voice/calls", server.base_url))
        .json(&json!({
            "source": "alwaysOn",
            "desktop": {
                "appName": "Terminal",
                "windowTitle": "secret incident window",
                "screenContextSummary": "private terminal output"
            },
            "consent": {
                "policyId": "desktop-no-screen",
                "readCallContext": true,
                "readSourceContext": true,
                "useScreenOrChannelContext": false
            },
            "threshold": 0.02,
            "silenceMs": 20,
            "scriptedReplies": ["I will check the visible desktop state.", "Ending the call."]
        }))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let call_id = started["callId"].as_str().expect("call id");
    assert_eq!(started["source"], "alwaysOn");

    let snapshot: Value = client
        .get(format!(
            "{}/api/v1/voice/calls/{call_id}/context",
            server.base_url
        ))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    log.record(format!("snapshot={snapshot}"));
    let prompt_text = snapshot["prompt"]["text"].as_str().expect("prompt text");
    assert!(prompt_text.contains("Always-on leader wake"));
    assert!(prompt_text.contains("app=Terminal"));
    assert!(prompt_text.contains("window=redacted: consent required"));
    assert!(prompt_text.contains("screen_context=redacted: consent required"));
    assert!(!prompt_text.contains("secret incident window"));
    assert!(!prompt_text.contains("private terminal output"));
    assert_eq!(snapshot["surface"][0]["redaction"]["redacted"], true);
    assert_eq!(
        snapshot["surface"][0]["summary"],
        "redacted: consent required"
    );

    client
        .post(format!(
            "{}/api/v1/voice/calls/{call_id}/chunks",
            server.base_url
        ))
        .header("content-type", "audio/wav")
        .header("x-agent-harbor-voice-sequence", "0")
        .body(wav_bytes(16_000, 1_600, 0.25))
        .send()
        .await?
        .error_for_status()?;
    let first_turn: Value = client
        .post(format!(
            "{}/api/v1/voice/calls/{call_id}/chunks",
            server.base_url
        ))
        .json(&json!({
            "audioBase64": base64::engine::general_purpose::STANDARD.encode(wav_bytes(16_000, 800, 0.0)),
            "contentType": "audio/wav",
            "sequence": 1
        }))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    log.record(format!("first_turn={first_turn}"));
    assert_eq!(
        first_turn["events"][0]["commandText"],
        "inspect desktop status"
    );
    assert_eq!(first_turn["closed"], false);

    client
        .post(format!(
            "{}/api/v1/voice/calls/{call_id}/chunks",
            server.base_url
        ))
        .header("content-type", "audio/wav")
        .header("x-agent-harbor-voice-sequence", "2")
        .body(wav_bytes(16_000, 1_600, 0.25))
        .send()
        .await?
        .error_for_status()?;
    let hangup: Value = client
        .post(format!(
            "{}/api/v1/voice/calls/{call_id}/chunks",
            server.base_url
        ))
        .json(&json!({
            "audioBase64": base64::engine::general_purpose::STANDARD.encode(wav_bytes(16_000, 800, 0.0)),
            "contentType": "audio/wav",
            "sequence": 3
        }))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    log.record(format!("hangup={hangup}"));
    assert_eq!(hangup["events"][0]["commandText"], "hang up");
    assert_eq!(hangup["events"][0]["userRequestedEnd"], true);
    assert_eq!(hangup["events"][2]["type"], "ended");
    assert_eq!(hangup["events"][2]["reason"], "userRequested");

    server.stop().await;
    Ok(())
}

#[tokio::test]
#[serial]
async fn vmc6_manager_thinking_reports_and_interventions_are_linked_to_call() -> anyhow::Result<()>
{
    let mut log = TestLog::new("vmc6-thinking-intervention");
    let temp_dir = tempfile::tempdir()?;
    let config_path = temp_dir.path().join("voice-call.toml");
    fs::write(
        &config_path,
        voice_call_config("Check task intervention risk"),
    )?;
    let _config_guard = EnvVarGuard::set("AH_VOICE_REST_CONFIG", &config_path);
    let workspace = tempfile::tempdir()?;
    let task_id = format!("task-{}", Uuid::new_v4());
    let (server, session_id) =
        start_server_with_running_task(&task_id, workspace.path().to_string_lossy().as_ref())
            .await?;
    let client = reqwest::Client::new();

    let started: Value = client
        .post(format!("{}/api/v1/voice/calls", server.base_url))
        .json(&json!({
            "source": "webRtcBridge",
            "taskId": task_id,
            "webUi": {
                "route": "/tasks/intervention"
            },
            "scriptedReplies": ["I will ask before intervening."]
        }))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let call_id = started["callId"].as_str().expect("call id");

    let spawned: Value = client
        .post(format!(
            "{}/api/v1/manager/thinking-assistants",
            server.base_url
        ))
        .json(&json!({
            "callId": call_id,
            "taskId": task_id,
            "source": "voice-call",
            "objective": "Evaluate whether pausing the task is warranted",
            "deadlineMs": 10_000,
            "reportCadenceMs": 10_000,
            "contextFileName": "vmc6-thinking",
            "memoryFilename": "vmc6-memory.md"
        }))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    log.record(format!("spawned={spawned}"));
    assert_eq!(spawned["callId"], call_id);
    let assistant_id = spawned["assistantId"].as_str().expect("assistant id");

    let reported: Value = client
        .post(format!(
            "{}/api/v1/manager/thinking-assistants/{assistant_id}/reports",
            server.base_url
        ))
        .json(&json!({
            "status": "running",
            "summary": "Pause might be useful after explicit approval.",
            "rankedFindings": ["Worker is waiting on user-visible consent"],
            "blockers": ["No consent yet"],
            "nextActions": ["Ask before pausing"],
            "contextUpdate": "Linked VMC6 call report."
        }))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    log.record(format!("reported={reported}"));
    assert_eq!(reported["callId"], call_id);
    assert!(
        reported["reports"][0]["persistedResourceUris"]
            .as_array()
            .unwrap()
            .contains(&json!(format!(
                "ah://tasks/{task_id}/context-files/vmc6-thinking"
            )))
    );
    assert!(
        reported["reports"][0]["persistedResourceUris"]
            .as_array()
            .unwrap()
            .contains(&json!(format!(
                "ah://tasks/{task_id}/memory/vmc6-memory.md"
            )))
    );

    let denied = client
        .post(format!(
            "{}/api/v1/manager/thinking-assistants/{assistant_id}/interventions",
            server.base_url
        ))
        .json(&json!({
            "action": "pauseTask",
            "targetUri": format!("ah://tasks/{task_id}"),
            "rationale": "Pause until the manager approves the risk.",
            "riskLevel": "medium",
            "requiresConsent": true,
            "consentGranted": false,
            "dryRun": false
        }))
        .send()
        .await?;
    log.record(format!("denied_status={}", denied.status()));
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);

    let sessions_after_denied: Value = client
        .get(format!(
            "{}/api/v1/tasks/{task_id}/sessions",
            server.base_url
        ))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    log.record(format!("sessions_after_denied={sessions_after_denied}"));
    assert_eq!(sessions_after_denied["total"], 1);
    assert_eq!(sessions_after_denied["sessions"][0]["id"], session_id);
    assert_eq!(sessions_after_denied["sessions"][0]["status"], "running");

    let dry_run: Value = client
        .post(format!(
            "{}/api/v1/manager/thinking-assistants/{assistant_id}/interventions",
            server.base_url
        ))
        .json(&json!({
            "action": "pauseTask",
            "targetUri": format!("ah://tasks/{task_id}"),
            "rationale": "Preview the pause before mutating state.",
            "riskLevel": "medium",
            "requiresConsent": true,
            "consentGranted": true,
            "dryRun": true
        }))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    log.record(format!("dry_run={dry_run}"));
    assert_eq!(dry_run["intervention"]["allowed"], true);
    assert_eq!(dry_run["intervention"]["applied"], false);
    assert_eq!(dry_run["intervention"]["consentBasis"], "dry-run");

    let sessions_after_dry_run: Value = client
        .get(format!(
            "{}/api/v1/tasks/{task_id}/sessions",
            server.base_url
        ))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    log.record(format!("sessions_after_dry_run={sessions_after_dry_run}"));
    assert_eq!(sessions_after_dry_run["total"], 1);
    assert_eq!(sessions_after_dry_run["sessions"][0]["id"], session_id);
    assert_eq!(sessions_after_dry_run["sessions"][0]["status"], "running");

    let dishonest_consent = client
        .post(format!(
            "{}/api/v1/manager/thinking-assistants/{assistant_id}/interventions",
            server.base_url
        ))
        .json(&json!({
            "action": "pauseTask",
            "targetUri": format!("ah://tasks/{task_id}"),
            "rationale": "Consent flag without a consent-required request must not authorize mutation.",
            "riskLevel": "medium",
            "requiresConsent": false,
            "consentGranted": true,
            "dryRun": false
        }))
        .send()
        .await?;
    log.record(format!(
        "dishonest_consent_status={}",
        dishonest_consent.status()
    ));
    assert_eq!(dishonest_consent.status(), StatusCode::FORBIDDEN);

    let sessions_after_dishonest_consent: Value = client
        .get(format!(
            "{}/api/v1/tasks/{task_id}/sessions",
            server.base_url
        ))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    log.record(format!(
        "sessions_after_dishonest_consent={sessions_after_dishonest_consent}"
    ));
    assert_eq!(sessions_after_dishonest_consent["total"], 1);
    assert_eq!(
        sessions_after_dishonest_consent["sessions"][0]["id"],
        session_id
    );
    assert_eq!(
        sessions_after_dishonest_consent["sessions"][0]["status"],
        "running"
    );

    let overbroad_target = client
        .post(format!(
            "{}/api/v1/manager/thinking-assistants/{assistant_id}/interventions",
            server.base_url
        ))
        .json(&json!({
            "action": "pauseTask",
            "targetUri": format!("ah://tasks/{task_id}?scope=sessions"),
            "rationale": "Target parsing must reject query-bearing task URIs.",
            "riskLevel": "medium",
            "requiresConsent": true,
            "consentGranted": true,
            "dryRun": false
        }))
        .send()
        .await?;
    log.record(format!(
        "overbroad_target_status={}",
        overbroad_target.status()
    ));
    assert_eq!(overbroad_target.status(), StatusCode::BAD_REQUEST);

    let sessions_after_overbroad_target: Value = client
        .get(format!(
            "{}/api/v1/tasks/{task_id}/sessions",
            server.base_url
        ))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    log.record(format!(
        "sessions_after_overbroad_target={sessions_after_overbroad_target}"
    ));
    assert_eq!(sessions_after_overbroad_target["total"], 1);
    assert_eq!(
        sessions_after_overbroad_target["sessions"][0]["id"],
        session_id
    );
    assert_eq!(
        sessions_after_overbroad_target["sessions"][0]["status"],
        "running"
    );

    let allowed: Value = client
        .post(format!(
            "{}/api/v1/manager/thinking-assistants/{assistant_id}/interventions",
            server.base_url
        ))
        .json(&json!({
            "action": "pauseTask",
            "targetUri": format!("ah://tasks/{task_id}"),
            "rationale": "User explicitly approved pausing the task.",
            "riskLevel": "medium",
            "requiresConsent": true,
            "consentGranted": true,
            "dryRun": false
        }))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    log.record(format!("allowed={allowed}"));
    assert_eq!(allowed["assistant"]["callId"], call_id);
    assert_eq!(allowed["intervention"]["allowed"], true);
    assert_eq!(allowed["intervention"]["applied"], true);
    assert_eq!(allowed["intervention"]["consentBasis"], "explicit-consent");
    assert_eq!(
        allowed["intervention"]["targetUri"],
        format!("ah://tasks/{task_id}")
    );

    let sessions_after_pause: Value = client
        .get(format!(
            "{}/api/v1/tasks/{task_id}/sessions",
            server.base_url
        ))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    log.record(format!("sessions_after_pause={sessions_after_pause}"));
    assert_eq!(sessions_after_pause["total"], 1);
    assert_eq!(sessions_after_pause["sessions"][0]["id"], session_id);
    assert_eq!(sessions_after_pause["sessions"][0]["status"], "paused");

    let fetched: Value = client
        .get(format!(
            "{}/api/v1/manager/thinking-assistants/{assistant_id}",
            server.base_url
        ))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    log.record(format!("audit={fetched}"));
    assert_eq!(fetched["callId"], call_id);
    let audit = fetched["interventions"].as_array().unwrap();
    assert_eq!(audit.len(), 5);
    assert_eq!(audit[0]["allowed"], false);
    assert_eq!(audit[0]["applied"], false);
    assert_eq!(
        audit[0]["denialReason"],
        "intervention requires consent and no matching consent was granted"
    );
    assert_eq!(audit[1]["allowed"], true);
    assert_eq!(audit[1]["applied"], false);
    assert_eq!(audit[1]["consentBasis"], "dry-run");
    assert_eq!(audit[2]["allowed"], false);
    assert_eq!(audit[2]["applied"], false);
    assert_eq!(
        audit[2]["denialReason"],
        "mutating intervention is outside this assistant's authorization"
    );
    assert_eq!(audit[3]["allowed"], true);
    assert_eq!(audit[3]["applied"], false);
    assert_eq!(audit[3]["consentBasis"], "explicit-consent");
    assert_eq!(audit[4]["allowed"], true);
    assert_eq!(audit[4]["applied"], true);
    assert_eq!(audit[4]["consentBasis"], "explicit-consent");

    let context_log = std::fs::read_to_string(workspace.path().join(".ah/vmc6-thinking.md"))?;
    assert!(context_log.contains(call_id));
    assert!(context_log.contains("Linked VMC6 call report."));
    let memory_log = std::fs::read_to_string(workspace.path().join(".ah/memory/vmc6-memory.md"))?;
    assert!(memory_log.contains(call_id));
    assert!(memory_log.contains("Worker is waiting on user-visible consent"));

    server.stop().await;
    Ok(())
}

#[tokio::test]
#[serial]
async fn voice_call_chunk_ordering_rejects_duplicate_without_duplicate_turns() -> anyhow::Result<()>
{
    let mut log = TestLog::new("persistent-call-ordering");
    let temp_dir = tempfile::tempdir()?;
    let config_path = temp_dir.path().join("voice-call.toml");
    fs::write(
        &config_path,
        voice_call_config("Harbor please draft dashboard smoke test"),
    )?;
    let _config_guard = EnvVarGuard::set("AH_VOICE_REST_CONFIG", &config_path);
    let server = start_server().await?;
    let client = reqwest::Client::new();

    let started: Value = client
        .post(format!("{}/api/v1/voice/calls", server.base_url))
        .json(&json!({
            "source": "alwaysOn",
            "threshold": 0.02,
            "silenceMs": 20,
            "scriptedReplies": ["First response.", "Second response."]
        }))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let call_id = started["callId"].as_str().expect("call id");
    assert_eq!(started["nextSequence"], 0);

    client
        .post(format!(
            "{}/api/v1/voice/calls/{call_id}/chunks",
            server.base_url
        ))
        .header("content-type", "audio/wav")
        .header("x-agent-harbor-voice-sequence", "0")
        .body(wav_bytes(16_000, 1_600, 0.25))
        .send()
        .await?
        .error_for_status()?;

    let closed_turn: Value = client
        .post(format!(
            "{}/api/v1/voice/calls/{call_id}/chunks",
            server.base_url
        ))
        .json(&json!({
            "audioBase64": base64::engine::general_purpose::STANDARD.encode(wav_bytes(16_000, 800, 0.0)),
            "contentType": "audio/wav",
            "sequence": 1
        }))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    log.record(format!("closed_turn={closed_turn}"));
    assert_eq!(closed_turn["nextSequence"], 2);
    assert_eq!(closed_turn["events"].as_array().unwrap().len(), 2);

    let duplicate = client
        .post(format!(
            "{}/api/v1/voice/calls/{call_id}/chunks",
            server.base_url
        ))
        .header("content-type", "audio/wav")
        .header("x-agent-harbor-voice-sequence", "1")
        .body(wav_bytes(16_000, 800, 0.0))
        .send()
        .await?;
    assert_eq!(duplicate.status(), StatusCode::BAD_REQUEST);

    let reconnect: Value = client
        .post(format!(
            "{}/api/v1/voice/calls/{call_id}/reconnect",
            server.base_url
        ))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    log.record(format!("reconnect={reconnect}"));
    assert_eq!(reconnect["nextSequence"], 2);
    assert_eq!(reconnect["completedTurns"], 1);
    assert_eq!(reconnect["closed"], false);

    server.stop().await;
    Ok(())
}

#[tokio::test]
#[serial]
async fn voice_call_reconnect_returns_current_sequence_and_preserves_call() -> anyhow::Result<()> {
    let mut log = TestLog::new("persistent-call-reconnect");
    let temp_dir = tempfile::tempdir()?;
    let config_path = temp_dir.path().join("voice-call.toml");
    fs::write(
        &config_path,
        voice_call_config("Harbor please draft dashboard smoke test"),
    )?;
    let _config_guard = EnvVarGuard::set("AH_VOICE_REST_CONFIG", &config_path);
    let server = start_server().await?;
    let client = reqwest::Client::new();

    let started: Value = client
        .post(format!("{}/api/v1/voice/calls", server.base_url))
        .json(&json!({
            "source": "alwaysOn",
            "threshold": 0.02,
            "silenceMs": 20,
            "idleTimeoutMs": 10_000,
            "maxDurationMs": 20_000,
            "scriptedReplies": ["Still active.", "Second response."]
        }))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let call_id = started["callId"].as_str().expect("call id");

    client
        .post(format!(
            "{}/api/v1/voice/calls/{call_id}/chunks",
            server.base_url
        ))
        .header("content-type", "audio/wav")
        .header("x-agent-harbor-voice-sequence", "0")
        .body(wav_bytes(16_000, 1_600, 0.25))
        .send()
        .await?
        .error_for_status()?;

    let reconnect: Value = client
        .post(format!(
            "{}/api/v1/voice/calls/{call_id}/reconnect",
            server.base_url
        ))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    log.record(format!("reconnect={reconnect}"));
    assert_eq!(reconnect["nextSequence"], 1);
    assert_eq!(reconnect["completedTurns"], 0);
    assert_eq!(reconnect["closed"], false);
    assert_eq!(reconnect["idleTimeoutMs"], 10_000);
    assert_eq!(reconnect["maxDurationMs"], 20_000);

    let continued: Value = client
        .post(format!(
            "{}/api/v1/voice/calls/{call_id}/chunks",
            server.base_url
        ))
        .json(&json!({
            "audioBase64": base64::engine::general_purpose::STANDARD.encode(wav_bytes(16_000, 800, 0.0)),
            "contentType": "audio/wav",
            "sequence": 1
        }))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(continued["nextSequence"], 2);
    assert_eq!(continued["events"].as_array().unwrap().len(), 2);

    server.stop().await;
    Ok(())
}

#[tokio::test]
#[serial]
async fn voice_call_follow_up_after_always_on_leader_wake_does_not_need_leader_phrase()
-> anyhow::Result<()> {
    let mut log = TestLog::new("persistent-call-follow-up-no-leader");
    let temp_dir = tempfile::tempdir()?;
    let config_path = temp_dir.path().join("voice-call.toml");
    fs::write(
        &config_path,
        voice_call_sequence_config(&[
            "Harbor please draft dashboard smoke test",
            "confirm the dashboard smoke test",
        ]),
    )?;
    let _config_guard = EnvVarGuard::set("AH_VOICE_REST_CONFIG", &config_path);
    let server = start_server().await?;
    let client = reqwest::Client::new();

    let started: Value = client
        .post(format!("{}/api/v1/voice/calls", server.base_url))
        .json(&json!({
            "source": "alwaysOn",
            "threshold": 0.02,
            "silenceMs": 20,
            "scriptedReplies": ["Drafted.", "Confirmed."]
        }))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let call_id = started["callId"].as_str().expect("call id");

    client
        .post(format!(
            "{}/api/v1/voice/calls/{call_id}/chunks",
            server.base_url
        ))
        .header("content-type", "audio/wav")
        .header("x-agent-harbor-voice-sequence", "0")
        .body(wav_bytes(16_000, 1_600, 0.25))
        .send()
        .await?
        .error_for_status()?;
    let first_turn: Value = client
        .post(format!(
            "{}/api/v1/voice/calls/{call_id}/chunks",
            server.base_url
        ))
        .json(&json!({
            "audioBase64": base64::engine::general_purpose::STANDARD.encode(wav_bytes(16_000, 800, 0.0)),
            "contentType": "audio/wav",
            "sequence": 1
        }))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    log.record(format!("first_turn={first_turn}"));
    assert_eq!(
        first_turn["events"][0]["commandText"],
        "draft dashboard smoke test"
    );

    client
        .post(format!(
            "{}/api/v1/voice/calls/{call_id}/chunks",
            server.base_url
        ))
        .header("content-type", "audio/wav")
        .header("x-agent-harbor-voice-sequence", "2")
        .body(wav_bytes(16_000, 1_600, 0.25))
        .send()
        .await?
        .error_for_status()?;
    let second_turn: Value = client
        .post(format!(
            "{}/api/v1/voice/calls/{call_id}/chunks",
            server.base_url
        ))
        .json(&json!({
            "audioBase64": base64::engine::general_purpose::STANDARD.encode(wav_bytes(16_000, 800, 0.0)),
            "contentType": "audio/wav",
            "sequence": 3
        }))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    log.record(format!("second_turn={second_turn}"));
    assert_eq!(
        second_turn["events"][0]["commandText"],
        "confirm the dashboard smoke test"
    );
    assert_eq!(second_turn["events"][2]["reason"], "agentCompleted");

    server.stop().await;
    Ok(())
}

#[tokio::test]
#[serial]
async fn voice_call_idle_timeout_closes_and_removes_call() -> anyhow::Result<()> {
    let temp_dir = tempfile::tempdir()?;
    let config_path = temp_dir.path().join("voice-call.toml");
    fs::write(&config_path, voice_call_config("Harbor please wait"))?;
    let _config_guard = EnvVarGuard::set("AH_VOICE_REST_CONFIG", &config_path);
    let server = start_server().await?;
    let client = reqwest::Client::new();

    let started: Value = client
        .post(format!("{}/api/v1/voice/calls", server.base_url))
        .json(&json!({
            "source": "alwaysOn",
            "idleTimeoutMs": 1,
            "maxDurationMs": 10_000,
            "scriptedReplies": ["unused"]
        }))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let call_id = started["callId"].as_str().expect("call id");
    tokio::time::sleep(Duration::from_millis(5)).await;

    let expired: Value = client
        .post(format!(
            "{}/api/v1/voice/calls/{call_id}/reconnect",
            server.base_url
        ))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(expired["closed"], true);
    assert_eq!(expired["terminalReason"], "idleTimeout");
    assert_eq!(expired["events"][0]["reason"], "idleTimeout");

    let missing = client
        .post(format!(
            "{}/api/v1/voice/calls/{call_id}/reconnect",
            server.base_url
        ))
        .send()
        .await?;
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);

    server.stop().await;
    Ok(())
}

#[tokio::test]
#[serial]
async fn voice_call_max_duration_closes_on_next_operation() -> anyhow::Result<()> {
    let temp_dir = tempfile::tempdir()?;
    let config_path = temp_dir.path().join("voice-call.toml");
    fs::write(&config_path, voice_call_config("Harbor please wait"))?;
    let _config_guard = EnvVarGuard::set("AH_VOICE_REST_CONFIG", &config_path);
    let server = start_server().await?;
    let client = reqwest::Client::new();

    let started: Value = client
        .post(format!("{}/api/v1/voice/calls", server.base_url))
        .json(&json!({
            "source": "alwaysOn",
            "idleTimeoutMs": 10_000,
            "maxDurationMs": 1,
            "scriptedReplies": ["unused"]
        }))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let call_id = started["callId"].as_str().expect("call id");
    tokio::time::sleep(Duration::from_millis(5)).await;

    let expired: Value = client
        .post(format!(
            "{}/api/v1/voice/calls/{call_id}/chunks",
            server.base_url
        ))
        .header("content-type", "audio/wav")
        .header("x-agent-harbor-voice-sequence", "0")
        .body(wav_bytes(16_000, 1_600, 0.25))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(expired["closed"], true);
    assert_eq!(expired["events"][0]["reason"], "maxDuration");

    server.stop().await;
    Ok(())
}

#[tokio::test]
#[serial]
async fn voice_call_context_snapshot_exposes_telegram_call_prompt_and_contract()
-> anyhow::Result<()> {
    let mut log = TestLog::new("call-context-snapshot");
    let temp_dir = tempfile::tempdir()?;
    let config_path = temp_dir.path().join("voice-call.toml");
    fs::write(
        &config_path,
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
transcript = "Harbor please review the Telegram task"

[[voice.backends.tts]]
id = "fixture-tts"
kind = "fixture"

[[voice.backends.vad]]
id = "fixture-vad"
kind = "fixture"
"#,
    )?;
    let _config_guard = EnvVarGuard::set("AH_VOICE_REST_CONFIG", &config_path);
    let server = start_server().await?;
    let client = reqwest::Client::new();

    let started: Value = client
        .post(format!("{}/api/v1/voice/calls", server.base_url))
        .json(&json!({
            "source": "telegram",
            "locale": "en-US",
            "participant": {
                "userId": "tg-user-7",
                "displayName": "Ada"
            },
            "channel": {
                "channelId": "chat-42",
                "threadId": "thread-99",
                "displayName": "ops"
            },
            "telegram": {
                "chatId": "chat-42",
                "threadId": "thread-99",
                "userId": "tg-user-7",
                "username": "ada",
                "recentThreadSummary": "Need a concise deployment status."
            },
            "consent": {
                "policyId": "telegram-read",
                "readCallContext": true,
                "readSourceContext": true,
                "useScreenOrChannelContext": true
            },
            "sourceContext": [{
                "key": "telegram-thread",
                "source": "telegram",
                "summary": "Deployment status question from Telegram.",
                "resourceUri": "ah://channels/telegram/chat-42/threads/thread-99",
                "requiresScreenOrChannelConsent": true
            }],
            "scriptedReplies": ["Acknowledged."]
        }))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    log.record(format!("started={started}"));
    let call_id = started["callId"].as_str().expect("call id");

    let snapshot: Value = client
        .get(format!(
            "{}/api/v1/voice/calls/{call_id}/context",
            server.base_url
        ))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    log.record(format!("snapshot={snapshot}"));

    assert_eq!(
        snapshot["call"]["resourceUri"],
        format!("ah://voice/calls/{call_id}")
    );
    assert_eq!(
        snapshot["call"]["backendIds"]["asr_backend_id"],
        "fixture-asr"
    );
    assert_eq!(
        snapshot["call"]["backendIds"]["tts_backend_id"],
        "fixture-tts"
    );
    assert_eq!(
        snapshot["call"]["backendIds"]["vad_backend_id"],
        "fixture-vad"
    );
    assert_eq!(snapshot["consent"]["policy_id"], "telegram-read");
    assert_eq!(
        snapshot["consent"]["scope"]["mutate_tasks_or_sessions"],
        false
    );
    let prompt_text = snapshot["prompt"]["text"].as_str().expect("prompt text");
    assert!(prompt_text.contains("Response contract: keep spoken answers brief"));
    assert!(prompt_text.contains("Delegation contract:"));
    assert!(prompt_text.contains("Clarification contract: only answer clear audio or text"));
    assert!(prompt_text.contains("call-specific to-do/context file"));
    assert!(prompt_text.contains("Agent Harbor REST/API resources as ground truth"));
    assert!(prompt_text.contains("concise ranked findings"));
    assert!(prompt_text.contains("live responder stays available for real-time speech"));
    assert!(prompt_text.contains("Interruption contract:"));
    assert!(prompt_text.contains("align conversation state with what the user actually heard"));
    assert!(prompt_text.contains("Consent contract:"));
    assert!(
        snapshot["resources"].as_array().unwrap().iter().any(|item| {
            item["resourceUri"] == "ah://channels/telegram/chat-42/threads/thread-99"
                && item["provenance"]["source"] == "telegram"
                && item["freshness"]["stale"] == false
                && item["redaction"]["redacted"] == false
        })
    );

    client
        .delete(format!("{}/api/v1/voice/calls/{call_id}", server.base_url))
        .send()
        .await?
        .error_for_status()?;
    let closed = client
        .get(format!(
            "{}/api/v1/voice/calls/{call_id}/context",
            server.base_url
        ))
        .send()
        .await?;
    assert_eq!(closed.status(), StatusCode::NOT_FOUND);

    server.stop().await;
    Ok(())
}

#[tokio::test]
#[serial]
async fn manager_context_snapshot_returns_webui_and_telegram_resource_contract()
-> anyhow::Result<()> {
    let mut log = TestLog::new("manager-context-snapshot");
    let server = start_server().await?;
    let client = reqwest::Client::new();

    let webui: Value = client
        .get(format!(
            "{}/api/v1/manager/context-snapshot",
            server.base_url
        ))
        .query(&[
            ("source", "webUi"),
            ("workspaceId", "workspace-1"),
            ("projectId", "project-1"),
            ("taskId", "task-1"),
            ("sessionId", "session-1"),
            ("route", "/tasks/task-1"),
            ("selectedTextSummary", "current WebUI selection"),
            (
                "focusedArtifactUri",
                "ah://tasks/task-1/context-files/notes",
            ),
        ])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    log.record(format!("webui={webui}"));
    assert_eq!(webui["workspace"]["workspaceId"], "workspace-1");
    assert_eq!(webui["project"]["taskId"], "task-1");
    assert!(webui["resources"].as_array().unwrap().iter().any(|item| {
        item["resourceUri"] == "ah://tasks/task-1"
            && item["provenance"]["collectedVia"] == "manager-context-snapshot"
            && item["freshness"]["capturedAt"].as_str().is_some()
            && item["redaction"]["redacted"] == false
    }));
    assert!(
        webui["resources"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| { item["resourceUri"] == "ah://sessions/session-1" })
    );
    assert!(webui["surface"].as_array().unwrap().iter().any(|item| {
        item["resourceUri"] == "ah://webui/routes/tasks/task-1"
            && item["summary"] == "current WebUI selection"
    }));

    let telegram: Value = client
        .get(format!(
            "{}/api/v1/manager/context-snapshot",
            server.base_url
        ))
        .query(&[
            ("source", "telegram"),
            ("telegramChatId", "chat-77"),
            ("telegramThreadId", "topic-3"),
            ("telegramUserId", "tg-user-8"),
            ("telegramUsername", "grace"),
            ("recentThreadSummary", "Telegram origin metadata summary"),
            ("allowChannelHistory", "true"),
        ])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    log.record(format!("telegram={telegram}"));
    assert!(telegram["channel"].as_array().unwrap().iter().any(|item| {
        item["resourceUri"] == "ah://channels/telegram/chat-77/threads/topic-3"
            && item["summary"] == "Telegram origin metadata summary"
            && item["provenance"]["source"] == "telegram"
            && item["redaction"]["redacted"] == false
    }));

    server.stop().await;
    Ok(())
}

#[tokio::test]
#[serial]
async fn manager_context_snapshot_redacts_screen_and_channel_without_consent() -> anyhow::Result<()>
{
    let mut log = TestLog::new("manager-context-redaction");
    let server = start_server().await?;
    let client = reqwest::Client::new();

    let redacted_desktop: Value = client
        .get(format!(
            "{}/api/v1/manager/context-snapshot",
            server.base_url
        ))
        .query(&[
            ("source", "desktop"),
            ("desktopAppName", "Terminal"),
            ("desktopWindowTitle", "secret deploy window"),
            ("desktopScreenSummary", "private screen details"),
        ])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    log.record(format!("redacted_desktop={redacted_desktop}"));
    let surface = &redacted_desktop["surface"].as_array().unwrap()[0];
    assert_eq!(surface["redaction"]["redacted"], true);
    assert_eq!(surface["summary"], "redacted: consent required");

    let allowed_desktop: Value = client
        .get(format!(
            "{}/api/v1/manager/context-snapshot",
            server.base_url
        ))
        .query(&[
            ("source", "desktop"),
            ("desktopAppName", "Terminal"),
            ("desktopWindowTitle", "deploy window"),
            ("desktopScreenSummary", "release checklist is visible"),
            ("allowScreenContext", "true"),
        ])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    log.record(format!("allowed_desktop={allowed_desktop}"));
    let allowed_surface = &allowed_desktop["surface"].as_array().unwrap()[0];
    assert_eq!(allowed_surface["redaction"]["redacted"], false);
    assert_eq!(allowed_surface["summary"], "release checklist is visible");

    let redacted_channel: Value = client
        .get(format!(
            "{}/api/v1/manager/context-snapshot",
            server.base_url
        ))
        .query(&[
            ("source", "telegram"),
            ("telegramChatId", "chat-1"),
            ("telegramThreadId", "thread-1"),
            ("recentThreadSummary", "private channel history"),
        ])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    log.record(format!("redacted_channel={redacted_channel}"));
    let channel = &redacted_channel["channel"].as_array().unwrap()[0];
    assert_eq!(channel["redaction"]["redacted"], true);
    assert_eq!(channel["summary"], "redacted: consent required");

    let long_summary = "x".repeat(2_048);
    let bounded: Value = client
        .get(format!(
            "{}/api/v1/manager/context-snapshot",
            server.base_url
        ))
        .query(&[
            ("source", "webUi"),
            ("route", "/tasks/bounded"),
            ("selectedTextSummary", long_summary.as_str()),
        ])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    log.record(format!("bounded={bounded}"));
    let bounded_surface = &bounded["surface"].as_array().unwrap()[0];
    assert_eq!(
        bounded_surface["summary"].as_str().expect("bounded summary").len(),
        512
    );
    assert_eq!(
        bounded["prompt"]["snapshot"]["call"]["source"]["selected_text_summary"]
            .as_str()
            .expect("bounded prompt source summary")
            .len(),
        512
    );

    server.stop().await;
    Ok(())
}

async fn start_server() -> anyhow::Result<RunningServer> {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse()?,
        enable_cors: true,
        ..Default::default()
    };
    let deps = DefaultServerDependencies::new(config.clone()).await?;
    let server = Server::with_state(config, deps.into_state()).await?;
    let bound = server.bind().await?;
    let addr = bound.local_addr();
    let base_url = format!("http://{addr}");
    let handle = tokio::spawn(async move {
        bound.serve().await.expect("server should run");
    });
    wait_for_health(&base_url).await;
    Ok(RunningServer { base_url, handle })
}

async fn start_server_with_running_task(
    task_id: &str,
    workspace_path: &str,
) -> anyhow::Result<(RunningServer, String)> {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse()?,
        enable_cors: true,
        ..Default::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config.clone()).await?;
    let state = deps.into_state();
    seed_task(&state, task_id, workspace_path).await?;
    let session_id = seed_running_session(&state, task_id, workspace_path).await?;
    let server = Server::with_state(config, state).await?;
    let bound = server.bind().await?;
    let addr = bound.local_addr();
    let base_url = format!("http://{addr}");
    let handle = tokio::spawn(async move {
        bound.serve().await.expect("server should run");
    });
    wait_for_health(&base_url).await;
    Ok((RunningServer { base_url, handle }, session_id))
}

async fn seed_task(
    state: &ah_rest_server::state::AppState,
    task_id: &str,
    workspace_path: &str,
) -> anyhow::Result<()> {
    let tenant_ctx = TenantContext::new(
        TenantId::new("00000000-0000-0000-0000-000000000000").expect("default tenant"),
    );
    let store = TaskStore::new(state.db.pool(), &tenant_ctx);
    store
        .create(&CreateTaskParams {
            id: Some(TaskId::from_string(task_id)),
            prompt: "VMC6 manager thinking test task".to_string(),
            workspace_path: Some(workspace_path.to_string()),
            created_by_user_id: None,
        })
        .await?;
    Ok(())
}

async fn seed_running_session(
    state: &ah_rest_server::state::AppState,
    task_id: &str,
    workspace_path: &str,
) -> anyhow::Result<String> {
    let session_id = state
        .session_store
        .create_session(&seed_session_request(workspace_path))
        .await?
        .pop()
        .expect("seed session id");
    let mut internal =
        state.session_store.get_session(&session_id).await?.expect("internal session");
    internal.session.status = SessionStatus::Running;
    state.session_store.update_session(&session_id, &internal).await?;

    let tenant_ctx = TenantContext::new(
        TenantId::new("00000000-0000-0000-0000-000000000000").expect("default tenant"),
    );
    let db_sessions = ah_local_db::SessionStore::new(state.db.pool(), &tenant_ctx);
    let mut record = db_sessions.get(&session_id).await?.expect("session record");
    record.task_id = Some(task_id.to_string());
    record.status = SessionStatus::Running.to_string();
    db_sessions.update(&record).await?;

    Ok(session_id)
}

fn seed_session_request(workspace_path: &str) -> CreateTaskRequest {
    CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "VMC6 manager thinking running session".to_string(),
        repo: RepoConfig {
            mode: RepoMode::None,
            url: None,
            branch: None,
            commit: None,
        },
        runtime: RuntimeConfig {
            runtime_type: RuntimeType::Local,
            devcontainer_path: None,
            resources: None,
        },
        workspace: None,
        workspace_path: Some(workspace_path.to_string()),
        working_copy_mode: Some("in_place".to_string()),
        sandbox: None,
        secret_shielding: None,
        sudo: None,
        agents: vec![AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Claude,
                version: "latest".to_string(),
            },
            model: "sonnet".to_string(),
            count: 1,
            settings: HashMap::new(),
            display_name: Some("sonnet".to_string()),
            acp_stdio_launch_command: None,
            tier: None,
        }],
        llm_provider: None,
        statistics: None,
        delivery: None,
        output: OutputConfig::default(),
        task_executor: None,
        extensions: None,
        manager: None,
        labels: HashMap::new(),
        webhooks: Vec::new(),
        fleet: None,
        from_snapshot: None,
        context_files: None,
        task_context_files: None,
        with_desktop: None,
        allow_desktop_sharing: false,
        parent_session_id: None,
        requires: Vec::new(),
        origin: None,
        sub_session_launch: None,
        priority: None,
        origin_front_end: None,
        allowed_tools: None,
        completion_criteria: None,
    }
}

async fn start_capture_llm_server() -> anyhow::Result<CapturedLlmServer> {
    let captured = Arc::new(AsyncMutex::new(Vec::new()));
    let app = axum::Router::new()
        .route(
            "/v1/messages",
            axum::routing::post(capture_anthropic_request),
        )
        .with_state(captured.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let handle = tokio::spawn(async move {
        axum::serve(listener, app).await.expect("LLM server should run");
    });
    Ok(CapturedLlmServer {
        base_url: format!("http://{addr}"),
        captured,
        handle,
    })
}

async fn capture_anthropic_request(
    axum::extract::State(captured): axum::extract::State<Arc<AsyncMutex<Vec<Value>>>>,
    axum::Json(body): axum::Json<Value>,
) -> axum::Json<Value> {
    captured.lock().await.push(body);
    axum::Json(json!({
        "content": [{
            "type": "text",
            "text": "Briefly: the current task is blocked on dependency review."
        }]
    }))
}

async fn wait_for_health(base_url: &str) {
    let client = reqwest::Client::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(response) = client.get(format!("{base_url}/api/v1/healthz")).send().await {
            if response.status().is_success() {
                return;
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "server did not become healthy"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn wav_bytes(sample_rate: u32, samples: u32, amplitude: f32) -> Vec<u8> {
    let data_bytes = samples * 2;
    let mut bytes = Vec::with_capacity(44 + data_bytes as usize);
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&16_u32.to_le_bytes());
    bytes.extend_from_slice(&1_u16.to_le_bytes());
    bytes.extend_from_slice(&1_u16.to_le_bytes());
    bytes.extend_from_slice(&sample_rate.to_le_bytes());
    bytes.extend_from_slice(&(sample_rate * 2).to_le_bytes());
    bytes.extend_from_slice(&2_u16.to_le_bytes());
    bytes.extend_from_slice(&16_u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&data_bytes.to_le_bytes());
    for index in 0..samples {
        let phase = (index as f32 / sample_rate as f32) * 440.0 * std::f32::consts::TAU;
        let sample = (phase.sin() * i16::MAX as f32 * amplitude) as i16;
        bytes.extend_from_slice(&sample.to_le_bytes());
    }
    bytes
}

fn voice_call_config(transcript: &str) -> String {
    format!(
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
transcript = "{}"

[[voice.backends.tts]]
id = "fixture-tts"
kind = "fixture"

[[voice.backends.vad]]
id = "fixture-vad"
kind = "fixture"
"#,
        transcript.replace('"', "\\\"")
    )
}

fn voice_call_sequence_config(transcripts: &[&str]) -> String {
    let transcripts = transcripts
        .iter()
        .map(|transcript| format!("\"{}\"", transcript.replace('"', "\\\"")))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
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
transcripts = [{transcripts}]

[[voice.backends.tts]]
id = "fixture-tts"
kind = "fixture"

[[voice.backends.vad]]
id = "fixture-vad"
kind = "fixture"
"#
    )
}
