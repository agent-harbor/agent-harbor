// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SQLite + FTS5 backend for the Semantic Index.

use crate::{
    DocType, DocumentMeta, MatchType, QueryOptions, RankedResult, Result, SemanticIndex,
    SemanticIndexError,
};
use rusqlite::{Connection, params};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use tracing::debug;

/// SQLite-backed semantic index using FTS5 for keyword search.
pub struct SqliteSemanticIndex {
    conn: Mutex<Connection>,
    #[allow(dead_code)] // Used in future milestones (M1: vector search)
    db_path: PathBuf,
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
        })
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

    fn extract_snippet(content: &str, query: &str, window: usize) -> String {
        // Find the first occurrence of any query word in the content
        let query_words: Vec<&str> = query.split_whitespace().collect();
        let content_lower = content.to_lowercase();

        for word in &query_words {
            if let Some(pos) = content_lower.find(&word.to_lowercase()) {
                let start = pos.saturating_sub(window);
                let end = (pos + word.len() + window).min(content.len());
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
        let end = content.len().min(window * 2);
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

        // Remove existing FTS entry if updating
        conn.execute("DELETE FROM docs_fts WHERE id = ?1", params![meta.id])?;

        conn.execute(
            "INSERT OR REPLACE INTO documents (id, source_path, doc_type, title, content, content_hash, last_modified, tags)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                meta.id,
                meta.source_path,
                doc_type,
                meta.title,
                content,
                hash,
                meta.last_modified,
                tags_json,
            ],
        )?;

        // Sync to FTS5
        conn.execute(
            "INSERT INTO docs_fts (id, title, content, tags) VALUES (?1, ?2, ?3, ?4)",
            params![meta.id, meta.title, content, tags_json],
        )?;

        Self::update_vocabulary(&conn, &content)?;

        debug!(id = %meta.id, "Indexed document");
        Ok(())
    }

    async fn query(&self, text: &str, options: &QueryOptions) -> Result<Vec<RankedResult>> {
        let text = text.to_string();
        let options = options.clone();
        let conn = self.conn.lock().unwrap();

        let limit = options.limit.unwrap_or(10);

        // BM25 search via FTS5 (standalone table, joined on id)
        let mut query_sql = String::from(
            "SELECT d.id, d.source_path, d.doc_type, d.title, d.content, d.last_modified, d.tags,
                    bm25(docs_fts) as score
             FROM docs_fts f
             JOIN documents d ON d.id = f.id
             WHERE docs_fts MATCH ?1",
        );

        // Add doc_type filter
        if let Some(ref doc_types) = options.doc_types {
            let types: Vec<String> =
                doc_types.iter().map(|dt| format!("'{}'", Self::doc_type_to_str(*dt))).collect();
            query_sql.push_str(&format!(" AND d.doc_type IN ({})", types.join(",")));
        }

        query_sql.push_str(&format!(" ORDER BY score LIMIT {}", limit));

        // Escape FTS5 query: wrap each word in double quotes to avoid syntax errors
        let fts_query: String = text
            .split_whitespace()
            .map(|w| format!("\"{}\"", w.replace('"', "")))
            .collect::<Vec<_>>()
            .join(" ");

        let mut stmt = conn.prepare(&query_sql)?;
        let results = stmt.query_map(params![fts_query], |row| {
            let id: String = row.get(0)?;
            let source_path: String = row.get(1)?;
            let doc_type_str: String = row.get(2)?;
            let title: String = row.get(3)?;
            let content: String = row.get(4)?;
            let last_modified: String = row.get(5)?;
            let tags_json: Option<String> = row.get(6)?;
            let score: f64 = row.get(7)?;

            let tags: Vec<String> =
                tags_json.and_then(|j| serde_json::from_str(&j).ok()).unwrap_or_default();

            Ok(RankedResult {
                document: DocumentMeta {
                    id,
                    source_path,
                    doc_type: Self::str_to_doc_type(&doc_type_str),
                    title,
                    last_modified,
                    tags,
                },
                score: -score, // BM25 returns negative scores in FTS5; negate to make higher = better
                snippet: Self::extract_snippet(&content, &text, 150),
                match_type: MatchType::Keyword,
            })
        })?;

        let mut ranked: Vec<RankedResult> = results.filter_map(|r| r.ok()).collect();

        // Normalize scores to 0.0-1.0
        if let Some(max_score) = ranked.iter().map(|r| r.score).reduce(f64::max) {
            if max_score > 0.0 {
                for r in &mut ranked {
                    r.score /= max_score;
                }
            }
        }

        // Apply min_score filter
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
            &sample_meta("agentfs.md", "AgentFS", DocType::Spec),
            "AgentFS is a FUSE-based filesystem that provides transparent file access interception for agents, enabling copy-on-write snapshots and audit logging.",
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
            "AgentFS provides FUSE-based filesystem access. ACP uses JSON-RPC. sqlite-vec enables vector search.",
        ).await.unwrap();

        let vocab = idx.vocabulary().await.unwrap();
        assert!(
            vocab.contains(&"AgentFS".to_string()),
            "Vocabulary should contain 'AgentFS'"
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
}
