// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The model catalog (Inference-Node.md IN-AREQ2).
//!
//! The catalog names every model the node can serve. Each model is a set of
//! files, and each file is named by a URL at an immutable source revision, by
//! its size and by its sha256. The node never serves a file whose digest does
//! not match its catalog entry ([`crate::models`] enforces that).
//!
//! The catalog is TOML:
//!
//! ```toml
//! schema = "agent-harbor.inference-node.catalog.v1"
//!
//! [[model]]
//! id = "qwen3.6-35b-a3b-q4"
//! description = "Qwen3.6 35B-A3B, Q4_K_M"
//! engine = "llama-cpp"
//! capabilities = ["llm"]
//! license = "Apache-2.0"
//! revision = "<40-hex commit of the source repository>"
//!
//! [[model.file]]
//! path = "qwen3.6-35b-a3b-q4_k_m.gguf"
//! url = "https://huggingface.co/<repo>/resolve/<commit>/<file>"
//! size = 22123538944
//! sha256 = "<64 hex>"
//! ```
//!
//! "Immutable revision" is enforced where the source makes it checkable: a
//! Hugging Face URL must name a 40-hex commit after `/resolve/`, never a branch
//! such as `main` (the fleet's GPU servers fetched weights from `resolve/main`
//! before this catalog; see infra issue
//! `2026-11-27-llm-serve-fetches-its-weights-from-resolve-main-…`).

use std::collections::BTreeMap;
use std::path::{Component, Path};

use serde::{Deserialize, Serialize};
use url::Url;

/// The schema identifier every catalog file must declare.
pub const CATALOG_SCHEMA: &str = "agent-harbor.inference-node.catalog.v1";

/// The catalog compiled into the node, used when the configuration says
/// `catalog = "builtin"`.
const BUILTIN_CATALOG: &str = include_str!("../catalog.toml");

/// A capability an engine serves (IN-AREQ4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Capability {
    Llm,
    Embeddings,
    Stt,
    Tts,
    Dialogue,
}

impl Capability {
    /// The name used in configuration, manifests and command output.
    pub fn as_str(self) -> &'static str {
        match self {
            Capability::Llm => "llm",
            Capability::Embeddings => "embeddings",
            Capability::Stt => "stt",
            Capability::Tts => "tts",
            Capability::Dialogue => "dialogue",
        }
    }
}

/// One file of a model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelFile {
    /// Where the file lives under the model's directory, relative and without
    /// `..` (a Hugging Face snapshot keeps its own sub-directories).
    pub path: String,
    /// Where the file is downloaded from, at an immutable revision.
    pub url: Url,
    /// The file's size in bytes.
    pub size: u64,
    /// The file's sha256, as 64 lower-case hex digits.
    pub sha256: String,
}

/// One model: the unit the node pulls, verifies, serves and prunes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelEntry {
    /// The model's identifier, used in configuration and on disk.
    pub id: String,
    /// A human-readable description.
    pub description: String,
    /// The engine that serves it (`llama-cpp`, `speaches`, `kokoro`,
    /// `voice-talker`, `piper`, `vllm`, `sglang`, `vllm-omni`, `sglang-omni`).
    pub engine: String,
    /// What the model serves.
    pub capabilities: Vec<Capability>,
    /// The licence its source states (SPDX identifier where one exists).
    pub license: String,
    /// Whether exposing this model to public / multi-tenant traffic requires
    /// a valid commercial license attestation (IN-AREQ13). Defaults to `false`
    /// for permissive SPDX licenses (`Apache-2.0`, `MIT`).
    #[serde(default)]
    pub public_hosting_requires_license: bool,
    /// Optional attribution notice required by the model's license (e.g.
    /// `"Built with Fish Audio"`), advertised in `GET /v1/node` (IN-AREQ13).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attribution: Option<String>,
    /// The source repository's immutable revision the files come from.
    pub revision: String,
    /// The model's files.
    #[serde(rename = "file")]
    pub files: Vec<ModelFile>,
}

impl ModelEntry {
    /// The total size of the model's files, in bytes.
    pub fn total_size(&self) -> u64 {
        self.files.iter().map(|f| f.size).sum()
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CatalogFile {
    schema: String,
    #[serde(default, rename = "model")]
    models: Vec<ModelEntry>,
}

/// Why a catalog was refused.
#[derive(Debug, thiserror::Error)]
pub enum CatalogError {
    #[error("the catalog is not valid TOML for schema {CATALOG_SCHEMA}: {0}")]
    Parse(#[from] toml::de::Error),
    #[error("the catalog declares schema {found:?}; this node reads {CATALOG_SCHEMA:?}")]
    Schema { found: String },
    #[error("model {model:?}: {reason}")]
    Invalid { model: String, reason: String },
    #[error("model id {0:?} appears more than once")]
    Duplicate(String),
    #[error("cannot read the catalog {path}: {source}")]
    Read {
        path: String,
        #[source]
        source: std::io::Error,
    },
}

/// A validated catalog.
#[derive(Debug, Clone, Default)]
pub struct Catalog {
    models: BTreeMap<String, ModelEntry>,
}

impl Catalog {
    /// The catalog compiled into the node.
    pub fn builtin() -> Result<Self, CatalogError> {
        Self::parse(BUILTIN_CATALOG)
    }

    /// Reads and validates a catalog file.
    pub fn load(path: &Path) -> Result<Self, CatalogError> {
        let text = std::fs::read_to_string(path).map_err(|source| CatalogError::Read {
            path: path.display().to_string(),
            source,
        })?;
        Self::parse(&text)
    }

    /// Parses and validates catalog text.
    pub fn parse(text: &str) -> Result<Self, CatalogError> {
        let file: CatalogFile = toml::from_str(text)?;
        if file.schema != CATALOG_SCHEMA {
            return Err(CatalogError::Schema { found: file.schema });
        }
        let mut models = BTreeMap::new();
        for entry in file.models {
            validate_entry(&entry)?;
            if models.contains_key(&entry.id) {
                return Err(CatalogError::Duplicate(entry.id));
            }
            models.insert(entry.id.clone(), entry);
        }
        Ok(Self { models })
    }

    /// The model with this id, if the catalog has it.
    pub fn get(&self, id: &str) -> Option<&ModelEntry> {
        self.models.get(id)
    }

    /// Every model, ordered by id.
    pub fn models(&self) -> impl Iterator<Item = &ModelEntry> {
        self.models.values()
    }
}

/// Whether `id` is usable as a model identifier and a directory name.
pub fn is_valid_model_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && !id.starts_with('.')
        && id.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'-' | b'_')
        })
}

fn invalid(entry: &ModelEntry, reason: impl Into<String>) -> CatalogError {
    CatalogError::Invalid {
        model: entry.id.clone(),
        reason: reason.into(),
    }
}

fn is_hex_of_len(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn validate_entry(entry: &ModelEntry) -> Result<(), CatalogError> {
    if !is_valid_model_id(&entry.id) {
        return Err(invalid(
            entry,
            "the id must be lower-case letters, digits, '.', '-' or '_', and must not start with '.'",
        ));
    }
    if entry.capabilities.is_empty() {
        return Err(invalid(entry, "it names no capability"));
    }
    if entry.revision.trim().is_empty() {
        return Err(invalid(entry, "it names no source revision"));
    }
    if entry.license.trim().is_empty() {
        return Err(invalid(entry, "it names no license"));
    }
    if let Some(attr) = &entry.attribution {
        if attr.trim().is_empty() {
            return Err(invalid(entry, "attribution must not be blank when set"));
        }
    }
    if entry.files.is_empty() {
        return Err(invalid(entry, "it has no files"));
    }
    let mut seen = std::collections::BTreeSet::new();
    for file in &entry.files {
        validate_relative_path(&file.path)
            .map_err(|reason| invalid(entry, format!("file {:?}: {reason}", file.path)))?;
        if !seen.insert(file.path.as_str()) {
            return Err(invalid(
                entry,
                format!("file {:?} appears twice", file.path),
            ));
        }
        if file.size == 0 {
            return Err(invalid(entry, format!("file {:?} has size 0", file.path)));
        }
        if !is_hex_of_len(&file.sha256, 64) {
            return Err(invalid(
                entry,
                format!(
                    "file {:?}: sha256 must be 64 lower-case hex digits",
                    file.path
                ),
            ));
        }
        validate_url(&file.url, &entry.revision)
            .map_err(|reason| invalid(entry, format!("file {:?}: {reason}", file.path)))?;
    }
    Ok(())
}

/// A file path must stay inside the model's directory, and must not collide
/// with the manager's own bookkeeping names (which start with `.`).
fn validate_relative_path(path: &str) -> Result<(), String> {
    let p = Path::new(path);
    if path.is_empty() || p.is_absolute() {
        return Err("the path must be relative and non-empty".into());
    }
    for component in p.components() {
        match component {
            Component::Normal(part) => {
                let part = part.to_string_lossy();
                if part.starts_with('.') {
                    return Err("no path component may start with '.'".into());
                }
                if part.ends_with(crate::models::PARTIAL_SUFFIX) {
                    return Err(format!(
                        "no path component may end with {:?}",
                        crate::models::PARTIAL_SUFFIX
                    ));
                }
            }
            _ => {
                return Err(
                    "the path may contain only plain components (no '..', '.', or root)".into(),
                );
            }
        }
    }
    Ok(())
}

/// Downloads go over HTTPS. Plain HTTP is accepted only from a loopback host,
/// which is what local fixtures and a same-host mirror use.
fn validate_url(url: &Url, revision: &str) -> Result<(), String> {
    match url.scheme() {
        "https" => {}
        "http" if is_loopback_host(url) => {}
        other => {
            return Err(format!(
                "scheme {other:?} is not allowed (https, or http on loopback)"
            ));
        }
    }
    if url.host_str() == Some("huggingface.co") {
        // https://huggingface.co/<org>/<repo>/resolve/<revision>/<path>
        let segments: Vec<&str> = url.path_segments().map(|s| s.collect()).unwrap_or_default();
        let at = segments.iter().position(|s| *s == "resolve");
        let rev = at.and_then(|i| segments.get(i + 1)).copied();
        match rev {
            Some(rev) if is_hex_of_len(rev, 40) => {
                if rev != revision {
                    return Err(format!(
                        "the URL resolves revision {rev}, but the model's revision is {revision}"
                    ));
                }
            }
            Some(rev) => {
                return Err(format!(
                    "a Hugging Face URL must resolve an immutable 40-hex commit, not {rev:?}"
                ));
            }
            None => {
                return Err(
                    "a Hugging Face URL must have the form …/resolve/<commit>/<file>".into(),
                );
            }
        }
    }
    Ok(())
}

pub(crate) fn is_loopback_host(url: &Url) -> bool {
    match url.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        Some(url::Host::Domain(d)) => d == "localhost",
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHA: &str = "aa00000000000000000000000000000000000000000000000000000000000000";
    const REV: &str = "0123456789abcdef0123456789abcdef01234567";

    fn catalog_with(url: &str, path: &str) -> String {
        format!(
            r#"schema = "{CATALOG_SCHEMA}"
[[model]]
id = "m"
description = "d"
engine = "llama-cpp"
capabilities = ["llm"]
license = "MIT"
revision = "{REV}"
[[model.file]]
path = "{path}"
url = "{url}"
size = 3
sha256 = "{SHA}"
"#
        )
    }

    #[test]
    fn the_builtin_catalog_is_valid() {
        let catalog = Catalog::builtin().expect("the builtin catalog must validate");
        assert!(
            catalog.models().count() > 0,
            "the builtin catalog must name at least one model"
        );
        let qwen_tts = catalog
            .get("qwen3-tts-1.7b-customvoice")
            .expect("qwen3-tts-1.7b-customvoice must be in the builtin catalog");
        assert_eq!(qwen_tts.engine, "vllm-omni");
        assert_eq!(qwen_tts.capabilities, vec![Capability::Tts]);
        assert_eq!(qwen_tts.license, "Apache-2.0");
        assert!(!qwen_tts.public_hosting_requires_license);
        assert_eq!(qwen_tts.attribution, None);

        let drama = catalog
            .get("drama-3-int4")
            .expect("drama-3-int4 must be in the builtin catalog");
        assert_eq!(drama.engine, "sglang-omni");
        assert_eq!(drama.capabilities, vec![Capability::Tts]);
        assert_eq!(drama.license, "Fish-Audio-Community-1.0");
        assert!(drama.public_hosting_requires_license);
        assert_eq!(drama.attribution.as_deref(), Some("Built with Fish Audio"));
    }

    #[test]
    fn an_immutable_hugging_face_url_is_accepted() {
        let url = format!("https://huggingface.co/org/repo/resolve/{REV}/f.gguf");
        let c = Catalog::parse(&catalog_with(&url, "f.gguf")).unwrap();
        assert_eq!(c.get("m").unwrap().total_size(), 3);
    }

    #[test]
    fn a_hugging_face_branch_url_is_refused() {
        let url = "https://huggingface.co/org/repo/resolve/main/f.gguf";
        let err = Catalog::parse(&catalog_with(url, "f.gguf")).unwrap_err().to_string();
        assert!(err.contains("immutable"), "{err}");
    }

    #[test]
    fn a_url_at_another_revision_than_the_model_is_refused() {
        let url = "https://huggingface.co/org/repo/resolve/ffffffffffffffffffffffffffffffffffffffff/f.gguf";
        let err = Catalog::parse(&catalog_with(url, "f.gguf")).unwrap_err().to_string();
        assert!(err.contains("but the model's revision"), "{err}");
    }

    #[test]
    fn plain_http_is_refused_except_on_loopback() {
        assert!(Catalog::parse(&catalog_with("http://example.com/f", "f")).is_err());
        assert!(Catalog::parse(&catalog_with("http://127.0.0.1:9/f", "f")).is_ok());
    }

    #[test]
    fn paths_that_escape_or_collide_with_bookkeeping_are_refused() {
        for bad in ["../f", "/abs", "a/../b", ".hidden", "x.partial", ""] {
            assert!(
                Catalog::parse(&catalog_with("http://127.0.0.1/f", bad)).is_err(),
                "path {bad:?} must be refused"
            );
        }
        assert!(Catalog::parse(&catalog_with("http://127.0.0.1/f", "sub/dir/f.bin")).is_ok());
    }

    #[test]
    fn a_wrong_schema_is_refused() {
        let text = catalog_with("http://127.0.0.1/f", "f").replace(CATALOG_SCHEMA, "other.v9");
        assert!(matches!(
            Catalog::parse(&text),
            Err(CatalogError::Schema { .. })
        ));
    }
}
