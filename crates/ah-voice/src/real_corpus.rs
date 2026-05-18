// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Manifest-backed diagnostics for the small real-spoken voice corpus.

use crate::recorder::AudioRecorder;
use crate::{Result, VoiceError};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

/// Recording state for a real-corpus case.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RealCorpusRecordingStatus {
    HumanSpoken,
    SyntheticPlaceholder,
    PendingHumanRecording,
}

/// One command in the curated corpus manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RealCorpusCase {
    pub id: String,
    pub reference: String,
    pub phenomena: Vec<String>,
    pub recording_status: RealCorpusRecordingStatus,
    pub audio_file: Option<PathBuf>,
    pub sha256: Option<String>,
    pub notes: Option<String>,
}

/// Real corpus manifest stored under `tests/fixtures/voice/real`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RealCorpusManifest {
    pub schema_version: u32,
    pub corpus_id: String,
    pub cases: Vec<RealCorpusCase>,
}

/// Integrity report for checked-in real-corpus metadata and audio.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RealCorpusIntegrityReport {
    pub corpus_id: String,
    pub total_cases: usize,
    pub human_spoken_cases: usize,
    pub placeholder_or_pending_cases: usize,
    pub covered_phenomena: Vec<String>,
    pub missing_phenomena: Vec<String>,
    pub unavailable_cases: Vec<String>,
}

/// Small benchmark-style report for the corpus.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RealCorpusReport {
    pub schema_version: u32,
    pub integrity: RealCorpusIntegrityReport,
    pub benchmark_rows: Vec<RealCorpusBenchmarkRow>,
}

/// One corpus benchmark row. Pending metadata rows are reported unavailable
/// instead of making default CI require private recordings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RealCorpusBenchmarkRow {
    pub case_id: String,
    pub reference_len: usize,
    pub audio_available: bool,
    pub recording_status: RealCorpusRecordingStatus,
    pub duration_ms: Option<u64>,
    pub blake3: Option<String>,
    pub reason: Option<String>,
}

impl RealCorpusManifest {
    /// Load a real corpus manifest from JSON.
    pub fn from_json_file(path: &Path) -> Result<Self> {
        let bytes = fs::read(path)?;
        serde_json::from_slice(&bytes)
            .map_err(|err| VoiceError::Serialization(format!("real corpus manifest: {err}")))
    }

    /// Validate corpus metadata and any checked-in audio files.
    pub fn integrity_report(&self, root: &Path) -> Result<RealCorpusIntegrityReport> {
        let mut covered = BTreeSet::new();
        let mut unavailable = Vec::new();
        let mut human_spoken = 0;
        let mut placeholder_or_pending = 0;

        for case in &self.cases {
            for phenomenon in &case.phenomena {
                covered.insert(phenomenon.clone());
            }
            match case.recording_status {
                RealCorpusRecordingStatus::HumanSpoken => {
                    human_spoken += 1;
                    validate_human_spoken_case(root, case, &mut unavailable)?;
                }
                RealCorpusRecordingStatus::SyntheticPlaceholder
                | RealCorpusRecordingStatus::PendingHumanRecording => {
                    placeholder_or_pending += 1;
                    if case.audio_file.is_none() {
                        unavailable.push(case.id.clone());
                    }
                }
            }
        }

        let covered_phenomena: Vec<_> = covered.into_iter().collect();
        let missing_phenomena = required_phenomena()
            .iter()
            .filter(|phenomenon| !covered_phenomena.iter().any(|covered| covered == *phenomenon))
            .map(|phenomenon| (*phenomenon).to_string())
            .collect();

        Ok(RealCorpusIntegrityReport {
            corpus_id: self.corpus_id.clone(),
            total_cases: self.cases.len(),
            human_spoken_cases: human_spoken,
            placeholder_or_pending_cases: placeholder_or_pending,
            covered_phenomena,
            missing_phenomena,
            unavailable_cases: unavailable,
        })
    }

    /// Render a benchmark-style corpus report without requiring ASR models.
    pub fn report(&self, root: &Path) -> Result<RealCorpusReport> {
        let integrity = self.integrity_report(root)?;
        let mut benchmark_rows = Vec::new();
        for case in &self.cases {
            benchmark_rows.push(corpus_row(root, case)?);
        }
        Ok(RealCorpusReport {
            schema_version: 1,
            integrity,
            benchmark_rows,
        })
    }
}

fn validate_human_spoken_case(
    root: &Path,
    case: &RealCorpusCase,
    unavailable: &mut Vec<String>,
) -> Result<()> {
    let Some(audio_file) = &case.audio_file else {
        unavailable.push(case.id.clone());
        return Ok(());
    };
    let path = root.join(audio_file);
    if !path.is_file() {
        unavailable.push(case.id.clone());
        return Ok(());
    }
    let bytes = fs::read(&path)?;
    let expected_sha256 = case.sha256.as_deref().ok_or_else(|| {
        VoiceError::Config(format!(
            "real corpus case '{}' is human_spoken but has no SHA-256 checksum",
            case.id
        ))
    })?;
    let actual_sha256 = sha256_hex(&bytes);
    if actual_sha256 != expected_sha256 {
        return Err(VoiceError::Config(format!(
            "real corpus case '{}' checksum mismatch for {}: expected {}, got {}",
            case.id,
            path.display(),
            expected_sha256,
            actual_sha256
        )));
    }
    AudioRecorder::decode_wav(&bytes)?;
    Ok(())
}

fn corpus_row(root: &Path, case: &RealCorpusCase) -> Result<RealCorpusBenchmarkRow> {
    let Some(audio_file) = &case.audio_file else {
        return Ok(unavailable_row(
            case,
            "audio recording has not been checked in",
        ));
    };
    let path = root.join(audio_file);
    if !path.is_file() {
        return Ok(unavailable_row(case, "audio file is absent"));
    }
    let bytes = fs::read(path)?;
    let (samples, sample_rate_hz) = AudioRecorder::decode_wav(&bytes)?;
    let duration_ms = if sample_rate_hz == 0 {
        None
    } else {
        Some(((samples.len() as u128 * 1_000) / u128::from(sample_rate_hz)) as u64)
    };
    Ok(RealCorpusBenchmarkRow {
        case_id: case.id.clone(),
        reference_len: case.reference.len(),
        audio_available: true,
        recording_status: case.recording_status,
        duration_ms,
        blake3: Some(blake3::hash(&bytes).to_hex().to_string()),
        reason: None,
    })
}

fn unavailable_row(case: &RealCorpusCase, reason: impl Into<String>) -> RealCorpusBenchmarkRow {
    RealCorpusBenchmarkRow {
        case_id: case.id.clone(),
        reference_len: case.reference.len(),
        audio_available: false,
        recording_status: case.recording_status,
        duration_ms: None,
        blake3: None,
        reason: Some(reason.into()),
    }
}

fn required_phenomena() -> &'static [&'static str] {
    &[
        "microphone_noise",
        "accent",
        "pause",
        "clipping",
        "room_echo",
        "project_term_pronunciation",
    ]
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}
