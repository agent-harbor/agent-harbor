// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The on-disk Extra store: where an Extra's source tree (`extra.toml` plus its
//! payload) lives, and how a reference name resolves to its directory.
//!
//! Shared by the launch path, the `ah extras` CLI, and the REST server so the
//! store contract has one definition.

use std::path::PathBuf;

use crate::ExtraRef;

/// Locates an Extra's on-disk source directory (an `extra.toml` plus its
/// payload) by reference name. In production this is a filesystem store rooted
/// at the AH home's `extras/` directory; tests supply an in-memory or temp-dir
/// implementation.
pub trait ExtraStore {
    /// The directory containing `<name>/extra.toml`, or `None` when this store
    /// has no Extra by that name.
    fn extra_dir(&self, name: &str) -> Option<PathBuf>;
}

/// A filesystem [`ExtraStore`]: an Extra named `foo` lives at
/// `<root>/foo/extra.toml`, searched across the configured roots in order.
pub struct DirExtraStore {
    roots: Vec<PathBuf>,
}

impl DirExtraStore {
    /// Build a store searching the given roots (highest priority first).
    pub fn new(roots: Vec<PathBuf>) -> Self {
        Self { roots }
    }
}

impl ExtraStore for DirExtraStore {
    fn extra_dir(&self, name: &str) -> Option<PathBuf> {
        for root in &self.roots {
            let dir = root.join(name);
            if dir.join("extra.toml").is_file() {
                return Some(dir);
            }
        }
        None
    }
}

/// The Extra name of a `name[@version]` reference, falling back to the trimmed
/// raw string when it does not parse.
pub fn ref_name(reference: &str) -> String {
    reference
        .parse::<ExtraRef>()
        .map(|parsed| parsed.name)
        .unwrap_or_else(|_| reference.trim().to_string())
}

/// The primary (writable) Extra store root — `$AH_HOME/extras`, honoring
/// `AH_HOME` and otherwise the platform config dir (`~/.config/agent-harbor`).
pub fn extras_store_root() -> PathBuf {
    // Shared definition — see `ah_core::ah_base_config_dir`. This used to be a
    // fourth open-coded copy of the rule, ending in a `/tmp` fallback that
    // placed Extra writes and the publish-audit log outside an isolated home.
    ah_core::ah_base_config_dir()
        .expect("no resolvable Agent Harbor configuration directory for the Extras store")
        .join("extras")
}

/// Directories searched for Extra source trees (`<root>/<name>/extra.toml`),
/// rooted at the AH home's `extras/` directory (honoring `AH_HOME`).
pub fn extras_store_roots() -> Vec<PathBuf> {
    vec![extras_store_root()]
}
