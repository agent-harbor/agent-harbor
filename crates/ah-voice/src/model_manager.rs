// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Whisper model download and cache management.
//!
//! This module manages local cache paths for Whisper GGML model files.
//! Models are not downloaded automatically -- use `download_url()` to get the
//! URL, then fetch the file with curl or the CLI download command.

use crate::{Result, VoiceError};
use sha2::{Digest, Sha256};
use std::fmt;
use std::io::Read;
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

/// Integrity state for a cached model file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CachedModelIntegrity {
    Valid {
        path: PathBuf,
        sha256: String,
        bytes: u64,
    },
    Missing {
        path: PathBuf,
    },
    Corrupt {
        path: PathBuf,
        expected_sha256: String,
        actual_sha256: String,
        bytes: u64,
    },
}

/// User-facing download guidance for an unavailable model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelDownloadInstructions {
    pub model_id: String,
    pub destination: PathBuf,
    pub source_url: String,
    pub expected_sha256: String,
    pub size_bytes: u64,
    pub curl_command: String,
}

impl ModelDownloadInstructions {
    pub fn for_model(model: WhisperModel, cache_dir: impl Into<PathBuf>) -> Self {
        let destination = model_path_in(model, cache_dir);
        let metadata = model.metadata();
        Self {
            model_id: metadata.id.to_string(),
            destination: destination.clone(),
            source_url: metadata.source_url.to_string(),
            expected_sha256: metadata.sha256.to_string(),
            size_bytes: metadata.size_bytes,
            curl_command: format!(
                "curl -L -o {} {}",
                destination.display(),
                metadata.source_url
            ),
        }
    }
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
///
/// Resolution order:
///   1. A Whisper model directory bundled with an installed Agent Harbor
///      package (`resources/voice-models/whisper/`, discovered relative to the
///      executable or via `AH_VOICE_MODELS_DIR`). This is what makes the
///      bundled model in the Windows installer discoverable for a fresh
///      install — without it, `ensure_model` would only look in the per-user
///      cache and report the model as missing.
///   2. The per-user cache directory (`<cache>/ah/whisper-models`), used by
///      developer builds and by `ah voice transcribe` after a manual download.
pub fn model_cache_dir() -> PathBuf {
    if let Some(bundled) = crate::bundled::bundled_whisper_dir() {
        return bundled;
    }
    per_user_model_cache_dir()
}

/// The per-user Whisper model cache directory (`<cache>/ah/whisper-models`).
///
/// Unlike [`model_cache_dir`] this never consults bundled assets, so it is the
/// stable destination for `ah voice download`-style flows and download
/// instructions.
pub fn per_user_model_cache_dir() -> PathBuf {
    dirs::cache_dir()
        .unwrap_or_else(|| PathBuf::from("/tmp"))
        .join("ah/whisper-models")
}

/// Pick the local Whisper model the offline STT pipeline should use by
/// default.
///
/// When Agent Harbor is installed from the desktop package, the installer
/// bundles exactly one Whisper GGML model (`ggml-base.bin` by default — see
/// `electron-app/electron-builder.yml`). Callers that do not have an explicit
/// model in their voice config should use whichever model is actually present
/// in the bundle, instead of unconditionally hard-coding [`WhisperModel::Tiny`]
/// and then failing because only `ggml-base.bin` was shipped.
///
/// Resolution order:
///   1. The largest bundled model that exists in the bundled `whisper/`
///      directory (`small` > `base` > `tiny`), so a heavier bundled model is
///      preferred when present.
///   2. [`WhisperModel::Tiny`] — the historical default for developer builds
///      where the model is fetched into the per-user cache on demand.
pub fn default_local_model() -> WhisperModel {
    if let Some(dir) = crate::bundled::bundled_whisper_dir() {
        for model in [WhisperModel::Small, WhisperModel::Base, WhisperModel::Tiny] {
            if dir.join(model.filename()).is_file() {
                return model;
            }
        }
    }
    WhisperModel::Tiny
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
        match validate_cached_model_in(model, &cache_dir)? {
            CachedModelIntegrity::Valid { .. } => {
                debug!(model = ?model, path = %path.display(), "Using cached model");
                return Ok(path);
            }
            CachedModelIntegrity::Corrupt {
                expected_sha256,
                actual_sha256,
                bytes,
                ..
            } => {
                return Err(VoiceError::Model(format!(
                    "Whisper model '{}' cache is corrupt at {}: expected SHA-256 {}, got {} ({} bytes). Remove the file and download it again:\n  {}",
                    model.id(),
                    path.display(),
                    expected_sha256,
                    actual_sha256,
                    bytes,
                    ModelDownloadInstructions::for_model(model, &cache_dir).curl_command,
                )));
            }
            CachedModelIntegrity::Missing { .. } => {}
        }
    }

    std::fs::create_dir_all(&cache_dir)?;

    let instructions = ModelDownloadInstructions::for_model(model, &cache_dir);

    Err(VoiceError::Model(format!(
        "Whisper model '{}' not found at {}.\n\
         Size: {} bytes\n\
         Expected SHA-256: {}\n\
         Download it with:\n  \
         {}",
        model.id(),
        instructions.destination.display(),
        instructions.size_bytes,
        instructions.expected_sha256,
        instructions.curl_command,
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

/// Validate a cached model in the default model cache.
pub fn validate_cached_model(model: WhisperModel) -> Result<CachedModelIntegrity> {
    validate_cached_model_in(model, model_cache_dir())
}

/// Validate a cached model in an explicit cache directory.
pub fn validate_cached_model_in(
    model: WhisperModel,
    cache_dir: impl Into<PathBuf>,
) -> Result<CachedModelIntegrity> {
    let path = model_path_in(model, cache_dir);
    if !path.exists() {
        return Ok(CachedModelIntegrity::Missing { path });
    }
    let mut file = std::fs::File::open(&path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0_u8; 64 * 1024];
    let mut bytes = 0_u64;
    loop {
        let read = file.read(&mut buf)?;
        if read == 0 {
            break;
        }
        bytes += read as u64;
        hasher.update(&buf[..read]);
    }
    let actual = format!("{:x}", hasher.finalize());
    let expected = model.metadata().sha256;
    if actual == expected {
        Ok(CachedModelIntegrity::Valid {
            path,
            sha256: actual,
            bytes,
        })
    } else {
        Ok(CachedModelIntegrity::Corrupt {
            path,
            expected_sha256: expected.to_string(),
            actual_sha256: actual,
            bytes,
        })
    }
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
    fn test_cached_model_path_missing() {
        let temp_dir = tempfile::tempdir().expect("create empty model cache");
        assert!(cached_model_path_in(WhisperModel::Tiny, temp_dir.path()).is_none());
    }

    #[test]
    fn test_ensure_model_missing_gives_instructions() {
        let temp_dir = tempfile::tempdir().expect("create empty model cache");
        let err = ensure_model_in(WhisperModel::Tiny, temp_dir.path()).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("curl"),
            "Error should contain curl instructions: {msg}"
        );
        assert!(
            msg.contains("ggml-tiny.bin"),
            "Error should mention model file: {msg}"
        );
    }

    #[test]
    fn test_model_path() {
        assert_eq!(
            model_path_in(WhisperModel::Tiny, "/tmp/test-model-path"),
            PathBuf::from("/tmp/test-model-path/ggml-tiny.bin")
        );
    }
}
