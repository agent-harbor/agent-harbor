// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The drop-in replacements for macOS's protected system binaries.
//!
//! Apple's own shells and tools (`/bin/sh`, `/bin/bash`, `/usr/bin/env`, …)
//! cannot carry an injected library: under System Integrity Protection dyld
//! purges every `DYLD_*` variable when it starts them, and on macOS 26.5.1 the
//! kernel also runs them with pointer authentication enabled, so dyld refuses
//! an `arm64` library even with SIP off ([`crate::injection_verdict`]). A
//! program such a shell `exec`s therefore runs without the libraries too.
//!
//! Agent Harbor ships plain-`arm64` builds of those binaries — the Nix
//! `sandbox-tools` package (`nix/packages.nix`: `bash` with its `sh`,
//! coreutils, findutils, grep, sed, gawk, tar, gzip, xz, git), in an app
//! bundle as `Contents/Resources/sandbox-tools` — and the `stackable-hooks`
//! propagation hooks execute the replacement whenever a hooked process
//! executes a protected path it has one for (`stackable_hooks::sip_rewrite`).
//! The hooks find the directory in `AH_SANDBOX_TOOLS_DIR`
//! ([`SANDBOX_TOOLS_DIR_ENV`]).
//!
//! This module is the launcher's half: where the directory is
//! ([`sandbox_tools_dir`]), so a launcher can hand it to the processes it
//! injects, and which replacement stands in for a protected image
//! ([`sip_replacement`]), so a launcher that starts a protected image itself
//! (the recorder starting `/bin/sh -c …`, before any hook runs) starts the
//! replacement instead, by the same rule the hooks apply.
//!
//! Spec: `specs/Command-Execution-Tracing.md` § 7.

use std::ffi::{CStr, CString, OsStr};
use std::path::{Path, PathBuf};

/// The variable that names the replacement directory for the propagation
/// hooks and for [`sandbox_tools_dir`]. The binaries are in its `bin/`.
pub const SANDBOX_TOOLS_DIR_ENV: &str = "AH_SANDBOX_TOOLS_DIR";

/// The directories whose binaries are protected (and replaced). Kept equal to
/// `stackable_hooks::sip_rewrite`'s list, which cannot depend on this crate
/// on every platform.
pub const SIP_PROTECTED_PREFIXES: [&str; 4] = ["/bin/", "/usr/bin/", "/sbin/", "/usr/sbin/"];

/// The replacement directory compiled into this build: the packaged `ah`'s
/// `AH_SANDBOX_TOOLS_DIR_DEFAULT` (`nix/packages.nix`), or, in a development
/// build, the dev shell's `AH_SANDBOX_TOOLS_DIR` (`build.rs`).
const COMPILED_DEFAULT: Option<&str> = option_env!("AH_SANDBOX_TOOLS_DIR_DEFAULT");

/// Where the drop-in replacements are, or `None` when this host has none.
///
/// In order, the first that holds a `bin/` directory:
///
/// 1. [`SANDBOX_TOOLS_DIR_ENV`] in this process's environment (the wrapped
///    `ah` of the Nix package sets it; an operator may);
/// 2. `../sandbox-tools` beside the running executable's directory — the
///    macOS app bundle, which ships the CLI as
///    `Contents/Resources/cli/ah-arm64` and the replacements as
///    `Contents/Resources/sandbox-tools`; ahead of the compiled default so a
///    bundled CLI built with one never prefers it;
/// 3. the directory compiled into this build.
#[must_use]
pub fn sandbox_tools_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok();
    sandbox_tools_dir_from(
        std::env::var_os(SANDBOX_TOOLS_DIR_ENV).as_deref(),
        exe.as_deref(),
        COMPILED_DEFAULT,
    )
}

/// [`sandbox_tools_dir`] over explicit inputs: the variable's value, the
/// running executable and the compiled default.
#[must_use]
pub fn sandbox_tools_dir_from(
    env_value: Option<&OsStr>,
    exe: Option<&Path>,
    compiled_default: Option<&str>,
) -> Option<PathBuf> {
    let holds_bin = |dir: &Path| dir.join("bin").is_dir();
    if let Some(dir) = env_value.filter(|value| !value.is_empty()).map(PathBuf::from) {
        if holds_bin(&dir) {
            return Some(dir);
        }
    }
    if let Some(bundled) = exe
        .and_then(|exe| exe.canonicalize().ok())
        .and_then(|exe| exe.parent().map(|cli| cli.join("..").join("sandbox-tools")))
        .and_then(|dir| dir.canonicalize().ok())
    {
        if holds_bin(&bundled) {
            return Some(bundled);
        }
    }
    compiled_default
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .filter(|dir| holds_bin(dir))
}

/// A `sandbox-tools` package output in the Nix store, for a launcher that
/// must find the replacements even when [`sandbox_tools_dir`] finds none (a
/// `cargo build --release` made outside the Nix package, run without the
/// variable). The first entry of `/nix/store` whose name contains
/// `sandbox-tools`, is not a derivation, and holds a `bin/` directory; which
/// one is unspecified when the store holds several. A last resort: it reads
/// the whole store directory, and it is never part of [`sandbox_tools_dir`],
/// which decides what the agents' processes are handed.
#[must_use]
pub fn nix_store_sandbox_tools_dir() -> Option<PathBuf> {
    nix_store_sandbox_tools_dir_in(Path::new("/nix/store"))
}

/// [`nix_store_sandbox_tools_dir`] over the store directory `store`.
#[must_use]
pub fn nix_store_sandbox_tools_dir_in(store: &Path) -> Option<PathBuf> {
    std::fs::read_dir(store).ok()?.flatten().map(|entry| entry.path()).find(|path| {
        path.file_name()
            .and_then(OsStr::to_str)
            .is_some_and(|name| name.contains("sandbox-tools") && !name.ends_with(".drv"))
            && path.join("bin").is_dir()
    })
}

/// The replacement in `tools_dir` that stands in for the protected image
/// `image`, by the rule the propagation hooks apply: `image` is a binary
/// directly under one of [`SIP_PROTECTED_PREFIXES`], `tools_dir/bin` holds a
/// file of the same name, and — checked here, not in the hooks — that file
/// can take injected libraries ([`crate::Verdict::Compatible`]): a launcher
/// substitutes it only to keep the libraries.
///
/// `None` otherwise, and always off macOS, where nothing is protected.
#[must_use]
pub fn sip_replacement(image: &CStr, tools_dir: &Path) -> Option<CString> {
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::ffi::OsStrExt as _;
        let image = image.to_str().ok()?;
        let name = SIP_PROTECTED_PREFIXES
            .iter()
            .find_map(|prefix| image.strip_prefix(prefix))
            .filter(|name| !name.is_empty() && !name.contains('/'))?;
        let candidate = tools_dir.join("bin").join(name);
        let candidate = CString::new(candidate.as_os_str().as_bytes()).ok()?;
        (crate::injection_verdict(&candidate) == crate::Verdict::Compatible).then_some(candidate)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (image, tools_dir);
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A directory with a `bin/` in it, as the package lays it out.
    fn tools_dir() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir(dir.path().join("bin")).expect("bin");
        dir
    }

    /// The variable wins when it names a directory with a `bin/`; one that
    /// does not is passed over, not trusted.
    #[test]
    fn the_variable_is_used_when_it_names_a_tools_directory() {
        let named = tools_dir();
        let default = tools_dir();
        let default_str = default.path().to_str().expect("utf-8");
        assert_eq!(
            sandbox_tools_dir_from(Some(named.path().as_os_str()), None, Some(default_str)),
            Some(named.path().to_path_buf())
        );
        let empty = tempfile::tempdir().expect("tempdir");
        assert_eq!(
            sandbox_tools_dir_from(Some(empty.path().as_os_str()), None, Some(default_str)),
            Some(default.path().to_path_buf()),
            "a directory without bin/ is not a tools directory"
        );
        assert_eq!(
            sandbox_tools_dir_from(Some(OsStr::new("")), None, Some(default_str)),
            Some(default.path().to_path_buf()),
            "an empty variable is unset"
        );
    }

    /// The app bundle's own directory is found beside the CLI's, and is
    /// preferred to a compiled default.
    #[test]
    fn the_app_bundles_directory_is_found_beside_the_cli() {
        let bundle = tempfile::tempdir().expect("tempdir");
        let cli = bundle.path().join("cli");
        std::fs::create_dir(&cli).expect("cli");
        let exe = cli.join("ah-arm64");
        std::fs::write(&exe, b"").expect("exe");
        std::fs::create_dir_all(bundle.path().join("sandbox-tools/bin")).expect("tools");
        let default = tools_dir();
        let found = sandbox_tools_dir_from(None, Some(&exe), default.path().to_str())
            .expect("the bundled directory");
        assert_eq!(
            found,
            bundle.path().join("sandbox-tools").canonicalize().expect("canonical")
        );
    }

    /// Nothing at all is `None`; a compiled default that is gone is not used.
    #[test]
    fn no_directory_is_none() {
        assert_eq!(sandbox_tools_dir_from(None, None, None), None);
        assert_eq!(
            sandbox_tools_dir_from(None, None, Some("/nonexistent/sandbox-tools")),
            None
        );
    }

    /// The store scan takes a `sandbox-tools` output with a `bin/`, and
    /// passes over derivations, outputs without one and other packages.
    #[test]
    fn the_store_scan_finds_a_sandbox_tools_output() {
        let store = tempfile::tempdir().expect("tempdir");
        std::fs::write(store.path().join("aaa-sandbox-tools.drv"), b"").expect("drv");
        std::fs::create_dir_all(store.path().join("bbb-sandbox-tools/share")).expect("no bin");
        std::fs::create_dir_all(store.path().join("ccc-bash-5.3/bin")).expect("other");
        assert_eq!(nix_store_sandbox_tools_dir_in(store.path()), None);
        std::fs::create_dir_all(store.path().join("ddd-sandbox-tools/bin")).expect("tools");
        assert_eq!(
            nix_store_sandbox_tools_dir_in(store.path()),
            Some(store.path().join("ddd-sandbox-tools"))
        );
        assert_eq!(
            nix_store_sandbox_tools_dir_in(&store.path().join("missing")),
            None
        );
    }

    /// Only a binary directly under a protected directory is replaced, and
    /// only by a replacement that exists.
    #[test]
    fn only_protected_binaries_with_a_replacement_are_replaced() {
        let dir = tools_dir();
        assert_eq!(sip_replacement(c"/opt/homebrew/bin/bash", dir.path()), None);
        assert_eq!(sip_replacement(c"/bin/sub/bash", dir.path()), None);
        assert_eq!(sip_replacement(c"/bin/", dir.path()), None);
        assert_eq!(
            sip_replacement(c"/bin/bash", dir.path()),
            None,
            "no replacement of that name"
        );
    }

    /// The dev shell's (or the package's) replacement `sh` stands in for
    /// `/bin/sh`, and it can take the shim — the point of substituting it.
    /// A macOS build made in the dev shell always has the directory.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_shipped_sh_replaces_bin_sh() {
        let dir = sandbox_tools_dir().expect(
            "a sandbox-tools directory (the dev shell sets AH_SANDBOX_TOOLS_DIR, and a build \
             made in it compiles that in)",
        );
        let replacement = sip_replacement(c"/bin/sh", &dir).expect("a replacement for /bin/sh");
        assert!(
            replacement.to_bytes().starts_with(dir.as_os_str().as_encoded_bytes()),
            "{replacement:?} is in {}",
            dir.display()
        );
        assert_eq!(
            crate::injection_verdict(&replacement),
            crate::Verdict::Compatible
        );
    }
}
