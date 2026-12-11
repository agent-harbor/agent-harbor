// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SIE5 (`milestones/2026-11-24-Semantic-Index-Embeddings.milestones.org`):
//! one query over the repositories of a workspace (SI-AREQ4,
//! `specs/Semantic-Index.md` § Workspace Search).
//!
//! The fixture is a workspace of real directories, files and symbolic links,
//! indexed by the real scanner into real SQLite indexes. Vectors come from
//! [`common::stub_embeddings`], a real loopback HTTP server whose header
//! comment says why it stands in for a model: these tests are about how the
//! repositories' rankings are merged, not about the model.

mod common;

use ah_semantic_index::workspace::{
    Repository, WorkspaceIndex, WorkspaceReport, reindex_documents, scanner_config,
};
use ah_semantic_index::{
    EmbeddingProvider, FusionMethod, FusionWeights, HttpEmbeddingProvider, KeywordOnly, MatchType,
    QueryOptions, SearchMode, SqliteSemanticIndex,
    scanner::{ScannerConfig, scan_documents},
};
use common::Log;
use common::stub_embeddings::StubEmbeddings;
use std::path::Path;
use std::sync::Arc;

/// A workspace of four repositories: `alpha`, `beta`, `gamma` (checked out
/// at `tools/gamma`) with one spec each, and `delta` with none. `alpha`'s
/// `specs/Shared.md` links to `beta`'s `specs/Charts.md`, as a mirror would.
fn fixture_workspace() -> (tempfile::TempDir, Vec<Repository>) {
    let dir = tempfile::tempdir().unwrap();
    let files = [
        (
            "alpha/specs/Lighthouse.md",
            "# Lighthouse\n\n## Lamp\n\nThe lamp turns every ten seconds.\n",
        ),
        (
            "beta/specs/Harbour.md",
            "# Harbour\n\n## Moorings\n\nBoats moor at numbered berths along the quay.\n",
        ),
        (
            "beta/specs/Charts.md",
            "# Charts\n\n## Soundings\n\nDepths are charted in metres below the datum.\n",
        ),
        (
            "tools/gamma/specs/Tides.md",
            "# Tides\n\n## Tables\n\nTide tables are published daily for the estuary.\n",
        ),
        ("delta/README.txt", "no specs here\n"),
    ];
    for (path, text) in files {
        let path = dir.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(
        "../../beta/specs/Charts.md",
        dir.path().join("alpha/specs/Shared.md"),
    )
    .unwrap();
    let repositories = [
        ("alpha", "alpha"),
        ("beta", "beta"),
        ("gamma", "tools/gamma"),
        ("delta", "delta"),
    ]
    .into_iter()
    .map(|(name, path)| Repository {
        name: name.into(),
        root: dir.path().join(path),
    })
    .collect();
    (dir, repositories)
}

/// Index every repository and attach `provider` to each index. The
/// repositories in `unembedded` are indexed without it, so their chunks have
/// no vectors (an index with a provider embeds what it indexes).
async fn index_workspace(
    dir: &Path,
    repositories: &[Repository],
    provider: Option<Arc<dyn EmbeddingProvider>>,
    unembedded: &[&str],
) -> WorkspaceIndex {
    let mut members = vec![];
    for repository in repositories {
        let db = dir.join(format!("{}.db", repository.name));
        let embedded = !unembedded.contains(&repository.name.as_str());
        let with_provider = |index: SqliteSemanticIndex| match &provider {
            Some(provider) => index.with_shared_embeddings(provider.clone()),
            None => index,
        };
        let mut index = SqliteSemanticIndex::open(&db).await.unwrap();
        if embedded {
            index = with_provider(index);
        }
        reindex_documents(&index, &scanner_config(repository, repositories))
            .await
            .unwrap();
        if !embedded {
            drop(index);
            index = with_provider(SqliteSemanticIndex::open(&db).await.unwrap());
        }
        members.push((repository.name.clone(), index));
    }
    WorkspaceIndex::new(members, FusionWeights::default(), FusionMethod::default())
}

fn options(mode: SearchMode) -> QueryOptions {
    QueryOptions {
        limit: Some(10),
        mode,
        ..Default::default()
    }
}

/// `(repository, location)` of each result.
fn places(report: &WorkspaceReport) -> Vec<(String, String)> {
    report
        .results
        .iter()
        .map(|r| (r.repository.clone(), r.result.location()))
        .collect()
}

fn stub_provider(stub: &StubEmbeddings) -> Arc<dyn EmbeddingProvider> {
    Arc::new(HttpEmbeddingProvider::new(&stub.endpoint(), "m", stub.dimension(), None).unwrap())
}

#[tokio::test]
async fn sie5_query_spans_repositories_and_names_them() {
    let log = Log::new("sie5_query_spans_repositories_and_names_them");
    let (dir, repositories) = fixture_workspace();
    let stub = StubEmbeddings::start(64);
    let workspace =
        index_workspace(dir.path(), &repositories, Some(stub_provider(&stub)), &[]).await;

    for mode in [SearchMode::Keyword, SearchMode::Hybrid] {
        let report = workspace
            .query_with_report("lamp moorings tide tables", &options(mode))
            .unwrap();
        log.write(&format!("{mode:?}: {:#?}", report.results));
        let places = places(&report);
        for expected in [
            ("alpha", "specs/Lighthouse.md#lamp"),
            ("beta", "specs/Harbour.md#moorings"),
            ("gamma", "specs/Tides.md#tables"),
        ] {
            assert!(
                places.contains(&(expected.0.into(), expected.1.into())),
                "{mode:?}: {expected:?} is among {places:?}"
            );
        }
        // `delta` has no chunks: it neither answers nor stops vectors.
        assert!(report.keyword_only.is_empty(), "{:?}", report.keyword_only);
        let expected_match = match mode {
            SearchMode::Keyword => MatchType::Keyword,
            _ => MatchType::Hybrid,
        };
        assert!(report.results.iter().all(|r| r.result.match_type == expected_match));

        // One ranking: scores fall from the single best result's 1.0, rather
        // than each repository's best scoring 1.0 on its own.
        let scores: Vec<f64> = report.results.iter().map(|r| r.result.score).collect();
        assert!(
            scores.windows(2).all(|w| w[0] >= w[1]),
            "{mode:?}: {scores:?}"
        );
        assert_eq!(scores[0], 1.0);
        assert_eq!(
            scores.iter().filter(|s| **s == 1.0).count(),
            1,
            "{mode:?}: a repository's best is scored against the workspace's: {scores:?}"
        );
    }

    // The best section is first whichever repository it is in: here the
    // second repository's.
    let report = workspace
        .query_with_report("moorings berths quay", &options(SearchMode::Hybrid))
        .unwrap();
    assert_eq!(
        places(&report)[0],
        ("beta".into(), "specs/Harbour.md#moorings".into())
    );
    let coverage = report.vectors.expect("coverage");
    assert_eq!(coverage.embedded, coverage.chunks, "{coverage:?}");
    assert!(
        coverage.chunks >= 4,
        "summed over the repositories: {coverage:?}"
    );

    // The JSON of a result is the result's, with its repository.
    let json = serde_json::to_value(&report.results[0]).unwrap();
    assert_eq!(json["repository"], "beta");
    assert_eq!(json["document"]["source_path"], "specs/Harbour.md");
}

#[cfg(unix)]
#[tokio::test]
async fn sie5_a_document_another_repository_links_is_listed_once() {
    let (dir, repositories) = fixture_workspace();
    let alpha = &repositories[0];

    // Negative control: scanned on its own, alpha lists the linked file.
    let alone: Vec<String> = scan_documents(&ScannerConfig::new(&alpha.root))
        .into_iter()
        .map(|d| d.meta.source_path)
        .collect();
    assert!(alone.contains(&"specs/Shared.md".to_string()), "{alone:?}");

    // In the workspace it is beta's document, listed once, under beta.
    let in_workspace: Vec<String> = scan_documents(&scanner_config(alpha, &repositories))
        .into_iter()
        .map(|d| d.meta.source_path)
        .collect();
    assert_eq!(in_workspace, vec!["specs/Lighthouse.md".to_string()]);

    let workspace = index_workspace(dir.path(), &repositories, None, &[]).await;
    let report = workspace
        .query_with_report(
            "soundings charted metres datum",
            &options(SearchMode::Keyword),
        )
        .unwrap();
    let charts: Vec<_> = places(&report)
        .into_iter()
        .filter(|(_, location)| location.contains("Charts") || location.contains("Shared"))
        .collect();
    assert!(
        charts.contains(&("beta".into(), "specs/Charts.md#soundings".into())),
        "{charts:?}"
    );
    // Every section of it is beta's Charts.md, each once.
    assert!(
        charts
            .iter()
            .all(|(repo, location)| repo == "beta" && location.starts_with("specs/Charts.md#")),
        "{charts:?}"
    );
    let unique: std::collections::HashSet<_> = charts.iter().collect();
    assert_eq!(unique.len(), charts.len(), "{charts:?}");
}

#[tokio::test]
async fn sie5_a_repository_without_vectors_makes_the_query_keyword_only_and_is_named() {
    let (dir, repositories) = fixture_workspace();
    let stub = StubEmbeddings::start(64);
    let workspace = index_workspace(
        dir.path(),
        &repositories,
        Some(stub_provider(&stub)),
        &["gamma"],
    )
    .await;

    let report = workspace
        .query_with_report("lamp moorings tide tables", &options(SearchMode::Hybrid))
        .unwrap();
    assert_eq!(report.keyword_only.len(), 1, "{:?}", report.keyword_only);
    assert_eq!(report.keyword_only[0].repository, "gamma");
    assert!(matches!(
        report.keyword_only[0].reason,
        KeywordOnly::NoVectors { .. }
    ));
    assert_eq!(
        report.keyword_only[0].to_string(),
        "keyword-only: no document has vectors of openai-compatible:m yet; \
         run `ah search reindex` (in gamma)"
    );
    // Every repository ranked by keywords, and each still answers.
    assert!(report.results.iter().all(|r| r.result.match_type == MatchType::Keyword));
    let repositories: Vec<&str> = report.results.iter().map(|r| r.repository.as_str()).collect();
    for name in ["alpha", "beta", "gamma"] {
        assert!(repositories.contains(&name), "{repositories:?}");
    }
    let coverage = report.vectors.expect("coverage");
    assert!(coverage.is_partial(), "{coverage:?}");
}
