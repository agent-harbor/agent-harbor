// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Symlink-preserving upload archives for SSH-backed VM orchestrators.
//!
//! OpenSSH documents that `scp -r` follows every symbolic link encountered
//! during traversal. That makes recursive SCP unsuitable for source trees:
//! links are either flattened into their targets or fail when a raw link
//! payload is not a host path. This module creates a bounded tar stream without
//! following links so an SSH backend can extract the original filesystem
//! objects at the requested guest destination. Starting-point callers freeze
//! their source carrier before upload; callers with a concurrently hostile
//! source must provide the same stability because the host filesystem walk is
//! path based.
//!
//! See <https://man.openbsd.org/scp#r>.

use std::fs;
use std::io::{self, Write as _};
use std::path::{Component, Path};

use tempfile::NamedTempFile;

use crate::VmError;

/// A completed upload archive and its validated guest extraction directory.
pub(super) struct PreservingUploadArchive {
    archive: NamedTempFile,
    destination_parent: String,
}

impl PreservingUploadArchive {
    /// Archive one file, symlink, or directory tree under the destination's
    /// basename without dereferencing any symbolic links.
    pub(super) fn create(host_path: &Path, guest_path: &str) -> Result<Self, VmError> {
        let destination = GuestDestination::parse(guest_path)?;
        let metadata = fs::symlink_metadata(host_path).map_err(|error| {
            contextual_io_error(
                error,
                format!("inspect upload source {}", host_path.display()),
            )
        })?;

        let mut archive = NamedTempFile::new().map_err(|error| {
            contextual_io_error(error, "create temporary SSH upload archive".to_owned())
        })?;
        {
            let mut builder = tar::Builder::new(archive.as_file_mut());
            // `tar` crate's historical default is to follow links, unlike GNU
            // tar and bsdtar. The explicit false is the security boundary that
            // keeps raw link payloads in the archive and prevents host reads
            // through links that leave the source tree.
            builder.follow_symlinks(false);
            let result = if metadata.file_type().is_dir() {
                builder.append_dir_all(&destination.basename, host_path)
            } else {
                builder.append_path_with_name(host_path, &destination.basename)
            };
            result.map_err(|error| {
                contextual_io_error(
                    error,
                    format!("archive upload source {}", host_path.display()),
                )
            })?;
            builder.finish().map_err(|error| {
                contextual_io_error(
                    error,
                    format!("finish upload archive for {}", host_path.display()),
                )
            })?;
        }
        archive.as_file_mut().flush().map_err(|error| {
            contextual_io_error(
                error,
                format!("flush upload archive for {}", host_path.display()),
            )
        })?;
        validate_completed_archive(&archive, &destination.basename, host_path)?;

        Ok(Self {
            archive,
            destination_parent: destination.parent,
        })
    }

    /// Directory passed to the guest tar process. It contains no lexical
    /// traversal components and is still shell-escaped by the SSH backend.
    pub(super) fn destination_parent(&self) -> &str {
        &self.destination_parent
    }

    /// Reopen the completed archive for use as the SSH process's standard
    /// input. The underlying named temporary file is removed on drop.
    pub(super) fn reopen(&self) -> Result<fs::File, VmError> {
        self.archive.reopen().map_err(|error| {
            contextual_io_error(error, "reopen temporary SSH upload archive".to_owned())
        })
    }
}

/// Validate the exact bytes that will cross SSH. Besides defending the archive
/// path invariant, this rejects device nodes and FIFOs that a tar extractor
/// could otherwise materialize in the guest. Hard-linked host files are
/// intentionally archived as independent regular files, matching SCP's copy
/// semantics rather than preserving inode identity.
fn validate_completed_archive(
    archive: &NamedTempFile,
    destination_basename: &str,
    host_path: &Path,
) -> Result<(), VmError> {
    let reader = archive.reopen().map_err(|error| {
        contextual_io_error(
            error,
            "reopen temporary SSH upload archive for validation".to_owned(),
        )
    })?;
    let mut archive = tar::Archive::new(reader);
    let entries = archive.entries().map_err(|error| {
        contextual_io_error(
            error,
            format!("inspect upload archive for {}", host_path.display()),
        )
    })?;

    for entry in entries {
        let entry = entry.map_err(|error| {
            contextual_io_error(
                error,
                format!("inspect upload archive entry for {}", host_path.display()),
            )
        })?;
        let entry_path = entry.path().map_err(|error| {
            contextual_io_error(
                error,
                format!("inspect upload archive path for {}", host_path.display()),
            )
        })?;
        let mut components = entry_path.components();
        let root_is_destination = matches!(
            components.next(),
            Some(Component::Normal(root)) if root == destination_basename
        );
        if !root_is_destination
            || components.any(|component| !matches!(component, Component::Normal(_)))
        {
            return Err(VmError::Io(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "upload archive for {} contains unsafe entry path {:?}",
                    host_path.display(),
                    entry_path
                ),
            )));
        }

        let entry_type = entry.header().entry_type();
        if !(entry_type.is_file()
            || entry_type.is_dir()
            || entry_type.is_symlink()
            || entry_type.is_contiguous()
            || entry_type.is_gnu_sparse())
        {
            return Err(VmError::Io(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "upload source {} contains unsupported archive entry {:?} at {:?}",
                    host_path.display(),
                    entry_type,
                    entry_path
                ),
            )));
        }
    }

    Ok(())
}

struct GuestDestination {
    parent: String,
    basename: String,
}

impl GuestDestination {
    fn parse(path: &str) -> Result<Self, VmError> {
        if path.contains('\0') {
            return Err(invalid_guest_destination(path, "contains a NUL byte"));
        }

        let path = path.trim_end_matches('/');
        if path.is_empty() || path == "/" {
            return Err(invalid_guest_destination(
                path,
                "must identify a file or directory below the guest root",
            ));
        }

        let absolute = path.starts_with('/');
        let raw_components = if absolute { &path[1..] } else { path };
        let components = raw_components.split('/').collect::<Vec<_>>();
        if components
            .iter()
            .any(|component| component.is_empty() || matches!(*component, "." | ".."))
        {
            return Err(invalid_guest_destination(
                path,
                "contains an empty, current-directory, or parent-directory component",
            ));
        }

        let (basename, parent_components) = components.split_last().ok_or_else(|| {
            invalid_guest_destination(path, "does not contain a destination basename")
        })?;
        let parent = match (absolute, parent_components) {
            (true, []) => "/".to_owned(),
            (true, parents) => format!("/{}", parents.join("/")),
            (false, []) => ".".to_owned(),
            (false, parents) => parents.join("/"),
        };

        Ok(Self {
            parent,
            basename: (*basename).to_owned(),
        })
    }
}

fn invalid_guest_destination(path: &str, reason: &str) -> VmError {
    VmError::Io(io::Error::new(
        io::ErrorKind::InvalidInput,
        format!("invalid guest upload destination {path:?}: {reason}"),
    ))
}

fn contextual_io_error(error: io::Error, context: String) -> VmError {
    VmError::Io(io::Error::new(error.kind(), format!("{context}: {error}")))
}
