// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Error types for AgentHarborFS Core

use std::io;

/// Core filesystem error type
#[derive(thiserror::Error, Debug)]
pub enum FsError {
    #[error("not found")]
    NotFound,
    #[error("already exists")]
    AlreadyExists,
    #[error("access denied")]
    AccessDenied,
    #[error("operation not permitted")]
    OperationNotPermitted,
    #[error("invalid argument")]
    InvalidArgument,
    #[error("name not allowed")]
    InvalidName,
    #[error("not a directory")]
    NotADirectory,
    #[error("is a directory")]
    IsADirectory,
    #[error("busy")]
    Busy,
    #[error("directory not empty")]
    DirectoryNotEmpty,
    #[error("too many open files")]
    TooManyOpenFiles,
    #[error("bad file descriptor")]
    BadFileDescriptor,
    #[error("no space left")]
    NoSpace,
    #[error("io error: {0}")]
    Io(#[from] io::Error),
    #[error("unsupported")]
    Unsupported,
    #[error("not implemented")]
    NotImplemented,
    #[error("path outside workspace")]
    PathOutsideWorkspace,
    #[error("read-only filesystem")]
    ReadOnlyFilesystem,
    #[error("too many levels of symbolic links")]
    TooManySymlinks,
    #[error("name too long")]
    NameTooLong,
    #[error("cross-device link")]
    CrossDeviceLink,
    /// `FORWARDING_UNAVAILABLE` — interpose-mode FD forwarding is
    /// declined **for this one file**.
    ///
    /// Specified by `specs/Public/AgentHarborFS/AgentHarborFS-Core.md`
    /// § "Interpose / FD forwarding control-plane" as the last rung of
    /// the copy-up ladder: clone → bounded copy → decline. It is reached
    /// only when the file exceeds `interpose.max_copy_bytes` **and** the
    /// backstore cannot clone (or `interpose.require_reflink` is set and
    /// it cannot clone).
    ///
    /// This is deliberately distinct from [`FsError::Unsupported`].
    /// `Unsupported` means "this operation is not available" and maps to
    /// `EIO`, which is a hard failure the application sees. A decline is
    /// a **negotiation outcome**: the shim is expected to fall back to
    /// the mounted AgentHarborFS volume (KBP) for that file — see
    /// `AgentHarborFS-Core.md:54` and
    /// `AgentHarborFS-Core-Testing.md` T8. Collapsing the two is why a
    /// first open of a file over `max_copy_bytes` used to be a hard
    /// `EIO` on Windows, and why T8 was unimplementable there.
    #[error("forwarding unavailable")]
    ForwardingUnavailable,
}

/// Wire errno used to carry [`FsError::ForwardingUnavailable`] across the
/// interpose control plane.
///
/// Re-exported from `agentharborfs-proto`, which is where it belongs: it
/// is a contract between the daemon and the shim, and the shim does not
/// depend on this crate.  See
/// [`agentharborfs_proto::FORWARDING_UNAVAILABLE_ERRNO`] for the full
/// rationale, including why it is not `EIO`.
pub use agentharborfs_proto::FORWARDING_UNAVAILABLE_ERRNO;

pub type FsResult<T> = Result<T, FsError>;
