// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Transcription provider abstraction.

use crate::Result;

/// Trait for speech-to-text transcription.
pub trait TranscriptionProvider: Send + Sync {
    /// Transcribe WAV audio data to text.
    fn transcribe(&self, wav_data: &[u8]) -> Result<String>;
}
