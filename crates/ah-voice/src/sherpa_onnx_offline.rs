// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Optional Sherpa ONNX offline ASR backends.
//!
//! The primary target today is NVIDIA Parakeet TDT exported as a Sherpa ONNX
//! offline transducer. See https://k2-fsa.github.io/sherpa/onnx/pretrained_models/offline-transducer/nemo-transducer-models.html
//! and the upstream NVIDIA model card at https://huggingface.co/nvidia/parakeet-tdt-0.6b-v2.

#[cfg(feature = "sherpa-onnx-runtime")]
use crate::backend::AudioFormat;
use crate::backend::{AsrBackend, AsrCapabilities, AsrOptions, AudioInput, BackendAvailability};
use crate::config::VoiceBackendDefinition;
#[cfg(feature = "sherpa-onnx-runtime")]
use crate::recorder::AudioRecorder;
use crate::transcript::Transcript;
#[cfg(feature = "sherpa-onnx-runtime")]
use crate::transcript::{TranscriptSegment, TranscriptTiming};
use crate::{Result, VoiceError};
use async_trait::async_trait;
use std::path::Path;
use std::path::PathBuf;
#[cfg(feature = "sherpa-onnx-runtime")]
use std::time::Instant;

pub const SHERPA_ONNX_OFFLINE_TRANSDUCER_ASR_ID: &str = "sherpa-onnx-offline-transducer";
pub const NVIDIA_PARAKEET_TDT_ASR_ID: &str = "nvidia-parakeet-tdt";

const DEFAULT_SAMPLE_RATE_HZ: u32 = 16_000;
const DEFAULT_PROVIDER: &str = "cpu";
const DEFAULT_DECODING_METHOD: &str = "greedy_search";
const DEFAULT_NEMO_TRANSDUCER_MODEL_TYPE: &str = "nemo_transducer";

/// Configuration for Sherpa ONNX offline transducer ASR models.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SherpaOnnxOfflineTransducerAsrOptions {
    pub backend_id: String,
    pub encoder: Option<PathBuf>,
    pub decoder: Option<PathBuf>,
    pub joiner: Option<PathBuf>,
    pub tokens: Option<PathBuf>,
    pub provider: String,
    pub num_threads: usize,
    pub sample_rate_hz: u32,
    pub decoding_method: String,
    pub language: Option<String>,
    pub model_type: String,
}

impl Default for SherpaOnnxOfflineTransducerAsrOptions {
    fn default() -> Self {
        Self {
            backend_id: SHERPA_ONNX_OFFLINE_TRANSDUCER_ASR_ID.to_string(),
            encoder: None,
            decoder: None,
            joiner: None,
            tokens: None,
            provider: DEFAULT_PROVIDER.to_string(),
            num_threads: 1,
            sample_rate_hz: DEFAULT_SAMPLE_RATE_HZ,
            decoding_method: DEFAULT_DECODING_METHOD.to_string(),
            language: Some("en".to_string()),
            model_type: DEFAULT_NEMO_TRANSDUCER_MODEL_TYPE.to_string(),
        }
    }
}

impl SherpaOnnxOfflineTransducerAsrOptions {
    /// Parse options from a registry backend definition.
    pub fn from_backend_definition(definition: &VoiceBackendDefinition) -> Self {
        let mut options = Self {
            backend_id: definition.id.clone(),
            encoder: definition.encoder.clone(),
            decoder: definition.decoder.clone(),
            joiner: definition.joiner.clone(),
            tokens: definition.tokens.clone(),
            provider: definition.provider.clone().unwrap_or_else(|| DEFAULT_PROVIDER.to_string()),
            num_threads: definition.num_threads.unwrap_or(1).max(1),
            sample_rate_hz: definition.sample_rate_hz.unwrap_or(DEFAULT_SAMPLE_RATE_HZ),
            decoding_method: definition
                .decoding_method
                .clone()
                .unwrap_or_else(|| DEFAULT_DECODING_METHOD.to_string()),
            language: definition.language.clone().or_else(|| Some("en".to_string())),
            model_type: definition
                .model_type
                .clone()
                .unwrap_or_else(|| DEFAULT_NEMO_TRANSDUCER_MODEL_TYPE.to_string()),
        };

        if let Some(model_dir) = definition.model.as_deref().map(PathBuf::from) {
            options.encoder = options
                .encoder
                .or_else(|| candidate_path(&model_dir, &["encoder.onnx", "encoder.int8.onnx"]));
            options.decoder = options
                .decoder
                .or_else(|| candidate_path(&model_dir, &["decoder.onnx", "decoder.int8.onnx"]));
            options.joiner = options
                .joiner
                .or_else(|| candidate_path(&model_dir, &["joiner.onnx", "joiner.int8.onnx"]));
            options.tokens = options.tokens.or_else(|| Some(model_dir.join("tokens.txt")));
        }

        options
    }

    fn availability(&self) -> BackendAvailability {
        #[cfg(not(feature = "sherpa-onnx-runtime"))]
        {
            BackendAvailability::Unavailable {
                reason: "Sherpa ONNX offline ASR support is disabled; rebuild ah-voice with feature sherpa-onnx-runtime".to_string(),
            }
        }

        #[cfg(feature = "sherpa-onnx-runtime")]
        {
            for (label, path) in [
                ("encoder model", self.encoder.as_deref()),
                ("decoder model", self.decoder.as_deref()),
                ("joiner model", self.joiner.as_deref()),
                ("tokens file", self.tokens.as_deref()),
            ] {
                let Some(path) = path else {
                    return BackendAvailability::Unavailable {
                        reason: format!("Sherpa ONNX offline ASR {label} path is not configured"),
                    };
                };
                if !path.is_file() {
                    return BackendAvailability::Unavailable {
                        reason: format!(
                            "Sherpa ONNX offline ASR {label} not found: {}",
                            path.display()
                        ),
                    };
                }
            }

            BackendAvailability::Available
        }
    }
}

/// Sherpa ONNX offline transducer backend.
#[derive(Debug, Clone)]
pub struct SherpaOnnxOfflineTransducerAsrBackend {
    options: SherpaOnnxOfflineTransducerAsrOptions,
}

impl SherpaOnnxOfflineTransducerAsrBackend {
    /// Create a backend from explicit options.
    pub fn new(options: SherpaOnnxOfflineTransducerAsrOptions) -> Self {
        Self { options }
    }

    /// Create a backend from validated voice config.
    pub fn from_backend_definition(definition: &VoiceBackendDefinition) -> Self {
        Self::new(SherpaOnnxOfflineTransducerAsrOptions::from_backend_definition(definition))
    }

    /// Return the configured options.
    pub fn options(&self) -> &SherpaOnnxOfflineTransducerAsrOptions {
        &self.options
    }
}

#[async_trait]
impl AsrBackend for SherpaOnnxOfflineTransducerAsrBackend {
    fn id(&self) -> &str {
        &self.options.backend_id
    }

    fn capabilities(&self) -> AsrCapabilities {
        AsrCapabilities {
            backend_id: self.options.backend_id.clone(),
            languages: self.options.language.iter().cloned().collect(),
            streaming: false,
            segment_timestamps: true,
            word_timestamps: false,
            confidence: false,
            requires_model: true,
            deterministic: false,
        }
    }

    fn availability(&self) -> BackendAvailability {
        self.options.availability()
    }

    async fn transcribe(&self, input: AudioInput, _options: AsrOptions) -> Result<Transcript> {
        ensure_available(&self.availability())?;

        #[cfg(feature = "sherpa-onnx-runtime")]
        {
            let started_at = Instant::now();
            let (samples, sample_rate_hz) = decode_audio_input(&input)?;
            let duration_ms = samples_to_duration_ms(samples.len(), sample_rate_hz);
            let mut config = sherpa_onnx::OfflineRecognizerConfig::default();
            config.feat_config.sample_rate = self.options.sample_rate_hz as i32;
            config.model_config.transducer = sherpa_onnx::OfflineTransducerModelConfig {
                encoder: path_to_string(self.options.encoder.as_deref())?,
                decoder: path_to_string(self.options.decoder.as_deref())?,
                joiner: path_to_string(self.options.joiner.as_deref())?,
            };
            config.model_config.tokens = path_to_string(self.options.tokens.as_deref())?;
            config.model_config.provider = Some(self.options.provider.clone());
            config.model_config.num_threads =
                self.options.num_threads.min(i32::MAX as usize) as i32;
            config.model_config.model_type = Some(self.options.model_type.clone());
            config.decoding_method = Some(self.options.decoding_method.clone());

            let recognizer = sherpa_onnx::OfflineRecognizer::create(&config).ok_or_else(|| {
                VoiceError::Model("failed to create Sherpa ONNX offline recognizer".to_string())
            })?;
            let stream = recognizer.create_stream();
            stream.accept_waveform(sample_rate_hz as i32, &samples);
            recognizer.decode(&stream);
            let result = stream.get_result().ok_or_else(|| {
                VoiceError::Transcription(
                    "Sherpa ONNX offline ASR finished without a transcript".to_string(),
                )
            })?;

            let text = result.text;
            let segments = if text.trim().is_empty() {
                Vec::new()
            } else {
                vec![TranscriptSegment {
                    text: text.clone(),
                    start_ms: Some(0),
                    end_ms: Some(duration_ms),
                    language: self.options.language.clone(),
                    confidence: None,
                }]
            };

            return Ok(Transcript {
                text,
                segments,
                language: self.options.language.clone(),
                confidence: None,
                timing: TranscriptTiming {
                    audio_duration_ms: Some(duration_ms),
                    processing_duration_ms: Some(started_at.elapsed().as_millis() as u64),
                },
                backend_id: self.options.backend_id.clone(),
            });
        }

        #[cfg(not(feature = "sherpa-onnx-runtime"))]
        {
            let _ = input;
            Err(VoiceError::Model(
                "Sherpa ONNX offline ASR support is disabled".to_string(),
            ))
        }
    }
}

pub fn is_sherpa_onnx_offline_transducer_asr_id(backend_id: &str) -> bool {
    matches!(
        backend_id,
        SHERPA_ONNX_OFFLINE_TRANSDUCER_ASR_ID | NVIDIA_PARAKEET_TDT_ASR_ID
    )
}

fn candidate_path(model_dir: &Path, candidates: &[&str]) -> Option<PathBuf> {
    candidates
        .iter()
        .map(|candidate| model_dir.join(candidate))
        .find(|path| path.is_file())
        .or_else(|| candidates.first().map(|candidate| model_dir.join(candidate)))
}

fn ensure_available(availability: &BackendAvailability) -> Result<()> {
    match availability {
        BackendAvailability::Available => Ok(()),
        BackendAvailability::Unavailable { reason } => Err(VoiceError::Model(format!(
            "Sherpa ONNX offline ASR unavailable: {reason}"
        ))),
    }
}

#[cfg(feature = "sherpa-onnx-runtime")]
fn decode_audio_input(input: &AudioInput) -> Result<(Vec<f32>, u32)> {
    match input.format {
        AudioFormat::Wav => AudioRecorder::decode_wav(&input.data),
        AudioFormat::PcmF32 => {
            if !input.data.len().is_multiple_of(4) {
                return Err(VoiceError::Recording(
                    "PCM f32 audio length must be a multiple of 4 bytes".to_string(),
                ));
            }
            let samples = input
                .data
                .chunks_exact(4)
                .map(|chunk| f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
                .collect();
            Ok((
                samples,
                input.sample_rate_hz.unwrap_or(DEFAULT_SAMPLE_RATE_HZ),
            ))
        }
        AudioFormat::PcmI16 => {
            if !input.data.len().is_multiple_of(2) {
                return Err(VoiceError::Recording(
                    "PCM i16 audio length must be a multiple of 2 bytes".to_string(),
                ));
            }
            let samples = input
                .data
                .chunks_exact(2)
                .map(|chunk| {
                    let sample = i16::from_le_bytes([chunk[0], chunk[1]]);
                    f32::from(sample) / f32::from(i16::MAX)
                })
                .collect();
            Ok((
                samples,
                input.sample_rate_hz.unwrap_or(DEFAULT_SAMPLE_RATE_HZ),
            ))
        }
    }
}

#[cfg(feature = "sherpa-onnx-runtime")]
fn path_to_string(path: Option<&Path>) -> Result<Option<String>> {
    path.map(|path| {
        path.to_str().map(ToString::to_string).ok_or_else(|| {
            VoiceError::Config(format!("path is not valid UTF-8: {}", path.display()))
        })
    })
    .transpose()
}

#[cfg(feature = "sherpa-onnx-runtime")]
fn samples_to_duration_ms(samples: usize, sample_rate_hz: u32) -> u64 {
    if sample_rate_hz == 0 {
        return 0;
    }
    ((samples as u128 * 1_000) / u128::from(sample_rate_hz)) as u64
}
