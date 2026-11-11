// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Resolution of workspace build artifacts for integration tests.
//!
//! # Why this crate exists
//!
//! Many integration tests in this workspace spawn a *sibling package's* binary
//! (`ah`, `agentharborfs-daemon`, `mock-agent`, …) or `LD_PRELOAD` a cdylib shim.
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
//! crate. On Unix and macOS, the test entrypoints also set
//! `RUSTC_WORKSPACE_WRAPPER` to a no-op script inside the active checkout.
//! Cargo includes that path in workspace-member artifact hashes, preventing a
//! deliberately shared target directory from returning a test binary whose
//! compile-time paths belong to another checkout while retaining dependency
//! artifact reuse. Native Windows keeps Cargo's default `target/` inside each
//! checkout instead of trying to execute a Bash compiler wrapper.
//!
//! # Usage
//!
//! ```no_run
//! // Panics with an actionable message naming the `just` target to run.
//! let daemon = ah_test_paths::require_executable("agentharborfs-daemon");
//! let shim = ah_test_paths::require_shared_library("agentharborfs_interpose_shim");
//! ```
//!
//! Prefer [`require_executable`] over a bespoke `assert!(path.exists())`: it
//! searches the same places in the same order everywhere, and its panic message
//! tells the reader how to produce the missing artifact.
//!
//! A lookup in the target directory proves only that an artifact exists, not
//! that it was built from the current sources: Cargo does not rebuild another
//! package's binary for `cargo nextest run -p <pkg>`. When a test judges the
//! behaviour of such a binary, use [`require_workspace_binary`] instead, which
//! takes the path the nextest setup script
//! `scripts/build-workspace-binaries-for-tests.sh` built for this run.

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
/// A relative value resolves against the workspace root; an absolute one is
/// used as-is. `None` yields the default `<workspace>/target`.
///
/// This is the repository test-runner contract: its `just` recipes invoke
/// Cargo from the workspace root, and `scripts/rust-test-binary-env.sh`
/// normalizes relative values against that same directory. Cargo itself
/// resolves an environment-supplied relative value against its invocation
/// directory, so a caller that launches Cargo elsewhere must normalize the
/// value before passing it here.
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
/// `name` is the Cargo target name without a suffix. Cargo emits `foo.exe` on
/// Windows; a bare `foo` path fails the
/// executable-file checks used throughout the test harnesses.
pub fn executable_file_name(name: &str) -> String {
    if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_string()
    }
}

/// `unix_path`, a rooted Unix path such as `/var/lib/ah/daemon.sqlite`, as a
/// fixture path that is **absolute on the platform the test runs on**: itself
/// on Unix, and the same path on drive `C:` (`C:/var/lib/ah/daemon.sqlite`)
/// on Windows. Nothing is created or resolved; the path is only text.
///
/// Code that accepts only absolute paths (a daemon database or an endpoint
/// handed into a sandbox) rightly refuses `/var/lib/ah/daemon.sqlite` on
/// Windows, where a rooted path without a drive resolves against the current
/// drive and is not absolute
/// (<https://learn.microsoft.com/en-us/dotnet/standard/io/file-path-formats#fully-qualified-and-relative-paths>).
/// A test that writes its inputs through this asserts the same behaviour on
/// every OS. Forward slashes are kept (Windows accepts them as separators),
/// so an expected string differs from its Unix spelling by the drive alone.
///
/// # Panics
///
/// When `unix_path` is not rooted (does not start with `/`): a relative
/// fixture is already relative everywhere and needs no translation.
pub fn platform_absolute(unix_path: &str) -> String {
    assert!(
        unix_path.starts_with('/'),
        "platform_absolute takes a rooted Unix path, got {unix_path:?}"
    );
    if cfg!(windows) {
        format!("C:{unix_path}")
    } else {
        unix_path.to_string()
    }
}

/// The on-disk file name of a cdylib target, with the platform prefix/suffix.
///
/// `stem` is the *crate* name with underscores as Cargo emits it — for the
/// `agentharborfs-interpose-shim` package that is `agentharborfs_interpose_shim`, yielding
/// `libagentharborfs_interpose_shim.so` / `.dylib` / `agentharborfs_interpose_shim.dll`.
pub fn shared_library_file_name(stem: &str) -> String {
    if cfg!(windows) {
        format!("{stem}.dll")
    } else if cfg!(target_os = "macos") {
        format!("lib{stem}.dylib")
    } else {
        format!("lib{stem}.so")
    }
}

/// True when `path` is a regular file accepted as executable on this platform.
///
/// A directory named like the binary, or a non-executable leftover, must not
/// satisfy a lookup — spawning it would fail later with a far less obvious
/// error than "not found". Filesystem symlinks are followed, so a symlink is
/// accepted only when its target is a regular executable file. Windows does
/// not expose a Unix-style executable mode bit, so any regular file passes the
/// permission check there; profile-search candidates still use
/// [`executable_file_name`] to require the platform's `.exe` name.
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

/// Locate a workspace executable from explicit resolver inputs.
///
/// `cargo_bin_exe` models Cargo's `CARGO_BIN_EXE_<name>` pointer and takes
/// priority when it names an executable file. A missing or invalid pointer is
/// treated as an unavailable Cargo hint, after which the standard debug and
/// release locations under `target_dir` are searched. Taking both inputs
/// explicitly keeps higher-level harness resolvers testable without mutating
/// process-global environment variables.
pub fn find_executable_with_inputs(
    name: &str,
    cargo_bin_exe: Option<&OsStr>,
    target_dir: &Path,
) -> Option<PathBuf> {
    if let Some(path) = cargo_bin_exe.map(PathBuf::from) {
        if is_executable_file(&path) {
            return Some(path);
        }
    }
    search_profiles(
        target_dir,
        DEFAULT_PROFILES,
        &executable_file_name(name),
        is_executable_file,
    )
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
///    suite pre-builds. A pointer wins when it names an executable file;
///    otherwise it is ignored as an unavailable Cargo hint.
/// 2. `<target-dir>/debug/<name>`, then `<target-dir>/release/<name>`.
pub fn find_executable(name: &str) -> Option<PathBuf> {
    let cargo_bin_exe = std::env::var_os(format!("CARGO_BIN_EXE_{name}"));
    find_executable_with_inputs(name, cargo_bin_exe.as_deref(), target_dir())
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

/// Prefix of the variables `scripts/build-workspace-binaries-for-tests.sh`
/// exports: `AH_TEST_WORKSPACE_BIN_<name>`, `-` spelled `_`.
pub const WORKSPACE_BIN_ENV_PREFIX: &str = "AH_TEST_WORKSPACE_BIN_";

/// The variable that carries the freshly built path of workspace binary
/// `name` (`llm-api-proxy` -> `AH_TEST_WORKSPACE_BIN_llm_api_proxy`).
///
/// nextest's environment file takes only letters, digits and underscores in
/// a key, hence the `-` -> `_` spelling.
pub fn workspace_binary_env_var(name: &str) -> String {
    format!("{WORKSPACE_BIN_ENV_PREFIX}{}", name.replace('-', "_"))
}

/// The binary `name` of ANOTHER workspace package, as built for this run by
/// the nextest setup script `scripts/build-workspace-binaries-for-tests.sh`.
///
/// Cargo neither builds nor rebuilds another package's binary for a
/// `cargo nextest run -p <pkg>`, so the copy in the target directory may
/// predate the sources under test, and a test that ran it would judge old
/// code. The setup script (declared per test binary in
/// `.config/nextest.toml`) builds it fresh, with the feature set of
/// `just build-rust-test-binaries`, and exports its path. This function
/// takes that path and nothing else: there is deliberately no fallback to
/// the target directory, because that fallback is exactly how a stale binary
/// got used.
///
/// # Panics
///
/// When the variable is missing (the test binary is not in the setup
/// script's filter, or the run is a plain `cargo test`) or names no
/// executable file. The message names the exact fix.
pub fn require_workspace_binary(name: &str) -> PathBuf {
    let key = workspace_binary_env_var(name);
    resolve_workspace_binary(name, std::env::var_os(&key).as_deref())
        .unwrap_or_else(|message| panic!("{message}"))
}

/// [`require_workspace_binary`] with the variable's value passed in, so the
/// decision is testable without mutating the process environment.
pub fn resolve_workspace_binary(name: &str, value: Option<&OsStr>) -> Result<PathBuf, String> {
    let key = workspace_binary_env_var(name);
    let Some(value) = value.filter(|value| !value.is_empty()) else {
        return Err(format!(
            "{key} is not set, so this test cannot know that the `{name}` binary is \
             current with its sources (it belongs to another package, which a \
             `cargo nextest run -p <pkg>` does not rebuild).\n\
             Under nextest, add this test binary to the filter of the \
             `build-workspace-bin-*` setup script that builds `{name}` in \
             .config/nextest.toml. For a plain `cargo test`, build it and export the \
             path first:\n  \
             export \"$(bash scripts/build-workspace-binaries-for-tests.sh {name})\""
        ));
    };
    let path = PathBuf::from(value);
    if !is_executable_file(&path) {
        return Err(format!(
            "{key} names {}, which is not an executable file",
            path.display()
        ));
    }
    Ok(path)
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

    /// A translated fixture is absolute here and keeps its Unix spelling but
    /// for the drive.
    #[test]
    fn platform_absolute_paths_are_absolute_on_this_platform() {
        let path = platform_absolute("/var/lib/ah home/daemon.sqlite");
        assert!(Path::new(&path).is_absolute(), "{path}");
        assert!(path.ends_with("/var/lib/ah home/daemon.sqlite"), "{path}");
        if cfg!(windows) {
            assert_eq!(path, "C:/var/lib/ah home/daemon.sqlite");
            assert!(
                !Path::new("/var/lib/ah home/daemon.sqlite").is_absolute(),
                "the untranslated path is drive-relative on Windows"
            );
        } else {
            assert_eq!(path, "/var/lib/ah home/daemon.sqlite");
        }
    }

    #[test]
    #[should_panic(expected = "rooted Unix path")]
    fn platform_absolute_refuses_a_relative_fixture() {
        platform_absolute("daemon.sqlite");
    }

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
    fn cargo_binary_pointer_precedes_target_profiles() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("relocated-target");
        touch_exe(&target.join("debug"), "tool");
        let cargo_pointer = touch_exe(&tmp.path().join("cargo-pointer"), "tool");

        assert_eq!(
            find_executable_with_inputs("tool", Some(cargo_pointer.as_os_str()), &target),
            Some(cargo_pointer)
        );
    }

    #[test]
    fn invalid_cargo_binary_pointer_falls_back_to_target_profiles() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("relocated-target");
        let fallback = touch_exe(&target.join("debug"), "tool");
        let invalid_pointer = tmp.path().join("tool-pointer");
        fs::create_dir(&invalid_pointer).unwrap();

        assert_eq!(
            find_executable_with_inputs("tool", Some(invalid_pointer.as_os_str()), &target),
            Some(fallback)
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

    #[cfg(unix)]
    #[test]
    fn executable_file_check_follows_symlinks_without_accepting_directories() {
        use std::os::unix::fs::symlink;

        let tmp = tempfile::tempdir().unwrap();
        let executable = touch_exe(&tmp.path().join("bin"), "tool");
        let executable_link = tmp.path().join("tool-link");
        symlink(&executable, &executable_link).unwrap();
        assert!(is_executable_file(&executable_link));

        let directory = tmp.path().join("directory");
        fs::create_dir(&directory).unwrap();
        let directory_link = tmp.path().join("directory-link");
        symlink(&directory, &directory_link).unwrap();
        assert!(!is_executable_file(&directory_link));
    }

    #[test]
    fn hash_suffixed_cdylibs_are_found_under_deps() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path();
        let deps = target.join("debug").join("deps");
        fs::create_dir_all(&deps).unwrap();
        let name = shared_library_file_name("agentharborfs_interpose_shim");
        let (stem, ext) = name.rsplit_once('.').unwrap();
        let hashed = deps.join(format!("{stem}-1a2b3c4d.{ext}"));
        fs::write(&hashed, b"").unwrap();

        assert_eq!(
            search_profile_deps(target, DEFAULT_PROFILES, "agentharborfs_interpose_shim").unwrap(),
            hashed
        );
    }

    #[test]
    fn shared_library_name_matches_the_platform_convention() {
        let name = shared_library_file_name("agentharborfs_interpose_shim");
        if cfg!(windows) {
            assert_eq!(name, "agentharborfs_interpose_shim.dll");
        } else if cfg!(target_os = "macos") {
            assert_eq!(name, "libagentharborfs_interpose_shim.dylib");
        } else {
            assert_eq!(name, "libagentharborfs_interpose_shim.so");
        }
    }

    #[test]
    fn executable_name_matches_the_platform_convention() {
        let name = executable_file_name("scripted-agent");
        if cfg!(windows) {
            assert_eq!(name, "scripted-agent.exe");
        } else {
            assert_eq!(name, "scripted-agent");
        }
    }

    #[test]
    fn workspace_binary_variable_spells_dashes_as_underscores() {
        assert_eq!(
            workspace_binary_env_var("llm-api-proxy"),
            "AH_TEST_WORKSPACE_BIN_llm_api_proxy"
        );
        assert_eq!(workspace_binary_env_var("ah"), "AH_TEST_WORKSPACE_BIN_ah");
    }

    /// No variable means no proof of freshness: the lookup refuses, names the
    /// setup script, and never falls back to the target directory.
    #[test]
    fn workspace_binary_without_the_setup_variable_is_refused() {
        for value in [None, Some(OsStr::new(""))] {
            let error = resolve_workspace_binary("llm-api-proxy", value)
                .expect_err("an unset variable must not resolve");
            assert!(
                error.contains("AH_TEST_WORKSPACE_BIN_llm_api_proxy"),
                "{error}"
            );
            assert!(
                error.contains("scripts/build-workspace-binaries-for-tests.sh"),
                "{error}"
            );
        }
    }

    #[test]
    fn workspace_binary_must_name_an_executable_file() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("llm-api-proxy");
        let error = resolve_workspace_binary("llm-api-proxy", Some(missing.as_os_str()))
            .expect_err("a missing file must not resolve");
        assert!(error.contains("not an executable file"), "{error}");

        fs::write(&missing, b"").unwrap();
        make_executable(&missing);
        assert_eq!(
            resolve_workspace_binary("llm-api-proxy", Some(missing.as_os_str())).unwrap(),
            missing
        );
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
