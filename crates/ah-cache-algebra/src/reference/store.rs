// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The reference backends' store: entries (directories of build outputs with
//! the manifest of the inputs that keyed them) and artifacts (sets of
//! entries), under one directory.
//!
//! ```text
//! <store>/entries/<entry identity>/manifest.json
//! <store>/entries/<entry identity>/outputs/...
//! <store>/artifacts/<artifact identity>.json
//! <store>/scratch/                      builds and imports in progress
//! ```
//!
//! An entry or artifact is published by renaming a fully written staging
//! directory or file into place, so a reader never sees half of one, and an
//! identity the store holds is never overwritten: publishing it again with
//! other contents is an `identity-conflict`.

use crate::digest::tree_digest;
use crate::protocol::{ErrorCode, Member, ProtocolError, valid_identity};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The inputs that keyed an entry, and its content digest.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EntryManifest {
    /// The entry's identity.
    pub identity: String,
    /// The backend that keyed it.
    pub backend: String,
    /// The builder that built it.
    pub builder: String,
    /// The tenant.
    pub tenant: String,
    /// The repositories it covers (one for a composable backend).
    pub members: BTreeMap<String, Member>,
    /// The configuration it was keyed by.
    pub configuration: Map<String, Value>,
    /// Toolchain identities.
    pub toolchain: BTreeMap<String, String>,
    /// `sha256:<hex>` of its outputs ([`tree_digest`]).
    pub content_digest: String,
    /// A path-contracted entry (schema revision 2): the entry it was cut
    /// from. Absent for a built entry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub derived_from: Option<String>,
    /// A path-contracted entry: the directories of its repository it keeps
    /// ([`crate::protocol::ContractPaths::keep`]). Absent for a built entry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paths: Option<Vec<String>>,
}

/// An artifact: the entries it is made of.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArtifactManifest {
    /// The artifact's identity.
    pub identity: String,
    /// Its entries' identities.
    pub entries: Vec<String>,
}

/// A store directory.
#[derive(Clone, Debug)]
pub struct Store {
    root: PathBuf,
}

fn internal(context: impl std::fmt::Display, error: impl std::fmt::Display) -> ProtocolError {
    ProtocolError::new(ErrorCode::Internal, format!("{context}: {error}"))
}

impl Store {
    /// Open (creating) the store at `root`.
    pub fn open(root: impl Into<PathBuf>) -> Result<Self, ProtocolError> {
        let root = root.into();
        for dir in ["entries", "artifacts", "scratch"] {
            std::fs::create_dir_all(root.join(dir))
                .map_err(|error| internal(root.join(dir).display(), error))?;
        }
        Ok(Self { root })
    }

    /// The store's root directory.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// A fresh scratch directory, removed when dropped.
    pub fn scratch(&self) -> Result<tempfile::TempDir, ProtocolError> {
        tempfile::TempDir::new_in(self.root.join("scratch"))
            .map_err(|error| internal("scratch directory", error))
    }

    fn entry_dir(&self, identity: &str) -> PathBuf {
        self.root.join("entries").join(identity)
    }

    /// The outputs directory of entry `identity`.
    pub fn entry_outputs(&self, identity: &str) -> PathBuf {
        self.entry_dir(identity).join("outputs")
    }

    fn artifact_file(&self, identity: &str) -> PathBuf {
        self.root.join("artifacts").join(format!("{identity}.json"))
    }

    /// The manifest of entry `identity`.
    pub fn entry(&self, identity: &str) -> Result<EntryManifest, ProtocolError> {
        if !valid_identity(identity) {
            return Err(ProtocolError::new(
                ErrorCode::UnknownArtifact,
                format!("{identity:?} is not an identity"),
            ));
        }
        let path = self.entry_dir(identity).join("manifest.json");
        let text = std::fs::read_to_string(&path).map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                ProtocolError::new(
                    ErrorCode::UnknownArtifact,
                    format!("the store holds no entry {identity}"),
                )
            } else {
                internal(path.display(), error)
            }
        })?;
        serde_json::from_str(&text).map_err(|error| internal(path.display(), error))
    }

    /// Whether the store holds entry `identity`.
    pub fn has_entry(&self, identity: &str) -> bool {
        valid_identity(identity) && self.entry_dir(identity).join("manifest.json").is_file()
    }

    /// Publish `outputs` (a directory, moved into the store) as an entry
    /// keyed by `manifest`, whose `content_digest` is computed here. An entry
    /// the store already holds is kept as it is when its content matches,
    /// and is an `identity-conflict` otherwise.
    pub fn put_entry(
        &self,
        mut manifest: EntryManifest,
        outputs: &Path,
    ) -> Result<EntryManifest, ProtocolError> {
        manifest.content_digest =
            tree_digest(outputs).map_err(|error| internal(outputs.display(), error))?;
        if self.has_entry(&manifest.identity) {
            return self.same_entry(&manifest);
        }
        let staging = self.scratch()?;
        let staged = staging.path().join("entry");
        std::fs::create_dir(&staged).map_err(|error| internal(staged.display(), error))?;
        std::fs::rename(outputs, staged.join("outputs"))
            .map_err(|error| internal(outputs.display(), error))?;
        let text =
            serde_json::to_string_pretty(&manifest).map_err(|error| internal("manifest", error))?;
        std::fs::write(staged.join("manifest.json"), text)
            .map_err(|error| internal(staged.display(), error))?;
        match std::fs::rename(&staged, self.entry_dir(&manifest.identity)) {
            Ok(()) => Ok(manifest),
            // Someone published the same identity first: theirs stands.
            Err(_) if self.has_entry(&manifest.identity) => self.same_entry(&manifest),
            Err(error) => Err(internal(
                self.entry_dir(&manifest.identity).display(),
                error,
            )),
        }
    }

    fn same_entry(&self, manifest: &EntryManifest) -> Result<EntryManifest, ProtocolError> {
        let existing = self.entry(&manifest.identity)?;
        if existing.content_digest != manifest.content_digest {
            return Err(ProtocolError::new(
                ErrorCode::IdentityConflict,
                format!(
                    "the store holds {} with content {}, not {}",
                    manifest.identity, existing.content_digest, manifest.content_digest
                ),
            ));
        }
        Ok(existing)
    }

    /// The manifest of artifact `identity`.
    pub fn artifact(&self, identity: &str) -> Result<ArtifactManifest, ProtocolError> {
        if !valid_identity(identity) {
            return Err(ProtocolError::new(
                ErrorCode::UnknownArtifact,
                format!("{identity:?} is not an identity"),
            ));
        }
        let path = self.artifact_file(identity);
        let text = std::fs::read_to_string(&path).map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                ProtocolError::new(
                    ErrorCode::UnknownArtifact,
                    format!("the store holds no artifact {identity}"),
                )
            } else {
                internal(path.display(), error)
            }
        })?;
        serde_json::from_str(&text).map_err(|error| internal(path.display(), error))
    }

    /// Publish `manifest`. One the store holds is kept when it lists the same
    /// entries, and is an `identity-conflict` otherwise.
    pub fn put_artifact(&self, manifest: &ArtifactManifest) -> Result<(), ProtocolError> {
        let path = self.artifact_file(&manifest.identity);
        if path.is_file() {
            return self.same_artifact(manifest);
        }
        let staging = self.scratch()?;
        let staged = staging.path().join("artifact.json");
        let text =
            serde_json::to_string_pretty(manifest).map_err(|error| internal("manifest", error))?;
        std::fs::write(&staged, text).map_err(|error| internal(staged.display(), error))?;
        // `hard_link` refuses an existing target, so a concurrent publication
        // of the same identity is detected rather than overwritten.
        match std::fs::hard_link(&staged, &path) {
            Ok(()) => Ok(()),
            Err(_) if path.is_file() => self.same_artifact(manifest),
            Err(error) => Err(internal(path.display(), error)),
        }
    }

    fn same_artifact(&self, manifest: &ArtifactManifest) -> Result<(), ProtocolError> {
        let existing = self.artifact(&manifest.identity)?;
        if existing.entries != manifest.entries {
            return Err(ProtocolError::new(
                ErrorCode::IdentityConflict,
                format!(
                    "the store holds artifact {} with entries {:?}, not {:?}",
                    manifest.identity, existing.entries, manifest.entries
                ),
            ));
        }
        Ok(())
    }

    /// Every artifact identity the store holds, sorted.
    pub fn artifact_identities(&self) -> Result<Vec<String>, ProtocolError> {
        let dir = self.root.join("artifacts");
        let mut identities = Vec::new();
        for entry in std::fs::read_dir(&dir).map_err(|error| internal(dir.display(), error))? {
            let entry = entry.map_err(|error| internal(dir.display(), error))?;
            let name = entry.file_name().to_string_lossy().into_owned();
            match name.strip_suffix(".json") {
                Some(identity) if valid_identity(identity) => identities.push(identity.to_string()),
                _ => {}
            }
        }
        identities.sort();
        Ok(identities)
    }
}
