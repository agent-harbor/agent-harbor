// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Artifact records (`specs/Named-Starting-Points.md` § "Cache algebra" →
//! "Artifact records").
//!
//! Agent Harbor records each artifact it registers: the identity, the
//! backend, the members, the content digest, the parents and the starting
//! points that use it. Everything but `starting_points` is immutable: an
//! identity is never reused for different contents. Registering an identity
//! with the same immutable fields succeeds without change (or adds a new
//! starting-point name); registering one with any of them different is
//! refused, naming them, and the stored record is left byte-for-byte as it
//! was.
//!
//! [`RecordStore`] keeps one pretty-printed JSON file per identity (the
//! identity grammar makes it a safe file name) and serializes registrations
//! with an exclusive lock on `<dir>/.lock`, so two registrations of one
//! identity cannot both believe they were first. A record is replaced only by
//! writing a temporary file and renaming it over the old one.

use crate::protocol::{Artifact, BackendDescription, CacheMode, Member, valid_identity};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

/// The backend an artifact came from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordedBackend {
    /// Its name.
    pub name: String,
    /// Its version.
    pub version: String,
    /// Its mode.
    pub mode: CacheMode,
}

/// One artifact record.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArtifactRecord {
    /// The backend-chosen identity.
    pub identity: String,
    /// The backend.
    pub backend: RecordedBackend,
    /// The member repositories and their revisions and paths.
    pub members: BTreeMap<String, Member>,
    /// The backend's digest of the contents.
    pub content_digest: String,
    /// The parent artifacts of a combined artifact, by identity, sorted.
    pub parents: Vec<String>,
    /// The starting points that use it, by name. The only mutable field: it
    /// only grows.
    pub starting_points: BTreeSet<String>,
}

impl ArtifactRecord {
    /// The record of `artifact`, from `backend`, used by `starting_point`.
    pub fn new(starting_point: &str, backend: &BackendDescription, artifact: &Artifact) -> Self {
        let mut parents: Vec<String> =
            artifact.parents.iter().map(|part| part.identity.clone()).collect();
        parents.sort();
        parents.dedup();
        Self {
            identity: artifact.identity.clone(),
            backend: RecordedBackend {
                name: backend.name.clone(),
                version: backend.version.clone(),
                mode: backend.mode,
            },
            members: artifact.members.clone(),
            content_digest: artifact.content_digest.clone(),
            parents,
            starting_points: BTreeSet::from([starting_point.to_string()]),
        }
    }

    /// The immutable fields on which `self` and `other` differ.
    pub fn immutable_differences(&self, other: &ArtifactRecord) -> Vec<&'static str> {
        let mut fields = Vec::new();
        if self.backend != other.backend {
            fields.push("backend");
        }
        if self.members != other.members {
            fields.push("members");
        }
        if self.content_digest != other.content_digest {
            fields.push("content_digest");
        }
        if self.parents != other.parents {
            fields.push("parents");
        }
        fields
    }
}

/// What a registration did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Registration {
    /// The identity was new; the record was written.
    Registered,
    /// The same record was there; nothing changed.
    Unchanged,
    /// The same artifact was there; the new starting-point names were added.
    StartingPointsAdded(Vec<String>),
}

/// Why a registration was refused.
#[derive(Debug)]
pub enum RecordError {
    /// The identity is not well-formed.
    InvalidIdentity(String),
    /// The store holds the identity with other immutable fields; nothing was
    /// changed.
    Conflict {
        /// The identity.
        identity: String,
        /// The fields that differ (`content_digest`, `parents`, `members`,
        /// `backend`).
        fields: Vec<&'static str>,
    },
    /// Reading or writing the store failed.
    Io(PathBuf, io::Error),
    /// A stored record does not parse.
    Corrupt(PathBuf, String),
}

impl std::fmt::Display for RecordError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RecordError::InvalidIdentity(identity) => write!(f, "{identity:?} is not an identity"),
            RecordError::Conflict { identity, fields } => write!(
                f,
                "the artifact {identity} is recorded with another {}; an identity is never reused for different contents",
                fields.join(", ")
            ),
            RecordError::Io(path, error) => write!(f, "{}: {error}", path.display()),
            RecordError::Corrupt(path, error) => write!(f, "{}: {error}", path.display()),
        }
    }
}

impl std::error::Error for RecordError {}

/// A directory of artifact records.
#[derive(Clone, Debug)]
pub struct RecordStore {
    dir: PathBuf,
}

impl RecordStore {
    /// Open (creating) the record store at `dir`.
    pub fn open(dir: impl Into<PathBuf>) -> Result<Self, RecordError> {
        let dir = dir.into();
        std::fs::create_dir_all(&dir).map_err(|error| RecordError::Io(dir.clone(), error))?;
        Ok(Self { dir })
    }

    /// The file of `identity`'s record.
    pub fn path_of(&self, identity: &str) -> PathBuf {
        self.dir.join(format!("{identity}.json"))
    }

    /// The record of `identity`, if any.
    pub fn get(&self, identity: &str) -> Result<Option<ArtifactRecord>, RecordError> {
        if !valid_identity(identity) {
            return Err(RecordError::InvalidIdentity(identity.to_string()));
        }
        read_record(&self.path_of(identity))
    }

    /// Register `record` (see the module documentation).
    pub fn register(&self, record: &ArtifactRecord) -> Result<Registration, RecordError> {
        if !valid_identity(&record.identity) {
            return Err(RecordError::InvalidIdentity(record.identity.clone()));
        }
        let _lock = self.lock()?;
        let path = self.path_of(&record.identity);
        let Some(mut existing) = read_record(&path)? else {
            self.write(&path, record)?;
            return Ok(Registration::Registered);
        };
        let fields = existing.immutable_differences(record);
        if !fields.is_empty() {
            return Err(RecordError::Conflict {
                identity: record.identity.clone(),
                fields,
            });
        }
        let added: Vec<String> =
            record.starting_points.difference(&existing.starting_points).cloned().collect();
        if added.is_empty() {
            return Ok(Registration::Unchanged);
        }
        existing.starting_points.extend(added.iter().cloned());
        self.write(&path, &existing)?;
        Ok(Registration::StartingPointsAdded(added))
    }

    fn lock(&self) -> Result<File, RecordError> {
        let path = self.dir.join(".lock");
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .map_err(|error| RecordError::Io(path.clone(), error))?;
        file.lock().map_err(|error| RecordError::Io(path, error))?;
        // Dropping the file releases the lock.
        Ok(file)
    }

    fn write(&self, path: &Path, record: &ArtifactRecord) -> Result<(), RecordError> {
        let mut text = serde_json::to_string_pretty(record)
            .map_err(|error| RecordError::Corrupt(path.to_path_buf(), error.to_string()))?;
        text.push('\n');
        let staged = tempfile::NamedTempFile::new_in(&self.dir)
            .map_err(|error| RecordError::Io(self.dir.clone(), error))?;
        std::fs::write(staged.path(), text)
            .map_err(|error| RecordError::Io(staged.path().to_path_buf(), error))?;
        staged
            .as_file()
            .sync_all()
            .map_err(|error| RecordError::Io(staged.path().to_path_buf(), error))?;
        staged
            .persist(path)
            .map_err(|error| RecordError::Io(path.to_path_buf(), error.error))?;
        Ok(())
    }
}

fn read_record(path: &Path) -> Result<Option<ArtifactRecord>, RecordError> {
    match std::fs::read_to_string(path) {
        Ok(text) => serde_json::from_str(&text)
            .map(Some)
            .map_err(|error| RecordError::Corrupt(path.to_path_buf(), error.to_string())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(RecordError::Io(path.to_path_buf(), error)),
    }
}
