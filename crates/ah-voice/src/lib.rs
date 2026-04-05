// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Voice processing for Agent Harbor.
//!
//! Provides audio recording, transcription, and domain error correction.
//! See `specs/Public/Voice-Channel.md` for the full specification.

pub mod correction;
pub mod model_manager;
pub mod recorder;
pub mod transcription;
#[cfg(feature = "local-whisper")]
pub mod whisper_local;

pub use correction::DomainErrorCorrector;
pub use recorder::AudioRecorder;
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
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
}

pub type Result<T> = std::result::Result<T, VoiceError>;
