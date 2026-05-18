// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Privacy controls for local voice artifacts and structured logging.

use crate::artifacts::VoiceArtifactKind;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Retention and redaction policy for locally persisted voice artifacts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct VoicePrivacyConfig {
    /// Persist captured microphone/input audio artifacts.
    pub save_input_audio: bool,
    /// Persist synthesized TTS audio artifacts.
    pub save_tts_audio: bool,
    /// Persist raw transcript text in turn metadata.
    pub save_transcripts: bool,
    /// Delete input/TTS audio artifacts once this many days have elapsed.
    /// `Some(0)` purges matching artifacts immediately.
    pub audio_retention_days: Option<u16>,
    /// Delete turn metadata once this many days have elapsed.
    /// `Some(0)` purges matching artifacts immediately.
    pub transcript_retention_days: Option<u16>,
}

impl Default for VoicePrivacyConfig {
    fn default() -> Self {
        Self {
            save_input_audio: true,
            save_tts_audio: true,
            save_transcripts: true,
            audio_retention_days: None,
            transcript_retention_days: None,
        }
    }
}

/// Structured artifact log event that contains hashes and sizes, not raw
/// transcript or audio payloads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoiceArtifactLogEntry {
    pub kind: VoiceArtifactKind,
    pub id: Option<String>,
    pub bytes: usize,
    pub blake3: String,
    pub retained: bool,
    pub path: Option<PathBuf>,
    pub reason: Option<String>,
}

/// Result of applying artifact retention policy to a store.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoiceRetentionPurgeReport {
    pub deleted: Vec<PathBuf>,
    pub kept: Vec<PathBuf>,
}
