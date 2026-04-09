// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Local Whisper transcription via whisper-rs (whisper.cpp bindings).

use crate::recorder::AudioRecorder;
use crate::transcription::TranscriptionProvider;
use crate::{Result, VoiceError};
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
    fn transcribe(&self, wav_data: &[u8]) -> Result<String> {
        // Decode WAV to f32 samples
        let (samples, _sample_rate) = AudioRecorder::decode_wav(wav_data)?;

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
        for i in 0..num_segments {
            if let Some(segment) = state.get_segment(i) {
                match segment.to_str() {
                    Ok(s) => text.push_str(s),
                    Err(e) => {
                        tracing::warn!(segment = i, error = %e, "Skipping segment with invalid text");
                    }
                }
            }
        }

        debug!(text_len = text.len(), "Transcription complete");
        Ok(text.trim().to_string())
    }
}
