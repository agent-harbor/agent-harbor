// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The connector proposal directory: where the approver credential lives.
//!
//! The directory (`connector-proposals/` beside the daemon's database) holds
//! `approver.token` ([`APPROVER_TOKEN_FILE`]), the secret that tells the local
//! owner's own tools from the requesting agent. It is in the set of Agent
//! Harbor state every sandbox hides
//! (`ah_domain_types::agent_harbor_state`). The proposals themselves, and
//! the effects their approvals perform, are recorded in the server's database
//! (`ah_local_db::ConnectorProposalStore`; operator decision A of
//! 2026-11-08), not here: until then this directory also held one JSON file
//! per proposal.
//!
//! # Who creates the directory
//!
//! Only its owner, before any sandboxed session can exist:
//! [`ApproverCredentialDir::initialize`] (the daemon at startup, and every
//! launcher before it builds any sandbox, with or without a connector:
//! `ah_cli::sandbox::create_sandbox`) creates the directory owner-only and the
//! approver credential inside it. A sandbox hides Agent Harbor state by
//! covering the paths that **exist** when it starts, so a directory created
//! later, by a request the agent itself made or by a workload that could
//! write the state root, would be visible to that agent together with the
//! credential in it. As a backstop, the Linux sandbox itself creates the
//! empty directory before it forks
//! (`ah_domain_types::agent_harbor_state::ensure_connector_proposals_dir`).
//!
//! [`ApproverCredentialDir::initialize`] adopts a credential it finds: a
//! daemon restart must keep the credential it wrote, and on disk that one
//! cannot be told from one another process of the same user wrote. Creating
//! the directory before any sandbox starts is what keeps a workload from being
//! that process. [`ApproverCredentialDir::open`], which request handling uses,
//! therefore never creates anything, and refuses a directory that is a
//! symbolic link, is not owned by this process's user, or is accessible to
//! other users.
//!
//! # The approver credential
//!
//! `approver.token` holds 244 random bits. Deciding a proposal as the
//! unauthenticated local owner needs it
//! (`specs/Department-SaaS-Connectors.md` §"Approval Proposals", "Who may
//! decide"): the requesting agent reaches the same API unauthenticated, so the
//! credential, readable only by the owner's own processes outside a sandbox, is
//! what tells the two apart. [`ApproverCredentialDir::initialize`] alone
//! creates it (never overwriting one); [`ApproverCredentialDir::approver_token`]
//! only reads it.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

/// The file, in the connector proposal directory, holding the approver
/// credential.
pub const APPROVER_TOKEN_FILE: &str = "approver.token";

/// Why the connector proposal directory or its credential is unusable.
#[derive(Debug, thiserror::Error)]
pub enum CredentialDirError {
    /// The directory does not exist: its owner never initialized it.
    #[error(
        "the connector proposal directory {} does not exist; the daemon creates it when it \
         starts, so restart the daemon",
        .0.display()
    )]
    NotInitialized(PathBuf),
    /// The directory (or the credential in it) is not private to this user,
    /// so what it holds cannot be trusted.
    #[error("refusing the connector proposal directory at {}: {reason}", path.display())]
    Unsafe {
        /// The offending path.
        path: PathBuf,
        /// Why.
        reason: String,
    },
    /// The filesystem refused.
    #[error("the connector proposal directory at {} failed: {source}", path.display())]
    Io {
        /// The directory.
        path: PathBuf,
        /// The error.
        source: std::io::Error,
    },
}

/// The connector proposal directory, holding the approver credential.
#[derive(Clone, Debug)]
pub struct ApproverCredentialDir {
    dir: PathBuf,
}

impl ApproverCredentialDir {
    /// Create the directory at `dir` (owner-only) when it does not exist,
    /// then open it as [`Self::open`] does. An existing directory this
    /// user owns that grants group or other permissions is narrowed to the
    /// owner first.
    ///
    /// For the directory's owner only: request handling uses [`Self::open`],
    /// which never creates (the module docs say why).
    pub fn create(dir: impl Into<PathBuf>) -> Result<Self, CredentialDirError> {
        let dir = dir.into();
        let io = |source| CredentialDirError::Io {
            path: dir.clone(),
            source,
        };
        match fs::symlink_metadata(&dir) {
            Ok(_) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                if let Some(parent) = dir.parent() {
                    fs::create_dir_all(parent).map_err(io)?;
                }
                // Mutated only to set the Unix mode below.
                #[cfg_attr(not(unix), allow(unused_mut))]
                let mut builder = fs::DirBuilder::new();
                #[cfg(unix)]
                {
                    use std::os::unix::fs::DirBuilderExt;
                    builder.mode(0o700);
                }
                match builder.create(&dir) {
                    // Another process created it first: validated below.
                    Ok(()) => {}
                    Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
                    Err(err) => return Err(io(err)),
                }
            }
            Err(err) => return Err(io(err)),
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::{MetadataExt, PermissionsExt};
            let metadata = fs::symlink_metadata(&dir).map_err(io)?;
            if metadata.is_dir() && metadata.uid() == current_uid() && metadata.mode() & 0o077 != 0
            {
                fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).map_err(io)?;
            }
        }
        Self::open(dir)
    }

    /// Create the directory and its approver credential when either is
    /// missing, and return the opened directory: the owner's step that must run before
    /// any sandboxed session can start (the module docs say why).
    pub fn initialize(dir: impl Into<PathBuf>) -> Result<Self, CredentialDirError> {
        let directory = Self::create(dir)?;
        directory.ensure_approver_token()?;
        Ok(directory)
    }

    /// Open the existing directory at `dir`. Never creates it: a missing
    /// directory is [`CredentialDirError::NotInitialized`]. Refuses
    /// ([`CredentialDirError::Unsafe`]) a directory that is a symbolic link, is not a
    /// directory, is owned by another user, or is accessible to group or other
    /// users.
    pub fn open(dir: impl Into<PathBuf>) -> Result<Self, CredentialDirError> {
        let dir = dir.into();
        let metadata = match fs::symlink_metadata(&dir) {
            Ok(metadata) => metadata,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Err(CredentialDirError::NotInitialized(dir));
            }
            Err(source) => return Err(CredentialDirError::Io { path: dir, source }),
        };
        let refuse = |reason: String| CredentialDirError::Unsafe {
            path: dir.clone(),
            reason,
        };
        if metadata.file_type().is_symlink() {
            return Err(refuse("it is a symbolic link".to_string()));
        }
        if !metadata.is_dir() {
            return Err(refuse("it is not a directory".to_string()));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let (owner, me) = (metadata.uid(), current_uid());
            if owner != me {
                return Err(refuse(format!(
                    "it is owned by uid {owner}, not by this process's user (uid {me})"
                )));
            }
            if metadata.mode() & 0o077 != 0 {
                return Err(refuse(format!(
                    "it is accessible to other users (mode {:o})",
                    metadata.mode() & 0o777
                )));
            }
        }
        Ok(Self { dir })
    }

    /// The directory.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The approver credential, if the owner created one. Only reads: a
    /// missing credential is `Ok(None)` and is never created here.
    pub fn approver_token(&self) -> Result<Option<String>, CredentialDirError> {
        let path = self.dir.join(APPROVER_TOKEN_FILE);
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.is_file() => {}
            Ok(_) => {
                return Err(CredentialDirError::Unsafe {
                    path,
                    reason: "the approver credential is not a regular file".to_string(),
                });
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(self.io(err)),
        }
        let text = fs::read_to_string(&path).map_err(|err| self.io(err))?;
        let token = text.trim();
        Ok((!token.is_empty()).then(|| token.to_string()))
    }

    /// The approver credential, created (owner-only, published atomically,
    /// never overwritten) with 244 random bits when there is none.
    fn ensure_approver_token(&self) -> Result<String, CredentialDirError> {
        if let Some(token) = self.approver_token()? {
            return Ok(token);
        }
        // `Uuid::new_v4` draws 122 random bits from the OS random source.
        let fresh = format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        );
        // A named temporary file is created owner-only (0600 on Unix).
        let mut temporary =
            tempfile::NamedTempFile::new_in(&self.dir).map_err(|err| self.io(err))?;
        temporary.write_all(fresh.as_bytes()).map_err(|err| self.io(err))?;
        temporary.as_file().sync_all().map_err(|err| self.io(err))?;
        match temporary.persist_noclobber(self.dir.join(APPROVER_TOKEN_FILE)) {
            Ok(_) => {
                self.sync_dir()?;
                Ok(fresh)
            }
            // Another initializer won the race: its credential stands.
            Err(err) if err.error.kind() == std::io::ErrorKind::AlreadyExists => self
                .approver_token()?
                .ok_or_else(|| self.io(std::io::Error::other("the approver credential is empty"))),
            Err(err) => Err(self.io(err.error)),
        }
    }

    fn io(&self, source: std::io::Error) -> CredentialDirError {
        CredentialDirError::Io {
            path: self.dir.clone(),
            source,
        }
    }

    /// Make the directory's entries (a rename into it) durable.
    fn sync_dir(&self) -> Result<(), CredentialDirError> {
        #[cfg(unix)]
        {
            fs::File::open(&self.dir)
                .and_then(|dir| dir.sync_all())
                .map_err(|err| self.io(err))?;
        }
        Ok(())
    }
}

/// This process's effective user id: the owner the directory must have.
#[cfg(unix)]
fn current_uid() -> u32 {
    nix::unistd::geteuid().as_raw()
}
