// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SIE4 (`milestones/2026-11-24-Semantic-Index-Embeddings.milestones.org`):
//! the self-hosted embeddings endpoint, reached through SIE3's
//! OpenAI-compatible provider, against the SI-AREQ5 target of
//! `specs/Semantic-Index.md`.
//!
//! Two tests need the real endpoint, so they are ignored by default. Run them
//! with `AH_SIE4_CONFIG` naming a configuration file whose `[semantic-index]`
//! section names the endpoint, the model, its dimension and the key
//! (`embedding-api-key-file` or `embedding-api-key-env`). The file is read
//! as the user's own configuration, through the same resolver and settings
//! as `ah search`. Run without `AH_SIE4_CONFIG`, they fail rather than skip:
//! a check that did not run is no evidence. For example:
//!
//! ```text
//! AH_SIE4_CONFIG=/path/to/config.toml scripts/run-test-suite.sh cargo nextest run \
//!     -p ah-semantic-index --run-ignored only -E 'binary(=sie4_endpoint)'
//! ```
//!
//! The target test embeds every chunk of the specs through the endpoint, so
//! `.config/nextest.toml` gives it a longer timeout.
//!
//! Each check is first proven, by the tests that run by default, against
//! [`common::stub_embeddings`], a real loopback HTTP server whose header
//! comment says why it stands in for the endpoint. The target check must
//! pass with the stub's perfect model and fail with its useless one, and the
//! vectors check must refuse a wrong dimension, a missing key, zero vectors
//! and one vector for every text. Everything
//! else is real: the configuration types, the provider's HTTP client, the
//! scanner, the SQLite index over this repository's specs, the fusion and the
//! evaluation set.

mod common;

use ah_config_types::policy_floor::{ConfigScopeTier, ScopeRef};
use ah_config_types::semantic_index::{SemanticIndexLayer, resolve_semantic_index};
use ah_semantic_index::evaluation::{
    Baseline, EvalSet, IndexRetriever, evaluate, index_corpus_with,
};
use ah_semantic_index::settings::{ProcessSecrets, SearchSettings};
use ah_semantic_index::{EmbeddingSettings, SearchMode};
use common::stub_embeddings::{Oracle, StubEmbeddings, StubOptions, Vectors};
use common::{Log, repo_root};
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::path::Path;
use std::sync::Arc;

/// The variable that names the real endpoint's configuration file.
const CONFIG_VAR: &str = "AH_SIE4_CONFIG";

/// The provider settings that `text`, a configuration file, resolves to as
/// the user's own configuration; an error unless it names an endpoint.
fn settings_from(text: &str) -> Result<EmbeddingSettings, String> {
    let value: toml::Value = toml::from_str(text).map_err(|e| format!("not TOML: {e}"))?;
    let document = serde_json::to_value(value).map_err(|e| e.to_string())?;
    let layer = SemanticIndexLayer::from_layer_document(
        ScopeRef::new("user", ConfigScopeTier::Configured),
        &document,
    )
    .map_err(|e| format!("[semantic-index]: {e}"))?
    .ok_or("there is no [semantic-index] section")?;
    let resolved = resolve_semantic_index(&[layer], &BTreeSet::new());
    let settings =
        SearchSettings::from_config(&resolved, &ProcessSecrets).map_err(|e| e.to_string())?;
    match settings.embedding {
        Some(endpoint @ EmbeddingSettings::OpenAiCompatible { .. }) => Ok(endpoint),
        Some(other) => Err(format!("the section names no endpoint: {other:?}")),
        None => Err(settings
            .embedding_unavailable
            .unwrap_or_else(|| "the section configures no provider".into())),
    }
}

/// The settings of the real endpoint, from the file `AH_SIE4_CONFIG` names.
fn endpoint_settings() -> EmbeddingSettings {
    endpoint_settings_from(std::env::var_os(CONFIG_VAR))
}

/// [`endpoint_settings`] with the variable's value given, so that its
/// failure without one is tested without changing the environment the tests
/// of this binary share.
fn endpoint_settings_from(path: Option<OsString>) -> EmbeddingSettings {
    let path = path.unwrap_or_else(|| {
        panic!(
            "{CONFIG_VAR} is not set: this test runs against the real endpoint \
             (see the header of sie4_endpoint.rs)"
        )
    });
    let path = Path::new(&path);
    let text = std::fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("{CONFIG_VAR}={}: {e}", path.display()));
    settings_from(&text).unwrap_or_else(|why| panic!("{CONFIG_VAR}={}: {why}", path.display()))
}

/// A `[semantic-index]` section for `endpoint`, with `extra` lines after it.
fn section(endpoint: &str, dimension: usize, extra: &str) -> String {
    format!(
        "[semantic-index]\nembedding-provider = \"openai-compatible\"\n\
         embedding-endpoint = \"{endpoint}\"\nembedding-model = \"m\"\n\
         embedding-dim = {dimension}\n{extra}"
    )
}

/// The vectors check: the provider embeds two different texts into two
/// different, finite, non-zero vectors of the configured dimension. Returns
/// that dimension. The provider already refuses a wrong count or dimension
/// ([`HttpEmbeddingProvider`](ah_semantic_index::HttpEmbeddingProvider)); this
/// check repeats both so that the milestone's evidence does not rest on that
/// one guard. A value that is not finite cannot be sent as JSON, so the stub
/// cannot exercise that branch; a real endpoint's server could.
fn check_vectors(settings: &EmbeddingSettings) -> Result<usize, String> {
    let EmbeddingSettings::OpenAiCompatible { dimension, .. } = settings else {
        return Err("the settings name no endpoint".into());
    };
    let provider = settings.build().map_err(|e| e.to_string())?;
    let texts = [
        "how does the semantic index choose its embeddings endpoint",
        "SI-AREQ5",
    ];
    let vectors = provider.embed_batch(&texts).map_err(|e| e.to_string())?;
    if vectors.len() != texts.len() {
        return Err(format!(
            "{} vectors for {} texts",
            vectors.len(),
            texts.len()
        ));
    }
    for vector in &vectors {
        if vector.len() != *dimension {
            return Err(format!(
                "a vector of dimension {}, the model's is {dimension}",
                vector.len()
            ));
        }
        if !vector.iter().all(|x| x.is_finite()) {
            return Err("a vector holds a value that is not finite".into());
        }
        if vector.iter().all(|x| *x == 0.0) {
            return Err("a vector is zero".into());
        }
    }
    if vectors[0] == vectors[1] {
        return Err("two different texts got the same vector".into());
    }
    Ok(*dimension)
}

/// The target check: this repository's specs indexed with `settings`, every
/// chunk embedded, the committed evaluation set run in hybrid mode, and the
/// result held to the SI-AREQ5 target ([`Baseline::shortfalls`]). The report
/// goes to `log` either way.
async fn check_target(settings: &EmbeddingSettings, log: &Log) -> Result<(), String> {
    let root = repo_root();
    let spec = std::fs::read_to_string(root.join("specs/Semantic-Index.md"))
        .map_err(|e| format!("specs/Semantic-Index.md: {e}"))?;
    let baseline = Baseline::from_spec(&spec).map_err(|e| e.to_string())?;
    let set = EvalSet::load(&root.join("crates/ah-semantic-index/eval/queries.json"))
        .map_err(|e| e.to_string())?;
    let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
    let provider = settings.build().map_err(|e| e.to_string())?;
    let index = index_corpus_with(&root, &dir.path().join("index.db"), Some(provider))
        .await
        .map_err(|e| format!("indexing the specs: {e}"))?;
    let coverage = index
        .vector_coverage()
        .map_err(|e| e.to_string())?
        .ok_or("the index has no vector coverage")?;
    log.write(&format!("{settings:?}\n{coverage:?}"));
    // A refused chunk has no vector, and a result without some chunks is not
    // the model's result over the corpus. `index_corpus_with` refuses partial
    // coverage today; this second guard keeps the check honest if it stops.
    if coverage.embedded != coverage.chunks {
        return Err(format!(
            "{} of {} chunks embedded ({} refused: {})",
            coverage.embedded,
            coverage.chunks,
            coverage.rejected,
            coverage.rejection.as_deref().unwrap_or("no reason given")
        ));
    }
    let retriever = IndexRetriever::new(&index, SearchMode::Hybrid).map_err(|e| e.to_string())?;
    let report = evaluate(&set, &retriever).await.map_err(|e| e.to_string())?;
    log.write(&report.to_markdown());
    let missed = baseline.shortfalls(&report);
    if missed.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "the SI-AREQ5 target is missed:\n{}\n{}",
            missed.join("\n"),
            report.to_markdown()
        ))
    }
}

/// Milestone test: the real endpoint, through the provider, returns vectors
/// of the model's dimension.
#[test]
#[ignore = "needs the real endpoint: AH_SIE4_CONFIG names its configuration"]
fn sie4_endpoint_embeds_through_the_provider() {
    let log = Log::new("sie4_endpoint_embeds_through_the_provider");
    let settings = endpoint_settings();
    log.write(&format!("{settings:?}"));
    let dimension = check_vectors(&settings).unwrap_or_else(|why| panic!("{why}"));
    log.write(&format!("vectors of dimension {dimension}"));
}

/// Milestone test: the chosen self-hosted model, through the provider, in
/// hybrid mode over this repository's specs, meets the SI-AREQ5 target.
#[tokio::test]
#[ignore = "needs the real endpoint: AH_SIE4_CONFIG names its configuration"]
async fn sie4_endpoint_model_meets_the_natural_language_target() {
    let log = Log::new("sie4_endpoint_model_meets_the_natural_language_target");
    let settings = endpoint_settings();
    check_target(&settings, &log).await.unwrap_or_else(|why| panic!("{why}"));
}

/// The vectors check accepts an endpoint that answers as configured, and
/// refuses one whose vectors have another dimension and a request without
/// the endpoint's key.
#[test]
fn sie4_vectors_check_refuses_a_wrong_dimension_and_a_missing_key() {
    let log = Log::new("sie4_vectors_check_refuses_a_wrong_dimension_and_a_missing_key");
    let stub = StubEmbeddings::start_with(StubOptions {
        required_key: Some("key-1".into()),
        ..StubOptions::new(48)
    });
    let key_file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(key_file.path(), "key-1\n").unwrap();
    // A TOML literal string: a Windows path's backslashes are not escapes.
    let with_key = format!("embedding-api-key-file = '{}'\n", key_file.path().display());

    let good = settings_from(&section(&stub.endpoint(), 48, &with_key)).unwrap();
    assert_eq!(check_vectors(&good), Ok(48));
    assert_eq!(stub.last_authorization().as_deref(), Some("Bearer key-1"));

    let wide = settings_from(&section(&stub.endpoint(), 64, &with_key)).unwrap();
    let why = check_vectors(&wide).unwrap_err();
    log.write(&why);
    assert!(
        why.contains("vector of dimension 48, configured embedding-dim is 64"),
        "{why}"
    );

    let keyless = settings_from(&section(&stub.endpoint(), 48, "")).unwrap();
    let why = check_vectors(&keyless).unwrap_err();
    log.write(&why);
    assert!(why.contains("HTTP 401"), "{why}");
    assert_eq!(stub.last_authorization(), None);
}

/// The vectors check refuses a model that answers every text with the zero
/// vector, and one that answers every text with the same vector.
#[test]
fn sie4_vectors_check_refuses_degenerate_vectors() {
    let log = Log::new("sie4_vectors_check_refuses_degenerate_vectors");
    for (vectors, expected) in [
        (Vectors::Zero, "a vector is zero"),
        (Vectors::Constant, "two different texts got the same vector"),
    ] {
        let stub = StubEmbeddings::start_with(StubOptions {
            vectors,
            ..StubOptions::new(16)
        });
        let settings = settings_from(&section(&stub.endpoint(), 16, "")).unwrap();
        let why = check_vectors(&settings).unwrap_err();
        log.write(&why);
        assert_eq!(why, expected);
    }
}

/// Run without `AH_SIE4_CONFIG`, a real-endpoint test fails with a message
/// that names the variable, instead of passing as a skip.
#[test]
fn sie4_endpoint_tests_fail_without_an_endpoint() {
    let panic = std::panic::catch_unwind(|| endpoint_settings_from(None)).unwrap_err();
    let message = panic.downcast_ref::<String>().cloned().unwrap_or_default();
    assert!(message.contains("AH_SIE4_CONFIG is not set"), "{message}");
}

/// The dimension of the target controls' stub: one coordinate for each
/// target section of the committed set, and no fewer than 64.
fn control_dimension(oracle: &Oracle) -> usize {
    oracle.min_dimension().max(64)
}

fn committed_set() -> EvalSet {
    EvalSet::load(&repo_root().join("crates/ah-semantic-index/eval/queries.json")).unwrap()
}

/// The target check passes with a model that answers every query of the set
/// (the positive control of the target test).
#[tokio::test]
async fn sie4_target_check_passes_a_perfect_model() {
    let log = Log::new("sie4_target_check_passes_a_perfect_model");
    let oracle = Arc::new(Oracle::new(&committed_set()));
    let dimension = control_dimension(&oracle);
    let perfect = StubEmbeddings::start_with(StubOptions {
        vectors: Vectors::Oracle(oracle),
        ..StubOptions::new(dimension)
    });
    let settings = settings_from(&section(&perfect.endpoint(), dimension, "")).unwrap();
    check_target(&settings, &log)
        .await
        .unwrap_or_else(|why| panic!("a perfect model must meet the target: {why}"));
}

/// The target check fails, naming natural-language recall@10, with a model
/// whose vectors carry no meaning (the negative control of the target test).
#[tokio::test]
async fn sie4_target_check_fails_a_useless_model() {
    let log = Log::new("sie4_target_check_fails_a_useless_model");
    let dimension = control_dimension(&Oracle::new(&committed_set()));
    let useless = StubEmbeddings::start_with(StubOptions {
        vectors: Vectors::Noise,
        ..StubOptions::new(dimension)
    });
    let settings = settings_from(&section(&useless.endpoint(), dimension, "")).unwrap();
    let why = check_target(&settings, &log)
        .await
        .expect_err("a useless model must miss the target");
    log.write(&why);
    assert!(
        why.contains("natural_language recall@10") && why.contains("below the target"),
        "{why}"
    );
}
