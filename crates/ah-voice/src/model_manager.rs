// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Whisper model download and cache management.
//!
//! This module manages local cache paths for Whisper GGML model files.
//! Models are not downloaded automatically -- use `download_url()` to get the
//! URL, then fetch the file with curl or the CLI download command.

use crate::{Result, VoiceError};
use std::fmt;
use std::path::PathBuf;
use std::str::FromStr;
use tracing::debug;

/// Available Whisper model sizes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WhisperModel {
    /// Tiny model (~75MB, fastest, lowest accuracy)
    Tiny,
    /// Base model (~142MB, balanced)
    Base,
    /// Small model (~466MB, better accuracy, slower)
    Small,
}

impl WhisperModel {
    /// Stable model id used by config and CLI options.
    pub fn id(&self) -> &'static str {
        match self {
            Self::Tiny => "tiny",
            Self::Base => "base",
            Self::Small => "small",
        }
    }

    /// Get the filename for this model.
    pub fn filename(&self) -> &'static str {
        self.metadata().filename
    }

    /// Get the download URL from Hugging Face.
    pub fn download_url(&self) -> &'static str {
        self.metadata().source_url
    }

    /// Approximate download size in bytes.
    pub fn size_bytes(&self) -> u64 {
        self.metadata().size_bytes
    }

    /// Pinned manifest metadata for this model.
    pub fn metadata(&self) -> &'static WhisperModelMetadata {
        model_metadata(*self).expect("all WhisperModel variants have manifest metadata")
    }

    /// Developer-friendly default models. Larger models remain opt-in.
    pub fn developer_defaults() -> &'static [Self] {
        &[Self::Tiny, Self::Base]
    }
}

impl fmt::Display for WhisperModel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.id())
    }
}

impl FromStr for WhisperModel {
    type Err = VoiceError;

    fn from_str(value: &str) -> Result<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "tiny" | "ggml-tiny.bin" => Ok(Self::Tiny),
            "base" | "ggml-base.bin" => Ok(Self::Base),
            "small" | "ggml-small.bin" => Ok(Self::Small),
            other => Err(VoiceError::Config(format!(
                "Unsupported Whisper model '{other}'. Supported models: tiny, base, small"
            ))),
        }
    }
}

/// Pinned model metadata for cache lookup and integrity checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WhisperModelMetadata {
    pub id: &'static str,
    pub filename: &'static str,
    pub source_url: &'static str,
    /// SHA-256 digest published through Hugging Face Git LFS metadata.
    pub sha256: &'static str,
    pub size_bytes: u64,
    /// True for tiny/base defaults; false for larger opt-in models.
    pub developer_default: bool,
}

const WHISPER_MODEL_MANIFEST: &[WhisperModelMetadata] = &[
    WhisperModelMetadata {
        id: "tiny",
        filename: "ggml-tiny.bin",
        source_url: "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-tiny.bin",
        sha256: "be07e048e1e599ad46341c8d2a135645097a538221678b7acdd1b1919c6e1b21",
        size_bytes: 77_691_713,
        developer_default: true,
    },
    WhisperModelMetadata {
        id: "base",
        filename: "ggml-base.bin",
        source_url: "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-base.bin",
        sha256: "60ed5bc3dd14eea856493d334349b405782ddcaf0028d4b5df4088345fba2efe",
        size_bytes: 147_951_465,
        developer_default: true,
    },
    WhisperModelMetadata {
        id: "small",
        filename: "ggml-small.bin",
        source_url: "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-small.bin",
        sha256: "1be3a9b2063867b937e64e2ec7483364a79917e157fa98c5d94b5c1fffea987b",
        size_bytes: 487_601_967,
        developer_default: false,
    },
];

/// Return the pinned Whisper model manifest.
pub fn model_manifest() -> &'static [WhisperModelMetadata] {
    WHISPER_MODEL_MANIFEST
}

/// Return manifest metadata for a model.
pub fn model_metadata(model: WhisperModel) -> Option<&'static WhisperModelMetadata> {
    WHISPER_MODEL_MANIFEST.iter().find(|metadata| metadata.id == model.id())
}

/// Get the default cache directory for Whisper models.
pub fn model_cache_dir() -> PathBuf {
    // Use $AH_WHISPER_MODEL_DIR if set, otherwise fall back to platform cache dir
    if let Ok(dir) = std::env::var("AH_WHISPER_MODEL_DIR") {
        return PathBuf::from(dir);
    }

    dirs::cache_dir()
        .unwrap_or_else(|| PathBuf::from("/tmp"))
        .join("ah/whisper-models")
}

/// Get the path to a cached model, or None if not cached.
pub fn cached_model_path(model: WhisperModel) -> Option<PathBuf> {
    cached_model_path_in(model, model_cache_dir())
}

/// Get the path to a cached model in an explicit cache directory.
pub fn cached_model_path_in(model: WhisperModel, cache_dir: impl Into<PathBuf>) -> Option<PathBuf> {
    let path = cache_dir.into().join(model.filename());
    if path.exists() { Some(path) } else { None }
}

/// Return the expected local path for a model, creating the cache directory
/// if needed.  Returns `Ok(path)` if the model file already exists, or an
/// error with download instructions if it does not.
pub fn ensure_model(model: WhisperModel) -> Result<PathBuf> {
    ensure_model_in(model, model_cache_dir())
}

/// Resolve a model in an explicit cache directory.
pub fn ensure_model_in(model: WhisperModel, cache_dir: impl Into<PathBuf>) -> Result<PathBuf> {
    let cache_dir = cache_dir.into();
    if let Some(path) = cached_model_path_in(model, &cache_dir) {
        debug!(model = ?model, path = %path.display(), "Using cached model");
        return Ok(path);
    }

    std::fs::create_dir_all(&cache_dir)?;

    let dest = cache_dir.join(model.filename());

    Err(VoiceError::Model(format!(
        "Whisper model '{}' not found at {}.\n\
         Expected SHA-256: {}\n\
         Download it with:\n  \
         curl -L -o {} {}",
        model.id(),
        dest.display(),
        model.metadata().sha256,
        dest.display(),
        model.download_url(),
    )))
}

/// Return the expected local path for a model (without checking existence).
/// Useful for callers that will download the model themselves.
pub fn model_path(model: WhisperModel) -> PathBuf {
    model_path_in(model, model_cache_dir())
}

/// Return the expected local path for a model in an explicit cache directory.
pub fn model_path_in(model: WhisperModel, cache_dir: impl Into<PathBuf>) -> PathBuf {
    cache_dir.into().join(model.filename())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_model_filenames() {
        assert_eq!(WhisperModel::Tiny.filename(), "ggml-tiny.bin");
        assert_eq!(WhisperModel::Base.filename(), "ggml-base.bin");
        assert_eq!(WhisperModel::Small.filename(), "ggml-small.bin");
    }

    #[test]
    fn test_download_urls() {
        // All URLs should point to Hugging Face
        for model in [WhisperModel::Tiny, WhisperModel::Base, WhisperModel::Small] {
            assert!(model.download_url().starts_with("https://huggingface.co/"));
            assert!(model.download_url().ends_with(model.filename()));
        }
    }

    #[test]
    fn test_model_cache_dir_env_override() {
        let original = std::env::var("AH_WHISPER_MODEL_DIR").ok();
        std::env::set_var("AH_WHISPER_MODEL_DIR", "/tmp/test-whisper");
        assert_eq!(model_cache_dir(), PathBuf::from("/tmp/test-whisper"));

        // Restore
        match original {
            Some(val) => std::env::set_var("AH_WHISPER_MODEL_DIR", val),
            None => std::env::remove_var("AH_WHISPER_MODEL_DIR"),
        }
    }

    #[test]
    fn test_cached_model_path_missing() {
        // Point to a directory that won't have models
        std::env::set_var("AH_WHISPER_MODEL_DIR", "/tmp/ah-voice-test-nonexistent");
        assert!(cached_model_path(WhisperModel::Tiny).is_none());
        std::env::remove_var("AH_WHISPER_MODEL_DIR");
    }

    #[test]
    fn test_ensure_model_missing_gives_instructions() {
        std::env::set_var("AH_WHISPER_MODEL_DIR", "/tmp/ah-voice-test-nonexistent-2");
        let err = ensure_model(WhisperModel::Tiny).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("curl"),
            "Error should contain curl instructions: {msg}"
        );
        assert!(
            msg.contains("ggml-tiny.bin"),
            "Error should mention model file: {msg}"
        );
        std::env::remove_var("AH_WHISPER_MODEL_DIR");
    }

    #[test]
    fn test_model_path() {
        std::env::set_var("AH_WHISPER_MODEL_DIR", "/tmp/test-model-path");
        assert_eq!(
            model_path(WhisperModel::Tiny),
            PathBuf::from("/tmp/test-model-path/ggml-tiny.bin")
        );
        std::env::remove_var("AH_WHISPER_MODEL_DIR");
    }
}
