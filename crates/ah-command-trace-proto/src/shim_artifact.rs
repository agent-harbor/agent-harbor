// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What the command-trace shim's built artifact is called, on each platform.
//!
//! Four consumers have to agree on this: the CLI launcher
//! (`ah_cli::agent_launchers`), `llm-api-proxy`'s own `--shim` fallback
//! resolution, the PTY agent runner (`ah_agents::pty_running_agent`), and the
//! ACP client. When each of them hand-rolled the test they did not agree, and
//! the way they disagreed was silent: a `lib`-prefixed `.so`/`.dylib` pattern
//! can never match a Windows cdylib, which Cargo names
//! `ah_command_trace_shim.dll` — no `lib` prefix, `.dll` extension. Native
//! redirect therefore failed closed on Windows even though the shim builds
//! there, and it looked like "the shim is not built" rather than "nobody is
//! looking for the right file".
//!
//! Naming lives here, once, so a consumer cannot be wrong on its own.

use std::path::{Path, PathBuf};

/// The `[lib] name` Cargo builds the shim under. `ah-command-trace-shim`'s
/// crate name with the hyphens Cargo replaces.
pub const SHIM_LIB_NAME: &str = "ah_command_trace_shim";

/// The artifact name on this platform, as Cargo writes it into the target
/// directory: `ah_command_trace_shim.dll` on Windows, otherwise
/// `libah_command_trace_shim.{dylib,so}`.
pub fn canonical_file_name() -> String {
    format!(
        "{}{SHIM_LIB_NAME}{}",
        std::env::consts::DLL_PREFIX,
        std::env::consts::DLL_SUFFIX
    )
}

/// Whether `name` is a command-trace shim artifact for **any** platform.
///
/// Deliberately not just [`canonical_file_name`]: a cross-built target
/// directory, a packaged runtime root, or a devcontainer image can carry an
/// artifact for a platform other than the one doing the scanning, and refusing
/// to recognise it would reintroduce the failure this module exists to remove.
///
/// It must NOT match the SBI-M1 static-injection shim, which shares the stem —
/// hence an exact match on each platform's full spelling rather than a
/// `starts_with` on the stem.
pub fn is_shim_file_name(name: &str) -> bool {
    matches!(
        name,
        "ah_command_trace_shim.dll"
            | "libah_command_trace_shim.so"
            | "libah_command_trace_shim.dylib"
            | "ah_command_trace_shim.so"
            | "ah_command_trace_shim.dylib"
    )
}

/// The shim artifact directly inside `dir`, if one is there.
///
/// Not recursive, and files only: callers pass a specific candidate directory
/// (`target/<profile>`, its `deps/`, a packaged runtime root) and want to know
/// whether the artifact is in *that* one, so that the search order stays the
/// caller's decision rather than this function's.
pub fn find_in_dir(dir: &Path) -> Option<PathBuf> {
    let entries = std::fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let matches =
            path.file_name().and_then(|name| name.to_str()).is_some_and(is_shim_file_name);
        if matches {
            return Some(path);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_canonical_name_is_what_cargo_writes_on_this_platform() {
        let name = canonical_file_name();
        assert!(
            is_shim_file_name(&name),
            "this platform's own artifact must be recognised: {name}"
        );
        #[cfg(windows)]
        assert_eq!(name, "ah_command_trace_shim.dll");
        #[cfg(target_os = "linux")]
        assert_eq!(name, "libah_command_trace_shim.so");
        #[cfg(target_os = "macos")]
        assert_eq!(name, "libah_command_trace_shim.dylib");
    }

    // The regression this module exists for: a `lib`-prefixed `.so`/`.dylib`
    // test can never match the Windows cdylib, so every consumer that rolled
    // its own predicate silently failed closed there.
    #[test]
    fn every_platforms_artifact_is_recognised_from_any_platform() {
        for name in [
            "ah_command_trace_shim.dll",
            "libah_command_trace_shim.so",
            "libah_command_trace_shim.dylib",
        ] {
            assert!(is_shim_file_name(name), "{name}");
        }
    }

    // Shares the stem, is a different artifact. Matching it would redirect an
    // agent through the wrong shim.
    #[test]
    fn the_static_injection_shim_is_not_mistaken_for_this_one() {
        for name in [
            "libah_static_inject.so",
            "ah_command_trace_shim.d",
            "ah_command_trace_shim.pdb",
            "ah_command_trace_shim.dll.lib",
            "ah_command_trace_shim",
        ] {
            assert!(!is_shim_file_name(name), "{name}");
        }
    }

    #[test]
    fn find_in_dir_returns_the_artifact_and_ignores_everything_else() {
        let dir = tempfile::tempdir().expect("tmpdir");
        std::fs::write(dir.path().join("unrelated.txt"), b"x").expect("write");
        std::fs::write(dir.path().join("ah_command_trace_shim.pdb"), b"x").expect("write");
        assert_eq!(find_in_dir(dir.path()), None);

        let artifact = dir.path().join(canonical_file_name());
        std::fs::write(&artifact, b"x").expect("write");
        assert_eq!(find_in_dir(dir.path()), Some(artifact));
    }

    #[test]
    fn find_in_dir_on_a_missing_directory_is_none_not_an_error() {
        assert_eq!(find_in_dir(Path::new("no-such-directory-xyz")), None);
    }
}
