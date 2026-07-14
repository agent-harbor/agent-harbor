// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Extra **revocation**: a compromised or withdrawn Extra version can be
//! revoked and is refused at install AND at launch (EX7 of the Extras
//! initiative).
//!
//! A revocation list is a TOML file (`revocations.toml`) mirroring the
//! `publishers.toml` trust anchor. It lives at:
//!
//! - a registry root (`<registry>/revocations.toml`) — consulted by
//!   [`crate::market::Registry::fetch_verified`] so a revoked artifact is
//!   refused at **install**; and
//! - the local Extra store root (`$AH_HOME/extras/revocations.toml`) — consulted
//!   at **launch** so a revoked Extra already in the store is refused before it
//!   is materialized/injected.
//!
//! ```toml
//! [[revocations]]
//! name = "figma-wireframing"
//! version = "1.0.0"
//! # optional: pin to a specific content hash; when omitted every content hash
//! # of that (name, version) is revoked.
//! content-hash = "…blake3 hex…"
//! reason = "leaked credential in payload"
//! ```
//!
//! Matching is fail-closed by design: a revocation with no `content-hash`
//! revokes **every** build of that `(name, version)`; a revocation pinned to a
//! `content-hash` revokes only the exact bytes.

use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::schema::VersionIdentity;

/// The basename of a revocation list at a registry root or the local store root.
pub const REVOCATIONS_FILE: &str = "revocations.toml";

/// A single revocation entry: a withdrawn `(name, version)` (optionally pinned
/// to a specific content hash), with a human-readable reason.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Revocation {
    /// The revoked Extra name.
    pub name: String,
    /// The revoked version string.
    pub version: String,
    /// When set, only the build with this blake3 content hash is revoked; when
    /// `None`, every build of `(name, version)` is revoked.
    #[serde(
        rename = "content-hash",
        alias = "content_hash",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub content_hash: Option<String>,
    /// A human-readable reason for the revocation (surfaced in the refusal).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl Revocation {
    /// Whether this entry revokes `identity`.
    fn matches(&self, identity: &VersionIdentity) -> bool {
        if self.name != identity.name || self.version != identity.version {
            return false;
        }
        match &self.content_hash {
            Some(hash) => hash == &identity.content_hash,
            None => true,
        }
    }
}

/// A revocation list loaded from a `revocations.toml`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RevocationList {
    /// The revoked Extra versions.
    #[serde(default)]
    pub revocations: Vec<Revocation>,
}

impl RevocationList {
    /// An empty revocation list (nothing revoked).
    pub fn empty() -> Self {
        Self::default()
    }

    /// Load the revocation list at `path`, or an empty list when the file does
    /// not exist. A malformed file is a hard error (fail closed rather than
    /// silently treating a corrupt list as "nothing revoked").
    pub fn load(path: &Path) -> Result<Self> {
        if !path.is_file() {
            return Ok(Self::empty());
        }
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("failed to read revocation list {}", path.display()))?;
        toml::from_str(&text)
            .with_context(|| format!("failed to parse revocation list {}", path.display()))
    }

    /// Load the revocation list rooted at `dir` (`<dir>/revocations.toml`).
    pub fn load_from_root(dir: &Path) -> Result<Self> {
        Self::load(&dir.join(REVOCATIONS_FILE))
    }

    /// The revocation entry that revokes `identity`, if any.
    pub fn revocation_for(&self, identity: &VersionIdentity) -> Option<&Revocation> {
        self.revocations.iter().find(|r| r.matches(identity))
    }

    /// Whether `identity` is revoked.
    pub fn is_revoked(&self, identity: &VersionIdentity) -> bool {
        self.revocation_for(identity).is_some()
    }

    /// Add (or replace) a revocation for `(name, version[, content_hash])`,
    /// de-duplicating by the same match key, and persist to `dir`'s
    /// `revocations.toml`. Returns the resulting list.
    pub fn revoke_and_save(
        dir: &Path,
        name: &str,
        version: &str,
        content_hash: Option<String>,
        reason: Option<String>,
    ) -> Result<Self> {
        let path = dir.join(REVOCATIONS_FILE);
        let mut list = Self::load(&path)?;
        list.revocations.retain(|r| {
            !(r.name == name && r.version == version && r.content_hash == content_hash)
        });
        list.revocations.push(Revocation {
            name: name.to_string(),
            version: version.to_string(),
            content_hash,
            reason,
        });
        std::fs::create_dir_all(dir)
            .with_context(|| format!("failed to create registry root {}", dir.display()))?;
        let text = toml::to_string_pretty(&list).context("failed to serialize revocations.toml")?;
        std::fs::write(&path, text)
            .with_context(|| format!("failed to write {}", path.display()))?;
        Ok(list)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn identity(name: &str, version: &str, hash: &str) -> VersionIdentity {
        VersionIdentity {
            name: name.to_string(),
            version: version.to_string(),
            content_hash: hash.to_string(),
        }
    }

    #[test]
    fn missing_file_is_empty_list() {
        let tmp = tempfile::tempdir().unwrap();
        let list = RevocationList::load_from_root(tmp.path()).unwrap();
        assert!(list.revocations.is_empty());
        assert!(!list.is_revoked(&identity("x", "1.0.0", "deadbeef")));
    }

    #[test]
    fn version_wide_revocation_matches_any_hash() {
        let mut list = RevocationList::empty();
        list.revocations.push(Revocation {
            name: "foo".into(),
            version: "1.0.0".into(),
            content_hash: None,
            reason: Some("withdrawn".into()),
        });
        assert!(list.is_revoked(&identity("foo", "1.0.0", "aaaa")));
        assert!(list.is_revoked(&identity("foo", "1.0.0", "bbbb")));
        // A different version is not revoked.
        assert!(!list.is_revoked(&identity("foo", "1.0.1", "aaaa")));
    }

    #[test]
    fn hash_pinned_revocation_matches_only_that_build() {
        let mut list = RevocationList::empty();
        list.revocations.push(Revocation {
            name: "foo".into(),
            version: "1.0.0".into(),
            content_hash: Some("aaaa".into()),
            reason: None,
        });
        assert!(list.is_revoked(&identity("foo", "1.0.0", "aaaa")));
        assert!(!list.is_revoked(&identity("foo", "1.0.0", "bbbb")));
    }

    #[test]
    fn revoke_and_save_roundtrips_and_dedups() {
        let tmp = tempfile::tempdir().unwrap();
        RevocationList::revoke_and_save(tmp.path(), "foo", "1.0.0", None, Some("first".into()))
            .unwrap();
        // Re-revoking the same key replaces rather than duplicates.
        let list =
            RevocationList::revoke_and_save(tmp.path(), "foo", "1.0.0", None, Some("again".into()))
                .unwrap();
        assert_eq!(list.revocations.len(), 1);
        assert_eq!(list.revocations[0].reason.as_deref(), Some("again"));

        // Reloading from disk sees the persisted entry.
        let reloaded = RevocationList::load_from_root(tmp.path()).unwrap();
        assert!(reloaded.is_revoked(&identity("foo", "1.0.0", "whatever")));
    }
}
