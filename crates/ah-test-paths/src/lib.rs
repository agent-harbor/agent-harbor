// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Resolution of workspace build artifacts for integration tests.
//!
//! # Why this crate exists
//!
//! Many integration tests in this workspace spawn a *sibling package's* binary
//! (`ah`, `agentfs-daemon`, `mock-agent`, …) or `LD_PRELOAD` a cdylib shim.
//! Cargo only hands a test the `CARGO_BIN_EXE_<name>` variable for binaries
//! declared by the package currently under test, so these tests have to find
//! the artifact on disk themselves.
//!
//! The historically common way to do that — joining `../../target/debug` onto
//! `env!("CARGO_MANIFEST_DIR")` — is wrong whenever the build directory is not
//! literally `<workspace>/target`. The Nix devshell relocates it per worktree:
//!
//! ```text
//! CARGO_TARGET_DIR=${XDG_CACHE_HOME:-$HOME/.cache}/ah/cargo-target/<workspace-id>
//! ```
//!
//! (see `nix/devshell.nix`). Under that layout `<workspace>/target/debug` never
//! exists, so every hand-rolled join resolves to a path that is not there. The
//! failure mode is not always a clean one: a helper that "falls back" to
//! `cargo build` when its fast path misses will deadlock against the Cargo
//! package-cache lock already held by the outer `cargo nextest` run, and the
//! whole suite hangs instead of failing (this is what commit `645e025d3`
//! diagnosed).
//!
//! Everything here therefore honors `CARGO_TARGET_DIR`, and the lookup logic
//! lives in one place with high fan-in rather than being re-derived per test
//! crate.
//!
//! # Usage
//!
//! ```no_run
//! // Panics with an actionable message naming the `just` target to run.
//! let daemon = ah_test_paths::require_executable("agentfs-daemon");
//! let shim = ah_test_paths::require_shared_library("agentfs_interpose_shim");
//! ```
//!
//! Prefer [`require_executable`] over a bespoke `assert!(path.exists())`: it
//! searches the same places in the same order everywhere, and its panic message
//! tells the reader how to produce the missing artifact.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// Build profiles searched, in order, when the caller does not name one.
///
/// `debug` first: that is what `just build-rust-test-binaries` produces and
/// what the overwhelming majority of tests want. `release` is a courtesy for
/// artifacts a few suites deliberately build optimized (for example the
/// `ah-fs-snapshots-daemon` used by the M4 FUSE upgrade-safety test).
pub const DEFAULT_PROFILES: &[&str] = &["debug", "release"];

/// The `just` target that materializes the test-binary set on disk.
/// Named in panic messages so a failure is self-explanatory.
const BUILD_HINT: &str = "just build-rust-test-binaries";

// ---------------------------------------------------------------------------
// Pure helpers
//
// These take every input explicitly so they can be unit-tested without
// mutating process-global environment state (which would race under nextest's
// in-process parallelism).
// ---------------------------------------------------------------------------

/// Walk up from `start` looking for the workspace root.
///
/// The root is identified by carrying *both* a `Cargo.toml` and a `Justfile`.
/// Requiring both avoids stopping at an intermediate package directory, every
/// one of which has a `Cargo.toml` of its own.
pub fn find_workspace_root(start: &Path) -> Option<PathBuf> {
    start
        .ancestors()
        .find(|dir| dir.join("Cargo.toml").is_file() && dir.join("Justfile").is_file())
        .map(Path::to_path_buf)
}

/// Resolve the Cargo build directory from an explicit `CARGO_TARGET_DIR` value.
///
/// A relative value resolves against the workspace root, matching Cargo's own
/// interpretation; an absolute one is used as-is. `None` yields the default
/// `<workspace>/target`.
pub fn resolve_target_dir(cargo_target_dir: Option<&OsStr>, workspace_root: &Path) -> PathBuf {
    match cargo_target_dir.filter(|value| !value.is_empty()) {
        Some(value) => {
            let path = PathBuf::from(value);
            if path.is_absolute() {
                path
            } else {
                workspace_root.join(path)
            }
        }
        None => workspace_root.join("target"),
    }
}

/// The on-disk file name of an executable target, with the platform suffix.
///
/// Cargo emits `foo.exe` on Windows; a bare `foo` path fails the
/// executable-file checks used throughout the test harnesses.
pub fn executable_file_name(name: &str) -> String {
    if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_string()
    }
}

/// The on-disk file name of a cdylib target, with the platform prefix/suffix.
///
/// `stem` is the *crate* name with underscores as Cargo emits it — for the
/// `agentfs-interpose-shim` package that is `agentfs_interpose_shim`, yielding
/// `libagentfs_interpose_shim.so` / `.dylib` / `agentfs_interpose_shim.dll`.
pub fn shared_library_file_name(stem: &str) -> String {
    if cfg!(windows) {
        format!("{stem}.dll")
    } else if cfg!(target_os = "macos") {
        format!("lib{stem}.dylib")
    } else {
        format!("lib{stem}.so")
    }
}

/// True when `path` is a file the current process could execute.
///
/// A directory named like the binary, or a non-executable leftover, must not
/// satisfy a lookup — spawning it would fail later with a far less obvious
/// error than "not found".
pub fn is_executable_file(path: &Path) -> bool {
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

/// Search `target_dir/<profile>/<file_name>` across `profiles`, in order.
fn search_profiles(
    target_dir: &Path,
    profiles: &[&str],
    file_name: &str,
    accept: impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    profiles
        .iter()
        .map(|profile| target_dir.join(profile).join(file_name))
        .find(|candidate| accept(candidate))
}

/// Search the `deps/` directory of each profile for a hash-suffixed cdylib.
///
/// Cargo writes the stable, unsuffixed copy of a cdylib to
/// `<profile>/<name>`, but only after a successful link of that exact target.
/// When a test crate is built without its shim sibling having been re-linked,
/// the only copy present may be the hash-suffixed
/// `<profile>/deps/lib<stem>-<hash>.so`. Accept it rather than reporting the
/// artifact missing.
fn search_profile_deps(target_dir: &Path, profiles: &[&str], stem: &str) -> Option<PathBuf> {
    let prefix = if cfg!(windows) {
        stem.to_string()
    } else {
        format!("lib{stem}")
    };
    let suffix = shared_library_file_name(stem)
        .rsplit_once('.')
        .map(|(_, ext)| format!(".{ext}"))
        .unwrap_or_default();

    for profile in profiles {
        let deps = target_dir.join(profile).join("deps");
        let Ok(entries) = std::fs::read_dir(&deps) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(OsStr::to_str) else {
                continue;
            };
            if name.starts_with(&prefix) && name.ends_with(&suffix) && path.is_file() {
                return Some(path);
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Environment-backed entry points
// ---------------------------------------------------------------------------

/// The workspace root of this checkout.
///
/// Derived from this crate's own `CARGO_MANIFEST_DIR`, which is baked in at
/// compile time and therefore independent of the test's working directory.
pub fn workspace_root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        find_workspace_root(&manifest_dir).unwrap_or_else(|| {
            panic!(
                "ah-test-paths: no workspace root (a directory with both Cargo.toml and Justfile) \
                 above {}",
                manifest_dir.display()
            )
        })
    })
}

/// The Cargo build directory for this checkout, honoring `CARGO_TARGET_DIR`.
pub fn target_dir() -> &'static Path {
    static TARGET: OnceLock<PathBuf> = OnceLock::new();
    TARGET.get_or_init(|| {
        let from_env: Option<OsString> = std::env::var_os("CARGO_TARGET_DIR");
        resolve_target_dir(from_env.as_deref(), workspace_root())
    })
}

/// `<target-dir>/<profile>` — e.g. the directory holding built binaries.
pub fn profile_dir(profile: &str) -> PathBuf {
    target_dir().join(profile)
}

/// Locate a workspace executable, or `None` if it has not been built.
///
/// Search order:
/// 1. `CARGO_BIN_EXE_<name>` — set by Cargo for the package under test, and by
///    `scripts/rust-test-binary-env.sh` for the cross-package binaries the
///    suite pre-builds. An explicit pointer always wins.
/// 2. `<target-dir>/debug/<name>`, then `<target-dir>/release/<name>`.
pub fn find_executable(name: &str) -> Option<PathBuf> {
    if let Some(path) = std::env::var_os(format!("CARGO_BIN_EXE_{name}")) {
        let path = PathBuf::from(path);
        if is_executable_file(&path) {
            return Some(path);
        }
    }
    search_profiles(
        target_dir(),
        DEFAULT_PROFILES,
        &executable_file_name(name),
        is_executable_file,
    )
}

/// Locate a workspace executable in one specific profile.
///
/// Use this only when the profile is part of what the test asserts (for
/// example a suite that deliberately exercises an optimized build); prefer
/// [`find_executable`] otherwise.
pub fn find_executable_in_profile(profile: &str, name: &str) -> Option<PathBuf> {
    search_profiles(
        target_dir(),
        &[profile],
        &executable_file_name(name),
        is_executable_file,
    )
}

/// Locate a workspace cdylib (interpose shim), or `None` if not built.
pub fn find_shared_library(stem: &str) -> Option<PathBuf> {
    search_profiles(
        target_dir(),
        DEFAULT_PROFILES,
        &shared_library_file_name(stem),
        |path| path.is_file(),
    )
    .or_else(|| search_profile_deps(target_dir(), DEFAULT_PROFILES, stem))
}

/// [`find_executable`], panicking with an actionable message when absent.
pub fn require_executable(name: &str) -> PathBuf {
    find_executable(name).unwrap_or_else(|| panic!("{}", missing_message("executable", name)))
}

/// [`find_executable_in_profile`], panicking with an actionable message.
pub fn require_executable_in_profile(profile: &str, name: &str) -> PathBuf {
    find_executable_in_profile(profile, name).unwrap_or_else(|| {
        panic!(
            "{} required in the `{profile}` profile: not at {}\n\
             Build it first (for example `cargo build -p <package> --{profile}`), \
             or run `{BUILD_HINT}` for the standard debug set.",
            name,
            profile_dir(profile).join(executable_file_name(name)).display(),
        )
    })
}

/// [`find_shared_library`], panicking with an actionable message when absent.
pub fn require_shared_library(stem: &str) -> PathBuf {
    find_shared_library(stem)
        .unwrap_or_else(|| panic!("{}", missing_message("shared library", stem)))
}

/// The shared "artifact is missing" diagnostic.
///
/// It prints the searched root rather than a single guessed path, because the
/// usual cause of this panic is the reader assuming the build directory is
/// `<workspace>/target` when the devshell has relocated it.
fn missing_message(kind: &str, name: &str) -> String {
    format!(
        "{kind} `{name}` not found under {} (searched profiles: {}).\n\
         Run `{BUILD_HINT}` to build the test-binary set.\n\
         Note: the Nix devshell relocates CARGO_TARGET_DIR out of the worktree, so \
         <workspace>/target is NOT where artifacts land; this lookup already honors it.",
        target_dir().display(),
        DEFAULT_PROFILES.join(", "),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[cfg(unix)]
    fn make_executable(path: &Path) {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = fs::metadata(path).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(path, perms).unwrap();
    }

    #[cfg(not(unix))]
    fn make_executable(_path: &Path) {}

    fn touch_exe(dir: &Path, name: &str) -> PathBuf {
        fs::create_dir_all(dir).unwrap();
        let path = dir.join(executable_file_name(name));
        fs::write(&path, b"#!/bin/sh\n").unwrap();
        make_executable(&path);
        path
    }

    #[test]
    fn absolute_cargo_target_dir_is_used_verbatim() {
        let root = Path::new("/workspace");
        let absolute = if cfg!(windows) {
            OsString::from("C:\\cache\\ah\\target")
        } else {
            OsString::from("/home/user/.cache/ah/cargo-target/abc123")
        };
        assert_eq!(
            resolve_target_dir(Some(&absolute), root),
            PathBuf::from(&absolute)
        );
    }

    #[test]
    fn relative_cargo_target_dir_resolves_against_workspace_root() {
        let root = Path::new("/workspace");
        assert_eq!(
            resolve_target_dir(Some(OsStr::new("build/out")), root),
            root.join("build/out")
        );
    }

    #[test]
    fn unset_or_empty_cargo_target_dir_falls_back_to_workspace_target() {
        let root = Path::new("/workspace");
        assert_eq!(resolve_target_dir(None, root), root.join("target"));
        // An exported-but-empty variable is the same as unset; treating "" as a
        // relative path would silently resolve the build dir to the workspace root.
        assert_eq!(
            resolve_target_dir(Some(OsStr::new("")), root),
            root.join("target")
        );
    }

    #[test]
    fn workspace_root_is_found_by_cargo_toml_plus_justfile() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::write(root.join("Cargo.toml"), "[workspace]\n").unwrap();
        fs::write(root.join("Justfile"), "").unwrap();
        // An intermediate package dir has a Cargo.toml but no Justfile, so the
        // walk must not stop there.
        let package = root.join("crates").join("some-package");
        fs::create_dir_all(&package).unwrap();
        fs::write(package.join("Cargo.toml"), "[package]\n").unwrap();

        assert_eq!(
            find_workspace_root(&package).unwrap().canonicalize().unwrap(),
            root.canonicalize().unwrap()
        );
    }

    #[test]
    fn workspace_root_is_none_when_no_marker_exists() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(find_workspace_root(tmp.path()).is_none());
    }

    #[test]
    fn profile_search_prefers_the_earlier_profile() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path();
        touch_exe(&target.join("debug"), "tool");
        touch_exe(&target.join("release"), "tool");

        let found = search_profiles(
            target,
            DEFAULT_PROFILES,
            &executable_file_name("tool"),
            is_executable_file,
        )
        .unwrap();
        assert_eq!(
            found,
            target.join("debug").join(executable_file_name("tool"))
        );
    }

    #[test]
    fn profile_search_falls_through_to_release() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path();
        touch_exe(&target.join("release"), "tool");

        let found = search_profiles(
            target,
            DEFAULT_PROFILES,
            &executable_file_name("tool"),
            is_executable_file,
        )
        .unwrap();
        assert_eq!(
            found,
            target.join("release").join(executable_file_name("tool"))
        );
    }

    #[test]
    fn directories_do_not_satisfy_an_executable_lookup() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path();
        // A directory that happens to share the binary's name must be ignored;
        // otherwise the spawn fails later with a much more confusing error.
        fs::create_dir_all(target.join("debug").join(executable_file_name("tool"))).unwrap();

        assert!(
            search_profiles(
                target,
                DEFAULT_PROFILES,
                &executable_file_name("tool"),
                is_executable_file,
            )
            .is_none()
        );
    }

    #[cfg(unix)]
    #[test]
    fn non_executable_files_do_not_satisfy_an_executable_lookup() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("debug");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("tool");
        fs::write(&path, b"not executable").unwrap();
        let mut perms = fs::metadata(&path).unwrap().permissions();
        perms.set_mode(0o644);
        fs::set_permissions(&path, perms).unwrap();

        assert!(!is_executable_file(&path));
    }

    #[test]
    fn hash_suffixed_cdylibs_are_found_under_deps() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path();
        let deps = target.join("debug").join("deps");
        fs::create_dir_all(&deps).unwrap();
        let name = shared_library_file_name("agentfs_interpose_shim");
        let (stem, ext) = name.rsplit_once('.').unwrap();
        let hashed = deps.join(format!("{stem}-1a2b3c4d.{ext}"));
        fs::write(&hashed, b"").unwrap();

        assert_eq!(
            search_profile_deps(target, DEFAULT_PROFILES, "agentfs_interpose_shim").unwrap(),
            hashed
        );
    }

    #[test]
    fn shared_library_name_matches_the_platform_convention() {
        let name = shared_library_file_name("agentfs_interpose_shim");
        if cfg!(windows) {
            assert_eq!(name, "agentfs_interpose_shim.dll");
        } else if cfg!(target_os = "macos") {
            assert_eq!(name, "libagentfs_interpose_shim.dylib");
        } else {
            assert_eq!(name, "libagentfs_interpose_shim.so");
        }
    }

    #[test]
    fn this_checkouts_target_dir_matches_the_ambient_cargo_target_dir() {
        // Guards the whole point of the crate: whatever the devshell exported,
        // target_dir() must agree with it rather than assuming <workspace>/target.
        let expected = resolve_target_dir(
            std::env::var_os("CARGO_TARGET_DIR").as_deref(),
            workspace_root(),
        );
        assert_eq!(target_dir(), expected.as_path());
    }
}
