// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Docset ingester: reads Dash/Zeal docsets and imports entries into the Semantic Index.

use crate::{DocType, DocumentMeta, Result, SemanticIndex};
use std::path::{Path, PathBuf};
use tracing::{debug, warn};

/// The prefix of a docset entry's document id; the rest is
/// `<docset>/<entry>`. A reindex keeps these, which are not files of the scan.
pub const DOCSET_ID_PREFIX: &str = "docset:";

/// Discover docset directories in the given path.
pub fn discover_docsets(docsets_dir: &Path) -> Vec<PathBuf> {
    let mut docsets = Vec::new();
    if let Ok(entries) = std::fs::read_dir(docsets_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("docset") && path.is_dir() {
                docsets.push(path);
            }
        }
    }
    docsets
}

/// Ingest entries from a single docset into the semantic index.
pub async fn ingest_docset(index: &impl SemanticIndex, docset_path: &Path) -> Result<usize> {
    let db_path = docset_path.join("Contents/Resources/docSet.dsidx");
    if !db_path.exists() {
        warn!(path = %docset_path.display(), "Docset has no docSet.dsidx, skipping");
        return Ok(0);
    }

    let docset_name = docset_path.file_stem().and_then(|s| s.to_str()).unwrap_or("unknown");

    // A docset is downloaded from a third party, so its index is a foreign
    // database: open it with the untrusted-database hardening (read-only,
    // `trusted_schema = OFF`, defensive, `quick_check` first; see
    // `ah-foreign-sqlite`).
    let conn = ah_foreign_sqlite::open_foreign_sqlite(
        &db_path,
        ah_foreign_sqlite::ForeignOpenOptions::new(),
    )?;

    // Read entries from the searchIndex table
    let mut stmt = conn.prepare("SELECT name, type, path FROM searchIndex ORDER BY name")?;

    let entries: Vec<(String, String, String)> = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?
        .filter_map(|r| r.ok())
        .collect();

    debug!(
        docset = docset_name,
        entries = entries.len(),
        "Ingesting docset"
    );

    let mut count = 0;
    for (name, entry_type, path) in &entries {
        let id = format!("{DOCSET_ID_PREFIX}{docset_name}/{name}");
        let content = format!("{name} ({entry_type}) — from {docset_name} docset. Path: {path}");

        let meta = DocumentMeta {
            id: id.clone(),
            source_path: format!("{docset_name}.docset/{path}"),
            doc_type: DocType::DependencyDoc,
            title: name.clone(),
            last_modified: String::new(),
            tags: vec![docset_name.to_string(), entry_type.clone()],
        };

        index.index_document(&meta, &content).await?;
        count += 1;
    }

    debug!(
        docset = docset_name,
        indexed = count,
        "Docset ingestion complete"
    );
    Ok(count)
}

/// Ingest all docsets from a directory into the semantic index.
pub async fn ingest_all_docsets(index: &impl SemanticIndex, docsets_dir: &Path) -> Result<usize> {
    let docsets = discover_docsets(docsets_dir);
    let mut total = 0;
    for docset in &docsets {
        match ingest_docset(index, docset).await {
            Ok(count) => total += count,
            Err(e) => warn!(docset = %docset.display(), error = %e, "Failed to ingest docset"),
        }
    }
    Ok(total)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SqliteSemanticIndex;
    use std::fs;

    /// Create a minimal docset directory structure with a searchIndex table.
    fn create_test_docset(dir: &Path, name: &str, entries: &[(&str, &str, &str)]) -> PathBuf {
        let docset_dir = dir.join(format!("{name}.docset"));
        let resources_dir = docset_dir.join("Contents/Resources");
        fs::create_dir_all(&resources_dir).unwrap();

        let db_path = resources_dir.join("docSet.dsidx");
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE searchIndex (
                id INTEGER PRIMARY KEY,
                name TEXT NOT NULL,
                type TEXT NOT NULL,
                path TEXT NOT NULL
            );",
        )
        .unwrap();

        let mut stmt = conn
            .prepare("INSERT INTO searchIndex (name, type, path) VALUES (?1, ?2, ?3)")
            .unwrap();
        for (entry_name, entry_type, entry_path) in entries {
            stmt.execute(rusqlite::params![entry_name, entry_type, entry_path]).unwrap();
        }

        docset_dir
    }

    #[test]
    fn test_discover_docsets_finds_docset_dirs() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();

        // Create two docsets and one non-docset directory
        fs::create_dir_all(root.join("Rust.docset/Contents")).unwrap();
        fs::create_dir_all(root.join("Python.docset/Contents")).unwrap();
        fs::create_dir_all(root.join("not-a-docset/Contents")).unwrap();
        // A file ending in .docset (not a directory) should be ignored
        fs::write(root.join("fake.docset"), "not a dir").unwrap();

        let mut found = discover_docsets(root);
        found.sort();

        assert_eq!(found.len(), 2);
        assert!(found[0].ends_with("Python.docset"));
        assert!(found[1].ends_with("Rust.docset"));
    }

    #[test]
    fn test_discover_docsets_empty_dir() {
        let dir = tempfile::tempdir().unwrap();
        let found = discover_docsets(dir.path());
        assert!(found.is_empty());
    }

    #[test]
    fn test_discover_docsets_nonexistent_dir() {
        let found = discover_docsets(Path::new("/nonexistent/path/docsets"));
        assert!(found.is_empty());
    }

    #[tokio::test]
    async fn test_ingest_docset_indexes_entries() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();

        let docset_path = create_test_docset(
            root,
            "TestLib",
            &[
                ("Vec", "Class", "structs/Vec.html"),
                ("HashMap", "Class", "structs/HashMap.html"),
                ("println!", "Macro", "macros/println.html"),
            ],
        );

        let db_path = root.join("test-index.db");
        let index = SqliteSemanticIndex::open(&db_path).await.unwrap();

        let count = ingest_docset(&index, &docset_path).await.unwrap();
        assert_eq!(count, 3);
        assert_eq!(index.document_count().await.unwrap(), 3);
    }

    #[tokio::test]
    async fn test_ingest_docset_skips_missing_db() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();

        // Create a .docset dir without the SQLite DB
        let docset_path = root.join("Empty.docset");
        fs::create_dir_all(&docset_path).unwrap();

        let db_path = root.join("test-index.db");
        let index = SqliteSemanticIndex::open(&db_path).await.unwrap();

        let count = ingest_docset(&index, &docset_path).await.unwrap();
        assert_eq!(count, 0);
    }

    #[tokio::test]
    async fn test_ingest_all_docsets() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();

        create_test_docset(root, "Alpha", &[("foo", "Function", "foo.html")]);
        create_test_docset(
            root,
            "Beta",
            &[
                ("bar", "Function", "bar.html"),
                ("baz", "Class", "baz.html"),
            ],
        );

        let db_path = root.join("test-index.db");
        let index = SqliteSemanticIndex::open(&db_path).await.unwrap();

        let total = ingest_all_docsets(&index, root).await.unwrap();
        assert_eq!(total, 3);
        assert_eq!(index.document_count().await.unwrap(), 3);
    }

    /// SDS2: a docset is downloaded from a third party, so its index goes
    /// through the hardened foreign open. A `docSet.dsidx` that is not a
    /// database is refused by `quick_check` (`ForeignDatabase`, not the plain
    /// `Sqlite` error an unhardened open would give at the first query), and
    /// nothing is indexed from it.
    #[tokio::test]
    async fn test_ingest_docset_refuses_non_database_index_through_hardened_open() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let docset_path = root.join("Invented.docset");
        let resources_dir = docset_path.join("Contents/Resources");
        fs::create_dir_all(&resources_dir).unwrap();
        fs::write(
            resources_dir.join("docSet.dsidx"),
            b"invented non-database bytes ".repeat(300),
        )
        .unwrap();

        let index = SqliteSemanticIndex::open(&root.join("test-index.db")).await.unwrap();
        let error = ingest_docset(&index, &docset_path)
            .await
            .expect_err("a non-database docset index must be refused");
        assert!(
            matches!(
                error,
                crate::SemanticIndexError::ForeignDatabase(
                    ah_foreign_sqlite::ForeignSqliteError::IntegrityCheckFailed { .. }
                )
            ),
            "{error}"
        );
        assert_eq!(index.document_count().await.unwrap(), 0);
    }
}
