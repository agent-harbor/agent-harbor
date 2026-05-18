// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Deterministic fixture voice backends for tests and local contract checks.

use crate::backend::{
    AsrBackend, AsrCapabilities, AsrOptions, AsrStream, AsrStreamEvent, AsrStreamOptions,
    AudioFormat, AudioInput, AudioOutput, StreamingAsrBackend, TtsBackend, TtsCapabilities,
    TtsOptions, VadBackend, VadCapabilities, VadOptions, VadResult, VadSegment,
};
use crate::recorder::AudioRecorder;
use crate::transcript::{Transcript, TranscriptSegment, TranscriptTiming};
use crate::{Result, VoiceError};
use async_trait::async_trait;
use std::collections::HashMap;
use std::time::Instant;

pub const FIXTURE_ASR_ID: &str = "fixture-asr";
pub const FIXTURE_TTS_ID: &str = "fixture-tts";
pub const FIXTURE_VAD_ID: &str = "fixture-vad";

const DEFAULT_FIXTURE_TRANSCRIPT: &str = "fixture transcript";
const DEFAULT_FIXTURE_VOICE: &str = "fixture-voice";
const DEFAULT_SAMPLE_RATE_HZ: u32 = 16_000;

/// Deterministic ASR backend that returns configured transcripts by fixture id.
#[derive(Debug, Clone)]
pub struct FixtureAsrBackend {
    id: String,
    default: Transcript,
    transcripts: HashMap<String, Transcript>,
}

impl Default for FixtureAsrBackend {
    fn default() -> Self {
        Self::with_default_text(DEFAULT_FIXTURE_TRANSCRIPT)
    }
}

impl FixtureAsrBackend {
    /// Create a fixture ASR backend that returns one default transcript.
    pub fn with_default_text(text: impl Into<String>) -> Self {
        Self {
            id: FIXTURE_ASR_ID.to_string(),
            default: fixture_transcript(FIXTURE_ASR_ID, text.into(), None),
            transcripts: HashMap::new(),
        }
    }

    /// Register a transcript for a named fixture audio input.
    pub fn with_fixture_transcript(
        mut self,
        fixture_id: impl Into<String>,
        text: impl Into<String>,
    ) -> Self {
        self.transcripts.insert(
            fixture_id.into(),
            fixture_transcript(FIXTURE_ASR_ID, text.into(), None),
        );
        self
    }

    fn transcript_for(&self, input: &AudioInput, options: &AsrOptions) -> Transcript {
        let mut transcript = input
            .fixture_id
            .as_ref()
            .and_then(|fixture_id| self.transcripts.get(fixture_id))
            .cloned()
            .unwrap_or_else(|| self.default.clone())
            .with_backend_id(self.id.clone());

        if transcript.language.is_none() {
            transcript.language = options.language.clone().or_else(|| Some("en".to_string()));
        }
        for segment in &mut transcript.segments {
            if segment.language.is_none() {
                segment.language = transcript.language.clone();
            }
        }
        transcript
    }
}

#[async_trait]
impl AsrBackend for FixtureAsrBackend {
    fn id(&self) -> &str {
        &self.id
    }

    fn capabilities(&self) -> AsrCapabilities {
        AsrCapabilities {
            backend_id: self.id.clone(),
            languages: vec!["en".to_string()],
            streaming: true,
            segment_timestamps: true,
            word_timestamps: false,
            confidence: true,
            requires_model: false,
            deterministic: true,
        }
    }

    async fn transcribe(&self, input: AudioInput, options: AsrOptions) -> Result<Transcript> {
        Ok(self.transcript_for(&input, &options))
    }
}

#[async_trait]
impl StreamingAsrBackend for FixtureAsrBackend {
    async fn start_stream(&self, options: AsrStreamOptions) -> Result<Box<dyn AsrStream>> {
        Ok(Box::new(FixtureAsrStream {
            backend: self.clone(),
            options,
            last_input: None,
        }))
    }
}

impl crate::transcription::TranscriptionProvider for FixtureAsrBackend {
    fn backend_id(&self) -> &str {
        &self.id
    }

    fn transcribe(&self, wav_data: &[u8]) -> Result<String> {
        let input = AudioInput::wav(wav_data.to_vec());
        Ok(self.transcript_for(&input, &AsrOptions::default()).text)
    }

    fn transcribe_structured(&self, wav_data: &[u8]) -> Result<Transcript> {
        let input = AudioInput::wav(wav_data.to_vec());
        Ok(self.transcript_for(&input, &AsrOptions::default()))
    }
}

struct FixtureAsrStream {
    backend: FixtureAsrBackend,
    options: AsrStreamOptions,
    last_input: Option<AudioInput>,
}

#[async_trait]
impl AsrStream for FixtureAsrStream {
    async fn push_audio(&mut self, input: AudioInput) -> Result<Vec<AsrStreamEvent>> {
        let transcript = self.backend.transcript_for(
            &input,
            &AsrOptions {
                language: self.options.language.clone(),
                prompt: self.options.prompt.clone(),
            },
        );
        self.last_input = Some(input);
        Ok(vec![AsrStreamEvent::Partial(transcript)])
    }

    async fn finish(&mut self) -> Result<Transcript> {
        let input = self.last_input.clone().unwrap_or_else(|| AudioInput::wav(Vec::new()));
        Ok(self.backend.transcript_for(
            &input,
            &AsrOptions {
                language: self.options.language.clone(),
                prompt: self.options.prompt.clone(),
            },
        ))
    }
}

/// Deterministic TTS backend that emits stable mono 16-bit WAV audio.
#[derive(Debug, Clone)]
pub struct FixtureTtsBackend {
    id: String,
    voices: Vec<String>,
}

impl Default for FixtureTtsBackend {
    fn default() -> Self {
        Self {
            id: FIXTURE_TTS_ID.to_string(),
            voices: vec![DEFAULT_FIXTURE_VOICE.to_string()],
        }
    }
}

#[async_trait]
impl TtsBackend for FixtureTtsBackend {
    fn id(&self) -> &str {
        &self.id
    }

    fn capabilities(&self) -> TtsCapabilities {
        TtsCapabilities {
            backend_id: self.id.clone(),
            voices: self.voices.clone(),
            output_formats: vec![AudioFormat::Wav],
            requires_model: false,
            deterministic: true,
        }
    }

    async fn synthesize(&self, text: &str, options: TtsOptions) -> Result<AudioOutput> {
        let sample_rate_hz = options.sample_rate_hz.unwrap_or(DEFAULT_SAMPLE_RATE_HZ);
        let samples = fixture_samples_for_text(text, sample_rate_hz);
        let duration_ms = samples_to_duration_ms(samples.len(), sample_rate_hz);
        let data = AudioRecorder::encode_wav(&samples, sample_rate_hz)?;
        Ok(AudioOutput {
            data,
            format: AudioFormat::Wav,
            sample_rate_hz,
            channels: 1,
            duration_ms,
            backend_id: self.id.clone(),
        })
    }
}

/// Deterministic VAD backend using a fixed amplitude threshold.
#[derive(Debug, Clone)]
pub struct FixtureVadBackend {
    id: String,
}

impl Default for FixtureVadBackend {
    fn default() -> Self {
        Self {
            id: FIXTURE_VAD_ID.to_string(),
        }
    }
}

#[async_trait]
impl VadBackend for FixtureVadBackend {
    fn id(&self) -> &str {
        &self.id
    }

    fn capabilities(&self) -> VadCapabilities {
        VadCapabilities {
            backend_id: self.id.clone(),
            streaming: false,
            segment_timestamps: true,
            confidence: true,
            requires_model: false,
            deterministic: true,
        }
    }

    async fn detect(&self, input: AudioInput, options: VadOptions) -> Result<VadResult> {
        if input.format != AudioFormat::Wav {
            return Err(VoiceError::Recording(
                "fixture-vad requires WAV audio input".to_string(),
            ));
        }
        let (samples, sample_rate_hz) = AudioRecorder::decode_wav(&input.data)?;
        let audio_duration_ms = samples_to_duration_ms(samples.len(), sample_rate_hz);
        let min_speech_samples = duration_ms_to_samples(options.min_speech_ms, sample_rate_hz);
        let segments = detect_threshold_segments(
            &samples,
            sample_rate_hz,
            options.threshold,
            min_speech_samples,
        );
        Ok(VadResult {
            backend_id: self.id.clone(),
            speech_detected: !segments.is_empty(),
            segments,
            audio_duration_ms,
        })
    }
}

fn fixture_transcript(
    backend_id: impl Into<String>,
    text: String,
    processing_duration_ms: Option<u64>,
) -> Transcript {
    let confidence = Some(1.0);
    let language = Some("en".to_string());
    let segments = if text.is_empty() {
        Vec::new()
    } else {
        vec![TranscriptSegment {
            text: text.clone(),
            start_ms: Some(0),
            end_ms: Some(1_000),
            language: language.clone(),
            confidence,
        }]
    };

    Transcript {
        text,
        segments,
        language,
        confidence,
        timing: TranscriptTiming {
            audio_duration_ms: Some(1_000),
            processing_duration_ms,
        },
        backend_id: backend_id.into(),
    }
}

fn fixture_samples_for_text(text: &str, sample_rate_hz: u32) -> Vec<f32> {
    let char_count = text.chars().count().max(1);
    let samples_per_char = (sample_rate_hz / 50).max(1) as usize;
    let total_samples = char_count.saturating_mul(samples_per_char);
    let mut samples = Vec::with_capacity(total_samples);
    let seed = text.bytes().fold(0u32, |acc, byte| {
        acc.wrapping_mul(31).wrapping_add(u32::from(byte))
    });
    let base_hz = 220.0 + (seed % 120) as f32;

    for index in 0..total_samples {
        let t = index as f32 / sample_rate_hz as f32;
        let sample = (t * base_hz * std::f32::consts::TAU).sin() * 0.25;
        samples.push(sample);
    }
    samples
}

fn detect_threshold_segments(
    samples: &[f32],
    sample_rate_hz: u32,
    threshold: f32,
    min_speech_samples: usize,
) -> Vec<VadSegment> {
    let mut segments = Vec::new();
    let mut active_start: Option<usize> = None;
    let started_at = Instant::now();

    for (index, sample) in samples.iter().enumerate() {
        let is_speech = sample.abs() >= threshold;
        match (active_start, is_speech) {
            (None, true) => active_start = Some(index),
            (Some(start), false) => {
                push_segment_if_long_enough(
                    &mut segments,
                    start,
                    index,
                    sample_rate_hz,
                    min_speech_samples,
                );
                active_start = None;
            }
            _ => {}
        }
    }

    if let Some(start) = active_start {
        push_segment_if_long_enough(
            &mut segments,
            start,
            samples.len(),
            sample_rate_hz,
            min_speech_samples,
        );
    }

    tracing::trace!(
        elapsed_ms = started_at.elapsed().as_millis(),
        segment_count = segments.len(),
        "fixture VAD complete"
    );
    segments
}

fn push_segment_if_long_enough(
    segments: &mut Vec<VadSegment>,
    start_sample: usize,
    end_sample: usize,
    sample_rate_hz: u32,
    min_speech_samples: usize,
) {
    if end_sample.saturating_sub(start_sample) < min_speech_samples {
        return;
    }
    segments.push(VadSegment {
        start_ms: samples_to_duration_ms(start_sample, sample_rate_hz),
        end_ms: samples_to_duration_ms(end_sample, sample_rate_hz),
        confidence: Some(1.0),
    });
}

fn samples_to_duration_ms(samples: usize, sample_rate_hz: u32) -> u64 {
    if sample_rate_hz == 0 {
        return 0;
    }
    ((samples as u128 * 1_000) / u128::from(sample_rate_hz)) as u64
}

fn duration_ms_to_samples(duration_ms: u64, sample_rate_hz: u32) -> usize {
    ((u128::from(duration_ms) * u128::from(sample_rate_hz)) / 1_000) as usize
}
