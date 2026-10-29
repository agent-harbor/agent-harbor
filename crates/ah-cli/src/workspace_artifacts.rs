// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Where to look for artifacts this workspace built (the AgentHarborFS daemon, the
//! interpose and command-trace shims).
//!
//! # Why not just `<workspace>/target/<profile>`
//!
//! Cargo's build directory is not necessarily inside the source tree. Nix — and
//! this repo's own devshell — relocate it through `CARGO_TARGET_DIR`:
//!
//! ```text
//! CARGO_TARGET_DIR=${XDG_CACHE_HOME:-$HOME/.cache}/ah/cargo-target/<workspace-id>
//! ```
//!
//! Under that layout `<workspace>/target` does not exist, so a resolver that
//! consults only the source tree finds nothing — and when a stale in-tree
//! `target/` happens to survive an earlier build, it finds the *wrong* thing and
//! silently launches an obsolete shim. Both failure modes matter here because
//! `AgentHarborFS.md` forbids degrading to an unhooked passthrough: the CLI must
//! either inject the correct shim or fail loudly.
//!
//! Callers keep their own ordering around these roots (system install
//! directories first, `PATH` last, and so on); this only supplies the
//! workspace-build roots, most specific first.

use std::path::PathBuf;

/// The workspace root, derived from this crate's compile-time manifest dir.
fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("..")
}

/// The Cargo build directory, honoring `CARGO_TARGET_DIR`.
///
/// A relative value resolves against the workspace root, matching Cargo's own
/// interpretation; an absolute one is used as-is.
pub(crate) fn target_dir() -> PathBuf {
    match std::env::var_os("CARGO_TARGET_DIR") {
        Some(dir) => {
            let path = PathBuf::from(dir);
            if path.is_absolute() {
                path
            } else {
                workspace_root().join(path)
            }
        }
        None => workspace_root().join("target"),
    }
}

/// Profile directories to search, most specific first.
///
/// When `CARGO_TARGET_DIR` is set this yields only the relocated roots; the
/// in-tree `target/` is appended as a compatibility fallback so a plain
/// `cargo build` checkout keeps working. `profiles` is ordered by the caller —
/// existing callers search `release` before `debug`.
pub(crate) fn profile_roots(profiles: &[&str]) -> Vec<PathBuf> {
    let configured = target_dir();
    let in_tree = workspace_root().join("target");

    let mut roots: Vec<PathBuf> = profiles.iter().map(|p| configured.join(p)).collect();
    if configured != in_tree {
        roots.extend(profiles.iter().map(|p| in_tree.join(p)));
    }
    roots
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn relocated_target_dir_is_searched_before_the_source_tree() {
        // Ordering is the point: a stale in-tree target/ must never win over the
        // relocated build, or the CLI injects an obsolete shim.
        let roots = profile_roots(&["release", "debug"]);
        let in_tree = workspace_root().join("target");
        if target_dir() != in_tree {
            let first_in_tree =
                roots.iter().position(|r| r.starts_with(&in_tree)).unwrap_or(usize::MAX);
            let first_configured =
                roots.iter().position(|r| r.starts_with(target_dir())).expect("configured root");
            assert!(
                first_configured < first_in_tree,
                "configured target must precede the source tree: {roots:?}"
            );
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn every_requested_profile_is_represented() {
        let roots = profile_roots(&["release", "debug"]);
        for profile in ["release", "debug"] {
            assert!(
                roots.iter().any(|r| r.ends_with(profile)),
                "missing {profile} in {roots:?}"
            );
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn no_duplicate_roots_when_target_dir_is_the_default() {
        // With CARGO_TARGET_DIR unset (or equal to the in-tree target), the
        // fallback must not duplicate the same directories.
        let roots = profile_roots(&["debug"]);
        let mut sorted = roots.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted.len(), roots.len(), "duplicate roots: {roots:?}");
    }
}
