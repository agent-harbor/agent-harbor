// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SIE2 (`milestones/2026-11-24-Semantic-Index-Embeddings.milestones.org`):
//! heading-aware chunking with section anchors (SI-AREQ3) and a document
//! listed once although a mirror exposes it twice (SI-AREQ4), in
//! `specs/Semantic-Index.md`.
//!
//! Nothing is mocked: fixture files on the real filesystem (with real
//! symbolic links), the real scanner, the real SQLite/FTS5 index and its
//! query. The index written before chunking is made with the SQL that older
//! versions ran, through a second SQLite connection.

mod common;

use ah_semantic_index::evaluation::index_corpus;
use ah_semantic_index::{
    DocType, DocumentMeta, QueryOptions, SearchMode, SemanticIndex, SqliteSemanticIndex,
};
use common::Log;
use std::collections::HashSet;
use std::fmt::Write as _;

fn keyword(limit: usize) -> QueryOptions {
    QueryOptions {
        limit: Some(limit),
        mode: SearchMode::Keyword,
        ..Default::default()
    }
}

/// A spec of `sections` sections of ten lines each. Section `defining`
/// defines the term; `mentions` other sections name it once in passing.
fn long_spec(sections: usize, defining: usize, mentions: &[usize]) -> String {
    let mut spec = String::from("# Coordination\n\nHow replicas agree.\n\n");
    for i in 0..sections {
        if i == defining {
            spec.push_str(
                "## Quorum lease\n\n\
                 A quorum lease is a time-bounded grant that a majority of replicas give one\n\
                 replica. While the quorum lease holds, that replica answers reads locally.\n\
                 A quorum lease expires unless renewed before its deadline.\n\n\
                 Renewal needs the same majority.\n\n\n\n",
            );
            continue;
        }
        let _ = writeln!(spec, "## Replica topic {i}\n");
        for line in 0..8 {
            if line == 3 && mentions.contains(&i) {
                spec.push_str("This path is unaffected by any quorum lease in force.\n");
            } else {
                let _ = writeln!(
                    spec,
                    "Replica {i} records event {line} in its journal and forwards it to peers."
                );
            }
        }
    }
    spec
}

#[tokio::test]
async fn sie2_term_defined_deep_in_a_long_spec_finds_its_section() {
    let log = Log::new("sie2_term_defined_deep_in_a_long_spec_finds_its_section");
    let mentions: Vec<usize> = (0..300).step_by(12).filter(|i| *i != 150).collect();
    let spec = long_spec(300, 150, &mentions);
    // Vacuity guards: a long spec, and the term is in many other sections.
    assert!(
        spec.lines().count() > 2_900,
        "{} lines",
        spec.lines().count()
    );
    assert!(mentions.len() >= 20);

    let dir = tempfile::tempdir().unwrap();
    let specs = dir.path().join("specs");
    std::fs::create_dir_all(&specs).unwrap();
    std::fs::write(specs.join("Coordination.md"), &spec).unwrap();
    // Another document that uses the term, so the right document alone is
    // not enough.
    std::fs::write(
        specs.join("Reads.md"),
        "# Reads\n\n## Local reads\n\nA local read needs a quorum lease. See the quorum lease.\n",
    )
    .unwrap();

    let index = index_corpus(dir.path(), &dir.path().join("index.db")).await.unwrap();
    let results = index.query("quorum lease", &keyword(5)).await.unwrap();
    for r in &results {
        log.write(&format!("{} {:.3}", r.location(), r.score));
    }

    let found = results
        .iter()
        .position(|r| r.location() == "specs/Coordination.md#quorum-lease")
        .map(|i| i + 1);
    assert!(
        found.is_some(),
        "the defining section is not in the top five"
    );
    let hit = &results[found.unwrap() - 1];
    let section = hit.section.as_ref().unwrap();
    assert_eq!(section.heading, "Quorum lease");
    assert_eq!(section.heading_path, ["Coordination", "Quorum lease"]);
    assert!(
        hit.snippet.to_lowercase().contains("quorum lease"),
        "{}",
        hit.snippet
    );

    // Each result is a different section.
    let places: HashSet<String> = results.iter().map(|r| r.location()).collect();
    assert_eq!(places.len(), results.len());
}

#[cfg(unix)]
#[tokio::test]
async fn sie2_mirrored_document_appears_once() {
    let log = Log::new("sie2_mirrored_document_appears_once");
    let dir = tempfile::tempdir().unwrap();
    let specs = dir.path().join("specs");
    std::fs::create_dir_all(specs.join("guides")).unwrap();
    std::fs::write(
        specs.join("Lanterns.md"),
        "# Lanterns\n\n## Wicks\n\nLantern wicks are trimmed.\n",
    )
    .unwrap();
    std::fs::write(
        specs.join("guides/Wicks.md"),
        "# Wicks guide\n\nTrim lantern wicks daily.\n",
    )
    .unwrap();
    // This repository's `specs/Public -> .`, and a second name for a subdirectory.
    std::os::unix::fs::symlink(".", specs.join("Public")).unwrap();
    std::os::unix::fs::symlink("guides", specs.join("mirror")).unwrap();

    let index = index_corpus(dir.path(), &dir.path().join("index.db")).await.unwrap();
    assert_eq!(
        index.document_count().await.unwrap(),
        2,
        "two files, two documents"
    );

    let results = index.query("lantern wicks", &keyword(10)).await.unwrap();
    for r in &results {
        log.write(&r.location());
    }
    let mut paths: Vec<&str> = results.iter().map(|r| r.document.source_path.as_str()).collect();
    paths.sort_unstable();
    paths.dedup();
    assert_eq!(
        paths,
        ["specs/Lanterns.md", "specs/guides/Wicks.md"],
        "each document once, by its real path"
    );
    let places: HashSet<String> = results.iter().map(|r| r.location()).collect();
    assert_eq!(places.len(), results.len(), "no section is listed twice");
    assert!(places.contains("specs/Lanterns.md#wicks"));
}

/// An index built before chunking (schema 0: whole documents in `docs_fts`)
/// is chunked from its stored content on open. Without that, it would open
/// with no chunks and answer every query with nothing.
#[tokio::test]
async fn sie2_an_index_built_before_chunking_is_chunked_when_opened() {
    let tmp = tempfile::NamedTempFile::new().unwrap();
    {
        let old = rusqlite::Connection::open(tmp.path()).unwrap();
        old.execute_batch(
            "CREATE TABLE documents (
                rowid INTEGER PRIMARY KEY, id TEXT UNIQUE NOT NULL, source_path TEXT NOT NULL,
                doc_type TEXT NOT NULL, title TEXT NOT NULL, content TEXT NOT NULL,
                content_hash TEXT NOT NULL, last_modified TEXT NOT NULL, tags TEXT,
                indexed_at TEXT NOT NULL DEFAULT (datetime('now')), embedding BLOB);
             CREATE VIRTUAL TABLE docs_fts USING fts5(id, title, content, tags, tokenize='porter unicode61');
             CREATE TABLE vocabulary (term TEXT PRIMARY KEY, frequency INTEGER NOT NULL DEFAULT 1,
                doc_count INTEGER NOT NULL DEFAULT 1);
             INSERT INTO documents (id, source_path, doc_type, title, content, content_hash, last_modified, tags)
               VALUES ('specs/Kites.md', 'specs/Kites.md', 'spec', 'Kites',
                       '# Kites\n\n## Bridles\n\nA bridle sets the kite angle.\n', 'h', '0', '[]');",
        )
        .unwrap();
    }

    let index = SqliteSemanticIndex::open(tmp.path()).await.unwrap();
    let results = index.query("bridle", &keyword(5)).await.unwrap();
    assert_eq!(results.len(), 1, "the old document is searchable");
    assert_eq!(results[0].location(), "specs/Kites.md#bridles");

    let check = rusqlite::Connection::open(tmp.path()).unwrap();
    let version: i64 = check.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
    assert_eq!(version, ah_semantic_index::SCHEMA_VERSION);
    let old_table: i64 = check
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE name = 'docs_fts'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(old_table, 0, "the whole-document table is dropped");
    drop(index);

    // Opening again does not chunk the document a second time.
    let index = SqliteSemanticIndex::open(tmp.path()).await.unwrap();
    assert_eq!(index.query("bridle", &keyword(5)).await.unwrap().len(), 1);

    // A newer schema is refused rather than misread.
    check.execute_batch("PRAGMA user_version = 99;").unwrap();
    drop(index);
    let err = SqliteSemanticIndex::open(tmp.path()).await.err().unwrap().to_string();
    assert!(err.contains("newer"), "{err}");
}

#[tokio::test]
async fn sie2_reindexing_a_document_replaces_its_chunks() {
    let tmp = tempfile::NamedTempFile::new().unwrap();
    let index = SqliteSemanticIndex::open(tmp.path()).await.unwrap();
    let meta = DocumentMeta {
        id: "specs/Bells.md".into(),
        source_path: "specs/Bells.md".into(),
        doc_type: DocType::Spec,
        title: "Bells".into(),
        last_modified: "0".into(),
        tags: vec![],
    };
    index
        .index_document(&meta, "# Bells\n\n## Clappers\n\nbronze clappers\n")
        .await
        .unwrap();
    assert!(index.update(&meta, "# Bells\n\n## Ropes\n\nhemp ropes\n").await.unwrap());

    assert!(
        index.query("clappers", &keyword(5)).await.unwrap().is_empty(),
        "old chunks are gone"
    );
    let ropes = index.query("ropes", &keyword(5)).await.unwrap();
    assert_eq!(
        ropes.iter().map(|r| r.location()).collect::<Vec<_>>(),
        ["specs/Bells.md#ropes"]
    );

    index.remove(&meta.id).await.unwrap();
    assert!(index.query("ropes", &keyword(5)).await.unwrap().is_empty());
}
