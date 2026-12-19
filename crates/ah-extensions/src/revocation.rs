// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Extension **revocation**: a compromised or withdrawn Extension version can be
//! revoked and is refused at install AND at launch (EX7 of the Extensions
//! initiative).
//!
//! A revocation list is a TOML file (`revocations.toml`) mirroring the
//! `publishers.toml` trust anchor. It lives at:
//!
//! - a registry root (`<registry>/revocations.toml`) — consulted by
//!   [`crate::market::Registry::fetch_verified`] so a revoked artifact is
//!   refused at **install**; and
//! - the local Extension store root (`$AH_HOME/extras/revocations.toml`) — consulted
//!   at **launch** so a revoked Extension already in the store is refused before it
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

const MAX_REVOCATION_BYTES: u64 = 1024 * 1024;

/// A single revocation entry: a withdrawn `(name, version)` (optionally pinned
/// to a specific content hash), with a human-readable reason.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Revocation {
    /// The revoked Extension name.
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
#[serde(deny_unknown_fields)]
pub struct RevocationList {
    /// The revoked Extension versions.
    #[serde(default)]
    pub revocations: Vec<Revocation>,
}

impl RevocationList {
    /// An empty revocation list (nothing revoked).
    pub fn empty() -> Self {
        Self::default()
    }

    /// Load at most 1 MiB from the non-hard-linked regular file at `path`. Its parent
    /// directory is caller-trusted ambient authority; the final portable file
    /// component is opened relative to a held handle with no-follow semantics.
    /// Only a missing file/root yields an empty list. Malformed data, unknown
    /// fields, links, special files and read errors fail closed at install and
    /// launch instead of turning corrupt policy into "nothing revoked".
    pub fn load(path: &Path) -> Result<Self> {
        let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .context("invalid revocation filename")?;
        let bytes = crate::payload::open_root(parent)
            .and_then(|root| crate::payload::read_file(&root, name, MAX_REVOCATION_BYTES));
        let bytes = match bytes {
            Ok(bytes) => bytes,
            Err(error)
                if error.chain().any(|cause| {
                    cause
                        .downcast_ref::<std::io::Error>()
                        .is_some_and(|io| io.kind() == std::io::ErrorKind::NotFound)
                }) =>
            {
                return Ok(Self::empty());
            }
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("failed to read revocation list {}", path.display()));
            }
        };
        let text = String::from_utf8(bytes)
            .with_context(|| format!("failed to decode revocation list {}", path.display()))?;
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
    ///
    /// Single-tenant hosts only, such as the CLI: nothing here knows whose
    /// revocation it is. A multi-tenant server writes through
    /// [`crate::tenant_store::ServerExtensionStores`], which chooses the list
    /// per tenant, or refuses, first.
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

    /// Merge the `incoming` entries **for a single Extension `name`** into the
    /// revocation list at `dir` (`<dir>/revocations.toml`), returning the number
    /// of entries newly added.
    ///
    /// This is the D4 install-time propagation primitive: after a Marketplace
    /// install, the source registry's revocations for the *installed Extension name*
    /// are folded into the LOCAL launch revocation list (the file
    /// [`crate::market::Registry::revocations`] / launch resolution consult), so
    /// a Marketplace-side revocation is refused at launch without a separate
    /// local `ah extensions revoke`. It is deliberately **scoped to `name`** (not the
    /// whole registry) so an install of one Extension never imports revocations for
    /// unrelated Extensions.
    ///
    /// The merge is:
    /// - **de-duplicating** — an incoming entry equal to an existing one by the
    ///   match key `(name, version, content_hash)` is skipped, so re-installing
    ///   the same revoked version adds nothing (idempotent);
    /// - **non-clobbering** — existing local entries are never removed or
    ///   rewritten, so a revocation added by `ah extensions revoke` (or a prior
    ///   propagation) always survives;
    /// - **write-only-on-change** — the file is left untouched when nothing new
    ///   is added, so a re-install performs no spurious write.
    ///
    /// Single-tenant hosts only, such as the CLI: nothing here knows whose
    /// revocation it is. A multi-tenant server writes through
    /// [`crate::tenant_store::ServerExtensionStores`], which chooses the list
    /// per tenant, or refuses, first.
    pub fn merge_entries_for_name(
        dir: &Path,
        incoming: &RevocationList,
        name: &str,
    ) -> Result<usize> {
        let candidates: Vec<&Revocation> =
            incoming.revocations.iter().filter(|r| r.name == name).collect();
        if candidates.is_empty() {
            return Ok(0);
        }

        let path = dir.join(REVOCATIONS_FILE);
        let mut list = Self::load(&path)?;
        let mut added = 0usize;
        for candidate in candidates {
            let already = list.revocations.iter().any(|existing| {
                existing.name == candidate.name
                    && existing.version == candidate.version
                    && existing.content_hash == candidate.content_hash
            });
            if !already {
                list.revocations.push(candidate.clone());
                added += 1;
            }
        }
        if added == 0 {
            return Ok(0);
        }

        std::fs::create_dir_all(dir)
            .with_context(|| format!("failed to create store root {}", dir.display()))?;
        let text = toml::to_string_pretty(&list).context("failed to serialize revocations.toml")?;
        std::fs::write(&path, text)
            .with_context(|| format!("failed to write {}", path.display()))?;
        Ok(added)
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

    #[test]
    fn merge_entries_for_name_scopes_dedups_and_preserves_local() {
        let tmp = tempfile::tempdir().unwrap();

        // A pre-existing LOCAL revocation (e.g. via `ah extensions revoke`) that the
        // merge must never clobber.
        RevocationList::revoke_and_save(tmp.path(), "foo", "0.9.0", None, Some("local".into()))
            .unwrap();

        // A registry list carrying revocations for foo AND an unrelated Extension.
        let mut incoming = RevocationList::empty();
        incoming.revocations.push(Revocation {
            name: "foo".into(),
            version: "1.0.0".into(),
            content_hash: None,
            reason: Some("compromised".into()),
        });
        incoming.revocations.push(Revocation {
            name: "bar".into(),
            version: "2.0.0".into(),
            content_hash: None,
            reason: Some("unrelated".into()),
        });

        // First merge for `foo` adds only the foo@1.0.0 entry (bar is out of scope).
        let added = RevocationList::merge_entries_for_name(tmp.path(), &incoming, "foo").unwrap();
        assert_eq!(added, 1, "only the in-scope foo entry is merged");

        let list = RevocationList::load_from_root(tmp.path()).unwrap();
        assert!(
            list.is_revoked(&identity("foo", "0.9.0", "x")),
            "local entry preserved"
        );
        assert!(
            list.is_revoked(&identity("foo", "1.0.0", "x")),
            "propagated entry present"
        );
        assert!(
            !list.is_revoked(&identity("bar", "2.0.0", "x")),
            "unrelated Extension not imported"
        );

        // Re-merging the same source is idempotent: nothing new is added.
        let again = RevocationList::merge_entries_for_name(tmp.path(), &incoming, "foo").unwrap();
        assert_eq!(again, 0, "re-merge adds no duplicate");
        let reloaded = RevocationList::load_from_root(tmp.path()).unwrap();
        assert_eq!(
            reloaded.revocations.len(),
            2,
            "no duplicate entries after re-merge"
        );
    }
}
