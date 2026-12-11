// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SIE3 (`milestones/2026-11-24-Semantic-Index-Embeddings.milestones.org`):
//! embedding providers wired into the index (SI-AREQ1, SI-AREQ2 and SI-AREQ6
//! of `specs/Semantic-Index.md`).
//!
//! The HTTP provider talks to [`common::stub_embeddings`], a real loopback
//! HTTP server whose header comment says why it stands in for the endpoint.
//! Everything else is real: files, scanner, SQLite index, the configuration
//! types and their policy floor, and (in the evaluation test) the local ONNX
//! model.

mod common;

use ah_config_types::policy_floor::{ConfigScopeTier, ScopeRef};
use ah_config_types::semantic_index::{SemanticIndexLayer, resolve_semantic_index};
use ah_semantic_index::evaluation::{
    EvalSet, IndexRetriever, OFFLINE_DEFAULT_HEADING, RecordedResult, evaluate, index_corpus_with,
};
use ah_semantic_index::settings::{ProcessSecrets, SearchSettings};
use ah_semantic_index::{
    EmbeddingSettings, HttpEmbeddingProvider, IndexQueryRequest, KeywordOnly, MatchType,
    QueryOptions, SearchMode, SemanticIndex, SqliteSemanticIndex, query_index_in_process,
};
use common::stub_embeddings::StubEmbeddings;
use common::{Log, repo_root};
use std::collections::BTreeSet;

fn hybrid(limit: usize) -> QueryOptions {
    QueryOptions {
        limit: Some(limit),
        mode: SearchMode::Hybrid,
        ..Default::default()
    }
}

/// Where a workspace's index is for the daemon's query
/// (`IndexQueryRequest::db_path`), which reads an index only inside the
/// workspace's state directory.
fn state_dir_index(repo: &std::path::Path) -> std::path::PathBuf {
    let state_dir = repo.join(".ah");
    std::fs::create_dir_all(&state_dir).unwrap();
    state_dir.join("semantic-index.db")
}

/// Three small specs.
fn fixture_repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let specs = dir.path().join("specs");
    std::fs::create_dir_all(&specs).unwrap();
    for (name, text) in [
        (
            "Lighthouse.md",
            "# Lighthouse\n\n## Lamp\n\nThe lamp turns every ten seconds.\n",
        ),
        (
            "Harbour.md",
            "# Harbour\n\n## Moorings\n\nBoats moor at numbered berths.\n",
        ),
        (
            "Tides.md",
            "# Tides\n\n## Tables\n\nTide tables are published daily.\n",
        ),
    ] {
        std::fs::write(specs.join(name), text).unwrap();
    }
    dir
}

fn provider(stub: &StubEmbeddings, model: &str) -> Box<HttpEmbeddingProvider> {
    Box::new(HttpEmbeddingProvider::new(&stub.endpoint(), model, stub.dimension(), None).unwrap())
}

#[tokio::test]
async fn sie3_hybrid_search_ranks_with_an_endpoint_and_sends_its_key() {
    let stub = StubEmbeddings::start(32);
    let repo = fixture_repo();
    let key_provider = Box::new(
        HttpEmbeddingProvider::new(&stub.endpoint(), "m", 32, Some("token-1".into())).unwrap(),
    );
    let index = index_corpus_with(
        repo.path(),
        &repo.path().join("index.db"),
        Some(key_provider),
    )
    .await
    .unwrap();
    let coverage = index.vector_coverage().unwrap().unwrap();
    assert!(
        coverage.chunks > 0 && !coverage.is_partial(),
        "{coverage:?}"
    );
    assert_eq!(coverage.model, "openai-compatible:m");
    assert_eq!(stub.last_authorization().as_deref(), Some("Bearer token-1"));

    let report = index.query_with_report("lamp turns", &hybrid(5)).await.unwrap();
    assert_eq!(report.keyword_only, None);
    assert_eq!(report.results[0].location(), "specs/Lighthouse.md#lamp");
    assert_eq!(report.results[0].match_type, MatchType::Hybrid);
}

#[tokio::test]
async fn sie3_provider_outage_prints_keyword_only_notice() {
    let log = Log::new("sie3_provider_outage_prints_keyword_only_notice");
    let stub = StubEmbeddings::start(32);
    let (endpoint, dimension) = (stub.endpoint(), stub.dimension());
    let repo = fixture_repo();
    let db = state_dir_index(repo.path());
    drop(index_corpus_with(repo.path(), &db, Some(provider(&stub, "m"))).await.unwrap());
    // The endpoint goes away: its port now refuses connections.
    stub.stop();

    // Through the request the daemon sends, with the provider from settings.
    let answer = query_index_in_process(IndexQueryRequest {
        db_path: db.clone(),
        query: Some("tide tables".into()),
        options: hybrid(5),
        embedding: Some(EmbeddingSettings::OpenAiCompatible {
            endpoint,
            model: "m".into(),
            dimension,
            api_key: None,
        }),
    })
    .await
    .unwrap();
    let reason = answer.keyword_only.expect("the outage is reported");
    let notice = reason.to_string();
    log.write(&notice);
    assert!(
        matches!(reason, KeywordOnly::ProviderFailed { .. }),
        "{reason:?}"
    );
    assert!(
        notice.starts_with("keyword-only: the embedding provider failed"),
        "{notice}"
    );
    assert!(
        notice.to_lowercase().contains("refused"),
        "names the cause: {notice}"
    );
    // The search itself still answers, by keywords.
    assert_eq!(answer.results[0].location(), "specs/Tides.md#tables");
    assert_eq!(answer.results[0].match_type, MatchType::Keyword);

    // Negative control: asking for keywords is not a fallback and says nothing.
    let index = SqliteSemanticIndex::open(&db).await.unwrap();
    let keyword = QueryOptions {
        mode: SearchMode::Keyword,
        ..hybrid(5)
    };
    assert_eq!(
        index.query_with_report("tide tables", &keyword).await.unwrap().keyword_only,
        None
    );
    // And without any provider, hybrid says that there is none.
    let report = index.query_with_report("tide tables", &hybrid(5)).await.unwrap();
    assert_eq!(report.keyword_only, Some(KeywordOnly::NoProvider));
}

/// SI-AREQ1: a chunk the endpoint refuses (longer than its model accepts) is
/// reported, never silently left without a vector, and costs no other chunk
/// its vector.
#[tokio::test]
async fn sie3_a_chunk_the_endpoint_refuses_is_reported_and_its_neighbours_are_embedded() {
    let stub = StubEmbeddings::start_with_limit(32, 200);
    let repo = fixture_repo();
    std::fs::write(
        repo.path().join("specs/Logbook.md"),
        format!(
            "# Logbook\n\n## Entries\n\n{}\n\n## Short\n\nA short note.\n",
            "The keeper writes the weather into the logbook. ".repeat(10)
        ),
    )
    .unwrap();
    let index = SqliteSemanticIndex::open(&repo.path().join("index.db"))
        .await
        .unwrap()
        .with_embeddings(provider(&stub, "m"));
    for doc in ah_semantic_index::evaluation::load_corpus(repo.path()) {
        index.index_document(&doc.meta, &doc.content).await.unwrap();
    }

    let coverage = index.vector_coverage().unwrap().unwrap();
    assert_eq!(coverage.rejected, 1, "{coverage:?}");
    assert_eq!(
        coverage.embedded,
        coverage.chunks - 1,
        "the neighbours of the long chunk have vectors"
    );
    let why = coverage.rejection.clone().unwrap();
    assert!(why.contains("HTTP 413"), "{why}");

    // Reindexing tries it again and reports it again.
    let report = index.refresh_embeddings().unwrap();
    assert_eq!((report.embedded, report.rejected), (0, 1));
    assert!(report.rejection.unwrap().contains("refused"));

    // The query says so, and the refused chunk is still found by keywords.
    let answer = index.query_with_report("keeper weather logbook", &hybrid(5)).await.unwrap();
    assert_eq!(answer.vectors.as_ref().unwrap().rejected, 1);
    assert!(
        answer.results.iter().any(|r| r.location() == "specs/Logbook.md#entries"),
        "{:?}",
        answer.results.iter().map(|r| r.location()).collect::<Vec<_>>()
    );
}

fn layer(tag: &str, tier: ConfigScopeTier, text: &str) -> SemanticIndexLayer {
    let doc = serde_json::to_value(toml::from_str::<toml::Value>(text).unwrap()).unwrap();
    SemanticIndexLayer::from_layer_document(ScopeRef::new(tag, tier), &doc)
        .unwrap()
        .unwrap()
}

#[tokio::test]
async fn sie3_repository_config_cannot_set_the_endpoint() {
    let log = Log::new("sie3_repository_config_cannot_set_the_endpoint");
    let stub = StubEmbeddings::start(32);
    let repo = fixture_repo();
    let section = format!(
        "[semantic-index]\nembedding-provider = \"openai-compatible\"\n\
         embedding-endpoint = \"{}\"\nembedding-model = \"m\"\nembedding-dim = 32\n",
        stub.endpoint()
    );

    // The repository's own configuration names the endpoint.
    let resolved = resolve_semantic_index(
        &[layer("repo", ConfigScopeTier::Untrusted, &section)],
        &BTreeSet::new(),
    );
    let settings = SearchSettings::from_config(&resolved, &ProcessSecrets).unwrap();
    let why = settings.embedding_unavailable.clone().expect("no provider, and why");
    log.write(&why);
    assert!(settings.embedding.is_none());
    assert!(
        why.contains("semantic-index.embedding-endpoint set by the repo scope is ignored"),
        "{why}"
    );

    // Indexing and searching with those settings sends the stub nothing.
    let db = state_dir_index(repo.path());
    drop(index_corpus_with(repo.path(), &db, None).await.unwrap());
    let answer = query_index_in_process(IndexQueryRequest {
        db_path: db.clone(),
        query: Some("lamp".into()),
        options: hybrid(5),
        embedding: settings.embedding,
    })
    .await
    .unwrap();
    assert_eq!(answer.keyword_only, Some(KeywordOnly::NoProvider));
    assert_eq!(
        stub.requests(),
        0,
        "no document text reached the repository's endpoint"
    );

    // Negative control: the same section in the user's own configuration is
    // honoured, and the stub is reached.
    let resolved = resolve_semantic_index(
        &[layer("user", ConfigScopeTier::Configured, &section)],
        &BTreeSet::new(),
    );
    let settings = SearchSettings::from_config(&resolved, &ProcessSecrets).unwrap();
    assert!(
        settings.embedding.is_some(),
        "{:?}",
        settings.embedding_unavailable
    );
    let index = SqliteSemanticIndex::open(&db)
        .await
        .unwrap()
        .with_embeddings(settings.embedding.unwrap().build().unwrap());
    index.refresh_embeddings().unwrap();
    assert!(stub.requests() > 0);
}

#[tokio::test]
async fn sie3_model_change_re_embeds_chunks() {
    let stub = StubEmbeddings::start(32);
    let repo = fixture_repo();
    let db = repo.path().join("index.db");
    let first = index_corpus_with(repo.path(), &db, Some(provider(&stub, "alpha")))
        .await
        .unwrap();
    let chunks = first.vector_coverage().unwrap().unwrap().chunks;
    drop(first);

    // The configured model changes.
    let index = SqliteSemanticIndex::open(&db)
        .await
        .unwrap()
        .with_embeddings(provider(&stub, "beta"));
    let before = index.vector_coverage().unwrap().unwrap();
    assert_eq!(
        (before.model.as_str(), before.embedded),
        ("openai-compatible:beta", 0)
    );
    // Vectors of the old model are not compared with the new one's.
    let report = index.query_with_report("lamp", &hybrid(5)).await.unwrap();
    assert_eq!(
        report.keyword_only,
        Some(KeywordOnly::NoVectors {
            model: "openai-compatible:beta".into()
        })
    );
    assert!(report.keyword_only.unwrap().to_string().contains("ah search reindex"));

    // A new document indexed with the new model: only its chunks have
    // vectors of it, and a vector query compares only those.
    let meta = ah_semantic_index::DocumentMeta {
        id: "specs/Beacon.md".into(),
        source_path: "specs/Beacon.md".into(),
        doc_type: ah_semantic_index::DocType::Spec,
        title: "Beacon".into(),
        last_modified: "0".into(),
        tags: vec![],
    };
    index
        .index_document(&meta, "# Beacon\n\n## Light\n\nThe beacon light turns.\n")
        .await
        .unwrap();
    let partial = index.vector_coverage().unwrap().unwrap();
    assert!(partial.embedded > 0 && partial.is_partial(), "{partial:?}");
    let semantic = QueryOptions {
        mode: SearchMode::Semantic,
        ..hybrid(10)
    };
    let report = index.query_with_report("lamp turns", &semantic).await.unwrap();
    assert_eq!(report.keyword_only, None);
    assert!(!report.results.is_empty());
    assert!(
        report.results.iter().all(|r| r.document.source_path == "specs/Beacon.md"),
        "only vectors of the configured model are compared: {:?}",
        report.results.iter().map(|r| r.location()).collect::<Vec<_>>()
    );
    index.remove(&meta.id).await.unwrap();

    assert_eq!(
        index.refresh_embeddings().unwrap().embedded,
        chunks,
        "every chunk is embedded again"
    );
    assert_eq!(
        index.refresh_embeddings().unwrap().embedded,
        0,
        "and only once"
    );
    let after = index.vector_coverage().unwrap().unwrap();
    assert_eq!((after.embedded, after.chunks), (chunks, chunks));
    drop(index);

    // Each stored vector names the new model and its dimension.
    let conn = rusqlite::Connection::open(&db).unwrap();
    let rows: Vec<(Option<String>, Option<i64>)> = conn
        .prepare("SELECT embedding_model, embedding_dim FROM chunks")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(rows.len(), chunks);
    assert!(
        rows.iter().all(|r| *r == (Some("openai-compatible:beta".into()), Some(32))),
        "{rows:?}"
    );
}

/// SIE3: the evaluation of SI-AREQ5 runs through the OpenAI-compatible
/// provider, over this repository's specs and the committed query set, in
/// both vector modes. The stub's bag-of-words vectors are not a model worth
/// scoring (SIE4 measures the self-hosted one through this same provider),
/// so the test checks that every query was answered by vectors, not the
/// recall.
#[tokio::test]
async fn sie3_evaluation_runs_through_the_endpoint_provider() {
    let log = Log::new("sie3_evaluation_runs_through_the_endpoint_provider");
    let stub = StubEmbeddings::start(64);
    let root = repo_root();
    let set = EvalSet::load(&root.join("crates/ah-semantic-index/eval/queries.json")).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let index = index_corpus_with(
        &root,
        &dir.path().join("index.db"),
        Some(provider(&stub, "bow")),
    )
    .await
    .unwrap();
    let coverage = index.vector_coverage().unwrap().unwrap();
    assert!(
        coverage.chunks > 1_000 && !coverage.is_partial(),
        "{coverage:?}"
    );
    for mode in [SearchMode::Semantic, SearchMode::Hybrid] {
        // `IndexRetriever` fails the whole run on any query that fell back to
        // keywords, so a report means every query was ranked by vectors.
        let report = evaluate(&set, &IndexRetriever::new(&index, mode).unwrap()).await.unwrap();
        log.write(&format!("{mode:?}\n{}", report.to_markdown()));
        assert_eq!(report.outcomes.len(), set.queries.len());
    }
}

/// SIE3: the offline default's measured result is the one
/// `specs/Semantic-Index.md` records (section "Offline default result"): the
/// local model with the default fusion, in hybrid mode, over this repository's
/// specs. The SI-AREQ5 target is not asked of it; SIE4 measures it through the
/// endpoint.
///
/// Ignored by default: it embeds every chunk of the specs with the local
/// ONNX model (about 20 minutes on two threads, and a 90 MB download into the
/// user cache the first time). Run it with `--run-ignored only` (nextest).
/// A spec change that moves a rank changes the result: record the new one
/// with `just eval-semantic-index --mode hybrid`.
#[tokio::test]
#[ignore = "embeds the whole spec corpus with the local model; run explicitly"]
async fn sie3_local_default_result_is_recorded() {
    let log = Log::new("sie3_local_default_result_is_recorded");
    let root = repo_root();
    let spec = std::fs::read_to_string(root.join("specs/Semantic-Index.md")).unwrap();
    let recorded = RecordedResult::from_spec(&spec, OFFLINE_DEFAULT_HEADING).unwrap();
    let set = EvalSet::load(&root.join("crates/ah-semantic-index/eval/queries.json")).unwrap();

    let threads = std::env::var("AH_EVAL_THREADS").ok().and_then(|t| t.parse().ok()).or(Some(2));
    let settings = EmbeddingSettings::Local {
        model: ah_semantic_index::embedding::DEFAULT_LOCAL_MODEL.into(),
        cache_dir: ah_semantic_index::embedding::default_model_cache_dir(),
        threads,
    };
    let dir = tempfile::tempdir().unwrap();
    let index = index_corpus_with(
        &root,
        &dir.path().join("index.db"),
        Some(settings.build().unwrap()),
    )
    .await
    .unwrap();
    let report = evaluate(
        &set,
        &IndexRetriever::new(&index, SearchMode::Hybrid).unwrap(),
    )
    .await
    .unwrap();
    log.write(&report.to_markdown());
    assert!(
        recorded.equals_report(&report),
        "specs/Semantic-Index.md records a different offline default result than a fresh run:\n{}",
        report.to_markdown()
    );
}
