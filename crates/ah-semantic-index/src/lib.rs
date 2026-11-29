// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Semantic Index: hybrid BM25 + vector search over project documentation.
//!
//! This crate provides the [`SemanticIndex`] trait and a default SQLite+FTS5
//! backend. See `specs/Semantic-Index.md` for the full specification.

pub mod chunking;
pub mod docset_ingester;
pub mod embedding;
pub mod evaluation;
#[cfg(feature = "fastembed")]
mod onnx_runtime;
pub mod scanner;
mod sqlite_backend;

pub use chunking::{ChunkConfig, Section};
pub use embedding::EmbeddingProvider;
#[cfg(feature = "fastembed")]
pub use embedding::FastEmbedProvider;
pub use sqlite_backend::{SCHEMA_VERSION, SqliteSemanticIndex};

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
    /// The section of the document the result is in (SI-AREQ3), so that
    /// `source_path#anchor` opens it. `None` for the text before a
    /// document's first heading, and for a result that is not from the index
    /// (absent from the JSON then).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub section: Option<Section>,
}

impl RankedResult {
    /// Where the result is, as a link target relative to the repository root:
    /// `source_path#anchor` for a section, else the path alone.
    pub fn location(&self) -> String {
        match &self.section {
            Some(section) => format!("{}#{}", self.document.source_path, section.anchor),
            None => self.document.source_path.clone(),
        }
    }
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
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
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
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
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

/// The `ah foreign-helper` operation of [`query_index`].
pub const SEMANTIC_INDEX_QUERY_OPERATION: &str = "semantic-index-query";

/// A read of a workspace's semantic index: the query to run, if any, and the
/// document count.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IndexQueryRequest {
    /// The index database (`<workspace>/.ah/semantic-index.db`).
    pub db_path: std::path::PathBuf,
    /// The text to search for; `None` only counts the documents.
    pub query: Option<String>,
    /// The query options.
    pub options: QueryOptions,
}

/// What [`query_index`] answers.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IndexQueryAnswer {
    /// The ranked hits (empty when the request had no query).
    pub results: Vec<RankedResult>,
    /// The number of indexed documents.
    pub document_count: usize,
}

/// Read a workspace's semantic index.
///
/// The index lives in a workspace an agent can write, so its content is not
/// Agent Harbor's: in a process that must not parse such a file (the daemon,
/// SDS3) the read runs in the foreign-database helper
/// ([`SEMANTIC_INDEX_QUERY_OPERATION`], `ah_foreign_helper`).
///
/// # Errors
///
/// The index cannot be opened or read, or the helper fails; as a message.
pub async fn query_index(
    request: IndexQueryRequest,
) -> std::result::Result<IndexQueryAnswer, String> {
    use ah_foreign_helper::{Route, route, run_in_helper};
    match route(SEMANTIC_INDEX_QUERY_OPERATION).map_err(|e| e.to_string())? {
        Route::Helper(helper) => tokio::task::spawn_blocking(move || {
            run_in_helper::<_, IndexQueryAnswer>(helper, SEMANTIC_INDEX_QUERY_OPERATION, &request)
                .map_err(|e| e.to_string())
        })
        .await
        .map_err(|e| format!("the semantic index read did not complete: {e}"))?,
        Route::InProcess => query_index_in_process(request).await.map_err(|e| e.to_string()),
    }
}

/// [`query_index`] in this process: what the helper runs.
///
/// # Errors
///
/// The index cannot be opened or read.
pub async fn query_index_in_process(request: IndexQueryRequest) -> Result<IndexQueryAnswer> {
    let index = SqliteSemanticIndex::open(&request.db_path).await?;
    let results = match &request.query {
        Some(text) => index.query(text, &request.options).await?,
        None => Vec::new(),
    };
    let document_count = index.document_count().await?;
    Ok(IndexQueryAnswer {
        results,
        document_count,
    })
}
