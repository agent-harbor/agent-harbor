// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Voice transcription endpoints for editor integrations.

use ah_voice::{
    AudioRecorder, DomainErrorCorrector, ScriptedVoiceCallResponder, ThresholdVadBackend,
    TranscriptionProvider, VadBackend, VoiceBackendRegistry, VoiceCallAgentReply,
    VoiceCallAudioChunk, VoiceCallEndPolicy, VoiceCallEndReason, VoiceCallEvent, VoiceCallOptions,
    VoiceCallResponder, VoiceCallSession, VoiceCallSource, VoiceError, VoicePipeline,
    backend::{TtsOptions, VadOptions, VadStreamChunk},
    pipeline::BackendVoicePipeline,
};
use async_trait::async_trait;
use axum::{
    Json,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, header},
};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::error::{ServerError, ServerResult};
use crate::state::{AppState, VoiceAlwaysOnOptions, VoiceAlwaysOnSession};

const FIXTURE_TRANSCRIPT_ENV: &str = "AH_VOICE_TRANSCRIPTION_FIXTURE_TEXT";
const VOICE_REST_CONFIG_ENV: &str = "AH_VOICE_REST_CONFIG";
const VOICE_REST_ARTIFACT_DIR_ENV: &str = "AH_VOICE_REST_ARTIFACT_DIR";
const MAX_AUDIO_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TranscriptionJsonRequest {
    pub audio_base64: String,
    pub content_type: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AlwaysOnStartRequest {
    pub threshold: Option<f32>,
    pub silence_ms: Option<u32>,
    pub pre_roll_ms: Option<u32>,
    pub post_roll_ms: Option<u32>,
    pub min_speech_ms: Option<u32>,
    pub max_segment_ms: Option<u32>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AlwaysOnChunkJsonRequest {
    pub audio_base64: String,
    pub content_type: Option<String>,
    pub sequence: Option<u64>,
    pub last: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceCallStartRequest {
    pub source: Option<String>,
    pub threshold: Option<f32>,
    pub silence_ms: Option<u32>,
    pub pre_roll_ms: Option<u32>,
    pub post_roll_ms: Option<u32>,
    pub min_speech_ms: Option<u32>,
    pub max_segment_ms: Option<u32>,
    pub require_leader_on_first_turn: Option<bool>,
    pub leader: Option<String>,
    pub leader_suffix: Option<String>,
    pub tts_voice: Option<String>,
    pub tts_sample_rate_hz: Option<u32>,
    pub assistant_end_phrases: Option<Vec<String>>,
    pub scripted_replies: Option<Vec<String>>,
    pub llm_provider: Option<VoiceCallLlmProviderRequest>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceCallLlmProviderRequest {
    pub api_style: Option<String>,
    pub base_url: Option<String>,
    pub api_key: Option<String>,
    pub model: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceCallChunkJsonRequest {
    pub audio_base64: String,
    pub content_type: Option<String>,
    pub sequence: Option<u64>,
    pub last: Option<bool>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TranscriptionResponse {
    pub transcript: String,
    pub corrected_transcript: String,
    pub backend_id: String,
    pub language: Option<String>,
    pub confidence: Option<f32>,
    pub audio_bytes: usize,
    pub sample_rate: u32,
    pub audio_blake3: String,
    pub segments: Vec<VoiceSegment>,
    pub vad: VadStatus,
    pub correction: CorrectionStatus,
    pub artifacts: VoiceArtifactsResponse,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AlwaysOnStartResponse {
    pub stream_id: String,
    pub threshold: f32,
    pub silence_ms: u32,
    pub pre_roll_ms: u32,
    pub post_roll_ms: u32,
    pub max_segment_ms: u32,
    pub next_sequence: u64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AlwaysOnChunkResponse {
    pub stream_id: String,
    pub sequence: u64,
    pub accepted: bool,
    pub last: bool,
    pub audio_bytes: usize,
    pub sample_rate: u32,
    pub audio_blake3: String,
    pub open_segment: bool,
    pub next_sequence: u64,
    pub segments: Vec<VoiceSegment>,
    pub transcriptions: Vec<TranscriptionResponse>,
    pub vad: VadStatus,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AlwaysOnFinalizeResponse {
    pub stream_id: String,
    pub closed_segments: usize,
    pub open_segment: bool,
    pub next_sequence: u64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceSegment {
    pub start_sample: usize,
    pub end_sample: usize,
    pub peak_amplitude: f32,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VadStatus {
    pub mode: String,
    pub implemented: bool,
    pub threshold: f32,
    pub silence_ms: Option<u32>,
    pub pre_roll_ms: Option<u32>,
    pub post_roll_ms: Option<u32>,
    pub max_segment_ms: Option<u32>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CorrectionStatus {
    pub applied: bool,
    pub original: String,
    pub corrected: String,
}

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceArtifactsResponse {
    pub input_audio_id: Option<String>,
    pub turn_metadata_id: Option<String>,
    pub tts_audio_ids: Vec<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceCallStartResponse {
    pub call_id: String,
    pub source: String,
    pub next_sequence: u64,
    pub max_audio_bytes: usize,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceCallChunkResponse {
    pub call_id: String,
    pub accepted: bool,
    pub last: bool,
    pub audio_bytes: usize,
    pub audio_blake3: String,
    pub closed: bool,
    pub events: Vec<VoiceCallEventResponse>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceCallFinalizeResponse {
    pub call_id: String,
    pub closed: bool,
    pub events: Vec<VoiceCallEventResponse>,
}

#[derive(Debug, Serialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum VoiceCallEventResponse {
    UserTurn {
        turn_index: u64,
        source: String,
        transcript: String,
        corrected_transcript: String,
        command_text: String,
        audio_bytes: usize,
        audio_blake3: String,
        sample_rate_hz: u32,
        user_requested_end: bool,
        artifact_ids: Vec<String>,
    },
    AssistantAudio {
        turn_index: u64,
        text: String,
        audio_base64: String,
        content_type: String,
        audio_bytes: usize,
        audio_blake3: String,
        sample_rate_hz: u32,
        duration_ms: u64,
        artifact_ids: Vec<String>,
    },
    Ended {
        reason: String,
        completed_turns: u64,
    },
}

struct EnvFixtureProvider;

impl TranscriptionProvider for EnvFixtureProvider {
    fn transcribe(&self, _wav_data: &[u8]) -> ah_voice::Result<String> {
        std::env::var(FIXTURE_TRANSCRIPT_ENV).map_err(|_| {
            VoiceError::Transcription(format!(
                "voice transcription provider is not configured; set {FIXTURE_TRANSCRIPT_ENV} for deterministic fixture transcription"
            ))
        })
    }
}

pub async fn transcribe_wav(
    headers: HeaderMap,
    body: Bytes,
) -> ServerResult<Json<TranscriptionResponse>> {
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("application/octet-stream");
    if !is_wav_content_type(content_type) {
        return Err(ServerError::UnsupportedMediaType(format!(
            "expected audio/wav or audio/x-wav, got {content_type}"
        )));
    }
    transcribe_audio_bytes(body.as_ref()).await.map(Json)
}

pub async fn transcribe_json(
    Json(request): Json<TranscriptionJsonRequest>,
) -> ServerResult<Json<TranscriptionResponse>> {
    let content_type = request.content_type.as_deref().unwrap_or("audio/wav");
    if !is_wav_content_type(content_type) {
        return Err(ServerError::UnsupportedMediaType(format!(
            "expected audio/wav JSON payload, got {content_type}"
        )));
    }
    let audio = B64
        .decode(request.audio_base64.as_bytes())
        .map_err(|err| ServerError::BadRequest(format!("invalid base64 audio payload: {err}")))?;
    transcribe_audio_bytes(&audio).await.map(Json)
}

pub async fn start_always_on(
    State(state): State<AppState>,
    Json(request): Json<AlwaysOnStartRequest>,
) -> ServerResult<Json<AlwaysOnStartResponse>> {
    let threshold = request.threshold.unwrap_or(0.02);
    if !(0.0..=1.0).contains(&threshold) || threshold == 0.0 {
        return Err(ServerError::BadRequest(
            "threshold must be greater than 0.0 and less than or equal to 1.0".to_string(),
        ));
    }
    let silence_ms = request.silence_ms.unwrap_or(250).clamp(1, 10_000);
    let pre_roll_ms = request.pre_roll_ms.unwrap_or(0).min(10_000);
    let post_roll_ms = request.post_roll_ms.unwrap_or(0).min(10_000);
    let min_speech_ms = request.min_speech_ms.unwrap_or(0).min(10_000);
    let max_segment_ms = request.max_segment_ms.unwrap_or(60_000).clamp(1, 600_000);
    let snapshot = state
        .voice_always_on
        .insert(VoiceAlwaysOnOptions {
            threshold,
            silence_ms,
            pre_roll_ms,
            post_roll_ms,
            min_speech_ms,
            max_segment_ms,
        })
        .await
        .map_err(ServerError::BadRequest)?;
    Ok(Json(AlwaysOnStartResponse {
        stream_id: snapshot.stream_id,
        threshold: snapshot.threshold,
        silence_ms: snapshot.silence_ms,
        pre_roll_ms,
        post_roll_ms,
        max_segment_ms,
        next_sequence: snapshot.next_sequence,
    }))
}

pub async fn push_always_on_chunk(
    State(state): State<AppState>,
    Path(stream_id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> ServerResult<Json<AlwaysOnChunkResponse>> {
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("application/octet-stream");
    let chunk = if is_json_content_type(content_type) {
        let request: AlwaysOnChunkJsonRequest = serde_json::from_slice(body.as_ref())
            .map_err(|err| ServerError::BadRequest(format!("invalid JSON audio payload: {err}")))?;
        let nested_content_type = request.content_type.as_deref().unwrap_or("audio/wav");
        if !is_wav_content_type(nested_content_type) {
            return Err(ServerError::UnsupportedMediaType(format!(
                "expected audio/wav JSON payload, got {nested_content_type}"
            )));
        }
        AlwaysOnChunk {
            audio: B64.decode(request.audio_base64.as_bytes()).map_err(|err| {
                ServerError::BadRequest(format!("invalid base64 audio payload: {err}"))
            })?,
            sequence: request.sequence,
            last: request.last.unwrap_or(false),
        }
    } else {
        if !is_wav_content_type(content_type) {
            return Err(ServerError::UnsupportedMediaType(format!(
                "expected audio/wav or JSON WAV chunk, got {content_type}"
            )));
        }
        let sequence = headers
            .get("x-agent-harbor-voice-sequence")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.parse::<u64>().ok());
        let last = headers
            .get("x-agent-harbor-voice-last")
            .and_then(|value| value.to_str().ok())
            .map(|value| matches!(value, "1" | "true" | "TRUE" | "True"))
            .unwrap_or(false);
        AlwaysOnChunk {
            audio: body.to_vec(),
            sequence,
            last,
        }
    };
    process_always_on_chunk(&state, &stream_id, chunk).await.map(Json)
}

pub async fn finalize_always_on(
    State(state): State<AppState>,
    Path(stream_id): Path<String>,
) -> ServerResult<Json<AlwaysOnFinalizeResponse>> {
    let session =
        state.voice_always_on.remove(&stream_id).await.ok_or_else(|| {
            ServerError::NotFound(format!("voice stream {stream_id} was not found"))
        })?;
    Ok(Json(AlwaysOnFinalizeResponse {
        stream_id: session.stream_id,
        closed_segments: session.closed_segments,
        open_segment: session.open_segment,
        next_sequence: session.next_sequence,
    }))
}

pub async fn start_voice_call(
    State(state): State<AppState>,
    Json(request): Json<VoiceCallStartRequest>,
) -> ServerResult<Json<VoiceCallStartResponse>> {
    let source = parse_voice_call_source(request.source.as_deref())?;
    let require_leader = request
        .require_leader_on_first_turn
        .unwrap_or(matches!(source, VoiceCallSource::AlwaysOn));
    let leader = request.leader.clone().unwrap_or_else(|| "Harbor".to_string());
    let leader_suffix = request.leader_suffix.clone().unwrap_or_else(|| "please".to_string());
    let required_leader_on_first_turn = require_leader.then_some(ah_voice::LeaderPhraseConfig {
        leader,
        suffix: leader_suffix,
    });
    let vad = vad_options_from_call_request(&request)?;
    let (pipeline, vad_backend) = build_voice_call_pipeline()?;
    let responder = build_voice_call_responder(&state, &request)?;
    let call_id = uuid::Uuid::new_v4().to_string();
    let source_label = voice_call_source_label(&source).to_string();
    let session = VoiceCallSession::new(
        call_id.clone(),
        pipeline,
        vad_backend,
        responder,
        VoiceCallOptions {
            source,
            vad,
            correction: default_correction_options(),
            required_leader_on_first_turn,
            tts: TtsOptions {
                voice: request.tts_voice,
                sample_rate_hz: request.tts_sample_rate_hz,
            },
            artifact_dir: std::env::var_os(VOICE_REST_ARTIFACT_DIR_ENV)
                .map(std::path::PathBuf::from),
            end_policy: VoiceCallEndPolicy::default(),
        },
    );
    state
        .voice_calls
        .insert(call_id.clone(), session)
        .await
        .map_err(ServerError::BadRequest)?;
    Ok(Json(VoiceCallStartResponse {
        call_id,
        source: source_label,
        next_sequence: 0,
        max_audio_bytes: MAX_AUDIO_BYTES,
    }))
}

pub async fn push_voice_call_chunk(
    State(state): State<AppState>,
    Path(call_id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> ServerResult<Json<VoiceCallChunkResponse>> {
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("application/octet-stream");
    let chunk = parse_voice_call_chunk(content_type, &headers, body.as_ref())?;
    validate_audio_size(&chunk.wav_audio)?;
    let audio_bytes = chunk.wav_audio.len();
    let audio_hash = blake3::hash(&chunk.wav_audio).to_hex().to_string();
    let last = chunk.end_of_input;
    let result = state
        .voice_calls
        .push_chunk(&call_id, chunk)
        .await
        .ok_or_else(|| ServerError::NotFound(format!("voice call {call_id} was not found")))?
        .map_err(voice_pipeline_error)?;
    let (events, closed) = result;
    if closed {
        let _ = state.voice_calls.remove(&call_id).await;
    }
    Ok(Json(VoiceCallChunkResponse {
        call_id,
        accepted: true,
        last,
        audio_bytes,
        audio_blake3: audio_hash,
        closed,
        events: events.into_iter().map(voice_call_event_response).collect(),
    }))
}

pub async fn finalize_voice_call(
    State(state): State<AppState>,
    Path(call_id): Path<String>,
) -> ServerResult<Json<VoiceCallFinalizeResponse>> {
    let events = state
        .voice_calls
        .finish(&call_id, VoiceCallEndReason::ClientClosed)
        .await
        .ok_or_else(|| ServerError::NotFound(format!("voice call {call_id} was not found")))?
        .map_err(voice_pipeline_error)?;
    Ok(Json(VoiceCallFinalizeResponse {
        call_id,
        closed: true,
        events: events.into_iter().map(voice_call_event_response).collect(),
    }))
}

async fn transcribe_audio_bytes(wav_data: &[u8]) -> ServerResult<TranscriptionResponse> {
    validate_audio_size(wav_data)?;
    let (samples, sample_rate) = decode_non_empty_wav(wav_data)?;

    if let Some(config_path) = std::env::var_os(VOICE_REST_CONFIG_ENV).map(std::path::PathBuf::from)
    {
        let config_text = std::fs::read_to_string(&config_path).map_err(|err| {
            ServerError::BadRequest(format!("failed to read voice config: {err}"))
        })?;
        let config = ah_voice::VoiceConfig::from_toml_str(&config_text)
            .map_err(|err| ServerError::BadRequest(format!("invalid voice config: {err}")))?;
        let pipeline = ah_voice::pipeline::BackendVoicePipeline::from_config(
            "rest-voice-transcription",
            &config,
        )
        .map_err(|err| ServerError::NotImplemented(err.to_string()))?;
        let output = pipeline
            .transcribe_prompt(
                ah_voice::AudioInput::wav(wav_data.to_vec()),
                ah_voice::VoicePipelineOptions {
                    correction: default_correction_options(),
                    artifact_dir: std::env::var_os(VOICE_REST_ARTIFACT_DIR_ENV)
                        .map(std::path::PathBuf::from),
                    ..ah_voice::VoicePipelineOptions::default()
                },
            )
            .await
            .map_err(voice_pipeline_error)?;
        let segments = deterministic_segments(&samples, sample_rate)?;
        return Ok(TranscriptionResponse {
            transcript: output.transcript.text.clone(),
            corrected_transcript: output.corrected_transcript.clone(),
            backend_id: output.transcript.backend_id,
            language: output.transcript.language,
            confidence: output.transcript.confidence,
            audio_bytes: wav_data.len(),
            sample_rate,
            audio_blake3: blake3::hash(wav_data).to_hex().to_string(),
            segments,
            vad: VadStatus {
                mode: output
                    .vad
                    .as_ref()
                    .map(|vad| vad.backend_id.clone())
                    .unwrap_or_else(|| "none".to_string()),
                implemented: output.vad.is_some(),
                threshold: 0.02,
                silence_ms: None,
                pre_roll_ms: None,
                post_roll_ms: None,
                max_segment_ms: None,
            },
            correction: CorrectionStatus {
                applied: output.transcript.text != output.corrected_transcript,
                original: output.transcript.text,
                corrected: output.corrected_transcript,
            },
            artifacts: VoiceArtifactsResponse {
                input_audio_id: output.artifacts.input_audio_id,
                turn_metadata_id: output.artifacts.turn_metadata_id,
                tts_audio_ids: output.artifacts.tts_audio_ids,
            },
        });
    }

    let provider = EnvFixtureProvider;
    let transcript = provider
        .transcribe(wav_data)
        .map_err(|err| ServerError::NotImplemented(err.to_string()))?;
    let corrector = default_corrector();
    let corrected_transcript = corrector.correct(&transcript);
    let segments = deterministic_segments(&samples, sample_rate)?;

    Ok(TranscriptionResponse {
        transcript: transcript.clone(),
        corrected_transcript: corrected_transcript.clone(),
        backend_id: provider.backend_id().to_string(),
        language: None,
        confidence: None,
        audio_bytes: wav_data.len(),
        sample_rate,
        audio_blake3: blake3::hash(wav_data).to_hex().to_string(),
        segments,
        vad: VadStatus {
            mode: ah_voice::THRESHOLD_VAD_ID.to_string(),
            implemented: true,
            threshold: 0.02,
            silence_ms: None,
            pre_roll_ms: None,
            post_roll_ms: None,
            max_segment_ms: None,
        },
        correction: CorrectionStatus {
            applied: transcript != corrected_transcript,
            original: transcript,
            corrected: corrected_transcript,
        },
        artifacts: VoiceArtifactsResponse::default(),
    })
}

fn default_correction_options() -> ah_voice::VoiceCorrectionOptions {
    ah_voice::VoiceCorrectionOptions {
        vocabulary: vec![
            "AgentFS".to_string(),
            "Agent Harbor".to_string(),
            "Neovim".to_string(),
            "Emacs".to_string(),
            "VS Code".to_string(),
            "feedback".to_string(),
        ],
        known_corrections: vec![("agent office".to_string(), "AgentFS".to_string())],
    }
}

fn vad_options_from_call_request(request: &VoiceCallStartRequest) -> ServerResult<VadOptions> {
    let threshold = request.threshold.unwrap_or(0.02);
    if !(0.0..=1.0).contains(&threshold) || threshold == 0.0 {
        return Err(ServerError::BadRequest(
            "threshold must be greater than 0.0 and less than or equal to 1.0".to_string(),
        ));
    }
    Ok(VadOptions {
        threshold,
        min_speech_ms: u64::from(request.min_speech_ms.unwrap_or(0).min(10_000)),
        pre_roll_ms: u64::from(request.pre_roll_ms.unwrap_or(0).min(10_000)),
        post_roll_ms: u64::from(request.post_roll_ms.unwrap_or(0).min(10_000)),
        silence_timeout_ms: u64::from(request.silence_ms.unwrap_or(250).clamp(1, 10_000)),
        max_segment_ms: u64::from(request.max_segment_ms.unwrap_or(60_000).clamp(1, 600_000)),
    })
}

fn build_voice_call_pipeline() -> ServerResult<(
    BackendVoicePipeline,
    std::sync::Arc<dyn ah_voice::VadBackend>,
)> {
    let Some(config_path) = std::env::var_os(VOICE_REST_CONFIG_ENV).map(std::path::PathBuf::from)
    else {
        return Err(ServerError::NotImplemented(format!(
            "persistent voice calls require {VOICE_REST_CONFIG_ENV} with configured ASR, TTS, and VAD backends"
        )));
    };
    let config_text = std::fs::read_to_string(&config_path)
        .map_err(|err| ServerError::BadRequest(format!("failed to read voice config: {err}")))?;
    let config = ah_voice::VoiceConfig::from_toml_str(&config_text)
        .map_err(|err| ServerError::BadRequest(format!("invalid voice config: {err}")))?;
    let registry = VoiceBackendRegistry::from_config(&config)
        .map_err(|err| ServerError::NotImplemented(err.to_string()))?;
    let pipeline = BackendVoicePipeline::from_registry("rest-voice-call", &config, &registry)
        .map_err(|err| ServerError::NotImplemented(err.to_string()))?;
    let vad_id = config.pipeline.default_vad.as_deref().ok_or_else(|| {
        ServerError::BadRequest("persistent voice calls require a default VAD backend".to_string())
    })?;
    let vad_backend = registry.vad(vad_id).ok_or_else(|| {
        ServerError::BadRequest(format!("VAD backend '{vad_id}' is not registered"))
    })?;
    Ok((pipeline, vad_backend))
}

fn build_voice_call_responder(
    state: &AppState,
    request: &VoiceCallStartRequest,
) -> ServerResult<Box<dyn VoiceCallResponder>> {
    if let Some(replies) = &request.scripted_replies {
        if replies.is_empty() {
            return Err(ServerError::BadRequest(
                "scriptedReplies must not be empty when provided".to_string(),
            ));
        }
        let replies = replies
            .iter()
            .enumerate()
            .map(|(index, reply)| {
                if index + 1 == replies.len() {
                    VoiceCallAgentReply::ending(reply.clone())
                } else {
                    VoiceCallAgentReply::continuing(reply.clone())
                }
            })
            .collect::<Vec<_>>();
        return Ok(Box::new(ScriptedVoiceCallResponder::new(replies)));
    }

    let provider = request.llm_provider.as_ref();
    let base_url = provider
        .and_then(|provider| provider.base_url.clone())
        .or_else(|| state.config.execution.default_llm_provider_url.clone())
        .ok_or_else(|| {
            ServerError::BadRequest(
                "voice call requires llmProvider.baseUrl or execution.default_llm_provider_url"
                    .to_string(),
            )
        })?;
    if provider
        .and_then(|provider| provider.api_style.as_deref())
        .is_some_and(|style| !style.eq_ignore_ascii_case("anthropic"))
    {
        return Err(ServerError::BadRequest(
            "voice call LLM responder currently supports apiStyle=anthropic".to_string(),
        ));
    }
    Ok(Box::new(LlmVoiceCallResponder {
        client: reqwest::Client::builder()
            .no_proxy()
            .build()
            .map_err(|err| ServerError::Internal(format!("failed to build HTTP client: {err}")))?,
        base_url,
        api_key: provider
            .and_then(|provider| provider.api_key.clone())
            .unwrap_or_else(|| "voice-call".to_string()),
        model: provider
            .and_then(|provider| provider.model.clone())
            .unwrap_or_else(|| "claude-3-5-sonnet-20241022".to_string()),
        messages: Vec::new(),
        assistant_end_phrases: request.assistant_end_phrases.clone().unwrap_or_else(|| {
            vec![
                "confirmed. starting".to_string(),
                "call complete".to_string(),
            ]
        }),
    }))
}

struct LlmVoiceCallResponder {
    client: reqwest::Client,
    base_url: String,
    api_key: String,
    model: String,
    messages: Vec<Value>,
    assistant_end_phrases: Vec<String>,
}

#[async_trait]
impl VoiceCallResponder for LlmVoiceCallResponder {
    async fn respond(
        &mut self,
        turn: ah_voice::VoiceCallTurnInput,
    ) -> ah_voice::Result<VoiceCallAgentReply> {
        self.messages.push(json!({
            "role": "user",
            "content": turn.command_text,
        }));
        let response: Value = self
            .client
            .post(format!(
                "{}/v1/messages",
                self.base_url.trim_end_matches('/')
            ))
            .header("x-api-key", &self.api_key)
            .json(&json!({
                "model": self.model,
                "max_tokens": 512,
                "stream": false,
                "messages": self.messages.clone(),
            }))
            .send()
            .await
            .map_err(|err| {
                VoiceError::Transcription(format!("LLM voice call request failed: {err}"))
            })?
            .error_for_status()
            .map_err(|err| {
                VoiceError::Transcription(format!("LLM voice call request returned error: {err}"))
            })?
            .json()
            .await
            .map_err(|err| {
                VoiceError::Transcription(format!(
                    "LLM voice call response was invalid JSON: {err}"
                ))
            })?;
        let text = extract_anthropic_text(&response)?;
        self.messages.push(json!({
            "role": "assistant",
            "content": text.clone(),
        }));
        let end_call = self
            .assistant_end_phrases
            .iter()
            .any(|phrase| normalize_voice_text(&text).contains(&normalize_voice_text(phrase)));
        Ok(VoiceCallAgentReply { text, end_call })
    }
}

fn extract_anthropic_text(response: &Value) -> ah_voice::Result<String> {
    response["content"]
        .as_array()
        .and_then(|parts| {
            parts
                .iter()
                .find(|part| part["type"].as_str() == Some("text"))
                .and_then(|part| part["text"].as_str())
        })
        .map(str::to_string)
        .ok_or_else(|| {
            VoiceError::Transcription(format!(
                "LLM voice call response did not include text content: {response}"
            ))
        })
}

fn parse_voice_call_chunk(
    content_type: &str,
    headers: &HeaderMap,
    body: &[u8],
) -> ServerResult<VoiceCallAudioChunk> {
    if is_json_content_type(content_type) {
        let request: VoiceCallChunkJsonRequest = serde_json::from_slice(body)
            .map_err(|err| ServerError::BadRequest(format!("invalid JSON audio payload: {err}")))?;
        let nested_content_type = request.content_type.as_deref().unwrap_or("audio/wav");
        if !is_wav_content_type(nested_content_type) {
            return Err(ServerError::UnsupportedMediaType(format!(
                "expected audio/wav JSON payload, got {nested_content_type}"
            )));
        }
        return Ok(VoiceCallAudioChunk {
            wav_audio: B64.decode(request.audio_base64.as_bytes()).map_err(|err| {
                ServerError::BadRequest(format!("invalid base64 audio payload: {err}"))
            })?,
            sequence: request.sequence,
            end_of_input: request.last.unwrap_or(false),
        });
    }

    if !is_wav_content_type(content_type) {
        return Err(ServerError::UnsupportedMediaType(format!(
            "expected audio/wav or JSON WAV chunk, got {content_type}"
        )));
    }
    let sequence = headers
        .get("x-agent-harbor-voice-sequence")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok());
    let end_of_input = headers
        .get("x-agent-harbor-voice-last")
        .and_then(|value| value.to_str().ok())
        .map(|value| matches!(value, "1" | "true" | "TRUE" | "True"))
        .unwrap_or(false);
    Ok(VoiceCallAudioChunk {
        wav_audio: body.to_vec(),
        sequence,
        end_of_input,
    })
}

fn voice_call_event_response(event: VoiceCallEvent) -> VoiceCallEventResponse {
    match event {
        VoiceCallEvent::UserTurn(event) => VoiceCallEventResponse::UserTurn {
            turn_index: event.turn_index,
            source: voice_call_source_label(&event.source).to_string(),
            transcript: event.transcript,
            corrected_transcript: event.corrected_transcript,
            command_text: event.command_text,
            audio_bytes: event.audio_bytes,
            audio_blake3: event.audio_blake3,
            sample_rate_hz: event.sample_rate_hz,
            user_requested_end: event.user_requested_end,
            artifact_ids: event.artifact_ids,
        },
        VoiceCallEvent::AssistantAudio(event) => {
            let audio_hash = blake3::hash(&event.audio.data).to_hex().to_string();
            VoiceCallEventResponse::AssistantAudio {
                turn_index: event.turn_index,
                text: event.text,
                audio_base64: B64.encode(&event.audio.data),
                content_type: "audio/wav".to_string(),
                audio_bytes: event.audio.data.len(),
                audio_blake3: audio_hash,
                sample_rate_hz: event.audio.sample_rate_hz,
                duration_ms: event.audio.duration_ms,
                artifact_ids: event.artifact_ids,
            }
        }
        VoiceCallEvent::Ended(event) => VoiceCallEventResponse::Ended {
            reason: match event.reason {
                VoiceCallEndReason::ClientClosed => "clientClosed",
                VoiceCallEndReason::UserRequested => "userRequested",
                VoiceCallEndReason::AgentCompleted => "agentCompleted",
            }
            .to_string(),
            completed_turns: event.completed_turns,
        },
    }
}

fn parse_voice_call_source(source: Option<&str>) -> ServerResult<VoiceCallSource> {
    match source.unwrap_or("webRtcBridge") {
        "alwaysOn" | "always-on" => Ok(VoiceCallSource::AlwaysOn),
        "webRtcBridge" | "webrtc" | "web-rtc-bridge" => Ok(VoiceCallSource::WebRtcBridge),
        "slack" => Ok(VoiceCallSource::Slack),
        "telegram" => Ok(VoiceCallSource::Telegram),
        other if !other.trim().is_empty() => Ok(VoiceCallSource::Other(other.to_string())),
        _ => Err(ServerError::BadRequest(
            "voice call source cannot be empty".to_string(),
        )),
    }
}

fn voice_call_source_label(source: &VoiceCallSource) -> &str {
    match source {
        VoiceCallSource::AlwaysOn => "alwaysOn",
        VoiceCallSource::WebRtcBridge => "webRtcBridge",
        VoiceCallSource::Slack => "slack",
        VoiceCallSource::Telegram => "telegram",
        VoiceCallSource::Other(source) => source.as_str(),
    }
}

fn normalize_voice_text(text: &str) -> String {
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

fn voice_pipeline_error(err: VoiceError) -> ServerError {
    match err {
        VoiceError::Transcription(message) | VoiceError::Recording(message) => {
            ServerError::BadRequest(message)
        }
        VoiceError::Model(message) | VoiceError::Config(message) => {
            ServerError::NotImplemented(message)
        }
        VoiceError::Serialization(message) => ServerError::BadRequest(message),
        VoiceError::Io(err) => ServerError::BadRequest(err.to_string()),
    }
}

fn is_wav_content_type(content_type: &str) -> bool {
    let mime = content_type.split(';').next().unwrap_or("").trim();
    matches!(
        mime,
        "audio/wav" | "audio/x-wav" | "audio/wave" | "audio/vnd.wave"
    )
}

fn is_json_content_type(content_type: &str) -> bool {
    let mime = content_type.split(';').next().unwrap_or("").trim();
    matches!(mime, "application/json")
}

fn validate_audio_size(wav_data: &[u8]) -> ServerResult<()> {
    if wav_data.is_empty() {
        return Err(ServerError::BadRequest(
            "audio payload is empty".to_string(),
        ));
    }
    if wav_data.len() > MAX_AUDIO_BYTES {
        return Err(ServerError::PayloadTooLarge(format!(
            "audio payload has {} bytes; maximum is {MAX_AUDIO_BYTES}",
            wav_data.len()
        )));
    }
    Ok(())
}

fn decode_non_empty_wav(wav_data: &[u8]) -> ServerResult<(Vec<f32>, u32)> {
    let (samples, sample_rate) = AudioRecorder::decode_wav(wav_data)
        .map_err(|err| ServerError::BadRequest(format!("invalid WAV audio: {err}")))?;
    if samples.is_empty() {
        return Err(ServerError::BadRequest(
            "WAV audio contains no samples".to_string(),
        ));
    }
    Ok((samples, sample_rate))
}

struct AlwaysOnChunk {
    audio: Vec<u8>,
    sequence: Option<u64>,
    last: bool,
}

async fn process_always_on_chunk(
    state: &AppState,
    stream_id: &str,
    chunk: AlwaysOnChunk,
) -> ServerResult<AlwaysOnChunkResponse> {
    validate_audio_size(&chunk.audio)?;
    let (samples, sample_rate) = decode_non_empty_wav(&chunk.audio)?;
    let audio_hash = blake3::hash(&chunk.audio).to_hex().to_string();
    let audio_bytes = chunk.audio.len();
    let result = state
        .voice_always_on
        .with_session(stream_id, |session| {
            apply_vad_chunk(session, &samples, sample_rate, chunk.sequence, chunk.last)
        })
        .await
        .ok_or_else(|| {
            ServerError::NotFound(format!("voice stream {stream_id} was not found"))
        })??;

    let mut transcriptions = Vec::new();
    for segment in &result.closed_segments {
        transcriptions.push(transcribe_audio_bytes(&segment.wav_audio).await?);
    }

    Ok(AlwaysOnChunkResponse {
        stream_id: stream_id.to_string(),
        sequence: result.sequence,
        accepted: true,
        last: chunk.last,
        audio_bytes,
        sample_rate,
        audio_blake3: audio_hash,
        open_segment: result.open_segment,
        next_sequence: result.next_sequence,
        segments: result.closed_segments.into_iter().map(|closed| closed.segment).collect(),
        transcriptions,
        vad: VadStatus {
            mode: ah_voice::THRESHOLD_VAD_ID.to_string(),
            implemented: true,
            threshold: result.threshold,
            silence_ms: Some(result.silence_ms),
            pre_roll_ms: Some(result.pre_roll_ms),
            post_roll_ms: Some(result.post_roll_ms),
            max_segment_ms: Some(result.max_segment_ms),
        },
    })
}

struct AppliedVadChunk {
    sequence: u64,
    next_sequence: u64,
    threshold: f32,
    silence_ms: u32,
    pre_roll_ms: u32,
    post_roll_ms: u32,
    max_segment_ms: u32,
    open_segment: bool,
    closed_segments: Vec<ClosedVoiceSegment>,
}

struct ClosedVoiceSegment {
    segment: VoiceSegment,
    wav_audio: Vec<u8>,
}

fn apply_vad_chunk(
    session: &mut VoiceAlwaysOnSession,
    samples: &[f32],
    sample_rate: u32,
    sequence: Option<u64>,
    last: bool,
) -> ServerResult<AppliedVadChunk> {
    if let Some(existing_rate) = session.sample_rate {
        if existing_rate != sample_rate {
            return Err(ServerError::BadRequest(format!(
                "voice stream sample rate changed from {existing_rate} to {sample_rate}"
            )));
        }
    } else {
        session.sample_rate = Some(sample_rate);
        let backend = ThresholdVadBackend::default();
        session.vad_stream = Some(
            backend
                .start_stream(
                    sample_rate,
                    VadOptions {
                        threshold: session.options.threshold,
                        min_speech_ms: u64::from(session.options.min_speech_ms),
                        pre_roll_ms: u64::from(session.options.pre_roll_ms),
                        post_roll_ms: u64::from(session.options.post_roll_ms),
                        silence_timeout_ms: u64::from(session.options.silence_ms),
                        max_segment_ms: u64::from(session.options.max_segment_ms),
                    },
                )
                .map_err(|err| ServerError::BadRequest(err.to_string()))?,
        );
    }
    let expected_sequence = session.next_sequence;
    let actual_sequence = sequence.unwrap_or(expected_sequence);
    let stream = session.vad_stream.as_mut().ok_or_else(|| {
        ServerError::BadRequest("voice VAD stream is not initialized".to_string())
    })?;
    let output = stream
        .push_chunk(VadStreamChunk {
            samples: samples.to_vec(),
            sample_rate_hz: sample_rate,
            sequence: actual_sequence,
            end_of_input: last,
        })
        .map_err(|err| ServerError::BadRequest(err.to_string()))?;
    let closed_segments = output
        .closed_segments
        .into_iter()
        .map(|segment| close_segment(sample_rate, segment))
        .collect::<ServerResult<Vec<_>>>()?;
    session.closed_segments += closed_segments.len();
    session.open_segment = output.open_segment;
    session.next_sequence = output.next_sequence;
    Ok(AppliedVadChunk {
        sequence: expected_sequence,
        next_sequence: session.next_sequence,
        threshold: session.options.threshold,
        silence_ms: session.options.silence_ms,
        pre_roll_ms: session.options.pre_roll_ms,
        post_roll_ms: session.options.post_roll_ms,
        max_segment_ms: session.options.max_segment_ms,
        open_segment: session.open_segment,
        closed_segments,
    })
}

fn close_segment(
    sample_rate: u32,
    segment: ah_voice::VadClosedSegment,
) -> ServerResult<ClosedVoiceSegment> {
    let wav_audio = AudioRecorder::encode_wav(&segment.samples, sample_rate).map_err(|err| {
        ServerError::BadRequest(format!("failed to encode VAD segment WAV: {err}"))
    })?;
    Ok(ClosedVoiceSegment {
        segment: VoiceSegment {
            start_sample: segment.speech_start_sample,
            end_sample: segment.speech_end_sample,
            peak_amplitude: segment.peak_amplitude,
        },
        wav_audio,
    })
}

fn default_corrector() -> DomainErrorCorrector {
    let mut corrector = DomainErrorCorrector::new(vec![
        "AgentFS".to_string(),
        "Agent Harbor".to_string(),
        "Neovim".to_string(),
        "Emacs".to_string(),
        "VS Code".to_string(),
        "feedback".to_string(),
    ]);
    corrector.add_correction("agent office", "AgentFS");
    corrector
}

fn deterministic_segments(samples: &[f32], sample_rate: u32) -> ServerResult<Vec<VoiceSegment>> {
    let backend = ThresholdVadBackend::default();
    let mut stream = backend
        .start_stream(
            sample_rate,
            VadOptions {
                threshold: 0.02,
                min_speech_ms: 0,
                pre_roll_ms: 0,
                post_roll_ms: 0,
                silence_timeout_ms: 1,
                max_segment_ms: 60_000,
            },
        )
        .map_err(|err| ServerError::BadRequest(err.to_string()))?;
    let output = stream
        .push_chunk(VadStreamChunk {
            samples: samples.to_vec(),
            sample_rate_hz: sample_rate,
            sequence: 0,
            end_of_input: true,
        })
        .map_err(|err| ServerError::BadRequest(err.to_string()))?;
    Ok(output
        .closed_segments
        .into_iter()
        .map(|segment| VoiceSegment {
            start_sample: segment.speech_start_sample,
            end_sample: segment.speech_end_sample,
            peak_amplitude: segment.peak_amplitude,
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deterministic_segments_split_on_silence() {
        let samples = [0.0, 0.04, 0.08, 0.0, 0.0, -0.03, 0.0];
        let segments = deterministic_segments(&samples, 1_000).expect("segments");
        assert_eq!(segments.len(), 2);
        assert_eq!(segments[0].start_sample, 1);
        assert_eq!(segments[0].end_sample, 3);
        assert_eq!(segments[1].start_sample, 5);
        assert_eq!(segments[1].end_sample, 6);
    }

    #[test]
    fn always_on_vad_closes_after_silence() {
        let mut session = VoiceAlwaysOnSession {
            stream_id: "stream".to_string(),
            options: VoiceAlwaysOnOptions {
                threshold: 0.02,
                silence_ms: 1,
                pre_roll_ms: 0,
                post_roll_ms: 0,
                min_speech_ms: 0,
                max_segment_ms: 60_000,
            },
            sample_rate: None,
            next_sequence: 0,
            open_segment: false,
            closed_segments: 0,
            vad_stream: None,
        };
        let result = apply_vad_chunk(
            &mut session,
            &[0.0, 0.05, 0.07, 0.0, 0.0, 0.0],
            1_000,
            Some(0),
            false,
        )
        .expect("vad chunk");
        assert_eq!(result.closed_segments.len(), 1);
        assert_eq!(result.closed_segments[0].segment.start_sample, 1);
        assert_eq!(result.closed_segments[0].segment.end_sample, 3);
        let (segment_samples, _) =
            AudioRecorder::decode_wav(&result.closed_segments[0].wav_audio).expect("segment wav");
        assert_eq!(segment_samples.len(), 2);
        assert!(!result.open_segment);
        assert_eq!(result.next_sequence, 1);
    }

    #[tokio::test]
    async fn transcribe_rejects_non_wav_bytes() {
        let err = transcribe_audio_bytes(b"not wav").await.expect_err("invalid wav should fail");
        assert!(matches!(err, ServerError::BadRequest(_)));
    }
}
