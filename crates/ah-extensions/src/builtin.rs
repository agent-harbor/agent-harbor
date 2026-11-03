// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! **Built-in Extensions** (`specs/Extensions.md` §"Built-in Extensions";
//! Enabled-Practices EP1).
//!
//! Agent Harbor ships Extensions inside ah-lib, under `extensions/<name>/`
//! (a manifest plus its payload), addressable as `ah-lib://extensions/<name>`.
//! This module resolves them:
//!
//! - **Through the overlay chain.** Each built-in is a directory, resolved
//!   *whole* from one tier — the overlay's directory, else the base's, else the
//!   files compiled into the binary ([`ah_lib_loader::AhLib::resolve_dir`]) — so
//!   an overlay replaces a built-in, or adds one, like any other ah-lib asset,
//!   and one tier's manifest never describes another tier's payload.
//! - **Installed by default.** A built-in resolves by name wherever an
//!   installed Extension does ([`LayeredExtensionStore`]), without an
//!   `ah extensions add`. An Extension installed into the store under the same
//!   name shadows the built-in; the built-in then contributes nothing.
//! - **Contributing their default enablement.** A built-in's manifest may
//!   declare `default_enabled`; [`BuiltinCatalog::default_enablement_layer`]
//!   turns those declarations into one configuration layer at
//!   [`config_core::Scope::BuiltIn`], the lowest precedence of all, so every
//!   configured scope overrides it, pins bind over it, and
//!   `ah config extensions.<name>.enabled --explain` reports it as a layer.
//!
//! # Which ah-lib
//!
//! A built-in may carry MCP servers or credentials and be enabled by default,
//! so the chain it resolves through is chosen by trusted configuration only
//! ([`trusted_ah_lib`]): a cloned repository's `.agents/config.toml` setting
//! `ah-lib.overlay-path` cannot substitute a built-in.
//!
//! # The embedded tier on disk
//!
//! The payload loader reads a real directory through held handles
//! ([`crate::load_extra`]), so an embedded built-in is written once to a
//! content-addressed cache directory (`$AH_HOME/cache/builtin-extensions/<hash>/<name>`)
//! when something needs its payload. Its manifest alone is read straight from
//! the embedded bytes, so computing the default-enablement layer — which every
//! configuration resolution does — writes nothing.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use ah_config_types::extensions::{
    EXTENSION_MANIFEST_FILENAME, LEGACY_EXTRA_MANIFEST_FILENAME, select_manifest_filename,
};
use ah_lib_loader::{AhLib, AssetDir, AssetTier};
use anyhow::{Context, Result, bail};
use serde_json::{Map, Value as J};

use crate::schema::{ExtraManifest, WORKSPACE_TEMPLATE_CATEGORY};
use crate::store::ExtensionStore;

/// The ah-lib category built-in Extensions live under.
pub const BUILTIN_CATEGORY: &str = "extensions";

/// The fragment label the default-enablement layer carries, so provenance
/// names it (`ah config <key> --explain`).
pub const BUILTIN_DEFAULTS_LABEL: &str = "built-in Extension defaults";

/// The `ah-lib://` reference of the built-in named `name`.
pub fn builtin_reference(name: &str) -> String {
    format!("ah-lib://{BUILTIN_CATEGORY}/{name}")
}

/// Where a built-in's files are.
#[derive(Debug, Clone)]
enum Location {
    /// A directory on disk (the overlay's or the base's).
    Directory(PathBuf),
    /// Files compiled into the binary, by relative path.
    Embedded(Vec<(String, Vec<u8>)>),
}

/// One resolved built-in Extension.
#[derive(Debug, Clone)]
pub struct BuiltinExtension {
    /// The Extension name (its directory name and manifest `name`).
    pub name: String,
    /// The overlay-chain tier it resolved from.
    pub tier: AssetTier,
    /// The parsed, validated manifest.
    pub manifest: ExtraManifest,
    location: Location,
}

impl BuiltinExtension {
    /// The `ah-lib://extensions/<name>` reference.
    pub fn reference(&self) -> String {
        builtin_reference(&self.name)
    }

    /// The default enablement the manifest declares, if it declares one.
    pub fn default_enabled(&self) -> Option<bool> {
        self.manifest.default_enabled
    }

    /// A directory holding this built-in's manifest and payload, for
    /// [`crate::load_extra`]: the overlay's or base's own directory, or — for
    /// an embedded built-in — its content-addressed copy under `cache_root`,
    /// written on first use.
    pub fn materialize(&self, cache_root: &Path) -> Result<PathBuf> {
        match &self.location {
            Location::Directory(path) => Ok(path.clone()),
            Location::Embedded(files) => materialize_embedded(&self.name, files, cache_root),
        }
    }
}

/// The built-in Extensions one overlay chain resolves, plus any that could not
/// be read (reported, never silently dropped).
#[derive(Debug, Clone, Default)]
pub struct BuiltinCatalog {
    entries: BTreeMap<String, BuiltinExtension>,
    problems: Vec<String>,
    cache_root: Option<PathBuf>,
}

impl BuiltinCatalog {
    /// Resolve every built-in under `extensions/` in `ah_lib`'s chain.
    ///
    /// A built-in whose manifest is missing, ambiguous (`extension.toml` and
    /// `extra.toml` both present), unparsable, invalid, or named differently
    /// from its directory is left out and recorded in [`Self::problems`].
    pub fn discover(ah_lib: &AhLib) -> Self {
        let mut catalog = Self {
            cache_root: default_cache_root(),
            ..Self::default()
        };
        for name in ah_lib.list_subdirs(BUILTIN_CATEGORY) {
            let relative = format!("{BUILTIN_CATEGORY}/{name}");
            let Some(dir) = ah_lib.resolve_dir(&relative) else {
                continue;
            };
            match read_builtin(&name, dir) {
                Ok(entry) => {
                    catalog.entries.insert(name, entry);
                }
                Err(error) => catalog.problems.push(format!(
                    "built-in Extension {}: {error:#}",
                    builtin_reference(&name)
                )),
            }
        }
        catalog
    }

    /// Use `root` for the embedded built-ins' on-disk copies instead of
    /// `$AH_HOME/cache/builtin-extensions`.
    pub fn with_cache_root(mut self, root: PathBuf) -> Self {
        self.cache_root = Some(root);
        self
    }

    /// Every resolved built-in, by name.
    pub fn entries(&self) -> impl Iterator<Item = &BuiltinExtension> {
        self.entries.values()
    }

    /// The built-in named `name`, if any.
    pub fn get(&self, name: &str) -> Option<&BuiltinExtension> {
        self.entries.get(name)
    }

    /// The built-in Workspace Templates (`categories = ["workspace-template"]`),
    /// by name. Ignores installed Extensions; use
    /// [`LayeredExtensionStore::list_by_category`] for the shadowed view.
    pub fn workspace_templates(&self) -> impl Iterator<Item = &BuiltinExtension> {
        self.entries()
            .filter(|entry| entry.manifest.has_category(WORKSPACE_TEMPLATE_CATEGORY))
    }

    /// The built-ins that could not be read, one line each.
    pub fn problems(&self) -> &[String] {
        &self.problems
    }

    /// The directory of built-in `name` for the payload loader, materializing
    /// an embedded one on first use. `Ok(None)` when there is no such
    /// built-in.
    pub fn materialized_dir(&self, name: &str) -> Result<Option<PathBuf>> {
        let Some(entry) = self.entries.get(name) else {
            return Ok(None);
        };
        let root = self
            .cache_root
            .clone()
            .context("no Agent Harbor configuration directory to hold built-in Extensions")?;
        entry.materialize(&root).map(Some)
    }

    /// The default-enablement document: `extensions.<name>.enabled` for every
    /// built-in that declares `default_enabled` and is not shadowed by an
    /// Extension of the same name in `installed` (an installed copy replaces
    /// the built-in, so the built-in's default is not its default). `None`
    /// when no built-in contributes a key.
    pub fn default_enablement_document(&self, installed: &dyn ExtensionStore) -> Option<J> {
        let mut extensions = Map::new();
        for entry in self.entries.values() {
            let Some(enabled) = entry.default_enabled() else {
                continue;
            };
            if installed.extension_dir(&entry.name).is_some() {
                continue;
            }
            let mut fields = Map::new();
            fields.insert("enabled".to_string(), J::Bool(enabled));
            extensions.insert(entry.name.clone(), J::Object(fields));
        }
        (!extensions.is_empty()).then(|| {
            J::Object(Map::from_iter([(
                "extensions".to_string(),
                J::Object(extensions),
            )]))
        })
    }

    /// [`Self::default_enablement_document`] as an injectable configuration
    /// layer at [`config_core::Scope::BuiltIn`].
    pub fn default_enablement_layer(
        &self,
        installed: &dyn ExtensionStore,
    ) -> Option<config_core::InjectedLayer> {
        self.default_enablement_document(installed).map(|document| {
            config_core::InjectedLayer::with_fragment(
                config_core::Scope::BuiltIn,
                document,
                BUILTIN_DEFAULTS_LABEL,
            )
        })
    }
}

/// An [`ExtensionStore`] over installed Extensions and the built-ins: an
/// installed Extension wins, a built-in answers for any name the store does
/// not hold ("installed by default").
pub struct LayeredExtensionStore<'a> {
    installed: &'a dyn ExtensionStore,
    builtins: &'a BuiltinCatalog,
}

impl<'a> LayeredExtensionStore<'a> {
    /// Layer `builtins` under `installed`.
    pub fn new(installed: &'a dyn ExtensionStore, builtins: &'a BuiltinCatalog) -> Self {
        Self {
            installed,
            builtins,
        }
    }
}

/// Where an Extension found by [`LayeredExtensionStore::list_by_category`]
/// came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExtensionSource {
    /// Installed in the store, at this directory (shadows any built-in).
    Installed(PathBuf),
    /// A built-in resolved from this overlay-chain tier.
    Builtin(AssetTier),
}

/// One Extension carrying a category, with its validated manifest.
#[derive(Debug, Clone)]
pub struct CategorizedExtension {
    /// The Extension name.
    pub name: String,
    /// The parsed, validated manifest.
    pub manifest: ExtraManifest,
    /// Whether it is installed or built in.
    pub source: ExtensionSource,
}

/// The result of listing a category: the Extensions found, plus every
/// installed or built-in Extension whose manifest could not be read (reported,
/// never silently dropped).
#[derive(Debug, Clone, Default)]
pub struct CategoryListing {
    /// The matching Extensions, sorted by name.
    pub entries: Vec<CategorizedExtension>,
    /// One line per unreadable Extension.
    pub problems: Vec<String>,
}

impl LayeredExtensionStore<'_> {
    /// Every Extension carrying `category`, installed ones first by shadowing:
    /// an installed Extension replaces a built-in of the same name *whether or
    /// not it carries the category* (it is what the name resolves to), so a
    /// shadowed built-in never appears. An installed manifest that cannot be
    /// read still shadows the built-in and is reported in
    /// [`CategoryListing::problems`].
    pub fn list_by_category(&self, category: &str) -> CategoryListing {
        let mut listing = CategoryListing::default();
        let installed_names = self.installed.extension_names();
        for name in &installed_names {
            let Some(dir) = self.installed.extension_dir(name) else {
                continue;
            };
            match read_installed_manifest(&dir) {
                Ok(manifest) if manifest.has_category(category) => {
                    listing.entries.push(CategorizedExtension {
                        name: name.clone(),
                        manifest,
                        source: ExtensionSource::Installed(dir),
                    });
                }
                Ok(_) => {}
                Err(error) => listing.problems.push(format!(
                    "installed Extension {name} ({}): {error:#}",
                    dir.display()
                )),
            }
        }
        for entry in self.builtins.entries() {
            if installed_names.contains(&entry.name) || !entry.manifest.has_category(category) {
                continue;
            }
            listing.entries.push(CategorizedExtension {
                name: entry.name.clone(),
                manifest: entry.manifest.clone(),
                source: ExtensionSource::Builtin(entry.tier),
            });
        }
        // A built-in that failed discovery is surfaced here too, so a broken
        // template is visible to a `templates list`, not only to `discover`.
        listing.problems.extend(self.builtins.problems().iter().cloned());
        listing.entries.sort_by(|a, b| a.name.cmp(&b.name));
        listing
    }
}

/// Read and validate an installed Extension's manifest.
fn read_installed_manifest(dir: &Path) -> Result<ExtraManifest> {
    let path = ah_config_types::extensions::discover_manifest_in(dir)
        .map_err(|error| anyhow::anyhow!("{error}"))?
        .with_context(|| format!("no manifest in {}", dir.display()))?;
    let text =
        std::fs::read_to_string(&path).with_context(|| format!("read {}", path.display()))?;
    let manifest: ExtraManifest = toml::from_str(&text).context("parse the manifest")?;
    manifest.validate()?;
    Ok(manifest)
}

impl ExtensionStore for LayeredExtensionStore<'_> {
    fn extension_names(&self) -> Vec<String> {
        let mut names: std::collections::BTreeSet<String> =
            self.installed.extension_names().into_iter().collect();
        names.extend(self.builtins.entries().map(|entry| entry.name.clone()));
        names.into_iter().collect()
    }

    fn extension_dir(&self, name: &str) -> Option<PathBuf> {
        if let Some(dir) = self.installed.extension_dir(name) {
            return Some(dir);
        }
        match self.builtins.materialized_dir(name) {
            Ok(dir) => dir,
            Err(error) => {
                tracing::warn!(
                    extension = name,
                    error = %format!("{error:#}"),
                    "built-in Extension could not be materialized"
                );
                None
            }
        }
    }
}

/// An owning [`ExtensionStore`]: the installed store with the built-ins of one
/// ah-lib chain beneath it — what every launch, listing and management path
/// resolves Extension names in. `Send + Sync`, so the server can hold it across
/// awaits.
pub struct InstalledWithBuiltins {
    installed: crate::store::DirExtensionStore,
    builtins: BuiltinCatalog,
}

impl InstalledWithBuiltins {
    /// The installed store over `installed_roots` (highest priority first) with
    /// the built-ins `ah_lib` resolves beneath it.
    pub fn new(installed_roots: Vec<PathBuf>, ah_lib: &AhLib) -> Self {
        Self {
            installed: crate::store::DirExtensionStore::new(installed_roots),
            builtins: BuiltinCatalog::discover(ah_lib),
        }
    }

    /// [`Self::new`] with the built-ins of the default chain: the packaged
    /// ah-lib (`AH_LIB_DIR`, `AH_RUNTIME_ROOT`) or the embedded assets, with no
    /// overlay — what a process with no ah-lib configuration of its own (the
    /// REST server) resolves.
    pub fn with_default_ah_lib(installed_roots: Vec<PathBuf>) -> Self {
        Self::new(installed_roots, &AhLib::new_quiet(None, None))
    }

    /// The installed store alone.
    pub fn installed(&self) -> &crate::store::DirExtensionStore {
        &self.installed
    }

    /// The built-in catalog.
    pub fn builtins(&self) -> &BuiltinCatalog {
        &self.builtins
    }

    /// The default-enablement layer of the built-ins not shadowed by an
    /// installed Extension ([`BuiltinCatalog::default_enablement_layer`]).
    pub fn default_enablement_layer(&self) -> Option<config_core::InjectedLayer> {
        self.builtins.default_enablement_layer(&self.installed)
    }
}

impl ExtensionStore for InstalledWithBuiltins {
    fn extension_names(&self) -> Vec<String> {
        LayeredExtensionStore::new(&self.installed, &self.builtins).extension_names()
    }

    fn extension_dir(&self, name: &str) -> Option<PathBuf> {
        LayeredExtensionStore::new(&self.installed, &self.builtins).extension_dir(name)
    }
}

/// The ah-lib chain built-in Extensions resolve through, chosen by **trusted**
/// configuration only.
///
/// `ah-lib.path` and `ah-lib.overlay-path` are honoured only when the layer
/// that set them is not untrusted (`config_core::Provenance::trust_tier`): the
/// in-tree repository files, and a workspace file not at its enrolled
/// revision, cannot redirect where built-ins come from. A packaged ah-lib
/// (`AH_LIB_DIR`, `AH_RUNTIME_ROOT`) is discovered as for every other asset.
pub fn trusted_ah_lib(resolved: &J, provenance: &config_core::provenance::Provenance) -> AhLib {
    let trusted_path = |key: &str| -> Option<PathBuf> {
        let scope = provenance.winner.get(key)?;
        if provenance.trust_tier(*scope)
            == ah_config_types::policy_floor::ConfigScopeTier::Untrusted
        {
            tracing::warn!(
                key,
                scope = scope.policy_tag(),
                "ignoring an untrusted layer's ah-lib location for built-in Extensions"
            );
            return None;
        }
        let mut node = resolved;
        for part in key.split('.') {
            node = node.get(part)?;
        }
        node.as_str().filter(|s| !s.is_empty()).map(PathBuf::from)
    };
    AhLib::new_quiet(
        trusted_path("ah-lib.path"),
        trusted_path("ah-lib.overlay-path"),
    )
}

/// `$AH_HOME/cache/builtin-extensions`, or `None` without a configuration
/// directory.
fn default_cache_root() -> Option<PathBuf> {
    ah_core::ah_base_config_dir().map(|base| base.join("cache").join("builtin-extensions"))
}

/// Read and validate one built-in's manifest from wherever it resolved.
fn read_builtin(name: &str, dir: AssetDir) -> Result<BuiltinExtension> {
    let tier = dir.tier();
    let (manifest_text, location) = match dir {
        AssetDir::Filesystem { path, .. } => {
            let manifest_path = ah_config_types::extensions::discover_manifest_in(&path)
                .map_err(|error| anyhow::anyhow!("{error}"))?
                .with_context(|| format!("no manifest in {}", path.display()))?;
            let text = std::fs::read_to_string(&manifest_path)
                .with_context(|| format!("read {}", manifest_path.display()))?;
            (text, Location::Directory(path))
        }
        AssetDir::Embedded(files) => {
            let present = |file: &str| files.iter().any(|(path, _)| path == file);
            let chosen = select_manifest_filename(
                present(EXTENSION_MANIFEST_FILENAME),
                present(LEGACY_EXTRA_MANIFEST_FILENAME),
            )
            .map_err(|error| anyhow::anyhow!("{error}"))?
            .context("no manifest among the embedded files")?;
            let bytes = &files
                .iter()
                .find(|(path, _)| path == chosen)
                .expect("the chosen manifest is present")
                .1;
            let text = String::from_utf8(bytes.clone()).context("the manifest is not UTF-8")?;
            (text, Location::Embedded(files))
        }
    };
    let manifest: ExtraManifest = toml::from_str(&manifest_text).context("parse the manifest")?;
    manifest.validate()?;
    if manifest.name != name {
        bail!(
            "its manifest is named '{}', but a built-in's manifest name must match its directory",
            manifest.name
        );
    }
    Ok(BuiltinExtension {
        name: name.to_string(),
        tier,
        manifest,
        location,
    })
}

/// Write an embedded built-in to `<cache_root>/<content hash>/<name>` unless
/// that copy already exists, and return it. The hash covers every path and
/// byte, so a copy is never stale: a binary with other embedded bytes writes
/// another directory. The copy is assembled under a temporary name and moved
/// into place, so a reader never sees a half-written one.
fn materialize_embedded(
    name: &str,
    files: &[(String, Vec<u8>)],
    cache_root: &Path,
) -> Result<PathBuf> {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"ah.builtin-extension.v1");
    hasher.update(name.as_bytes());
    for (path, bytes) in files {
        hasher.update(&(path.len() as u64).to_le_bytes());
        hasher.update(path.as_bytes());
        hasher.update(&(bytes.len() as u64).to_le_bytes());
        hasher.update(bytes);
    }
    let digest = hasher.finalize().to_hex().to_string();
    let target_parent = cache_root.join(&digest[..32]);
    let target = target_parent.join(name);
    if target.is_dir() {
        return Ok(target);
    }
    std::fs::create_dir_all(cache_root)
        .with_context(|| format!("create {}", cache_root.display()))?;
    let staging = tempfile::Builder::new()
        .prefix(".staging-")
        .tempdir_in(cache_root)
        .with_context(|| format!("stage a built-in Extension in {}", cache_root.display()))?;
    let staged_dir = staging.path().join(name);
    for (relative, bytes) in files {
        // Every component must be a portable, non-traversing name. (Not
        // `validate_path`: that one also reserves the manifest filenames as
        // payload destinations, and this copy carries the manifest too.)
        for component in relative.split('/') {
            crate::payload::validate_component(component)
                .with_context(|| format!("embedded built-in file '{relative}'"))?;
        }
        let path = staged_dir.join(relative);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("create {}", parent.display()))?;
        }
        std::fs::write(&path, bytes).with_context(|| format!("write {}", path.display()))?;
    }
    match std::fs::rename(staging.path(), &target_parent) {
        Ok(()) => {
            // The staging directory now lives at its final name; forget it so
            // dropping the guard does not delete it.
            let _ = staging.keep();
        }
        // Another process won the race: its copy has the same content.
        Err(_) if target.is_dir() => {}
        Err(error) => {
            return Err(error).with_context(|| {
                format!("move a built-in Extension into {}", target_parent.display())
            });
        }
    }
    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::DirExtensionStore;

    fn write_builtin(root: &Path, name: &str, default_enabled: Option<bool>) {
        let dir = root.join(BUILTIN_CATEGORY).join(name);
        std::fs::create_dir_all(dir.join("skills")).unwrap();
        let default =
            default_enabled.map(|b| format!("default_enabled = {b}\n")).unwrap_or_default();
        std::fs::write(
            dir.join(EXTENSION_MANIFEST_FILENAME),
            format!(
                "name = \"{name}\"\nversion = \"1.0.0\"\ndescription = \"built-in {name}\"\n\
                 {default}[[skills]]\npath = \"skills/{name}.md\"\n"
            ),
        )
        .unwrap();
        std::fs::write(dir.join("skills").join(format!("{name}.md")), "# skill\n").unwrap();
    }

    #[test]
    fn test_overlay_builtins_contribute_declared_defaults_unless_shadowed() {
        let overlay = tempfile::tempdir().unwrap();
        write_builtin(overlay.path(), "on-by-default", Some(true));
        write_builtin(overlay.path(), "off-by-default", Some(false));
        write_builtin(overlay.path(), "undeclared", None);
        let catalog = BuiltinCatalog::discover(&AhLib::new(None, Some(overlay.path().into())));
        assert!(catalog.problems().is_empty(), "{:?}", catalog.problems());
        assert_eq!(
            catalog.get("on-by-default").unwrap().tier,
            AssetTier::Overlay
        );

        let empty = tempfile::tempdir().unwrap();
        let none_installed = DirExtensionStore::new(vec![empty.path().to_path_buf()]);
        assert_eq!(
            catalog.default_enablement_document(&none_installed),
            Some(serde_json::json!({ "extensions": {
                "on-by-default": { "enabled": true },
                "off-by-default": { "enabled": false }
            }}))
        );

        // An installed copy of the same name shadows the built-in and its default.
        let installed = tempfile::tempdir().unwrap();
        write_builtin(installed.path(), "on-by-default", None);
        let store = DirExtensionStore::new(vec![installed.path().join(BUILTIN_CATEGORY)]);
        assert_eq!(
            catalog.default_enablement_document(&store),
            Some(serde_json::json!({ "extensions": { "off-by-default": { "enabled": false } } }))
        );
        let layered = LayeredExtensionStore::new(&store, &catalog);
        assert_eq!(
            layered.extension_dir("on-by-default"),
            Some(installed.path().join(BUILTIN_CATEGORY).join("on-by-default"))
        );
        assert_eq!(
            layered.extension_dir("undeclared"),
            Some(overlay.path().join(BUILTIN_CATEGORY).join("undeclared"))
        );
        assert_eq!(layered.extension_dir("nowhere"), None);
    }

    /// Writes a minimal valid Workspace Template Extension `name` under
    /// `<dir>/<name>` (`dir` is an ah-lib `extensions/` directory or an
    /// installed-store root).
    fn write_template(dir: &Path, name: &str, title: &str) {
        let dir = dir.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join(EXTENSION_MANIFEST_FILENAME),
            format!(
                "name = \"{name}\"\nversion = \"1.0.0\"\ndescription = \"{title}\"\n\
                 categories = [\"workspace-template\"]\n\
                 [workspace_template]\nautonomy_mode = \"department-owner\"\n"
            ),
        )
        .unwrap();
    }

    // No mocks: real directories, the real overlay chain and the real stores.
    #[test]
    fn test_layered_store_filters_workspace_template_category() {
        let overlay = tempfile::tempdir().unwrap();
        let ext = overlay.path().join(BUILTIN_CATEGORY);
        write_template(&ext, "tpl-a", "built-in a");
        write_template(&ext, "tpl-b", "built-in b");
        // Same overlay, a non-template built-in: must not be listed.
        write_builtin(overlay.path(), "plain", None);
        let catalog = BuiltinCatalog::discover(&AhLib::new(None, Some(overlay.path().into())));
        assert!(catalog.problems().is_empty(), "{:?}", catalog.problems());
        let names: Vec<_> = catalog.workspace_templates().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["tpl-a", "tpl-b"]);

        // Installed: a new template, an override of tpl-b,
        // and one with a broken manifest.
        let installed = tempfile::tempdir().unwrap();
        write_template(installed.path(), "tpl-b", "installed b");
        write_template(installed.path(), "tpl-c", "installed c");
        std::fs::create_dir_all(installed.path().join("tpl-bad")).unwrap();
        std::fs::write(
            installed.path().join("tpl-bad").join(EXTENSION_MANIFEST_FILENAME),
            "name = \"tpl-bad\"\nversion = \"1\"\ndescription = \"d\"\n\
             categories = [\"workspace-template\"]\n",
        )
        .unwrap();
        let store = DirExtensionStore::new(vec![installed.path().to_path_buf()]);
        let layered = LayeredExtensionStore::new(&store, &catalog);
        let listing = layered.list_by_category("workspace-template");

        let seen: Vec<_> = listing
            .entries
            .iter()
            .map(|e| (e.name.as_str(), e.manifest.description.as_str()))
            .collect();
        assert_eq!(
            seen,
            [
                ("tpl-a", "built-in a"),
                ("tpl-b", "installed b"),
                ("tpl-c", "installed c"),
            ],
            "built-ins listed, installed tpl-b shadows the built-in, tpl-c is added"
        );
        assert_eq!(
            listing.entries[0].source,
            ExtensionSource::Builtin(AssetTier::Overlay)
        );
        assert!(matches!(
            listing.entries[1].source,
            ExtensionSource::Installed(_)
        ));
        // The broken installed manifest is reported, not dropped silently.
        assert!(
            listing.problems.iter().any(|p| p.contains("tpl-bad")),
            "{:?}",
            listing.problems
        );
        // Another category lists nothing; `plain` has no category at all.
        assert!(layered.list_by_category("practice").entries.is_empty());
        // The layered store resolves both layers by name.
        assert!(layered.extension_names().contains(&"plain".to_string()));
        assert!(layered.extension_names().contains(&"tpl-c".to_string()));
    }
    #[test]
    fn test_embedded_builtin_materializes_once_into_a_content_addressed_copy() {
        let cache = tempfile::tempdir().unwrap();
        let catalog = BuiltinCatalog::discover(&AhLib::embedded())
            .with_cache_root(cache.path().to_path_buf());
        let figma = catalog.get("figma-wireframing").expect("the shipped built-in resolves");
        assert_eq!(figma.tier, AssetTier::Embedded);
        assert_eq!(
            figma.default_enabled(),
            None,
            "figma-wireframing is not on by default"
        );
        let first = catalog.materialized_dir("figma-wireframing").unwrap().unwrap();
        let loaded = crate::load_extra(&first).expect("the materialized copy loads");
        assert_eq!(loaded.name(), "figma-wireframing");
        let second = catalog.materialized_dir("figma-wireframing").unwrap().unwrap();
        assert_eq!(first, second, "the copy is reused");
        let staging: Vec<_> = std::fs::read_dir(cache.path())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with(".staging-"))
            .collect();
        assert!(staging.is_empty(), "no staging directory is left behind");
    }

    #[test]
    fn test_a_broken_or_misnamed_builtin_is_reported_not_dropped_silently() {
        let overlay = tempfile::tempdir().unwrap();
        write_builtin(overlay.path(), "good", None);
        let misnamed = overlay.path().join(BUILTIN_CATEGORY).join("dir-name");
        std::fs::create_dir_all(&misnamed).unwrap();
        std::fs::write(
            misnamed.join(EXTENSION_MANIFEST_FILENAME),
            "name = \"other\"\nversion = \"1\"\ndescription = \"d\"\n",
        )
        .unwrap();
        let reserved = overlay.path().join(BUILTIN_CATEGORY).join("default");
        std::fs::create_dir_all(&reserved).unwrap();
        std::fs::write(
            reserved.join(EXTENSION_MANIFEST_FILENAME),
            "name = \"default\"\nversion = \"1\"\ndescription = \"d\"\n",
        )
        .unwrap();
        let catalog = BuiltinCatalog::discover(&AhLib::new(None, Some(overlay.path().into())));
        assert!(catalog.get("good").is_some());
        assert!(catalog.get("dir-name").is_none() && catalog.get("default").is_none());
        let problems = catalog.problems().join("\n");
        assert!(
            problems.contains("ah-lib://extensions/dir-name"),
            "{problems}"
        );
        assert!(problems.contains("reserved"), "{problems}");
    }
}
