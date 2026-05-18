// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! File-backed artifacts for composed local voice turns.

use crate::backend::{AudioFormat, AudioInput, AudioOutput};
use crate::{Result, VoiceError};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

/// One persisted artifact produced by the voice pipeline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoiceArtifactRecord {
    pub id: String,
    pub path: PathBuf,
    pub kind: VoiceArtifactKind,
    pub bytes: usize,
    pub blake3: String,
}

/// Artifact categories persisted by the voice pipeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VoiceArtifactKind {
    InputAudio,
    TurnMetadata,
    TtsAudio,
}

/// Minimal file store used by CLI, REST, and tests.
#[derive(Debug, Clone)]
pub struct VoiceArtifactStore {
    root: PathBuf,
}

impl VoiceArtifactStore {
    /// Create a store rooted at `root`.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// Return the store root.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Persist an input audio payload.
    pub fn persist_input_audio(&self, input: &AudioInput) -> Result<VoiceArtifactRecord> {
        let extension = extension_for_audio_format(input.format);
        self.persist_bytes(VoiceArtifactKind::InputAudio, extension, &input.data)
    }

    /// Persist synthesized TTS audio.
    pub fn persist_tts_audio(&self, output: &AudioOutput) -> Result<VoiceArtifactRecord> {
        let extension = extension_for_audio_format(output.format);
        self.persist_bytes(VoiceArtifactKind::TtsAudio, extension, &output.data)
    }

    /// Persist JSON turn metadata.
    pub fn persist_metadata<T: Serialize>(&self, metadata: &T) -> Result<VoiceArtifactRecord> {
        let bytes = serde_json::to_vec_pretty(metadata)
            .map_err(|err| VoiceError::Serialization(err.to_string()))?;
        self.persist_bytes(VoiceArtifactKind::TurnMetadata, "json", &bytes)
    }

    fn persist_bytes(
        &self,
        kind: VoiceArtifactKind,
        extension: &str,
        bytes: &[u8],
    ) -> Result<VoiceArtifactRecord> {
        fs::create_dir_all(&self.root)?;
        let hash = blake3::hash(bytes).to_hex().to_string();
        let id = format!("{}-{}", kind_prefix(kind), &hash[..16]);
        let path = self.root.join(format!("{id}.{extension}"));
        fs::write(&path, bytes)?;
        Ok(VoiceArtifactRecord {
            id,
            path,
            kind,
            bytes: bytes.len(),
            blake3: hash,
        })
    }
}

fn kind_prefix(kind: VoiceArtifactKind) -> &'static str {
    match kind {
        VoiceArtifactKind::InputAudio => "voice-input",
        VoiceArtifactKind::TurnMetadata => "voice-turn",
        VoiceArtifactKind::TtsAudio => "voice-tts",
    }
}

fn extension_for_audio_format(format: AudioFormat) -> &'static str {
    match format {
        AudioFormat::Wav => "wav",
        AudioFormat::PcmF32 => "f32",
        AudioFormat::PcmI16 => "s16",
    }
}
