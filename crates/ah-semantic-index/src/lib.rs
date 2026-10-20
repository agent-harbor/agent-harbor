// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Semantic Index: hybrid BM25 + vector search over project documentation.
//!
//! This crate provides the [`SemanticIndex`] trait and a default SQLite+FTS5
//! backend. See `specs/Semantic-Index.md` for the full specification.

pub mod docset_ingester;
pub mod embedding;
#[cfg(feature = "fastembed")]
mod onnx_runtime;
pub mod scanner;
mod sqlite_backend;

pub use embedding::EmbeddingProvider;
#[cfg(feature = "fastembed")]
pub use embedding::FastEmbedProvider;
pub use sqlite_backend::SqliteSemanticIndex;

use serde::{Deserialize, Serialize};
use std::path::Path;

/// Document type classification for filtering search results.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DocType {
    Spec,
    Milestone,
    CodeDoc,
    DependencyDoc,
    Memory,
}

/// Metadata about an indexed document.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DocumentMeta {
    /// Unique identifier (typically the relative file path).
    pub id: String,
    /// Path to the source file (relative to repo root).
    pub source_path: String,
    /// Document type for filtering.
    pub doc_type: DocType,
    /// Human-readable title.
    pub title: String,
    /// ISO 8601 timestamp of last file modification.
    pub last_modified: String,
    /// Optional tags for additional filtering.
    pub tags: Vec<String>,
}

/// A search result with relevance scoring and snippet.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RankedResult {
    /// The matched document's metadata.
    pub document: DocumentMeta,
    /// Fused relevance score (0.0–1.0).
    pub score: f64,
    /// Best-matching text excerpt.
    pub snippet: String,
    /// How this result was matched.
    pub match_type: MatchType,
}

/// How a search result was matched.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MatchType {
    Keyword,
    Semantic,
    Hybrid,
}

/// Options for querying the index.
#[derive(Debug, Clone, Default)]
pub struct QueryOptions {
    /// Filter by document types.
    pub doc_types: Option<Vec<DocType>>,
    /// Filter by tags.
    pub tags: Option<Vec<String>>,
    /// Maximum number of results (default: 10).
    pub limit: Option<usize>,
    /// Minimum relevance score threshold.
    pub min_score: Option<f64>,
    /// Search mode.
    pub mode: SearchMode,
}

/// Search mode controlling which scoring mechanisms are used.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SearchMode {
    /// BM25 keyword search only.
    Keyword,
    /// Vector similarity only (requires embeddings).
    Semantic,
    /// Combined BM25 + vector with reciprocal rank fusion (default).
    #[default]
    Hybrid,
}

/// Errors from the Semantic Index.
#[derive(Debug, thiserror::Error)]
pub enum SemanticIndexError {
    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    /// A docset database was refused by the untrusted-database hardening
    /// (`ah-foreign-sqlite`): it failed `quick_check`, or a setting did not
    /// take effect.
    #[error("foreign database error: {0}")]
    ForeignDatabase(#[from] ah_foreign_sqlite::ForeignSqliteError),
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("Index not found at {0}")]
    IndexNotFound(String),
    #[error("{0}")]
    Other(String),
}

pub type Result<T> = std::result::Result<T, SemanticIndexError>;

/// The core semantic index trait. All backends implement this.
///
/// Methods are async to support potential future network-based backends
/// (Qdrant, pgvector). The SQLite backend uses `spawn_blocking` internally.
#[allow(async_fn_in_trait)]
pub trait SemanticIndex: Send + Sync {
    /// Add or replace a document in the index.
    async fn index_document(&self, meta: &DocumentMeta, content: &str) -> Result<()>;

    /// Query the index with natural language.
    async fn query(&self, text: &str, options: &QueryOptions) -> Result<Vec<RankedResult>>;

    /// Remove a document by ID.
    async fn remove(&self, id: &str) -> Result<()>;

    /// Re-index a document if its content has changed. Returns true if re-indexed.
    async fn update(&self, meta: &DocumentMeta, content: &str) -> Result<bool>;

    /// Return the full domain vocabulary extracted from indexed documents.
    async fn vocabulary(&self) -> Result<Vec<String>>;

    /// Return the number of indexed documents.
    async fn document_count(&self) -> Result<usize>;
}

/// Open or create a SQLite-backed semantic index at the given path.
pub async fn open(db_path: &Path) -> Result<SqliteSemanticIndex> {
    SqliteSemanticIndex::open(db_path).await
}
