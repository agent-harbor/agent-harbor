// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Registry-backed voice pipeline composition over local backend contracts.

use crate::artifacts::{VoiceArtifactKind, VoiceArtifactStore};
use crate::backend::{
    AsrBackend, AudioInput, AudioOutput, BackendAvailability, TtsBackend, TtsOptions, VadBackend,
    VoiceCorrectionOptions, VoicePipeline, VoicePipelineArtifacts, VoicePipelineCapabilities,
    VoicePipelineOptions, VoicePipelineOutput,
};
use crate::config::VoiceConfig;
use crate::correction::DomainErrorCorrector;
use crate::leader::{LeaderPhraseRejectReason, strip_leader_phrase};
use crate::privacy::{VoiceArtifactLogEntry, VoicePrivacyConfig};
use crate::registry::VoiceBackendRegistry;
use crate::{Result, VoiceError};
use async_trait::async_trait;
use serde::Serialize;
use std::sync::Arc;

/// Registry-backed pipeline for one complete voice prompt.
pub struct BackendVoicePipeline {
    id: String,
    asr: Arc<dyn AsrBackend>,
    tts: Option<Arc<dyn TtsBackend>>,
    vad: Option<Arc<dyn VadBackend>>,
    privacy: VoicePrivacyConfig,
}

impl BackendVoicePipeline {
    /// Create a pipeline from concrete backend instances.
    pub fn new(
        id: impl Into<String>,
        asr: Arc<dyn AsrBackend>,
        tts: Option<Arc<dyn TtsBackend>>,
        vad: Option<Arc<dyn VadBackend>>,
    ) -> Self {
        Self {
            id: id.into(),
            asr,
            tts,
            vad,
            privacy: VoicePrivacyConfig::default(),
        }
    }

    /// Override the pipeline privacy policy used by synthesis calls and as the
    /// default for callers that do not provide one in `VoicePipelineOptions`.
    pub fn with_privacy(mut self, privacy: VoicePrivacyConfig) -> Self {
        self.privacy = privacy;
        self
    }

    /// Create the default configured pipeline from a validated voice config.
    pub fn from_config(id: impl Into<String>, config: &VoiceConfig) -> Result<Self> {
        let registry = VoiceBackendRegistry::from_config(config)
            .map_err(|err| VoiceError::Config(err.to_string()))?;
        Self::from_registry(id, config, &registry)
    }

    /// Create the default configured pipeline from an existing registry.
    pub fn from_registry(
        id: impl Into<String>,
        config: &VoiceConfig,
        registry: &VoiceBackendRegistry,
    ) -> Result<Self> {
        let asr = registry.asr(&config.pipeline.default_asr).ok_or_else(|| {
            VoiceError::Config(format!(
                "ASR backend '{}' is not registered",
                config.pipeline.default_asr
            ))
        })?;
        let tts = config
            .pipeline
            .default_tts
            .as_deref()
            .map(|backend_id| {
                registry.tts(backend_id).ok_or_else(|| {
                    VoiceError::Config(format!("TTS backend '{backend_id}' is not registered"))
                })
            })
            .transpose()?;
        let vad = config
            .pipeline
            .default_vad
            .as_deref()
            .map(|backend_id| {
                registry.vad(backend_id).ok_or_else(|| {
                    VoiceError::Config(format!("VAD backend '{backend_id}' is not registered"))
                })
            })
            .transpose()?;
        Ok(Self::new(id, asr, tts, vad).with_privacy(config.privacy))
    }

    /// Synthesize one assistant response through the configured TTS backend and
    /// optionally persist the audio artifact.
    pub async fn synthesize_response(
        &self,
        text: &str,
        options: TtsOptions,
        artifact_dir: Option<std::path::PathBuf>,
    ) -> Result<(AudioOutput, VoicePipelineArtifacts)> {
        let tts = self.tts.as_ref().ok_or_else(|| {
            VoiceError::Config("voice pipeline has no configured TTS backend".to_string())
        })?;
        ensure_backend_available("TTS", tts.id(), tts.availability())?;
        let output = tts.synthesize(text, options).await?;
        let mut artifacts = VoicePipelineArtifacts::default();
        if let Some(artifact_dir) = artifact_dir {
            let store = VoiceArtifactStore::new(artifact_dir);
            if let Some(record) = store.persist_tts_audio_with_privacy(&output, &self.privacy)? {
                artifacts.tts_audio_ids.push(record.id);
            } else {
                log_skipped_artifact(
                    VoiceArtifactLogEntry::skipped(
                        VoiceArtifactKind::TtsAudio,
                        &output.data,
                        "tts audio persistence disabled by voice privacy config",
                    ),
                    "voice artifact not retained",
                );
            }
        }
        Ok((output, artifacts))
    }
}

#[async_trait]
impl VoicePipeline for BackendVoicePipeline {
    fn id(&self) -> &str {
        &self.id
    }

    fn capabilities(&self) -> VoicePipelineCapabilities {
        VoicePipelineCapabilities {
            pipeline_id: self.id.clone(),
            asr_backend_id: self.asr.id().to_string(),
            tts_backend_id: self.tts.as_ref().map(|backend| backend.id().to_string()),
            vad_backend_id: self.vad.as_ref().map(|backend| backend.id().to_string()),
        }
    }

    async fn transcribe_prompt(
        &self,
        input: AudioInput,
        options: VoicePipelineOptions,
    ) -> Result<VoicePipelineOutput> {
        let privacy = if options.privacy == VoicePrivacyConfig::default() {
            self.privacy
        } else {
            options.privacy
        };
        ensure_backend_available("ASR", self.asr.id(), self.asr.availability())?;
        let vad = if let Some(vad_backend) = &self.vad {
            Some(vad_backend.detect(input.clone(), options.vad).await?)
        } else {
            None
        };
        if vad.as_ref().is_some_and(|vad| !vad.speech_detected) {
            return Err(VoiceError::Transcription(
                "voice input did not contain detected speech".to_string(),
            ));
        }
        let transcript = self.asr.transcribe(input.clone(), options.asr).await?;
        let corrected_transcript = correct_transcript(&transcript.text, &options.correction);
        let leader = options
            .required_leader
            .as_ref()
            .map(|config| strip_leader_phrase(&corrected_transcript, config));
        if let Some(result) = &leader {
            if !result.accepted() {
                return Err(VoiceError::Transcription(format!(
                    "voice prompt rejected by leader phrase: {:?}",
                    result.reject_reason.unwrap_or(LeaderPhraseRejectReason::InvalidConfig)
                )));
            }
        }
        let command_text = leader
            .as_ref()
            .and_then(|result| result.command.clone())
            .or_else(|| Some(corrected_transcript.clone()));
        let mut artifacts = VoicePipelineArtifacts::default();
        if let Some(artifact_dir) = options.artifact_dir {
            let store = VoiceArtifactStore::new(artifact_dir);
            let input_audio = store.persist_input_audio_with_privacy(&input, &privacy)?;
            if let Some(input_audio) = &input_audio {
                artifacts.input_audio_id = Some(input_audio.id.clone());
            } else {
                log_skipped_artifact(
                    VoiceArtifactLogEntry::skipped(
                        VoiceArtifactKind::InputAudio,
                        &input.data,
                        "input audio persistence disabled by voice privacy config",
                    ),
                    "voice artifact not retained",
                );
            }
            let metadata = PipelineTurnMetadata {
                pipeline_id: self.id.clone(),
                asr_backend_id: self.asr.id().to_string(),
                tts_backend_id: self.tts.as_ref().map(|backend| backend.id().to_string()),
                vad_backend_id: self.vad.as_ref().map(|backend| backend.id().to_string()),
                transcript: privacy.save_transcripts.then_some(transcript.text.as_str()),
                corrected_transcript: privacy
                    .save_transcripts
                    .then_some(corrected_transcript.as_str()),
                command_text: privacy.save_transcripts.then_some(command_text.as_deref()).flatten(),
                transcript_hash: blake3_hex(transcript.text.as_bytes()),
                corrected_transcript_hash: blake3_hex(corrected_transcript.as_bytes()),
                command_text_hash: command_text.as_deref().map(|text| blake3_hex(text.as_bytes())),
                input_audio_blake3: input_audio
                    .as_ref()
                    .map(|record| record.blake3.clone())
                    .unwrap_or_else(|| blake3_hex(&input.data)),
                input_audio_bytes: input.data.len(),
                speech_detected: vad.as_ref().map(|vad| vad.speech_detected),
            };
            let turn_metadata = store.persist_metadata(&metadata)?;
            artifacts.turn_metadata_id = Some(turn_metadata.id);
        }
        Ok(VoicePipelineOutput {
            transcript,
            corrected_transcript,
            command_text,
            leader,
            vad,
            artifacts,
        })
    }
}

fn blake3_hex(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

fn log_skipped_artifact(entry: VoiceArtifactLogEntry, message: &str) {
    tracing::info!(
        artifact_kind = ?entry.kind,
        bytes = entry.bytes,
        blake3 = %entry.blake3,
        retained = entry.retained,
        reason = entry.reason.as_deref(),
        message
    );
}

fn correct_transcript(text: &str, options: &VoiceCorrectionOptions) -> String {
    let mut corrector = DomainErrorCorrector::new(options.vocabulary.clone());
    for (from, to) in &options.known_corrections {
        corrector.add_correction(from.clone(), to.clone());
    }
    corrector.correct(text)
}

fn ensure_backend_available(
    role: &str,
    backend_id: &str,
    availability: BackendAvailability,
) -> Result<()> {
    match availability {
        BackendAvailability::Available => Ok(()),
        BackendAvailability::Unavailable { reason } => Err(VoiceError::Model(format!(
            "{role} backend '{backend_id}' unavailable: {reason}"
        ))),
    }
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
struct PipelineTurnMetadata<'a> {
    pipeline_id: String,
    asr_backend_id: String,
    tts_backend_id: Option<String>,
    vad_backend_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    transcript: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    corrected_transcript: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    command_text: Option<&'a str>,
    transcript_hash: String,
    corrected_transcript_hash: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    command_text_hash: Option<String>,
    input_audio_blake3: String,
    input_audio_bytes: usize,
    speech_detected: Option<bool>,
}
