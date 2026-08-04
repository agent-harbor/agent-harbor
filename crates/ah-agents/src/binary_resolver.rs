// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Helpers for resolving agent CLI binaries.
//!
//! Agent Harbor commonly runs inside a Nix dev shell, but developers may also have
//! user-local installs (e.g. `~/.local/bin`). This module provides a consistent way
//! to pick the intended binary without relying solely on PATH ordering.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use tokio::process::Command;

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

/// Build the `Command` that launches a resolved agent CLI, node-wrapping npm
/// JavaScript entry points.
///
/// EVERY agent in this crate must spawn (and version-probe) its CLI through
/// this helper instead of `Command::new(&self.binary_path)`, because several
/// agent CLIs ship ONLY as npm packages — gemini (`@google/gemini-cli`), qwen
/// (`@qwen-code/qwen-code`), copilot (`@github/copilot`), and claude-code when
/// installed via `npm i -g` — and an npm package has no native executable on
/// Windows. All npm links there are launcher shims under `node_modules/.bin/`:
/// an extension-less `#!/bin/sh` script plus `.cmd` / `.ps1` wrappers.
///
/// Spawning the `.cmd` wrapper is NOT a viable substitute. Rust's fix for
/// CVE-2024-24576 ("BatBadBut") routes `.bat`/`.cmd` programs through
/// `cmd.exe` with strict quoting, and rejects any argument containing CR or LF
/// with `InvalidInput("batch file arguments are invalid")`. Agent prompts
/// routinely contain newlines, so every such launch fails at spawn time with
/// `Failed to spawn agent process: batch file arguments are invalid`.
/// See https://blog.rust-lang.org/2024/04/09/cve-2024-24576.html.
///
/// We therefore run `node <js-entry>` — exactly what the shim itself execs —
/// which has no argument restrictions. Non-npm paths are returned untouched, so
/// native agents (codex, goose, opencode, grok, cursor) are unaffected.
pub(crate) fn agent_command(binary_path: &str) -> Command {
    match node_wrap_target(Path::new(binary_path)) {
        Some(js_entry) => {
            let mut cmd = Command::new("node");
            cmd.arg(js_entry);
            cmd
        }
        None => Command::new(binary_path),
    }
}

/// The JavaScript entry `node` should run for `binary_path`, or `None` when the
/// path is a normal native executable that must be spawned directly.
///
/// Recognizes two shapes:
///
/// 1. The JS entry itself (`.js` / `.mjs` / `.cjs`) — what the version matrix
///    pins through `AH_<TOOL>_BINARY`, and what a user gets by pointing the
///    override at `node_modules/<pkg>/<bin>` directly.
/// 2. An npm launcher shim under a `node_modules/.bin/` directory — what
///    `which::which` resolves to on a machine with an npm-installed agent. The
///    shim (`.cmd`, `.ps1`, or the extension-less `sh` script) always names its
///    JS target as a quoted path relative to the shim's own directory
///    (`"%dp0%\..\<pkg>\<entry>.js"` / `"$basedir/../<pkg>/<entry>.js"`), so we
///    read it back out and verify the file exists before trusting it.
///
/// Anything we cannot positively resolve falls through to `None`, i.e. the
/// previous behaviour of spawning the path as-is — never a hard failure.
fn node_wrap_target(binary_path: &Path) -> Option<PathBuf> {
    let extension = binary_path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();

    if matches!(extension.as_str(), "js" | "mjs" | "cjs") {
        return binary_path.is_file().then(|| binary_path.to_path_buf());
    }

    // Only shims npm itself generated live in a `node_modules/.bin` directory;
    // requiring that ancestry keeps us from parsing unrelated batch files.
    let shim_dir = binary_path.parent()?;
    if shim_dir.file_name()? != ".bin"
        || shim_dir.parent()?.file_name()? != std::ffi::OsStr::new("node_modules")
    {
        return None;
    }
    if !matches!(extension.as_str(), "cmd" | "bat" | "ps1" | "") {
        return None;
    }

    let shim = std::fs::read_to_string(binary_path).ok()?;
    js_target_in_npm_shim(&shim, shim_dir)
}

/// Extract the JS entry an npm launcher shim execs, resolved against the shim's
/// own directory. Returns `None` unless the resolved file actually exists, so a
/// shim shape we do not understand degrades to "spawn the path as-is".
fn js_target_in_npm_shim(shim: &str, shim_dir: &Path) -> Option<PathBuf> {
    for quoted in shim.split('"').skip(1).step_by(2) {
        let lowered = quoted.to_ascii_lowercase();
        if !(lowered.ends_with(".js") || lowered.ends_with(".mjs") || lowered.ends_with(".cjs")) {
            continue;
        }
        // Both shim flavours anchor the entry at the shim's own directory:
        // cmd.exe expands `%dp0%` to it (with a trailing separator), the `sh`
        // shim assigns it to `$basedir`.
        let relative = quoted
            .trim_start_matches("%dp0%")
            .trim_start_matches("$basedir")
            .trim_start_matches(['\\', '/']);
        if relative.is_empty() {
            continue;
        }
        let candidate = shim_dir.join(relative.replace('\\', "/"));
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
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


    /// Build a throwaway npm install layout: the package's real JS entry plus
    /// the launcher shims npm links into `node_modules/.bin/`. Mirrors the
    /// gemini / qwen / copilot install layouts the version matrix pins.
    fn write_npm_install(root: &Path, tool: &str, package: &str, entry: &str) -> PathBuf {
        let pkg_dir = package.split('/').fold(root.join("node_modules"), |acc, p| acc.join(p));
        std::fs::create_dir_all(&pkg_dir).expect("create package dir");
        let js_entry = pkg_dir.join(entry);
        std::fs::write(&js_entry, "#!/usr/bin/env node\n").expect("write js entry");

        let bin_dir = root.join("node_modules").join(".bin");
        std::fs::create_dir_all(&bin_dir).expect("create .bin");
        // The exec lines npm's `cmd-shim` emits, verbatim.
        let cmd_shim = format!(
            r#"@ECHO off
GOTO start
:find_dp0
SET dp0=%~dp0
EXIT /b
:start
SETLOCAL
CALL :find_dp0

endLocal & goto #_undefined_# 2>NUL || title %COMSPEC% & "%_prog%"  "%dp0%\..\{pkg}\{entry}" %*
"#,
            pkg = package.replace('/', "\\"),
        );
        std::fs::write(bin_dir.join(format!("{tool}.cmd")), cmd_shim).expect("write cmd shim");
        let sh_shim = format!(
            r#"#!/bin/sh
basedir=$(dirname "$0")
exec node  "$basedir/../{package}/{entry}" "$@"
"#
        );
        std::fs::write(bin_dir.join(tool), sh_shim).expect("write sh shim");
        js_entry
    }

    /// A `.js` entry (what the version matrix pins through `AH_<TOOL>_BINARY`)
    /// must be node-wrapped rather than spawned directly — nothing can exec a
    /// bare `.js`.
    #[test]
    fn node_wraps_a_javascript_entry_point() {
        let dir = TempDir::new().expect("tempdir");
        let js_entry =
            write_npm_install(dir.path(), "qwen", "@qwen-code/qwen-code", "cli-entry.js");

        let resolved = node_wrap_target(&js_entry).expect("js entry must node-wrap");
        assert_eq!(resolved, js_entry);
    }

    /// REGRESSION: an npm launcher shim — what `which::which("qwen")` resolves
    /// to on Windows — must resolve to the package's JS entry. Spawning the
    /// `.cmd` instead makes every prompt containing a newline die at spawn with
    /// `InvalidInput("batch file arguments are invalid")` (Rust's
    /// CVE-2024-24576 mitigation), which is exactly how the per-version qwen /
    /// gemini / copilot agreement cells failed.
    #[test]
    fn node_wraps_npm_launcher_shims() {
        let dir = TempDir::new().expect("tempdir");
        let js_entry =
            write_npm_install(dir.path(), "qwen", "@qwen-code/qwen-code", "cli-entry.js");
        let bin_dir = dir.path().join("node_modules").join(".bin");

        for shim in ["qwen.cmd", "qwen"] {
            let resolved = node_wrap_target(&bin_dir.join(shim))
                .unwrap_or_else(|| panic!("{shim} must node-wrap"));
            assert_eq!(
                std::fs::canonicalize(&resolved).expect("canonicalize resolved"),
                std::fs::canonicalize(&js_entry).expect("canonicalize entry"),
                "{shim} must resolve to the package JS entry",
            );
        }
    }

    /// Native agent binaries (codex, goose, opencode, grok, cursor) must be
    /// spawned untouched — the node-wrap is strictly an npm-layout affordance.
    #[test]
    fn native_binaries_are_not_node_wrapped() {
        let dir = TempDir::new().expect("tempdir");
        let native = dir.path().join(if cfg!(windows) { "codex.exe" } else { "codex" });
        std::fs::write(&native, "binary").expect("write native stub");
        assert!(node_wrap_target(&native).is_none());

        // A batch file that is NOT an npm shim must also be left alone: we only
        // parse files npm itself generated under `node_modules/.bin/`.
        let stray = dir.path().join("helper.cmd");
        std::fs::write(&stray, "@echo off\r\nnode \"whatever.js\"\r\n").expect("write stray");
        assert!(node_wrap_target(&stray).is_none());
    }

    /// A shim shape we cannot parse (or whose target is missing) must degrade to
    /// "spawn the path as-is", never to a hard failure or a bogus node target.
    #[test]
    fn unparseable_shim_falls_through_to_the_raw_path() {
        let dir = TempDir::new().expect("tempdir");
        let bin_dir = dir.path().join("node_modules").join(".bin");
        std::fs::create_dir_all(&bin_dir).expect("create .bin");

        let mystery = bin_dir.join("mystery.cmd");
        std::fs::write(&mystery, "@echo off\r\nrem nothing quoted here\r\n").expect("write shim");
        assert!(node_wrap_target(&mystery).is_none());

        let dangling = bin_dir.join("dangling.cmd");
        std::fs::write(&dangling, "\"%dp0%\\..\\gone\\missing.js\" %*\r\n")
            .expect("write dangling shim");
        assert!(node_wrap_target(&dangling).is_none());
    }
}
