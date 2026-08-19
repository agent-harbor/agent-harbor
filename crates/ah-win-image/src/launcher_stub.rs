// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Resolution of Windows launcher stubs to the real program they start.
//!
//! # Why the sandbox cares
//!
//! The Windows sandbox enforces its policy by loading a shim DLL into the
//! process it starts (see [`crate::pe_arch`]). Windows cannot load a DLL
//! into a process of a different bitness, and every `scoop` launcher stub
//! is a 32-bit `PE32` executable while `ah` and its shims are 64-bit.
//!
//! Launching such a stub therefore produces a process the sandbox cannot
//! hook, which then `CreateProcess`es the real (64-bit) program — so the
//! whole agent tree escapes enforcement. Since `scoop install` is a
//! documented way to install the agents this project drives (see
//! `specs/Public/3rd-Party-Agents/`, and the Scoop entry in
//! `ah_sandbox_windows::cache_paths`), refusing to sandbox them is not
//! acceptable either.
//!
//! Stubs appear at two places, and BOTH matter:
//!
//! 1. the program `ah` itself launches, and
//! 2. any program a sandboxed process spawns — e.g. `llm-api-proxy`
//!    starting `agy.exe`, where the stub sits in the middle of the tree
//!    and only the shim's own `CreateProcessW` hook can see it.
//!
//! Resolving the stub to its target sidesteps the mismatch entirely: we
//! start the real 64-bit executable ourselves, which the shim can be
//! injected into, and the stub's own `CreateProcess` never happens.
//!
//! # Scoop's shim format
//!
//! `scoop` writes `<name>.exe` (the stub) beside `<name>.shim`, a tiny
//! INI-style sidecar read by the stub at startup:
//!
//! ```text
//! path = "C:\Users\me\scoop\apps\grok-cli\current\grok.exe"
//! args = "--flag value"
//! ```
//!
//! `path` is required; `args`, when present, is prepended to the
//! command line the user supplied. Values may be quoted. Reference:
//! <https://github.com/ScoopInstaller/Scoop/blob/master/lib/install.ps1>
//! (`shim` function) and the shim implementation at
//! <https://github.com/ScoopInstaller/Shim>.

use std::path::{Path, PathBuf};

/// A launcher stub resolved to the program it would have started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedLauncher {
    /// The real executable to start instead of the stub.
    pub program: PathBuf,
    /// Arguments the stub would have prepended to the user's own.
    pub prepend_args: Vec<String>,
}

/// Maximum number of stub hops to follow.
///
/// A stub pointing at another stub is legal (and `scoop` does it for some
/// packages), but a cycle would otherwise hang the launcher.
const MAX_HOPS: usize = 8;

/// Split an INI-ish `key = value` line, unquoting the value.
fn parse_kv(line: &str) -> Option<(&str, String)> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
        return None;
    }
    let (key, value) = line.split_once('=')?;
    let key = key.trim();
    let value = value.trim();
    let value = value
        .strip_prefix('"')
        .and_then(|v| v.strip_suffix('"'))
        .map(str::to_string)
        .unwrap_or_else(|| value.to_string());
    Some((key, value))
}

/// Read one `.shim` sidecar, if it exists and names a `path`.
fn read_shim_sidecar(stub: &Path) -> Option<ResolvedLauncher> {
    // `foo.exe` -> `foo.shim`. `with_extension` handles the no-extension
    // case too, which `scoop` does not currently produce but costs nothing.
    let sidecar = stub.with_extension("shim");
    let contents = std::fs::read_to_string(&sidecar).ok()?;

    let mut program: Option<PathBuf> = None;
    let mut prepend_args: Vec<String> = Vec::new();

    for line in contents.lines() {
        match parse_kv(line) {
            Some((key, value)) if key.eq_ignore_ascii_case("path") => {
                if value.is_empty() {
                    return None;
                }
                program = Some(PathBuf::from(value));
            }
            Some((key, value)) if key.eq_ignore_ascii_case("args") => {
                // The stub splits on whitespace; quoted grouping in `args`
                // is not something `scoop` emits, so a plain split matches
                // the stub's own behavior.
                prepend_args =
                    value.split_whitespace().map(str::to_string).collect::<Vec<String>>();
            }
            _ => {}
        }
    }

    program.map(|program| ResolvedLauncher {
        program,
        prepend_args,
    })
}

/// Resolve `program` through any chain of launcher stubs.
///
/// Returns `None` when `program` is not a stub (no `.shim` sidecar, or the
/// sidecar does not resolve to an existing file), in which case the caller
/// should launch `program` unchanged.
///
/// The returned `prepend_args` are accumulated across hops in the order the
/// stubs would have applied them.
pub fn resolve_launcher_stub(program: &Path) -> Option<ResolvedLauncher> {
    let mut current = program.to_path_buf();
    let mut prepend_args: Vec<String> = Vec::new();
    let mut resolved_any = false;

    for _ in 0..MAX_HOPS {
        let Some(next) = read_shim_sidecar(&current) else {
            break;
        };
        if !next.program.is_file() {
            // A dangling sidecar (package upgraded/removed). Treat the stub
            // as unresolvable rather than pointing at a missing file.
            return None;
        }
        if next.program == current {
            break;
        }
        // Later stubs sit closer to the real program, so their arguments
        // come after the ones already collected.
        prepend_args.extend(next.prepend_args);
        current = next.program;
        resolved_any = true;
    }

    resolved_any.then_some(ResolvedLauncher {
        program: current,
        prepend_args,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, contents: &str) {
        std::fs::write(path, contents).expect("write fixture");
    }

    #[test]
    fn parses_quoted_and_unquoted_values() {
        assert_eq!(
            parse_kv(r#"path = "C:\a b\x.exe""#),
            Some(("path", r"C:\a b\x.exe".into()))
        );
        assert_eq!(
            parse_kv("path = C:/x.exe"),
            Some(("path", "C:/x.exe".into()))
        );
        assert_eq!(parse_kv("   "), None);
        assert_eq!(parse_kv("# comment"), None);
        assert_eq!(parse_kv("nonsense"), None);
    }

    #[test]
    fn resolves_a_scoop_style_stub_to_its_target() {
        let dir = tempfile::tempdir().expect("temp dir");
        let target = dir.path().join("real.exe");
        write(&target, "binary");

        let stub = dir.path().join("tool.exe");
        write(&stub, "stub");
        write(
            &dir.path().join("tool.shim"),
            &format!("path = \"{}\"\n", target.display()),
        );

        let resolved = resolve_launcher_stub(&stub).expect("stub must resolve");
        assert_eq!(resolved.program, target);
        assert!(resolved.prepend_args.is_empty());
    }

    #[test]
    fn carries_prepended_args() {
        let dir = tempfile::tempdir().expect("temp dir");
        let target = dir.path().join("real.exe");
        write(&target, "binary");

        let stub = dir.path().join("tool.exe");
        write(&stub, "stub");
        write(
            &dir.path().join("tool.shim"),
            &format!("path = \"{}\"\nargs = \"--sub cmd\"\n", target.display()),
        );

        let resolved = resolve_launcher_stub(&stub).expect("stub must resolve");
        assert_eq!(resolved.program, target);
        assert_eq!(resolved.prepend_args, vec!["--sub", "cmd"]);
    }

    #[test]
    fn plain_executable_does_not_resolve() {
        let dir = tempfile::tempdir().expect("temp dir");
        let exe = dir.path().join("plain.exe");
        write(&exe, "binary");
        assert_eq!(resolve_launcher_stub(&exe), None);
    }

    /// A sidecar pointing at a file that no longer exists must NOT be
    /// reported as resolved — launching a missing path would turn a
    /// working (if unhookable) command into a hard failure.
    #[test]
    fn dangling_sidecar_does_not_resolve() {
        let dir = tempfile::tempdir().expect("temp dir");
        let stub = dir.path().join("tool.exe");
        write(&stub, "stub");
        write(
            &dir.path().join("tool.shim"),
            &format!("path = \"{}\"\n", dir.path().join("gone.exe").display()),
        );
        assert_eq!(resolve_launcher_stub(&stub), None);
    }

    #[test]
    fn follows_a_chain_and_accumulates_args() {
        let dir = tempfile::tempdir().expect("temp dir");

        let target = dir.path().join("real.exe");
        write(&target, "binary");

        let mid = dir.path().join("mid.exe");
        write(&mid, "stub");
        write(
            &dir.path().join("mid.shim"),
            &format!("path = \"{}\"\nargs = \"--inner\"\n", target.display()),
        );

        let outer = dir.path().join("outer.exe");
        write(&outer, "stub");
        write(
            &dir.path().join("outer.shim"),
            &format!("path = \"{}\"\nargs = \"--outer\"\n", mid.display()),
        );

        let resolved = resolve_launcher_stub(&outer).expect("chain must resolve");
        assert_eq!(resolved.program, target);
        assert_eq!(resolved.prepend_args, vec!["--outer", "--inner"]);
    }

    /// A sidecar pointing at itself must terminate instead of looping.
    #[test]
    fn self_referential_sidecar_terminates() {
        let dir = tempfile::tempdir().expect("temp dir");
        let stub = dir.path().join("loop.exe");
        write(&stub, "stub");
        write(
            &dir.path().join("loop.shim"),
            &format!("path = \"{}\"\n", stub.display()),
        );
        assert_eq!(resolve_launcher_stub(&stub), None);
    }
}
