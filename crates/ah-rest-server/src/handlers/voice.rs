// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Voice transcription endpoints for editor integrations.

use ah_voice::{
    AudioRecorder, DomainErrorCorrector, ThresholdVadBackend, TranscriptionProvider, VadBackend,
    VoiceError,
    backend::{VadOptions, VadStreamChunk},
};
use axum::{
    Json,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, header},
};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use serde::{Deserialize, Serialize};

use crate::error::{ServerError, ServerResult};
use crate::state::{AppState, VoiceAlwaysOnOptions, VoiceAlwaysOnSession};

const FIXTURE_TRANSCRIPT_ENV: &str = "AH_VOICE_TRANSCRIPTION_FIXTURE_TEXT";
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

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TranscriptionResponse {
    pub transcript: String,
    pub corrected_transcript: String,
    pub audio_bytes: usize,
    pub sample_rate: u32,
    pub audio_blake3: String,
    pub segments: Vec<VoiceSegment>,
    pub vad: VadStatus,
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
    transcribe_audio_bytes(body.as_ref()).map(Json)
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
    transcribe_audio_bytes(&audio).map(Json)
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

fn transcribe_audio_bytes(wav_data: &[u8]) -> ServerResult<TranscriptionResponse> {
    validate_audio_size(wav_data)?;
    let (samples, sample_rate) = decode_non_empty_wav(wav_data)?;

    let provider = EnvFixtureProvider;
    let transcript = provider
        .transcribe(wav_data)
        .map_err(|err| ServerError::NotImplemented(err.to_string()))?;
    let corrector = default_corrector();
    let corrected_transcript = corrector.correct(&transcript);
    let segments = deterministic_segments(&samples, sample_rate)?;

    Ok(TranscriptionResponse {
        transcript,
        corrected_transcript,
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
    })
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
        transcriptions.push(transcribe_audio_bytes(&segment.wav_audio)?);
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

    #[test]
    fn transcribe_rejects_non_wav_bytes() {
        let err = transcribe_audio_bytes(b"not wav").expect_err("invalid wav should fail");
        assert!(matches!(err, ServerError::BadRequest(_)));
    }
}
