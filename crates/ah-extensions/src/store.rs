// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The on-disk Extension store: where an Extension's source tree (`extension.toml`, or
//! the legacy `extra.toml`, plus its payload) lives, and how a reference name
//! resolves to its directory.
//!
//! Shared by the launch path, the `ah extensions` CLI, and the REST server so the
//! store contract has one definition.

use std::path::{Path, PathBuf};

use ah_config_types::extensions::MANIFEST_FILENAMES;

use crate::{ExtensionRef, is_extension_name};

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

    /// The Extension names, sorted, that have a link in this store and no
    /// installed Extension. A link is not used ([`unused_link`] says so); a
    /// store that is not on disk has none.
    fn unused_links(&self) -> Vec<String> {
        Vec::new()
    }
}

/// A filesystem [`ExtensionStore`]: an Extension named `foo` lives at
/// `<root>/foo/extension.toml` (or `extra.toml`), searched across the configured roots in order.
///
/// `foo` is an Extension's name ([`is_extension_name`]), asked before a path is
/// made of it, and the spelling of the folder itself also where the filesystem
/// does not tell upper from lower case. The folder is one of the root's own: a
/// link in its place is no Extension, and neither is a folder whose manifest has
/// another name.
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

impl ExtensionStore for DirExtensionStore {
    fn extension_dir(&self, name: &str) -> Option<PathBuf> {
        if !is_extension_name(name) {
            return None;
        }
        self.roots.iter().find_map(|root| {
            entries(root)
                .find(|entry| entry.file_name() == name && is_extension(entry))
                .map(|entry| entry.path())
        })
    }

    fn extension_names(&self) -> Vec<String> {
        let mut names = std::collections::BTreeSet::new();
        for root in &self.roots {
            for entry in entries(root) {
                let Ok(name) = entry.file_name().into_string() else {
                    continue;
                };
                // Same test as `extension_dir`, so a listed name always resolves.
                if is_extension_name(&name) && is_extension(&entry) {
                    names.insert(name);
                }
            }
        }
        names.into_iter().collect()
    }

    fn unused_links(&self) -> Vec<String> {
        let names: std::collections::BTreeSet<String> = self
            .roots
            .iter()
            .flat_map(|root| entries(root))
            .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_symlink()))
            .filter_map(|entry| entry.file_name().into_string().ok())
            .filter(|name| is_extension_name(name) && self.extension_dir(name).is_none())
            .collect();
        names.into_iter().collect()
    }
}

/// What the store root `root` holds.
fn entries(root: &Path) -> impl Iterator<Item = std::fs::DirEntry> {
    std::fs::read_dir(root).into_iter().flatten().flatten()
}

/// Whether an entry of a store root is an Extension's folder: a folder itself,
/// not a link to one, with a manifest of its name that is a file, not a link to
/// one. One whose manifest cannot be read is: the loader says what is wrong
/// with it.
fn is_extension(entry: &std::fs::DirEntry) -> bool {
    // Either manifest spelling locates the directory; choosing between them, and
    // refusing a directory with both, is the loader's job.
    entry.file_type().is_ok_and(|kind| kind.is_dir())
        && MANIFEST_FILENAMES.iter().any(|manifest| {
            std::fs::symlink_metadata(entry.path().join(manifest)).is_ok_and(|meta| meta.is_file())
        })
        && !crate::payload::manifest_name(&entry.path())
            .is_ok_and(|name| entry.file_name() != name.as_str())
}

/// What to do about the link that `name` is in the store. It does not say where
/// the link leads.
pub fn unused_link(name: &str) -> String {
    format!(
        "{name} is a link in the Extension store and is not used. Copy the folder there, or make \
         the whole store a link."
    )
}

/// What a refusal says at its end when `store` does not find `references`:
/// [`unused_link`] for each that is a link there, nothing for the others.
pub fn link_note<'a, S>(store: &S, references: impl IntoIterator<Item = &'a str>) -> String
where
    S: ExtensionStore + ?Sized,
{
    let links = store.unused_links();
    let notes: Vec<String> = references
        .into_iter()
        .filter_map(ref_name)
        .filter(|name| links.contains(name))
        .map(|name| unused_link(&name))
        .collect();
    if notes.is_empty() {
        String::new()
    } else {
        format!(". {}", notes.join(" "))
    }
}

/// The Extension name of a `name[@version]` reference, `None` when it is not one.
pub fn ref_name(reference: &str) -> Option<String> {
    reference.parse::<ExtensionRef>().ok().map(|parsed| parsed.name)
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
