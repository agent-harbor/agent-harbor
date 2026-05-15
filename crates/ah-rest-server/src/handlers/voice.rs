// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Voice transcription endpoints for editor integrations.

use ah_voice::{AudioRecorder, DomainErrorCorrector, TranscriptionProvider, VoiceError};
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
const MAX_STREAM_SEGMENT_SAMPLES: usize = 16_000 * 60;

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
    let snapshot = state
        .voice_always_on
        .insert(VoiceAlwaysOnOptions {
            threshold,
            silence_ms,
        })
        .await
        .map_err(ServerError::BadRequest)?;
    Ok(Json(AlwaysOnStartResponse {
        stream_id: snapshot.stream_id,
        threshold: snapshot.threshold,
        silence_ms: snapshot.silence_ms,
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
        open_segment: session.in_voice,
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
    let segments = deterministic_segments(&samples);

    Ok(TranscriptionResponse {
        transcript,
        corrected_transcript,
        audio_bytes: wav_data.len(),
        sample_rate,
        audio_blake3: blake3::hash(wav_data).to_hex().to_string(),
        segments,
        vad: VadStatus {
            mode: "always-on-server-segmentation-diagnostic".to_string(),
            implemented: true,
            threshold: 0.02,
            silence_ms: None,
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
            mode: "always-on-server-segmentation".to_string(),
            implemented: true,
            threshold: result.threshold,
            silence_ms: Some(result.silence_ms),
        },
    })
}

struct AppliedVadChunk {
    sequence: u64,
    next_sequence: u64,
    threshold: f32,
    silence_ms: u32,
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
    }
    let expected_sequence = session.next_sequence;
    if let Some(actual_sequence) = sequence {
        if actual_sequence != expected_sequence {
            return Err(ServerError::BadRequest(format!(
                "expected voice chunk sequence {expected_sequence}, got {actual_sequence}"
            )));
        }
    }

    let silence_samples =
        ((sample_rate as u64 * session.options.silence_ms as u64) / 1000).max(1) as usize;
    let mut closed_segments = Vec::new();
    for sample in samples {
        let amplitude = sample.abs();
        let absolute_sample = session.next_sample;
        session.next_sample += 1;
        if amplitude >= session.options.threshold {
            if !session.in_voice {
                session.in_voice = true;
                session.segment_start_sample = absolute_sample;
                session.segment_peak_amplitude = 0.0;
                session.segment_samples.clear();
            }
            push_segment_sample(session, *sample)?;
            session.trailing_silence_samples = 0;
            session.segment_peak_amplitude = session.segment_peak_amplitude.max(amplitude);
        } else if session.in_voice {
            push_segment_sample(session, *sample)?;
            session.trailing_silence_samples += 1;
            if session.trailing_silence_samples >= silence_samples {
                let end_sample =
                    session.next_sample.saturating_sub(session.trailing_silence_samples);
                closed_segments.push(close_segment(session, sample_rate, end_sample)?);
                session.closed_segments += 1;
                session.in_voice = false;
                session.trailing_silence_samples = 0;
                session.segment_peak_amplitude = 0.0;
                session.segment_samples.clear();
            }
        }
    }

    if last && session.in_voice {
        let end_sample = session.next_sample.saturating_sub(session.trailing_silence_samples);
        closed_segments.push(close_segment(session, sample_rate, end_sample)?);
        session.closed_segments += 1;
        session.in_voice = false;
        session.trailing_silence_samples = 0;
        session.segment_peak_amplitude = 0.0;
        session.segment_samples.clear();
    }

    session.next_sequence += 1;
    Ok(AppliedVadChunk {
        sequence: expected_sequence,
        next_sequence: session.next_sequence,
        threshold: session.options.threshold,
        silence_ms: session.options.silence_ms,
        open_segment: session.in_voice,
        closed_segments,
    })
}

fn push_segment_sample(session: &mut VoiceAlwaysOnSession, sample: f32) -> ServerResult<()> {
    if session.segment_samples.len() >= MAX_STREAM_SEGMENT_SAMPLES {
        return Err(ServerError::PayloadTooLarge(format!(
            "voice stream segment exceeded {MAX_STREAM_SEGMENT_SAMPLES} samples without closing"
        )));
    }
    session.segment_samples.push(sample);
    Ok(())
}

fn close_segment(
    session: &mut VoiceAlwaysOnSession,
    sample_rate: u32,
    end_sample: usize,
) -> ServerResult<ClosedVoiceSegment> {
    let voice_samples =
        session.segment_samples.len().saturating_sub(session.trailing_silence_samples);
    let wav_audio =
        AudioRecorder::encode_wav(&session.segment_samples[..voice_samples], sample_rate).map_err(
            |err| ServerError::BadRequest(format!("failed to encode VAD segment WAV: {err}")),
        )?;
    Ok(ClosedVoiceSegment {
        segment: VoiceSegment {
            start_sample: session.segment_start_sample,
            end_sample,
            peak_amplitude: session.segment_peak_amplitude,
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

fn deterministic_segments(samples: &[f32]) -> Vec<VoiceSegment> {
    let threshold = 0.02_f32;
    let mut segments = Vec::new();
    let mut start: Option<usize> = None;
    let mut peak = 0.0_f32;

    for (index, sample) in samples.iter().enumerate() {
        let amplitude = sample.abs();
        if amplitude >= threshold {
            if start.is_none() {
                start = Some(index);
                peak = 0.0;
            }
            peak = peak.max(amplitude);
        } else if let Some(start_sample) = start.take() {
            segments.push(VoiceSegment {
                start_sample,
                end_sample: index,
                peak_amplitude: peak,
            });
        }
    }

    if let Some(start_sample) = start {
        segments.push(VoiceSegment {
            start_sample,
            end_sample: samples.len(),
            peak_amplitude: peak,
        });
    }

    segments
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deterministic_segments_split_on_silence() {
        let samples = [0.0, 0.04, 0.08, 0.0, 0.0, -0.03, 0.0];
        let segments = deterministic_segments(&samples);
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
            },
            sample_rate: None,
            next_sample: 0,
            next_sequence: 0,
            in_voice: false,
            segment_start_sample: 0,
            segment_peak_amplitude: 0.0,
            trailing_silence_samples: 0,
            closed_segments: 0,
            segment_samples: Vec::new(),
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
