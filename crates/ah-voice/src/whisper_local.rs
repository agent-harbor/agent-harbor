// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Local Whisper transcription via whisper-rs (whisper.cpp bindings).

use crate::recorder::AudioRecorder;
use crate::transcript::{Transcript, TranscriptSegment, TranscriptTiming};
use crate::transcription::TranscriptionProvider;
use crate::{Result, VoiceError};
use std::time::Instant;
use tracing::debug;

/// Local Whisper transcription provider.
pub struct WhisperLocalProvider {
    ctx: whisper_rs::WhisperContext,
}

impl WhisperLocalProvider {
    /// Create a provider from a model file path.
    pub fn new(model_path: &std::path::Path) -> Result<Self> {
        let ctx = whisper_rs::WhisperContext::new_with_params(
            model_path,
            whisper_rs::WhisperContextParameters::default(),
        )
        .map_err(|e| VoiceError::Model(format!("Failed to load Whisper model: {e}")))?;

        Ok(Self { ctx })
    }
}

impl TranscriptionProvider for WhisperLocalProvider {
    fn backend_id(&self) -> &str {
        "whisper-local"
    }

    fn transcribe(&self, wav_data: &[u8]) -> Result<String> {
        Ok(self.transcribe_structured(wav_data)?.text)
    }

    fn transcribe_structured(&self, wav_data: &[u8]) -> Result<Transcript> {
        let started_at = Instant::now();
        // Decode WAV to f32 samples
        let (samples, sample_rate) = AudioRecorder::decode_wav(wav_data)?;

        debug!(samples = samples.len(), "Transcribing audio");

        let mut state = self.ctx.create_state().map_err(|e| {
            VoiceError::Transcription(format!("Failed to create Whisper state: {e}"))
        })?;

        let mut params =
            whisper_rs::FullParams::new(whisper_rs::SamplingStrategy::Greedy { best_of: 1 });
        params.set_language(Some("en"));
        params.set_print_special(false);
        params.set_print_progress(false);
        params.set_print_realtime(false);
        params.set_print_timestamps(false);

        state
            .full(params, &samples)
            .map_err(|e| VoiceError::Transcription(format!("Whisper inference failed: {e}")))?;

        let num_segments = state.full_n_segments();

        let mut text = String::new();
        let mut segments = Vec::new();
        for i in 0..num_segments {
            if let Some(segment) = state.get_segment(i) {
                match segment.to_str() {
                    Ok(s) => {
                        text.push_str(s.as_ref());
                        segments.push(TranscriptSegment {
                            text: s.trim().to_string(),
                            start_ms: centiseconds_to_millis(segment.start_timestamp()),
                            end_ms: centiseconds_to_millis(segment.end_timestamp()),
                            language: Some("en".to_string()),
                            confidence: None,
                        });
                    }
                    Err(e) => {
                        tracing::warn!(segment = i, error = %e, "Skipping segment with invalid text");
                    }
                }
            }
        }

        let text = text.trim().to_string();
        debug!(text_len = text.len(), "Transcription complete");
        Ok(Transcript {
            text,
            segments,
            language: Some("en".to_string()),
            confidence: None,
            timing: TranscriptTiming {
                audio_duration_ms: audio_duration_ms(samples.len(), sample_rate),
                processing_duration_ms: Some(started_at.elapsed().as_millis() as u64),
            },
            backend_id: self.backend_id().to_string(),
        })
    }
}

fn centiseconds_to_millis(timestamp: i64) -> Option<u64> {
    u64::try_from(timestamp).ok().map(|value| value * 10)
}

fn audio_duration_ms(sample_count: usize, sample_rate: u32) -> Option<u64> {
    if sample_rate == 0 {
        return None;
    }
    Some(((sample_count as u128 * 1_000) / u128::from(sample_rate)) as u64)
}
