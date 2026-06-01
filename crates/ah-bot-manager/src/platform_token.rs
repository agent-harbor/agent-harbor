// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Platform-bot token source.
//!
//! M2 deliberately keeps the AH crates out of the
//! decryption-of-deployment-secrets business: age decryption is owned by
//! the operator and the `~/blocksense/agent-harbor/infra` repo, which
//! either writes a plaintext file or exports an env var the server can
//! read.  This module models exactly those two cases.
//!
//! NOTE: there is intentionally NO `rage` / `age` Rust dependency in
//! this crate.  If a deployment wants to swap in HashiCorp Vault, AWS
//! SecretsManager, or anything else that produces plaintext at runtime,
//! it just writes the plaintext to the file or env var that
//! [`PlatformTokenSource`] reads.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Where the server reads the shared platform-bot token from at startup.
///
/// The token text is **always** plaintext at the point this enum reads it.
/// Decryption (age, KMS, …) is a deployment concern: see the M2 runbook
/// in `specs/Public/Telegram-Chat.milestones.org`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum PlatformTokenSource {
    /// Read plaintext from the named environment variable.
    EnvVar(String),
    /// Read plaintext from the named file (single-line OK; trailing newline
    /// is trimmed).  Recommended deployment mode: a 0600 file written by
    /// the infra repo's deployment script after `age -d`.
    File(PathBuf),
}

/// Errors returned by [`PlatformTokenSource::load`].
#[derive(Debug, thiserror::Error)]
pub enum PlatformTokenError {
    /// The named env var is unset.
    #[error("environment variable {0} is not set")]
    MissingEnvVar(String),
    /// The named env var is set but empty.
    #[error("environment variable {0} is empty")]
    EmptyEnvVar(String),
    /// The token file does not exist at the configured path.
    #[error("token file {path} does not exist")]
    MissingFile {
        /// The configured file path.
        path: String,
    },
    /// An I/O error occurred while reading the token file.
    #[error("failed to read token file {path}: {source}")]
    ReadFailed {
        /// The configured file path.
        path: String,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },
    /// The token file is empty (after trimming whitespace).
    #[error("token file {0} is empty")]
    EmptyFile(String),
}

impl PlatformTokenSource {
    /// Resolve the source to a plaintext token.
    ///
    /// File mode strips a single trailing newline (so cat-ing a token
    /// into a file by hand works) but rejects an empty file outright —
    /// silent-empty would be worse than an explicit startup error.
    pub fn load(&self) -> Result<String, PlatformTokenError> {
        match self {
            Self::EnvVar(name) => match std::env::var(name) {
                Ok(value) if value.is_empty() => Err(PlatformTokenError::EmptyEnvVar(name.clone())),
                Ok(value) => Ok(value),
                Err(_) => Err(PlatformTokenError::MissingEnvVar(name.clone())),
            },
            Self::File(path) => load_from_file(path),
        }
    }
}

fn load_from_file(path: &Path) -> Result<String, PlatformTokenError> {
    if !path.exists() {
        return Err(PlatformTokenError::MissingFile {
            path: path.display().to_string(),
        });
    }
    let raw = std::fs::read_to_string(path).map_err(|source| PlatformTokenError::ReadFailed {
        path: path.display().to_string(),
        source,
    })?;
    let trimmed = raw.trim_end_matches(['\n', '\r']).to_string();
    if trimmed.trim().is_empty() {
        return Err(PlatformTokenError::EmptyFile(path.display().to_string()));
    }
    Ok(trimmed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// `platform_token_source_envvar_round_trip` — EnvVar source resolves
    /// to the env value.
    #[test]
    fn platform_token_source_envvar_round_trip() {
        let var = "AH_PLATFORM_BOT_TOKEN_TEST_ENV_RT";
        // SAFETY: test-private env name, no other tests use it.
        unsafe {
            std::env::set_var(var, "the-secret-token");
        }
        let source = PlatformTokenSource::EnvVar(var.to_string());
        let loaded = source.load().expect("load env var");
        assert_eq!(loaded, "the-secret-token");

        // Empty env var is an explicit error, not silent-empty.
        unsafe {
            std::env::set_var(var, "");
        }
        let err = source.load().expect_err("empty env var must error");
        assert!(matches!(err, PlatformTokenError::EmptyEnvVar(_)));

        // Unset env var is an explicit error.
        unsafe {
            std::env::remove_var(var);
        }
        let err = source.load().expect_err("missing env var must error");
        assert!(matches!(err, PlatformTokenError::MissingEnvVar(_)));
    }

    /// `platform_token_source_file_round_trip` — File source reads the
    /// plaintext token from a 0600 file.
    #[test]
    fn platform_token_source_file_round_trip() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("agentharborbot.token");

        // Write plaintext + trailing newline (operators always do that).
        {
            let mut file = std::fs::File::create(&path).expect("create token file");
            writeln!(file, "1234567890:THE-PLAINTEXT-BOT-TOKEN").expect("write token");
        }
        // Reduce permissions to 0600 on Unix — proves nothing wonky
        // happens when the file is restricted.  Skipped on Windows (no
        // mode bits).
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(&path).expect("stat").permissions();
            perms.set_mode(0o600);
            std::fs::set_permissions(&path, perms).expect("chmod 0600");
        }

        let source = PlatformTokenSource::File(path.clone());
        let loaded = source.load().expect("load file");
        assert_eq!(loaded, "1234567890:THE-PLAINTEXT-BOT-TOKEN");
    }

    /// `platform_token_source_missing_file_errors_at_startup` — File
    /// pointing at a nonexistent path returns an explicit error at server
    /// start, not silently empty.
    #[test]
    fn platform_token_source_missing_file_errors_at_startup() {
        let dir = tempfile::tempdir().expect("tempdir");
        let missing = dir.path().join("nope.token");
        let source = PlatformTokenSource::File(missing.clone());
        let err = source.load().expect_err("missing file must error");
        match err {
            PlatformTokenError::MissingFile { path } => {
                assert!(
                    path.contains("nope.token"),
                    "expected file path in error, got {path}"
                );
            }
            other => panic!("expected MissingFile, got {other:?}"),
        }

        // Empty file is also an explicit error.
        let empty = dir.path().join("empty.token");
        std::fs::write(&empty, "").expect("write empty");
        let source = PlatformTokenSource::File(empty);
        let err = source.load().expect_err("empty file must error");
        assert!(matches!(err, PlatformTokenError::EmptyFile(_)));
    }
}
