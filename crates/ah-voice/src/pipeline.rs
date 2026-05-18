// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Minimal voice pipeline composition over L1 backend contracts.

use crate::Result;
use crate::backend::{
    AsrBackend, AudioInput, TtsBackend, VadBackend, VoicePipeline, VoicePipelineCapabilities,
    VoicePipelineOptions, VoicePipelineOutput,
};
use async_trait::async_trait;
use std::sync::Arc;

/// Registry-backed pipeline for one complete voice prompt.
pub struct BackendVoicePipeline {
    id: String,
    asr: Arc<dyn AsrBackend>,
    tts: Option<Arc<dyn TtsBackend>>,
    vad: Option<Arc<dyn VadBackend>>,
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
        }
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
        let vad = if let Some(vad_backend) = &self.vad {
            Some(vad_backend.detect(input.clone(), options.vad).await?)
        } else {
            None
        };
        let transcript = self.asr.transcribe(input, options.asr).await?;
        Ok(VoicePipelineOutput { transcript, vad })
    }
}
