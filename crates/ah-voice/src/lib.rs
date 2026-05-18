// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Voice processing for Agent Harbor.
//!
//! Provides audio recording, transcription, and domain error correction.
//! See `specs/Public/Voice-Channel.md` for the full specification.

pub mod backend;
pub mod channel;
pub mod config;
pub mod correction;
pub mod fixtures;
pub mod model_manager;
pub mod pipeline;
pub mod recorder;
pub mod registry;
pub mod transcript;
pub mod transcription;
#[cfg(feature = "local-whisper")]
pub mod whisper_local;

pub use backend::{
    AsrBackend, AsrCapabilities, AudioFormat, AudioInput, AudioOutput, StreamingAsrBackend,
    TtsBackend, TtsCapabilities, VadBackend, VadCapabilities, VoicePipeline,
};
pub use config::VoiceConfig;
pub use correction::DomainErrorCorrector;
pub use fixtures::{FixtureAsrBackend, FixtureTtsBackend, FixtureVadBackend};
pub use recorder::AudioRecorder;
pub use registry::VoiceBackendRegistry;
pub use transcript::{Transcript, TranscriptSegment, TranscriptTiming};
pub use transcription::TranscriptionProvider;

/// Errors from the voice processing pipeline.
#[derive(Debug, thiserror::Error)]
pub enum VoiceError {
    #[error("Audio recording error: {0}")]
    Recording(String),
    #[error("Transcription error: {0}")]
    Transcription(String),
    #[error("Model error: {0}")]
    Model(String),
    #[error("Configuration error: {0}")]
    Config(String),
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
}

pub type Result<T> = std::result::Result<T, VoiceError>;

/// Create a DomainErrorCorrector populated from a SemanticIndex's vocabulary.
#[cfg(feature = "semantic-index")]
pub async fn corrector_from_index(
    index: &impl ah_semantic_index::SemanticIndex,
) -> Result<DomainErrorCorrector> {
    let vocab = index
        .vocabulary()
        .await
        .map_err(|e| VoiceError::Transcription(format!("Failed to load vocabulary: {e}")))?;
    Ok(DomainErrorCorrector::new(vocab))
}
