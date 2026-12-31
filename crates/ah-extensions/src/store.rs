// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The on-disk Extension store: where an Extension's source tree (`extension.toml`, or
//! the legacy `extra.toml`, plus its payload) lives, and how a reference name
//! resolves to its directory.
//!
//! Shared by the launch path, the `ah extensions` CLI, and the REST server so the
//! store contract has one definition.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use ah_config_types::extensions::MANIFEST_FILENAMES;

use crate::{ExtensionError, ExtensionRef, is_extension_name};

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

    /// Why this store cannot tell whether it holds the Extension `name`: a root
    /// or the entry of that name cannot be read. `None` when it can tell.
    fn cannot_tell(&self, _name: &str) -> Option<ExtensionError> {
        None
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
/// another name. [`DirExtensionStore::find`] is the one search for a folder, and
/// says so when an entry of the name is there and is not used.
pub struct DirExtensionStore {
    roots: Vec<PathBuf>,
}

impl DirExtensionStore {
    /// Build a store searching the given roots (highest priority first).
    pub fn new(roots: Vec<PathBuf>) -> Self {
        Self { roots }
    }

    /// The folder of the installed Extension `name`, `None` when no root has an
    /// entry of that name, or only a folder without a manifest. The store and the
    /// reader of an installed manifest both search with this.
    ///
    /// The first root that holds the Extension decides; an entry passed over
    /// hides no later root's, and one that cannot be read ends the search.
    ///
    /// # Errors
    ///
    /// [`ExtensionError::PassedOver`] when no root holds the Extension and one
    /// has an entry of that name that is not used, and for what is not an
    /// Extension's name; the text says what to do about the entry.
    /// [`ExtensionError::Io`] when a root or its entry cannot be read: what it
    /// holds is not known.
    pub fn find(&self, name: &str) -> Result<Option<PathBuf>, ExtensionError> {
        if !is_extension_name(name) {
            return Err(ExtensionError::PassedOver(format!(
                "{name:?} is not the name of an Extension. If the Extension store has an entry of \
                 that name, it is not used: delete it there."
            )));
        }
        let mut passed_over = None;
        for root in &self.roots {
            match look(root, name)? {
                Found::Extension(dir) => return Ok(Some(dir)),
                Found::PassedOver(why) => {
                    passed_over.get_or_insert(why);
                }
                Found::Nothing => {}
            }
        }
        match passed_over {
            Some(why) => Err(ExtensionError::PassedOver(why)),
            None => Ok(None),
        }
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
        self.find(name).ok().flatten()
    }

    fn extension_names(&self) -> Vec<String> {
        let mut names = std::collections::BTreeSet::new();
        for root in &self.roots {
            for entry in entries(root) {
                let Ok(name) = entry.file_name().into_string() else {
                    continue;
                };
                // The same search as `extension_dir`, so a listed name always resolves.
                if !names.contains(&name) && self.extension_dir(&name).is_some() {
                    names.insert(name);
                }
            }
        }
        names.into_iter().collect()
    }

    fn cannot_tell(&self, name: &str) -> Option<ExtensionError> {
        self.find(name).err().filter(|error| matches!(error, ExtensionError::Io { .. }))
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

/// What a store root has under an Extension's name.
enum Found {
    /// The Extension's folder.
    Extension(PathBuf),
    /// An entry that is not used, and why.
    PassedOver(String),
    /// No entry, or a folder without a manifest.
    Nothing,
}

/// What the store root `root` has under `name`. A root that is not there has
/// nothing.
fn look(root: &Path, name: &str) -> Result<Found, ExtensionError> {
    let listed = match std::fs::read_dir(root) {
        Ok(listed) => listed,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Found::Nothing),
        Err(error) => return Err(unreadable(root, error)),
    };
    for entry in listed {
        let entry = entry.map_err(|error| unreadable(root, error))?;
        if entry.file_name() == name {
            return look_at(&entry, name);
        }
    }
    // No entry is spelled so. A filesystem that does not tell upper from lower
    // case may have one all the same.
    let path = root.join(name);
    match std::fs::symlink_metadata(&path) {
        Ok(_) => Ok(Found::PassedOver(format!(
            "{name} has another spelling in the Extension store and is not used. Rename the entry \
             there, or delete it."
        ))),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(Found::Nothing),
        Err(error) => Err(unreadable(&path, error)),
    }
}

/// What the entry `entry` of a store root is for the Extension `name`: its
/// folder when it is a folder itself, not a link to one, with a manifest of that
/// name that is a file, not a link to one. A folder whose manifest does not load
/// is the Extension's too: the loader says what is wrong with it. What is no
/// folder and no link cannot be read as one.
fn look_at(entry: &std::fs::DirEntry, name: &str) -> Result<Found, ExtensionError> {
    let dir = entry.path();
    let kind = entry.file_type().map_err(|error| unreadable(&dir, error))?;
    if kind.is_symlink() {
        return Ok(Found::PassedOver(format!(
            "{} {}",
            unused_link(name),
            removal(name)
        )));
    }
    if !kind.is_dir() {
        return Err(unreadable(&dir, ErrorKind::NotADirectory.into()));
    }
    // Either manifest spelling locates the directory; choosing between them, and
    // refusing a directory with both, is the loader's job.
    let (mut file, mut other) = (false, false);
    for manifest in MANIFEST_FILENAMES.iter() {
        let path = dir.join(manifest);
        match std::fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_file() => file = true,
            Ok(_) => other = true,
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(unreadable(&path, error)),
        }
    }
    if !file {
        return Ok(if other {
            Found::PassedOver(format!(
                "{name} in the Extension store is no folder with a manifest file of its own and \
                 is not used. {}",
                removal(name)
            ))
        } else {
            Found::Nothing
        });
    }
    if crate::payload::manifest_name(&dir).is_ok_and(|named| named != name) {
        return Ok(Found::PassedOver(format!(
            "the folder {name} in the Extension store has a manifest of another name and is not \
             used. {}",
            removal(name)
        )));
    }
    Ok(Found::Extension(dir))
}

/// How the entry `name` of the store, which is not used, is removed: by hand.
fn removal(name: &str) -> String {
    format!("To remove it, delete {name} in the Extension store.")
}

/// The error of a path in the store that cannot be read.
fn unreadable(path: &Path, source: std::io::Error) -> ExtensionError {
    ExtensionError::Io {
        path: path.to_path_buf(),
        source,
    }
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
