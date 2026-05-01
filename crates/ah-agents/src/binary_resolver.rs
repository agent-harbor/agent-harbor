// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Helpers for resolving agent CLI binaries.
//!
//! Agent Harbor commonly runs inside a Nix dev shell, but developers may also have
//! user-local installs (e.g. `~/.local/bin`). This module provides a consistent way
//! to pick the intended binary without relying solely on PATH ordering.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ResolvedBinarySource {
    /// Explicitly provided via an environment variable override.
    EnvOverride,
    /// Resolved via a user-home preferred location (e.g. `~/.local/bin`).
    UserPreferred,
    /// Resolved via PATH lookup.
    Path,
    /// Fallback to the raw binary name (PATH lookup at spawn time).
    Fallback,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ResolvedBinary {
    pub(crate) path: String,
    pub(crate) source: ResolvedBinarySource,
}

pub(crate) fn resolve_preferred_binary(
    binary_name: &str,
    override_env_var: &str,
) -> ResolvedBinary {
    // 1. Explicit environment variable override takes highest priority.
    if let Some(value) = std::env::var_os(override_env_var) {
        let value = value.to_string_lossy();
        let trimmed = value.trim();
        if !trimmed.is_empty() {
            let expanded = expand_tilde(trimmed);
            return ResolvedBinary {
                path: expanded.to_string_lossy().to_string(),
                source: ResolvedBinarySource::EnvOverride,
            };
        }
    }

    // 2. Check user-preferred directories FIRST (e.g., ~/.local/bin, ~/.cargo/bin).
    //    This ensures locally-installed binaries are preferred over Nix devshell
    //    versions even when the Nix binary is on PATH.
    if let Some(home) = ah_core::resolve_real_user_home() {
        for candidate_dir in preferred_user_bin_dirs(&home) {
            let candidate = candidate_dir.join(binary_name);
            if is_executable_candidate(&candidate) {
                return ResolvedBinary {
                    path: candidate.to_string_lossy().to_string(),
                    source: ResolvedBinarySource::UserPreferred,
                };
            }

            // Best-effort Windows support: allow `.exe` suffix in preferred dirs.
            #[cfg(windows)]
            {
                let candidate_exe = candidate.with_extension("exe");
                if is_executable_candidate(&candidate_exe) {
                    return ResolvedBinary {
                        path: candidate_exe.to_string_lossy().to_string(),
                        source: ResolvedBinarySource::UserPreferred,
                    };
                }
            }
        }
    }

    // 3. For Codex specifically, do version-aware PATH resolution to pick the
    //    highest version available (preferring non-Nix binaries when available).
    if binary_name.eq_ignore_ascii_case("codex") {
        if let Some(path) = resolve_latest_codex_on_path(binary_name) {
            return ResolvedBinary {
                path,
                source: ResolvedBinarySource::Path,
            };
        }
    }

    // 4. Fall back to standard PATH lookup.
    let binary_path =
        which::which(binary_name).ok().and_then(|p| p.to_str().map(|s| s.to_string()));
    if let Some(path) = binary_path {
        return ResolvedBinary {
            path,
            source: ResolvedBinarySource::Path,
        };
    }

    ResolvedBinary {
        path: binary_name.to_string(),
        source: ResolvedBinarySource::Fallback,
    }
}

fn resolve_latest_codex_on_path(binary_name: &str) -> Option<String> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    let mut seen: HashSet<PathBuf> = HashSet::new();

    for candidate in which::which_all(binary_name).ok()? {
        if seen.insert(candidate.clone()) {
            candidates.push(candidate);
        }
    }

    if candidates.is_empty() {
        return None;
    }

    if candidates.len() == 1 {
        return Some(candidates[0].to_string_lossy().to_string());
    }

    // Prefer locally-installed binaries (non-Nix) over Nix devshell binaries when available.
    // This allows developers to use their own installed versions (e.g., from npm/homebrew)
    // rather than being forced to use the potentially older Nix-pinned version.
    // The AH_CODEX_BINARY env var can still be used for explicit overrides.
    if let Some(best_local_idx) = select_best_version_index(&candidates, |p| !is_nix_store_path(p))
    {
        return Some(candidates[best_local_idx].to_string_lossy().to_string());
    }
    if let Some(first_local_idx) = first_matching_index(&candidates, |p| !is_nix_store_path(p)) {
        return Some(candidates[first_local_idx].to_string_lossy().to_string());
    }

    // Among Nix-store candidates, prefer the Agent Harbor pinned build
    // (path contains the `-ah` suffix on the package name) over generic
    // nixpkgs builds. The AH-pinned codex is the version the rest of the
    // stack (e.g. llm-api-proxy) is tested against, so picking a newer
    // Nix-profile codex from elsewhere on PATH would silently break
    // protocol compatibility. The AH_CODEX_BINARY env var still wins.
    if let Some(idx) = first_matching_index(&candidates, is_ah_pinned_nix_path) {
        return Some(candidates[idx].to_string_lossy().to_string());
    }

    // Otherwise use the first PATH entry (matching `which` semantics).
    // The previous behaviour of "highest version among all Nix candidates"
    // overrode the user's PATH ordering and broke pinned dev-shell setups.
    Some(candidates[0].to_string_lossy().to_string())
}

fn is_ah_pinned_nix_path(path: &Path) -> bool {
    // Profile entries (e.g. `~/.nix-profile/bin/codex`) are symlinks into
    // /nix/store; resolve them so we can inspect the package name segment.
    let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let s = resolved.to_string_lossy();
    // Match the Nix store package name segment (e.g. ".../nix/store/HASH-codex-rs-0.118.0-ah/bin/codex").
    s.contains("/nix/store/") && s.contains("-ah/")
}

fn is_nix_store_path(path: &Path) -> bool {
    // Resolve symlinks so we don't classify nix-profile entries as non-Nix.
    let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    resolved.to_string_lossy().contains("/nix/store/")
}

fn first_matching_index<F>(candidates: &[PathBuf], mut predicate: F) -> Option<usize>
where
    F: FnMut(&Path) -> bool,
{
    candidates.iter().position(|candidate| predicate(candidate))
}

fn select_best_version_index<F>(candidates: &[PathBuf], mut predicate: F) -> Option<usize>
where
    F: FnMut(&Path) -> bool,
{
    let mut best: Option<((u64, u64, u64), usize)> = None;

    for (index, candidate) in candidates.iter().enumerate() {
        if !predicate(candidate) {
            continue;
        }

        let Some(version) = read_semver_triplet(candidate) else {
            continue;
        };

        let should_replace = match best {
            None => true,
            Some((best_version, best_index)) => {
                version > best_version || (version == best_version && index < best_index)
            }
        };
        if should_replace {
            best = Some((version, index));
        }
    }

    best.map(|(_, index)| index)
}

fn read_semver_triplet(binary_path: &Path) -> Option<(u64, u64, u64)> {
    let output = std::process::Command::new(binary_path).arg("--version").output().ok()?;

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let version_output = if !stdout.trim().is_empty() {
        stdout.as_ref()
    } else {
        stderr.as_ref()
    };

    let version_regex = regex::Regex::new(r"(\d+)\.(\d+)\.(\d+)").ok()?;
    let captures = version_regex.captures(version_output)?;

    let major = captures.get(1)?.as_str().parse().ok()?;
    let minor = captures.get(2)?.as_str().parse().ok()?;
    let patch = captures.get(3)?.as_str().parse().ok()?;

    Some((major, minor, patch))
}

fn preferred_user_bin_dirs(home: &Path) -> Vec<PathBuf> {
    // Ordered by typical install precedence.
    vec![
        home.join(".local").join("bin"),
        home.join(".cargo").join("bin"),
        // npm global prefix (when configured to be user-local)
        home.join(".npm-global").join("bin"),
        // pnpm global bin directory
        home.join(".local").join("share").join("pnpm"),
        home.join("bin"),
    ]
}

fn expand_tilde(value: &str) -> PathBuf {
    if value == "~" {
        if let Some(home) = ah_core::resolve_real_user_home() {
            return home;
        }
    }

    if let Some(stripped) = value.strip_prefix("~/") {
        if let Some(home) = ah_core::resolve_real_user_home() {
            return home.join(stripped);
        }
    }

    PathBuf::from(value)
}

fn is_executable_candidate(path: &Path) -> bool {
    if !path.exists() || !path.is_file() {
        return false;
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = std::fs::metadata(path) {
            // Any execute bit set.
            return meta.permissions().mode() & 0o111 != 0;
        }
        false
    }

    #[cfg(not(unix))]
    {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::EnvVarGuard;
    use serial_test::serial;
    use std::io::Write;
    use std::time::SystemTime;
    use tempfile::TempDir;

    fn create_test_log(test_name: &str) -> (std::fs::File, PathBuf) {
        let mut dir = std::env::temp_dir();
        dir.push("ah_agents_test_logs");
        std::fs::create_dir_all(&dir).expect("create log directory");

        let timestamp =
            SystemTime::now().duration_since(std::time::UNIX_EPOCH).expect("valid time");
        let file_name = format!(
            "{}_{}_{}.log",
            test_name,
            std::process::id(),
            timestamp.as_nanos()
        );
        dir.push(file_name);
        let file = std::fs::File::create(&dir).expect("create log file");
        (file, dir)
    }

    fn format_log_hint(log_path: &Path, log: &mut std::fs::File) -> String {
        let _ = log.flush();
        let size = std::fs::metadata(log_path).map(|m| m.len()).unwrap_or(0);
        format!("{} ({} bytes)", log_path.display(), size)
    }

    #[cfg(unix)]
    fn write_executable(path: &Path) {
        use std::os::unix::fs::PermissionsExt;

        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("create parent dir");
        }
        std::fs::write(path, "#!/bin/sh\nexit 0\n").expect("write stub");
        let mut perms = std::fs::metadata(path).expect("stat").permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(path, perms).expect("chmod");
    }

    #[cfg(unix)]
    fn write_codex_executable(path: &Path, version: &str) {
        use std::os::unix::fs::PermissionsExt;

        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("create parent dir");
        }

        let script = format!(
            "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then\n  echo \"codex-cli {}\"\n  exit 0\nfi\nexit 0\n",
            version
        );
        std::fs::write(path, script).expect("write codex stub");
        let mut perms = std::fs::metadata(path).expect("stat").permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(path, perms).expect("chmod");
    }

    #[test]
    #[serial]
    fn uses_env_override_and_expands_tilde() {
        let (mut log, log_path) = create_test_log("uses_env_override_and_expands_tilde");

        let home = TempDir::new().expect("temp home");
        let _home_guard = EnvVarGuard::set_home(home.path());

        let _override_guard = EnvVarGuard::set("AH_CODEX_BINARY", "~/bin/codex-custom");

        let resolved = resolve_preferred_binary("codex", "AH_CODEX_BINARY");
        writeln!(log, "Resolved: {:?}", resolved).ok();

        let expected = home.path().join("bin").join("codex-custom");
        assert_eq!(
            std::path::Path::new(&resolved.path),
            expected.as_path(),
            "expected tilde expansion; log: {}",
            format_log_hint(&log_path, &mut log)
        );
        assert_eq!(
            resolved.source,
            ResolvedBinarySource::EnvOverride,
            "expected EnvOverride source; log: {}",
            format_log_hint(&log_path, &mut log)
        );
    }

    #[cfg(unix)]
    #[test]
    #[serial]
    fn codex_prefers_highest_version_on_path() {
        let (mut log, log_path) = create_test_log("codex_prefers_highest_version_on_path");

        let home = TempDir::new().expect("temp home");
        let _home_guard = EnvVarGuard::set_home(home.path());
        let _override_guard = EnvVarGuard::remove("AH_CODEX_BINARY");
        let _nix_guard = EnvVarGuard::remove("IN_NIX_SHELL");

        let old_dir = TempDir::new().expect("old path dir");
        let old_codex = old_dir.path().join("codex");
        write_codex_executable(&old_codex, "0.64.0");

        let new_dir = TempDir::new().expect("new path dir");
        let new_codex = new_dir.path().join("codex");
        write_codex_executable(&new_codex, "0.98.0");

        // Intentionally put the older Codex first in PATH to verify version-based
        // selection rather than first-hit ordering.
        let joined = std::env::join_paths([old_dir.path(), new_dir.path()]).expect("join PATH");
        let _path_guard = EnvVarGuard::set("PATH", joined);

        let resolved = resolve_preferred_binary("codex", "AH_CODEX_BINARY");
        writeln!(log, "Resolved: {:?}", resolved).ok();

        assert_eq!(
            resolved.path,
            new_codex.to_string_lossy().to_string(),
            "expected highest Codex version on PATH; log: {}",
            format_log_hint(&log_path, &mut log)
        );
        assert_eq!(
            resolved.source,
            ResolvedBinarySource::Path,
            "expected Path source; log: {}",
            format_log_hint(&log_path, &mut log)
        );
    }

    #[cfg(unix)]
    #[test]
    #[serial]
    fn codex_prefers_user_local_bin_over_nix_store() {
        let (mut log, log_path) = create_test_log("codex_prefers_user_local_bin_over_nix_store");

        let home = TempDir::new().expect("temp home");
        let _home_guard = EnvVarGuard::set_home(home.path());
        let _override_guard = EnvVarGuard::remove("AH_CODEX_BINARY");
        // Even inside a nix shell, local installs should be preferred.
        let _nix_guard = EnvVarGuard::set("IN_NIX_SHELL", "1");

        // Put a codex in the user-preferred directory (~/.local/bin)
        let local_bin = home.path().join(".local").join("bin");
        let local_codex = local_bin.join("codex");
        write_codex_executable(&local_codex, "0.98.0");

        let nix_root = TempDir::new().expect("nix path root");
        let nix_bin = nix_root.path().join("nix").join("store").join("codex-rs").join("bin");
        let nix_codex = nix_bin.join("codex");
        write_codex_executable(&nix_codex, "0.64.0");

        // Only nix Codex is on PATH; local install is in user-preferred dir.
        let joined = std::env::join_paths([&nix_bin]).expect("join PATH");
        let _path_guard = EnvVarGuard::set("PATH", joined);

        let resolved = resolve_preferred_binary("codex", "AH_CODEX_BINARY");
        writeln!(log, "Resolved: {:?}", resolved).ok();

        assert_eq!(
            resolved.path,
            local_codex.to_string_lossy().to_string(),
            "expected user-local Codex over nix-store; log: {}",
            format_log_hint(&log_path, &mut log)
        );
        assert_eq!(
            resolved.source,
            ResolvedBinarySource::UserPreferred,
            "expected UserPreferred source; log: {}",
            format_log_hint(&log_path, &mut log)
        );
    }

    #[cfg(unix)]
    #[test]
    #[serial]
    fn codex_falls_back_to_nix_store_when_no_local_install() {
        let (mut log, log_path) =
            create_test_log("codex_falls_back_to_nix_store_when_no_local_install");

        let home = TempDir::new().expect("temp home");
        let _home_guard = EnvVarGuard::set_home(home.path());
        let _override_guard = EnvVarGuard::remove("AH_CODEX_BINARY");
        let _nix_guard = EnvVarGuard::set("IN_NIX_SHELL", "1");

        // Only provide a nix-store Codex (no local install).
        let nix_root = TempDir::new().expect("nix path root");
        let nix_bin = nix_root.path().join("nix").join("store").join("codex-rs").join("bin");
        let nix_codex = nix_bin.join("codex");
        write_codex_executable(&nix_codex, "0.64.0");

        let joined = std::env::join_paths([&nix_bin]).expect("join PATH");
        let _path_guard = EnvVarGuard::set("PATH", joined);

        let resolved = resolve_preferred_binary("codex", "AH_CODEX_BINARY");
        writeln!(log, "Resolved: {:?}", resolved).ok();

        assert_eq!(
            resolved.path,
            nix_codex.to_string_lossy().to_string(),
            "expected Nix-store Codex when no local install; log: {}",
            format_log_hint(&log_path, &mut log)
        );
        assert_eq!(
            resolved.source,
            ResolvedBinarySource::Path,
            "expected Path source; log: {}",
            format_log_hint(&log_path, &mut log)
        );
    }

    #[cfg(unix)]
    #[test]
    #[serial]
    fn falls_back_to_path_when_no_user_candidate() {
        let (mut log, log_path) = create_test_log("falls_back_to_path_when_no_user_candidate");

        let home = TempDir::new().expect("temp home");
        let _home_guard = EnvVarGuard::set_home(home.path());
        let _override_guard = EnvVarGuard::remove("AH_CODEX_BINARY");

        let path_dir = TempDir::new().expect("temp path dir");
        let path_codex = path_dir.path().join("codex");
        write_executable(&path_codex);

        let joined = std::env::join_paths([path_dir.path()]).expect("join PATH");
        let _path_guard = EnvVarGuard::set("PATH", joined);

        let resolved = resolve_preferred_binary("codex", "AH_CODEX_BINARY");
        writeln!(log, "Resolved: {:?}", resolved).ok();

        assert_eq!(
            resolved.path,
            path_codex.to_string_lossy().to_string(),
            "expected PATH-based resolution; log: {}",
            format_log_hint(&log_path, &mut log)
        );
        assert_eq!(
            resolved.source,
            ResolvedBinarySource::Path,
            "expected Path source; log: {}",
            format_log_hint(&log_path, &mut log)
        );
    }
}
