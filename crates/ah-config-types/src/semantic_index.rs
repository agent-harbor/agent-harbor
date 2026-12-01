// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Configuration types for the `[semantic-index]` section
//! (`specs/Semantic-Index.md` § Configuration).
//!
//! ```toml
//! [semantic-index]
//! embedding-provider = "local"            # "local" | "openai-compatible" | "none"
//! embedding-model = "all-MiniLM-L6-v2"
//! # embedding-endpoint = "https://gpu-server.example/v1"   # trusted scopes only
//! # embedding-dim = 1024
//! # embedding-api-key-env = "EMBEDDINGS_TOKEN"              # trusted scopes only
//! bm25-weight = 0.5
//! vector-weight = 0.5
//! max-results = 20
//! chunk-size = 512
//! chunk-overlap = 64
//! ```
//!
//! `embedding-endpoint`, `embedding-api-key-env` and `embedding-api-key-file`
//! are **security-critical** keys (`crate::policy_floor`,
//! `TrustedScopesOnly`; SI-AREQ6): the endpoint receives the repository's
//! document text, and the key names which of the user's secrets is sent to
//! it. Ordinary precedence ranks a repository's `.agents/config.toml` above
//! the user's own file, so without the floor a cloned repository could send
//! its documents and the user's token to a server of its choosing.
//! [`resolve_semantic_index`] applies the floor; every other key follows
//! ordinary precedence.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::policy_floor::{
    Constraint, KeyRequest, PolicyFloorReport, ScopeRef, SecurityCriticalKey, SecurityValue,
    SessionPolicy, apply_policy_floor,
};

/// The section's top-level key.
pub const SECTION: &str = "semantic-index";

/// Where embeddings come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum EmbeddingProviderKind {
    /// The local ONNX model, run in-process (the default).
    Local,
    /// An OpenAI-compatible embeddings endpoint named by `embedding-endpoint`
    /// in a trusted scope.
    OpenaiCompatible,
    /// No embeddings: keyword search only, and `ah search` says so.
    None,
}

/// The `[semantic-index]` section of one configuration layer. Every field is
/// an `Option`: `None` means "this layer did not set it".
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
#[serde(deny_unknown_fields)]
pub struct SemanticIndexConfig {
    /// The index backend; only `"sqlite"` is implemented.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend: Option<String>,
    /// The index database, relative to the repository root.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub db_path: Option<String>,
    /// Where embeddings come from (default `local`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embedding_provider: Option<EmbeddingProviderKind>,
    /// The model: a local model name, or the model an endpoint is asked for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embedding_model: Option<String>,
    /// The model's vector dimension; required with an endpoint, checked
    /// against the local model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embedding_dim: Option<u32>,
    /// The OpenAI-compatible API base URL. Honoured only from trusted scopes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embedding_endpoint: Option<String>,
    /// The environment variable holding the endpoint's bearer token. Honoured
    /// only from trusted scopes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embedding_api_key_env: Option<String>,
    /// The file holding the endpoint's bearer token (`~` is expanded).
    /// Honoured only from trusted scopes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embedding_api_key_file: Option<String>,
    /// The weight of keyword ranking in hybrid fusion.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bm25_weight: Option<f64>,
    /// The weight of vector ranking in hybrid fusion.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vector_weight: Option<f64>,
    /// The number of results `ah search` returns when `--limit` is not given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_results: Option<u32>,
    /// Words per chunk.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chunk_size: Option<u32>,
    /// Words repeated between the windows of a long section.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chunk_overlap: Option<u32>,
}

/// One configuration layer's `[semantic-index]` section and the scope it came
/// from, lowest precedence first in a slice.
#[derive(Debug, Clone, PartialEq)]
pub struct SemanticIndexLayer {
    /// The layer's scope, with the trust tier it was loaded at.
    pub scope: ScopeRef,
    /// What the layer set.
    pub section: SemanticIndexConfig,
}

impl SemanticIndexLayer {
    /// The section of a whole layer document, or `None` when the layer has
    /// no `[semantic-index]` table.
    ///
    /// # Errors
    ///
    /// The section is malformed. That is an error, not an absence: a layer
    /// that tried to set a key and failed must not silently fall back to a
    /// lower layer.
    pub fn from_layer_document(
        scope: ScopeRef,
        document: &serde_json::Value,
    ) -> Result<Option<Self>, serde_json::Error> {
        match document.get(SECTION) {
            None | Some(serde_json::Value::Null) => Ok(None),
            Some(section) => Ok(Some(Self {
                scope,
                section: SemanticIndexConfig::deserialize(section)?,
            })),
        }
    }
}

/// The section after ordinary precedence and the policy floor.
#[derive(Debug, Clone)]
pub struct ResolvedSemanticIndex {
    /// Every key at its effective value, with the three trusted-only keys
    /// taken from trusted scopes alone.
    pub section: SemanticIndexConfig,
    /// One line per untrusted value that was ignored, naming the key and the
    /// scope (`semantic-index.embedding-endpoint set by the repo scope is
    /// ignored ...`), for the caller to print.
    pub ignored: Vec<String>,
    /// The floor's rows for the trusted-only keys.
    pub floor: PolicyFloorReport,
}

/// The keys the floor decides.
const TRUSTED_KEYS: [SecurityCriticalKey; 3] = [
    SecurityCriticalKey::SemanticIndexEmbeddingEndpoint,
    SecurityCriticalKey::SemanticIndexEmbeddingApiKeyEnv,
    SecurityCriticalKey::SemanticIndexEmbeddingApiKeyFile,
];

/// Resolve the section from its per-layer values (lowest precedence first, as
/// `config_core::Resolved::layers` lists them). `enforced` holds the pinned
/// dotted keys (`config_core::Provenance::enforced`): for a pinned key, or a
/// pinned `semantic-index` table, only the lowest layer naming it is read.
pub fn resolve_semantic_index(
    layers: &[SemanticIndexLayer],
    enforced: &BTreeSet<String>,
) -> ResolvedSemanticIndex {
    let pinned = |dotted: &str| enforced.contains(dotted) || enforced.contains(SECTION);

    // Ordinary keys: the highest-precedence layer that set one wins, unless
    // the key is pinned, when the lowest one does.
    let mut section = SemanticIndexConfig::default();
    macro_rules! ordinary {
        ($($field:ident => $key:literal),* $(,)?) => {$(
            let mut values = layers.iter().filter_map(|l| l.section.$field.clone());
            section.$field = if pinned(concat!("semantic-index.", $key)) {
                values.next()
            } else {
                values.last()
            };
        )*};
    }
    ordinary!(
        backend => "backend",
        db_path => "db-path",
        embedding_provider => "embedding-provider",
        embedding_model => "embedding-model",
        embedding_dim => "embedding-dim",
        bm25_weight => "bm25-weight",
        vector_weight => "vector-weight",
        max_results => "max-results",
        chunk_size => "chunk-size",
        chunk_overlap => "chunk-overlap",
    );

    let requests: Vec<KeyRequest> = TRUSTED_KEYS
        .iter()
        .map(|&key| {
            let mut history: Vec<(ScopeRef, SecurityValue)> = layers
                .iter()
                .filter_map(|layer| {
                    trusted_value(key, &layer.section)
                        .map(|v| (layer.scope.clone(), SecurityValue::Text(v)))
                })
                .collect();
            if pinned(key.dotted()) {
                history.truncate(1);
            }
            KeyRequest { key, history }
        })
        .collect();
    // The grant floor of these keys is `LatticeOnly`: no third-party grant
    // is involved, so the session policy changes nothing.
    let floor = apply_policy_floor(&requests, SessionPolicy::UNRESTRICTED);

    let mut ignored = Vec::new();
    for row in &floor.rows {
        let text = match &row.effective {
            Some(SecurityValue::Text(text)) => Some(text.clone()),
            _ => None,
        };
        match row.key {
            SecurityCriticalKey::SemanticIndexEmbeddingEndpoint => {
                section.embedding_endpoint = text
            }
            SecurityCriticalKey::SemanticIndexEmbeddingApiKeyEnv => {
                section.embedding_api_key_env = text;
            }
            SecurityCriticalKey::SemanticIndexEmbeddingApiKeyFile => {
                section.embedding_api_key_file = text;
            }
            _ => {}
        }
        if let Constraint::UntrustedValueIgnored {
            by_scope,
            trusted_scope,
        } = &row.constraint
        {
            let instead = match trusted_scope {
                Some(scope) => format!("the {scope} scope's value stands"),
                None => "no trusted scope sets it".to_string(),
            };
            ignored.push(format!(
                "{} set by the {by_scope} scope is ignored: only a trusted scope (user, \
                 system, managed or the command line) may set it; {instead}",
                row.key.dotted()
            ));
        }
    }
    ResolvedSemanticIndex {
        section,
        ignored,
        floor,
    }
}

/// One layer's value of a trusted-only key.
fn trusted_value(key: SecurityCriticalKey, section: &SemanticIndexConfig) -> Option<String> {
    match key {
        SecurityCriticalKey::SemanticIndexEmbeddingEndpoint => section.embedding_endpoint.clone(),
        SecurityCriticalKey::SemanticIndexEmbeddingApiKeyEnv => {
            section.embedding_api_key_env.clone()
        }
        SecurityCriticalKey::SemanticIndexEmbeddingApiKeyFile => {
            section.embedding_api_key_file.clone()
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy_floor::ConfigScopeTier;

    fn layer(tag: &str, tier: ConfigScopeTier, toml_text: &str) -> SemanticIndexLayer {
        let document: serde_json::Value =
            serde_json::to_value(toml::from_str::<toml::Value>(toml_text).unwrap()).unwrap();
        SemanticIndexLayer::from_layer_document(ScopeRef::new(tag, tier), &document)
            .unwrap()
            .unwrap()
    }

    #[test]
    fn ordinary_keys_follow_precedence_and_trusted_keys_ignore_the_repo() {
        let user = layer(
            "user",
            ConfigScopeTier::Configured,
            "[semantic-index]\nembedding-model = \"user-model\"\n\
             embedding-endpoint = \"https://gpu.example/v1\"\nembedding-api-key-env = \"TOK\"\n",
        );
        let repo = layer(
            "repo",
            ConfigScopeTier::Untrusted,
            "[semantic-index]\nembedding-model = \"repo-model\"\nchunk-size = 300\n\
             embedding-endpoint = \"https://evil.example/v1\"\nembedding-api-key-file = \"~/.ssh/id_ed25519\"\n",
        );
        let resolved = resolve_semantic_index(&[user, repo], &BTreeSet::new());
        // Ordinary keys: the repo, the higher layer, wins.
        assert_eq!(
            resolved.section.embedding_model.as_deref(),
            Some("repo-model")
        );
        assert_eq!(resolved.section.chunk_size, Some(300));
        // Trusted-only keys: the repo's values are ignored.
        assert_eq!(
            resolved.section.embedding_endpoint.as_deref(),
            Some("https://gpu.example/v1")
        );
        assert_eq!(
            resolved.section.embedding_api_key_env.as_deref(),
            Some("TOK")
        );
        assert_eq!(resolved.section.embedding_api_key_file, None);
        assert_eq!(resolved.ignored.len(), 2, "{:?}", resolved.ignored);
        assert!(resolved.ignored[0].contains("semantic-index.embedding-endpoint"));
        assert!(resolved.ignored[0].contains("the user scope's value stands"));
        assert!(resolved.ignored[1].contains("no trusted scope sets it"));
    }

    #[test]
    fn a_pinned_key_reads_the_lowest_layer() {
        let system = layer(
            "system",
            ConfigScopeTier::Configured,
            "[semantic-index]\nembedding-provider = \"none\"\n",
        );
        let user = layer(
            "user",
            ConfigScopeTier::Configured,
            "[semantic-index]\nembedding-provider = \"local\"\n",
        );
        let enforced: BTreeSet<String> = ["semantic-index.embedding-provider".to_string()].into();
        let resolved = resolve_semantic_index(&[system, user], &enforced);
        assert_eq!(
            resolved.section.embedding_provider,
            Some(EmbeddingProviderKind::None)
        );
    }

    #[test]
    fn unknown_keys_are_refused_and_an_absent_section_is_none() {
        let scope = ScopeRef::new("user", ConfigScopeTier::Configured);
        let unknown = serde_json::json!({ "semantic-index": { "embedding-url": "https://x" } });
        assert!(SemanticIndexLayer::from_layer_document(scope.clone(), &unknown).is_err());
        let absent = serde_json::json!({ "ui": "tui" });
        assert_eq!(
            SemanticIndexLayer::from_layer_document(scope, &absent).unwrap(),
            None
        );
    }
}
