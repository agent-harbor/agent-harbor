// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Whisper model download and cache management.
//!
//! This module manages local cache paths for Whisper GGML model files.
//! Models are not downloaded automatically -- use `download_url()` to get the
//! URL, then fetch the file with curl or the CLI download command.

use crate::{Result, VoiceError};
use std::path::PathBuf;
use tracing::debug;

/// Available Whisper model sizes.
#[derive(Debug, Clone, Copy)]
pub enum WhisperModel {
    /// Tiny model (~75MB, fastest, lowest accuracy)
    Tiny,
    /// Base model (~142MB, balanced)
    Base,
    /// Small model (~466MB, better accuracy, slower)
    Small,
}

impl WhisperModel {
    /// Get the filename for this model.
    pub fn filename(&self) -> &'static str {
        match self {
            Self::Tiny => "ggml-tiny.bin",
            Self::Base => "ggml-base.bin",
            Self::Small => "ggml-small.bin",
        }
    }

    /// Get the download URL from Hugging Face.
    pub fn download_url(&self) -> &'static str {
        match self {
            Self::Tiny => "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-tiny.bin",
            Self::Base => "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-base.bin",
            Self::Small => {
                "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-small.bin"
            }
        }
    }

    /// Approximate download size in bytes.
    pub fn size_bytes(&self) -> u64 {
        match self {
            Self::Tiny => 75_000_000,
            Self::Base => 142_000_000,
            Self::Small => 466_000_000,
        }
    }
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
    let path = model_cache_dir().join(model.filename());
    if path.exists() { Some(path) } else { None }
}

/// Return the expected local path for a model, creating the cache directory
/// if needed.  Returns `Ok(path)` if the model file already exists, or an
/// error with download instructions if it does not.
pub fn ensure_model(model: WhisperModel) -> Result<PathBuf> {
    if let Some(path) = cached_model_path(model) {
        debug!(model = ?model, path = %path.display(), "Using cached model");
        return Ok(path);
    }

    let cache_dir = model_cache_dir();
    std::fs::create_dir_all(&cache_dir)?;

    let dest = cache_dir.join(model.filename());

    Err(VoiceError::Model(format!(
        "Whisper model {:?} not found at {}.\n\
         Download it with:\n  \
         curl -L -o {} {}",
        model,
        dest.display(),
        dest.display(),
        model.download_url(),
    )))
}

/// Return the expected local path for a model (without checking existence).
/// Useful for callers that will download the model themselves.
pub fn model_path(model: WhisperModel) -> PathBuf {
    model_cache_dir().join(model.filename())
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
