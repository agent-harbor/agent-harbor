// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![cfg(all(feature = "local-voice-models", target_os = "linux"))]

//! Mock-LLM-driven voice dialogue E2E.
//!
//! This test drives the persistent-call loop the same way an audio transport
//! would:
//! user TTS audio -> REST voice-call stream -> mock LLM server -> REST TTS
//! response audio capture -> local ASR assertion -> next user audio turn.

use std::{
    ffi::OsString,
    fs::{self, File, metadata},
    io::Write,
    path::{Path, PathBuf},
};

use ah_voice::{
    AudioRecorder, PiperTtsBackend, TranscriptionProvider, TtsBackend,
    backend::TtsOptions,
    model_manager::WhisperModel,
    whisper_local::{WhisperLocalOptions, WhisperLocalProvider},
};
use anyhow::{Context, Result, anyhow, ensure};
use base64::Engine;
use serde::Serialize;
use serde_json::{Value, json};
use serial_test::serial;
use unified_e2e::process_orchestrator::UltimateTestOrchestrator;
use uuid::Uuid;

const USER_TURN_ONE: &str = "Harbor please draft a dashboard smoke test.";
const USER_TURN_TWO: &str = "Please start the dashboard smoke test.";
const ASSISTANT_TURN_ONE: &str = "I will draft a dashboard smoke test. Please confirm.";
const ASSISTANT_TURN_TWO: &str = "Confirmed. Starting the dashboard smoke test task.";
const SAMPLE_RATE: u32 = 16_000;
const SYNTHETIC_AUDIO_PADDING_MS: u32 = 300;

#[derive(Debug)]
struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(name: &str) -> Result<Self> {
        let path =
            std::env::temp_dir().join(format!("ah-unified-voice-{name}-{}.log", Uuid::new_v4()));
        let file = File::create(&path)
            .with_context(|| format!("failed to create test log {}", path.display()))?;
        Ok(Self { path, file })
    }

    fn record(&mut self, msg: impl AsRef<str>) -> Result<()> {
        writeln!(self.file, "{}", msg.as_ref()).context("failed to write test log")
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            let mut stderr = std::io::stderr().lock();
            let _ = writeln!(stderr, "test log: {} ({size} bytes)", self.path.display());
        }
    }
}

struct EnvVarGuard {
    key: &'static str,
    previous: Option<OsString>,
}

impl EnvVarGuard {
    fn set_path(key: &'static str, value: &Path) -> Self {
        let previous = std::env::var_os(key);
        std::env::set_var(key, value);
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

#[derive(Clone)]
struct VoiceAssets {
    whisper_cache_dir: PathBuf,
    piper_model: PathBuf,
    piper_binary: PathBuf,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct DialogueEvidence {
    scenario: String,
    turns: Vec<TurnEvidence>,
    rest_artifact_dir: PathBuf,
    captured_audio_dir: PathBuf,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct TurnEvidence {
    turn_index: usize,
    input_channel: &'static str,
    user_audio_path: PathBuf,
    user_audio_blake3: String,
    user_transcript: String,
    assistant_text_from_mock_llm: String,
    captured_assistant_audio_path: PathBuf,
    captured_assistant_audio_blake3: String,
    captured_assistant_transcript: String,
    assistant_transcript_wer: f64,
}

#[tokio::test(flavor = "multi_thread")]
#[serial]
async fn e2e_mock_llm_voice_dialogue_captures_and_transcribes_agent_audio() -> Result<()> {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .with_test_writer()
        .try_init();

    let mut log = TestLog::new("mock-llm-audio-dialogue")?;
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let repo_root = manifest_dir
        .parent()
        .and_then(Path::parent)
        .context("unified-e2e manifest should be under tests/unified-e2e")?
        .to_path_buf();
    let assets = locate_voice_assets(&repo_root)?;

    let scenario_path = manifest_dir.join("scenarios/voice-audio-dialogue.yaml");
    let fixture_path = manifest_dir.join("fixtures/seeded-workspace");
    let mut orch = UltimateTestOrchestrator::start(&scenario_path, &fixture_path)
        .await
        .context("failed to start unified E2E orchestrator")?;

    let rest_voice_config = orch.dump_dir.join("voice-rest-local-models.toml");
    let rest_artifact_dir = orch.dump_dir.join("voice-rest-artifacts");
    let captured_audio_dir = orch.dump_dir.join("captured-agent-audio");
    fs::create_dir_all(&rest_artifact_dir)?;
    fs::create_dir_all(&captured_audio_dir)?;
    write_rest_voice_config(&rest_voice_config, &assets)?;
    let _config_guard = EnvVarGuard::set_path("AH_VOICE_REST_CONFIG", &rest_voice_config);
    let _artifact_guard = EnvVarGuard::set_path("AH_VOICE_REST_ARTIFACT_DIR", &rest_artifact_dir);

    let tts = PiperTtsBackend::from_paths(
        Some(assets.piper_binary.clone()),
        Some(assets.piper_model.clone()),
        Some("en_US-lessac-medium".to_string()),
    );
    let output_asr = WhisperLocalProvider::from_options(WhisperLocalOptions {
        model: WhisperModel::Tiny,
        cache_dir: Some(assets.whisper_cache_dir.clone()),
        language: Some("en".to_string()),
        prompt: Some("dashboard smoke test confirm confirmed start".to_string()),
        context_hints: vec![
            "dashboard smoke test".to_string(),
            "please confirm".to_string(),
            "starting the dashboard smoke test task".to_string(),
        ],
    })
    .context("failed to load local Whisper ASR for captured assistant audio")?;

    let client = reqwest::Client::builder()
        .no_proxy()
        .build()
        .context("failed to build HTTP client")?;
    let mut harness = VoiceDialogueHarness {
        client: &client,
        rest_base_url: orch.server_url(),
        proxy_base_url: orch.proxy_url(),
        tts: &tts,
        output_asr: &output_asr,
        captured_audio_dir: &captured_audio_dir,
        call_id: String::new(),
        next_sequence: 0,
        call_closed: false,
    };
    harness
        .start_persistent_call()
        .await
        .context("failed to start persistent REST voice call")?;
    let mut evidence_turns = Vec::new();

    let first = harness
        .drive_turn(1, "persistent-always-on", USER_TURN_ONE, ASSISTANT_TURN_ONE)
        .await
        .context("first voice dialogue turn failed")?;
    log.record(format!("first-turn={first:?}"))?;
    evidence_turns.push(first);

    let second = harness
        .drive_turn(2, "persistent-always-on", USER_TURN_TWO, ASSISTANT_TURN_TWO)
        .await
        .context("second voice dialogue turn failed")?;
    log.record(format!("second-turn={second:?}"))?;
    evidence_turns.push(second);

    ensure!(
        rest_artifact_dir.read_dir()?.next().is_some(),
        "REST voice input path should persist real local-model artifacts"
    );
    let evidence = DialogueEvidence {
        scenario: scenario_path.display().to_string(),
        turns: evidence_turns,
        rest_artifact_dir,
        captured_audio_dir,
    };
    fs::write(
        orch.dump_dir.join("voice-audio-dialogue-evidence.json"),
        serde_json::to_string_pretty(&evidence)?,
    )?;
    orch.write_summary(
        "# Voice Audio Dialogue E2E\n\n\
         - User audio was synthesized, sent through REST voice input, and transcribed by local Whisper.\n\
         - The mock LLM server selected each assistant reply from the scenario.\n\
         - Assistant replies were synthesized to captured WAV files and transcribed back to text for assertions.\n",
    );
    orch.cleanup().await;
    Ok(())
}

struct VoiceDialogueHarness<'a> {
    client: &'a reqwest::Client,
    rest_base_url: String,
    proxy_base_url: String,
    tts: &'a PiperTtsBackend,
    output_asr: &'a WhisperLocalProvider,
    captured_audio_dir: &'a Path,
    call_id: String,
    next_sequence: u64,
    call_closed: bool,
}

impl VoiceDialogueHarness<'_> {
    async fn start_persistent_call(&mut self) -> Result<()> {
        let response: Value = self
            .client
            .post(format!("{}/api/v1/voice/calls", self.rest_base_url))
            .json(&json!({
                "source": "alwaysOn",
                "threshold": 0.001,
                "silenceMs": 250,
                "preRollMs": 0,
                "postRollMs": 0,
                "minSpeechMs": 0,
                "maxSegmentMs": 20_000,
                "requireLeaderOnFirstTurn": false,
                "ttsVoice": "en_US-lessac-medium",
                "ttsSampleRateHz": SAMPLE_RATE,
                "assistantEndPhrases": ["confirmed. starting"],
                "llmProvider": {
                    "apiStyle": "anthropic",
                    "baseUrl": self.proxy_base_url,
                    "apiKey": "voice-dialogue-main",
                    "model": "claude-3-5-sonnet-20241022"
                }
            }))
            .send()
            .await?
            .error_for_status_with_body()
            .await?
            .json()
            .await?;
        self.call_id = response["callId"]
            .as_str()
            .ok_or_else(|| anyhow!("voice call start response missing callId: {response}"))?
            .to_string();
        self.next_sequence = response["nextSequence"]
            .as_u64()
            .ok_or_else(|| anyhow!("voice call start response missing nextSequence: {response}"))?;
        Ok(())
    }

    async fn drive_turn(
        &mut self,
        turn_index: usize,
        input_channel: &'static str,
        user_text: &str,
        expected_assistant_text: &str,
    ) -> Result<TurnEvidence> {
        ensure!(
            !self.call_closed,
            "voice call closed before turn {turn_index}"
        );
        let user_audio = synthesize_wav(self.tts, user_text)
            .await
            .with_context(|| format!("failed to synthesize user turn {turn_index} audio"))?;
        let user_audio_hash = blake3::hash(&user_audio).to_hex().to_string();
        let user_audio_path = self.captured_audio_dir.join(format!("user-turn-{turn_index}.wav"));
        fs::write(&user_audio_path, &user_audio)?;

        let mut events = self
            .push_voice_call_audio(&user_audio)
            .await
            .with_context(|| format!("failed to push user turn {turn_index} voiced audio"))?;
        if !events.iter().any(is_assistant_audio_event) && !self.call_closed {
            let (_, sample_rate) = AudioRecorder::decode_wav(&user_audio)
                .map_err(|err| anyhow!("failed to decode synthesized user WAV: {err}"))?;
            let silence = silence_wav(sample_rate, ((sample_rate * 3) / 5).max(1) as usize)?;
            events.extend(
                self.push_voice_call_audio(&silence)
                    .await
                    .with_context(|| format!("failed to push user turn {turn_index} silence"))?,
            );
        }

        let user_event = events
            .iter()
            .find(|event| event["type"].as_str() == Some("userTurn"))
            .ok_or_else(|| {
                anyhow!("turn {turn_index} did not emit a userTurn event: {events:?}")
            })?;
        let user_transcript = user_event["correctedTranscript"]
            .as_str()
            .ok_or_else(|| anyhow!("userTurn missing correctedTranscript: {user_event}"))?
            .to_string();
        let user_command = user_event["commandText"]
            .as_str()
            .ok_or_else(|| anyhow!("userTurn missing commandText: {user_event}"))?;
        assert_transcript_contains(
            &user_transcript,
            &["dashboard", "smoke", "test"],
            "user audio transcription",
        )?;
        assert_transcript_contains(
            user_command,
            &["dashboard", "smoke", "test"],
            "user command text",
        )?;
        if turn_index == 2 {
            assert_transcript_contains(
                &user_transcript,
                &["start"],
                "second user audio transcription",
            )?;
        }

        let assistant_event = events
            .iter()
            .find(|event| event["type"].as_str() == Some("assistantAudio"))
            .ok_or_else(|| {
                anyhow!("turn {turn_index} did not emit assistantAudio event: {events:?}")
            })?;
        let assistant_text = assistant_event["text"]
            .as_str()
            .ok_or_else(|| anyhow!("assistantAudio missing text: {assistant_event}"))?
            .to_string();
        ensure!(
            assistant_text == expected_assistant_text,
            "mock LLM selected unexpected assistant text for turn {turn_index}: expected {expected_assistant_text:?}, got {assistant_text:?}"
        );
        let assistant_audio = assistant_event["audioBase64"]
            .as_str()
            .ok_or_else(|| anyhow!("assistantAudio missing audioBase64: {assistant_event}"))
            .and_then(|audio| {
                base64::engine::general_purpose::STANDARD
                    .decode(audio.as_bytes())
                    .context("assistantAudio contained invalid base64")
            })?;
        let captured_assistant_audio_blake3 = blake3::hash(&assistant_audio).to_hex().to_string();
        let captured_assistant_audio_path =
            self.captured_audio_dir.join(format!("agent-turn-{turn_index}.wav"));
        fs::write(&captured_assistant_audio_path, &assistant_audio)?;
        let captured_assistant_transcript =
            self.output_asr.transcribe(&assistant_audio).with_context(|| {
                format!("failed to transcribe captured assistant turn {turn_index} audio")
            })?;
        let assistant_transcript_wer = word_error_rate(
            &normalize_words(expected_assistant_text),
            &normalize_words(&captured_assistant_transcript),
        );
        ensure!(
            assistant_transcript_wer <= 0.45,
            "captured assistant audio transcript drifted too far for turn {turn_index}: WER={assistant_transcript_wer:.3}, expected={expected_assistant_text:?}, actual={captured_assistant_transcript:?}"
        );
        assert_transcript_contains(
            &captured_assistant_transcript,
            &["dashboard", "smoke", "test"],
            "captured assistant audio transcription",
        )?;
        if turn_index == 1 {
            assert_transcript_contains(
                &captured_assistant_transcript,
                &["confirm"],
                "first captured assistant audio transcription",
            )?;
        }
        if turn_index == 2 {
            assert_transcript_contains(
                &captured_assistant_transcript,
                &["starting"],
                "second captured assistant audio transcription",
            )?;
        }

        Ok(TurnEvidence {
            turn_index,
            input_channel,
            user_audio_path,
            user_audio_blake3: user_audio_hash,
            user_transcript,
            assistant_text_from_mock_llm: assistant_text,
            captured_assistant_audio_path,
            captured_assistant_audio_blake3,
            captured_assistant_transcript,
            assistant_transcript_wer,
        })
    }

    async fn push_voice_call_audio(&mut self, audio: &[u8]) -> Result<Vec<Value>> {
        let response: Value = self
            .client
            .post(format!(
                "{}/api/v1/voice/calls/{}/chunks",
                self.rest_base_url, self.call_id
            ))
            .json(&json!({
                "audioBase64": base64::engine::general_purpose::STANDARD.encode(audio),
                "contentType": "audio/wav",
                "sequence": self.next_sequence,
            }))
            .send()
            .await?
            .error_for_status_with_body()
            .await?
            .json()
            .await?;
        self.next_sequence += 1;
        self.call_closed = response["closed"].as_bool().unwrap_or(false);
        response["events"]
            .as_array()
            .cloned()
            .ok_or_else(|| anyhow!("voice call chunk response missing events: {response}"))
    }
}

async fn synthesize_wav(tts: &PiperTtsBackend, text: &str) -> Result<Vec<u8>> {
    let output = tts
        .synthesize(
            text,
            TtsOptions {
                voice: Some("en_US-lessac-medium".to_string()),
                sample_rate_hz: Some(SAMPLE_RATE),
            },
        )
        .await?;
    pad_wav_with_silence(&output.data, SYNTHETIC_AUDIO_PADDING_MS)
        .context("failed to pad synthesized WAV")
}

trait ResponseExt {
    async fn error_for_status_with_body(self) -> Result<reqwest::Response>;
}

impl ResponseExt for reqwest::Response {
    async fn error_for_status_with_body(self) -> Result<reqwest::Response> {
        let status = self.status();
        if status.is_success() {
            return Ok(self);
        }
        let url = self.url().clone();
        let body = self.text().await.unwrap_or_default();
        Err(anyhow!("HTTP {status} from {url}: {body}"))
    }
}

fn locate_voice_assets(repo_root: &Path) -> Result<VoiceAssets> {
    let whisper_cache_dir = repo_root.join("resources/voice-models/whisper");
    let piper_model =
        repo_root.join("resources/voice-models/piper/voices/en_US-lessac-medium.onnx");
    let piper_binary = which::which("piper").context(
        "piper binary is not on PATH; run through `just test-unified-voice-audio` so Nix and the model provisioner are used",
    )?;
    ensure!(
        whisper_cache_dir.join("ggml-tiny.bin").exists(),
        "Whisper tiny model is missing; run `just voice-models --profile real-loop`"
    );
    ensure!(
        piper_model.exists(),
        "Piper voice model is missing; run `just voice-models --profile real-loop`"
    );
    Ok(VoiceAssets {
        whisper_cache_dir,
        piper_model,
        piper_binary,
    })
}

fn write_rest_voice_config(path: &Path, assets: &VoiceAssets) -> Result<()> {
    fs::write(
        path,
        format!(
            r#"
[voice]
enabled = true

[voice.pipeline]
default_asr = "whisper-local"
default_tts = "piper"
default_vad = "threshold-vad"

[[voice.backends.asr]]
id = "whisper-local"
model = "tiny"
cache_dir = "{}"
language = "en"
prompt = "Harbor dashboard smoke test confirm start"
context_hints = ["dashboard smoke test", "Harbor please", "start dashboard smoke test"]

[[voice.backends.vad]]
id = "threshold-vad"

[[voice.backends.tts]]
id = "piper"
kind = "local"
model = "{}"
voice = "en_US-lessac-medium"
"#,
            toml_escape_path(&assets.whisper_cache_dir),
            toml_escape_path(&assets.piper_model)
        ),
    )
    .with_context(|| format!("failed to write REST voice config {}", path.display()))
}

fn is_assistant_audio_event(event: &Value) -> bool {
    event["type"].as_str() == Some("assistantAudio")
}

fn silence_wav(sample_rate: u32, samples: usize) -> Result<Vec<u8>> {
    AudioRecorder::encode_wav(&vec![0.0; samples], sample_rate)
        .map_err(|err| anyhow!("failed to encode silence WAV: {err}"))
}

fn pad_wav_with_silence(audio: &[u8], padding_ms: u32) -> Result<Vec<u8>> {
    let (samples, sample_rate) = AudioRecorder::decode_wav(audio)
        .map_err(|err| anyhow!("failed to decode synthesized WAV: {err}"))?;
    let padding_samples = ((u64::from(sample_rate) * u64::from(padding_ms)) / 1_000) as usize;
    let mut padded = Vec::with_capacity(samples.len() + (padding_samples * 2));
    padded.extend(std::iter::repeat_n(0.0, padding_samples));
    padded.extend(samples);
    padded.extend(std::iter::repeat_n(0.0, padding_samples));
    AudioRecorder::encode_wav(&padded, sample_rate)
        .map_err(|err| anyhow!("failed to encode padded synthesized WAV: {err}"))
}

fn assert_transcript_contains(transcript: &str, terms: &[&str], label: &str) -> Result<()> {
    let normalized = normalize_text(transcript);
    for term in terms {
        let normalized_term = normalize_text(term);
        ensure!(
            normalized.contains(&normalized_term),
            "{label} missing term {term:?}: transcript={transcript:?}"
        );
    }
    Ok(())
}

fn normalize_words(text: &str) -> Vec<String> {
    normalize_text(text).split_whitespace().map(ToOwned::to_owned).collect()
}

fn normalize_text(text: &str) -> String {
    text.chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() {
                ch.to_ascii_lowercase()
            } else {
                ' '
            }
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn word_error_rate(expected: &[String], actual: &[String]) -> f64 {
    if expected.is_empty() {
        return if actual.is_empty() { 0.0 } else { 1.0 };
    }
    let mut previous: Vec<usize> = (0..=actual.len()).collect();
    let mut current = vec![0; actual.len() + 1];
    for (i, expected_word) in expected.iter().enumerate() {
        current[0] = i + 1;
        for (j, actual_word) in actual.iter().enumerate() {
            let substitution = previous[j] + usize::from(expected_word != actual_word);
            let insertion = current[j] + 1;
            let deletion = previous[j + 1] + 1;
            current[j + 1] = substitution.min(insertion).min(deletion);
        }
        std::mem::swap(&mut previous, &mut current);
    }
    previous[actual.len()] as f64 / expected.len() as f64
}

fn toml_escape_path(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "\\\\").replace('"', "\\\"")
}
