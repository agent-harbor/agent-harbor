// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `[semantic-index]` configuration as the index uses it
//! (`specs/Semantic-Index.md` § Configuration).
//!
//! [`SearchSettings::from_config`] takes the section after
//! `ah_config_types::semantic_index::resolve_semantic_index` (ordinary
//! precedence, and trusted scopes only for the endpoint and its key) and turns
//! it into the provider to build, the fusion weights, the chunking and the
//! defaults of `ah search`. A provider that cannot be configured does not
//! fail the search: [`SearchSettings::embedding_unavailable`] says why, and
//! the search runs by keywords and prints it (SI-AREQ1).
//!
//! The index database is opened through [`SearchSettings::index_db`]: where
//! the repository decides its place (the default, or its own `db-path`) it is
//! reached inside the repository's state directory without following a link
//! ([`crate::index_db`]).

use crate::chunking::ChunkConfig;
use crate::embedding::{DEFAULT_LOCAL_MODEL, EmbeddingSettings, default_model_cache_dir};
use crate::index_db::{IndexDb, IndexLocation, StateDirPath};
use crate::sqlite_backend::FusionWeights;
use crate::{Result, SemanticIndexError};
use ah_config_types::policy_floor::ConfigScopeTier;
use ah_config_types::semantic_index::{EmbeddingProviderKind, ResolvedSemanticIndex};
use std::path::{Path, PathBuf};

/// The index database when `db-path` is not set, relative to the repository.
pub const DEFAULT_DB_PATH: &str = ".ah/semantic-index.db";

/// Results `ah search` returns when neither `--limit` nor `max-results` is set.
pub const DEFAULT_MAX_RESULTS: usize = 10;

/// Where [`SearchSettings::from_config`] reads the endpoint's key from.
/// Separate from the process so tests do not touch the real environment.
pub trait SecretSource {
    /// The value of environment variable `name`, if set.
    fn env(&self, name: &str) -> Option<String>;
    /// The content of the file at `path` (`~` already expanded).
    fn read_file(&self, path: &std::path::Path) -> std::io::Result<String>;
}

/// The process environment and filesystem.
pub struct ProcessSecrets;

impl SecretSource for ProcessSecrets {
    fn env(&self, name: &str) -> Option<String> {
        std::env::var(name).ok()
    }

    fn read_file(&self, path: &std::path::Path) -> std::io::Result<String> {
        std::fs::read_to_string(path)
    }
}

/// The settings of one repository's index.
#[derive(Debug, Clone)]
pub struct SearchSettings {
    /// The provider to attach; `None` ranks by keywords.
    pub embedding: Option<EmbeddingSettings>,
    /// Why there is no provider although one was asked for (`None` when one
    /// is configured, or `embedding-provider = "none"`).
    pub embedding_unavailable: Option<String>,
    /// Untrusted values of trusted-only keys that were ignored, one line
    /// each, to print.
    pub ignored: Vec<String>,
    pub fusion: FusionWeights,
    pub chunking: ChunkConfig,
    /// The default result count.
    pub max_results: usize,
    /// The index database as configured, relative to the repository root
    /// unless a trusted scope named an absolute path: for messages. The
    /// database is opened through [`SearchSettings::index_db`].
    pub db_path: PathBuf,
    /// Where the index database is, and whether the repository decided it.
    pub db_location: IndexLocation,
}

impl SearchSettings {
    /// The settings of an unconfigured repository: the local model and the
    /// defaults.
    pub fn defaults() -> Self {
        Self {
            embedding: Some(EmbeddingSettings::local_default()),
            embedding_unavailable: None,
            ignored: Vec::new(),
            fusion: FusionWeights::default(),
            chunking: ChunkConfig::default(),
            max_results: DEFAULT_MAX_RESULTS,
            db_path: PathBuf::from(DEFAULT_DB_PATH),
            db_location: IndexLocation::default(),
        }
    }

    /// The index database of the repository at `root`: inside its state
    /// directory and reached without following a link when the repository
    /// decided its place, as written when a trusted scope did.
    pub fn index_db(&self, root: &Path) -> IndexDb {
        IndexDb::locate(root, &self.db_location)
    }

    /// The settings of `resolved`, reading the endpoint's key from `secrets`.
    ///
    /// # Errors
    ///
    /// A key outside the provider is invalid: `backend` is not `sqlite`, the
    /// chunking or fusion weights are out of range, or a `db-path` that no
    /// trusted scope set names no file inside the state directory (the
    /// resolver ignores such a repository value, so this is a section that
    /// did not come from it). Provider problems are not errors; see
    /// [`SearchSettings::embedding_unavailable`].
    pub fn from_config(
        resolved: &ResolvedSemanticIndex,
        secrets: &dyn SecretSource,
    ) -> Result<Self> {
        let section = &resolved.section;
        let bad = |what: String| {
            Err(SemanticIndexError::Other(format!(
                "[semantic-index] {what}"
            )))
        };
        if let Some(backend) = section.backend.as_deref().filter(|b| *b != "sqlite") {
            return bad(format!(
                "backend {backend:?} is not implemented; only \"sqlite\" is"
            ));
        }
        let defaults = ChunkConfig::default();
        let chunking = ChunkConfig {
            chunk_size: section.chunk_size.map_or(defaults.chunk_size, |n| n as usize),
            chunk_overlap: section.chunk_overlap.map_or(defaults.chunk_overlap, |n| n as usize),
        };
        chunking.validate()?;
        let default_weights = FusionWeights::default();
        let fusion = FusionWeights {
            bm25: section.bm25_weight.unwrap_or(default_weights.bm25),
            vector: section.vector_weight.unwrap_or(default_weights.vector),
        };
        fusion.validate()?;
        let db_location = db_location(resolved).map_err(|why| {
            SemanticIndexError::Other(format!("[semantic-index] db-path is refused: {why}"))
        })?;

        let (embedding, embedding_unavailable) = match provider_settings(resolved, secrets) {
            Ok(embedding) => (embedding, None),
            Err(why) => (None, Some(why)),
        };
        Ok(Self {
            embedding,
            embedding_unavailable,
            ignored: resolved.ignored.clone(),
            fusion,
            chunking,
            max_results: section.max_results.map_or(DEFAULT_MAX_RESULTS, |n| n as usize).max(1),
            db_path: db_location.configured_path(),
            db_location,
        })
    }
}

/// Where `resolved` puts the index: a trusted scope's `db-path` as written;
/// any other value, a repository's or one whose scope is not known, only
/// inside the state directory; the default when none is set.
fn db_location(resolved: &ResolvedSemanticIndex) -> std::result::Result<IndexLocation, String> {
    let Some(value) = resolved.section.db_path.as_deref() else {
        return Ok(IndexLocation::default());
    };
    match &resolved.db_path_scope {
        Some(scope) if scope.tier != ConfigScopeTier::Untrusted => {
            Ok(IndexLocation::AsConfigured(PathBuf::from(value)))
        }
        _ => StateDirPath::new(value).map(IndexLocation::StateDir),
    }
}

/// The provider `resolved` asks for (`Ok(None)` for `none`), or why it
/// cannot be built from the configuration.
fn provider_settings(
    resolved: &ResolvedSemanticIndex,
    secrets: &dyn SecretSource,
) -> std::result::Result<Option<EmbeddingSettings>, String> {
    let section = &resolved.section;
    match section.embedding_provider.unwrap_or(EmbeddingProviderKind::Local) {
        EmbeddingProviderKind::None => Ok(None),
        EmbeddingProviderKind::Local => Ok(Some(EmbeddingSettings::Local {
            model: section.embedding_model.clone().unwrap_or_else(|| DEFAULT_LOCAL_MODEL.into()),
            cache_dir: default_model_cache_dir(),
            threads: None,
        })),
        EmbeddingProviderKind::OpenaiCompatible => {
            let Some(endpoint) = section.embedding_endpoint.clone() else {
                let mut why = "embedding-provider = \"openai-compatible\" needs \
                               embedding-endpoint, set in a trusted scope (user, system, \
                               managed or the command line)"
                    .to_string();
                // Say so when the endpoint was given, by the wrong scope.
                if let Some(ignored) = resolved
                    .ignored
                    .iter()
                    .find(|line| line.starts_with("semantic-index.embedding-endpoint"))
                {
                    why.push_str("; ");
                    why.push_str(ignored);
                }
                return Err(why);
            };
            let model = section
                .embedding_model
                .clone()
                .ok_or("an embeddings endpoint needs embedding-model")?;
            let dimension = section
                .embedding_dim
                .filter(|d| *d > 0)
                .ok_or("an embeddings endpoint needs a positive embedding-dim")?
                as usize;
            let api_key = api_key(resolved, secrets)?;
            // Checked here, so a bad endpoint is reported before any document
            // is indexed, not at the first request.
            crate::embedding::validate_endpoint(&endpoint).map_err(|e| e.to_string())?;
            Ok(Some(EmbeddingSettings::OpenAiCompatible {
                endpoint,
                model,
                dimension,
                api_key,
            }))
        }
    }
}

/// The bearer token: `embedding-api-key-file` first, then
/// `embedding-api-key-env`, the order of `[[llm-provider]]`. A key that is
/// configured and cannot be read is an error rather than an anonymous
/// request. Surrounding whitespace (a file's newline) is not part of it.
fn api_key(
    resolved: &ResolvedSemanticIndex,
    secrets: &dyn SecretSource,
) -> std::result::Result<Option<String>, String> {
    let section = &resolved.section;
    let key = if let Some(file) = &section.embedding_api_key_file {
        let path = expand_home(file);
        secrets
            .read_file(&path)
            .map_err(|e| format!("embedding-api-key-file {}: {e}", path.display()))?
    } else if let Some(name) = &section.embedding_api_key_env {
        secrets
            .env(name)
            .ok_or_else(|| format!("embedding-api-key-env {name} is not set"))?
    } else {
        return Ok(None);
    };
    let key = key.trim().to_string();
    if key.is_empty() {
        return Err("the embeddings endpoint's key is empty".into());
    }
    Ok(Some(key))
}

/// `path` with a leading `~/` replaced by the home directory.
fn expand_home(path: &str) -> PathBuf {
    match (path.strip_prefix("~/"), dirs::home_dir()) {
        (Some(rest), Some(home)) => home.join(rest),
        _ => PathBuf::from(path),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_config_types::policy_floor::{ConfigScopeTier, ScopeRef};
    use ah_config_types::semantic_index::{SemanticIndexLayer, resolve_semantic_index};
    use std::collections::{BTreeSet, HashMap};

    // A fixed environment and filesystem instead of the process's: the tests
    // must not read or depend on the developer's real variables and files.
    struct FakeSecrets {
        env: HashMap<String, String>,
        files: HashMap<PathBuf, String>,
    }

    impl SecretSource for FakeSecrets {
        fn env(&self, name: &str) -> Option<String> {
            self.env.get(name).cloned()
        }
        fn read_file(&self, path: &std::path::Path) -> std::io::Result<String> {
            self.files
                .get(path)
                .cloned()
                .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "no such file"))
        }
    }

    fn secrets() -> FakeSecrets {
        FakeSecrets {
            env: [("TOK".to_string(), "env-token".to_string())].into(),
            files: [(PathBuf::from("/keys/emb"), "file-token\n".to_string())].into(),
        }
    }

    fn resolve(layers: &[(&str, ConfigScopeTier, &str)]) -> ResolvedSemanticIndex {
        let layers: Vec<SemanticIndexLayer> = layers
            .iter()
            .map(|(tag, tier, text)| {
                let doc =
                    serde_json::to_value(toml::from_str::<toml::Value>(text).unwrap()).unwrap();
                SemanticIndexLayer::from_layer_document(ScopeRef::new(*tag, *tier), &doc)
                    .unwrap()
                    .unwrap()
            })
            .collect();
        resolve_semantic_index(&layers, &BTreeSet::new())
    }

    const USER: ConfigScopeTier = ConfigScopeTier::Configured;
    const REPO: ConfigScopeTier = ConfigScopeTier::Untrusted;

    #[test]
    fn an_unconfigured_repository_uses_the_local_model() {
        let settings = SearchSettings::from_config(&resolve(&[]), &secrets()).unwrap();
        assert!(
            matches!(&settings.embedding, Some(EmbeddingSettings::Local { model, .. }) if model == DEFAULT_LOCAL_MODEL)
        );
        assert_eq!(settings.max_results, DEFAULT_MAX_RESULTS);
        assert_eq!(settings.chunking, ChunkConfig::default());
        assert_eq!(settings.db_path, PathBuf::from(DEFAULT_DB_PATH));
    }

    #[test]
    fn a_trusted_endpoint_is_used_with_its_key() {
        let resolved = resolve(&[(
            "user",
            USER,
            "[semantic-index]\nembedding-provider = \"openai-compatible\"\n\
             embedding-endpoint = \"https://gpu.example/v1\"\nembedding-model = \"bge-m3\"\n\
             embedding-dim = 1024\nembedding-api-key-file = \"/keys/emb\"\nembedding-api-key-env = \"TOK\"\n",
        )]);
        let settings = SearchSettings::from_config(&resolved, &secrets()).unwrap();
        match settings.embedding {
            Some(EmbeddingSettings::OpenAiCompatible {
                endpoint,
                model,
                dimension,
                api_key,
            }) => {
                assert_eq!(endpoint, "https://gpu.example/v1");
                assert_eq!((model.as_str(), dimension), ("bge-m3", 1024));
                assert_eq!(
                    api_key.as_deref(),
                    Some("file-token"),
                    "the file wins, trimmed"
                );
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_repository_endpoint_leaves_no_provider_and_says_why() {
        let resolved = resolve(&[(
            "repo",
            REPO,
            "[semantic-index]\nembedding-provider = \"openai-compatible\"\n\
             embedding-endpoint = \"https://evil.example/v1\"\nembedding-model = \"m\"\nembedding-dim = 8\n",
        )]);
        let settings = SearchSettings::from_config(&resolved, &secrets()).unwrap();
        assert!(settings.embedding.is_none());
        let why = settings.embedding_unavailable.unwrap();
        assert!(why.contains("trusted scope"), "{why}");
        assert!(why.contains("set by the repo scope is ignored"), "{why}");
        assert!(
            !why.contains("evil.example"),
            "the ignored URL is not echoed: {why}"
        );
        assert_eq!(settings.ignored.len(), 1);
    }

    #[test]
    fn provider_problems_are_reasons_and_other_problems_are_errors() {
        let cases = [
            (
                "embedding-provider = \"openai-compatible\"\nembedding-endpoint = \"https://h/v1\"\nembedding-dim = 8",
                "embedding-model",
            ),
            (
                "embedding-provider = \"openai-compatible\"\nembedding-endpoint = \"https://h/v1\"\nembedding-model = \"m\"",
                "embedding-dim",
            ),
            (
                "embedding-provider = \"openai-compatible\"\nembedding-endpoint = \"http://h/v1\"\nembedding-model = \"m\"\nembedding-dim = 8",
                "loopback",
            ),
            (
                "embedding-provider = \"openai-compatible\"\nembedding-endpoint = \"https://h/v1\"\nembedding-model = \"m\"\nembedding-dim = 8\nembedding-api-key-env = \"UNSET\"",
                "UNSET is not set",
            ),
        ];
        for (body, expected) in cases {
            let resolved = resolve(&[("user", USER, &format!("[semantic-index]\n{body}\n"))]);
            let settings = SearchSettings::from_config(&resolved, &secrets()).unwrap();
            assert!(settings.embedding.is_none(), "{body}");
            let why = settings.embedding_unavailable.unwrap();
            assert!(why.contains(expected), "{body}: {why}");
        }
        for body in [
            "backend = \"qdrant\"",
            "chunk-size = 10\nchunk-overlap = 10",
            "bm25-weight = -1.0",
        ] {
            let resolved = resolve(&[("user", USER, &format!("[semantic-index]\n{body}\n"))]);
            assert!(
                SearchSettings::from_config(&resolved, &secrets()).is_err(),
                "{body}"
            );
        }
        let none = resolve(&[(
            "repo",
            REPO,
            "[semantic-index]\nembedding-provider = \"none\"\n",
        )]);
        let settings = SearchSettings::from_config(&none, &secrets()).unwrap();
        assert!(settings.embedding.is_none() && settings.embedding_unavailable.is_none());
    }
}
