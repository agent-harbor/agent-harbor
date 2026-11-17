// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `oq` executable a packaged `ah` ships beside itself.
//!
//! Agent Harbor's TypeScript (the ah-lib loops and workflows, through
//! `@agent-harbor/milestones-file` and `@agent-harbor/workflow-sdk`) runs the
//! `oq` CLI (<https://github.com/agent-harbor/oq>) as a subprocess. It runs the
//! executable named by an explicit `oqPath` option, else by the `AH_OQ_BIN`
//! environment variable, else `oq` from `PATH`
//! (`ah-lib/specs/Milestones-Files.md` § "Declarative Org-Document Schema &
//! oq"). Every packaged `ah` runtime ships `oq` in the directory of the `ah`
//! executable (operator decision 2026-11-15), but that directory is rarely on
//! the user's `PATH`: the macOS app keeps the CLI in
//! `Contents/Resources/cli`, the Windows installer in `resources\cli`, and the
//! Nix and native Linux packages run `ah` through a launcher. So at process
//! start `ah` names its bundled `oq` in `AH_OQ_BIN` for everything it starts,
//! unless the operator already set that variable.
//!
//! The export happens once, while `ah` is still single-threaded, so every
//! child — `ah exec` workflow scripts, the `ah implement` loop driver, agents
//! and the shell commands they run — inherits the same value without each
//! launch site having to know about `oq`.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// The environment variable the TypeScript `oq` consumers read
/// (`OQ_BIN_ENV` in `js-libs/milestones-file/src/oq.ts`).
pub const OQ_BIN_ENV: &str = "AH_OQ_BIN";

/// The file name of the bundled `oq` executable on this platform.
#[must_use]
pub fn oq_file_name() -> &'static str {
    if cfg!(windows) { "oq.exe" } else { "oq" }
}

/// The `oq` bundled beside `executable`, if the package ships one.
///
/// Looks in the directory `executable` names first, then in the directory of
/// its canonical path, so an `ah` reached through a symbolic link (a
/// `/usr/local/bin/ah` link into an application bundle) still finds the `oq`
/// beside the real binary. Only a regular file (or a link to one) counts: a
/// directory named `oq` is not an executable.
#[must_use]
pub fn bundled_oq_beside(executable: &Path) -> Option<PathBuf> {
    let candidate_in = |dir: &Path| {
        let candidate = dir.join(oq_file_name());
        candidate.is_file().then_some(candidate)
    };
    if let Some(found) = executable.parent().and_then(candidate_in) {
        return Some(found);
    }
    // `dunce` returns the plain `C:\...` form on Windows instead of a verbatim
    // `\\?\` path, which the Node child processes that run `oq` may not
    // accept; elsewhere it is `std::fs::canonicalize`.
    let canonical = dunce::canonicalize(executable).ok()?;
    canonical.parent().and_then(candidate_in)
}

/// The value `ah` exports as `AH_OQ_BIN`, or `None` to leave it alone.
///
/// `configured` is the inherited `AH_OQ_BIN`. A value with any non-whitespace
/// character is the operator's choice and is never replaced, even when it
/// names a missing file (the TypeScript side then reports that path), exactly
/// as the TypeScript resolver honours it. An unset, empty or whitespace-only
/// value — which the TypeScript resolver ignores — is replaced by the `oq`
/// bundled beside `executable`, when there is one. Without a bundled `oq`
/// nothing is exported and the TypeScript side falls back to `PATH`.
#[must_use]
pub fn bundled_oq_to_export(
    configured: Option<&OsStr>,
    executable: Option<&Path>,
) -> Option<PathBuf> {
    let operator_set = configured.is_some_and(|value| !value.to_string_lossy().trim().is_empty());
    if operator_set {
        return None;
    }
    bundled_oq_beside(executable?)
}

/// Export `AH_OQ_BIN` naming the bundled `oq` for every process `ah` starts.
///
/// Call once from `main`, before the async runtime or any other thread
/// exists: `std::env::set_var` is only sound while no other thread reads the
/// environment. Returns the exported path, if any, for diagnostics.
pub fn export_bundled_oq_at_process_start() -> Option<PathBuf> {
    let configured = std::env::var_os(OQ_BIN_ENV);
    let executable = std::env::current_exe().ok();
    let path = bundled_oq_to_export(configured.as_deref(), executable.as_deref())?;
    // SAFETY: the caller guarantees single-threaded process start (see above);
    // nothing reads the environment concurrently.
    unsafe {
        std::env::set_var(OQ_BIN_ENV, &path);
    }
    Some(path)
}

#[cfg(test)]
mod tests {
    //! These tests use real files in a temporary directory; no mocks.
    use super::*;
    use std::ffi::OsString;

    /// A fake `ah` executable and, optionally, an `oq` file beside it.
    fn install_dir(with_oq: bool) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().expect("tempdir");
        let ah = dir.path().join(if cfg!(windows) { "ah.exe" } else { "ah" });
        std::fs::write(&ah, b"").expect("write ah");
        if with_oq {
            std::fs::write(dir.path().join(oq_file_name()), b"").expect("write oq");
        }
        (dir, ah)
    }

    #[test]
    fn oq_file_name_matches_the_platform_executable_name() {
        assert_eq!(oq_file_name(), if cfg!(windows) { "oq.exe" } else { "oq" });
    }

    #[test]
    fn a_sibling_oq_is_exported_when_ah_oq_bin_is_unset() {
        let (dir, ah) = install_dir(true);
        assert_eq!(
            bundled_oq_to_export(None, Some(&ah)),
            Some(dir.path().join(oq_file_name()))
        );
    }

    #[test]
    fn an_empty_or_blank_ah_oq_bin_counts_as_unset() {
        let (dir, ah) = install_dir(true);
        for blank in ["", "   ", "\t"] {
            assert_eq!(
                bundled_oq_to_export(Some(OsStr::new(blank)), Some(&ah)),
                Some(dir.path().join(oq_file_name())),
                "AH_OQ_BIN={blank:?}"
            );
        }
    }

    #[test]
    fn an_operator_ah_oq_bin_is_never_replaced_even_when_missing() {
        let (_dir, ah) = install_dir(true);
        let configured = OsString::from("/nonexistent/operator/oq");
        assert_eq!(bundled_oq_to_export(Some(&configured), Some(&ah)), None);
    }

    #[test]
    fn nothing_is_exported_without_a_bundled_oq() {
        let (_dir, ah) = install_dir(false);
        assert_eq!(bundled_oq_to_export(None, Some(&ah)), None);
        assert_eq!(bundled_oq_to_export(None, None), None);
    }

    #[test]
    fn a_directory_named_oq_is_not_a_bundled_oq() {
        let (dir, ah) = install_dir(false);
        std::fs::create_dir(dir.path().join(oq_file_name())).expect("mkdir oq");
        assert_eq!(bundled_oq_beside(&ah), None);
    }

    #[cfg(unix)]
    #[test]
    fn an_ah_reached_through_a_symlink_finds_the_oq_beside_the_real_binary() {
        let (install, ah) = install_dir(true);
        let elsewhere = tempfile::tempdir().expect("tempdir");
        let link = elsewhere.path().join("ah");
        std::os::unix::fs::symlink(&ah, &link).expect("symlink");
        let expected = std::fs::canonicalize(install.path())
            .expect("canonical install dir")
            .join(oq_file_name());
        assert_eq!(bundled_oq_beside(&link), Some(expected));
    }

    #[cfg(unix)]
    #[test]
    fn an_oq_beside_the_link_wins_over_the_one_beside_the_target() {
        let (_install, ah) = install_dir(true);
        let elsewhere = tempfile::tempdir().expect("tempdir");
        let link = elsewhere.path().join("ah");
        std::os::unix::fs::symlink(&ah, &link).expect("symlink");
        let near = elsewhere.path().join(oq_file_name());
        std::fs::write(&near, b"").expect("write oq");
        assert_eq!(bundled_oq_beside(&link), Some(near));
    }
}
