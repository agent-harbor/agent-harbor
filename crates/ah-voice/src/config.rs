// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Voice backend configuration parsing and validation.

use crate::fixtures::{FIXTURE_ASR_ID, FIXTURE_TTS_ID, FIXTURE_VAD_ID};
use crate::privacy::VoicePrivacyConfig;
use crate::sherpa_onnx_offline::{
    NVIDIA_PARAKEET_TDT_ASR_ID, SHERPA_ONNX_OFFLINE_TRANSDUCER_ASR_ID,
};
use crate::sherpa_onnx_streaming::{
    NVIDIA_NEMOTRON_STREAMING_ASR_ID, NVIDIA_PARAKEET_UNIFIED_STREAMING_ASR_ID,
    SHERPA_ONNX_STREAMING_ASR_ID,
};
use crate::sherpa_onnx_tts::{KITTEN_TTS_ID, KOKORO_TTS_ID, SHERPA_ONNX_TTS_ID};
use crate::tts::{PIPER_TTS_ID, SYSTEM_TTS_ID};
use crate::vad::{ONNX_VAD_ID, THRESHOLD_VAD_ID};
use crate::whisper_local::WHISPER_LOCAL_BACKEND_ID;
use serde::Deserialize;
use std::path::PathBuf;

/// Backend role in a voice pipeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VoiceBackendRole {
    Asr,
    Tts,
    Vad,
}

impl VoiceBackendRole {
    fn as_str(self) -> &'static str {
        match self {
            Self::Asr => "asr",
            Self::Tts => "tts",
            Self::Vad => "vad",
        }
    }
}

/// Voice config parse and validation errors.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum VoiceConfigError {
    #[error("failed to parse voice config: {0}")]
    Parse(String),
    #[error("missing [voice] config section")]
    MissingVoiceSection,
    #[error("missing voice.pipeline.default_{role} backend id")]
    MissingBackendId { role: &'static str },
    #[error("unsupported {role} backend id '{backend_id}'")]
    UnsupportedBackendId {
        role: &'static str,
        backend_id: String,
    },
    #[error("{role} backend id '{backend_id}' is not declared in voice.backends.{role}")]
    BackendNotConfigured {
        role: &'static str,
        backend_id: String,
    },
    #[error("failed to initialize {role} backend id '{backend_id}': {message}")]
    BackendInitialization {
        role: &'static str,
        backend_id: String,
        message: String,
    },
}

/// Parsed voice backend config.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceConfig {
    pub enabled: bool,
    pub pipeline: VoicePipelineConfig,
    pub backends: VoiceBackendsConfig,
    pub privacy: VoicePrivacyConfig,
}

/// Parsed voice pipeline defaults.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoicePipelineConfig {
    pub default_asr: String,
    pub default_tts: Option<String>,
    pub default_vad: Option<String>,
}

/// Parsed backend definitions.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VoiceBackendsConfig {
    pub asr: Vec<VoiceBackendDefinition>,
    pub tts: Vec<VoiceBackendDefinition>,
    pub vad: Vec<VoiceBackendDefinition>,
}

/// One configured backend entry.
#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
pub struct VoiceBackendDefinition {
    pub id: String,
    pub kind: Option<String>,
    pub model: Option<String>,
    pub cache_dir: Option<PathBuf>,
    pub language: Option<String>,
    pub prompt: Option<String>,
    #[serde(default)]
    pub context_hints: Vec<String>,
    pub runtime: Option<String>,
    pub model_type: Option<String>,
    pub model_family: Option<String>,
    pub encoder: Option<PathBuf>,
    pub decoder: Option<PathBuf>,
    pub joiner: Option<PathBuf>,
    pub vocoder: Option<PathBuf>,
    pub voices: Option<PathBuf>,
    pub lexicon: Option<PathBuf>,
    pub data_dir: Option<PathBuf>,
    pub dict_dir: Option<PathBuf>,
    pub tokens: Option<PathBuf>,
    pub provider: Option<String>,
    pub num_threads: Option<usize>,
    pub sample_rate_hz: Option<u32>,
    pub decoding_method: Option<String>,
    pub voice: Option<String>,
    pub speaker_id: Option<i32>,
    pub transcript: Option<String>,
    #[serde(default)]
    pub transcripts: Vec<String>,
    pub service: Option<String>,
    pub browser_profile: Option<String>,
    pub virtual_audio: Option<String>,
    /// A self-hosted server's base URL (`kind = "openai-audio-http"`).
    pub url: Option<String>,
    /// The environment variable holding the server's bearer key.
    pub api_key_env: Option<String>,
    /// The file holding the server's bearer key.
    pub api_key_file: Option<PathBuf>,
    /// The languages a server backend serves; overrides discovery
    /// (Inference-Node.md IN-AREQ5).
    #[serde(default)]
    pub languages: Vec<String>,
    /// The voice names a server TTS backend offers; overrides discovery.
    #[serde(default)]
    pub voice_names: Vec<String>,
}

impl VoiceConfig {
    /// Parse and validate a TOML document containing a `[voice]` section.
    pub fn from_toml_str(input: &str) -> std::result::Result<Self, VoiceConfigError> {
        let root: RawRootConfig =
            toml::from_str(input).map_err(|e| VoiceConfigError::Parse(e.to_string()))?;
        let voice = root.voice.ok_or(VoiceConfigError::MissingVoiceSection)?;
        let pipeline = voice.pipeline.unwrap_or_default();
        let backends: VoiceBackendsConfig = voice.backends.unwrap_or_default().into();

        let default_asr = pipeline.default_asr.ok_or(VoiceConfigError::MissingBackendId {
            role: VoiceBackendRole::Asr.as_str(),
        })?;
        validate_backend(
            VoiceBackendRole::Asr,
            &default_asr,
            &backends.asr,
            is_supported_asr_backend_id,
        )?;

        if let Some(default_tts) = pipeline.default_tts.as_deref() {
            validate_backend(
                VoiceBackendRole::Tts,
                default_tts,
                &backends.tts,
                is_supported_tts_backend_id,
            )?;
        }

        if let Some(default_vad) = pipeline.default_vad.as_deref() {
            validate_backend(
                VoiceBackendRole::Vad,
                default_vad,
                &backends.vad,
                is_supported_vad_backend_id,
            )?;
        }

        Ok(Self {
            enabled: voice.enabled.unwrap_or(true),
            pipeline: VoicePipelineConfig {
                default_asr,
                default_tts: pipeline.default_tts,
                default_vad: pipeline.default_vad,
            },
            backends,
            privacy: voice.privacy.unwrap_or_default(),
        })
    }

    /// Build the deterministic default fixture-only config used by tests.
    pub fn fixture_defaults() -> Self {
        Self {
            enabled: true,
            pipeline: VoicePipelineConfig {
                default_asr: FIXTURE_ASR_ID.to_string(),
                default_tts: Some(FIXTURE_TTS_ID.to_string()),
                default_vad: Some(FIXTURE_VAD_ID.to_string()),
            },
            backends: VoiceBackendsConfig {
                asr: vec![VoiceBackendDefinition {
                    id: FIXTURE_ASR_ID.to_string(),
                    kind: Some("fixture".to_string()),
                    ..VoiceBackendDefinition::default()
                }],
                tts: vec![VoiceBackendDefinition {
                    id: FIXTURE_TTS_ID.to_string(),
                    kind: Some("fixture".to_string()),
                    ..VoiceBackendDefinition::default()
                }],
                vad: vec![VoiceBackendDefinition {
                    id: FIXTURE_VAD_ID.to_string(),
                    kind: Some("fixture".to_string()),
                    ..VoiceBackendDefinition::default()
                }],
            },
            privacy: VoicePrivacyConfig::default(),
        }
    }
}

fn validate_backend(
    role: VoiceBackendRole,
    backend_id: &str,
    definitions: &[VoiceBackendDefinition],
    is_supported: fn(&str) -> bool,
) -> std::result::Result<(), VoiceConfigError> {
    // A self-hosted server backend has a user-chosen id; its `kind` is what
    // makes it supported (Voice-Backend-System.md § Self-Hosted Server Backends).
    let server_kind = definitions.iter().any(|definition| {
        definition.id == backend_id
            && definition.kind.as_deref() == Some(crate::OPENAI_AUDIO_HTTP_KIND)
            && role != VoiceBackendRole::Vad
    });
    if !server_kind && !is_supported(backend_id) {
        return Err(VoiceConfigError::UnsupportedBackendId {
            role: role.as_str(),
            backend_id: backend_id.to_string(),
        });
    }
    if !definitions.iter().any(|definition| definition.id == backend_id) {
        return Err(VoiceConfigError::BackendNotConfigured {
            role: role.as_str(),
            backend_id: backend_id.to_string(),
        });
    }
    Ok(())
}

/// Return whether an ASR backend id is available in the default build.
pub fn is_supported_asr_backend_id(backend_id: &str) -> bool {
    matches!(
        backend_id,
        FIXTURE_ASR_ID
            | WHISPER_LOCAL_BACKEND_ID
            | SHERPA_ONNX_STREAMING_ASR_ID
            | NVIDIA_NEMOTRON_STREAMING_ASR_ID
            | NVIDIA_PARAKEET_UNIFIED_STREAMING_ASR_ID
            | SHERPA_ONNX_OFFLINE_TRANSDUCER_ASR_ID
            | NVIDIA_PARAKEET_TDT_ASR_ID
    )
}

/// Return whether a TTS backend id is available in the default build.
pub fn is_supported_tts_backend_id(backend_id: &str) -> bool {
    matches!(
        backend_id,
        FIXTURE_TTS_ID
            | SYSTEM_TTS_ID
            | PIPER_TTS_ID
            | SHERPA_ONNX_TTS_ID
            | KOKORO_TTS_ID
            | KITTEN_TTS_ID
    )
}

/// Return whether a VAD backend id is available in the default build.
pub fn is_supported_vad_backend_id(backend_id: &str) -> bool {
    matches!(backend_id, FIXTURE_VAD_ID | THRESHOLD_VAD_ID | ONNX_VAD_ID)
}

#[derive(Debug, Deserialize)]
struct RawRootConfig {
    voice: Option<RawVoiceConfig>,
}

#[derive(Debug, Deserialize)]
struct RawVoiceConfig {
    enabled: Option<bool>,
    pipeline: Option<RawVoicePipelineConfig>,
    backends: Option<RawVoiceBackendsConfig>,
    privacy: Option<VoicePrivacyConfig>,
}

#[derive(Debug, Default, Deserialize)]
struct RawVoicePipelineConfig {
    default_asr: Option<String>,
    default_tts: Option<String>,
    default_vad: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct RawVoiceBackendsConfig {
    #[serde(default)]
    asr: Vec<VoiceBackendDefinition>,
    #[serde(default)]
    tts: Vec<VoiceBackendDefinition>,
    #[serde(default)]
    vad: Vec<VoiceBackendDefinition>,
}

impl From<RawVoiceBackendsConfig> for VoiceBackendsConfig {
    fn from(raw: RawVoiceBackendsConfig) -> Self {
        Self {
            asr: raw.asr,
            tts: raw.tts,
            vad: raw.vad,
        }
    }
}
