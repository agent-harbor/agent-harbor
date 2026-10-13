// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Embedding providers for the Semantic Index.

use crate::Result;

#[cfg(feature = "fastembed")]
use crate::SemanticIndexError;
#[cfg(feature = "fastembed")]
use std::sync::Mutex;

/// Trait for computing text embeddings.
pub trait EmbeddingProvider: Send + Sync {
    /// Embed a single text string. Returns a vector of f32 values.
    fn embed(&self, text: &str) -> Result<Vec<f32>>;

    /// Batch embed for efficiency during bulk indexing.
    fn embed_batch(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>>;

    /// Dimension of the output vectors.
    fn dimension(&self) -> usize;
}

/// Local embedding provider using fastembed (ONNX Runtime).
///
/// Uses the all-MiniLM-L6-v2 model by default (384 dimensions, ~22MB).
/// The model is downloaded on first use and cached.
#[cfg(feature = "fastembed")]
pub struct FastEmbedProvider {
    model: Mutex<fastembed::TextEmbedding>,
}

#[cfg(feature = "fastembed")]
impl FastEmbedProvider {
    /// Create a new provider with the default model (all-MiniLM-L6-v2).
    pub fn new() -> Result<Self> {
        Self::with_model(fastembed::EmbeddingModel::AllMiniLML6V2)
    }

    /// Create a provider with a specific model.
    pub fn with_model(model: fastembed::EmbeddingModel) -> Result<Self> {
        // On Windows ONNX Runtime is loaded at run time; load it explicitly so
        // a missing or too-old onnxruntime.dll is an error, not ort's panic.
        crate::onnx_runtime::ensure_loaded()?;
        let model = fastembed::TextEmbedding::try_new(
            fastembed::InitOptions::new(model).with_show_download_progress(true),
        )
        .map_err(|e| SemanticIndexError::Other(format!("Failed to load embedding model: {e}")))?;

        Ok(Self {
            model: Mutex::new(model),
        })
    }
}

#[cfg(feature = "fastembed")]
impl EmbeddingProvider for FastEmbedProvider {
    fn embed(&self, text: &str) -> Result<Vec<f32>> {
        let mut model = self.model.lock().map_err(|e| {
            SemanticIndexError::Other(format!("Embedding model lock poisoned: {e}"))
        })?;
        let results = model
            .embed(vec![text.to_string()], None)
            .map_err(|e| SemanticIndexError::Other(format!("Embedding failed: {e}")))?;

        results
            .into_iter()
            .next()
            .ok_or_else(|| SemanticIndexError::Other("No embedding result".to_string()))
    }

    fn embed_batch(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>> {
        let mut model = self.model.lock().map_err(|e| {
            SemanticIndexError::Other(format!("Embedding model lock poisoned: {e}"))
        })?;
        let texts: Vec<String> = texts.iter().map(|t| t.to_string()).collect();
        model
            .embed(texts, None)
            .map_err(|e| SemanticIndexError::Other(format!("Batch embedding failed: {e}")))
    }

    fn dimension(&self) -> usize {
        // all-MiniLM-L6-v2 outputs 384-dimensional vectors
        384
    }
}
