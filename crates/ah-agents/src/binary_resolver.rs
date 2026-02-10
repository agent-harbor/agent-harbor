// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Helpers for resolving agent CLI binaries.
//!
//! Agent Harbor commonly runs inside a Nix dev shell, but developers may also have
//! user-local installs (e.g. `~/.local/bin`). This module provides a consistent way
//! to pick the intended binary without relying solely on PATH ordering.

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

    #[test]
    fn uses_env_override_and_expands_tilde() {
        let (mut log, log_path) = create_test_log("uses_env_override_and_expands_tilde");

        let home = TempDir::new().expect("temp home");
        let _home_guard = EnvVarGuard::set_home(home.path());

        let _override_guard = EnvVarGuard::set("AH_CODEX_BINARY", "~/bin/codex-custom");

        let resolved = resolve_preferred_binary("codex", "AH_CODEX_BINARY");
        writeln!(log, "Resolved: {:?}", resolved).ok();

        let expected = home.path().join("bin").join("codex-custom").to_string_lossy().to_string();
        assert_eq!(
            resolved.path,
            expected,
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
    fn prefers_user_home_bin_over_path_order() {
        let (mut log, log_path) = create_test_log("prefers_user_home_bin_over_path_order");

        let home = TempDir::new().expect("temp home");
        let _home_guard = EnvVarGuard::set_home(home.path());
        let _override_guard = EnvVarGuard::remove("AH_CODEX_BINARY");

        let local_codex = home.path().join(".local").join("bin").join("codex");
        write_executable(&local_codex);

        let path_dir = TempDir::new().expect("temp path dir");
        let path_codex = path_dir.path().join("codex");
        write_executable(&path_codex);

        let joined = std::env::join_paths([path_dir.path()]).expect("join PATH");
        let _path_guard = EnvVarGuard::set("PATH", joined);

        let resolved = resolve_preferred_binary("codex", "AH_CODEX_BINARY");
        writeln!(log, "Resolved: {:?}", resolved).ok();

        assert_eq!(
            resolved.path,
            local_codex.to_string_lossy().to_string(),
            "expected ~/.local/bin preference; log: {}",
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
