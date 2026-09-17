// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Synthetic voice fixture generation and JSON evidence.

use crate::backend::{TtsBackend, TtsOptions};
use crate::{AudioRecorder, Result, VoiceError};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::io::Cursor;
use std::path::{Path, PathBuf};

const DEFAULT_SAMPLE_RATE_HZ: u32 = 16_000;
const HASH_ALGORITHM: &str = "blake3";

/// High-level class for a generated synthetic voice fixture phrase.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "kebab-case")]
pub enum SyntheticVoicePhraseCategory {
    /// Covers the default `Harbor, please ...` leader phrase path.
    LeaderStripping,
    /// Covers project-specific vocabulary and acronyms.
    ProjectTerm,
    /// Covers short feedback responses from users.
    FeedbackResponse,
    /// Covers prompts that kick off manager tasks.
    ManagerTaskKickoff,
}

impl SyntheticVoicePhraseCategory {
    /// Stable category label used in fixture evidence.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::LeaderStripping => "leader-stripping",
            Self::ProjectTerm => "project-term",
            Self::FeedbackResponse => "feedback-response",
            Self::ManagerTaskKickoff => "manager-task-kickoff",
        }
    }
}

/// One phrase in a synthetic voice manifest.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SyntheticVoicePhrase {
    /// Stable fixture id, also used as the WAV file stem.
    pub id: String,
    /// Spoken text to synthesize.
    pub text: String,
    /// Phrase category for evidence grouping.
    pub category: SyntheticVoicePhraseCategory,
}

impl SyntheticVoicePhrase {
    /// Build one phrase entry.
    pub fn new(
        id: impl Into<String>,
        text: impl Into<String>,
        category: SyntheticVoicePhraseCategory,
    ) -> Self {
        Self {
            id: id.into(),
            text: text.into(),
            category,
        }
    }
}

/// Manifest describing deterministic synthetic voice fixtures.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SyntheticVoiceManifest {
    /// Stable manifest id used in generated evidence.
    pub manifest_id: String,
    /// Requested TTS sample rate.
    pub sample_rate_hz: u32,
    /// Phrases to synthesize in order.
    pub phrases: Vec<SyntheticVoicePhrase>,
}

impl SyntheticVoiceManifest {
    /// Build a manifest from explicit phrases.
    pub fn new(
        manifest_id: impl Into<String>,
        sample_rate_hz: u32,
        phrases: Vec<SyntheticVoicePhrase>,
    ) -> Self {
        Self {
            manifest_id: manifest_id.into(),
            sample_rate_hz,
            phrases,
        }
    }

    /// Default L2 manifest covering leader stripping, project terms, feedback
    /// replies, and manager task kickoff prompts.
    pub fn l2_default() -> Self {
        Self::new(
            "voice-local-backends-l2-clean-v1",
            DEFAULT_SAMPLE_RATE_HZ,
            vec![
                SyntheticVoicePhrase::new(
                    "leader-harbor-please-agentharborfs",
                    "Harbor, please run the AgentHarborFS integrity check.",
                    SyntheticVoicePhraseCategory::LeaderStripping,
                ),
                SyntheticVoicePhrase::new(
                    "project-term-agentharborfs",
                    "AgentHarborFS should mount the workspace branch.",
                    SyntheticVoicePhraseCategory::ProjectTerm,
                ),
                SyntheticVoicePhrase::new(
                    "project-term-acp",
                    "ACP bridges coding agents into manager sessions.",
                    SyntheticVoicePhraseCategory::ProjectTerm,
                ),
                SyntheticVoicePhrase::new(
                    "project-term-mcp",
                    "MCP tools expose repository context.",
                    SyntheticVoicePhraseCategory::ProjectTerm,
                ),
                SyntheticVoicePhrase::new(
                    "project-term-slint",
                    "Slint renders the Tier 1 launcher.",
                    SyntheticVoicePhraseCategory::ProjectTerm,
                ),
                SyntheticVoicePhrase::new(
                    "project-term-zfs",
                    "ZFS snapshots protect task branches.",
                    SyntheticVoicePhraseCategory::ProjectTerm,
                ),
                SyntheticVoicePhrase::new(
                    "project-term-webui",
                    "WebUI shows live task feedback.",
                    SyntheticVoicePhraseCategory::ProjectTerm,
                ),
                SyntheticVoicePhrase::new(
                    "feedback-continue",
                    "Looks good, continue with the next change.",
                    SyntheticVoicePhraseCategory::FeedbackResponse,
                ),
                SyntheticVoicePhrase::new(
                    "feedback-add-regression-test",
                    "Please add a regression test before handing off.",
                    SyntheticVoicePhraseCategory::FeedbackResponse,
                ),
                SyntheticVoicePhrase::new(
                    "manager-kickoff-webui-review",
                    "Start a manager task to review the WebUI failures.",
                    SyntheticVoicePhraseCategory::ManagerTaskKickoff,
                ),
                SyntheticVoicePhrase::new(
                    "manager-kickoff-agentharborfs-zfs",
                    "Kick off an AgentHarborFS repair task for the ZFS workspace.",
                    SyntheticVoicePhraseCategory::ManagerTaskKickoff,
                ),
            ],
        )
    }
}

/// WAV container integrity metadata.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WavFixtureIntegrity {
    /// Sample rate from the WAV header.
    pub sample_rate_hz: u32,
    /// Channel count from the WAV header.
    pub channels: u16,
    /// Number of PCM frames per channel.
    pub frames: usize,
    /// Duration derived from frames and sample rate.
    pub duration_ms: u64,
}

/// Evidence for one generated WAV artifact.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FixtureArtifactEvidence {
    /// Fixture id from the phrase manifest.
    pub fixture_id: String,
    /// Phrase category.
    pub category: SyntheticVoicePhraseCategory,
    /// Reference transcript used to synthesize the artifact.
    pub text: String,
    /// Relative path to the WAV artifact under the generation directory.
    pub relative_path: PathBuf,
    /// Content hash algorithm.
    pub hash_algorithm: String,
    /// Content hash for the generated WAV bytes.
    pub audio_hash: String,
    /// WAV byte length.
    pub bytes: u64,
    /// WAV integrity metadata.
    pub wav: WavFixtureIntegrity,
}

/// JSON-serializable evidence for one synthetic fixture generation run.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FixtureRunEvidence {
    /// Manifest id that was generated.
    pub manifest_id: String,
    /// Backend id that synthesized audio.
    pub tts_backend_id: String,
    /// Content hash algorithm used by artifact and aggregate hashes.
    pub hash_algorithm: String,
    /// Deterministic aggregate hash over manifest id, backend id, and artifact hashes.
    pub aggregate_hash: String,
    /// Generated artifact evidence in manifest order.
    pub artifacts: Vec<FixtureArtifactEvidence>,
}

impl FixtureRunEvidence {
    /// Serialize this evidence as stable pretty JSON.
    pub fn to_json_pretty(&self) -> Result<String> {
        serde_json::to_string_pretty(self)
            .map_err(|err| VoiceError::Serialization(format!("fixture evidence JSON: {err}")))
    }

    /// Write stable pretty JSON evidence to disk.
    pub fn write_json(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path, self.to_json_pretty()?)?;
        Ok(())
    }

    fn new(
        manifest_id: impl Into<String>,
        tts_backend_id: impl Into<String>,
        artifacts: Vec<FixtureArtifactEvidence>,
    ) -> Self {
        let manifest_id = manifest_id.into();
        let tts_backend_id = tts_backend_id.into();
        let aggregate_hash = aggregate_hash(&manifest_id, &tts_backend_id, &artifacts);
        Self {
            manifest_id,
            tts_backend_id,
            hash_algorithm: HASH_ALGORITHM.to_string(),
            aggregate_hash,
            artifacts,
        }
    }
}

/// Generate deterministic WAV artifacts from a phrase manifest through a TTS backend.
pub async fn generate_synthetic_voice_fixtures(
    manifest: &SyntheticVoiceManifest,
    tts: &dyn TtsBackend,
    output_dir: &Path,
) -> Result<FixtureRunEvidence> {
    validate_manifest(manifest)?;
    std::fs::create_dir_all(output_dir)?;

    let mut artifacts = Vec::with_capacity(manifest.phrases.len());
    for phrase in &manifest.phrases {
        let audio = tts
            .synthesize(
                &phrase.text,
                TtsOptions {
                    voice: None,
                    sample_rate_hz: Some(manifest.sample_rate_hz),
                },
            )
            .await?;
        let relative_path = PathBuf::from(format!("{}.wav", phrase.id));
        let output_path = output_dir.join(&relative_path);
        std::fs::write(&output_path, &audio.data)?;

        let wav = inspect_wav_bytes(&audio.data)?;
        artifacts.push(FixtureArtifactEvidence {
            fixture_id: phrase.id.clone(),
            category: phrase.category,
            text: phrase.text.clone(),
            relative_path,
            hash_algorithm: HASH_ALGORITHM.to_string(),
            audio_hash: hash_bytes(&audio.data),
            bytes: audio.data.len() as u64,
            wav,
        });
    }

    Ok(FixtureRunEvidence::new(
        manifest.manifest_id.clone(),
        tts.id().to_string(),
        artifacts,
    ))
}

/// Inspect core WAV integrity metadata without requiring audio hardware.
pub fn inspect_wav_bytes(wav_data: &[u8]) -> Result<WavFixtureIntegrity> {
    let cursor = Cursor::new(wav_data);
    let reader = hound::WavReader::new(cursor)
        .map_err(|err| VoiceError::Recording(format!("WAV inspection error: {err}")))?;
    let spec = reader.spec();
    let (samples, sample_rate_hz) = AudioRecorder::decode_wav(wav_data)?;
    let channels = spec.channels.max(1);
    let frames = samples.len() / usize::from(channels);
    let duration_ms = if sample_rate_hz == 0 {
        0
    } else {
        ((frames as u128 * 1_000) / u128::from(sample_rate_hz)) as u64
    };

    Ok(WavFixtureIntegrity {
        sample_rate_hz,
        channels,
        frames,
        duration_ms,
    })
}

fn validate_manifest(manifest: &SyntheticVoiceManifest) -> Result<()> {
    if manifest.manifest_id.trim().is_empty() {
        return Err(VoiceError::Config(
            "synthetic voice manifest id must not be empty".to_string(),
        ));
    }
    if manifest.sample_rate_hz == 0 {
        return Err(VoiceError::Config(
            "synthetic voice manifest sample rate must be non-zero".to_string(),
        ));
    }
    if manifest.phrases.is_empty() {
        return Err(VoiceError::Config(
            "synthetic voice manifest must contain at least one phrase".to_string(),
        ));
    }

    let mut ids = BTreeSet::new();
    for phrase in &manifest.phrases {
        if !is_safe_fixture_id(&phrase.id) {
            return Err(VoiceError::Config(format!(
                "synthetic voice fixture id '{}' must contain only ASCII letters, digits, '-' or '_'",
                phrase.id
            )));
        }
        if phrase.text.trim().is_empty() {
            return Err(VoiceError::Config(format!(
                "synthetic voice fixture '{}' text must not be empty",
                phrase.id
            )));
        }
        if !ids.insert(phrase.id.clone()) {
            return Err(VoiceError::Config(format!(
                "synthetic voice fixture id '{}' is duplicated",
                phrase.id
            )));
        }
    }

    Ok(())
}

fn is_safe_fixture_id(id: &str) -> bool {
    !id.is_empty() && id.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
}

fn hash_bytes(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

fn aggregate_hash(
    manifest_id: &str,
    tts_backend_id: &str,
    artifacts: &[FixtureArtifactEvidence],
) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"ah-voice.synthetic-fixture-evidence.v1\0");
    hasher.update(manifest_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(tts_backend_id.as_bytes());
    hasher.update(b"\0");

    for artifact in artifacts {
        hasher.update(artifact.fixture_id.as_bytes());
        hasher.update(b"\0");
        hasher.update(artifact.category.as_str().as_bytes());
        hasher.update(b"\0");
        hasher.update(artifact.text.as_bytes());
        hasher.update(b"\0");
        hasher.update(artifact.relative_path.to_string_lossy().as_bytes());
        hasher.update(b"\0");
        hasher.update(artifact.audio_hash.as_bytes());
        hasher.update(b"\0");
        hasher.update(&artifact.bytes.to_le_bytes());
        hasher.update(&artifact.wav.sample_rate_hz.to_le_bytes());
        hasher.update(&artifact.wav.channels.to_le_bytes());
        hasher.update(&(artifact.wav.frames as u64).to_le_bytes());
        hasher.update(&artifact.wav.duration_ms.to_le_bytes());
        hasher.update(b"\0");
    }

    hasher.finalize().to_hex().to_string()
}
