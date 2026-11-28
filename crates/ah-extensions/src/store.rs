// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The on-disk Extra store: where an Extra's source tree (`extension.toml`, or
//! the legacy `extra.toml`, plus its payload) lives, and how a reference name
//! resolves to its directory.
//!
//! Shared by the launch path, the `ah extensions` CLI, and the REST server so the
//! store contract has one definition.

use std::path::PathBuf;

use ah_config_types::extensions::MANIFEST_FILENAMES;

use crate::ExtraRef;

/// Locates an Extension's on-disk source directory (an `extension.toml` or `extra.toml` plus its
/// payload) by reference name.
pub trait ExtensionStore {
    /// The directory containing `<name>/extension.toml` (or `extra.toml`), or `None` when this store
    /// has no Extension by that name.
    fn extension_dir(&self, name: &str) -> Option<PathBuf> {
        self.extra_dir(name)
    }

    /// Backwards compatibility method delegating to `extension_dir`.
    fn extra_dir(&self, name: &str) -> Option<PathBuf> {
        self.extension_dir(name)
    }

    /// The names of the Extensions this store holds, sorted and without
    /// duplicates. Stores that can only resolve a known name (a test double, a
    /// single-Extension store) keep the empty default; listing by category
    /// ([`crate::builtin::LayeredExtensionStore::list_by_category`]) then sees
    /// none of their Extensions.
    fn extension_names(&self) -> Vec<String> {
        Vec::new()
    }
}

/// Backwards compatibility alias for `ExtensionStore`.
pub use ExtensionStore as ExtraStore;

/// A filesystem [`ExtensionStore`]: an Extension named `foo` lives at
/// `<root>/foo/extension.toml` (or `extra.toml`), searched across the configured roots in order.
pub struct DirExtensionStore {
    roots: Vec<PathBuf>,
}

/// Backwards compatibility alias for `DirExtensionStore`.
pub type DirExtraStore = DirExtensionStore;

impl DirExtensionStore {
    /// Build a store searching the given roots (highest priority first).
    pub fn new(roots: Vec<PathBuf>) -> Self {
        Self { roots }
    }

    /// Locate an Extension directory.
    pub fn extension_dir(&self, name: &str) -> Option<PathBuf> {
        ExtensionStore::extension_dir(self, name)
    }

    /// Backwards compatibility method delegating to `extension_dir`.
    pub fn extra_dir(&self, name: &str) -> Option<PathBuf> {
        self.extension_dir(name)
    }
}

impl ExtensionStore for DirExtensionStore {
    fn extension_dir(&self, name: &str) -> Option<PathBuf> {
        for root in &self.roots {
            let dir = root.join(name);
            // Either manifest spelling locates the directory; choosing between
            // them, and refusing a directory with both, is the loader's job.
            if MANIFEST_FILENAMES.iter().any(|manifest| dir.join(manifest).is_file()) {
                return Some(dir);
            }
        }
        None
    }

    fn extension_names(&self) -> Vec<String> {
        let mut names = std::collections::BTreeSet::new();
        for root in &self.roots {
            let Ok(entries) = std::fs::read_dir(root) else {
                continue;
            };
            for entry in entries.flatten() {
                let Ok(name) = entry.file_name().into_string() else {
                    continue;
                };
                // Same test as `extension_dir`, so a listed name always resolves.
                if self.extension_dir(&name).is_some() {
                    names.insert(name);
                }
            }
        }
        names.into_iter().collect()
    }
}

/// The Extension name of a `name[@version]` reference, falling back to the trimmed
/// raw string when it does not parse.
pub fn ref_name(reference: &str) -> String {
    reference
        .parse::<ExtraRef>()
        .map(|parsed| parsed.name)
        .unwrap_or_else(|_| reference.trim().to_string())
}

/// The primary (writable) Extension store root — `$AH_HOME/extensions`, honoring
/// `AH_HOME` and otherwise the platform config dir (`~/.config/agent-harbor`).
pub fn extensions_store_root() -> PathBuf {
    ah_core::ah_base_config_dir()
        .expect("no resolvable Agent Harbor configuration directory for the Extensions store")
        .join("extensions")
}

/// Backwards-compatible alias for `extensions_store_root`.
pub fn extras_store_root() -> PathBuf {
    // If legacy extras directory exists and canonical extensions directory does not,
    // honor legacy; otherwise return canonical.
    let base = ah_core::ah_base_config_dir()
        .expect("no resolvable Agent Harbor configuration directory for the Extras store");
    let ext_dir = base.join("extensions");
    let extra_dir = base.join("extras");
    if !ext_dir.is_dir() && extra_dir.is_dir() {
        extra_dir
    } else {
        ext_dir
    }
}

/// Directories searched for Extension source trees (`<root>/<name>/extension.toml` or `extra.toml`),
/// rooted at the AH home's `extensions/` directory and `extras/` directory (honoring `AH_HOME`).
pub fn extensions_store_roots() -> Vec<PathBuf> {
    let mut roots = vec![extensions_store_root()];
    if let Some(base) = ah_core::ah_base_config_dir() {
        let legacy = base.join("extras");
        if legacy.is_dir() && !roots.contains(&legacy) {
            roots.push(legacy);
        }
    }
    roots
}

/// Backwards-compatible alias for `extensions_store_roots`.
pub fn extras_store_roots() -> Vec<PathBuf> {
    extensions_store_roots()
}
