// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **workspace-file** configuration layer (`.agents/workspace.toml`) and the
//! rule that decides its trust tier.
//!
//! `specs/Workspace-Repositories.md` §"Configuration source and precedence". The
//! workspace file is read from exactly one selected source — the root checkout,
//! or a dedicated repository at a pinned revision — and merged at
//! [`crate::Scope::WorkspaceFile`], below User and above DB team.
//!
//! # Why the tier is decided here and not by the scope
//!
//! Its trust tier belongs to the **revision that was loaded**. Enrolling a source
//! revision raises that revision to the configured tier; every other revision of
//! the same file — a clone nobody enrolled, a newer commit fetched from the
//! remote, an uncommitted edit in the working tree — is untrusted. So
//! [`crate::Scope::trust_tier`] cannot answer the question, and the loaded layer carries
//! its own answer into [`crate::provenance::Provenance::layer_tiers`].
//!
//! # Where the inputs come from
//!
//! This module performs no IO. The caller — the workspace-source resolver in
//! `ah-core` — reads the file's bytes, establishes which commit they are, and
//! hands in the [`EnrolledSource`] from the **enrollment record**. That record must
//! come from a store the checkout cannot write (the server's enrollment, or local
//! state recorded by `ah workspace enroll`): a revision claimed by a file inside
//! the checkout would let any repository enroll itself.

use ah_config_types::policy_floor::ConfigScopeTier;
use std::fmt;

/// The workspace file's path inside its source repository, for the root source.
pub const WORKSPACE_FILE_PATH: &str = ".agents/workspace.toml";

/// A full source-control commit id: 40 (SHA-1) or 64 (SHA-256) lowercase hex
/// characters.
///
/// Abbreviated ids and ref names are refused on purpose: a pinned revision that
/// can resolve to a different commit tomorrow is not pinned, and an enrolled
/// revision compared by prefix is a revision an attacker can collide with.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SourceRevision(String);

impl SourceRevision {
    /// Parse a full commit id.
    pub fn parse(raw: &str) -> Result<Self, InvalidRevision> {
        let valid_len = raw.len() == 40 || raw.len() == 64;
        let valid_chars = raw.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
        if valid_len && valid_chars {
            Ok(Self(raw.to_string()))
        } else {
            Err(InvalidRevision(raw.to_string()))
        }
    }

    /// The commit id.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for SourceRevision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A string that is not a full commit id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InvalidRevision(pub String);

impl fmt::Display for InvalidRevision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:?} is not a full commit id (40 or 64 lowercase hexadecimal characters)",
            self.0
        )
    }
}

impl std::error::Error for InvalidRevision {}

/// Which source a workspace file was read from: the repository (relative to the
/// workspace root, `.` for the root checkout) and the file's path inside it.
///
/// Part of what enrollment accepts. A revision is only trusted together with the
/// source it was enrolled for, so pointing `.ah-workspace` at a different file of
/// an enrolled commit does not inherit that commit's trust.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SourceLocator {
    /// The repository, as a `/`-separated path relative to the workspace root;
    /// `.` is the root checkout itself.
    pub repository: String,
    /// The file, as a `/`-separated path relative to that repository.
    pub path: String,
}

impl fmt::Display for SourceLocator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.repository, self.path)
    }
}

/// What the loaded bytes are, as far as source control can vouch for them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoadedRevision {
    /// The bytes are exactly the file's content at this commit.
    Commit(SourceRevision),
    /// The bytes are not any commit's content: an uncommitted or untracked edit,
    /// or a root that is not under version control at all.
    Uncommitted,
}

impl fmt::Display for LoadedRevision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Commit(revision) => write!(f, "{revision}"),
            Self::Uncommitted => f.write_str("uncommitted (not the content of any commit)"),
        }
    }
}

/// The source and revision a workspace's **enrollment** accepted.
///
/// This is the input `WA1`'s enrollment provides. It must be read from the
/// enrollment record — never from a file inside the checkout — see the module
/// documentation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnrolledSource {
    /// The source the enrollment accepted.
    pub locator: SourceLocator,
    /// The revision of it the enrollment accepted.
    pub revision: SourceRevision,
}

/// One workspace-file layer, ready to merge.
#[derive(Clone, Debug)]
pub struct WorkspaceFileLayer {
    /// The source the bytes came from.
    pub locator: SourceLocator,
    /// What diagnostics name: an absolute working-tree path for the root source,
    /// `<repository>@<revision>:<path>` for a pinned dedicated source.
    pub origin: String,
    /// The file's bytes, exactly as loaded.
    pub contents: String,
    /// Which revision those bytes are.
    pub loaded_revision: LoadedRevision,
    /// The workspace's enrollment, when it has one.
    pub enrolled: Option<EnrolledSource>,
}

impl WorkspaceFileLayer {
    /// The tier this layer carries.
    ///
    /// Configured exactly when the loaded bytes are the content of the enrolled
    /// commit **of the enrolled source**; untrusted otherwise. Every other answer is
    /// a way to trust a revision nobody enrolled: a scope-wide tier trusts any
    /// clone, a revision-only match trusts another file of the enrolled commit, and
    /// a working-tree read trusts an uncommitted edit.
    pub fn trust_tier(&self) -> ConfigScopeTier {
        match (&self.loaded_revision, &self.enrolled) {
            (LoadedRevision::Commit(loaded), Some(enrolled))
                if *loaded == enrolled.revision && self.locator == enrolled.locator =>
            {
                ConfigScopeTier::Configured
            }
            _ => ConfigScopeTier::Untrusted,
        }
    }

    /// Why [`Self::trust_tier`] answered as it did, for `ah config --explain`.
    pub fn trust_reason(&self) -> &'static str {
        match (&self.loaded_revision, &self.enrolled) {
            (_, None) => "the workspace has no enrolled source revision",
            (LoadedRevision::Uncommitted, Some(_)) => {
                "the loaded content is not committed, so it is not the enrolled revision"
            }
            (LoadedRevision::Commit(_), Some(enrolled)) if self.locator != enrolled.locator => {
                "the loaded file is not the enrolled source"
            }
            (LoadedRevision::Commit(loaded), Some(enrolled)) if *loaded != enrolled.revision => {
                "the loaded revision is not the enrolled revision"
            }
            (LoadedRevision::Commit(_), Some(_)) => "the loaded revision is the enrolled revision",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "0123456789abcdef0123456789abcdef01234567";
    const B: &str = "89abcdef0123456789abcdef0123456789abcdef";

    fn locator(path: &str) -> SourceLocator {
        SourceLocator {
            repository: ".".to_string(),
            path: path.to_string(),
        }
    }

    fn layer(loaded: LoadedRevision, enrolled: Option<(&str, &str)>) -> WorkspaceFileLayer {
        WorkspaceFileLayer {
            locator: locator(WORKSPACE_FILE_PATH),
            origin: "test".to_string(),
            contents: String::new(),
            loaded_revision: loaded,
            enrolled: enrolled.map(|(path, rev)| EnrolledSource {
                locator: locator(path),
                revision: SourceRevision::parse(rev).expect("revision"),
            }),
        }
    }

    fn commit(rev: &str) -> LoadedRevision {
        LoadedRevision::Commit(SourceRevision::parse(rev).expect("revision"))
    }

    /// Every cell of the rule, including the two near misses a looser rule would
    /// trust: the enrolled commit of a *different* file, and an uncommitted read.
    #[test]
    #[serial_test::parallel(env)]
    fn only_the_enrolled_revision_of_the_enrolled_source_is_configured() {
        let cases = [
            (commit(A), None, ConfigScopeTier::Untrusted),
            (
                LoadedRevision::Uncommitted,
                None,
                ConfigScopeTier::Untrusted,
            ),
            (
                commit(A),
                Some((WORKSPACE_FILE_PATH, A)),
                ConfigScopeTier::Configured,
            ),
            (
                commit(B),
                Some((WORKSPACE_FILE_PATH, A)),
                ConfigScopeTier::Untrusted,
            ),
            (
                LoadedRevision::Uncommitted,
                Some((WORKSPACE_FILE_PATH, A)),
                ConfigScopeTier::Untrusted,
            ),
            (
                commit(A),
                Some(("other/workspace.toml", A)),
                ConfigScopeTier::Untrusted,
            ),
        ];
        for (loaded, enrolled, expected) in cases {
            let layer = layer(loaded.clone(), enrolled);
            assert_eq!(
                layer.trust_tier(),
                expected,
                "loaded {loaded:?}, enrolled {enrolled:?}: {}",
                layer.trust_reason()
            );
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn only_full_commit_ids_are_revisions() {
        assert!(SourceRevision::parse(A).is_ok());
        assert!(SourceRevision::parse(&"a".repeat(64)).is_ok());
        for bad in [
            "",
            "0123456",
            "HEAD",
            "main",
            &A.to_uppercase(),
            &format!("{A}0"),
        ] {
            assert!(SourceRevision::parse(bad).is_err(), "{bad:?} parsed");
        }
    }
}
