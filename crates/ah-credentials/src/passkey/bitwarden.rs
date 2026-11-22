// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Bitwarden source adapter: the `bw` CLI, one item at a time
//! (`specs/Passkey-Credential-Importer.md` § Source; decisions 1 and 6).
//!
//! - **Item query, never bulk export.** Passkeys are read from each selected
//!   login item's `login.fido2Credentials` through `bw get item <id>`; the
//!   adapter has no code path that runs `bw export` (decision 6: one report
//!   says an export came back with that array empty).
//! - **Interactive unlock per run.** The session key lives in this process's
//!   memory for one run and reaches `bw` only through the `BW_SESSION`
//!   environment of that one child, never argv (decision 1). An ambient
//!   `BW_SESSION` in the operator's environment is removed from every child,
//!   so a stored or inherited session is never used.
//!
//! Reference: <https://bitwarden.com/help/cli/> (`status`, `unlock --raw`,
//! `get item`).
//!
//! PCI-M1 lands the adapter's first step, the vault status probe, so an
//! enabled importer demonstrably reaches its source; reading items is PCI-M3.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use ah_process_output::ReliableOutput as _;

/// The environment variable `bw` reads its session key from.
pub const BW_SESSION_ENV: &str = "BW_SESSION";

/// The state `bw status` reports for the local CLI.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BwVaultStatus {
    /// No account is logged in (`bw login` was never run).
    Unauthenticated,
    /// Logged in, vault locked: an unlock is needed for this run.
    Locked,
    /// Logged in and unlocked in some other session. The adapter still asks
    /// for its own unlock: it never uses a session it did not obtain.
    Unlocked,
}

/// Why the source could not be read. The text names the source, the item id
/// and the step, never secret material.
#[derive(Debug, thiserror::Error)]
pub enum BitwardenError {
    /// `bw` is not on `PATH`.
    #[error("the Bitwarden CLI (`bw`) was not found on PATH; install it and run `bw login`")]
    CliNotFound,
    /// No account is logged in.
    #[error("the Bitwarden CLI is not logged in; run `bw login` first")]
    NotLoggedIn,
    /// `bw` could not be started, or failed.
    #[error("`bw {step}` failed: {detail}")]
    CommandFailed {
        /// The subcommand (`status`, `get item`).
        step: &'static str,
        /// What went wrong (exit status or spawn error; never the output of a
        /// call that may carry key material).
        detail: String,
    },
    /// `bw` answered something that is not the documented shape.
    #[error("`bw {step}` answered an unexpected shape: {detail}")]
    UnexpectedAnswer {
        /// The subcommand.
        step: &'static str,
        /// What was wrong with it.
        detail: String,
    },
}

impl BitwardenError {
    /// A stable code for `--json` output.
    pub fn code(&self) -> &'static str {
        match self {
            Self::CliNotFound | Self::NotLoggedIn => "passkey_source_unavailable",
            Self::CommandFailed { .. } | Self::UnexpectedAnswer { .. } => "passkey_source_failed",
        }
    }
}

/// The `bw` executable this run uses.
#[derive(Clone, Debug)]
pub struct BitwardenCli {
    program: PathBuf,
}

impl BitwardenCli {
    /// `bw` resolved on `PATH`.
    pub fn from_path() -> Result<Self, BitwardenError> {
        let path = std::env::var_os("PATH").ok_or(BitwardenError::CliNotFound)?;
        std::env::split_paths(&path)
            .flat_map(|dir| BW_FILE_NAMES.iter().map(move |name| dir.join(name)))
            .find(|candidate| is_executable(candidate))
            .map(|program| Self { program })
            .ok_or(BitwardenError::CliNotFound)
    }

    /// A specific `bw` executable.
    pub fn at(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
        }
    }

    /// A `bw` child with no inherited session and no stdin. Every call goes
    /// through here, so none can inherit the operator's ambient session.
    fn command(&self) -> Command {
        let mut command = Command::new(&self.program);
        command.env_remove(BW_SESSION_ENV).stdin(Stdio::null());
        command
    }

    /// `bw status`: whether an account is logged in and the vault locked.
    pub fn status(&self) -> Result<BwVaultStatus, BitwardenError> {
        let output = self.command().arg("status").reliable_output().map_err(|error| {
            BitwardenError::CommandFailed {
                step: "status",
                detail: error.to_string(),
            }
        })?;
        if !output.status.success() {
            return Err(BitwardenError::CommandFailed {
                step: "status",
                detail: output.status.to_string(),
            });
        }
        parse_status(&output.stdout)
    }
}

/// The `status` field of a `bw status` answer.
fn parse_status(stdout: &[u8]) -> Result<BwVaultStatus, BitwardenError> {
    let unexpected = |detail: String| BitwardenError::UnexpectedAnswer {
        step: "status",
        detail,
    };
    let answer: serde_json::Value = serde_json::from_slice(stdout)
        .map_err(|error| unexpected(format!("not JSON ({error})")))?;
    match answer.get("status").and_then(serde_json::Value::as_str) {
        Some("unauthenticated") => Ok(BwVaultStatus::Unauthenticated),
        Some("locked") => Ok(BwVaultStatus::Locked),
        Some("unlocked") => Ok(BwVaultStatus::Unlocked),
        Some(other) => Err(unexpected(format!("unknown status {other:?}"))),
        None => Err(unexpected("no status field".to_owned())),
    }
}

/// The file names `bw` is installed under: the native binary everywhere, and
/// on Windows also the npm shim.
#[cfg(unix)]
const BW_FILE_NAMES: &[&str] = &["bw"];
#[cfg(not(unix))]
const BW_FILE_NAMES: &[&str] = &["bw.exe", "bw.cmd"];

/// Whether `path` is a regular file this user may execute.
#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::metadata(path)
        .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

/// Whether `path` is a regular file (Windows decides executability by
/// extension, which [`BW_FILE_NAMES`] already fixes).
#[cfg(not(unix))]
fn is_executable(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|meta| meta.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pci_bw_status_parses_the_documented_states() {
        for (text, want) in [
            ("unauthenticated", BwVaultStatus::Unauthenticated),
            ("locked", BwVaultStatus::Locked),
            ("unlocked", BwVaultStatus::Unlocked),
        ] {
            let body = format!(r#"{{"serverUrl":null,"status":"{text}"}}"#);
            assert_eq!(parse_status(body.as_bytes()).expect("parses"), want);
        }
        assert!(matches!(
            parse_status(br#"{"status":"weird"}"#),
            Err(BitwardenError::UnexpectedAnswer { .. })
        ));
        assert!(matches!(
            parse_status(b"not json"),
            Err(BitwardenError::UnexpectedAnswer { .. })
        ));
    }
}
