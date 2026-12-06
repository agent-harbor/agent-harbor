// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Voice transcription endpoints for editor integrations.

use ah_voice::{
    AudioRecorder, DomainErrorCorrector, LiveManagerVoiceAssistantReportStatus,
    LiveManagerVoiceAssistantReportSummary, LiveManagerVoiceBackendLocation,
    LiveManagerVoiceBackendSelection, LiveManagerVoiceCallContext, LiveManagerVoiceCallLifecycle,
    LiveManagerVoiceCallSource, LiveManagerVoiceChannelIdentity, LiveManagerVoiceConsentPolicy,
    LiveManagerVoiceConsentScope, LiveManagerVoiceParticipant, LiveManagerVoicePrompt,
    LiveManagerVoicePromptContext, LiveManagerVoiceSourceContextSummary,
    ScriptedVoiceCallResponder, ThresholdVadBackend, TranscriptionProvider, VadBackend,
    VoiceBackendRegistry, VoiceCallAgentReply, VoiceCallAudioChunk, VoiceCallEndPolicy,
    VoiceCallEndReason, VoiceCallEvent, VoiceCallOptions, VoiceCallResponder, VoiceCallSession,
    VoiceCallSource, VoiceError, VoicePipeline, adapt_tts_content,
    assemble_live_manager_voice_prompt,
    backend::{AudioFormat, BackendAvailability, TtsOptions, VadOptions, VadStreamChunk},
    pipeline::BackendVoicePipeline,
};
use async_trait::async_trait;
use axum::{
    Extension, Json,
    body::Bytes,
    extract::{Path, Query, State},
    http::{HeaderMap, header},
};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::error::{ServerError, ServerResult};
use ah_local_db::{TaskId, TaskStore, TenantContext};
use ah_rest_api_contract::{ContextFile, FilterQuery};
use chrono::Utc;

use crate::state::{
    AppState, VoiceAlwaysOnOptions, VoiceAlwaysOnSession, VoiceCallBridgeSnapshot,
    VoiceCallContextMetadata, VoiceCallTimeoutPolicy,
};

const FIXTURE_TRANSCRIPT_ENV: &str = "AH_VOICE_TRANSCRIPTION_FIXTURE_TEXT";
pub(crate) const VOICE_REST_CONFIG_ENV: &str = "AH_VOICE_REST_CONFIG";
const VOICE_REST_ARTIFACT_DIR_ENV: &str = "AH_VOICE_REST_ARTIFACT_DIR";
const CONTEXT_ID_MAX_CHARS: usize = 128;
const CONTEXT_SUMMARY_MAX_CHARS: usize = 512;
const CONTEXT_RESOURCE_URI_MAX_CHARS: usize = 256;
const CONTEXT_SOURCE_ITEMS_MAX: usize = 16;
const CONTEXT_RESOURCES_MAX: usize = 64;
const MAX_AUDIO_BYTES: usize = 16 * 1024 * 1024;
const DEFAULT_CALL_IDLE_TIMEOUT_MS: u64 = 60_000;
const DEFAULT_CALL_MAX_DURATION_MS: u64 = 30 * 60_000;
const DEFAULT_TTS_PREVIEW_TEXT: &str = "Agent Harbor voice preview is ready.";
const MAX_TTS_PREVIEW_TEXT_CHARS: usize = 512;
const MIN_TTS_PREVIEW_SAMPLE_RATE_HZ: u32 = 8_000;
const MAX_TTS_PREVIEW_SAMPLE_RATE_HZ: u32 = 96_000;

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
    pub locale: Option<String>,
    pub participant: Option<VoiceParticipantContextRequest>,
    pub channel: Option<VoiceChannelContextRequest>,
    pub workspace_id: Option<String>,
    pub project_id: Option<String>,
    pub task_id: Option<String>,
    pub session_id: Option<String>,
    pub web_ui: Option<VoiceWebUiContextRequest>,
    pub telegram: Option<VoiceTelegramContextRequest>,
    pub slack: Option<VoiceChannelAdapterContextRequest>,
    pub desktop: Option<VoiceDesktopContextRequest>,
    #[serde(default)]
    pub source_context: Vec<VoiceSourceContextRequest>,
    #[serde(default)]
    pub assistant_reports: Vec<VoiceAssistantReportRequest>,
    pub consent: Option<VoiceConsentRequest>,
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
    pub idle_timeout_ms: Option<u64>,
    pub max_duration_ms: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceCallLlmProviderRequest {
    pub api_style: Option<String>,
    pub base_url: Option<String>,
    pub api_key: Option<String>,
    pub model: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceParticipantContextRequest {
    pub user_id: Option<String>,
    pub display_name: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceChannelContextRequest {
    pub channel_id: Option<String>,
    pub thread_id: Option<String>,
    pub display_name: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceWebUiContextRequest {
    pub route: Option<String>,
    pub selected_text_summary: Option<String>,
    pub focused_artifact_uri: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceTelegramContextRequest {
    pub chat_id: Option<String>,
    pub thread_id: Option<String>,
    pub user_id: Option<String>,
    pub username: Option<String>,
    pub recent_thread_summary: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceChannelAdapterContextRequest {
    pub channel_id: Option<String>,
    pub thread_id: Option<String>,
    pub user_id: Option<String>,
    pub username: Option<String>,
    pub recent_thread_summary: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceDesktopContextRequest {
    pub app_name: Option<String>,
    pub window_title: Option<String>,
    pub screen_context_summary: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceSourceContextRequest {
    pub key: String,
    pub source: Option<String>,
    pub summary: Option<String>,
    pub resource_uri: Option<String>,
    pub requires_screen_or_channel_consent: Option<bool>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceAssistantReportRequest {
    pub assistant_id: String,
    pub objective: String,
    pub status: LiveManagerVoiceAssistantReportStatus,
    pub summary: String,
    #[serde(default)]
    pub blockers: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceConsentRequest {
    pub policy_id: Option<String>,
    pub read_call_context: Option<bool>,
    pub read_source_context: Option<bool>,
    pub expose_context_outside_call: Option<bool>,
    pub mutate_tasks_or_sessions: Option<bool>,
    pub launch_or_stop_agents: Option<bool>,
    pub use_screen_or_channel_context: Option<bool>,
    #[serde(default)]
    pub standing_authorizations: Vec<String>,
    #[serde(default)]
    pub required_confirmations: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManagerContextSnapshotQuery {
    pub source: Option<String>,
    pub workspace_id: Option<String>,
    pub project_id: Option<String>,
    pub task_id: Option<String>,
    pub session_id: Option<String>,
    pub route: Option<String>,
    pub selected_text_summary: Option<String>,
    pub focused_artifact_uri: Option<String>,
    pub telegram_chat_id: Option<String>,
    pub telegram_thread_id: Option<String>,
    pub telegram_user_id: Option<String>,
    pub telegram_username: Option<String>,
    pub recent_thread_summary: Option<String>,
    pub desktop_app_name: Option<String>,
    pub desktop_window_title: Option<String>,
    pub desktop_screen_summary: Option<String>,
    pub allow_screen_context: Option<bool>,
    pub allow_channel_history: Option<bool>,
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
pub struct VoiceTtsBackendsResponse {
    pub config_source: String,
    pub default_tts_engine_id: Option<String>,
    pub engines: Vec<VoiceTtsEngineResponse>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceTtsEngineResponse {
    pub id: String,
    pub label: String,
    pub availability: VoiceTtsAvailabilityResponse,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub requires_model: bool,
    pub deterministic: bool,
    pub voices: Vec<VoiceTtsVoiceResponse>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceTtsVoiceResponse {
    pub id: String,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    pub availability: VoiceTtsAvailabilityResponse,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum VoiceTtsAvailabilityResponse {
    Available,
    Unavailable,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceTtsPreviewRequest {
    pub backend_id: String,
    pub voice_id: Option<String>,
    pub text: Option<String>,
    pub sample_rate_hz: Option<u32>,
    #[serde(default = "default_true")]
    pub apply_content_adaptation: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceTtsPreviewResponse {
    pub audio_base64: String,
    pub content_type: String,
    pub backend_id: String,
    pub voice_id: String,
    pub audio_bytes: usize,
    pub sample_rate_hz: u32,
    pub duration_ms: u64,
    pub audio_blake3: String,
    pub text: String,
    pub adapted: bool,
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
    pub completed_turns: u64,
    pub closed: bool,
    pub terminal_reason: Option<String>,
    pub idle_timeout_ms: u64,
    pub max_duration_ms: u64,
    pub max_audio_bytes: usize,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceCallReconnectResponse {
    pub call_id: String,
    pub next_sequence: u64,
    pub completed_turns: u64,
    pub closed: bool,
    pub terminal_reason: Option<String>,
    pub idle_timeout_ms: u64,
    pub max_duration_ms: u64,
    pub idle_elapsed_ms: u64,
    pub duration_elapsed_ms: u64,
    pub events: Vec<VoiceCallEventResponse>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ManagerContextSnapshotResponse {
    pub snapshot_id: String,
    pub generated_at: String,
    pub call: Option<ContextSnapshotCall>,
    pub workspace: ContextSnapshotWorkspace,
    pub project: ContextSnapshotProject,
    pub surface: Vec<ContextSnapshotResource>,
    pub channel: Vec<ContextSnapshotResource>,
    pub memory: Vec<ContextSnapshotResource>,
    pub consent: LiveManagerVoiceConsentPolicy,
    pub resources: Vec<ContextSnapshotResource>,
    pub prompt: LiveManagerVoicePrompt,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextSnapshotCall {
    pub call_id: String,
    pub source: String,
    pub lifecycle: LiveManagerVoiceCallLifecycle,
    pub participant: Option<LiveManagerVoiceParticipant>,
    pub channel: Option<LiveManagerVoiceChannelIdentity>,
    pub backend_ids: LiveManagerVoiceBackendSelection,
    pub resource_uri: String,
    pub provenance: ContextSnapshotProvenance,
    pub freshness: ContextSnapshotFreshness,
    pub redaction: ContextSnapshotRedaction,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextSnapshotWorkspace {
    pub workspace_id: Option<String>,
    pub active_project_ids: Vec<String>,
    pub manager_heartbeat: ContextSnapshotResource,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextSnapshotProject {
    pub project_id: Option<String>,
    pub task_id: Option<String>,
    pub session_id: Option<String>,
    pub pending_feedback: Vec<ContextSnapshotResource>,
    pub blockers: Vec<ContextSnapshotResource>,
    pub recent_activity: Vec<ContextSnapshotResource>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextSnapshotResource {
    pub kind: String,
    pub resource_uri: String,
    pub summary: String,
    pub provenance: ContextSnapshotProvenance,
    pub freshness: ContextSnapshotFreshness,
    pub redaction: ContextSnapshotRedaction,
    pub update_permission: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextSnapshotProvenance {
    pub source: String,
    pub collected_via: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextSnapshotFreshness {
    pub captured_at: String,
    pub stale: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextSnapshotRedaction {
    pub redacted: bool,
    pub reason: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceCallChunkResponse {
    pub call_id: String,
    pub accepted: bool,
    pub last: bool,
    pub next_sequence: u64,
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
    pub next_sequence: u64,
    pub completed_turns: u64,
    pub terminal_reason: Option<String>,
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
    Extension(tenant_ctx): Extension<TenantContext>,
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
        .insert(
            tenant_ctx.org_id().as_str(),
            VoiceAlwaysOnOptions {
                threshold,
                silence_ms,
                pre_roll_ms,
                post_roll_ms,
                min_speech_ms,
                max_segment_ms,
            },
        )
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
    Extension(tenant_ctx): Extension<TenantContext>,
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
    process_always_on_chunk(&state, tenant_ctx.org_id().as_str(), &stream_id, chunk)
        .await
        .map(Json)
}

pub async fn finalize_always_on(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(stream_id): Path<String>,
) -> ServerResult<Json<AlwaysOnFinalizeResponse>> {
    let session = state
        .voice_always_on
        .remove_for_tenant(tenant_ctx.org_id().as_str(), &stream_id)
        .await
        .ok_or_else(|| ServerError::NotFound(format!("voice stream {stream_id} was not found")))?;
    Ok(Json(AlwaysOnFinalizeResponse {
        stream_id: session.stream_id,
        closed_segments: session.closed_segments,
        open_segment: session.open_segment,
        next_sequence: session.next_sequence,
    }))
}

pub async fn start_voice_call(
    Extension(tenant_ctx): Extension<TenantContext>,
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
    let timeout_policy = voice_call_timeout_policy(&request)?;
    let (pipeline, vad_backend) = build_voice_call_pipeline().await?;
    let pipeline_capabilities = pipeline.capabilities();
    let call_id = uuid::Uuid::new_v4().to_string();
    let source_label = voice_call_source_label(&source).to_string();
    let prompt_context = live_prompt_context_from_start_request(
        &request,
        &call_id,
        &source,
        LiveManagerVoiceBackendSelection {
            asr_backend_id: pipeline_capabilities.asr_backend_id,
            asr_backend_location: LiveManagerVoiceBackendLocation::Local,
            asr_language: request.locale.clone(),
            tts_backend_id: pipeline_capabilities
                .tts_backend_id
                .unwrap_or_else(|| "none".to_string()),
            tts_backend_location: LiveManagerVoiceBackendLocation::Local,
            tts_language: request.locale.clone(),
            vad_backend_id: pipeline_capabilities.vad_backend_id,
            live_responder_backend_id: request
                .llm_provider
                .as_ref()
                .and_then(|provider| provider.model.clone())
                .or_else(|| request.scripted_replies.as_ref().map(|_| "scripted".to_string())),
            supports_reasoning_controls: false,
        },
    );
    let prompt =
        assemble_live_manager_voice_prompt(&bounded_prompt_context(prompt_context.clone()));
    let responder = build_voice_call_responder(&state, &request, Some(prompt.text))?;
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
        .insert(
            tenant_ctx.org_id().as_str(),
            call_id.clone(),
            session,
            VoiceCallContextMetadata { prompt_context },
            timeout_policy,
        )
        .await
        .map_err(ServerError::BadRequest)?;
    Ok(Json(VoiceCallStartResponse {
        call_id,
        source: source_label,
        next_sequence: 0,
        completed_turns: 0,
        closed: false,
        terminal_reason: None,
        idle_timeout_ms: timeout_policy.idle_timeout_ms,
        max_duration_ms: timeout_policy.max_duration_ms,
        max_audio_bytes: MAX_AUDIO_BYTES,
    }))
}

pub async fn reconnect_voice_call(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(call_id): Path<String>,
) -> ServerResult<Json<VoiceCallReconnectResponse>> {
    let (snapshot, events) = state
        .voice_calls
        .reconnect(tenant_ctx.org_id().as_str(), &call_id)
        .await
        .ok_or_else(|| ServerError::NotFound(format!("voice call {call_id} was not found")))?
        .map_err(voice_pipeline_error)?;
    Ok(Json(voice_call_reconnect_response(snapshot, events)))
}

pub async fn push_voice_call_chunk(
    Extension(tenant_ctx): Extension<TenantContext>,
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
        .push_chunk(tenant_ctx.org_id().as_str(), &call_id, chunk)
        .await
        .ok_or_else(|| ServerError::NotFound(format!("voice call {call_id} was not found")))?
        .map_err(voice_pipeline_error)?;
    let (events, call_state) = result;
    if call_state.closed {
        let _ = state.voice_calls.remove(tenant_ctx.org_id().as_str(), &call_id).await;
    }
    Ok(Json(VoiceCallChunkResponse {
        call_id,
        accepted: true,
        last,
        next_sequence: call_state.next_sequence,
        audio_bytes,
        audio_blake3: audio_hash,
        closed: call_state.closed,
        events: events.into_iter().map(voice_call_event_response).collect(),
    }))
}

pub async fn finalize_voice_call(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(call_id): Path<String>,
) -> ServerResult<Json<VoiceCallFinalizeResponse>> {
    let (events, final_state) = state
        .voice_calls
        .finish(
            tenant_ctx.org_id().as_str(),
            &call_id,
            VoiceCallEndReason::ClientClosed,
        )
        .await
        .ok_or_else(|| ServerError::NotFound(format!("voice call {call_id} was not found")))?
        .map_err(voice_pipeline_error)?;
    Ok(Json(VoiceCallFinalizeResponse {
        call_id,
        closed: true,
        next_sequence: final_state.next_sequence,
        completed_turns: final_state.completed_turns,
        terminal_reason: final_state
            .terminal_reason
            .map(voice_call_end_reason_label)
            .map(str::to_string),
        events: events.into_iter().map(voice_call_event_response).collect(),
    }))
}

pub async fn get_voice_call_context(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(call_id): Path<String>,
) -> ServerResult<Json<ManagerContextSnapshotResponse>> {
    let metadata = state
        .voice_calls
        .metadata(tenant_ctx.org_id().as_str(), &call_id)
        .await
        .ok_or_else(|| ServerError::NotFound(format!("voice call {call_id} was not found")))?;
    build_context_snapshot(&state, &tenant_ctx, metadata.prompt_context, Some(call_id))
        .await
        .map(Json)
}

pub async fn get_tts_backends() -> ServerResult<Json<VoiceTtsBackendsResponse>> {
    Ok(Json(tts_backends_response().await?))
}

pub async fn preview_tts(
    Json(request): Json<VoiceTtsPreviewRequest>,
) -> ServerResult<Json<VoiceTtsPreviewResponse>> {
    Ok(Json(tts_preview_response(request).await?))
}

pub async fn get_manager_context_snapshot(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Query(query): Query<ManagerContextSnapshotQuery>,
) -> ServerResult<Json<ManagerContextSnapshotResponse>> {
    let prompt_context = live_prompt_context_from_manager_query(query);
    build_context_snapshot(&state, &tenant_ctx, prompt_context, None)
        .await
        .map(Json)
}

async fn build_context_snapshot(
    state: &AppState,
    tenant_ctx: &TenantContext,
    prompt_context: LiveManagerVoicePromptContext,
    active_call_id: Option<String>,
) -> ServerResult<ManagerContextSnapshotResponse> {
    let prompt_context = bounded_prompt_context(prompt_context);
    let generated_at = Utc::now().to_rfc3339();
    let prompt = assemble_live_manager_voice_prompt(&prompt_context);
    let focus = source_focus(&prompt_context.call.source);
    let consent = prompt.snapshot.consent.clone();
    let mut resources = Vec::new();
    let mut surface = surface_resources(&prompt_context.call.source, &consent, &generated_at);
    let mut channel = channel_resources(&prompt_context.call.source, &consent, &generated_at);
    resources.extend(surface.clone());
    resources.extend(channel.clone());

    if let Some(workspace_id) = focus.workspace_id.clone() {
        resources.push(context_resource(ContextResourceInput {
            kind: "workspace",
            resource_uri: format!("ah://workspaces/{workspace_id}"),
            summary: format!("Workspace focus {workspace_id}"),
            source: "rest",
            collected_via: "manager-context-snapshot",
            captured_at: &generated_at,
            redacted: false,
            redaction_reason: None,
            update_permission: Some("read-only".to_string()),
        }));
    }
    if let Some(project_id) = focus.project_id.clone() {
        resources.push(context_resource(ContextResourceInput {
            kind: "project",
            resource_uri: format!("ah://projects/{project_id}"),
            summary: format!("Project focus {project_id}"),
            source: "rest",
            collected_via: "manager-context-snapshot",
            captured_at: &generated_at,
            redacted: false,
            redaction_reason: None,
            update_permission: Some("read-only".to_string()),
        }));
    }
    if let Some(task_id) = focus.task_id.clone() {
        resources.push(context_resource(ContextResourceInput {
            kind: "task",
            resource_uri: format!("ah://tasks/{task_id}"),
            summary: format!("Task focus {task_id}"),
            source: "rest",
            collected_via: "manager-context-snapshot",
            captured_at: &generated_at,
            redacted: false,
            redaction_reason: None,
            update_permission: Some("read-only".to_string()),
        }));
    }
    if let Some(session_id) = focus.session_id.clone() {
        resources.push(context_resource(ContextResourceInput {
            kind: "session",
            resource_uri: format!("ah://sessions/{session_id}"),
            summary: format!("Session focus {session_id}"),
            source: "rest",
            collected_via: "manager-context-snapshot",
            captured_at: &generated_at,
            redacted: false,
            redaction_reason: None,
            update_permission: Some("read-only".to_string()),
        }));
    }

    let mut memory = Vec::new();
    if let Some(task_id) = focus.task_id.as_deref() {
        let task_exists = TaskStore::for_database(state.db.as_ref(), tenant_ctx)
            .get(&TaskId(task_id.to_string()))
            .await
            .map_err(|e| ServerError::Internal(format!("Failed to look up task: {e}")))?
            .is_some();

        if task_exists {
            if let Some(files) = state.task_context_files.get(task_id).await {
                for file in files.into_iter().take(CONTEXT_SOURCE_ITEMS_MAX) {
                    let item = context_file_resource(task_id, &file, &generated_at);
                    memory.push(item.clone());
                    resources.push(item);
                }
            }
            let sessions = state
                .session_store
                .list_sessions_for_tenant(
                    &FilterQuery {
                        status: None,
                        agent: None,
                        project_id: None,
                        org_id: None,
                        task_id: Some(task_id.to_string()),
                        ..FilterQuery::default()
                    },
                    tenant_ctx.org_id().as_ref(),
                    false,
                )
                .await
                .unwrap_or_default();
            for session in sessions.into_iter().take(8) {
                resources.push(context_resource(ContextResourceInput {
                    kind: "session",
                    resource_uri: format!("ah://sessions/{}", session.id),
                    summary: format!("{} session for task {task_id}", session.status),
                    source: "rest",
                    collected_via: "session-store",
                    captured_at: &generated_at,
                    redacted: false,
                    redaction_reason: None,
                    update_permission: Some("read-only".to_string()),
                }));
            }
        }
    }

    for item in &prompt.snapshot.source_context {
        let resource_uri = item
            .resource_uri
            .clone()
            .unwrap_or_else(|| format!("ah://source-context/{}", item.key));
        resources.push(context_resource(ContextResourceInput {
            kind: "source-context",
            resource_uri,
            summary: item.summary.clone(),
            source: &item.source,
            collected_via: "start-call-metadata",
            captured_at: &generated_at,
            redacted: item.redacted,
            redaction_reason: item
                .redacted
                .then(|| "consent required for screen or channel context".to_string()),
            update_permission: Some("read-only".to_string()),
        }));
    }

    let call = active_call_id.map(|call_id| ContextSnapshotCall {
        call_id: call_id.clone(),
        source: live_voice_source_label(&prompt.snapshot.call.source).to_string(),
        lifecycle: prompt.snapshot.call.lifecycle,
        participant: prompt.snapshot.call.participant.clone(),
        channel: prompt.snapshot.call.channel.clone(),
        backend_ids: prompt.snapshot.backends.clone(),
        resource_uri: format!("ah://voice/calls/{call_id}"),
        provenance: ContextSnapshotProvenance {
            source: "voice-call".to_string(),
            collected_via: "voice-call-store".to_string(),
        },
        freshness: freshness(&generated_at),
        redaction: redaction(false, None),
    });

    let workspace = ContextSnapshotWorkspace {
        workspace_id: focus.workspace_id.clone(),
        active_project_ids: focus.project_id.clone().into_iter().collect(),
        manager_heartbeat: context_resource(ContextResourceInput {
            kind: "manager-heartbeat",
            resource_uri: focus
                .workspace_id
                .as_ref()
                .map(|id| format!("ah://workspaces/{id}/manager-heartbeat"))
                .unwrap_or_else(|| "ah://manager/heartbeat".to_string()),
            summary: "No bounded live heartbeat registry is attached to this REST snapshot"
                .to_string(),
            source: "rest",
            collected_via: "manager-context-snapshot",
            captured_at: &generated_at,
            redacted: true,
            redaction_reason: Some("unavailable in current server state".to_string()),
            update_permission: Some("read-only".to_string()),
        }),
    };
    let project = ContextSnapshotProject {
        project_id: focus.project_id,
        task_id: focus.task_id,
        session_id: focus.session_id,
        pending_feedback: Vec::new(),
        blockers: Vec::new(),
        recent_activity: resources
            .iter()
            .filter(|resource| matches!(resource.kind.as_str(), "task" | "session"))
            .cloned()
            .collect(),
    };

    surface.sort_by(|left, right| left.resource_uri.cmp(&right.resource_uri));
    channel.sort_by(|left, right| left.resource_uri.cmp(&right.resource_uri));
    memory.sort_by(|left, right| left.resource_uri.cmp(&right.resource_uri));
    resources.sort_by(|left, right| left.resource_uri.cmp(&right.resource_uri));
    resources.truncate(CONTEXT_RESOURCES_MAX);

    Ok(ManagerContextSnapshotResponse {
        snapshot_id: format!("ctx-{}", uuid::Uuid::new_v4()),
        generated_at,
        call,
        workspace,
        project,
        surface,
        channel,
        memory,
        consent,
        resources,
        prompt,
    })
}

pub(crate) async fn transcribe_audio_bytes(wav_data: &[u8]) -> ServerResult<TranscriptionResponse> {
    validate_audio_size(wav_data)?;
    let (samples, sample_rate) = decode_non_empty_wav(wav_data)?;

    if let Some(config_path) = std::env::var_os(VOICE_REST_CONFIG_ENV).map(std::path::PathBuf::from)
    {
        let config_text = tokio::fs::read_to_string(&config_path).await.map_err(|err| {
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
            "AgentHarborFS".to_string(),
            "Agent Harbor".to_string(),
            "Neovim".to_string(),
            "Emacs".to_string(),
            "VS Code".to_string(),
            "feedback".to_string(),
        ],
        known_corrections: vec![("agent office".to_string(), "AgentHarborFS".to_string())],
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

#[derive(Debug, Clone, Default)]
struct ContextFocus {
    workspace_id: Option<String>,
    project_id: Option<String>,
    task_id: Option<String>,
    session_id: Option<String>,
}

struct ContextResourceInput<'a> {
    kind: &'a str,
    resource_uri: String,
    summary: String,
    source: &'a str,
    collected_via: &'a str,
    captured_at: &'a str,
    redacted: bool,
    redaction_reason: Option<String>,
    update_permission: Option<String>,
}

fn bounded_prompt_context(
    mut context: LiveManagerVoicePromptContext,
) -> LiveManagerVoicePromptContext {
    context.call.call_id = bounded_id(context.call.call_id);
    context.call.locale = bounded_optional_id(context.call.locale);
    context.call.participant =
        context.call.participant.map(|participant| LiveManagerVoiceParticipant {
            user_id: bounded_optional_id(participant.user_id),
            display_name: bounded_optional_summary(participant.display_name),
        });
    context.call.channel = context.call.channel.map(|channel| LiveManagerVoiceChannelIdentity {
        channel_id: bounded_optional_id(channel.channel_id),
        thread_id: bounded_optional_id(channel.thread_id),
        display_name: bounded_optional_summary(channel.display_name),
    });
    context.call.source = bounded_call_source(context.call.source);
    context.backends = bounded_backends(context.backends);
    context.consent = bounded_consent(context.consent);
    context.source_context = context
        .source_context
        .into_iter()
        .take(CONTEXT_SOURCE_ITEMS_MAX)
        .map(|item| LiveManagerVoiceSourceContextSummary {
            key: bounded_id(item.key),
            source: bounded_id(item.source),
            summary: bounded_summary(item.summary),
            resource_uri: bounded_optional_resource_uri(item.resource_uri),
            redacted: item.redacted,
        })
        .collect();
    context.assistant_reports.truncate(CONTEXT_SOURCE_ITEMS_MAX);
    context.assistant_reports = context
        .assistant_reports
        .into_iter()
        .map(|report| LiveManagerVoiceAssistantReportSummary {
            assistant_id: bounded_id(report.assistant_id),
            objective: bounded_summary(report.objective),
            status: report.status,
            summary: bounded_summary(report.summary),
            blockers: report
                .blockers
                .into_iter()
                .take(CONTEXT_SOURCE_ITEMS_MAX)
                .map(bounded_summary)
                .collect(),
        })
        .collect();
    context
}

fn bounded_call_source(source: LiveManagerVoiceCallSource) -> LiveManagerVoiceCallSource {
    match source {
        LiveManagerVoiceCallSource::WebUi {
            route,
            workspace_id,
            project_id,
            task_id,
            session_id,
            selected_text_summary,
            focused_artifact_uri,
        } => LiveManagerVoiceCallSource::WebUi {
            route: bounded_resource_uri(route),
            workspace_id: bounded_optional_id(workspace_id),
            project_id: bounded_optional_id(project_id),
            task_id: bounded_optional_id(task_id),
            session_id: bounded_optional_id(session_id),
            selected_text_summary: bounded_optional_summary(selected_text_summary),
            focused_artifact_uri: bounded_optional_resource_uri(focused_artifact_uri),
        },
        LiveManagerVoiceCallSource::Telegram {
            chat_id,
            thread_id,
            user_id,
            username,
            recent_thread_summary,
        } => LiveManagerVoiceCallSource::Telegram {
            chat_id: bounded_id(chat_id),
            thread_id: bounded_optional_id(thread_id),
            user_id: bounded_optional_id(user_id),
            username: bounded_optional_id(username),
            recent_thread_summary: bounded_optional_summary(recent_thread_summary),
        },
        LiveManagerVoiceCallSource::DesktopPushToTalk {
            app_name,
            window_title,
            screen_context_summary,
        } => LiveManagerVoiceCallSource::DesktopPushToTalk {
            app_name: bounded_optional_id(app_name),
            window_title: bounded_optional_summary(window_title),
            screen_context_summary: bounded_optional_summary(screen_context_summary),
        },
        LiveManagerVoiceCallSource::DesktopHoldToTalk {
            app_name,
            window_title,
            screen_context_summary,
        } => LiveManagerVoiceCallSource::DesktopHoldToTalk {
            app_name: bounded_optional_id(app_name),
            window_title: bounded_optional_summary(window_title),
            screen_context_summary: bounded_optional_summary(screen_context_summary),
        },
        LiveManagerVoiceCallSource::AlwaysOnLeaderWake {
            leader_phrase,
            wake_suffix,
            app_name,
            window_title,
            screen_context_summary,
        } => LiveManagerVoiceCallSource::AlwaysOnLeaderWake {
            leader_phrase: bounded_id(leader_phrase),
            wake_suffix: bounded_optional_id(wake_suffix),
            app_name: bounded_optional_id(app_name),
            window_title: bounded_optional_summary(window_title),
            screen_context_summary: bounded_optional_summary(screen_context_summary),
        },
        LiveManagerVoiceCallSource::WebRtcBridge { client_id } => {
            LiveManagerVoiceCallSource::WebRtcBridge {
                client_id: bounded_optional_id(client_id),
            }
        }
        LiveManagerVoiceCallSource::Other { label } => LiveManagerVoiceCallSource::Other {
            label: bounded_summary(label),
        },
    }
}

fn bounded_backends(
    backends: LiveManagerVoiceBackendSelection,
) -> LiveManagerVoiceBackendSelection {
    LiveManagerVoiceBackendSelection {
        asr_backend_id: bounded_id(backends.asr_backend_id),
        asr_backend_location: backends.asr_backend_location,
        asr_language: bounded_optional_id(backends.asr_language),
        tts_backend_id: bounded_id(backends.tts_backend_id),
        tts_backend_location: backends.tts_backend_location,
        tts_language: bounded_optional_id(backends.tts_language),
        vad_backend_id: bounded_optional_id(backends.vad_backend_id),
        live_responder_backend_id: bounded_optional_id(backends.live_responder_backend_id),
        supports_reasoning_controls: backends.supports_reasoning_controls,
    }
}

fn bounded_consent(consent: LiveManagerVoiceConsentPolicy) -> LiveManagerVoiceConsentPolicy {
    LiveManagerVoiceConsentPolicy {
        policy_id: bounded_id(consent.policy_id),
        scope: consent.scope,
        standing_authorizations: consent
            .standing_authorizations
            .into_iter()
            .take(CONTEXT_SOURCE_ITEMS_MAX)
            .map(bounded_summary)
            .collect(),
        required_confirmations: consent
            .required_confirmations
            .into_iter()
            .take(CONTEXT_SOURCE_ITEMS_MAX)
            .map(bounded_summary)
            .collect(),
    }
}

fn live_prompt_context_from_start_request(
    request: &VoiceCallStartRequest,
    call_id: &str,
    source: &VoiceCallSource,
    backends: LiveManagerVoiceBackendSelection,
) -> LiveManagerVoicePromptContext {
    let consent = consent_policy(request.consent.as_ref());
    let call_source = live_call_source_from_start_request(request, source, &consent.scope);
    LiveManagerVoicePromptContext {
        call: LiveManagerVoiceCallContext {
            call_id: call_id.to_string(),
            source: call_source,
            lifecycle: LiveManagerVoiceCallLifecycle::Listening,
            locale: request.locale.clone(),
            participant: request.participant.as_ref().map(|participant| {
                LiveManagerVoiceParticipant {
                    user_id: participant.user_id.clone(),
                    display_name: participant.display_name.clone(),
                }
            }),
            channel: request.channel.as_ref().map(|channel| LiveManagerVoiceChannelIdentity {
                channel_id: channel.channel_id.clone(),
                thread_id: channel.thread_id.clone(),
                display_name: channel.display_name.clone(),
            }),
        },
        backends,
        consent: consent.clone(),
        source_context: request
            .source_context
            .iter()
            .map(|item| source_context_summary(item, &consent.scope))
            .collect(),
        assistant_reports: request.assistant_reports.iter().map(assistant_report_summary).collect(),
    }
}

fn assistant_report_summary(
    report: &VoiceAssistantReportRequest,
) -> LiveManagerVoiceAssistantReportSummary {
    LiveManagerVoiceAssistantReportSummary {
        assistant_id: report.assistant_id.clone(),
        objective: report.objective.clone(),
        status: report.status,
        summary: report.summary.clone(),
        blockers: report.blockers.clone(),
    }
}

fn live_prompt_context_from_manager_query(
    query: ManagerContextSnapshotQuery,
) -> LiveManagerVoicePromptContext {
    let use_screen_or_channel_context =
        query.allow_screen_context.unwrap_or(false) || query.allow_channel_history.unwrap_or(false);
    let consent = consent_policy(Some(&VoiceConsentRequest {
        policy_id: Some("manager-context-snapshot".to_string()),
        read_call_context: Some(true),
        read_source_context: Some(true),
        expose_context_outside_call: Some(false),
        mutate_tasks_or_sessions: Some(false),
        launch_or_stop_agents: Some(false),
        use_screen_or_channel_context: Some(use_screen_or_channel_context),
        standing_authorizations: Vec::new(),
        required_confirmations: vec![
            "mutate_tasks_or_sessions".to_string(),
            "launch_or_stop_agents".to_string(),
        ],
    }));
    let source_label = query.source.as_deref().unwrap_or("webUi");
    let source = match source_label {
        "telegram" => LiveManagerVoiceCallSource::Telegram {
            chat_id: query.telegram_chat_id.clone().unwrap_or_else(|| "unknown".to_string()),
            thread_id: query.telegram_thread_id.clone(),
            user_id: query.telegram_user_id.clone(),
            username: query.telegram_username.clone(),
            recent_thread_summary: redacted_text(
                query.recent_thread_summary.clone(),
                query.allow_channel_history.unwrap_or(false),
            ),
        },
        "desktopPushToTalk" | "desktop" => LiveManagerVoiceCallSource::DesktopPushToTalk {
            app_name: query.desktop_app_name.clone(),
            window_title: redacted_text(
                query.desktop_window_title.clone(),
                query.allow_screen_context.unwrap_or(false),
            ),
            screen_context_summary: redacted_text(
                query.desktop_screen_summary.clone(),
                query.allow_screen_context.unwrap_or(false),
            ),
        },
        _ => LiveManagerVoiceCallSource::WebUi {
            route: query.route.unwrap_or_else(|| "/".to_string()),
            workspace_id: query.workspace_id.clone(),
            project_id: query.project_id.clone(),
            task_id: query.task_id.clone(),
            session_id: query.session_id.clone(),
            selected_text_summary: query.selected_text_summary.clone(),
            focused_artifact_uri: query.focused_artifact_uri.clone(),
        },
    };
    LiveManagerVoicePromptContext {
        call: LiveManagerVoiceCallContext {
            call_id: "manager-context-snapshot".to_string(),
            source,
            lifecycle: LiveManagerVoiceCallLifecycle::Listening,
            locale: None,
            participant: None,
            channel: None,
        },
        backends: LiveManagerVoiceBackendSelection {
            asr_backend_id: "not-required".to_string(),
            asr_backend_location: LiveManagerVoiceBackendLocation::Unspecified,
            asr_language: None,
            tts_backend_id: "not-required".to_string(),
            tts_backend_location: LiveManagerVoiceBackendLocation::Unspecified,
            tts_language: None,
            vad_backend_id: None,
            live_responder_backend_id: None,
            supports_reasoning_controls: false,
        },
        consent,
        source_context: Vec::new(),
        assistant_reports: Vec::new(),
    }
}

fn live_call_source_from_start_request(
    request: &VoiceCallStartRequest,
    source: &VoiceCallSource,
    scope: &LiveManagerVoiceConsentScope,
) -> LiveManagerVoiceCallSource {
    match source {
        VoiceCallSource::AlwaysOn => LiveManagerVoiceCallSource::AlwaysOnLeaderWake {
            leader_phrase: request.leader.clone().unwrap_or_else(|| "Harbor".to_string()),
            wake_suffix: request.leader_suffix.clone(),
            app_name: request.desktop.as_ref().and_then(|desktop| desktop.app_name.clone()),
            window_title: redacted_text(
                request.desktop.as_ref().and_then(|desktop| desktop.window_title.clone()),
                scope.use_screen_or_channel_context,
            ),
            screen_context_summary: redacted_text(
                request
                    .desktop
                    .as_ref()
                    .and_then(|desktop| desktop.screen_context_summary.clone()),
                scope.use_screen_or_channel_context,
            ),
        },
        VoiceCallSource::Telegram => {
            let telegram = request.telegram.clone().unwrap_or_default();
            LiveManagerVoiceCallSource::Telegram {
                chat_id: telegram
                    .chat_id
                    .or_else(|| {
                        request.channel.as_ref().and_then(|channel| channel.channel_id.clone())
                    })
                    .unwrap_or_else(|| "unknown".to_string()),
                thread_id: telegram.thread_id.or_else(|| {
                    request.channel.as_ref().and_then(|channel| channel.thread_id.clone())
                }),
                user_id: telegram.user_id.or_else(|| {
                    request.participant.as_ref().and_then(|participant| participant.user_id.clone())
                }),
                username: telegram.username,
                recent_thread_summary: redacted_text(
                    telegram.recent_thread_summary,
                    scope.use_screen_or_channel_context,
                ),
            }
        }
        VoiceCallSource::Slack => {
            let slack = request.slack.clone().unwrap_or_default();
            LiveManagerVoiceCallSource::Other {
                label: format!(
                    "slack channel={} thread={} summary={}",
                    slack.channel_id.unwrap_or_else(|| "unknown".to_string()),
                    slack.thread_id.unwrap_or_else(|| "none".to_string()),
                    redacted_text(
                        slack.recent_thread_summary,
                        scope.use_screen_or_channel_context
                    )
                    .unwrap_or_else(|| "redacted".to_string())
                ),
            }
        }
        VoiceCallSource::WebRtcBridge => LiveManagerVoiceCallSource::WebUi {
            route: request
                .web_ui
                .as_ref()
                .and_then(|web_ui| web_ui.route.clone())
                .unwrap_or_else(|| "/".to_string()),
            workspace_id: request.workspace_id.clone(),
            project_id: request.project_id.clone(),
            task_id: request.task_id.clone(),
            session_id: request.session_id.clone(),
            selected_text_summary: request
                .web_ui
                .as_ref()
                .and_then(|web_ui| web_ui.selected_text_summary.clone()),
            focused_artifact_uri: request
                .web_ui
                .as_ref()
                .and_then(|web_ui| web_ui.focused_artifact_uri.clone()),
        },
        VoiceCallSource::Other(label) => LiveManagerVoiceCallSource::Other {
            label: label.clone(),
        },
    }
}

fn consent_policy(request: Option<&VoiceConsentRequest>) -> LiveManagerVoiceConsentPolicy {
    let required_confirmations = request
        .map(|request| request.required_confirmations.clone())
        .filter(|items| !items.is_empty())
        .unwrap_or_else(|| {
            vec![
                "mutate_tasks_or_sessions".to_string(),
                "launch_or_stop_agents".to_string(),
                "expose_context_outside_call".to_string(),
            ]
        });
    LiveManagerVoiceConsentPolicy {
        policy_id: request
            .and_then(|request| request.policy_id.clone())
            .unwrap_or_else(|| "read-only-default".to_string()),
        scope: LiveManagerVoiceConsentScope {
            read_call_context: request
                .and_then(|request| request.read_call_context)
                .unwrap_or(true),
            read_source_context: request
                .and_then(|request| request.read_source_context)
                .unwrap_or(true),
            expose_context_outside_call: request
                .and_then(|request| request.expose_context_outside_call)
                .unwrap_or(false),
            mutate_tasks_or_sessions: request
                .and_then(|request| request.mutate_tasks_or_sessions)
                .unwrap_or(false),
            launch_or_stop_agents: request
                .and_then(|request| request.launch_or_stop_agents)
                .unwrap_or(false),
            use_screen_or_channel_context: request
                .and_then(|request| request.use_screen_or_channel_context)
                .unwrap_or(false),
        },
        standing_authorizations: request
            .map(|request| request.standing_authorizations.clone())
            .unwrap_or_default(),
        required_confirmations,
    }
}

fn source_context_summary(
    item: &VoiceSourceContextRequest,
    scope: &LiveManagerVoiceConsentScope,
) -> LiveManagerVoiceSourceContextSummary {
    let needs_consent = item.requires_screen_or_channel_consent.unwrap_or(false);
    let redacted = needs_consent && !scope.use_screen_or_channel_context;
    LiveManagerVoiceSourceContextSummary {
        key: item.key.clone(),
        source: item.source.clone().unwrap_or_else(|| "request".to_string()),
        summary: if redacted {
            "redacted: consent required".to_string()
        } else {
            item.summary.clone().unwrap_or_default()
        },
        resource_uri: item.resource_uri.clone(),
        redacted,
    }
}

fn redacted_text(value: Option<String>, allowed: bool) -> Option<String> {
    match (value, allowed) {
        (Some(value), true) => Some(value),
        (Some(_), false) => Some("redacted: consent required".to_string()),
        (None, _) => None,
    }
}

fn bounded_optional_id(value: Option<String>) -> Option<String> {
    value.map(bounded_id)
}

fn bounded_id(value: String) -> String {
    truncate_chars(value, CONTEXT_ID_MAX_CHARS)
}

fn bounded_optional_summary(value: Option<String>) -> Option<String> {
    value.map(bounded_summary)
}

fn bounded_summary(value: String) -> String {
    truncate_chars(value, CONTEXT_SUMMARY_MAX_CHARS)
}

fn bounded_optional_resource_uri(value: Option<String>) -> Option<String> {
    value.map(bounded_resource_uri)
}

fn bounded_resource_uri(value: String) -> String {
    truncate_chars(value, CONTEXT_RESOURCE_URI_MAX_CHARS)
}

fn truncate_chars(value: String, max_chars: usize) -> String {
    let mut chars = value.chars();
    let truncated: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        truncated
    } else {
        value
    }
}

fn source_focus(source: &LiveManagerVoiceCallSource) -> ContextFocus {
    match source {
        LiveManagerVoiceCallSource::WebUi {
            workspace_id,
            project_id,
            task_id,
            session_id,
            ..
        } => ContextFocus {
            workspace_id: workspace_id.clone(),
            project_id: project_id.clone(),
            task_id: task_id.clone(),
            session_id: session_id.clone(),
        },
        _ => ContextFocus::default(),
    }
}

fn surface_resources(
    source: &LiveManagerVoiceCallSource,
    consent: &LiveManagerVoiceConsentPolicy,
    captured_at: &str,
) -> Vec<ContextSnapshotResource> {
    match source {
        LiveManagerVoiceCallSource::WebUi {
            route,
            selected_text_summary,
            focused_artifact_uri,
            ..
        } => vec![context_resource(ContextResourceInput {
            kind: "surface",
            resource_uri: format!("ah://webui/routes{}", route_resource_path(route)),
            summary: selected_text_summary
                .clone()
                .unwrap_or_else(|| "Current WebUI route context".to_string()),
            source: "webui",
            collected_via: focused_artifact_uri.as_deref().unwrap_or("request-metadata"),
            captured_at,
            redacted: false,
            redaction_reason: None,
            update_permission: Some("read-only".to_string()),
        })],
        LiveManagerVoiceCallSource::DesktopPushToTalk {
            app_name,
            window_title,
            screen_context_summary,
        }
        | LiveManagerVoiceCallSource::DesktopHoldToTalk {
            app_name,
            window_title,
            screen_context_summary,
        } => vec![desktop_resource(
            app_name,
            window_title,
            screen_context_summary,
            consent,
            captured_at,
        )],
        LiveManagerVoiceCallSource::AlwaysOnLeaderWake {
            app_name,
            window_title,
            screen_context_summary,
            ..
        } => vec![desktop_resource(
            app_name,
            window_title,
            screen_context_summary,
            consent,
            captured_at,
        )],
        _ => Vec::new(),
    }
}

fn channel_resources(
    source: &LiveManagerVoiceCallSource,
    consent: &LiveManagerVoiceConsentPolicy,
    captured_at: &str,
) -> Vec<ContextSnapshotResource> {
    match source {
        LiveManagerVoiceCallSource::Telegram {
            chat_id,
            thread_id,
            recent_thread_summary,
            ..
        } => {
            let redacted = !consent.scope.use_screen_or_channel_context;
            vec![context_resource(ContextResourceInput {
                kind: "channel",
                resource_uri: format!(
                    "ah://channels/telegram/{}/threads/{}",
                    chat_id,
                    thread_id.as_deref().unwrap_or("default")
                ),
                summary: recent_thread_summary
                    .clone()
                    .unwrap_or_else(|| "Telegram origin metadata".to_string()),
                source: "telegram",
                collected_via: "channel-adapter",
                captured_at,
                redacted,
                redaction_reason: redacted
                    .then(|| "channel history consent not granted".to_string()),
                update_permission: Some("read-only".to_string()),
            })]
        }
        _ => Vec::new(),
    }
}

fn desktop_resource(
    app_name: &Option<String>,
    window_title: &Option<String>,
    screen_context_summary: &Option<String>,
    consent: &LiveManagerVoiceConsentPolicy,
    captured_at: &str,
) -> ContextSnapshotResource {
    let redacted = !consent.scope.use_screen_or_channel_context;
    context_resource(ContextResourceInput {
        kind: "surface",
        resource_uri: format!(
            "ah://desktop/windows/{}",
            app_name.as_deref().unwrap_or("unknown")
        ),
        summary: screen_context_summary
            .clone()
            .or_else(|| window_title.clone())
            .unwrap_or_else(|| "Desktop window metadata".to_string()),
        source: "desktop",
        collected_via: "start-call-metadata",
        captured_at,
        redacted,
        redaction_reason: redacted.then(|| "screen/window consent not granted".to_string()),
        update_permission: Some("read-only".to_string()),
    })
}

fn context_file_resource(
    task_id: &str,
    file: &ContextFile,
    captured_at: &str,
) -> ContextSnapshotResource {
    context_resource(ContextResourceInput {
        kind: "context-file",
        resource_uri: format!("ah://tasks/{task_id}/context-files/{}", file.name),
        summary: if file.purpose.is_empty() {
            format!("Context file {}", file.name)
        } else {
            file.purpose.clone()
        },
        source: "memory",
        collected_via: "context-file-registry",
        captured_at,
        redacted: false,
        redaction_reason: None,
        update_permission: Some(if file.editable {
            if file.append_only {
                "append".to_string()
            } else {
                "write".to_string()
            }
        } else {
            "read-only".to_string()
        }),
    })
}

fn context_resource(input: ContextResourceInput<'_>) -> ContextSnapshotResource {
    ContextSnapshotResource {
        kind: input.kind.to_string(),
        resource_uri: bounded_resource_uri(input.resource_uri),
        summary: bounded_summary(input.summary),
        provenance: ContextSnapshotProvenance {
            source: input.source.to_string(),
            collected_via: input.collected_via.to_string(),
        },
        freshness: freshness(input.captured_at),
        redaction: redaction(input.redacted, input.redaction_reason),
        update_permission: input.update_permission,
    }
}

fn freshness(captured_at: &str) -> ContextSnapshotFreshness {
    ContextSnapshotFreshness {
        captured_at: captured_at.to_string(),
        stale: false,
    }
}

fn redaction(redacted: bool, reason: Option<String>) -> ContextSnapshotRedaction {
    ContextSnapshotRedaction { redacted, reason }
}

fn route_resource_path(route: &str) -> String {
    if route.starts_with('/') {
        route.to_string()
    } else {
        format!("/{route}")
    }
}

async fn tts_backends_response() -> ServerResult<VoiceTtsBackendsResponse> {
    let (config, config_source) = load_tts_voice_config().await?;
    let registry = VoiceBackendRegistry::tts_from_config(&config)
        .map_err(|err| ServerError::NotImplemented(err.to_string()))?;
    let mut engines = Vec::new();

    for backend in registry.tts_backends() {
        let capabilities = backend.capabilities();
        let (availability, reason) = tts_availability_response(&backend.availability());
        let voices = backend
            .voices()
            .into_iter()
            .map(|voice| {
                let voice_id = voice.voice_id.unwrap_or(voice.name);
                let (availability, reason) = tts_availability_response(&voice.availability);
                VoiceTtsVoiceResponse {
                    label: voice_label(&voice_id),
                    id: voice_id,
                    language: voice.language,
                    availability,
                    reason,
                }
            })
            .collect();

        engines.push(VoiceTtsEngineResponse {
            id: capabilities.backend_id.clone(),
            label: backend_label(&capabilities.backend_id),
            availability,
            reason,
            requires_model: capabilities.requires_model,
            deterministic: capabilities.deterministic,
            voices,
        });
    }

    let default_tts_engine_id = config
        .pipeline
        .default_tts
        .filter(|default_id| engines.iter().any(|engine| engine.id == *default_id));

    Ok(VoiceTtsBackendsResponse {
        config_source,
        default_tts_engine_id,
        engines,
    })
}

async fn tts_preview_response(
    request: VoiceTtsPreviewRequest,
) -> ServerResult<VoiceTtsPreviewResponse> {
    let backend_id = request.backend_id.trim();
    if backend_id.is_empty() {
        return Err(ServerError::BadRequest(
            "voice TTS preview requires backendId".to_string(),
        ));
    }
    let sample_rate_hz = request.sample_rate_hz;
    if let Some(sample_rate_hz) = sample_rate_hz {
        if !(MIN_TTS_PREVIEW_SAMPLE_RATE_HZ..=MAX_TTS_PREVIEW_SAMPLE_RATE_HZ)
            .contains(&sample_rate_hz)
        {
            return Err(ServerError::BadRequest(format!(
                "voice TTS preview sampleRateHz must be between {MIN_TTS_PREVIEW_SAMPLE_RATE_HZ} and {MAX_TTS_PREVIEW_SAMPLE_RATE_HZ}"
            )));
        }
    }

    let text = bounded_tts_preview_text(request.text.as_deref())?;
    let adapted = request.apply_content_adaptation;
    let synthesis_text = if adapted {
        adapt_tts_content(&text).text
    } else {
        text.clone()
    };
    let (config, _) = load_tts_voice_config().await?;
    let registry = VoiceBackendRegistry::tts_from_config(&config)
        .map_err(|err| ServerError::NotImplemented(err.to_string()))?;
    let backend = registry.tts(backend_id).ok_or_else(|| {
        ServerError::NotFound(format!("TTS backend '{backend_id}' is not configured"))
    })?;

    ensure_tts_available("backend", backend.id(), backend.availability())?;
    let voice_id = selected_tts_voice_id(backend.voices(), request.voice_id.as_deref())?;
    let output = backend
        .synthesize(
            &synthesis_text,
            TtsOptions {
                voice: Some(voice_id.clone()),
                sample_rate_hz,
            },
        )
        .await
        .map_err(voice_pipeline_error)?;
    if output.format != AudioFormat::Wav {
        return Err(ServerError::NotImplemented(format!(
            "TTS backend '{}' returned unsupported preview audio format {:?}",
            output.backend_id, output.format
        )));
    }
    let audio_blake3 = blake3::hash(&output.data).to_hex().to_string();
    Ok(VoiceTtsPreviewResponse {
        audio_base64: B64.encode(&output.data),
        content_type: "audio/wav".to_string(),
        backend_id: output.backend_id,
        voice_id,
        audio_bytes: output.data.len(),
        sample_rate_hz: output.sample_rate_hz,
        duration_ms: output.duration_ms,
        audio_blake3,
        text: synthesis_text,
        adapted,
    })
}

fn bounded_tts_preview_text(text: Option<&str>) -> ServerResult<String> {
    let text = text
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .unwrap_or(DEFAULT_TTS_PREVIEW_TEXT);
    let char_count = text.chars().count();
    if char_count > MAX_TTS_PREVIEW_TEXT_CHARS {
        return Err(ServerError::PayloadTooLarge(format!(
            "voice TTS preview text must be at most {MAX_TTS_PREVIEW_TEXT_CHARS} characters"
        )));
    }
    Ok(text.to_string())
}

fn selected_tts_voice_id(
    voices: Vec<ah_voice::TtsVoiceInfo>,
    requested_voice_id: Option<&str>,
) -> ServerResult<String> {
    let requested_voice_id = requested_voice_id.map(str::trim).filter(|id| !id.is_empty());
    let selected = if let Some(requested_voice_id) = requested_voice_id {
        voices
            .into_iter()
            .find(|voice| voice.voice_id.as_deref().unwrap_or(&voice.name) == requested_voice_id)
            .ok_or_else(|| {
                ServerError::NotFound(format!(
                    "TTS voice '{requested_voice_id}' is not configured"
                ))
            })?
    } else {
        voices
            .into_iter()
            .find(|voice| voice.availability.is_available())
            .ok_or_else(|| {
                ServerError::BadRequest(
                    "TTS backend does not expose an available voice".to_string(),
                )
            })?
    };
    let voice_id = selected.voice_id.clone().unwrap_or_else(|| selected.name.clone());
    ensure_tts_available("voice", &voice_id, selected.availability)?;
    Ok(voice_id)
}

fn ensure_tts_available(
    kind: &str,
    id: &str,
    availability: BackendAvailability,
) -> ServerResult<()> {
    match availability {
        BackendAvailability::Available => Ok(()),
        BackendAvailability::Unavailable { reason } => Err(ServerError::BadRequest(format!(
            "TTS {kind} '{id}' is unavailable: {reason}"
        ))),
    }
}

fn default_true() -> bool {
    true
}

async fn load_tts_voice_config() -> ServerResult<(ah_voice::VoiceConfig, String)> {
    let Some(config_path) = std::env::var_os(VOICE_REST_CONFIG_ENV).map(std::path::PathBuf::from)
    else {
        return Ok((
            ah_voice::VoiceConfig::fixture_defaults(),
            "fixture-default".to_string(),
        ));
    };
    let config_text = tokio::fs::read_to_string(&config_path)
        .await
        .map_err(|err| ServerError::BadRequest(format!("failed to read voice config: {err}")))?;
    let config = ah_voice::VoiceConfig::from_toml_str(&config_text)
        .map_err(|err| ServerError::BadRequest(format!("invalid voice config: {err}")))?;
    Ok((config, format!("env:{VOICE_REST_CONFIG_ENV}")))
}

fn tts_availability_response(
    availability: &ah_voice::BackendAvailability,
) -> (VoiceTtsAvailabilityResponse, Option<String>) {
    match availability {
        ah_voice::BackendAvailability::Available => (VoiceTtsAvailabilityResponse::Available, None),
        ah_voice::BackendAvailability::Unavailable { reason } => (
            VoiceTtsAvailabilityResponse::Unavailable,
            Some(reason.clone()),
        ),
    }
}

fn backend_label(backend_id: &str) -> String {
    match backend_id {
        "fixture-tts" => "Fixture TTS".to_string(),
        "system-tts" => "System TTS".to_string(),
        "piper" => "Piper".to_string(),
        "sherpa-onnx-tts" => "Sherpa ONNX TTS".to_string(),
        "kokoro" => "Kokoro".to_string(),
        "kitten" => "Kitten".to_string(),
        other => title_label(other),
    }
}

fn voice_label(voice_id: &str) -> String {
    title_label(voice_id)
}

fn title_label(id: &str) -> String {
    id.split(['-', '_'])
        .filter(|part| !part.is_empty())
        .map(|part| match part {
            "tts" => "TTS".to_string(),
            "onnx" => "ONNX".to_string(),
            "af" => "AF".to_string(),
            other => {
                let mut chars = other.chars();
                match chars.next() {
                    Some(first) => {
                        first.to_uppercase().collect::<String>() + &chars.as_str().to_lowercase()
                    }
                    None => String::new(),
                }
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

async fn build_voice_call_pipeline() -> ServerResult<(
    BackendVoicePipeline,
    std::sync::Arc<dyn ah_voice::VadBackend>,
)> {
    let Some(config_path) = std::env::var_os(VOICE_REST_CONFIG_ENV).map(std::path::PathBuf::from)
    else {
        return Err(ServerError::NotImplemented(format!(
            "persistent voice calls require {VOICE_REST_CONFIG_ENV} with configured ASR, TTS, and VAD backends"
        )));
    };
    let config_text = tokio::fs::read_to_string(&config_path)
        .await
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
    system_prompt: Option<String>,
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
            .unwrap_or_else(|| ah_domain_types::model_defaults::provider_model("anthropic")),
        system_prompt,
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
    system_prompt: Option<String>,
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
                "system": self.system_prompt,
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
            reason: voice_call_end_reason_label(event.reason).to_string(),
            completed_turns: event.completed_turns,
        },
    }
}

fn voice_call_reconnect_response(
    snapshot: VoiceCallBridgeSnapshot,
    events: Vec<VoiceCallEvent>,
) -> VoiceCallReconnectResponse {
    VoiceCallReconnectResponse {
        call_id: snapshot.state.call_id,
        next_sequence: snapshot.state.next_sequence,
        completed_turns: snapshot.state.completed_turns,
        closed: snapshot.state.closed,
        terminal_reason: snapshot
            .state
            .terminal_reason
            .map(voice_call_end_reason_label)
            .map(str::to_string),
        idle_timeout_ms: snapshot.idle_timeout_ms,
        max_duration_ms: snapshot.max_duration_ms,
        idle_elapsed_ms: snapshot.idle_elapsed_ms,
        duration_elapsed_ms: snapshot.duration_elapsed_ms,
        events: events.into_iter().map(voice_call_event_response).collect(),
    }
}

fn voice_call_end_reason_label(reason: VoiceCallEndReason) -> &'static str {
    match reason {
        VoiceCallEndReason::ClientClosed => "clientClosed",
        VoiceCallEndReason::UserRequested => "userRequested",
        VoiceCallEndReason::AgentCompleted => "agentCompleted",
        VoiceCallEndReason::IdleTimeout => "idleTimeout",
        VoiceCallEndReason::MaxDuration => "maxDuration",
        VoiceCallEndReason::TransportReconnectFailed => "transportReconnectFailed",
        VoiceCallEndReason::TransportLost => "transportLost",
    }
}

fn voice_call_timeout_policy(
    request: &VoiceCallStartRequest,
) -> ServerResult<VoiceCallTimeoutPolicy> {
    let idle_timeout_ms = request.idle_timeout_ms.unwrap_or(DEFAULT_CALL_IDLE_TIMEOUT_MS);
    let max_duration_ms = request.max_duration_ms.unwrap_or(DEFAULT_CALL_MAX_DURATION_MS);
    if idle_timeout_ms == 0 {
        return Err(ServerError::BadRequest(
            "idleTimeoutMs must be greater than zero".to_string(),
        ));
    }
    if max_duration_ms == 0 {
        return Err(ServerError::BadRequest(
            "maxDurationMs must be greater than zero".to_string(),
        ));
    }
    Ok(VoiceCallTimeoutPolicy {
        idle_timeout_ms,
        max_duration_ms,
    })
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

fn live_voice_source_label(source: &LiveManagerVoiceCallSource) -> &str {
    match source {
        LiveManagerVoiceCallSource::WebUi { .. } => "webUi",
        LiveManagerVoiceCallSource::Telegram { .. } => "telegram",
        LiveManagerVoiceCallSource::DesktopPushToTalk { .. } => "desktopPushToTalk",
        LiveManagerVoiceCallSource::DesktopHoldToTalk { .. } => "desktopHoldToTalk",
        LiveManagerVoiceCallSource::AlwaysOnLeaderWake { .. } => "alwaysOn",
        LiveManagerVoiceCallSource::WebRtcBridge { .. } => "webRtcBridge",
        LiveManagerVoiceCallSource::Other { label } => label.as_str(),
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

pub(crate) fn is_wav_content_type(content_type: &str) -> bool {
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
    org_id: &str,
    stream_id: &str,
    chunk: AlwaysOnChunk,
) -> ServerResult<AlwaysOnChunkResponse> {
    validate_audio_size(&chunk.audio)?;
    let (samples, sample_rate) = decode_non_empty_wav(&chunk.audio)?;
    let audio_hash = blake3::hash(&chunk.audio).to_hex().to_string();
    let audio_bytes = chunk.audio.len();
    let result = state
        .voice_always_on
        .with_session_for_tenant(org_id, stream_id, |session| {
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
        "AgentHarborFS".to_string(),
        "Agent Harbor".to_string(),
        "Neovim".to_string(),
        "Emacs".to_string(),
        "VS Code".to_string(),
        "feedback".to_string(),
    ]);
    corrector.add_correction("agent office", "AgentHarborFS");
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
    fn always_on_vad_closes_after_silence() {
        let mut session = VoiceAlwaysOnSession {
            stream_id: "stream".to_string(),
            org_id: ah_local_db::DEFAULT_TENANT_ID.to_string(),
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
    #[serial_test::parallel(env)]
    async fn transcribe_rejects_non_wav_bytes() {
        let err = transcribe_audio_bytes(b"not wav").await.expect_err("invalid wav should fail");
        assert!(matches!(err, ServerError::BadRequest(_)));
    }
}
