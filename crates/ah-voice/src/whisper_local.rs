// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Local Whisper transcription via whisper-rs (whisper.cpp bindings).

use crate::backend::{AsrBackend, AsrCapabilities, AsrOptions, AudioFormat, AudioInput};
use crate::config::VoiceBackendDefinition;
use crate::model_manager::{self, WhisperModel, WhisperModelMetadata};
#[cfg(feature = "local-whisper")]
use crate::recorder::AudioRecorder;
use crate::transcript::Transcript;
#[cfg(feature = "local-whisper")]
use crate::transcript::{TranscriptSegment, TranscriptTiming};
use crate::transcription::TranscriptionProvider;
use crate::{Result, VoiceError};
use async_trait::async_trait;
#[cfg(feature = "local-whisper")]
use sha2::{Digest, Sha256};
#[cfg(feature = "local-whisper")]
use std::io::Read;
use std::path::{Path, PathBuf};
use std::str::FromStr;
#[cfg(test)]
use std::sync::Mutex;
#[cfg(feature = "local-whisper")]
use std::time::Instant;
#[cfg(feature = "local-whisper")]
use tracing::debug;

pub const WHISPER_LOCAL_BACKEND_ID: &str = "whisper-local";

#[cfg(test)]
static PROVIDER_CONSTRUCTION_ATTEMPTS: Mutex<Vec<(WhisperModel, Option<PathBuf>)>> =
    Mutex::new(Vec::new());

/// Configuration for the local Whisper ASR provider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WhisperLocalOptions {
    pub model: WhisperModel,
    pub cache_dir: Option<PathBuf>,
    pub language: Option<String>,
    pub prompt: Option<String>,
    pub context_hints: Vec<String>,
}

impl Default for WhisperLocalOptions {
    fn default() -> Self {
        Self {
            model: WhisperModel::Tiny,
            cache_dir: None,
            language: Some("en".to_string()),
            prompt: None,
            context_hints: Vec::new(),
        }
    }
}

impl WhisperLocalOptions {
    /// Parse Whisper options from a registry backend definition.
    pub fn from_backend_definition(definition: &VoiceBackendDefinition) -> Result<Self> {
        let model = definition
            .model
            .as_deref()
            .map(WhisperModel::from_str)
            .transpose()?
            .unwrap_or(WhisperModel::Tiny);

        Ok(Self {
            model,
            cache_dir: definition.cache_dir.clone(),
            language: definition.language.clone().or_else(|| Some("en".to_string())),
            prompt: definition.prompt.clone(),
            context_hints: definition.context_hints.clone(),
        })
    }

    /// Resolve the model path without loading the model.
    pub fn resolve_model_path(&self) -> Result<PathBuf> {
        match &self.cache_dir {
            Some(cache_dir) => model_manager::ensure_model_in(self.model, cache_dir),
            None => model_manager::ensure_model(self.model),
        }
    }

    #[cfg(feature = "local-whisper")]
    fn effective_language(&self, options: &AsrOptions) -> Option<String> {
        options.language.clone().or_else(|| self.language.clone())
    }

    #[cfg(feature = "local-whisper")]
    fn effective_prompt(&self, options: &AsrOptions) -> Option<String> {
        let mut parts: Vec<&str> = self
            .context_hints
            .iter()
            .map(String::as_str)
            .filter(|hint| !hint.trim().is_empty())
            .collect();
        if let Some(prompt) = self.prompt.as_deref().filter(|prompt| !prompt.trim().is_empty()) {
            parts.push(prompt);
        }
        if let Some(prompt) = options.prompt.as_deref().filter(|prompt| !prompt.trim().is_empty()) {
            parts.push(prompt);
        }

        (!parts.is_empty()).then(|| parts.join("\n"))
    }
}

/// Local Whisper transcription provider.
pub struct WhisperLocalProvider {
    options: WhisperLocalOptions,
    model_path: PathBuf,
    model_metadata: Option<&'static WhisperModelMetadata>,
    #[cfg(feature = "local-whisper")]
    ctx: whisper_rs::WhisperContext,
}

impl WhisperLocalProvider {
    /// Create a provider from a model file path.
    pub fn new(model_path: &Path) -> Result<Self> {
        let metadata = model_metadata_for_path(model_path);
        let mut options = WhisperLocalOptions::default();
        if let Some(metadata) = metadata {
            options.model = WhisperModel::from_str(metadata.id)?;
        }
        Self::new_with_options_and_model_path(options, model_path, metadata)
    }

    /// Create a provider from registry-backed options.
    pub fn from_options(options: WhisperLocalOptions) -> Result<Self> {
        record_provider_construction_attempt(&options);
        let model_path = options.resolve_model_path()?;
        let metadata = model_manager::model_metadata(options.model);
        Self::new_with_options_and_model_path(options, &model_path, metadata)
    }

    /// Create a provider from one registry backend definition.
    pub fn from_backend_definition(definition: &VoiceBackendDefinition) -> Result<Self> {
        let options = WhisperLocalOptions::from_backend_definition(definition)?;
        Self::from_options(options)
    }

    /// Return the configured model path.
    pub fn model_path(&self) -> &Path {
        &self.model_path
    }

    /// Return the configured model metadata, when the path came from the manifest.
    pub fn model_metadata(&self) -> Option<&'static WhisperModelMetadata> {
        self.model_metadata
    }

    #[cfg(feature = "local-whisper")]
    fn new_with_options_and_model_path(
        options: WhisperLocalOptions,
        model_path: &Path,
        model_metadata: Option<&'static WhisperModelMetadata>,
    ) -> Result<Self> {
        whisper_rs::install_logging_hooks();
        if let Some(metadata) = model_metadata {
            verify_model_checksum(model_path, metadata)?;
        }

        let ctx = whisper_rs::WhisperContext::new_with_params(
            model_path,
            whisper_rs::WhisperContextParameters::default(),
        )
        .map_err(|e| VoiceError::Model(format!("Failed to load Whisper model: {e}")))?;

        Ok(Self {
            options,
            model_path: model_path.to_path_buf(),
            model_metadata,
            ctx,
        })
    }

    #[cfg(not(feature = "local-whisper"))]
    fn new_with_options_and_model_path(
        options: WhisperLocalOptions,
        model_path: &Path,
        model_metadata: Option<&'static WhisperModelMetadata>,
    ) -> Result<Self> {
        let _ = options;
        let _ = model_path;
        let _ = model_metadata;
        Err(VoiceError::Model(
            "Whisper local backend requires the 'local-whisper' feature. Build with: cargo build --features ah-voice/local-whisper".to_string(),
        ))
    }

    fn capabilities_for_options(&self) -> AsrCapabilities {
        AsrCapabilities {
            backend_id: WHISPER_LOCAL_BACKEND_ID.to_string(),
            languages: self
                .options
                .language
                .iter()
                .cloned()
                .chain(std::iter::once("auto".to_string()))
                .collect(),
            streaming: false,
            segment_timestamps: true,
            word_timestamps: false,
            confidence: false,
            requires_model: true,
            deterministic: false,
        }
    }

    fn transcribe_wav_with_options(
        &self,
        wav_data: &[u8],
        options: AsrOptions,
    ) -> Result<Transcript> {
        self.transcribe_wav_impl(wav_data, options)
    }

    #[cfg(feature = "local-whisper")]
    fn transcribe_wav_impl(&self, wav_data: &[u8], options: AsrOptions) -> Result<Transcript> {
        let started_at = Instant::now();
        let (samples, sample_rate) = AudioRecorder::decode_wav(wav_data)?;

        debug!(samples = samples.len(), "Transcribing audio");

        let mut state = self.ctx.create_state().map_err(|e| {
            VoiceError::Transcription(format!("Failed to create Whisper state: {e}"))
        })?;

        let language = self.options.effective_language(&options);
        let prompt = self.options.effective_prompt(&options);
        let mut params =
            whisper_rs::FullParams::new(whisper_rs::SamplingStrategy::Greedy { best_of: 1 });
        match language.as_deref() {
            Some("auto") | None => params.set_language(None),
            Some(language) => params.set_language(Some(language)),
        }
        if let Some(prompt) = prompt.as_deref() {
            params.set_initial_prompt(prompt);
        }
        params.set_print_special(false);
        params.set_print_progress(false);
        params.set_print_realtime(false);
        params.set_print_timestamps(false);

        state
            .full(params, &samples)
            .map_err(|e| VoiceError::Transcription(format!("Whisper inference failed: {e}")))?;

        let language = language.filter(|language| language != "auto").or_else(|| {
            whisper_rs::get_lang_str(state.full_lang_id_from_state()).map(str::to_string)
        });
        let segments = extract_segments(&state, language.clone());
        let text = segments
            .iter()
            .map(|segment| segment.text.as_str())
            .collect::<Vec<_>>()
            .join("")
            .trim()
            .to_string();

        debug!(text_len = text.len(), "Transcription complete");
        Ok(Transcript {
            text,
            segments,
            language,
            confidence: None,
            timing: TranscriptTiming {
                audio_duration_ms: audio_duration_ms(samples.len(), sample_rate),
                processing_duration_ms: Some(started_at.elapsed().as_millis() as u64),
            },
            backend_id: self.backend_id().to_string(),
        })
    }

    #[cfg(not(feature = "local-whisper"))]
    fn transcribe_wav_impl(&self, _wav_data: &[u8], _options: AsrOptions) -> Result<Transcript> {
        Err(VoiceError::Model(
            "Whisper local backend requires the 'local-whisper' feature. Build with: cargo build --features ah-voice/local-whisper".to_string(),
        ))
    }
}

#[cfg(test)]
fn record_provider_construction_attempt(options: &WhisperLocalOptions) {
    PROVIDER_CONSTRUCTION_ATTEMPTS
        .lock()
        .expect("lock Whisper provider construction attempts")
        .push((options.model, options.cache_dir.clone()));
}

#[cfg(not(test))]
fn record_provider_construction_attempt(_options: &WhisperLocalOptions) {}

#[cfg(test)]
pub(crate) fn provider_construction_attempts_for_cache_dir(cache_dir: &Path) -> usize {
    PROVIDER_CONSTRUCTION_ATTEMPTS
        .lock()
        .expect("lock Whisper provider construction attempts")
        .iter()
        .filter(|(_, attempt_cache_dir)| attempt_cache_dir.as_deref() == Some(cache_dir))
        .count()
}

impl TranscriptionProvider for WhisperLocalProvider {
    fn backend_id(&self) -> &str {
        WHISPER_LOCAL_BACKEND_ID
    }

    fn transcribe(&self, wav_data: &[u8]) -> Result<String> {
        Ok(self.transcribe_structured(wav_data)?.text)
    }

    fn transcribe_structured(&self, wav_data: &[u8]) -> Result<Transcript> {
        self.transcribe_wav_with_options(wav_data, AsrOptions::default())
    }
}

#[async_trait]
impl AsrBackend for WhisperLocalProvider {
    fn id(&self) -> &str {
        WHISPER_LOCAL_BACKEND_ID
    }

    fn capabilities(&self) -> AsrCapabilities {
        self.capabilities_for_options()
    }

    async fn transcribe(&self, input: AudioInput, options: AsrOptions) -> Result<Transcript> {
        if input.format != AudioFormat::Wav {
            return Err(VoiceError::Transcription(format!(
                "Whisper local backend supports WAV input only; got {:?}",
                input.format
            )));
        }
        self.transcribe_wav_with_options(&input.data, options)
    }
}

fn model_metadata_for_path(model_path: &Path) -> Option<&'static WhisperModelMetadata> {
    let filename = model_path.file_name()?.to_str()?;
    model_manager::model_manifest()
        .iter()
        .find(|metadata| metadata.filename == filename)
}

#[cfg(feature = "local-whisper")]
fn verify_model_checksum(model_path: &Path, metadata: &WhisperModelMetadata) -> Result<()> {
    let mut file = std::fs::File::open(model_path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0_u8; 64 * 1024];
    loop {
        let read = file.read(&mut buf)?;
        if read == 0 {
            break;
        }
        hasher.update(&buf[..read]);
    }
    let actual = format!("{:x}", hasher.finalize());
    if actual != metadata.sha256 {
        return Err(VoiceError::Model(format!(
            "Whisper model '{}' checksum mismatch at {}: expected {}, got {}",
            metadata.id,
            model_path.display(),
            metadata.sha256,
            actual
        )));
    }
    Ok(())
}

#[cfg(feature = "local-whisper")]
fn extract_segments(
    state: &whisper_rs::WhisperState,
    language: Option<String>,
) -> Vec<TranscriptSegment> {
    let mut segments = Vec::new();
    for i in 0..state.full_n_segments() {
        if let Some(segment) = state.get_segment(i) {
            match segment.to_str() {
                Ok(s) => {
                    segments.push(TranscriptSegment {
                        text: s.to_string(),
                        start_ms: centiseconds_to_millis(segment.start_timestamp()),
                        end_ms: centiseconds_to_millis(segment.end_timestamp()),
                        language: language.clone(),
                        confidence: None,
                    });
                }
                Err(e) => {
                    tracing::warn!(segment = i, error = %e, "Skipping segment with invalid text");
                }
            }
        }
    }
    segments
}

#[cfg(feature = "local-whisper")]
fn centiseconds_to_millis(timestamp: i64) -> Option<u64> {
    u64::try_from(timestamp).ok().map(|value| value * 10)
}

#[cfg(feature = "local-whisper")]
fn audio_duration_ms(sample_count: usize, sample_rate: u32) -> Option<u64> {
    if sample_rate == 0 {
        return None;
    }
    Some(((sample_count as u128 * 1_000) / u128::from(sample_rate)) as u64)
}
