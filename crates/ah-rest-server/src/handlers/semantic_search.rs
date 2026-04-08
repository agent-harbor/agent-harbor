// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Semantic search REST API endpoints.
//!
//! Provides endpoints for querying the workspace's semantic index
//! (hybrid BM25 + vector search over project documentation).
//!
//! # Endpoints
//!
//! - `POST /api/v1/semantic-search` - Query the workspace's semantic index.
//! - `GET /api/v1/semantic-search/status` - Check if a workspace's index exists.

use crate::error::{ServerError, ServerResult};
use ah_semantic_index::{DocType, QueryOptions, RankedResult, SemanticIndex, SqliteSemanticIndex};
use axum::{
    Json,
    extract::Query,
};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use tracing::debug;

// =============================================================================
// Request / Response Types
// =============================================================================

#[derive(Deserialize)]
pub struct SemanticSearchRequest {
    pub workspace_path: String,
    pub query: String,
    pub doc_types: Option<Vec<String>>,
    pub limit: Option<usize>,
}

#[derive(Serialize)]
pub struct SemanticSearchResponse {
    pub results: Vec<RankedResult>,
    pub query: String,
    pub document_count: usize,
}

#[derive(Deserialize)]
pub struct SemanticSearchStatusQuery {
    pub workspace_path: String,
}

#[derive(Serialize)]
pub struct SemanticSearchStatusResponse {
    pub exists: bool,
    pub document_count: Option<usize>,
    pub db_path: String,
}

// =============================================================================
// Helpers
// =============================================================================

/// Resolve the semantic-index database path for a workspace.
fn db_path(workspace_path: &str) -> PathBuf {
    PathBuf::from(workspace_path)
        .join(".ah")
        .join("semantic-index.db")
}

/// Parse a string slice into a [`DocType`], returning `None` for unrecognised
/// values so that unknown filters are silently ignored.
fn parse_doc_type(s: &str) -> Option<DocType> {
    match s.to_lowercase().as_str() {
        "spec" => Some(DocType::Spec),
        "milestone" => Some(DocType::Milestone),
        "code_doc" | "codedoc" => Some(DocType::CodeDoc),
        "dependency_doc" | "dependencydoc" => Some(DocType::DependencyDoc),
        "memory" => Some(DocType::Memory),
        _ => None,
    }
}

// =============================================================================
// Endpoints
// =============================================================================

/// Query the workspace's semantic index.
///
/// POST /api/v1/semantic-search
///
/// Opens `{workspace_path}/.ah/semantic-index.db` and runs a hybrid search.
/// If the index does not exist, returns an empty result set (not an error).
pub async fn search(
    Json(request): Json<SemanticSearchRequest>,
) -> ServerResult<Json<SemanticSearchResponse>> {
    let path = db_path(&request.workspace_path);

    debug!(db = %path.display(), query = %request.query, "semantic search");

    // If the index doesn't exist, return empty results.
    if !path.exists() {
        return Ok(Json(SemanticSearchResponse {
            results: Vec::new(),
            query: request.query,
            document_count: 0,
        }));
    }

    let index = SqliteSemanticIndex::open(&path).await.map_err(|e| {
        ServerError::Internal(format!("Failed to open semantic index: {e}"))
    })?;

    let doc_types: Option<Vec<DocType>> = request.doc_types.as_ref().map(|types| {
        types.iter().filter_map(|s| parse_doc_type(s)).collect()
    });

    let options = QueryOptions {
        doc_types,
        limit: request.limit,
        ..Default::default()
    };

    let results = index.query(&request.query, &options).await.map_err(|e| {
        ServerError::Internal(format!("Semantic search query failed: {e}"))
    })?;

    let document_count = index.document_count().await.map_err(|e| {
        ServerError::Internal(format!("Failed to get document count: {e}"))
    })?;

    debug!(
        hits = results.len(),
        document_count,
        "semantic search completed"
    );

    Ok(Json(SemanticSearchResponse {
        results,
        query: request.query,
        document_count,
    }))
}

/// Check whether a workspace's semantic index exists.
///
/// GET /api/v1/semantic-search/status?workspace_path=...
pub async fn status(
    Query(query): Query<SemanticSearchStatusQuery>,
) -> ServerResult<Json<SemanticSearchStatusResponse>> {
    let path = db_path(&query.workspace_path);
    let exists = path.exists();

    let document_count = if exists {
        match SqliteSemanticIndex::open(&path).await {
            Ok(index) => match index.document_count().await {
                Ok(count) => Some(count),
                Err(_) => None,
            },
            Err(_) => None,
        }
    } else {
        None
    };

    debug!(
        db = %path.display(),
        exists,
        document_count,
        "semantic search status"
    );

    Ok(Json(SemanticSearchStatusResponse {
        exists,
        document_count,
        db_path: path.to_string_lossy().into_owned(),
    }))
}
