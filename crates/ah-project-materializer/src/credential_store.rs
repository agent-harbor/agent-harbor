// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A server's repository credential store: the secrets behind the credential
//! references an admitted contract releases to materialization
//! (`specs/Workspace-Repositories.md` § "Trust model", "Scoped repository
//! credentials").
//!
//! The store is a directory the operator provisions, one file per
//! reference: `<dir>/<reference>.json` holding
//! `{"username": "...", "secret": "..."}`. A server keeps one directory per
//! organization (`<project-materializer-dir>/credentials/<org-id>/`), so a
//! reference names a secret of its own organization only.
//!
//! The store is read only for references a [`crate::CredentialRelease`]
//! releases, one at a time, when the broker answers a confined Git's request.
//! It refuses, and logs, what would let a secret leak or another file be
//! read in its place:
//!
//! - a reference that is not a plain name (`[A-Za-z0-9][A-Za-z0-9._:-]*`, at
//!   most 128 bytes), so no reference can traverse out of the directory;
//! - on Unix, a file or directory another user can read or write (group or
//!   other permission bits set), a file not owned by the server's user, and a
//!   symbolic link in place of the file — the same rule `ssh` applies to a
//!   private key;
//! - a file that is not exactly the two string fields.

use std::fmt;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::credentials::{CredentialSource, RepositoryCredential};

/// The longest reference the store accepts.
const MAX_REFERENCE_LEN: usize = 128;

/// The secrets of one organization's credential references, read from a
/// directory (see the module docs).
#[derive(Clone)]
pub struct DirectoryCredentialSource {
    dir: PathBuf,
}

impl fmt::Debug for DirectoryCredentialSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DirectoryCredentialSource").field("dir", &self.dir).finish()
    }
}

/// The file format of one reference.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredCredential {
    username: String,
    secret: String,
}

/// Why a reference's secret could not be read.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum CredentialStoreError {
    /// The reference is not a plain name.
    #[error("credential reference {0:?} is not a plain name")]
    InvalidReference(String),
    /// The store holds nothing for the reference.
    #[error("the credential store holds no secret for {0:?}")]
    Missing(String),
    /// The file or its directory is readable or writable by another user, not
    /// the server's own, or a symbolic link.
    #[error("{0}: {1}")]
    Unprotected(PathBuf, String),
    /// The file could not be read or parsed.
    #[error("{0}: {1}")]
    Unreadable(PathBuf, String),
}

impl DirectoryCredentialSource {
    /// The store in `dir` (which need not exist: then it holds nothing).
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// The directory.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The secret behind `reference`, or why there is none.
    pub fn read(&self, reference: &str) -> Result<RepositoryCredential, CredentialStoreError> {
        if !is_plain_reference(reference) {
            return Err(CredentialStoreError::InvalidReference(
                reference.to_string(),
            ));
        }
        let path = self.dir.join(format!("{reference}.json"));
        let metadata = match std::fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(CredentialStoreError::Missing(reference.to_string()));
            }
            Err(error) => {
                return Err(CredentialStoreError::Unreadable(path, error.to_string()));
            }
        };
        if !metadata.file_type().is_file() {
            return Err(CredentialStoreError::Unprotected(
                path,
                "not a regular file (a symbolic link or another kind of entry)".to_string(),
            ));
        }
        check_private(&path, &metadata)?;
        let dir_metadata = std::fs::metadata(&self.dir).map_err(|error| {
            CredentialStoreError::Unreadable(self.dir.clone(), error.to_string())
        })?;
        check_private(&self.dir, &dir_metadata)?;
        let text = std::fs::read_to_string(&path)
            .map_err(|error| CredentialStoreError::Unreadable(path.clone(), error.to_string()))?;
        let stored: StoredCredential = serde_json::from_str(&text).map_err(|error| {
            // serde_json's message names a line and column, never the value.
            CredentialStoreError::Unreadable(path.clone(), error.to_string())
        })?;
        Ok(RepositoryCredential {
            username: stored.username,
            secret: stored.secret,
        })
    }
}

impl CredentialSource for DirectoryCredentialSource {
    fn credential(&self, reference: &str) -> Option<RepositoryCredential> {
        match self.read(reference) {
            Ok(credential) => Some(credential),
            Err(error) => {
                // The broker answers Git with nothing; the reason is the
                // operator's to see.
                tracing::warn!(%error, "a released repository credential is unavailable");
                None
            }
        }
    }
}

/// `[A-Za-z0-9][A-Za-z0-9._:-]*`, at most [`MAX_REFERENCE_LEN`] bytes.
fn is_plain_reference(reference: &str) -> bool {
    let mut chars = reference.chars();
    reference.len() <= MAX_REFERENCE_LEN
        && chars.next().is_some_and(|c| c.is_ascii_alphanumeric())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | ':' | '-'))
}

/// On Unix: owned by this process's user and without group or other
/// permission bits.
#[cfg(unix)]
fn check_private(path: &Path, metadata: &std::fs::Metadata) -> Result<(), CredentialStoreError> {
    use std::os::unix::fs::MetadataExt as _;
    // SAFETY: geteuid(2) has no preconditions and cannot fail.
    let uid = unsafe { libc::geteuid() };
    if metadata.uid() != uid {
        return Err(CredentialStoreError::Unprotected(
            path.to_path_buf(),
            format!(
                "owned by uid {}, not the server's uid {uid}",
                metadata.uid()
            ),
        ));
    }
    if metadata.mode() & 0o077 != 0 {
        return Err(CredentialStoreError::Unprotected(
            path.to_path_buf(),
            format!(
                "mode {:o} lets other users in; it must be private (0600 for a file, 0700 for \
                 the directory)",
                metadata.mode() & 0o777
            ),
        ));
    }
    Ok(())
}

/// Elsewhere the directory's access control list is the operator's to set.
#[cfg(not(unix))]
fn check_private(_path: &Path, _metadata: &std::fs::Metadata) -> Result<(), CredentialStoreError> {
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;

    fn store() -> (tempfile::TempDir, DirectoryCredentialSource) {
        let temp = tempfile::tempdir().expect("temp");
        let dir = temp.path().join("credentials");
        std::fs::create_dir(&dir).expect("dir");
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).expect("chmod");
        (temp, DirectoryCredentialSource::new(dir))
    }

    fn write(store: &DirectoryCredentialSource, name: &str, text: &str, mode: u32) -> PathBuf {
        let path = store.dir().join(name);
        std::fs::write(&path, text).expect("write");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).expect("chmod");
        path
    }

    #[test]
    fn a_private_file_yields_its_credential() {
        let (_temp, store) = store();
        write(
            &store,
            "acme-git.json",
            r#"{"username":"bot","secret":"s3cret"}"#,
            0o600,
        );
        let credential = store.credential("acme-git").expect("credential");
        assert_eq!(credential.username, "bot");
        assert_eq!(credential.secret, "s3cret");
        assert!(!format!("{credential:?}").contains("s3cret"));
    }

    #[test]
    fn a_reference_cannot_leave_the_directory() {
        let (temp, store) = store();
        std::fs::write(
            temp.path().join("outside.json"),
            r#"{"username":"u","secret":"s"}"#,
        )
        .expect("outside");
        for reference in ["../outside", "a/b", "", ".hidden", "-x", &"a".repeat(129)] {
            assert_eq!(
                store.read(reference),
                Err(CredentialStoreError::InvalidReference(
                    reference.to_string()
                )),
                "{reference:?}"
            );
        }
        // The negative control: plain names are accepted (and missing here).
        for reference in ["acme-git", "vault:analytics", "a.b_c"] {
            assert_eq!(
                store.read(reference),
                Err(CredentialStoreError::Missing(reference.to_string()))
            );
        }
    }

    #[test]
    fn an_unprotected_file_or_directory_is_refused() {
        let (_temp, store) = store();
        write(
            &store,
            "open.json",
            r#"{"username":"u","secret":"s"}"#,
            0o644,
        );
        assert!(matches!(
            store.read("open"),
            Err(CredentialStoreError::Unprotected(..))
        ));
        write(
            &store,
            "closed.json",
            r#"{"username":"u","secret":"s"}"#,
            0o600,
        );
        assert!(store.read("closed").is_ok());
        std::fs::set_permissions(store.dir(), std::fs::Permissions::from_mode(0o755))
            .expect("chmod");
        assert!(matches!(
            store.read("closed"),
            Err(CredentialStoreError::Unprotected(..))
        ));
    }

    #[test]
    fn a_symlink_or_a_malformed_file_is_refused() {
        let (temp, store) = store();
        let target = temp.path().join("target.json");
        std::fs::write(&target, r#"{"username":"u","secret":"s"}"#).expect("target");
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o600)).expect("chmod");
        std::os::unix::fs::symlink(&target, store.dir().join("link.json")).expect("symlink");
        assert!(matches!(
            store.read("link"),
            Err(CredentialStoreError::Unprotected(..))
        ));
        write(
            &store,
            "extra.json",
            r#"{"username":"u","secret":"s","token":"t"}"#,
            0o600,
        );
        assert!(matches!(
            store.read("extra"),
            Err(CredentialStoreError::Unreadable(..))
        ));
        assert!(store.credential("extra").is_none());
    }
}
