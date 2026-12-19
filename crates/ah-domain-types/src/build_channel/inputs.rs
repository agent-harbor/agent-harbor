// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The build-time inputs of the build channel and the checkout id
//! ([Local-State-Channels.md § Build channels](../../../../specs/Local-State-Channels.md#build-channels)).
//!
//! This file is compiled twice: by `crates/ah-domain-types/build.rs` (through
//! a `#[path]` module), which turns the packaging variables into the
//! constants every binary carries, and by the library as
//! `ah_domain_types::build_channel::inputs`, where it is unit-tested and where
//! tests compute the checkout id they expect. It therefore depends on `std`
//! and `sha2` only (both available to the build script), and it never reads
//! the process environment itself: the caller passes every value in, so the
//! same rules are applied to whatever the build script was given.

use std::ffi::OsStr;
use std::fmt;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

/// The packaging variable that selects the channel. Read by the build script
/// only, never at run time.
pub const CHANNEL_VARIABLE: &str = "AH_BUILD_CHANNEL";

/// The variable a Nix derivation sets to its flake revision (`self.rev`, else
/// `self.dirtyRev`), from which a Nix dev build derives its checkout id. A
/// Cargo build leaves it unset and derives the id from its workspace root.
pub const CHECKOUT_REVISION_VARIABLE: &str = "AH_BUILD_CHECKOUT_REVISION";

/// The compile-time variable through which the build script hands the
/// validated channel to the library (`cargo:rustc-env`).
pub const RESOLVED_CHANNEL_VARIABLE: &str = "AH_RESOLVED_BUILD_CHANNEL";

/// The compile-time variable through which the build script hands the
/// checkout id to the library; empty for a `release` build, which has none.
pub const RESOLVED_CHECKOUT_ID_VARIABLE: &str = "AH_RESOLVED_CHECKOUT_ID";

/// How many hex digits of the SHA-256 digest form a checkout id.
pub const CHECKOUT_ID_HEX_DIGITS: usize = 12;

/// The variable a Nix derivation sets to the commit it builds (the flake's
/// `self.rev`; unset for an uncommitted tree), whichever the channel. It names
/// the build in the `ah_build_info` series, so every commit a host is moved
/// to shows as a new version, not only a workspace version bump. A Cargo
/// build leaves it unset.
pub const SOURCE_REVISION_VARIABLE: &str = "AH_BUILD_SOURCE_REVISION";

/// The compile-time variable through which the build script hands the
/// abbreviated source revision to the library; empty when none was given.
pub const RESOLVED_SOURCE_REVISION_VARIABLE: &str = "AH_RESOLVED_SOURCE_REVISION";

/// How many leading hex digits of the source revision a build carries.
pub const SOURCE_REVISION_HEX_DIGITS: usize = 12;

/// The longest checkout revision accepted. A git revision is 40 hex digits
/// (64 for SHA-256 repositories) plus `-dirty`; a Nix NAR hash is about 52
/// characters. The bound only rejects values that cannot be a revision.
const MAX_CHECKOUT_REVISION_LEN: usize = 256;

/// A build channel: `release` for packaged builds of a clean commit on a
/// release ref, `dev` for every other build.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BuildChannel {
    /// A packaged build of a clean commit on a release ref.
    Release,
    /// Every other build; the default when `AH_BUILD_CHANNEL` is unset.
    Dev,
}

impl BuildChannel {
    /// The channel's name as it appears in `AH_BUILD_CHANNEL`, the version
    /// string, the PID file and the daemon handshake.
    pub const fn as_str(self) -> &'static str {
        match self {
            BuildChannel::Release => "release",
            BuildChannel::Dev => "dev",
        }
    }

    /// Parse a channel name. Only the exact lowercase names are accepted:
    /// a near miss such as `Release` is a packaging mistake, not a channel.
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "release" => Some(BuildChannel::Release),
            "dev" => Some(BuildChannel::Dev),
            _ => None,
        }
    }
}

impl fmt::Display for BuildChannel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Why the build-time inputs were refused. Each one fails the build script.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BuildInputError {
    /// `AH_BUILD_CHANNEL` is set to something other than `release` or `dev`
    /// (including an empty value).
    InvalidChannel { value: String },
    /// `AH_BUILD_CHANNEL` is not valid Unicode.
    NonUnicodeChannel,
    /// `AH_BUILD_CHECKOUT_REVISION` is set but is not a plausible revision.
    InvalidCheckoutRevision { value: String },
    /// `AH_BUILD_CHECKOUT_REVISION` is not valid Unicode.
    NonUnicodeCheckoutRevision,
    /// `AH_BUILD_SOURCE_REVISION` is set but is not a full git commit hash.
    InvalidSourceRevision { value: String },
    /// `AH_BUILD_SOURCE_REVISION` is not valid Unicode.
    NonUnicodeSourceRevision,
    /// The workspace root could not be canonicalized.
    UnresolvableWorkspaceRoot { path: PathBuf, error: String },
}

impl fmt::Display for BuildInputError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BuildInputError::InvalidChannel { value } => write!(
                f,
                "{CHANNEL_VARIABLE}={value:?} is not a build channel; \
                 use `release` or `dev`, or leave it unset for `dev`"
            ),
            BuildInputError::NonUnicodeChannel => write!(
                f,
                "{CHANNEL_VARIABLE} is not valid Unicode; use `release` or `dev`, \
                 or leave it unset for `dev`"
            ),
            BuildInputError::InvalidCheckoutRevision { value } => write!(
                f,
                "{CHECKOUT_REVISION_VARIABLE}={value:?} is not a revision; expected a \
                 non-empty value of at most {MAX_CHECKOUT_REVISION_LEN} characters \
                 from [A-Za-z0-9+/=_.-]"
            ),
            BuildInputError::NonUnicodeCheckoutRevision => {
                write!(f, "{CHECKOUT_REVISION_VARIABLE} is not valid Unicode")
            }
            BuildInputError::InvalidSourceRevision { value } => write!(
                f,
                "{SOURCE_REVISION_VARIABLE}={value:?} is not a commit; expected a full \
                 git commit hash (40 or 64 lowercase hex digits), or leave it unset"
            ),
            BuildInputError::NonUnicodeSourceRevision => {
                write!(f, "{SOURCE_REVISION_VARIABLE} is not valid Unicode")
            }
            BuildInputError::UnresolvableWorkspaceRoot { path, error } => write!(
                f,
                "cannot canonicalize the Cargo workspace root {}: {error}",
                path.display()
            ),
        }
    }
}

impl std::error::Error for BuildInputError {}

/// Parse `AH_BUILD_CHANNEL`. Unset means `dev`; any value other than the two
/// channel names, including an empty one, is refused, so a mistyped
/// packaging variable fails the build instead of producing a build of an
/// unintended channel.
pub fn parse_channel(raw: Option<&OsStr>) -> Result<BuildChannel, BuildInputError> {
    let Some(raw) = raw else {
        return Ok(BuildChannel::Dev);
    };
    let value = raw.to_str().ok_or(BuildInputError::NonUnicodeChannel)?;
    BuildChannel::from_name(value).ok_or_else(|| BuildInputError::InvalidChannel {
        value: value.to_owned(),
    })
}

/// Parse `AH_BUILD_CHECKOUT_REVISION`. Unset means "derive the checkout id
/// from the workspace root". A set value must look like a revision (a git
/// hash, a `-dirty` revision or a NAR hash), so that an accidentally
/// interpolated empty or multi-line value fails the build.
pub fn parse_checkout_revision(raw: Option<&OsStr>) -> Result<Option<String>, BuildInputError> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let value = raw.to_str().ok_or(BuildInputError::NonUnicodeCheckoutRevision)?;
    let plausible = !value.is_empty()
        && value.len() <= MAX_CHECKOUT_REVISION_LEN
        && value.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=' | b'_' | b'.' | b'-')
        });
    if plausible {
        Ok(Some(value.to_owned()))
    } else {
        Err(BuildInputError::InvalidCheckoutRevision {
            value: value.to_owned(),
        })
    }
}

/// Parse `AH_BUILD_SOURCE_REVISION` into its first
/// [`SOURCE_REVISION_HEX_DIGITS`] hex digits. Unset means "no revision".
/// A set value must be a full git commit hash (SHA-1 or SHA-256), so that a
/// dirty revision, a NAR hash or an empty interpolation fails the build
/// instead of naming a commit that does not exist.
pub fn parse_source_revision(raw: Option<&OsStr>) -> Result<Option<String>, BuildInputError> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let value = raw.to_str().ok_or(BuildInputError::NonUnicodeSourceRevision)?;
    let is_commit = matches!(value.len(), 40 | 64)
        && value.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    if is_commit {
        Ok(Some(value[..SOURCE_REVISION_HEX_DIGITS].to_owned()))
    } else {
        Err(BuildInputError::InvalidSourceRevision {
            value: value.to_owned(),
        })
    }
}

/// The checkout id of `source`: the first [`CHECKOUT_ID_HEX_DIGITS`]
/// lowercase hex digits of its SHA-256 digest.
pub fn checkout_id_of(source: &[u8]) -> String {
    let digest = Sha256::digest(source);
    let mut hex = String::with_capacity(CHECKOUT_ID_HEX_DIGITS);
    for byte in digest.iter().take(CHECKOUT_ID_HEX_DIGITS.div_ceil(2)) {
        hex.push_str(&format!("{byte:02x}"));
    }
    hex.truncate(CHECKOUT_ID_HEX_DIGITS);
    hex
}

/// The checkout id of a Cargo build whose workspace root is `root`: the
/// digest of the root's canonical absolute path, in the platform's own path
/// encoding ([`OsStr::as_encoded_bytes`]). Canonicalizing first makes a
/// symlinked or relative spelling of the same checkout yield the same id.
pub fn checkout_id_of_workspace_root(root: &Path) -> Result<String, BuildInputError> {
    let canonical = std::fs::canonicalize(root).map_err(|error| {
        BuildInputError::UnresolvableWorkspaceRoot {
            path: root.to_path_buf(),
            error: error.to_string(),
        }
    })?;
    Ok(checkout_id_of(canonical.as_os_str().as_encoded_bytes()))
}

/// The root of the Cargo workspace that contains the package at
/// `manifest_dir`: the nearest ancestor (including `manifest_dir` itself)
/// whose `Cargo.toml` has a `[workspace]` table. A package outside any
/// workspace is its own workspace root, as Cargo defines it
/// (<https://doc.rust-lang.org/cargo/reference/workspaces.html#root-package>),
/// so that is the fallback.
///
/// Cargo does not tell a build script its workspace root, hence the search.
/// When the platform workspace (a nested, separate Cargo workspace) builds
/// this crate through a path dependency, the search finds the enclosing
/// checkout's root, which is still one id per checkout.
pub fn find_workspace_root(manifest_dir: &Path) -> PathBuf {
    manifest_dir
        .ancestors()
        .find(|dir| declares_workspace(&dir.join("Cargo.toml")))
        .unwrap_or(manifest_dir)
        .to_path_buf()
}

/// Whether the manifest at `path` has a `[workspace]` table header. A line
/// match is enough: the header has no other spelling Cargo accepts in a
/// workspace root's manifest, and an unreadable manifest is not a root.
fn declares_workspace(path: &Path) -> bool {
    std::fs::read_to_string(path)
        .map(|text| text.lines().any(|line| line.trim() == "[workspace]"))
        .unwrap_or(false)
}

/// The channel and checkout id one build carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedBuildInputs {
    pub channel: BuildChannel,
    /// The checkout id of a `dev` build; `None` for a `release` build, whose
    /// state roots are not per-checkout.
    pub checkout_id: Option<String>,
}

/// Resolve the build's channel and checkout id from the raw packaging
/// variables and the package's manifest directory. A `dev` build takes its
/// checkout id from the revision when one is given (a Nix build) and from the
/// canonical workspace root otherwise (a Cargo build).
pub fn resolve(
    channel: Option<&OsStr>,
    checkout_revision: Option<&OsStr>,
    manifest_dir: &Path,
) -> Result<ResolvedBuildInputs, BuildInputError> {
    let channel = parse_channel(channel)?;
    // Validate the revision even for a release build: a malformed value is a
    // packaging mistake whichever channel is being built.
    let revision = parse_checkout_revision(checkout_revision)?;
    let checkout_id = match channel {
        BuildChannel::Release => None,
        BuildChannel::Dev => Some(match revision {
            Some(revision) => checkout_id_of(revision.as_bytes()),
            None => checkout_id_of_workspace_root(&find_workspace_root(manifest_dir))?,
        }),
    };
    Ok(ResolvedBuildInputs {
        channel,
        checkout_id,
    })
}
