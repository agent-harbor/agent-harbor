// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SQLite + FTS5 backend for the Semantic Index.

use crate::{
    DocType, DocumentMeta, MatchType, QueryOptions, RankedResult, Result, SearchMode,
    SemanticIndex, SemanticIndexError, embedding::EmbeddingProvider,
};
use rusqlite::{Connection, params};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use tracing::debug;

/// Compute cosine similarity between two f32 slices.
fn cosine_similarity(a: &[f32], b: &[f32]) -> f32 {
    let dot: f32 = a.iter().zip(b).map(|(x, y)| x * y).sum();
    let norm_a: f32 = a.iter().map(|x| x * x).sum::<f32>().sqrt();
    let norm_b: f32 = b.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm_a == 0.0 || norm_b == 0.0 {
        0.0
    } else {
        dot / (norm_a * norm_b)
    }
}

/// Reciprocal Rank Fusion: merge two ranked result lists into a single fused list.
///
/// `k` is the RRF constant (typically 60). Higher values dampen rank differences.
fn reciprocal_rank_fusion(
    bm25_results: &[(String, f64)],
    vec_results: &[(String, f64)],
    k: u32,
) -> Vec<(String, f64)> {
    let mut scores: HashMap<String, f64> = HashMap::new();
    for (rank, (id, _)) in bm25_results.iter().enumerate() {
        *scores.entry(id.clone()).or_default() += 1.0 / (k as f64 + rank as f64 + 1.0);
    }
    for (rank, (id, _)) in vec_results.iter().enumerate() {
        *scores.entry(id.clone()).or_default() += 1.0 / (k as f64 + rank as f64 + 1.0);
    }
    let mut results: Vec<_> = scores.into_iter().collect();
    results.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    results
}

/// Serialize an f32 slice to a byte vector (little-endian).
fn embedding_to_blob(embedding: &[f32]) -> Vec<u8> {
    embedding.iter().flat_map(|f| f.to_le_bytes()).collect()
}

/// Deserialize a byte slice back to a Vec<f32> (little-endian).
fn blob_to_embedding(blob: &[u8]) -> Vec<f32> {
    blob.chunks_exact(4)
        .map(|chunk| f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
        .collect()
}

/// The largest character boundary of `s` that is at most `index` (clamped to
/// the length of `s`). `str::floor_char_boundary` is not stable on the
/// toolchain this crate supports.
fn floor_char_boundary(s: &str, index: usize) -> usize {
    let mut i = index.min(s.len());
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// The smallest character boundary of `s` that is at least `index` (clamped
/// to the length of `s`).
fn ceil_char_boundary(s: &str, index: usize) -> usize {
    let mut i = index.min(s.len());
    while !s.is_char_boundary(i) {
        i += 1;
    }
    i
}

/// SQLite-backed semantic index using FTS5 for keyword search.
pub struct SqliteSemanticIndex {
    conn: Mutex<Connection>,
    #[allow(dead_code)] // Used for future DB path references
    db_path: PathBuf,
    embedding_provider: Option<Box<dyn EmbeddingProvider>>,
}

impl SqliteSemanticIndex {
    /// Open or create a semantic index database at the given path.
    pub async fn open(db_path: &Path) -> Result<Self> {
        let db_path = db_path.to_path_buf();
        let path = db_path.clone();
        let conn = tokio::task::spawn_blocking(move || -> Result<Connection> {
            let conn = Connection::open(&path)?;
            // journal_mode pragma always returns a result row; scope the statement
            // so it's dropped before we return conn.
            {
                let mut stmt = conn.prepare("PRAGMA journal_mode=WAL")?;
                let _ = stmt.query_row([], |_row| Ok(()));
            }
            Self::init_schema(&conn)?;
            Ok(conn)
        })
        .await
        .map_err(|e| SemanticIndexError::Other(e.to_string()))??;

        Ok(Self {
            conn: Mutex::new(conn),
            db_path,
            embedding_provider: None,
        })
    }

    /// Attach an embedding provider to enable vector search and hybrid mode.
    pub fn with_embeddings(mut self, provider: Box<dyn EmbeddingProvider>) -> Self {
        self.embedding_provider = Some(provider);
        self
    }

    fn init_schema(conn: &Connection) -> Result<()> {
        // Use execute_batch for DDL statements — conn.execute() raises
        // ExecuteReturnedResults for virtual table creation in rusqlite 0.31.
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS documents (
                rowid        INTEGER PRIMARY KEY,
                id           TEXT UNIQUE NOT NULL,
                source_path  TEXT NOT NULL,
                doc_type     TEXT NOT NULL,
                title        TEXT NOT NULL,
                content      TEXT NOT NULL,
                content_hash TEXT NOT NULL,
                last_modified TEXT NOT NULL,
                tags         TEXT,
                indexed_at   TEXT NOT NULL DEFAULT (datetime('now'))
            );",
        )?;

        // Idempotent migration: add embedding BLOB column if it doesn't exist.
        // PRAGMA table_info returns column metadata; check if 'embedding' is present.
        let has_embedding_col: bool = {
            let mut stmt = conn.prepare("PRAGMA table_info(documents)")?;
            let cols: Vec<String> = stmt
                .query_map([], |row| row.get::<_, String>(1))?
                .filter_map(|r| r.ok())
                .collect();
            cols.contains(&"embedding".to_string())
        };
        if !has_embedding_col {
            conn.execute_batch("ALTER TABLE documents ADD COLUMN embedding BLOB;")?;
        }

        // Standalone FTS5 table (not content-synced) for maximum compatibility.
        // We manage sync manually in index_document/remove.
        conn.execute_batch(
            "CREATE VIRTUAL TABLE IF NOT EXISTS docs_fts USING fts5(
                id, title, content, tags,
                tokenize='porter unicode61'
            );",
        )?;

        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS vocabulary (
                term      TEXT PRIMARY KEY,
                frequency INTEGER NOT NULL DEFAULT 1,
                doc_count INTEGER NOT NULL DEFAULT 1
            );",
        )?;
        Ok(())
    }

    fn content_hash(content: &str) -> String {
        let mut hasher = Sha256::new();
        hasher.update(content.as_bytes());
        format!("{:x}", hasher.finalize())
    }

    /// The excerpt of `content` around the first query word it contains.
    ///
    /// Matching is case-insensitive for ASCII only: `to_ascii_lowercase`
    /// keeps every byte offset of `content`, which Unicode lowercasing does
    /// not (it can change a character's length). Every cut is moved to a
    /// character boundary, because the window is counted in bytes and specs
    /// hold multi-byte characters such as `✓` and `—`.
    fn extract_snippet(content: &str, query: &str, window: usize) -> String {
        // Find the first occurrence of any query word in the content
        let query_words: Vec<&str> = query.split_whitespace().collect();
        let content_lower = content.to_ascii_lowercase();

        for word in &query_words {
            if let Some(pos) = content_lower.find(&word.to_ascii_lowercase()) {
                let start = floor_char_boundary(content, pos.saturating_sub(window));
                let end = ceil_char_boundary(content, pos + word.len() + window);
                // Find clean boundaries (newlines or start/end)
                let snippet_start =
                    content[start..pos].rfind('\n').map(|p| start + p + 1).unwrap_or(start);
                let snippet_end = content[pos..end].find('\n').map(|p| pos + p).unwrap_or(end);
                let mut snippet = content[snippet_start..snippet_end].trim().to_string();
                if snippet_start > 0 {
                    snippet = format!("...{snippet}");
                }
                if snippet_end < content.len() {
                    snippet = format!("{snippet}...");
                }
                return snippet;
            }
        }

        // Fallback: first N characters
        let end = floor_char_boundary(content, window * 2);
        let snippet = content[..end].trim().to_string();
        if end < content.len() {
            format!("{snippet}...")
        } else {
            snippet
        }
    }

    fn doc_type_to_str(dt: DocType) -> &'static str {
        match dt {
            DocType::Spec => "spec",
            DocType::Milestone => "milestone",
            DocType::CodeDoc => "code_doc",
            DocType::DependencyDoc => "dependency_doc",
            DocType::Memory => "memory",
        }
    }

    fn str_to_doc_type(s: &str) -> DocType {
        match s {
            "spec" => DocType::Spec,
            "milestone" => DocType::Milestone,
            "code_doc" => DocType::CodeDoc,
            "dependency_doc" => DocType::DependencyDoc,
            "memory" => DocType::Memory,
            _ => DocType::Spec,
        }
    }

    /// Run BM25 keyword search via FTS5. Returns (id, score) pairs.
    fn bm25_search(
        conn: &Connection,
        text: &str,
        options: &QueryOptions,
        limit: usize,
    ) -> Result<Vec<(String, f64)>> {
        let mut query_sql = String::from(
            "SELECT d.id, bm25(docs_fts) as score
             FROM docs_fts f
             JOIN documents d ON d.id = f.id
             WHERE docs_fts MATCH ?1",
        );

        if let Some(ref doc_types) = options.doc_types {
            let types: Vec<String> =
                doc_types.iter().map(|dt| format!("'{}'", Self::doc_type_to_str(*dt))).collect();
            query_sql.push_str(&format!(" AND d.doc_type IN ({})", types.join(",")));
        }

        query_sql.push_str(&format!(" ORDER BY score LIMIT {}", limit));

        let fts_query: String = text
            .split_whitespace()
            .map(|w| format!("\"{}\"", w.replace('"', "")))
            .collect::<Vec<_>>()
            .join(" ");

        let mut stmt = conn.prepare(&query_sql)?;
        let results: Vec<(String, f64)> = stmt
            .query_map(params![fts_query], |row| {
                let id: String = row.get(0)?;
                let score: f64 = row.get(1)?;
                Ok((id, -score)) // Negate: FTS5 BM25 returns negative scores
            })?
            .filter_map(|r| r.ok())
            .collect();

        Ok(results)
    }

    /// Run vector similarity search. Returns (id, score) pairs sorted by cosine similarity.
    fn vector_search(
        conn: &Connection,
        query_embedding: &[f32],
        options: &QueryOptions,
        limit: usize,
    ) -> Result<Vec<(String, f64)>> {
        let mut query_sql = String::from(
            "SELECT id, doc_type, embedding FROM documents WHERE embedding IS NOT NULL",
        );

        if let Some(ref doc_types) = options.doc_types {
            let types: Vec<String> =
                doc_types.iter().map(|dt| format!("'{}'", Self::doc_type_to_str(*dt))).collect();
            query_sql.push_str(&format!(" AND doc_type IN ({})", types.join(",")));
        }

        let mut stmt = conn.prepare(&query_sql)?;
        let mut scored: Vec<(String, f64)> = stmt
            .query_map([], |row| {
                let id: String = row.get(0)?;
                let blob: Vec<u8> = row.get(2)?;
                Ok((id, blob))
            })?
            .filter_map(|r| r.ok())
            .map(|(id, blob)| {
                let doc_embedding = blob_to_embedding(&blob);
                let sim = cosine_similarity(query_embedding, &doc_embedding) as f64;
                (id, sim)
            })
            .collect();

        scored.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        scored.truncate(limit);
        Ok(scored)
    }

    /// Build full `RankedResult` objects from a list of (id, score) pairs.
    fn build_ranked_results(
        conn: &Connection,
        id_scores: &[(String, f64)],
        query_text: &str,
        match_type: MatchType,
    ) -> Result<Vec<RankedResult>> {
        if id_scores.is_empty() {
            return Ok(vec![]);
        }

        // Normalize scores to 0.0-1.0
        let max_score = id_scores.iter().map(|(_, s)| *s).reduce(f64::max).unwrap_or(1.0);

        let mut results = Vec::with_capacity(id_scores.len());
        for (id, score) in id_scores {
            let normalized = if max_score > 0.0 {
                score / max_score
            } else {
                *score
            };

            let row = conn.query_row(
                "SELECT source_path, doc_type, title, content, last_modified, tags FROM documents WHERE id = ?1",
                params![id],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, Option<String>>(5)?,
                    ))
                },
            );

            if let Ok((source_path, doc_type_str, title, content, last_modified, tags_json)) = row {
                let tags: Vec<String> =
                    tags_json.and_then(|j| serde_json::from_str(&j).ok()).unwrap_or_default();

                results.push(RankedResult {
                    document: DocumentMeta {
                        id: id.clone(),
                        source_path,
                        doc_type: Self::str_to_doc_type(&doc_type_str),
                        title,
                        last_modified,
                        tags,
                    },
                    score: normalized,
                    snippet: Self::extract_snippet(&content, query_text, 150),
                    match_type,
                });
            }
        }

        Ok(results)
    }

    fn update_vocabulary(conn: &Connection, content: &str) -> Result<()> {
        // Extract unique terms (simple word tokenization)
        let mut terms: HashMap<String, usize> = HashMap::new();
        for word in content.split(|c: char| !c.is_alphanumeric() && c != '-' && c != '_') {
            let word = word.trim();
            if word.len() >= 3 {
                *terms.entry(word.to_string()).or_default() += 1;
            }
        }

        let mut stmt = conn.prepare(
            "INSERT INTO vocabulary (term, frequency, doc_count)
             VALUES (?1, ?2, 1)
             ON CONFLICT(term) DO UPDATE SET
                frequency = frequency + ?2,
                doc_count = doc_count + 1",
        )?;

        for (term, freq) in &terms {
            stmt.execute(params![term, freq])?;
        }

        Ok(())
    }
}

impl SemanticIndex for SqliteSemanticIndex {
    async fn index_document(&self, meta: &DocumentMeta, content: &str) -> Result<()> {
        let meta = meta.clone();
        let content = content.to_string();
        let conn = self.conn.lock().unwrap();

        let hash = Self::content_hash(&content);
        let doc_type = Self::doc_type_to_str(meta.doc_type);
        let tags_json = serde_json::to_string(&meta.tags)?;

        // One transaction per document. Without it every statement commits on
        // its own, and each of the document's vocabulary upserts (thousands
        // for a long spec) costs a WAL sync: indexing this repository's specs
        // wrote 41 GB for a 48 MB index and ran for over half an hour. It
        // also makes the document land completely or not at all: a failure
        // part-way leaves no stored document without its FTS or vocabulary
        // rows.
        let tx = conn.unchecked_transaction()?;

        // Remove existing FTS entry if updating
        tx.execute("DELETE FROM docs_fts WHERE id = ?1", params![meta.id])?;

        // Compute embedding if provider is available
        let embedding_blob: Option<Vec<u8>> = self.embedding_provider.as_ref().and_then(|p| {
            match p.embed(&content) {
                Ok(vec) => Some(embedding_to_blob(&vec)),
                Err(e) => {
                    tracing::warn!(id = %meta.id, error = %e, "Failed to compute embedding, skipping");
                    None
                }
            }
        });

        tx.execute(
            "INSERT OR REPLACE INTO documents (id, source_path, doc_type, title, content, content_hash, last_modified, tags, embedding)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                meta.id,
                meta.source_path,
                doc_type,
                meta.title,
                content,
                hash,
                meta.last_modified,
                tags_json,
                embedding_blob,
            ],
        )?;

        // Sync to FTS5
        tx.execute(
            "INSERT INTO docs_fts (id, title, content, tags) VALUES (?1, ?2, ?3, ?4)",
            params![meta.id, meta.title, content, tags_json],
        )?;

        Self::update_vocabulary(&tx, &content)?;
        tx.commit()?;

        debug!(id = %meta.id, "Indexed document");
        Ok(())
    }

    async fn query(&self, text: &str, options: &QueryOptions) -> Result<Vec<RankedResult>> {
        let text = text.to_string();
        let options = options.clone();
        let conn = self.conn.lock().unwrap();

        let limit = options.limit.unwrap_or(10);
        let mode = options.mode;

        // Determine effective mode: fall back to Keyword if no embedding provider
        let effective_mode = match mode {
            SearchMode::Hybrid | SearchMode::Semantic if self.embedding_provider.is_none() => {
                debug!("No embedding provider configured, falling back to keyword search");
                SearchMode::Keyword
            }
            other => other,
        };

        // --- BM25 keyword search ---
        let bm25_results =
            if effective_mode == SearchMode::Keyword || effective_mode == SearchMode::Hybrid {
                Self::bm25_search(&conn, &text, &options, limit)?
            } else {
                vec![]
            };

        // --- Vector search ---
        let vec_results =
            if effective_mode == SearchMode::Semantic || effective_mode == SearchMode::Hybrid {
                let provider = self.embedding_provider.as_ref().unwrap();
                match provider.embed(&text) {
                    Ok(query_embedding) => {
                        Self::vector_search(&conn, &query_embedding, &options, limit)?
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "Query embedding failed, using BM25 only");
                        vec![]
                    }
                }
            } else {
                vec![]
            };

        // --- Combine results based on mode ---
        let ranked = match effective_mode {
            SearchMode::Keyword => {
                Self::build_ranked_results(&conn, &bm25_results, &text, MatchType::Keyword)?
            }
            SearchMode::Semantic => {
                Self::build_ranked_results(&conn, &vec_results, &text, MatchType::Semantic)?
            }
            SearchMode::Hybrid => {
                if vec_results.is_empty() {
                    // Fallback: vector search returned nothing, use BM25 only
                    Self::build_ranked_results(&conn, &bm25_results, &text, MatchType::Keyword)?
                } else {
                    let fused = reciprocal_rank_fusion(&bm25_results, &vec_results, 60);
                    let fused_limited: Vec<(String, f64)> = fused.into_iter().take(limit).collect();
                    Self::build_ranked_results(&conn, &fused_limited, &text, MatchType::Hybrid)?
                }
            }
        };

        // Apply min_score filter
        let mut ranked = ranked;
        if let Some(min_score) = options.min_score {
            ranked.retain(|r| r.score >= min_score);
        }

        Ok(ranked)
    }

    async fn remove(&self, id: &str) -> Result<()> {
        let id = id.to_string();
        let conn = self.conn.lock().unwrap();

        conn.execute("DELETE FROM documents WHERE id = ?1", params![id])?;
        conn.execute("DELETE FROM docs_fts WHERE id = ?1", params![id])?;
        debug!(id = %id, "Removed document");
        Ok(())
    }

    async fn update(&self, meta: &DocumentMeta, content: &str) -> Result<bool> {
        let new_hash = Self::content_hash(content);

        let existing_hash = {
            let conn = self.conn.lock().unwrap();
            conn.query_row(
                "SELECT content_hash FROM documents WHERE id = ?1",
                params![meta.id],
                |row| row.get::<_, String>(0),
            )
            .ok()
        };

        if existing_hash.as_deref() == Some(&new_hash) {
            return Ok(false); // Content unchanged
        }

        self.index_document(meta, content).await?;
        Ok(true)
    }

    async fn vocabulary(&self) -> Result<Vec<String>> {
        let conn = self.conn.lock().unwrap();

        let mut stmt = conn.prepare(
            "SELECT term FROM vocabulary ORDER BY doc_count DESC, frequency DESC LIMIT 10000",
        )?;

        let terms: Vec<String> =
            stmt.query_map([], |row| row.get(0))?.filter_map(|r| r.ok()).collect();

        Ok(terms)
    }

    async fn document_count(&self) -> Result<usize> {
        let conn = self.conn.lock().unwrap();
        let count: usize =
            conn.query_row("SELECT COUNT(*) FROM documents", [], |row| row.get(0))?;
        Ok(count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::NamedTempFile;

    async fn create_test_index() -> (SqliteSemanticIndex, NamedTempFile) {
        let tmp = NamedTempFile::new().unwrap();
        let idx = SqliteSemanticIndex::open(tmp.path()).await.unwrap();
        (idx, tmp)
    }

    fn sample_meta(id: &str, title: &str, doc_type: DocType) -> DocumentMeta {
        DocumentMeta {
            id: id.to_string(),
            source_path: format!("specs/{id}"),
            doc_type,
            title: title.to_string(),
            last_modified: "2026-04-05T00:00:00Z".to_string(),
            tags: vec![],
        }
    }

    #[tokio::test]
    async fn test_semantic_index_bm25_search() {
        let (idx, _tmp) = create_test_index().await;

        // Index sample documents
        idx.index_document(
            &sample_meta("acp.md", "ACP Protocol", DocType::Spec),
            "The Agent Client Protocol (ACP) defines how agents communicate with the server via JSON-RPC over Unix sockets or WebSocket connections.",
        ).await.unwrap();

        idx.index_document(
            &sample_meta("sandbox.md", "Sandbox Isolation", DocType::Spec),
            "Agent Harbor provides sandbox isolation using Linux namespaces, seccomp filters, and filesystem overlays to contain agent operations.",
        ).await.unwrap();

        idx.index_document(
            &sample_meta("agentharborfs.md", "AgentHarborFS", DocType::Spec),
            "AgentHarborFS is a FUSE-based filesystem that provides transparent file access interception for agents, enabling copy-on-write snapshots and audit logging.",
        ).await.unwrap();

        // Search for sandbox-related content
        let results = idx.query("sandbox isolation", &QueryOptions::default()).await.unwrap();

        assert!(
            !results.is_empty(),
            "Should find results for 'sandbox isolation'"
        );
        assert_eq!(
            results[0].document.id, "sandbox.md",
            "Top result should be the sandbox doc"
        );
    }

    #[tokio::test]
    async fn test_semantic_index_incremental_update() {
        let (idx, _tmp) = create_test_index().await;
        let meta = sample_meta("test.md", "Test Doc", DocType::Spec);

        // Index initial content
        idx.index_document(&meta, "Original content about testing").await.unwrap();

        // Update with same content — should return false (no change)
        let changed = idx.update(&meta, "Original content about testing").await.unwrap();
        assert!(!changed, "Should not re-index unchanged content");

        // Update with new content — should return true
        let changed =
            idx.update(&meta, "Updated content about testing improvements").await.unwrap();
        assert!(changed, "Should re-index changed content");
    }

    #[tokio::test]
    async fn test_semantic_index_vocabulary() {
        let (idx, _tmp) = create_test_index().await;

        idx.index_document(
            &sample_meta("test.md", "Test", DocType::Spec),
            "AgentHarborFS provides FUSE-based filesystem access. ACP uses JSON-RPC. sqlite-vec enables vector search.",
        ).await.unwrap();

        let vocab = idx.vocabulary().await.unwrap();
        assert!(
            vocab.contains(&"AgentHarborFS".to_string()),
            "Vocabulary should contain 'AgentHarborFS'"
        );
        assert!(
            vocab.contains(&"ACP".to_string()),
            "Vocabulary should contain 'ACP'"
        );
        assert!(
            vocab.contains(&"sqlite-vec".to_string()),
            "Vocabulary should contain 'sqlite-vec'"
        );
    }

    #[tokio::test]
    async fn test_semantic_index_doc_type_filter() {
        let (idx, _tmp) = create_test_index().await;

        idx.index_document(
            &sample_meta("spec.md", "A Spec", DocType::Spec),
            "This is a specification document about features.",
        )
        .await
        .unwrap();

        idx.index_document(
            &sample_meta("memory.md", "A Memory", DocType::Memory),
            "This is a memory document about features.",
        )
        .await
        .unwrap();

        // Search with spec filter
        let results = idx
            .query(
                "features",
                &QueryOptions {
                    doc_types: Some(vec![DocType::Spec]),
                    ..Default::default()
                },
            )
            .await
            .unwrap();

        assert_eq!(results.len(), 1);
        assert_eq!(results[0].document.doc_type, DocType::Spec);
    }

    #[tokio::test]
    async fn test_semantic_index_remove() {
        let (idx, _tmp) = create_test_index().await;

        idx.index_document(
            &sample_meta("removeme.md", "Remove Me", DocType::Spec),
            "Content to be removed",
        )
        .await
        .unwrap();

        assert_eq!(idx.document_count().await.unwrap(), 1);
        idx.remove("removeme.md").await.unwrap();
        assert_eq!(idx.document_count().await.unwrap(), 0);
    }

    // --- M1: Vector search & hybrid fusion tests ---

    #[test]
    fn test_cosine_similarity_identical() {
        let a = vec![1.0, 2.0, 3.0];
        let b = vec![1.0, 2.0, 3.0];
        let sim = cosine_similarity(&a, &b);
        assert!(
            (sim - 1.0).abs() < 1e-6,
            "Identical vectors should have similarity ~1.0"
        );
    }

    #[test]
    fn test_cosine_similarity_orthogonal() {
        let a = vec![1.0, 0.0, 0.0];
        let b = vec![0.0, 1.0, 0.0];
        let sim = cosine_similarity(&a, &b);
        assert!(
            sim.abs() < 1e-6,
            "Orthogonal vectors should have similarity ~0.0"
        );
    }

    #[test]
    fn test_cosine_similarity_opposite() {
        let a = vec![1.0, 2.0, 3.0];
        let b = vec![-1.0, -2.0, -3.0];
        let sim = cosine_similarity(&a, &b);
        assert!(
            (sim + 1.0).abs() < 1e-6,
            "Opposite vectors should have similarity ~-1.0"
        );
    }

    #[test]
    fn test_cosine_similarity_zero_vector() {
        let a = vec![0.0, 0.0, 0.0];
        let b = vec![1.0, 2.0, 3.0];
        let sim = cosine_similarity(&a, &b);
        assert_eq!(sim, 0.0, "Zero vector should produce similarity 0.0");
    }

    #[test]
    fn test_reciprocal_rank_fusion_basic() {
        let bm25 = vec![
            ("doc_a".to_string(), 10.0),
            ("doc_b".to_string(), 8.0),
            ("doc_c".to_string(), 5.0),
        ];
        let vec_results = vec![
            ("doc_b".to_string(), 0.95),
            ("doc_d".to_string(), 0.85),
            ("doc_a".to_string(), 0.80),
        ];

        let fused = reciprocal_rank_fusion(&bm25, &vec_results, 60);

        // doc_a: rank 0 in BM25 (1/61) + rank 2 in vec (1/63)
        // doc_b: rank 1 in BM25 (1/62) + rank 0 in vec (1/61)
        // doc_b should be first (highest fused score) since it's top-2 in both lists
        assert_eq!(
            fused[0].0, "doc_b",
            "doc_b should be ranked first (top in both lists)"
        );
        assert_eq!(fused[1].0, "doc_a", "doc_a should be ranked second");
        // doc_c and doc_d appear in only one list each
        assert!(fused.len() == 4, "Should have 4 unique documents");
    }

    #[test]
    fn test_reciprocal_rank_fusion_disjoint() {
        let bm25 = vec![("doc_a".to_string(), 10.0), ("doc_b".to_string(), 8.0)];
        let vec_results = vec![("doc_c".to_string(), 0.9), ("doc_d".to_string(), 0.8)];

        let fused = reciprocal_rank_fusion(&bm25, &vec_results, 60);
        assert_eq!(fused.len(), 4, "All 4 docs should appear");
        // With disjoint lists, rank-0 items from each list tie (1/61 each)
        // They should both be at top but order among ties is unspecified
        let top2_ids: Vec<&str> = fused[..2].iter().map(|(id, _)| id.as_str()).collect();
        assert!(top2_ids.contains(&"doc_a"));
        assert!(top2_ids.contains(&"doc_c"));
    }

    #[test]
    fn test_reciprocal_rank_fusion_empty() {
        let bm25: Vec<(String, f64)> = vec![];
        let vec_results: Vec<(String, f64)> = vec![];
        let fused = reciprocal_rank_fusion(&bm25, &vec_results, 60);
        assert!(fused.is_empty(), "Empty inputs should produce empty output");
    }

    #[test]
    fn test_embedding_blob_roundtrip() {
        let original = vec![0.1_f32, -0.5, 1.0, 0.0, std::f32::consts::PI];
        let blob = embedding_to_blob(&original);
        let recovered = blob_to_embedding(&blob);
        assert_eq!(original.len(), recovered.len());
        for (a, b) in original.iter().zip(recovered.iter()) {
            assert!((a - b).abs() < 1e-7, "Values should roundtrip exactly");
        }
    }

    #[tokio::test]
    async fn test_fallback_to_bm25_without_embeddings() {
        // When no embedding provider is configured, hybrid/semantic queries
        // should gracefully fall back to BM25 keyword search.
        let (idx, _tmp) = create_test_index().await;

        idx.index_document(
            &sample_meta("sandbox.md", "Sandbox Isolation", DocType::Spec),
            "Agent Harbor provides sandbox isolation using Linux namespaces.",
        )
        .await
        .unwrap();

        // Query in Hybrid mode (default) without embedding provider
        let results = idx
            .query(
                "sandbox isolation",
                &QueryOptions {
                    mode: SearchMode::Hybrid,
                    ..Default::default()
                },
            )
            .await
            .unwrap();

        assert!(!results.is_empty(), "Hybrid should fall back to BM25");
        assert_eq!(results[0].document.id, "sandbox.md");
        // Match type should be Keyword since we fell back
        assert_eq!(results[0].match_type, MatchType::Keyword);

        // Semantic-only mode should also fall back gracefully
        let results = idx
            .query(
                "sandbox isolation",
                &QueryOptions {
                    mode: SearchMode::Semantic,
                    ..Default::default()
                },
            )
            .await
            .unwrap();

        assert!(
            !results.is_empty(),
            "Semantic mode should fall back to BM25 without provider"
        );
    }

    /// Test hybrid search with embeddings using the actual fastembed model.
    /// Requires model download (~22MB), run with: cargo test -- --ignored
    #[cfg(feature = "fastembed")]
    #[tokio::test]
    #[ignore = "requires fastembed model download (~22MB); run with --ignored"]
    async fn test_hybrid_search_beats_keyword() {
        use crate::FastEmbedProvider;

        let tmp = NamedTempFile::new().unwrap();
        let idx = SqliteSemanticIndex::open(tmp.path())
            .await
            .unwrap()
            .with_embeddings(Box::new(FastEmbedProvider::new().unwrap()));

        // Index documents
        idx.index_document(
            &sample_meta("agentharborfs.md", "AgentHarborFS", DocType::Spec),
            "AgentHarborFS is a FUSE-based filesystem that provides transparent file access interception for agents, enabling copy-on-write snapshots and audit logging of all file operations.",
        ).await.unwrap();

        idx.index_document(
            &sample_meta("sandbox.md", "Sandbox Isolation", DocType::Spec),
            "Agent Harbor provides sandbox isolation using Linux namespaces, seccomp filters, and filesystem overlays to contain agent operations safely.",
        ).await.unwrap();

        idx.index_document(
            &sample_meta("acp.md", "ACP Protocol", DocType::Spec),
            "The Agent Client Protocol (ACP) defines how agents communicate with the server via JSON-RPC over Unix sockets or WebSocket connections.",
        ).await.unwrap();

        idx.index_document(
            &sample_meta("memory.md", "Agent Memory", DocType::Memory),
            "The agent memory system stores conversation context, learned preferences, and project-specific knowledge in a persistent key-value store.",
        ).await.unwrap();

        // Semantic query: "how to isolate agent filesystem" should find agentharborfs and sandbox
        // even though the exact words don't match perfectly
        let hybrid_results = idx
            .query(
                "how to isolate agent filesystem",
                &QueryOptions {
                    mode: SearchMode::Hybrid,
                    ..Default::default()
                },
            )
            .await
            .unwrap();

        assert!(
            !hybrid_results.is_empty(),
            "Hybrid search should find results"
        );
        // Top results should be agentharborfs.md or sandbox.md (both are about filesystem/isolation)
        let top_ids: Vec<&str> =
            hybrid_results.iter().take(2).map(|r| r.document.id.as_str()).collect();
        assert!(
            top_ids.contains(&"agentharborfs.md") || top_ids.contains(&"sandbox.md"),
            "Top hybrid results should include filesystem/isolation docs, got: {:?}",
            top_ids
        );
        assert_eq!(hybrid_results[0].match_type, MatchType::Hybrid);
    }

    /// Test vector-only search using the actual fastembed model.
    /// Requires model download (~22MB), run with: cargo test -- --ignored
    #[cfg(feature = "fastembed")]
    #[tokio::test]
    #[ignore = "requires fastembed model download (~22MB); run with --ignored"]
    async fn test_vector_only_search() {
        use crate::FastEmbedProvider;

        let tmp = NamedTempFile::new().unwrap();
        let idx = SqliteSemanticIndex::open(tmp.path())
            .await
            .unwrap()
            .with_embeddings(Box::new(FastEmbedProvider::new().unwrap()));

        idx.index_document(
            &sample_meta("agentharborfs.md", "AgentHarborFS", DocType::Spec),
            "AgentHarborFS is a FUSE-based filesystem providing transparent file interception.",
        )
        .await
        .unwrap();

        idx.index_document(
            &sample_meta("acp.md", "ACP Protocol", DocType::Spec),
            "The Agent Client Protocol defines agent-server communication via JSON-RPC.",
        )
        .await
        .unwrap();

        let results = idx
            .query(
                "file system access and interception",
                &QueryOptions {
                    mode: SearchMode::Semantic,
                    ..Default::default()
                },
            )
            .await
            .unwrap();

        assert!(!results.is_empty(), "Vector search should find results");
        assert_eq!(
            results[0].document.id, "agentharborfs.md",
            "Vector search should rank AgentHarborFS highest for filesystem query"
        );
        assert_eq!(results[0].match_type, MatchType::Semantic);
    }

    /// Regression test for the per-statement commits of `index_document`: a
    /// document must land completely or not at all. The vocabulary step is
    /// made to fail by a trigger created through a second connection to the
    /// same database file (real SQLite, nothing mocked).
    #[tokio::test]
    async fn a_failure_while_indexing_leaves_no_partial_document() {
        let (idx, tmp) = create_test_index().await;
        let other = Connection::open(tmp.path()).unwrap();
        other
            .execute_batch(
                "CREATE TRIGGER refuse_terms BEFORE INSERT ON vocabulary
                 BEGIN SELECT RAISE(ABORT, 'refused'); END;",
            )
            .unwrap();

        let meta = sample_meta("partial.md", "Partial", DocType::Spec);
        let err = idx.index_document(&meta, "alpha beta gamma delta").await;
        assert!(
            err.is_err(),
            "the trigger must make the vocabulary step fail"
        );
        assert_eq!(
            idx.document_count().await.unwrap(),
            0,
            "no stored document without its terms"
        );
        let fts: i64 = other.query_row("SELECT COUNT(*) FROM docs_fts", [], |r| r.get(0)).unwrap();
        assert_eq!(fts, 0, "no FTS row without its document");

        // Negative control: with the trigger gone the same call succeeds, so
        // the failure above was the trigger and not the document.
        other.execute_batch("DROP TRIGGER refuse_terms;").unwrap();
        idx.index_document(&meta, "alpha beta gamma delta").await.unwrap();
        assert_eq!(idx.document_count().await.unwrap(), 1);
    }

    /// Regression test: the snippet window is counted in bytes and used to
    /// slice the document, which panicked inside a multi-byte character
    /// (`ah search` over a spec that has `✓` near a hit).
    #[test]
    fn snippets_cut_on_character_boundaries() {
        // Put a 3-byte character on both sides of the hit so that, whatever
        // the window, some window size cuts through one of them.
        let content = format!("{}{} needle {}{}", "✓".repeat(40), "a", "b", "✓".repeat(40));
        for window in 0..60 {
            let snippet = SqliteSemanticIndex::extract_snippet(&content, "needle", window);
            assert!(snippet.contains("needle"), "window {window}: {snippet}");
            // The fallback (no query word present) cuts at `window * 2` bytes.
            let fallback = SqliteSemanticIndex::extract_snippet(&content, "absent", window);
            assert!(!fallback.is_empty() || window == 0, "window {window}");
        }
    }

    #[test]
    fn snippet_offsets_survive_a_character_whose_lowercase_is_longer() {
        // 'İ' (2 bytes) lowercases to 'i̇' (3 bytes): offsets found in a
        // Unicode-lowercased copy would point past the hit in the original.
        let content = format!("{} needle here", "İ".repeat(30));
        let snippet = SqliteSemanticIndex::extract_snippet(&content, "NEEDLE", 8);
        assert!(snippet.contains("needle"), "{snippet}");
    }
}
