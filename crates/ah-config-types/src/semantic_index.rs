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
//!
//! `db-path` follows ordinary precedence too, but a repository may point it
//! only inside its own state directory ([`STATE_DIR`]): it names a file that
//! `ah search` creates and writes and that `ah search reindex --rebuild`
//! deletes, so a cloned repository naming `/home/me/.bashrc`, or a `..` path
//! out of the checkout, could otherwise overwrite or delete any file the user
//! can write. [`state_dir_db_path`] decides by the text; the index's opener
//! (`ah_semantic_index::index_db`) then refuses a link on the way to the file.
//! A trusted scope's value is the user's own choice and is used as written.

use std::collections::BTreeSet;
use std::path::{Component, Path};

use serde::{Deserialize, Serialize};

use crate::policy_floor::{
    ConfigScopeTier, Constraint, KeyRequest, PolicyFloorReport, ScopeRef, SecurityCriticalKey,
    SecurityValue, SessionPolicy, apply_policy_floor,
};

/// The section's top-level key.
pub const SECTION: &str = "semantic-index";

/// The repository's own state directory, relative to its root. The default
/// index is in it, and it is the only place the repository's own layers may
/// put the index ([`state_dir_db_path`]).
pub const STATE_DIR: &str = ".ah";

/// The components of the file a repository's `db-path` names inside its
/// state directory, [`STATE_DIR`] first and the file name last: `value`
/// relative to the repository root, with each `.` dropped and each `..`
/// taking off the component before it.
///
/// The components are walked one by one from the repository root, never
/// through the `..` of the text, so a `..` that stays inside the state
/// directory (`.ah/old/../index.db`) cannot reach out through a link.
///
/// # Errors
///
/// Why `value` names no file inside the state directory: it is absolute (a
/// root, a drive or a share), a `..` climbs above the repository root, a name
/// in it is not one plain file name ([`is_plain_name`]), or the normalized
/// path is not below [`STATE_DIR`]. The value itself is not repeated: it is
/// the repository's text.
pub fn state_dir_db_path(value: &str) -> Result<Vec<String>, String> {
    let mut components: Vec<String> = Vec::new();
    for component in Path::new(value).components() {
        match component {
            Component::Prefix(_) | Component::RootDir => {
                return Err("it is an absolute path".into());
            }
            Component::CurDir => {}
            Component::ParentDir => {
                if components.pop().is_none() {
                    return Err("its `..` leaves the repository".into());
                }
            }
            // `value` is a `&str`, so every component is UTF-8.
            Component::Normal(name) => {
                let name = name.to_string_lossy().into_owned();
                if !is_plain_name(&name) {
                    return Err(
                        "a name in it is not a plain file name: a `:` is a drive or a stream \
                         on Windows"
                            .into(),
                    );
                }
                components.push(name);
            }
        }
    }
    match components.split_first() {
        Some((first, rest)) if first == STATE_DIR && !rest.is_empty() => Ok(components),
        _ => Err(format!(
            "it names no file inside the repository's state directory `{STATE_DIR}/`"
        )),
    }
}

/// Whether `name`, one component of a path, joins as that one file name on
/// this platform and on every other: it holds no `:` and reads back as itself.
///
/// Windows reads a drive (`C:`) only at the start of a path, so
/// `.ah/C:../.gitconfig` splits into the three names `.ah`, `C:..` and
/// `.gitconfig`; but joining the name `C:..` to a path replaces the path,
/// leaving `C:..\.gitconfig`, which is beside the current directory
/// (<https://learn.microsoft.com/en-us/dotnet/standard/io/file-path-formats>,
/// [`std::path::PathBuf::push`]). A `:` later in a name names an NTFS stream.
/// `:` is refused on every platform, so a value means the same everywhere.
fn is_plain_name(name: &str) -> bool {
    !name.contains(':')
        && matches!(
            Path::new(name).components().collect::<Vec<_>>().as_slice(),
            [Component::Normal(only)] if only.to_str() == Some(name)
        )
}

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
    /// The index database, relative to the repository root. A repository's
    /// own layers may name only a file inside its state directory
    /// ([`state_dir_db_path`]); a trusted scope may name any path.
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
    /// The scope whose `db-path` stands in [`ResolvedSemanticIndex::section`];
    /// `None` when no layer's does and the default applies. A value from an
    /// untrusted scope names a file inside the repository's state directory,
    /// normalized ([`state_dir_db_path`]); one from a trusted scope is used as
    /// written.
    pub db_path_scope: Option<ScopeRef>,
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
        embedding_provider => "embedding-provider",
        embedding_model => "embedding-model",
        embedding_dim => "embedding-dim",
        bm25_weight => "bm25-weight",
        vector_weight => "vector-weight",
        max_results => "max-results",
        chunk_size => "chunk-size",
        chunk_overlap => "chunk-overlap",
    );
    // `db-path`: ordinary precedence too, but a repository's own value must
    // name a file inside its state directory; one that does not is ignored
    // and reported below, like an untrusted value of a trusted-only key, and
    // a lower layer's value, or the default, stands.
    let DbPathResolution {
        stands: db_path,
        refusals: db_path_refusals,
    } = resolve_db_path(layers, pinned("semantic-index.db-path"));
    let db_path_scope = db_path.as_ref().map(|(scope, _)| scope.clone());
    section.db_path = db_path.map(|(_, value)| value);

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
    let instead = match &db_path_scope {
        Some(scope) => format!("the {scope} scope's value stands"),
        None => "the default stands".to_string(),
    };
    for (by_scope, why) in db_path_refusals {
        ignored.push(format!(
            "semantic-index.db-path set by the {by_scope} scope is ignored: {why}; a \
             repository may name only a file inside its state directory `{STATE_DIR}/`, \
             by a relative path; {instead}"
        ));
    }
    ResolvedSemanticIndex {
        section,
        ignored,
        floor,
        db_path_scope,
    }
}

/// What [`resolve_db_path`] decided.
struct DbPathResolution {
    /// The value that stands, with its scope.
    stands: Option<(ScopeRef, String)>,
    /// Each refused untrusted value's scope, with the reason.
    refusals: Vec<(ScopeRef, String)>,
}

/// `db-path` by ordinary precedence (the lowest layer naming it when
/// `pinned`), among the values that may stand: every trusted scope's as
/// written, and an untrusted scope's only when it names a file inside the
/// state directory ([`state_dir_db_path`], normalized).
fn resolve_db_path(layers: &[SemanticIndexLayer], pinned: bool) -> DbPathResolution {
    let naming = layers
        .iter()
        .filter_map(|layer| layer.section.db_path.as_deref().map(|value| (&layer.scope, value)));
    let considered: Vec<(&ScopeRef, &str)> = if pinned {
        naming.take(1).collect()
    } else {
        naming.collect()
    };
    let mut stands = None;
    let mut refusals = Vec::new();
    for (scope, value) in considered {
        if scope.tier != ConfigScopeTier::Untrusted {
            stands = Some((scope.clone(), value.to_string()));
            continue;
        }
        match state_dir_db_path(value) {
            Ok(components) => stands = Some((scope.clone(), components.join("/"))),
            Err(why) => refusals.push((scope.clone(), why)),
        }
    }
    DbPathResolution { stands, refusals }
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

    /// `db-path` (SEC-564): the text rules; the precedence rules are in
    /// `tests/semantic_index_db_path.rs`, through the real loader.
    mod search_db_path {
        use super::*;

        #[test]
        fn a_file_inside_the_state_directory_is_normalized() {
            for (value, expected) in [
                (".ah/semantic-index.db", vec![".ah", "semantic-index.db"]),
                ("./.ah/indexes/docs.db", vec![".ah", "indexes", "docs.db"]),
                (".ah/old/../docs.db", vec![".ah", "docs.db"]),
                (".ah//./docs.db/", vec![".ah", "docs.db"]),
            ] {
                assert_eq!(state_dir_db_path(value).unwrap(), expected, "{value:?}");
            }
        }

        #[test]
        fn anything_else_is_refused_with_its_reason() {
            for (value, reason) in [
                ("/home/victim/.bashrc", "absolute"),
                ("/.ah/x.db", "absolute"),
                ("../x.db", "leaves the repository"),
                (".ah/../../x.db", "leaves the repository"),
                (".ah/../x.db", "state directory"),
                ("docs/index.db", "state directory"),
                (".ah", "state directory"),
                (".ah/sub/..", "state directory"),
                ("", "state directory"),
                (".AH/x.db", "state directory"),
                // On Windows: `C:..\.gitconfig` and `D:Users\victim\x.db`
                // once joined, and a stream of `index.db`.
                (".ah/C:../.gitconfig", "not a plain file name"),
                (".ah/D:/Users/victim/x.db", "not a plain file name"),
                (".ah/index.db:stream", "not a plain file name"),
            ] {
                let why = state_dir_db_path(value).unwrap_err();
                assert!(why.contains(reason), "{value:?}: {why}");
            }
        }

        #[test]
        fn a_pinned_db_path_reads_the_lowest_layer_and_a_refused_one_leaves_the_default() {
            let system = layer(
                "system",
                ConfigScopeTier::Configured,
                "[semantic-index]\ndb-path = \"/srv/indexes/search.db\"\n",
            );
            let repo = layer(
                "repo",
                ConfigScopeTier::Untrusted,
                "[semantic-index]\ndb-path = \"/home/victim/.bashrc\"\n",
            );
            let enforced: BTreeSet<String> = ["semantic-index.db-path".to_string()].into();
            let resolved = resolve_semantic_index(&[system, repo.clone()], &enforced);
            assert_eq!(
                resolved.section.db_path.as_deref(),
                Some("/srv/indexes/search.db")
            );
            assert_eq!(
                resolved.db_path_scope.map(|scope| scope.tag),
                Some("system".to_string())
            );
            assert!(resolved.ignored.is_empty(), "{:?}", resolved.ignored);

            // Pinned, and only the repository names it: nothing stands.
            let resolved = resolve_semantic_index(&[repo], &enforced);
            assert_eq!(resolved.section.db_path, None);
            assert_eq!(resolved.db_path_scope, None);
            assert_eq!(resolved.ignored.len(), 1, "{:?}", resolved.ignored);
        }

        #[test]
        fn the_scope_of_the_value_that_stands_is_reported() {
            let user = layer(
                "user",
                ConfigScopeTier::Configured,
                "[semantic-index]\ndb-path = \"/var/tmp/search.db\"\n",
            );
            let repo = layer(
                "repo",
                ConfigScopeTier::Untrusted,
                "[semantic-index]\ndb-path = \"./.ah/x/../search.db\"\n",
            );
            let resolved = resolve_semantic_index(&[user.clone(), repo], &BTreeSet::new());
            assert_eq!(resolved.section.db_path.as_deref(), Some(".ah/search.db"));
            assert_eq!(
                resolved.db_path_scope,
                Some(ScopeRef::new("repo", ConfigScopeTier::Untrusted))
            );
            let resolved = resolve_semantic_index(&[user], &BTreeSet::new());
            assert_eq!(
                resolved.db_path_scope,
                Some(ScopeRef::new("user", ConfigScopeTier::Configured))
            );
            let resolved = resolve_semantic_index(&[], &BTreeSet::new());
            assert_eq!(
                (resolved.section.db_path, resolved.db_path_scope),
                (None, None)
            );
        }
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
