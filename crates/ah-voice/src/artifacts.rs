// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! File-backed artifacts for composed local voice turns.

use crate::backend::{AudioFormat, AudioInput, AudioOutput};
use crate::privacy::{VoiceArtifactLogEntry, VoicePrivacyConfig, VoiceRetentionPurgeReport};
use crate::{Result, VoiceError};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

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

    /// Persist an input audio payload unless privacy settings disable it.
    pub fn persist_input_audio_with_privacy(
        &self,
        input: &AudioInput,
        privacy: &VoicePrivacyConfig,
    ) -> Result<Option<VoiceArtifactRecord>> {
        if !privacy.save_input_audio {
            return Ok(None);
        }
        self.persist_input_audio(input).map(Some)
    }

    /// Persist synthesized TTS audio.
    pub fn persist_tts_audio(&self, output: &AudioOutput) -> Result<VoiceArtifactRecord> {
        let extension = extension_for_audio_format(output.format);
        self.persist_bytes(VoiceArtifactKind::TtsAudio, extension, &output.data)
    }

    /// Persist synthesized TTS audio unless privacy settings disable it.
    pub fn persist_tts_audio_with_privacy(
        &self,
        output: &AudioOutput,
        privacy: &VoicePrivacyConfig,
    ) -> Result<Option<VoiceArtifactRecord>> {
        if !privacy.save_tts_audio {
            return Ok(None);
        }
        self.persist_tts_audio(output).map(Some)
    }

    /// Persist JSON turn metadata.
    pub fn persist_metadata<T: Serialize>(&self, metadata: &T) -> Result<VoiceArtifactRecord> {
        let bytes = serde_json::to_vec_pretty(metadata)
            .map_err(|err| VoiceError::Serialization(err.to_string()))?;
        self.persist_bytes(VoiceArtifactKind::TurnMetadata, "json", &bytes)
    }

    /// Apply retention policy to existing artifacts in this store.
    pub fn purge_for_privacy(
        &self,
        privacy: &VoicePrivacyConfig,
        now: SystemTime,
    ) -> Result<VoiceRetentionPurgeReport> {
        let mut report = VoiceRetentionPurgeReport::default();
        if !self.root.exists() {
            return Ok(report);
        }
        for entry in fs::read_dir(&self.root)? {
            let path = entry?.path();
            if !path.is_file() {
                continue;
            }
            let Some(kind) = kind_for_path(&path) else {
                report.kept.push(path);
                continue;
            };
            let retention_days = match kind {
                VoiceArtifactKind::InputAudio | VoiceArtifactKind::TtsAudio => {
                    privacy.audio_retention_days
                }
                VoiceArtifactKind::TurnMetadata => privacy.transcript_retention_days,
            };
            if should_delete(&path, retention_days, now)? {
                fs::remove_file(&path)?;
                report.deleted.push(path);
            } else {
                report.kept.push(path);
            }
        }
        Ok(report)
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
        let record = VoiceArtifactRecord {
            id,
            path,
            kind,
            bytes: bytes.len(),
            blake3: hash,
        };
        let log_entry = VoiceArtifactLogEntry::from(&record);
        tracing::info!(
            artifact_kind = ?log_entry.kind,
            artifact_id = log_entry.id.as_deref(),
            bytes = log_entry.bytes,
            blake3 = %log_entry.blake3,
            retained = log_entry.retained,
            path = ?log_entry.path,
            "voice artifact persisted"
        );
        Ok(record)
    }
}

impl From<&VoiceArtifactRecord> for VoiceArtifactLogEntry {
    fn from(record: &VoiceArtifactRecord) -> Self {
        Self {
            kind: record.kind,
            id: Some(record.id.clone()),
            bytes: record.bytes,
            blake3: record.blake3.clone(),
            retained: true,
            path: Some(record.path.clone()),
            reason: None,
        }
    }
}

impl VoiceArtifactLogEntry {
    /// Build a structured redaction event for an artifact that was intentionally
    /// not retained.
    pub fn skipped(kind: VoiceArtifactKind, bytes: &[u8], reason: impl Into<String>) -> Self {
        Self {
            kind,
            id: None,
            bytes: bytes.len(),
            blake3: blake3::hash(bytes).to_hex().to_string(),
            retained: false,
            path: None,
            reason: Some(reason.into()),
        }
    }
}

fn kind_prefix(kind: VoiceArtifactKind) -> &'static str {
    match kind {
        VoiceArtifactKind::InputAudio => "voice-input",
        VoiceArtifactKind::TurnMetadata => "voice-turn",
        VoiceArtifactKind::TtsAudio => "voice-tts",
    }
}

fn kind_for_path(path: &Path) -> Option<VoiceArtifactKind> {
    let filename = path.file_name()?.to_str()?;
    if filename.starts_with("voice-input-") {
        Some(VoiceArtifactKind::InputAudio)
    } else if filename.starts_with("voice-turn-") {
        Some(VoiceArtifactKind::TurnMetadata)
    } else if filename.starts_with("voice-tts-") {
        Some(VoiceArtifactKind::TtsAudio)
    } else {
        None
    }
}

fn should_delete(path: &Path, retention_days: Option<u16>, now: SystemTime) -> Result<bool> {
    let Some(retention_days) = retention_days else {
        return Ok(false);
    };
    if retention_days == 0 {
        return Ok(true);
    }
    let modified = fs::metadata(path)?.modified()?;
    let retention = Duration::from_secs(u64::from(retention_days) * 24 * 60 * 60);
    Ok(now.duration_since(modified).unwrap_or_default() >= retention)
}

fn extension_for_audio_format(format: AudioFormat) -> &'static str {
    match format {
        AudioFormat::Wav => "wav",
        AudioFormat::PcmF32 => "f32",
        AudioFormat::PcmI16 => "s16",
    }
}
