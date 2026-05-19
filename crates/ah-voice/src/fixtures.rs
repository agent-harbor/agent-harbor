// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Deterministic fixture voice backends for tests and local contract checks.

use crate::Result;
use crate::backend::{
    AsrBackend, AsrCapabilities, AsrOptions, AsrStream, AsrStreamEvent, AsrStreamOptions,
    AsrStreamTranscriptEvent, AudioFormat, AudioInput, AudioOutput, StreamingAsrBackend,
    TtsBackend, TtsCapabilities, TtsOptions, VadBackend, VadCapabilities, VadOptions, VadResult,
    VadStream,
};
use crate::recorder::AudioRecorder;
use crate::transcript::{Transcript, TranscriptSegment, TranscriptTiming};
use crate::vad::ThresholdVadBackend;
use async_trait::async_trait;
use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex},
};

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
    queued_transcripts: Arc<Mutex<VecDeque<Transcript>>>,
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
            queued_transcripts: Arc::new(Mutex::new(VecDeque::new())),
        }
    }

    /// Create a fixture ASR backend that returns configured transcripts in order
    /// before falling back to the final transcript.
    pub fn with_transcript_sequence(transcripts: impl IntoIterator<Item = String>) -> Self {
        let mut transcripts = transcripts.into_iter().collect::<Vec<_>>();
        let default = transcripts
            .last()
            .cloned()
            .unwrap_or_else(|| DEFAULT_FIXTURE_TRANSCRIPT.to_string());
        let queued = transcripts
            .drain(..)
            .map(|text| fixture_transcript(FIXTURE_ASR_ID, text, None))
            .collect();
        Self {
            id: FIXTURE_ASR_ID.to_string(),
            default: fixture_transcript(FIXTURE_ASR_ID, default, None),
            transcripts: HashMap::new(),
            queued_transcripts: Arc::new(Mutex::new(queued)),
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
            .or_else(|| {
                self.queued_transcripts
                    .lock()
                    .expect("fixture ASR transcript queue lock")
                    .pop_front()
            })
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
            next_sequence: 0,
            next_event_index: 0,
            cancelled: false,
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
    next_sequence: u64,
    next_event_index: u64,
    cancelled: bool,
}

#[async_trait]
impl AsrStream for FixtureAsrStream {
    async fn push_audio(&mut self, input: AudioInput) -> Result<Vec<AsrStreamEvent>> {
        if self.cancelled {
            return Err(crate::VoiceError::Transcription(
                "streaming ASR stream was cancelled".to_string(),
            ));
        }
        if self.options.max_buffered_chunks == 0
            || input.data.len() > self.options.max_buffered_audio_bytes
        {
            return Err(crate::VoiceError::Recording(format!(
                "streaming ASR backpressure: audio chunk is {} bytes, bounded buffer allows {} bytes",
                input.data.len(),
                self.options.max_buffered_audio_bytes
            )));
        }
        let sequence = self.next_sequence;
        self.next_sequence += 1;
        let transcript = self.backend.transcript_for(
            &input,
            &AsrOptions {
                language: self.options.language.clone(),
                prompt: self.options.prompt.clone(),
            },
        );
        self.last_input = Some(input);
        let event = AsrStreamTranscriptEvent {
            sequence,
            event_index: self.next_event_index,
            transcript,
        };
        self.next_event_index += 1;
        Ok(vec![AsrStreamEvent::Partial(event)])
    }

    async fn finish(&mut self) -> Result<Vec<AsrStreamEvent>> {
        if self.cancelled {
            return Err(crate::VoiceError::Transcription(
                "streaming ASR stream was cancelled".to_string(),
            ));
        }
        let input = self.last_input.clone().unwrap_or_else(|| AudioInput::wav(Vec::new()));
        let transcript = self.backend.transcript_for(
            &input,
            &AsrOptions {
                language: self.options.language.clone(),
                prompt: self.options.prompt.clone(),
            },
        );
        let sequence = self.next_sequence.saturating_sub(1);
        let event = AsrStreamTranscriptEvent {
            sequence,
            event_index: self.next_event_index,
            transcript,
        };
        self.next_event_index += 1;
        Ok(vec![AsrStreamEvent::Final(event)])
    }

    async fn cancel(&mut self) -> Result<()> {
        self.last_input = None;
        self.cancelled = true;
        Ok(())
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
            streaming: true,
            segment_timestamps: true,
            confidence: true,
            requires_model: false,
            deterministic: true,
        }
    }

    async fn detect(&self, input: AudioInput, options: VadOptions) -> Result<VadResult> {
        ThresholdVadBackend::with_id(self.id.clone()).detect(input, options).await
    }

    fn start_stream(&self, sample_rate_hz: u32, options: VadOptions) -> Result<Box<dyn VadStream>> {
        ThresholdVadBackend::with_id(self.id.clone()).start_stream(sample_rate_hz, options)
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

fn samples_to_duration_ms(samples: usize, sample_rate_hz: u32) -> u64 {
    if sample_rate_hz == 0 {
        return 0;
    }
    ((samples as u128 * 1_000) / u128::from(sample_rate_hz)) as u64
}
