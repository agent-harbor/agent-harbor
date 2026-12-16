// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Optional Sherpa ONNX local TTS backend.
//!
//! This wraps the Sherpa ONNX offline TTS runtime for higher-quality local
//! candidates such as Kokoro and KittenTTS. Upstream model notes live at
//! https://k2-fsa.github.io/sherpa/onnx/tts/pretrained_models/kokoro.html and
//! https://k2-fsa.github.io/sherpa/onnx/tts/pretrained_models/kitten.html.
//!
//! A Kokoro voice name resolves to a speaker ID through the speaker table of
//! the release the configured model belongs to (`crate::kokoro_speakers`):
//! the releases number their speakers differently.

use crate::backend::{
    AudioFormat, AudioOutput, BackendAvailability, TtsBackend, TtsCapabilities, TtsOptions,
};
use crate::config::VoiceBackendDefinition;
use crate::kokoro_speakers::{KOKORO_FALLBACK_RELEASE, KokoroRelease};
#[cfg(feature = "sherpa-onnx-runtime")]
use crate::recorder::AudioRecorder;
use crate::{Result, VoiceError};
use async_trait::async_trait;
#[cfg(feature = "sherpa-onnx-runtime")]
use std::path::Path;
use std::path::PathBuf;
#[cfg(feature = "sherpa-onnx-runtime")]
use std::time::Instant;

pub const SHERPA_ONNX_TTS_ID: &str = "sherpa-onnx-tts";
pub const KOKORO_TTS_ID: &str = "kokoro";
pub const KITTEN_TTS_ID: &str = "kitten";

const DEFAULT_PROVIDER: &str = "cpu";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SherpaOnnxTtsFamily {
    Kokoro,
    Kitten,
}

impl SherpaOnnxTtsFamily {
    fn from_definition(definition: &VoiceBackendDefinition) -> Self {
        match definition.id.as_str() {
            KITTEN_TTS_ID => Self::Kitten,
            KOKORO_TTS_ID => Self::Kokoro,
            _ => match definition.model_family.as_deref() {
                Some("kitten") | Some("kitten-tts") => Self::Kitten,
                _ => Self::Kokoro,
            },
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Kokoro => "kokoro",
            Self::Kitten => "kitten",
        }
    }
}

/// Configuration for Sherpa ONNX offline TTS models.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SherpaOnnxTtsOptions {
    pub backend_id: String,
    pub family: String,
    pub model: Option<PathBuf>,
    pub voices: Option<PathBuf>,
    pub tokens: Option<PathBuf>,
    pub data_dir: Option<PathBuf>,
    pub lexicon: Option<PathBuf>,
    pub dict_dir: Option<PathBuf>,
    pub provider: String,
    pub num_threads: usize,
    pub voice: Option<String>,
    pub speaker_id: i32,
    pub language: Option<String>,
}

impl SherpaOnnxTtsOptions {
    /// Parse options from a registry backend definition.
    pub fn from_backend_definition(definition: &VoiceBackendDefinition) -> Self {
        let family = SherpaOnnxTtsFamily::from_definition(definition);
        let model_path = definition.model.as_deref().map(PathBuf::from);
        let model_dir = model_path.as_deref().and_then(model_dir_from_definition);
        let default_voice = match family {
            SherpaOnnxTtsFamily::Kokoro => {
                Some(kokoro_release(model_path.as_deref()).default_voice.to_string())
            }
            SherpaOnnxTtsFamily::Kitten => Some("expr-voice-2-f".to_string()),
        };

        // An explicit `speaker_id` wins over the voice name; the shipped
        // config sets both, and tests/kokoro_speaker_map.rs holds them to the
        // model's speaker table.
        let voice = definition.voice.clone().or(default_voice);
        let speaker_id = definition
            .speaker_id
            .or_else(|| {
                voice
                    .as_deref()
                    .and_then(|voice| resolve_speaker_id(family, model_path.as_deref(), voice))
            })
            .unwrap_or(0);

        Self {
            backend_id: definition.id.clone(),
            family: family.as_str().to_string(),
            model: model_path
                .as_ref()
                .filter(|path| model_path_looks_like_file(path))
                .cloned()
                .or_else(|| model_dir.as_ref().map(|dir| dir.join("model.onnx"))),
            voices: definition
                .voices
                .clone()
                .or_else(|| model_dir.as_ref().map(|dir| dir.join("voices.bin"))),
            tokens: definition
                .tokens
                .clone()
                .or_else(|| model_dir.as_ref().map(|dir| dir.join("tokens.txt"))),
            data_dir: definition
                .data_dir
                .clone()
                .or_else(|| model_dir.as_ref().map(|dir| dir.join("espeak-ng-data"))),
            lexicon: definition.lexicon.clone().or_else(|| {
                model_dir.as_ref().and_then(|dir| {
                    ["lexicon-us-en.txt", "lexicon.txt", "lexicon-gb-en.txt"]
                        .iter()
                        .map(|name| dir.join(name))
                        .find(|path| path.is_file())
                        .or_else(|| Some(dir.join("lexicon-us-en.txt")))
                })
            }),
            dict_dir: definition.dict_dir.clone(),
            provider: definition.provider.clone().unwrap_or_else(|| DEFAULT_PROVIDER.to_string()),
            num_threads: definition.num_threads.unwrap_or(1).max(1),
            voice,
            speaker_id,
            language: definition.language.clone().or_else(|| Some("en".to_string())),
        }
    }

    #[cfg(feature = "sherpa-onnx-runtime")]
    fn family(&self) -> SherpaOnnxTtsFamily {
        match self.family.as_str() {
            "kitten" | "kitten-tts" => SherpaOnnxTtsFamily::Kitten,
            _ => SherpaOnnxTtsFamily::Kokoro,
        }
    }

    fn availability(&self) -> BackendAvailability {
        #[cfg(not(feature = "sherpa-onnx-runtime"))]
        {
            BackendAvailability::Unavailable {
                reason: "Sherpa ONNX TTS support is disabled; rebuild ah-voice with feature sherpa-onnx-runtime".to_string(),
            }
        }

        #[cfg(feature = "sherpa-onnx-runtime")]
        {
            for (label, path) in [
                ("model", self.model.as_deref()),
                ("voices file", self.voices.as_deref()),
                ("tokens file", self.tokens.as_deref()),
                ("data directory", self.data_dir.as_deref()),
            ] {
                let Some(path) = path else {
                    return BackendAvailability::Unavailable {
                        reason: format!("Sherpa ONNX TTS {label} path is not configured"),
                    };
                };
                if label == "data directory" {
                    if !path.is_dir() {
                        return BackendAvailability::Unavailable {
                            reason: format!(
                                "Sherpa ONNX TTS {label} not found: {}",
                                path.display()
                            ),
                        };
                    }
                } else if !path.is_file() {
                    return BackendAvailability::Unavailable {
                        reason: format!("Sherpa ONNX TTS {label} not found: {}", path.display()),
                    };
                }
            }

            BackendAvailability::Available
        }
    }
}

/// Sherpa ONNX local TTS backend.
#[derive(Debug, Clone)]
pub struct SherpaOnnxTtsBackend {
    options: SherpaOnnxTtsOptions,
}

impl SherpaOnnxTtsBackend {
    /// Create a backend from explicit options.
    pub fn new(options: SherpaOnnxTtsOptions) -> Self {
        Self { options }
    }

    /// Create a backend from validated voice config.
    pub fn from_backend_definition(definition: &VoiceBackendDefinition) -> Self {
        Self::new(SherpaOnnxTtsOptions::from_backend_definition(definition))
    }

    /// Return the configured options.
    pub fn options(&self) -> &SherpaOnnxTtsOptions {
        &self.options
    }
}

#[async_trait]
impl TtsBackend for SherpaOnnxTtsBackend {
    fn id(&self) -> &str {
        &self.options.backend_id
    }

    fn capabilities(&self) -> TtsCapabilities {
        TtsCapabilities {
            backend_id: self.options.backend_id.clone(),
            voices: vec![self.options.voice.clone().unwrap_or_else(|| {
                format!("{}-sid-{}", self.options.family, self.options.speaker_id)
            })],
            output_formats: vec![AudioFormat::Wav],
            requires_model: true,
            deterministic: false,
        }
    }

    fn availability(&self) -> BackendAvailability {
        self.options.availability()
    }

    async fn synthesize(&self, text: &str, options: TtsOptions) -> Result<AudioOutput> {
        ensure_available(&self.availability())?;

        #[cfg(feature = "sherpa-onnx-runtime")]
        {
            let started_at = Instant::now();
            let mut config = sherpa_onnx::OfflineTtsConfig::default();
            config.model.provider = Some(self.options.provider.clone());
            config.model.num_threads = self.options.num_threads.min(i32::MAX as usize) as i32;

            match self.options.family() {
                SherpaOnnxTtsFamily::Kokoro => {
                    config.model.kokoro = sherpa_onnx::OfflineTtsKokoroModelConfig {
                        model: path_to_string(self.options.model.as_deref())?,
                        voices: path_to_string(self.options.voices.as_deref())?,
                        tokens: path_to_string(self.options.tokens.as_deref())?,
                        data_dir: path_to_string(self.options.data_dir.as_deref())?,
                        dict_dir: path_to_string(self.options.dict_dir.as_deref())?,
                        lexicon: path_to_string(self.options.lexicon.as_deref())?,
                        lang: self.options.language.clone(),
                        ..sherpa_onnx::OfflineTtsKokoroModelConfig::default()
                    };
                }
                SherpaOnnxTtsFamily::Kitten => {
                    config.model.kitten = sherpa_onnx::OfflineTtsKittenModelConfig {
                        model: path_to_string(self.options.model.as_deref())?,
                        voices: path_to_string(self.options.voices.as_deref())?,
                        tokens: path_to_string(self.options.tokens.as_deref())?,
                        data_dir: path_to_string(self.options.data_dir.as_deref())?,
                        ..sherpa_onnx::OfflineTtsKittenModelConfig::default()
                    };
                }
            }

            let tts = sherpa_onnx::OfflineTts::create(&config).ok_or_else(|| {
                VoiceError::Model("failed to create Sherpa ONNX offline TTS".to_string())
            })?;
            let sid = options
                .voice
                .as_deref()
                .and_then(|voice| {
                    resolve_speaker_id(self.options.family(), self.options.model.as_deref(), voice)
                })
                .unwrap_or(self.options.speaker_id);
            let generation_config = sherpa_onnx::GenerationConfig {
                sid,
                ..sherpa_onnx::GenerationConfig::default()
            };
            let audio = tts
                .generate_with_config(text, &generation_config, None::<fn(&[f32], f32) -> bool>)
                .ok_or_else(|| {
                    VoiceError::Recording("Sherpa ONNX TTS generated no audio".to_string())
                })?;
            let sample_rate_hz = audio.sample_rate().max(1) as u32;
            let wav = AudioRecorder::encode_wav(audio.samples(), sample_rate_hz)?;
            let duration_ms = samples_to_duration_ms(audio.samples().len(), sample_rate_hz);
            let _processing_duration_ms = started_at.elapsed().as_millis() as u64;

            return Ok(AudioOutput {
                data: wav,
                format: AudioFormat::Wav,
                sample_rate_hz,
                channels: 1,
                duration_ms,
                backend_id: self.options.backend_id.clone(),
            });
        }

        #[cfg(not(feature = "sherpa-onnx-runtime"))]
        {
            let _ = (text, options);
            Err(VoiceError::Model(
                "Sherpa ONNX TTS support is disabled".to_string(),
            ))
        }
    }
}

pub fn is_sherpa_onnx_tts_id(backend_id: &str) -> bool {
    matches!(
        backend_id,
        SHERPA_ONNX_TTS_ID | KOKORO_TTS_ID | KITTEN_TTS_ID
    )
}

fn model_dir_from_definition(path: &std::path::Path) -> Option<PathBuf> {
    if model_path_looks_like_file(path) {
        path.parent().map(std::path::Path::to_path_buf)
    } else {
        Some(path.to_path_buf())
    }
}

fn model_path_looks_like_file(path: &std::path::Path) -> bool {
    path.extension().is_some()
}

/// The Kokoro release a configured model path belongs to, or the fallback
/// table for a directory that names no known release.
fn kokoro_release(model: Option<&std::path::Path>) -> &'static KokoroRelease {
    model.and_then(KokoroRelease::for_model_path).unwrap_or(KOKORO_FALLBACK_RELEASE)
}

/// Resolve a voice to a speaker ID: a Kokoro voice name through the speaker
/// table of the model's release, otherwise a numeric speaker ID string.
/// KittenTTS voices have no table here, so only the numeric form resolves.
fn resolve_speaker_id(
    family: SherpaOnnxTtsFamily,
    model: Option<&std::path::Path>,
    voice: &str,
) -> Option<i32> {
    let named = match family {
        SherpaOnnxTtsFamily::Kokoro => kokoro_release(model).speaker_id(voice),
        SherpaOnnxTtsFamily::Kitten => None,
    };
    named.or_else(|| voice.parse::<i32>().ok())
}

fn ensure_available(availability: &BackendAvailability) -> Result<()> {
    match availability {
        BackendAvailability::Available => Ok(()),
        BackendAvailability::Unavailable { reason } => Err(VoiceError::Model(format!(
            "Sherpa ONNX TTS unavailable: {reason}"
        ))),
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
