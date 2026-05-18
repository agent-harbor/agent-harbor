// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Transcription provider abstraction.

use crate::Result;
use crate::transcript::Transcript;

/// Trait for speech-to-text transcription.
///
/// This compatibility trait remains for call sites that still expect a plain
/// `String`. New backend implementations should prefer [`crate::backend::AsrBackend`].
pub trait TranscriptionProvider: Send + Sync {
    /// Stable backend id for structured compatibility results.
    fn backend_id(&self) -> &str {
        "transcription-provider"
    }

    /// Transcribe WAV audio data to text.
    fn transcribe(&self, wav_data: &[u8]) -> Result<String>;

    /// Transcribe WAV audio data to structured transcript data.
    fn transcribe_structured(&self, wav_data: &[u8]) -> Result<Transcript> {
        Ok(Transcript::from_plain_text(
            self.backend_id(),
            self.transcribe(wav_data)?,
        ))
    }
}
