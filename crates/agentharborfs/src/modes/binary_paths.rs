// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Resolution of the workspace-built artifacts the mode backends launch or
//! inject: `agentharborfs-daemon`, `agentharborfs-fuse-host`, `agentharborfs-winfsp-host`, and the
//! interpose shim.
//!
//! # Why this is not just `<workspace>/target/<profile>/<name>`
//!
//! Cargo's build directory is not necessarily inside the source tree. Nix — and
//! this repo's own devshell — relocate it through `CARGO_TARGET_DIR`:
//!
//! ```text
//! CARGO_TARGET_DIR=${XDG_CACHE_HOME:-$HOME/.cache}/ah/cargo-target/<workspace-id>
//! ```
//!
//! A resolver that consults only `<workspace>/target` therefore finds nothing
//! under that layout, and — worse, when a stale tree happens to exist — can
//! silently launch an obsolete binary. `find_fuse_host_path` already searched a
//! prioritized candidate list for exactly this reason; this module generalizes
//! that so every mode backend shares one search order instead of re-deriving it.
//!
//! # Search order
//!
//! Most specific first, so an explicit instruction always wins and the source
//! tree stays last as a compatibility fallback:
//!
//! 1. An explicit `AGENTHARBORFS_*_BINARY`-style override, when the caller names one.
//! 2. `CARGO_BIN_EXE_<name>`, which Cargo sets for integration tests.
//! 3. `$CARGO_TARGET_DIR/<profile>/`.
//! 4. The directory holding the current executable (a packaged/installed
//!    layout), plus its parent when that directory is Cargo's `deps/`.
//! 5. `<workspace>/target/<profile>/` — the historical location.
//! 6. `PATH` (executables only).

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

/// True when `path` is a file the current process could execute.
///
/// A directory sharing the binary's name, or a non-executable leftover, must not
/// satisfy a lookup: spawning it fails later with a far less obvious error.
pub(super) fn is_executable_file(path: &Path) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// The workspace root, derived from this crate's compile-time manifest dir.
pub(super) fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Resolve a `CARGO_TARGET_DIR` value against the workspace root.
///
/// A relative value resolves against the workspace, matching Cargo's own
/// interpretation; an absolute one is used as-is.
pub(super) fn target_root(workspace: &Path, configured: OsString) -> PathBuf {
    let configured = PathBuf::from(configured);
    if configured.is_absolute() {
        configured
    } else {
        workspace.join(configured)
    }
}

/// The build profile to search. `PROFILE` is set by build scripts; `debug` is
/// the right default for everything else.
pub(super) fn profile() -> String {
    std::env::var("PROFILE").unwrap_or_else(|_| "debug".into())
}

/// The directories to search, most specific first.
///
/// Shared by the executable and library lookups so both honor the same layout
/// rules; see the module docs for the ordering rationale.
pub(super) fn search_dirs() -> Vec<PathBuf> {
    let workspace = workspace_root();
    let profile = profile();
    let mut dirs = Vec::new();

    if let Some(configured) = std::env::var_os("CARGO_TARGET_DIR") {
        dirs.push(target_root(&workspace, configured).join(&profile));
    }
    if let Ok(current_exe) = std::env::current_exe() {
        if let Some(parent) = current_exe.parent() {
            dirs.push(parent.to_path_buf());
            // Integration-test binaries live in `<profile>/deps`; the stable
            // copy of a sibling artifact sits one level up.
            if parent.file_name().is_some_and(|name| name == "deps") {
                if let Some(profile_dir) = parent.parent() {
                    dirs.push(profile_dir.to_path_buf());
                }
            }
        }
    }
    // Historical location, retained so a plain `cargo build` checkout keeps
    // working when CARGO_TARGET_DIR is unset.
    dirs.push(workspace.join("target").join(&profile));
    dirs
}

/// Locate an executable produced by this workspace.
///
/// `explicit_env` is an operator-facing override (e.g.
/// `AGENTHARBORFS_FUSE_HOST_BINARY`); when it is set but does not name an executable
/// this returns `Err(the bad path)` so the caller can report the mistake rather
/// than silently searching on.
pub(super) fn find_executable(
    binary_name: &str,
    explicit_env: Option<&str>,
    cargo_bin_env: Option<&str>,
) -> Result<Option<PathBuf>, PathBuf> {
    if let Some(var) = explicit_env {
        if let Some(value) = std::env::var_os(var) {
            let explicit = PathBuf::from(value);
            if is_executable_file(&explicit) {
                return Ok(Some(explicit));
            }
            return Err(explicit);
        }
    }

    let mut candidates = Vec::new();
    if let Some(var) = cargo_bin_env {
        if let Some(value) = std::env::var_os(var) {
            candidates.push(PathBuf::from(value));
        }
    }
    candidates.extend(search_dirs().into_iter().map(|dir| dir.join(binary_name)));
    if let Some(path) = std::env::var_os("PATH") {
        candidates.extend(std::env::split_paths(&path).map(|dir| dir.join(binary_name)));
    }

    Ok(candidates.into_iter().find(|path| is_executable_file(path)))
}

/// Locate a cdylib produced by this workspace (the interpose shim).
///
/// `file_name` is the exact linked name (`libagentharborfs_interpose_shim.so`);
/// `stem_prefix` matches Cargo's hash-suffixed copy under `deps/`
/// (`libagentharborfs_interpose_shim-<hash>.so`), which is the only copy present when
/// the shim has not been re-linked under its stable name. Executable bits are
/// not required — a shared library only needs to be readable.
pub(super) fn find_library(file_name: &str, stem_prefix: &str, extension: &str) -> Option<PathBuf> {
    let dirs = search_dirs();

    for dir in &dirs {
        let direct = dir.join(file_name);
        if direct.is_file() {
            return Some(direct);
        }
    }

    let suffix = format!(".{extension}");
    for dir in &dirs {
        let deps = dir.join("deps");
        let Ok(entries) = std::fs::read_dir(&deps) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(OsStr::to_str) else {
                continue;
            };
            if name.starts_with(stem_prefix) && name.ends_with(&suffix) && path.is_file() {
                return Some(path);
            }
        }
    }
    None
}

/// The searched locations, for inclusion in a "not found" diagnostic.
pub(super) fn searched_description(file_name: &str) -> String {
    search_dirs()
        .into_iter()
        .map(|dir| dir.join(file_name).display().to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn absolute_cargo_target_dir_is_used_verbatim() {
        let workspace = Path::new("/workspace");
        let absolute = if cfg!(windows) {
            OsString::from("C:\\cache\\ah\\target")
        } else {
            OsString::from("/home/user/.cache/ah/cargo-target/abc123")
        };
        assert_eq!(
            target_root(workspace, absolute.clone()),
            PathBuf::from(&absolute)
        );
    }

    #[test]
    fn relative_cargo_target_dir_resolves_against_the_workspace() {
        let workspace = Path::new("/workspace");
        assert_eq!(
            target_root(workspace, OsString::from("build/out")),
            workspace.join("build/out")
        );
    }

    #[test]
    fn the_source_tree_target_is_searched_last() {
        // The historical location must remain a fallback, never a preference:
        // preferring it is what let a stale binary win over a relocated build.
        let dirs = search_dirs();
        let workspace_target = workspace_root().join("target").join(profile());
        assert_eq!(
            dirs.last(),
            Some(&workspace_target),
            "the in-tree target directory must be the LAST candidate: {dirs:?}"
        );
    }

    #[test]
    fn directories_do_not_satisfy_an_executable_lookup() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("agentharborfs-daemon");
        std::fs::create_dir_all(&dir).unwrap();
        assert!(!is_executable_file(&dir));
    }

    #[test]
    fn missing_paths_are_not_executables() {
        assert!(!is_executable_file(Path::new(
            "/nonexistent/agentharborfs-daemon"
        )));
    }
}
