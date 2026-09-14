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

/// Where the daemon (and shim) binary is sourced from when provisioning a
/// remote session (SSH-Remote-Sessions §1.3, §4.3).
///
/// The provisioner can either *upload* a local artifact over the transport
/// (fast SCP — the original [`deploy_daemon`] path) or instruct the **remote
/// target** to *download* the artifact from a release URL (`curl`/`wget`),
/// verifying its SHA-256 before launch. The latter is the answer to "the local
/// host has no binary matching the remote OS/arch".
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProvisionSource {
    /// Always upload the local binary over the transport (SCP), even when a
    /// download URL is also configured. This is the original M1 fast path.
    LocalUpload,
    /// Always download the artifact **on the remote target** from `url`,
    /// verifying it against `sha256` before launch. Ignores any local binary.
    Download {
        /// Release URL the *remote target* fetches with `curl`/`wget`.
        url: String,
        /// Expected lowercase-hex SHA-256 of the downloaded artifact. A
        /// mismatch is a hard error (the artifact is rejected, never launched).
        sha256: String,
        /// Optional version label used as part of the target-side cache key so
        /// repeated sessions of the same version skip the re-download. When
        /// `None`, the checksum alone keys the cache.
        version: Option<String>,
    },
    /// Prefer a local matching binary (fast SCP); fall back to download when no
    /// usable local binary is available. This is the spec default
    /// ("local-if-available-else-download").
    ///
    /// `fallback` carries the URL/checksum used when there is no local binary
    /// for the remote OS/arch. When `None`, `Auto` is upload-only and errors if
    /// no usable local binary exists (there is nowhere to fall back to).
    Auto {
        /// Optional download descriptor used when no local binary is available.
        fallback: Option<DownloadDescriptor>,
    },
}

/// A download fallback descriptor (URL + expected checksum + cache version),
/// carried by [`ProvisionSource::Auto`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadDescriptor {
    /// Release URL the *remote target* fetches with `curl`/`wget`.
    pub url: String,
    /// Expected lowercase-hex SHA-256 of the downloaded artifact.
    pub sha256: String,
    /// Optional version label for the on-target cache key.
    pub version: Option<String>,
}

impl Default for ProvisionSource {
    fn default() -> Self {
        ProvisionSource::Auto { fallback: None }
    }
}

impl ProvisionSource {
    /// The download descriptor this source would use, if any: `Download` always
    /// carries one; `Auto` carries one only when a `fallback` was supplied.
    fn download(&self) -> Option<DownloadSpec<'_>> {
        match self {
            ProvisionSource::Download {
                url,
                sha256,
                version,
            } => Some(DownloadSpec {
                url,
                sha256,
                version: version.as_deref(),
            }),
            ProvisionSource::Auto {
                fallback: Some(d), ..
            } => Some(DownloadSpec {
                url: &d.url,
                sha256: &d.sha256,
                version: d.version.as_deref(),
            }),
            ProvisionSource::LocalUpload | ProvisionSource::Auto { fallback: None } => None,
        }
    }
}

/// A resolved download descriptor (URL + expected checksum + cache version).
struct DownloadSpec<'a> {
    url: &'a str,
    sha256: &'a str,
    version: Option<&'a str>,
}

/// Which provisioning path actually ran, returned by [`provision_daemon`] so
/// callers (and tests) can assert local-vs-download selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProvisionMethod {
    /// The local binary was SCP-uploaded (`deploy_daemon`).
    LocalUpload(DeployOutcome),
    /// The remote target downloaded the artifact from the release URL.
    Downloaded,
    /// The remote target reused a previously-downloaded, checksum-verified copy
    /// from its on-target cache; no re-download happened.
    DownloadCacheHit,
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
/// This is the [`deploy_daemon`] flow applied to the `agentharborfs-interpose-shim`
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

/// Build a POSIX one-liner that downloads `url` into the already-quoted remote
/// shell token `dest_token` (e.g. `"$cache"` or a single-quoted path), preferring
/// `curl` and falling back to `wget`, and failing loudly (`exit 127`) when
/// neither tool is present rather than leaving a silent empty file. `url` is
/// single-quoted for the remote shell.
///
/// Crate-internal so unit tests can assert the exact command we would run on the
/// target without a live SSH connection.
fn download_command_to_var(url: &str, dest_token: &str) -> String {
    let url_q = shell_quote(url);
    format!(
        "if command -v curl >/dev/null 2>&1; then \
           curl -fSL -o {dest} {url}; \
         elif command -v wget >/dev/null 2>&1; then \
           wget -O {dest} {url}; \
         else \
           echo 'no curl or wget on remote target' >&2; exit 127; \
         fi",
        dest = dest_token,
        url = url_q,
    )
}

/// On-target cache path for a downloaded artifact, keyed by `version` (when
/// known) and the expected `sha256`. Two sessions requesting the same
/// version+checksum resolve to the same cache file, so the second skips the
/// re-download.
///
/// The cache lives under a stable per-user dir (`$HOME/.cache/agent-harbor/...`)
/// rather than the per-session scratch dir, so it survives across sessions.
/// `name` is the artifact basename (e.g. `ah-remote-session-daemon`).
///
/// Returns a remote **shell word** (with `${XDG_CACHE_HOME:-$HOME/.cache}` left
/// unexpanded) suitable for assigning to a shell variable inside double quotes:
/// the only dynamic segment is that parameter expansion, and the literal
/// segments are sanitized to a space-free, metachar-free charset.
fn cache_remote_path(name: &str, version: Option<&str>, sha256: &str) -> String {
    // Short, filesystem-safe key. The checksum is already hex; the version is
    // sanitized to a conservative charset.
    let sanitize = |s: &str| -> String {
        s.chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '.' || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect::<String>()
    };
    let ver = version.map(sanitize).unwrap_or_else(|| "v".to_string());
    let name = sanitize(name);
    let sha = sanitize(sha256);
    format!("${{XDG_CACHE_HOME:-$HOME/.cache}}/agent-harbor/remote-bin/{name}-{ver}-{sha}")
}

/// Download `spec` **on the remote target** into `remote_path`, verifying its
/// SHA-256 before returning. Uses an on-target cache keyed by version+checksum:
/// a cached, checksum-valid copy is reused (no network) and copied into the
/// per-session scratch dir.
///
/// Steps, all over the [`RemoteExecutor`] so they run on the *target*:
///
/// 1. compute the cache path for this version+checksum;
/// 2. if a cached file is present **and** its checksum matches, copy it into
///    `remote_path` (cache hit — no download);
/// 3. otherwise `curl`/`wget` the URL into the cache path, verify its checksum
///    (a mismatch deletes the bad file and errors), then copy it into
///    `remote_path`;
/// 4. `chmod 0755` the scratch-dir copy.
///
/// Returns whether the artifact was freshly downloaded or served from cache.
pub async fn download_to_target(
    executor: &dyn RemoteExecutor,
    artifact_name: &str,
    url: &str,
    expected_sha256: &str,
    version: Option<&str>,
    remote_path: &str,
) -> Result<ProvisionMethod> {
    let expected = expected_sha256.to_ascii_lowercase();
    if expected.len() != 64 || !expected.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(ah_remote_exec::RemoteExecError::Other(anyhow::anyhow!(
            "download checksum for {url} is not a 64-char hex SHA-256: {expected_sha256:?}"
        )));
    }

    // The cache path is a remote shell word whose only dynamic part is the
    // `${XDG_CACHE_HOME:-$HOME/.cache}` parameter expansion; the rest is
    // sanitized (no spaces/metachars). We assign it to a `cache` shell variable
    // on the target and run the whole download/verify/copy as ONE script, so the
    // path is computed once on the remote and we avoid fragile nested quoting.
    let cache_word = cache_remote_path(artifact_name, version, &expected);
    let dl = download_command_to_var(url, "$cache");
    let dest_q = shell_quote(remote_path);

    // Phase 1: resolve the cache path, ensure its dir exists, decide cache-hit
    // vs download, download+verify on a miss, then copy into the scratch dest.
    // The final line printed on stdout is a status token the caller parses:
    //   HIT          — cached, checksum-valid; reused (no download)
    //   DOWNLOADED   — freshly downloaded and checksum-verified
    //   MISMATCH:<h> — downloaded artifact's checksum did not match (rejected)
    //   NODL         — no curl/wget available
    //   DLFAIL:<n>   — the downloader exited non-zero
    // Wrapped in a subshell so `set -u` (and the local vars) never leak into the
    // caller's login shell — a leaked `set -u` trips `/etc/bash_logout` on exit.
    let script = format!(
        "( set -u; \
         cache=\"{cache}\"; \
         mkdir -p \"$(dirname \"$cache\")\" || exit 10; \
         expected={expected}; \
         have=''; \
         if [ -f \"$cache\" ]; then have=$(sha256sum \"$cache\" 2>/dev/null | cut -d' ' -f1); fi; \
         if [ \"$have\" = \"$expected\" ]; then \
           status=HIT; \
         else \
           rm -f \"$cache\"; \
           {download}; \
           dl=$?; \
           if [ \"$dl\" = 127 ]; then echo NODL; exit 0; fi; \
           if [ \"$dl\" != 0 ]; then echo \"DLFAIL:$dl\"; exit 0; fi; \
           got=$(sha256sum \"$cache\" 2>/dev/null | cut -d' ' -f1); \
           if [ \"$got\" != \"$expected\" ]; then rm -f \"$cache\"; echo \"MISMATCH:$got\"; exit 0; fi; \
           status=DOWNLOADED; \
         fi; \
         cp -f \"$cache\" {dest} || exit 12; \
         chmod 0755 {dest} || exit 13; \
         final=$(sha256sum {dest} 2>/dev/null | cut -d' ' -f1); \
         if [ \"$final\" != \"$expected\" ]; then echo \"COPYBAD:$final\"; exit 0; fi; \
         echo \"$status\" )",
        cache = cache_word,
        expected = expected,
        download = dl,
        dest = dest_q,
    );

    let out = executor.exec(&script, Duration::from_secs(300)).await?;
    if !out.is_success() {
        return Err(ah_remote_exec::RemoteExecError::Other(anyhow::anyhow!(
            "remote provisioning script for {url} failed (exit {}): {}",
            out.exit_code,
            out.stderr.trim()
        )));
    }
    let status = out.stdout_trimmed().lines().last().unwrap_or("").trim().to_string();
    match status.as_str() {
        "HIT" => {
            info!(url, sha256 = %expected, "remote artifact cached and checksum-valid; reused");
            Ok(ProvisionMethod::DownloadCacheHit)
        }
        "DOWNLOADED" => {
            info!(url, sha256 = %expected, "remote download checksum verified");
            Ok(ProvisionMethod::Downloaded)
        }
        "NODL" => Err(ah_remote_exec::RemoteExecError::Other(anyhow::anyhow!(
            "remote target has neither curl nor wget; cannot download {url}"
        ))),
        s if s.starts_with("MISMATCH:") => {
            let got = s.strip_prefix("MISMATCH:").unwrap_or("");
            Err(ah_remote_exec::RemoteExecError::Other(anyhow::anyhow!(
                "checksum mismatch for downloaded {url}: expected {expected}, got {got}"
            )))
        }
        s if s.starts_with("DLFAIL:") => {
            Err(ah_remote_exec::RemoteExecError::Other(anyhow::anyhow!(
                "remote download of {url} failed (downloader exit {}): {}",
                s.strip_prefix("DLFAIL:").unwrap_or(""),
                out.stderr.trim()
            )))
        }
        s if s.starts_with("COPYBAD:") => {
            Err(ah_remote_exec::RemoteExecError::Other(anyhow::anyhow!(
                "downloaded artifact at {remote_path} failed its post-copy checksum check: \
                 expected {expected}, got {}",
                s.strip_prefix("COPYBAD:").unwrap_or("")
            )))
        }
        other => Err(ah_remote_exec::RemoteExecError::Other(anyhow::anyhow!(
            "unexpected remote provisioning status {other:?} for {url} (stderr: {})",
            out.stderr.trim()
        ))),
    }
}

/// Provision the daemon (or shim) artifact into `remote_path` according to
/// `source`, returning which path actually ran (SSH-Remote-Sessions §1.3, §4.3).
///
/// Selection policy:
///
/// * [`ProvisionSource::LocalUpload`] — SCP the `local_binary` (errors if it is
///   `None`).
/// * [`ProvisionSource::Download`] — download on the target, checksum-verified,
///   ignoring `local_binary`.
/// * [`ProvisionSource::Auto`] — prefer the `local_binary` (SCP) when it exists
///   on disk; otherwise fall back to the download descriptor. With no usable
///   local binary **and** no download descriptor, this is a hard error.
///
/// `artifact_name` is the basename used for the on-target download cache key.
pub async fn provision_daemon(
    executor: &dyn RemoteExecutor,
    artifact_name: &str,
    local_binary: Option<&Path>,
    source: &ProvisionSource,
    remote_path: &str,
) -> Result<ProvisionMethod> {
    let local_usable = local_binary.filter(|p| p.exists());

    match source {
        ProvisionSource::LocalUpload => {
            let local = local_binary.ok_or_else(|| {
                ah_remote_exec::RemoteExecError::Other(anyhow::anyhow!(
                    "ProvisionSource::LocalUpload requires a local binary path but none was given"
                ))
            })?;
            let outcome = deploy_daemon(executor, local, remote_path).await?;
            Ok(ProvisionMethod::LocalUpload(outcome))
        }
        ProvisionSource::Download { .. } => {
            let spec = source.download().expect("Download carries a descriptor");
            download_to_target(
                executor,
                artifact_name,
                spec.url,
                spec.sha256,
                spec.version,
                remote_path,
            )
            .await
        }
        ProvisionSource::Auto { .. } => {
            if let Some(local) = local_usable {
                debug!(
                    local = %local.display(),
                    "Auto provisioning: local binary present, uploading via SCP"
                );
                let outcome = deploy_daemon(executor, local, remote_path).await?;
                Ok(ProvisionMethod::LocalUpload(outcome))
            } else if let Some(spec) = source.download() {
                debug!(
                    url = spec.url,
                    "Auto provisioning: no usable local binary, falling back to download"
                );
                download_to_target(
                    executor,
                    artifact_name,
                    spec.url,
                    spec.sha256,
                    spec.version,
                    remote_path,
                )
                .await
            } else {
                Err(ah_remote_exec::RemoteExecError::Other(anyhow::anyhow!(
                    "Auto provisioning has no local binary for the remote OS/arch and \
                     no download URL configured; cannot provision {artifact_name}"
                )))
            }
        }
    }
}

/// The expected SHA-256 a `Download` (or `Auto`-with-fallback) source pins, if
/// any. Used for checksum-pinned provenance when the artifact was downloaded
/// rather than uploaded (the local file is then absent so we cannot re-hash it).
pub fn provisioned_sha256(source: &ProvisionSource) -> Option<String> {
    source.download().map(|d| d.sha256.to_ascii_lowercase())
}

/// The provisioning source used for the interpose shim, given the daemon's
/// `source`.
///
/// The daemon's download descriptor pins the *daemon* artifact's URL+checksum,
/// which cannot be reused verbatim for the shim. The shim therefore stays on the
/// local-upload path (`Auto { fallback: None }`): the local shim is the
/// ABI-compatible artifact the agent already preloads, and a per-artifact shim
/// checksum is not threaded through here yet. When the daemon is downloaded
/// because the local host lacks a matching binary, the shim is likewise absent
/// and provisioning surfaces a clear error rather than silently launching the
/// daemon without FS interpose. Per-artifact shim-by-download lands with release
/// manifests that pin a separate shim checksum.
pub fn shim_provision_source(_daemon_source: &ProvisionSource) -> ProvisionSource {
    ProvisionSource::Auto { fallback: None }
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

    /// The on-target download one-liner prefers curl, falls back to wget, and
    /// fails loudly when neither tool is present — with both URL and dest quoted.
    ///
    /// @tag ah-remote-session ssh-remote-sessions m11 provision download
    /// @spec specs/Public/SSH-Remote-Sessions.md
    #[test]
    fn download_command_prefers_curl_then_wget() {
        let cmd = download_command_to_var("http://h/x", "\"$cache\"");
        assert!(cmd.contains("command -v curl"), "probes for curl");
        assert!(cmd.contains("curl -fSL -o \"$cache\" 'http://h/x'"));
        assert!(cmd.contains("command -v wget"), "falls back to wget");
        assert!(cmd.contains("wget -O \"$cache\" 'http://h/x'"));
        assert!(cmd.contains("exit 127"), "errors when neither tool exists");
    }

    /// The on-target cache path keys on the artifact name, version, and checksum,
    /// under the stable XDG cache dir so it survives across sessions.
    ///
    /// @tag ah-remote-session ssh-remote-sessions m11 provision cache
    /// @spec specs/Public/SSH-Remote-Sessions.md
    #[test]
    fn cache_path_keys_on_version_and_checksum() {
        let p = cache_remote_path("ah-remote-session-daemon", Some("1.2.3"), "abc123");
        assert!(
            p.contains("${XDG_CACHE_HOME:-$HOME/.cache}"),
            "uses the stable cache dir"
        );
        assert!(p.contains("agent-harbor/remote-bin"));
        assert!(p.ends_with("ah-remote-session-daemon-1.2.3-abc123"));

        // A different version or checksum yields a different cache file.
        let other_ver = cache_remote_path("ah-remote-session-daemon", Some("1.2.4"), "abc123");
        let other_sum = cache_remote_path("ah-remote-session-daemon", Some("1.2.3"), "def456");
        assert_ne!(p, other_ver);
        assert_ne!(p, other_sum);

        // Unsafe version characters are sanitized to `_` (no shell metachars
        // leak into the cache filename component).
        let weird = cache_remote_path("d", Some("a/b;rm -rf"), "00");
        assert!(weird.ends_with("d-a_b_rm_-rf-00"), "sanitized: {weird}");
        assert!(!weird.contains(';'), "shell metachars sanitized: {weird}");
    }

    /// `provisioned_sha256` returns the pinned checksum for download sources and
    /// `None` for upload sources.
    ///
    /// @tag ah-remote-session ssh-remote-sessions m11 provision
    /// @spec specs/Public/SSH-Remote-Sessions.md
    #[test]
    fn provisioned_sha256_reflects_source() {
        assert_eq!(provisioned_sha256(&ProvisionSource::LocalUpload), None);
        assert_eq!(
            provisioned_sha256(&ProvisionSource::Auto { fallback: None }),
            None
        );
        let d = ProvisionSource::Download {
            url: "http://h/x".into(),
            sha256: "ABCDEF".into(),
            version: None,
        };
        assert_eq!(provisioned_sha256(&d).as_deref(), Some("abcdef"));
        let a = ProvisionSource::Auto {
            fallback: Some(DownloadDescriptor {
                url: "http://h/x".into(),
                sha256: "AbCd".into(),
                version: Some("1".into()),
            }),
        };
        assert_eq!(provisioned_sha256(&a).as_deref(), Some("abcd"));
    }

    /// The default `ProvisionSource` is `Auto` with no download fallback (the
    /// historical SCP-only behavior).
    ///
    /// @tag ah-remote-session ssh-remote-sessions m11 provision
    /// @spec specs/Public/SSH-Remote-Sessions.md
    #[test]
    fn default_provision_source_is_auto_no_fallback() {
        assert_eq!(
            ProvisionSource::default(),
            ProvisionSource::Auto { fallback: None }
        );
    }
}
