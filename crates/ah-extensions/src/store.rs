// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The on-disk Extension store: where an Extension's source tree (`extension.toml`, or
//! the legacy `extra.toml`, plus its payload) lives, and how a reference name
//! resolves to its directory.
//!
//! Shared by the launch path, the `ah extensions` CLI, and the REST server so the
//! store contract has one definition.

use std::path::PathBuf;

use ah_config_types::extensions::MANIFEST_FILENAMES;

use crate::ExtensionRef;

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

/// A filesystem [`ExtensionStore`]: an Extension named `foo` lives at
/// `<root>/foo/extension.toml` (or `extra.toml`), searched across the configured roots in order.
pub struct DirExtensionStore {
    roots: Vec<PathBuf>,
}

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

/// Whether `name` can name an Extension's directory in a store root: one
/// portable path component with no `.`, the rule every Extension manifest name
/// already satisfies (`schema` validation refuses a `.` and validates the name
/// as a registry component).
///
/// A store lookup is the only thing between a reference a caller wrote (a
/// configuration key, a launch `--with`) and a directory on disk. A name that
/// fails this rule, such as `..`, `a/b` or `.tenants`, therefore resolves to
/// nothing, so a reference never reaches outside the root it is looked up in.
/// On a multi-tenant server that root is a tenant's store, and the next one up
/// holds the other tenants' stores ([`crate::tenant_store`]).
pub(crate) fn is_store_name(name: &str) -> bool {
    !name.contains('.') && crate::payload::validate_registry_component(name).is_ok()
}

impl ExtensionStore for DirExtensionStore {
    fn extension_dir(&self, name: &str) -> Option<PathBuf> {
        if !is_store_name(name) {
            return None;
        }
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
        .parse::<ExtensionRef>()
        .map(|parsed| parsed.name)
        .unwrap_or_else(|_| reference.trim().to_string())
}

/// The primary (writable) Extension store root — `$AH_HOME/extensions`, honoring
/// `AH_HOME` and otherwise the platform config dir (`~/.config/agent-harbor`).
/// A store created before the rename, `$AH_HOME/extras`, is used while no
/// `extensions` directory exists, so its installed Extensions are not lost.
pub fn extensions_store_root() -> PathBuf {
    let base = ah_core::ah_base_config_dir()
        .expect("no resolvable Agent Harbor configuration directory for the Extensions store");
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_store_lookup_never_leaves_its_root_for_another_tenant() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path().join("tenant");
        // Every directory a crafted name could aim at holds a real manifest,
        // so only the name rule stands between the lookup and that directory.
        for dir in [
            root.join("notes"),
            temp.path().join("sibling"),
            root.join(".tenants/other/notes"),
            root.join("nested/notes"),
            root.join("dotted.name"),
        ] {
            std::fs::create_dir_all(&dir).expect("create dir");
            std::fs::write(dir.join("extension.toml"), "name = 'x'").expect("write manifest");
        }
        let store = DirExtensionStore::new(vec![root.clone()]);
        assert_eq!(store.extension_dir("notes"), Some(root.join("notes")));
        for crafted in [
            "../sibling",
            ".tenants/other/notes",
            "nested/notes",
            "nested\\notes",
            "dotted.name",
            ".",
            "..",
            "",
        ] {
            assert_eq!(store.extension_dir(crafted), None, "{crafted:?}");
        }
        assert_eq!(store.extension_names(), vec!["notes".to_string()]);
    }
}
