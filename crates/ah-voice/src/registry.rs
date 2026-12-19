// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Voice backend registry.

use crate::backend::{AsrBackend, DialogueBackend, TtsBackend, VadBackend};
use crate::config::{VoiceConfig, VoiceConfigError};
use crate::fixtures::{
    FIXTURE_ASR_ID, FIXTURE_TTS_ID, FIXTURE_VAD_ID, FixtureAsrBackend, FixtureTtsBackend,
    FixtureVadBackend,
};
use crate::sherpa_onnx_offline::{
    SherpaOnnxOfflineTransducerAsrBackend, is_sherpa_onnx_offline_transducer_asr_id,
};
use crate::sherpa_onnx_streaming::{
    SherpaOnnxStreamingAsrBackend, is_sherpa_onnx_streaming_asr_id,
};
use crate::sherpa_onnx_tts::{SherpaOnnxTtsBackend, is_sherpa_onnx_tts_id};
use crate::tts::{PIPER_TTS_ID, PiperTtsBackend, SYSTEM_TTS_ID, SystemTtsBackend};
use crate::vad::{ONNX_VAD_ID, OnnxVadBackend, THRESHOLD_VAD_ID, ThresholdVadBackend};
use crate::whisper_local::{WHISPER_LOCAL_BACKEND_ID, WhisperLocalProvider};
use std::collections::BTreeMap;
use std::sync::Arc;

/// Registry of configured voice backends.
#[derive(Default)]
pub struct VoiceBackendRegistry {
    asr: BTreeMap<String, Arc<dyn AsrBackend>>,
    tts: BTreeMap<String, Arc<dyn TtsBackend>>,
    vad: BTreeMap<String, Arc<dyn VadBackend>>,
}

impl VoiceBackendRegistry {
    /// Create an empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Create a registry containing deterministic fixture backends.
    pub fn with_fixture_backends() -> Self {
        let mut registry = Self::new();
        registry.register_asr(FixtureAsrBackend::default());
        registry.register_tts(FixtureTtsBackend::default());
        registry.register_vad(FixtureVadBackend::default());
        registry
    }

    /// Create a registry from validated voice config.
    pub fn from_config(config: &VoiceConfig) -> std::result::Result<Self, VoiceConfigError> {
        let mut registry = Self::new();

        for backend in &config.backends.asr {
            if backend.kind.as_deref() == Some(crate::OPENAI_AUDIO_HTTP_KIND) {
                registry.register_asr(server_asr(backend)?);
                continue;
            }
            match backend.id.as_str() {
                FIXTURE_ASR_ID => registry.register_asr(if backend.transcripts.is_empty() {
                    backend
                        .transcript
                        .as_deref()
                        .map(FixtureAsrBackend::with_default_text)
                        .unwrap_or_default()
                } else {
                    FixtureAsrBackend::with_transcript_sequence(backend.transcripts.clone())
                }),
                WHISPER_LOCAL_BACKEND_ID => {
                    let provider =
                        WhisperLocalProvider::from_backend_definition(backend).map_err(|err| {
                            VoiceConfigError::BackendInitialization {
                                role: "asr",
                                backend_id: backend.id.clone(),
                                message: err.to_string(),
                            }
                        })?;
                    registry.register_asr(provider);
                }
                id if is_sherpa_onnx_streaming_asr_id(id) => registry.register_asr(
                    SherpaOnnxStreamingAsrBackend::from_backend_definition(backend),
                ),
                id if is_sherpa_onnx_offline_transducer_asr_id(id) => registry.register_asr(
                    SherpaOnnxOfflineTransducerAsrBackend::from_backend_definition(backend),
                ),
                id => {
                    return Err(VoiceConfigError::UnsupportedBackendId {
                        role: "asr",
                        backend_id: id.to_string(),
                    });
                }
            }
        }

        registry.register_tts_backends(config)?;

        for backend in &config.backends.vad {
            match backend.id.as_str() {
                FIXTURE_VAD_ID => registry.register_vad(FixtureVadBackend::default()),
                THRESHOLD_VAD_ID => registry.register_vad(ThresholdVadBackend::default()),
                ONNX_VAD_ID => registry
                    .register_vad(OnnxVadBackend::new(backend.model.clone().map(Into::into))),
                id => {
                    return Err(VoiceConfigError::UnsupportedBackendId {
                        role: "vad",
                        backend_id: id.to_string(),
                    });
                }
            }
        }

        Ok(registry)
    }

    /// Create a registry containing only TTS backends from validated voice
    /// config. This is used by voice-listing commands that must report TTS
    /// availability without initializing unrelated ASR models.
    pub fn tts_from_config(config: &VoiceConfig) -> std::result::Result<Self, VoiceConfigError> {
        let mut registry = Self::new();
        registry.register_tts_backends(config)?;
        Ok(registry)
    }

    /// Register an ASR backend.
    pub fn register_asr<B>(&mut self, backend: B)
    where
        B: AsrBackend + 'static,
    {
        self.asr.insert(backend.id().to_string(), Arc::new(backend));
    }

    /// Register a TTS backend.
    pub fn register_tts<B>(&mut self, backend: B)
    where
        B: TtsBackend + 'static,
    {
        self.tts.insert(backend.id().to_string(), Arc::new(backend));
    }

    /// Register a VAD backend.
    pub fn register_vad<B>(&mut self, backend: B)
    where
        B: VadBackend + 'static,
    {
        self.vad.insert(backend.id().to_string(), Arc::new(backend));
    }

    /// Get an ASR backend by id.
    pub fn asr(&self, backend_id: &str) -> Option<Arc<dyn AsrBackend>> {
        self.asr.get(backend_id).cloned()
    }

    /// Get a TTS backend by id.
    pub fn tts(&self, backend_id: &str) -> Option<Arc<dyn TtsBackend>> {
        self.tts.get(backend_id).cloned()
    }

    /// Return all configured TTS backends in stable id order.
    pub fn tts_backends(&self) -> Vec<Arc<dyn TtsBackend>> {
        self.tts.values().cloned().collect()
    }

    /// Return all configured TTS voices with runtime availability metadata.
    pub fn tts_voices(&self) -> Vec<crate::backend::TtsVoiceInfo> {
        self.tts_backends().into_iter().flat_map(|backend| backend.voices()).collect()
    }

    /// Get a VAD backend by id.
    pub fn vad(&self, backend_id: &str) -> Option<Arc<dyn VadBackend>> {
        self.vad.get(backend_id).cloned()
    }

    fn register_tts_backends(
        &mut self,
        config: &VoiceConfig,
    ) -> std::result::Result<(), VoiceConfigError> {
        for backend in &config.backends.tts {
            if backend.kind.as_deref() == Some(crate::OPENAI_AUDIO_HTTP_KIND) {
                self.register_tts(server_tts(backend)?);
                continue;
            }
            match backend.id.as_str() {
                FIXTURE_TTS_ID => self.register_tts(FixtureTtsBackend::default()),
                SYSTEM_TTS_ID => {
                    self.register_tts(SystemTtsBackend::from_backend_definition(backend))
                }
                PIPER_TTS_ID => {
                    self.register_tts(PiperTtsBackend::from_backend_definition(backend))
                }
                id if is_sherpa_onnx_tts_id(id) => {
                    self.register_tts(SherpaOnnxTtsBackend::from_backend_definition(backend))
                }
                id => {
                    return Err(VoiceConfigError::UnsupportedBackendId {
                        role: "tts",
                        backend_id: id.to_string(),
                    });
                }
            }
        }

        Ok(())
    }
}

fn server_init_error(role: &'static str, backend_id: &str, message: String) -> VoiceConfigError {
    VoiceConfigError::BackendInitialization {
        role,
        backend_id: backend_id.to_string(),
        message,
    }
}

#[cfg(feature = "openai-audio-http")]
fn server_asr(
    backend: &crate::config::VoiceBackendDefinition,
) -> std::result::Result<crate::http_backends::OpenAiAudioAsrBackend, VoiceConfigError> {
    crate::http_backends::OpenAiAudioAsrBackend::from_backend_definition(backend)
        .map_err(|message| server_init_error("asr", &backend.id, message))
}

#[cfg(feature = "openai-audio-http")]
fn server_tts(
    backend: &crate::config::VoiceBackendDefinition,
) -> std::result::Result<crate::http_backends::OpenAiAudioTtsBackend, VoiceConfigError> {
    crate::http_backends::OpenAiAudioTtsBackend::from_backend_definition(backend)
        .map_err(|message| server_init_error("tts", &backend.id, message))
}

#[cfg(not(feature = "openai-audio-http"))]
fn server_asr(
    backend: &crate::config::VoiceBackendDefinition,
) -> std::result::Result<crate::fixtures::FixtureAsrBackend, VoiceConfigError> {
    Err(server_init_error(
        "asr",
        &backend.id,
        format!(
            "this build has no {} support (feature openai-audio-http)",
            crate::OPENAI_AUDIO_HTTP_KIND
        ),
    ))
}

#[cfg(not(feature = "openai-audio-http"))]
fn server_tts(
    backend: &crate::config::VoiceBackendDefinition,
) -> std::result::Result<crate::fixtures::FixtureTtsBackend, VoiceConfigError> {
    Err(server_init_error(
        "tts",
        &backend.id,
        format!(
            "this build has no {} support (feature openai-audio-http)",
            crate::OPENAI_AUDIO_HTTP_KIND
        ),
    ))
}

/// Builds the dialogue backend `backend_id` declared in
/// `[[voice.backends.dialogue]]` (Voice-Backend-System.md). Only the
/// `realtime-ws` kind is implemented; another kind is an error naming it.
pub fn dialogue_from_config(
    config: &VoiceConfig,
    backend_id: &str,
) -> std::result::Result<Arc<dyn DialogueBackend>, VoiceConfigError> {
    let backend =
        config.backends.dialogue.iter().find(|b| b.id == backend_id).ok_or_else(|| {
            VoiceConfigError::BackendNotConfigured {
                role: "dialogue",
                backend_id: backend_id.to_string(),
            }
        })?;
    match backend.kind.as_deref() {
        Some(crate::REALTIME_WS_KIND) => realtime_dialogue(backend),
        other => Err(server_init_error(
            "dialogue",
            backend_id,
            format!(
                "dialogue backends of kind {other:?} are not implemented; {} is",
                crate::REALTIME_WS_KIND
            ),
        )),
    }
}

#[cfg(feature = "realtime-ws")]
fn realtime_dialogue(
    backend: &crate::config::VoiceBackendDefinition,
) -> std::result::Result<Arc<dyn DialogueBackend>, VoiceConfigError> {
    crate::realtime_ws::RealtimeWsDialogueBackend::from_backend_definition(backend)
        .map(|b| Arc::new(b) as Arc<dyn DialogueBackend>)
        .map_err(|message| server_init_error("dialogue", &backend.id, message))
}

#[cfg(not(feature = "realtime-ws"))]
fn realtime_dialogue(
    backend: &crate::config::VoiceBackendDefinition,
) -> std::result::Result<Arc<dyn DialogueBackend>, VoiceConfigError> {
    Err(server_init_error(
        "dialogue",
        &backend.id,
        format!(
            "this build has no {} support (feature realtime-ws)",
            crate::REALTIME_WS_KIND
        ),
    ))
}
