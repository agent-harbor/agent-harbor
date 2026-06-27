// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Deploy step: upload the matching daemon binary and verify its checksum.
//!
//! The deploy step (`specs/Public/SSH-Remote-Sessions.md` §4.3):
//!
//! 1. computes the **local** SHA-256 of the daemon binary;
//! 2. asks the remote for the SHA-256 of the destination path (if present);
//! 3. **skips the upload** when the remote checksum already matches the local
//!    one — making re-deploys of an unchanged binary cheap;
//! 4. otherwise [`RemoteExecutor::copy_to`]s the binary and re-reads the remote
//!    checksum to confirm it matches.
//!
//! Everything here is expressed over the [`RemoteExecutor`] trait, so it is
//! exercised end-to-end against [`MockRemoteExecutor`] in unit tests and
//! against the real SSH executor in the loopback integration test.

use ah_remote_exec::{RemoteExecutor, Result};
use sha2::{Digest, Sha256};
use std::path::Path;
use std::time::Duration;
use tracing::{debug, info};

/// Outcome of a [`deploy_daemon`] call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeployOutcome {
    /// The binary was uploaded (no matching remote copy existed).
    Uploaded,
    /// The remote already had a byte-identical copy; the upload was skipped.
    SkippedUpToDate,
}

/// Compute the lowercase-hex SHA-256 of a local file.
pub fn sha256_file(path: &Path) -> std::io::Result<String> {
    let bytes = std::fs::read(path)?;
    Ok(sha256_bytes(&bytes))
}

/// Compute the lowercase-hex SHA-256 of a byte slice.
pub fn sha256_bytes(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    digest.iter().map(|b| format!("{:02x}", b)).collect()
}

/// Read the remote SHA-256 of `remote_path`, returning `None` when the file is
/// absent.
///
/// We run `sha256sum <path>` and parse the leading hex field. The command's
/// failure (non-zero exit, e.g. "No such file") maps to `None` rather than an
/// error, so the caller can treat "absent" and "present-but-different"
/// uniformly as "must upload".
pub async fn remote_sha256(
    executor: &dyn RemoteExecutor,
    remote_path: &str,
) -> Result<Option<String>> {
    // `sha256sum` prints `<hex>  <path>`; we take the first whitespace field.
    let cmd = format!("sha256sum {} 2>/dev/null || true", shell_quote(remote_path));
    let out = executor.exec(&cmd, Duration::from_secs(30)).await?;
    let line = out.stdout_trimmed();
    if line.is_empty() {
        return Ok(None);
    }
    let hex = line.split_whitespace().next().unwrap_or("");
    if hex.len() == 64 && hex.chars().all(|c| c.is_ascii_hexdigit()) {
        Ok(Some(hex.to_ascii_lowercase()))
    } else {
        Ok(None)
    }
}

/// Deploy `local_binary` to `remote_path`, skipping the upload when the remote
/// already holds a byte-identical copy. After an upload, the remote checksum is
/// re-read and compared; a mismatch is a hard error.
///
/// Returns whether the binary was uploaded or the upload was skipped.
pub async fn deploy_daemon(
    executor: &dyn RemoteExecutor,
    local_binary: &Path,
    remote_path: &str,
) -> Result<DeployOutcome> {
    let local_hash = sha256_file(local_binary).map_err(|e| {
        ah_remote_exec::RemoteExecError::Other(anyhow::anyhow!(
            "failed to hash local daemon binary {}: {}",
            local_binary.display(),
            e
        ))
    })?;

    // Skip re-upload when the remote copy already matches.
    if let Some(remote_hash) = remote_sha256(executor, remote_path).await? {
        if remote_hash == local_hash {
            info!(
                remote = remote_path,
                hash = %local_hash,
                "remote daemon binary already up to date; skipping upload"
            );
            return Ok(DeployOutcome::SkippedUpToDate);
        }
        debug!(
            remote = remote_path,
            remote_hash = %remote_hash,
            local_hash = %local_hash,
            "remote daemon binary differs; re-uploading"
        );
    }

    executor.copy_to(local_binary, remote_path).await?;

    // Make the uploaded binary executable (scp preserves source perms, but be
    // explicit for portability).
    let _ = executor
        .exec(
            &format!("chmod 0755 {}", shell_quote(remote_path)),
            Duration::from_secs(15),
        )
        .await?;

    // Confirm the upload landed byte-identical.
    let after = remote_sha256(executor, remote_path).await?;
    match after {
        Some(h) if h == local_hash => {
            info!(remote = remote_path, hash = %local_hash, "deployed daemon binary; checksum verified");
            Ok(DeployOutcome::Uploaded)
        }
        Some(h) => Err(ah_remote_exec::RemoteExecError::Other(anyhow::anyhow!(
            "checksum mismatch after upload to {}: local {} != remote {}",
            remote_path,
            local_hash,
            h
        ))),
        None => Err(ah_remote_exec::RemoteExecError::Other(anyhow::anyhow!(
            "uploaded daemon binary to {} but could not read its checksum back",
            remote_path
        ))),
    }
}

/// Deploy the FS interpose shared library to the remote, skipping the upload
/// when the remote already holds a byte-identical copy.
///
/// This is the [`deploy_daemon`] flow applied to the `agentfs-interpose-shim`
/// shared object: the command-exec service preloads this library into every
/// remote child so the child's file I/O interposes to the daemon's loopback FS
/// socket and shares the agent's `FsCore` (SSH-Remote-Sessions §4.6). For a
/// loopback (same-host) session the local shim is ABI-compatible with the
/// remote child, so the same artifact the local agent preloads is deployed.
///
/// Returns whether the shim was uploaded or the upload was skipped.
pub async fn deploy_shim(
    executor: &dyn RemoteExecutor,
    local_shim: &Path,
    remote_path: &str,
) -> Result<DeployOutcome> {
    deploy_daemon(executor, local_shim, remote_path).await
}

/// Minimal single-quote shell escaping for paths embedded in remote commands.
fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// @tag ah-remote-session ssh-remote-sessions m1 deploy
    /// @spec specs/Public/SSH-Remote-Sessions.md
    #[test]
    fn sha256_is_stable_lowercase_hex() {
        let h = sha256_bytes(b"hello");
        assert_eq!(
            h,
            "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
        );
    }
}
