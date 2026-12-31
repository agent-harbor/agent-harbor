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
//! ([`crate::load_extension`]), so an embedded built-in is written once to a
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

use crate::schema::{ExtensionManifest, WORKSPACE_TEMPLATE_CATEGORY};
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
    pub manifest: ExtensionManifest,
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
    /// [`crate::load_extension`]: the overlay's or base's own directory, or — for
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
    ///
    /// An embedded built-in is written under the cache root
    /// (`$AH_HOME/cache/builtin-extensions`). Where that cannot be written —
    /// `ah agent start` run inside `ah sandbox --mode static`, whose
    /// `$AH_HOME` is read-only — it is written under the user's private
    /// temporary root instead ([`private_temp_cache_root`]). A default-enabled
    /// built-in is in every launch's Extension set, so without the fallback
    /// such a launch would be refused for an Extension the user never chose.
    pub fn materialized_dir(&self, name: &str) -> Result<Option<PathBuf>> {
        let Some(entry) = self.entries.get(name) else {
            return Ok(None);
        };
        if matches!(entry.location, Location::Directory(_)) {
            return entry.materialize(Path::new("")).map(Some);
        }
        let primary = match &self.cache_root {
            Some(root) => match entry.materialize(root) {
                Ok(dir) => return Ok(Some(dir)),
                Err(error) => error,
            },
            None => anyhow::anyhow!(
                "no Agent Harbor configuration directory to hold built-in Extensions"
            ),
        };
        let fallback = private_temp_cache_root()
            .and_then(|root| entry.materialize(&root))
            .with_context(|| {
                format!(
                    "built-in Extension {}: the cache could not be written ({primary:#}), nor \
                     the private temporary fallback",
                    builtin_reference(name)
                )
            })?;
        tracing::debug!(
            extension = name,
            cache_error = %format!("{primary:#}"),
            dir = %fallback.display(),
            "built-in Extension materialized in the private temporary fallback"
        );
        Ok(Some(fallback))
    }

    /// Write every embedded built-in's on-disk copy into the cache root now,
    /// answering one line per built-in that could not be written. A launcher
    /// about to run a workload whose `$AH_HOME` will be read-only (`ah sandbox
    /// --mode static -- ah agent start`) calls this from the trusted side, so
    /// the sandboxed `ah` finds the copies its launch resolves instead of
    /// failing to write them. Built-ins that resolve to a directory need no
    /// copy.
    pub fn materialize_embedded(&self) -> Vec<String> {
        let Some(root) = &self.cache_root else {
            return vec![
                "no Agent Harbor configuration directory to hold built-in Extensions".to_string(),
            ];
        };
        self.entries
            .values()
            .filter(|entry| matches!(entry.location, Location::Embedded(_)))
            .filter_map(|entry| {
                entry.materialize(root).err().map(|error| {
                    format!(
                        "built-in Extension {}: {error:#}",
                        builtin_reference(&entry.name)
                    )
                })
            })
            .collect()
    }

    /// The default-enablement document: `extensions.<name>.enabled` for every
    /// built-in that declares `default_enabled` and is not shadowed by an
    /// Extension of the same name in `installed` (an installed copy replaces
    /// the built-in, so the built-in's default is not its default). `None`
    /// when no built-in contributes a key. One of a name of which `installed`
    /// cannot tell whether it holds it ([`ExtensionStore::cannot_tell`])
    /// contributes none.
    pub fn default_enablement_document(&self, installed: &dyn ExtensionStore) -> Option<J> {
        let mut extensions = Map::new();
        for entry in self.entries.values() {
            let Some(enabled) = entry.default_enabled() else {
                continue;
            };
            if installed.extension_dir(&entry.name).is_some() {
                continue;
            }
            if let Some(error) = installed.cannot_tell(&entry.name) {
                tracing::warn!(
                    extension = %entry.name,
                    error = %error,
                    "the Extension store cannot be read for this Extension; the built-in of that \
                     name contributes no default"
                );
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
/// not hold ("installed by default"). Where the store cannot tell whether it
/// holds the name ([`ExtensionStore::cannot_tell`]), no built-in answers.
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
    pub manifest: ExtensionManifest,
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
            if let Some(error) = self.installed.cannot_tell(&entry.name) {
                listing.problems.push(format!("Extension {}: {error}", entry.name));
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

impl LayeredExtensionStore<'_> {
    /// The validated manifest `name` resolves to: the installed Extension's
    /// when the store holds one (it shadows a built-in of the same name,
    /// whatever its category), else the built-in's, else `None`.
    ///
    /// An installed manifest that cannot be read is an error rather than a
    /// fall-through to the built-in it shadows, so a broken override is never
    /// mistaken for the Extension it replaced. Unlike
    /// [`ExtensionStore::extension_dir`] this never writes an embedded
    /// built-in's payload to disk.
    pub fn manifest(&self, name: &str) -> Result<Option<ExtensionManifest>> {
        Ok(self.resolve(name)?.map(|(manifest, _)| manifest))
    }

    /// [`Self::manifest`], together with where the name resolved: an
    /// installed Extension (which shadows a built-in of the same name) or a
    /// built-in. The Connector Tool Gateway needs the source because a
    /// built-in connector's server is found only beside `ah`'s own executable
    /// (`specs/Department-SaaS-Connectors.md` § The connector server,
    /// decision S), while an installed Extension's command is resolved as
    /// usual.
    pub fn resolve(&self, name: &str) -> Result<Option<(ExtensionManifest, ExtensionSource)>> {
        if let Some(dir) = self.installed.extension_dir(name) {
            return read_installed_manifest(&dir)
                .map(|manifest| Some((manifest, ExtensionSource::Installed(dir.clone()))))
                .with_context(|| format!("installed Extension {name} ({})", dir.display()));
        }
        if let Some(error) = self.installed.cannot_tell(name) {
            return Err(error).with_context(|| format!("Extension {name}"));
        }
        Ok(self
            .builtins
            .get(name)
            .map(|entry| (entry.manifest.clone(), ExtensionSource::Builtin(entry.tier))))
    }
}

/// Read and validate an installed Extension's manifest.
fn read_installed_manifest(dir: &Path) -> Result<ExtensionManifest> {
    let path = ah_config_types::extensions::discover_manifest_in(dir)
        .map_err(|error| anyhow::anyhow!("{error}"))?
        .with_context(|| format!("no manifest in {}", dir.display()))?;
    let text =
        std::fs::read_to_string(&path).with_context(|| format!("read {}", path.display()))?;
    let manifest: ExtensionManifest = toml::from_str(&text).context("parse the manifest")?;
    manifest.validate()?;
    Ok(manifest)
}

impl ExtensionStore for LayeredExtensionStore<'_> {
    fn cannot_tell(&self, name: &str) -> Option<crate::ExtensionError> {
        self.installed.cannot_tell(name)
    }

    fn unused_links(&self) -> Vec<String> {
        self.installed.unused_links()
    }

    fn extension_names(&self) -> Vec<String> {
        let mut names: std::collections::BTreeSet<String> =
            self.installed.extension_names().into_iter().collect();
        names.extend(
            self.builtins
                .entries()
                .filter(|entry| self.installed.cannot_tell(&entry.name).is_none())
                .map(|entry| entry.name.clone()),
        );
        names.into_iter().collect()
    }

    fn extension_dir(&self, name: &str) -> Option<PathBuf> {
        if let Some(dir) = self.installed.extension_dir(name) {
            return Some(dir);
        }
        if let Some(error) = self.installed.cannot_tell(name) {
            tracing::warn!(
                extension = name,
                error = %error,
                "the Extension store cannot be read for this Extension; no built-in of that name \
                 is used in its place"
            );
            return None;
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

    /// The installed store with the built-ins beneath it, as a
    /// [`LayeredExtensionStore`]: the view that lists a category
    /// ([`LayeredExtensionStore::list_by_category`]) and answers a name's
    /// manifest ([`LayeredExtensionStore::manifest`]).
    pub fn layered(&self) -> LayeredExtensionStore<'_> {
        LayeredExtensionStore::new(&self.installed, &self.builtins)
    }

    /// The default-enablement layer of the built-ins not shadowed by an
    /// installed Extension ([`BuiltinCatalog::default_enablement_layer`]).
    pub fn default_enablement_layer(&self) -> Option<config_core::InjectedLayer> {
        self.builtins.default_enablement_layer(&self.installed)
    }
}

impl ExtensionStore for InstalledWithBuiltins {
    fn cannot_tell(&self, name: &str) -> Option<crate::ExtensionError> {
        self.installed.cannot_tell(name)
    }

    fn unused_links(&self) -> Vec<String> {
        self.installed.unused_links()
    }

    fn extension_names(&self) -> Vec<String> {
        LayeredExtensionStore::new(&self.installed, &self.builtins).extension_names()
    }

    fn extension_dir(&self, name: &str) -> Option<PathBuf> {
        LayeredExtensionStore::new(&self.installed, &self.builtins).extension_dir(name)
    }
}

/// Whether a configuration layer may set `ah-lib.path`, the ah-lib whose
/// scripts, loop driver and prompts ah uses: the person's own settings only,
/// never a repository's or a workspace's (`specs/Configuration.md`
/// § "`[ah-lib]` Section"). The workspace file does not count even at its
/// enrolled revision.
pub fn may_set_ah_lib_path(scope: config_core::Scope) -> bool {
    use config_core::Scope;
    // Every layer by name, so a layer added later is decided here, not
    // allowed by default.
    match scope {
        Scope::BuiltIn
        | Scope::System
        | Scope::Managed
        | Scope::DbOrg
        | Scope::DbTeam
        | Scope::User
        | Scope::Env
        | Scope::CliConfig
        | Scope::Flags => true,
        Scope::WorkspaceFile
        | Scope::DbWorkspace
        | Scope::Repo
        | Scope::DbRepo
        | Scope::RepoUser => false,
    }
}

/// The `ah-lib.path` that counts, for the CLI and the built-in Extensions
/// alike. `Ok` with the merged `value` when the layer that won may set the key
/// ([`may_set_ah_lib_path`]) and the value is absolute. Otherwise `Err` with the
/// value of the highest layer that may set it with an absolute path, and that
/// layer, if one did. A value whose layer nothing records does not count. A
/// relative path would name a directory in whichever checkout ah runs in.
pub fn counted_ah_lib_path(
    value: &str,
    provenance: &config_core::provenance::Provenance,
) -> Result<String, Option<(config_core::Scope, String)>> {
    const KEY: &str = "ah-lib.path";
    let absolute = |path: &str| Path::new(path).is_absolute();
    let winner = provenance.winner.get(KEY).copied();
    if winner.is_some_and(may_set_ah_lib_path) && absolute(value) {
        return Ok(value.to_string());
    }
    Err(provenance.changes.get(KEY).and_then(|history| {
        history.iter().rev().find_map(|(scope, set)| {
            set.as_str()
                .filter(|path| may_set_ah_lib_path(*scope) && absolute(path))
                .map(|path| (*scope, path.to_string()))
        })
    }))
}

/// The ah-lib chain built-in Extensions resolve through, chosen by **trusted**
/// configuration only.
///
/// `ah-lib.overlay-path` is honoured only when the layer that set it is not
/// untrusted (`config_core::Provenance::trust_tier`): the in-tree repository
/// files, and a workspace file not at its enrolled revision, cannot redirect
/// where built-ins come from. `ah-lib.path` is the one [`counted_ah_lib_path`]
/// chooses, as for the CLI. Each counts only as an absolute path. A packaged
/// ah-lib (`AH_LIB_DIR`, `AH_RUNTIME_ROOT`) is discovered as for every other
/// asset.
pub fn trusted_ah_lib(resolved: &J, provenance: &config_core::provenance::Provenance) -> AhLib {
    let base = resolved
        .get("ah-lib")
        .and_then(|table| table.get("path"))
        .and_then(J::as_str)
        .filter(|value| !value.is_empty())
        .and_then(|value| match counted_ah_lib_path(value, provenance) {
            Ok(path) => Some(PathBuf::from(path)),
            Err(instead) => {
                tracing::warn!(
                    value,
                    instead = instead.as_ref().map(|(_, path)| path.as_str()),
                    "not using ah-lib.path for built-in Extensions: not from the person's own \
                     settings, or not an absolute path"
                );
                instead.map(|(_, path)| PathBuf::from(path))
            }
        });
    let trusted_path = |key: &str| -> Option<PathBuf> {
        let scope = provenance.winner.get(key)?;
        let refused = provenance.trust_tier(*scope)
            == ah_config_types::policy_floor::ConfigScopeTier::Untrusted;
        if refused {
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
        node.as_str()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            // A relative one would name a directory in whichever checkout ah
            // runs in.
            .filter(|path| path.is_absolute())
    };
    AhLib::new_quiet(base, trusted_path("ah-lib.overlay-path"))
}

/// `$AH_HOME/cache/builtin-extensions`, or `None` without a configuration
/// directory.
fn default_cache_root() -> Option<PathBuf> {
    ah_core::ah_base_config_dir().map(|base| base.join("cache").join("builtin-extensions"))
}

/// The fallback cache root for embedded built-ins: a directory of the current
/// user's own under the temporary directory (`TMPDIR`, which a sandbox points
/// at a directory it can write), `ah-builtin-extensions-<uid>`.
///
/// The temporary directory is shared with other users, so on Unix the
/// directory is created `0700` and an existing one is used only when it is a
/// real directory (not a symbolic link) owned by this user and closed to
/// everyone else; anything else is refused rather than trusted to hold the
/// built-in a launch will run with. Its content is content-addressed like the
/// primary cache's, so concurrent launches share it.
fn private_temp_cache_root() -> Result<PathBuf> {
    let base = std::env::temp_dir();
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, PermissionsExt as _};
        // This process's effective uid, without `unsafe` (the crate forbids
        // it): the owner of an anonymous file it creates in the same directory.
        let uid = tempfile::tempfile_in(&base)
            .and_then(|probe| probe.metadata())
            .with_context(|| format!("create a file in {}", base.display()))?
            .uid();
        let root = base.join(format!("ah-builtin-extensions-{uid}"));
        match std::fs::DirBuilder::new().mode(0o700).create(&root) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => {
                return Err(error).with_context(|| format!("create {}", root.display()));
            }
        }
        let metadata = std::fs::symlink_metadata(&root)
            .with_context(|| format!("inspect {}", root.display()))?;
        if !metadata.is_dir() || metadata.uid() != uid || metadata.permissions().mode() & 0o077 != 0
        {
            bail!(
                "{} is not a private directory of this user (it must be a directory owned by \
                 uid {uid} with mode 0700), so built-in Extensions are not materialized there",
                root.display()
            );
        }
        Ok(root)
    }
    #[cfg(not(unix))]
    {
        // The Windows temporary directory is per user.
        let root = base.join("ah-builtin-extensions");
        std::fs::create_dir_all(&root).with_context(|| format!("create {}", root.display()))?;
        Ok(root)
    }
}

/// The most manifest texts [`parsed_manifest`] keeps. Each ah-lib tier
/// contributes one text per built-in; when an edited overlay brings this many,
/// the cache starts over rather than grow.
const MANIFEST_CACHE_CAPACITY: usize = 256;

/// What parsing one manifest text gave: the validated manifest, or the error's
/// chain of messages, outermost first.
type ParsedManifest = std::result::Result<ExtensionManifest, Vec<String>>;

/// The parsed manifests by their text. Every configuration resolution
/// discovers the built-ins, and parsing and validating their manifests was
/// most of its cost (a daemon resolves its configuration every few seconds),
/// while the texts rarely change. The text is the key, so an edited manifest
/// is parsed again; validation reads nothing but the manifest, so a text gives
/// the same result every time. Each text is parsed once, however many threads
/// discover it together: they wait on its one cell.
static MANIFEST_CACHE: std::sync::LazyLock<ManifestCells> =
    std::sync::LazyLock::new(Default::default);

/// One cell per manifest text, filled by the first thread to parse it.
type ManifestCells = std::sync::Mutex<
    std::collections::HashMap<String, std::sync::Arc<std::sync::OnceLock<ParsedManifest>>>,
>;

static MANIFEST_CACHE_HITS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static MANIFEST_CACHE_MISSES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// How the built-in manifests were read since the process started: `hits`
/// reused a parsed text, `misses` parsed one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ManifestCacheCounts {
    /// Reads served a manifest parsed before.
    pub hits: u64,
    /// Reads that parsed their manifest's text.
    pub misses: u64,
}

/// The built-in manifest cache's counts so far, for a periodic log line.
pub fn manifest_cache_counts() -> ManifestCacheCounts {
    use std::sync::atomic::Ordering;
    ManifestCacheCounts {
        hits: MANIFEST_CACHE_HITS.load(Ordering::Relaxed),
        misses: MANIFEST_CACHE_MISSES.load(Ordering::Relaxed),
    }
}

/// The validated manifest `text` holds, parsed at most once per text
/// ([`MANIFEST_CACHE`]). An error comes back with the same messages a fresh
/// parse gives.
fn parsed_manifest(text: String) -> Result<ExtensionManifest> {
    use std::sync::atomic::Ordering;
    let cell = {
        let mut entries = MANIFEST_CACHE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let key: &str = &text;
        match entries.get(key) {
            Some(cell) => std::sync::Arc::clone(cell),
            None => {
                if entries.len() >= MANIFEST_CACHE_CAPACITY {
                    entries.clear();
                }
                let cell = std::sync::Arc::new(std::sync::OnceLock::new());
                entries.insert(key.to_string(), std::sync::Arc::clone(&cell));
                cell
            }
        }
    };
    let mut parsed_here = false;
    let parsed = cell.get_or_init(|| {
        parsed_here = true;
        parse_manifest(&text)
    });
    if parsed_here {
        MANIFEST_CACHE_MISSES.fetch_add(1, Ordering::Relaxed);
    } else {
        MANIFEST_CACHE_HITS.fetch_add(1, Ordering::Relaxed);
    }
    match parsed {
        Ok(manifest) => Ok(manifest.clone()),
        Err(chain) => {
            let mut messages = chain.iter().rev();
            let mut error = anyhow::anyhow!(messages.next().cloned().unwrap_or_default());
            for message in messages {
                error = error.context(message.clone());
            }
            Err(error)
        }
    }
}

/// Parse and validate one manifest text.
fn parse_manifest(text: &str) -> ParsedManifest {
    #[cfg(test)]
    tests::note_parse(text);
    fn parse(text: &str) -> Result<ExtensionManifest> {
        let manifest: ExtensionManifest = toml::from_str(text).context("parse the manifest")?;
        manifest.validate()?;
        Ok(manifest)
    }
    parse(text).map_err(|error| error.chain().map(ToString::to_string).collect())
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
    let manifest = parsed_manifest(manifest_text)?;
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

    /// The built-ins' ah-lib is not a repository's or workspace's choice: the
    /// workspace file's `ah-lib.path` is not used even at its enrolled
    /// revision, nor a relative one from the person's own file, while the
    /// person's absolute one is. A relative overlay is not used either.
    #[test]
    fn a_workspaces_ah_lib_path_does_not_choose_the_builtins() {
        use ah_config_types::policy_floor::ConfigScopeTier;
        use config_core::Scope;
        use config_core::provenance::Provenance;

        let mine = std::env::temp_dir().join("persons-ah-lib");
        let chosen = |scope: Scope, path: &str| {
            let mut provenance = Provenance::default();
            provenance.winner.insert("ah-lib.path".to_string(), scope);
            provenance.layer_tiers.insert(scope, ConfigScopeTier::Configured);
            let resolved = serde_json::json!({ "ah-lib": { "path": path } });
            trusted_ah_lib(&resolved, &provenance).base_was_given()
        };
        let path = mine.display().to_string();
        assert!(
            chosen(Scope::User, &path),
            "the person's ah-lib was not used"
        );
        assert!(
            !chosen(Scope::WorkspaceFile, &path),
            "the enrolled workspace file chose"
        );
        assert!(!chosen(Scope::Repo, &path), "a repository chose");
        assert!(!chosen(Scope::User, "ah-lib"), "a relative path was used");

        // As for the CLI: the person's value under a repository's that won.
        let theirs = std::env::temp_dir().join("theirs").display().to_string();
        let mut both = Provenance::default();
        both.winner.insert("ah-lib.path".to_string(), Scope::Repo);
        both.changes.entry("ah-lib.path".to_string()).or_default().extend([
            (Scope::User, serde_json::json!(path)),
            (Scope::Repo, serde_json::json!(theirs)),
        ]);
        let resolved = serde_json::json!({ "ah-lib": { "path": theirs } });
        assert_eq!(
            trusted_ah_lib(&resolved, &both).base_path(),
            Some(mine.as_path()),
            "the person's ah-lib is lost under a repository's"
        );

        let overlay = |path: &str| {
            let mut provenance = Provenance::default();
            provenance.winner.insert("ah-lib.overlay-path".to_string(), Scope::User);
            let resolved = serde_json::json!({ "ah-lib": { "overlay-path": path } });
            trusted_ah_lib(&resolved, &provenance).overlay_path().map(Path::to_path_buf)
        };
        assert_eq!(
            overlay(&path),
            Some(mine.clone()),
            "the person's overlay was not used"
        );
        assert_eq!(
            overlay("ah-lib-overlay"),
            None,
            "a relative overlay was used"
        );
    }

    /// How many times each manifest text was parsed ([`parse_manifest`]).
    /// Tests share the process-wide cache, so each counts only the texts it
    /// wrote, which name it.
    static PARSES: std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<String, usize>>> =
        std::sync::LazyLock::new(Default::default);

    pub(super) fn note_parse(text: &str) {
        *PARSES.lock().unwrap().entry(text.to_string()).or_default() += 1;
    }

    fn parses_of(text: &str) -> usize {
        PARSES.lock().unwrap().get(text).copied().unwrap_or_default()
    }

    /// The manifest texts under `root`'s built-ins.
    fn manifest_texts(root: &Path) -> Vec<String> {
        let mut texts: Vec<String> = std::fs::read_dir(root.join(BUILTIN_CATEGORY))
            .unwrap()
            .map(|entry| {
                std::fs::read_to_string(entry.unwrap().path().join(EXTENSION_MANIFEST_FILENAME))
                    .unwrap()
            })
            .collect();
        texts.sort();
        texts
    }

    /// The built-ins of `catalog` named with `prefix`: name, tier, manifest.
    fn entries_named(
        catalog: &BuiltinCatalog,
        prefix: &str,
    ) -> Vec<(String, AssetTier, ExtensionManifest)> {
        catalog
            .entries()
            .filter(|entry| entry.name.starts_with(prefix))
            .map(|entry| (entry.name.clone(), entry.tier, entry.manifest.clone()))
            .collect()
    }

    /// Hub Hot-Path Performance A1: a configuration resolution discovers the
    /// built-ins every time, and a second discovery of the same manifests
    /// parses none of them again, yet lists the same built-ins.
    #[test]
    fn a_second_discovery_parses_no_manifest_again() {
        let overlay = tempfile::tempdir().unwrap();
        for name in ["a1-once-alpha", "a1-once-beta", "a1-once-gamma"] {
            write_builtin(overlay.path(), name, Some(true));
        }
        let ah_lib = AhLib::new(None, Some(overlay.path().into()));
        let first = BuiltinCatalog::discover(&ah_lib);
        let second = BuiltinCatalog::discover(&ah_lib);
        for text in manifest_texts(overlay.path()) {
            assert_eq!(
                parses_of(&text),
                1,
                "discover parsed a manifest again: {text}"
            );
        }
        let listed = entries_named(&first, "a1-once-");
        assert_eq!(listed.len(), 3, "{:?}", first.problems());
        assert_eq!(entries_named(&second, "a1-once-"), listed);
    }

    /// Two threads discovering the same manifests at once parse each one once,
    /// and both list them whole.
    #[test]
    fn concurrent_discoveries_parse_each_manifest_once() {
        let overlay = tempfile::tempdir().unwrap();
        for name in ["a1-together-alpha", "a1-together-beta"] {
            write_builtin(overlay.path(), name, None);
        }
        let ah_lib = AhLib::new(None, Some(overlay.path().into()));
        let start = std::sync::Barrier::new(2);
        let [first, second] = std::thread::scope(|scope| {
            let discover = || {
                start.wait();
                entries_named(&BuiltinCatalog::discover(&ah_lib), "a1-together-")
            };
            let a = scope.spawn(discover);
            let b = scope.spawn(discover);
            [a.join().unwrap(), b.join().unwrap()]
        });
        for text in manifest_texts(overlay.path()) {
            assert_eq!(
                parses_of(&text),
                1,
                "discover parsed a manifest again: {text}"
            );
        }
        assert_eq!(first.len(), 2);
        assert_eq!(first, second);
    }

    /// An edited manifest is parsed again: the catalog shows the new text.
    #[test]
    fn an_edited_manifest_is_read_anew() {
        let overlay = tempfile::tempdir().unwrap();
        write_builtin(overlay.path(), "a1-edited", Some(true));
        let ah_lib = AhLib::new(None, Some(overlay.path().into()));
        let before = BuiltinCatalog::discover(&ah_lib);
        assert_eq!(
            before.get("a1-edited").unwrap().default_enabled(),
            Some(true)
        );

        write_builtin(overlay.path(), "a1-edited", Some(false));
        let after = BuiltinCatalog::discover(&ah_lib);
        assert_eq!(
            after.get("a1-edited").unwrap().default_enabled(),
            Some(false),
            "a changed manifest was served from the cache"
        );
        let [text] = manifest_texts(overlay.path()).try_into().unwrap();
        assert_eq!(parses_of(&text), 1);
    }

    /// A manifest that does not parse is reported, with its parser's
    /// message, on every discovery, not only the one that parsed it.
    #[test]
    fn an_unparsable_manifest_is_reported_on_every_discovery() {
        let overlay = tempfile::tempdir().unwrap();
        let dir = overlay.path().join(BUILTIN_CATEGORY).join("a1-broken");
        std::fs::create_dir_all(&dir).unwrap();
        let text = "name = \"a1-broken\"\nversion = \n";
        std::fs::write(dir.join(EXTENSION_MANIFEST_FILENAME), text).unwrap();
        let fresh = format!(
            "{:#}",
            toml::from_str::<ExtensionManifest>(text).unwrap_err()
        );
        let ah_lib = AhLib::new(None, Some(overlay.path().into()));
        let problems = |catalog: &BuiltinCatalog| -> Vec<String> {
            catalog
                .problems()
                .iter()
                .filter(|problem| problem.contains("a1-broken"))
                .cloned()
                .collect()
        };
        let first = problems(&BuiltinCatalog::discover(&ah_lib));
        let second = problems(&BuiltinCatalog::discover(&ah_lib));
        assert_eq!(first.len(), 1, "{first:?}");
        assert!(
            first[0].contains("parse the manifest") && first[0].contains(fresh.trim()),
            "the problem lost its cause: {first:?} / {fresh}"
        );
        assert_eq!(second, first, "the problem lost its cause");
        assert_eq!(parses_of(text), 1);
    }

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

    /// An embedded built-in whose cache root cannot be written (a read-only
    /// `$AH_HOME`, as inside `ah sandbox --mode static`) is materialized in the
    /// user's private temporary fallback instead of being reported missing, and
    /// the copy carries the built-in's manifest.
    #[test]
    fn test_unwritable_cache_root_falls_back_to_the_private_temporary_root() {
        let scratch = tempfile::tempdir().unwrap();
        // A regular file where the cache's parent directory would be: creating
        // the cache fails whoever runs the test (root included).
        let blocker = scratch.path().join("not-a-directory");
        std::fs::write(&blocker, "").unwrap();
        let catalog = BuiltinCatalog::discover(&AhLib::embedded())
            .with_cache_root(blocker.join("builtin-extensions"));
        let dir = catalog
            .materialized_dir("spec-driven-development")
            .expect("the fallback materializes the built-in")
            .expect("the built-in exists");
        let fallback = private_temp_cache_root().unwrap();
        assert!(
            dir.starts_with(&fallback),
            "{} under {}",
            dir.display(),
            fallback.display()
        );
        assert!(dir.join(EXTENSION_MANIFEST_FILENAME).is_file());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&fallback).unwrap().permissions().mode();
            assert_eq!(mode & 0o077, 0, "the fallback root is private: {mode:o}");
        }
        // With a writable cache root the primary cache is used.
        let writable = scratch.path().join("cache");
        let catalog =
            BuiltinCatalog::discover(&AhLib::embedded()).with_cache_root(writable.clone());
        let dir = catalog.materialized_dir("spec-driven-development").unwrap().unwrap();
        assert!(dir.starts_with(&writable), "{}", dir.display());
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

        // The overlay sits over the embedded ah-lib, whose built-ins contribute
        // their own declared defaults beside the overlay's: the default-enabled
        // `spec-driven-development` practice (Enabled-Practices EP3).
        let empty = tempfile::tempdir().unwrap();
        let none_installed = DirExtensionStore::new(vec![empty.path().to_path_buf()]);
        assert_eq!(
            catalog.default_enablement_document(&none_installed),
            Some(serde_json::json!({ "extensions": {
                "on-by-default": { "enabled": true },
                "off-by-default": { "enabled": false },
                "spec-driven-development": { "enabled": true }
            }}))
        );

        // An installed copy of the same name shadows the built-in and its default.
        let installed = tempfile::tempdir().unwrap();
        write_builtin(installed.path(), "on-by-default", None);
        let store = DirExtensionStore::new(vec![installed.path().join(BUILTIN_CATEGORY)]);
        assert_eq!(
            catalog.default_enablement_document(&store),
            Some(serde_json::json!({ "extensions": {
                "off-by-default": { "enabled": false },
                "spec-driven-development": { "enabled": true }
            }}))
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

    /// A built-in does not stand in for an entry of the store that cannot be
    /// read, whose Extension it may shadow. Control: another built-in answers.
    #[cfg(unix)]
    #[test]
    fn no_builtin_answers_for_an_entry_that_cannot_be_read() {
        let overlay = tempfile::tempdir().expect("tempdir");
        write_builtin(overlay.path(), "blocked", Some(true));
        write_builtin(overlay.path(), "plain", Some(true));
        let catalog = BuiltinCatalog::discover(&AhLib::new(None, Some(overlay.path().into())));
        let root = tempfile::tempdir().expect("tempdir");
        std::fs::write(root.path().join("blocked"), "a file, not a folder").expect("write");
        let store = DirExtensionStore::new(vec![root.path().to_path_buf()]);
        let layered = LayeredExtensionStore::new(&store, &catalog);

        let dir = layered.extension_dir("blocked");
        assert_eq!(dir, None, "a built-in stands in for the entry");
        assert!(layered.extension_dir("plain").is_some());
        let resolved = layered.resolve("blocked");
        assert!(resolved.is_err(), "resolved to a built-in: {resolved:?}");
        assert!(matches!(layered.resolve("plain"), Ok(Some(_))));
        let names = layered.extension_names();
        assert!(!names.contains(&"blocked".to_string()), "{names:?}");
        assert!(names.contains(&"plain".to_string()));
        let defaults = catalog.default_enablement_document(&store).expect("some defaults");
        assert!(
            defaults["extensions"].get("blocked").is_none(),
            "a default of the built-in: {defaults}"
        );
        assert_eq!(defaults["extensions"]["plain"]["enabled"], true);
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
        // The embedded base now ships the six real templates too; this test is about
        // the overlay fixtures, so it looks only at those.
        let names: Vec<_> = catalog
            .workspace_templates()
            .map(|e| e.name.as_str())
            .filter(|n| n.starts_with("tpl-"))
            .collect();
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

        let fixtures: Vec<_> =
            listing.entries.iter().filter(|e| e.name.starts_with("tpl-")).collect();
        let seen: Vec<_> = fixtures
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
            fixtures[0].source,
            ExtensionSource::Builtin(AssetTier::Overlay)
        );
        assert!(matches!(fixtures[1].source, ExtensionSource::Installed(_)));
        // The broken installed manifest is reported, not dropped silently.
        assert!(
            listing.problems.iter().any(|p| p.contains("tpl-bad")),
            "{:?}",
            listing.problems
        );
        // Another category lists none of these fixtures (`plain` has no
        // category at all), only Extensions of that category: here the
        // embedded ah-lib's built-in practices.
        let practices = layered.list_by_category("practice");
        assert!(
            practices.entries.iter().all(|entry| entry.manifest.has_category("practice")
                && !entry.name.starts_with("tpl-")
                && entry.name != "plain"),
            "{:?}",
            practices.entries.iter().map(|entry| &entry.name).collect::<Vec<_>>()
        );
        assert!(practices.entries.iter().any(|entry| entry.name == "spec-driven-development"));
        // The layered store resolves both layers by name.
        assert!(layered.extension_names().contains(&"plain".to_string()));
        assert!(layered.extension_names().contains(&"tpl-c".to_string()));

        // `manifest` answers a name from the same layers: the installed copy
        // shadows the built-in, a built-in answers alone, an unknown name is
        // `None`, and an installed manifest that cannot be read is an error
        // naming it rather than a fall-through to a built-in.
        let description =
            |name: &str| layered.manifest(name).unwrap().map(|manifest| manifest.description);
        assert_eq!(description("tpl-b").as_deref(), Some("installed b"));
        assert_eq!(description("tpl-a").as_deref(), Some("built-in a"));
        assert_eq!(description("no-such-extension"), None);
        let error = layered.manifest("tpl-bad").unwrap_err();
        assert!(format!("{error:#}").contains("tpl-bad"), "{error:#}");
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
        let loaded = crate::load_extension(&first).expect("the materialized copy loads");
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

    // ---- The six shipped Workspace Templates (M2) ---------------------------
    //
    // These tests use no mocks: they run the real embedded ah-lib tier through
    // `BuiltinCatalog::discover`, the manifest validator, the option resolver
    // and the real `ah-org-context` parser, because the property under test is
    // that the files shipped in the binary are valid as shipped.

    use crate::schema::{AutonomyMode, OptionValue};

    /// The six template ids of `specs/Workspace-Templates.md` "The Six Built-In
    /// Workspace Templates", in specification order.
    const SIX_TEMPLATES: [&str; 6] = [
        "solo-full-company",
        "engineering-department",
        "marketing-and-docs",
        "finance-and-legal",
        "zero-human-company",
        "zero-human-maintainer",
    ];

    /// The connector ids of `specs/Department-SaaS-Connectors.md` "Catalog of
    /// Built-In Department SaaS Connectors".
    const CONNECTOR_CATALOG: [&str; 11] = [
        "stripe-finance",
        "quickbooks-accounting",
        "xero-accounting",
        "mercury-brex-treasury",
        "hubspot-crm",
        "salesforce-crm",
        "google-analytics-search-console",
        "cms-social-publisher",
        "google-workspace-docs",
        "notion-knowledge",
        "docusign-pandadoc-legal",
    ];

    fn embedded_catalog() -> BuiltinCatalog {
        BuiltinCatalog::discover(&AhLib::embedded())
    }

    fn resolved_template(
        catalog: &BuiltinCatalog,
        name: &str,
    ) -> crate::schema::WorkspaceTemplateSpec {
        catalog
            .get(name)
            .unwrap_or_else(|| panic!("{name} resolves"))
            .manifest
            .resolve_workspace_template(&BTreeMap::new())
            .unwrap_or_else(|e| panic!("{name}: {e}"))
    }

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn test_all_six_builtin_workspace_templates_load_and_validate() {
        let catalog = embedded_catalog();
        assert_eq!(
            catalog.problems(),
            &[] as &[String],
            "no embedded built-in may be reported as a problem"
        );
        let mut listed: Vec<&str> =
            catalog.workspace_templates().map(|e| e.name.as_str()).collect();
        listed.sort_unstable();
        let mut expected = SIX_TEMPLATES.to_vec();
        expected.sort_unstable();
        assert_eq!(listed, expected, "exactly the six built-in templates");

        let cache = tempfile::tempdir().unwrap();
        let catalog = catalog.with_cache_root(cache.path().to_path_buf());
        for name in SIX_TEMPLATES {
            let entry = catalog.get(name).unwrap();
            assert_eq!(entry.tier, AssetTier::Embedded, "{name}");
            // Zero validation problems, as shipped and with defaults resolved
            // (interpolation, cron and spend-cap re-checks).
            entry.manifest.validate().unwrap_or_else(|e| panic!("{name}: {e}"));
            let resolved = resolved_template(&catalog, name);
            assert!(
                !resolved.directories.is_empty(),
                "{name} scaffolds directories"
            );
            // The payload loader accepts the materialized copy and finds its README.
            let dir = catalog.materialized_dir(name).unwrap().unwrap();
            let loaded = crate::load_extension(&dir).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!(loaded.name(), name);
            assert!(
                dir.join("README.md").is_file(),
                "{name} ships its README.md payload"
            );
            // Every directory carries a starter README payload.
            for directory in &resolved.directories {
                let readme = directory.readme.as_deref().unwrap_or_default();
                assert!(
                    readme.trim_start().starts_with('#') && readme.trim().len() > 10,
                    "{name}: directory '{}' needs a starter README payload",
                    directory.path
                );
            }
            // Every recommended connector is a catalog id, never an invented one.
            for connector in &resolved.recommended_connectors {
                assert!(
                    CONNECTOR_CATALOG.contains(&connector.as_str()),
                    "{name}: '{connector}' is not in the Department-SaaS-Connectors catalog"
                );
            }
        }
    }

    #[test]
    fn test_builtin_templates_declare_expected_autonomy_modes_and_roles() {
        let catalog = embedded_catalog();
        let spec = |name: &str| resolved_template(&catalog, name);

        for name in &SIX_TEMPLATES[..4] {
            assert_eq!(
                spec(name).autonomy_mode,
                AutonomyMode::DepartmentOwner,
                "{name}"
            );
        }
        for name in &SIX_TEMPLATES[4..] {
            let template = spec(name);
            assert_eq!(template.autonomy_mode, AutonomyMode::ZeroHuman, "{name}");
            // A human is the last link of the default chain, so nothing is
            // ever left without somebody accountable.
            let default = &template.escalation["default"];
            assert!(default.len() >= 2, "{name}: default chain {default:?}");
        }
        for name in SIX_TEMPLATES {
            let template = spec(name);
            assert!(!template.roles.is_empty(), "{name} declares roles");
            assert!(template.escalation.contains_key("default"), "{name}");
            assert!(template.escalation.len() > 1, "{name} routes categories");
            assert!(!template.schedules.is_empty(), "{name} declares schedules");
            // The resolved vocabulary: the retired draft names are never routed.
            let keys: Vec<&String> = template.escalation.keys().collect();
            assert!(
                !keys.iter().any(|k| *k == "requirements.approve" || *k == "release.approve"),
                "{name}: {keys:?}"
            );
        }

        // Role ids, per the table in specs/Workspace-Templates.md.
        let role_ids = |name: &str| spec(name).roles.into_iter().map(|r| r.id).collect::<Vec<_>>();
        assert_eq!(
            role_ids("solo-full-company"),
            strings(&[
                "founder_owner",
                "engineering_owner",
                "marketing_owner",
                "finance_legal_owner"
            ])
        );
        assert_eq!(
            role_ids("engineering-department"),
            strings(&["engineering_owner"])
        );
        assert_eq!(
            role_ids("marketing-and-docs"),
            strings(&["marketing_owner"])
        );
        assert_eq!(
            role_ids("finance-and-legal"),
            strings(&["finance_legal_owner"])
        );
        assert_eq!(
            role_ids("zero-human-company"),
            strings(&["autonomous_governor", "human_trustee"])
        );
        assert_eq!(
            role_ids("zero-human-maintainer"),
            strings(&["autonomous_maintainer", "human_maintainer"])
        );

        // Grants, per the table: the founder holds everything; each department
        // owner holds exactly the categories the specification lists.
        let grants = |name: &str, role: &str| {
            let mut g = spec(name).roles.into_iter().find(|r| r.id == role).unwrap().grants;
            g.sort();
            g
        };
        let sorted = |items: &[&str]| {
            let mut v = strings(items);
            v.sort();
            v
        };
        assert_eq!(
            grants("solo-full-company", "founder_owner"),
            strings(&["*"])
        );
        assert_eq!(
            grants("engineering-department", "engineering_owner"),
            sorted(&[
                "requirements.change",
                "task.create",
                "task.steer",
                "publication.approve",
                "spend.approve"
            ])
        );
        assert_eq!(
            grants("marketing-and-docs", "marketing_owner"),
            sorted(&[
                "publication.approve",
                "task.create",
                "task.steer",
                "requirements.change"
            ])
        );
        assert_eq!(
            grants("finance-and-legal", "finance_legal_owner"),
            sorted(&[
                "spend.approve",
                "legal.approve",
                "task.create",
                "task.steer"
            ])
        );
        assert!(spec("solo-full-company").escalation.contains_key("legal.approve"));
        assert!(spec("finance-and-legal").escalation.contains_key("legal.approve"));
        // The zero-human governor does not decide the categories that bind the
        // organization beyond its envelope; the human does.
        for category in ["requirements.change", "legal.approve", "org.change"] {
            assert_eq!(
                spec("zero-human-company").escalation[category],
                strings(&["human_trustee"]),
                "{category}"
            );
        }

        // Schedules (id, cron), per the table in the specification.
        let schedules = |name: &str| {
            spec(name).schedules.into_iter().map(|s| (s.id, s.cron)).collect::<Vec<_>>()
        };
        let pairs = |v: &[(&str, &str)]| {
            v.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect::<Vec<_>>()
        };
        assert_eq!(
            schedules("solo-full-company"),
            pairs(&[
                ("daily-cross-department-briefing", "0 8 * * *"),
                ("weekly-unit-economics-audit", "0 9 * * 1"),
                ("weekly-marketing-ops-cycle", "0 10 * * 1"),
            ])
        );
        assert_eq!(
            schedules("engineering-department"),
            pairs(&[
                ("continuous-branch-promotion", "*/15 * * * *"),
                ("daily-engineering-digest", "0 8 * * 1-5"),
                ("nightly-test-debt-sweep", "0 2 * * *"),
            ])
        );
        assert_eq!(
            schedules("marketing-and-docs"),
            pairs(&[
                ("daily-channel-monitor-and-draft", "0 7 * * *"),
                ("weekly-seo-geo-llms-audit", "0 9 * * 2"),
                ("competitor-matrix-refresh", "0 6 * * 4"),
            ])
        );
        assert_eq!(
            schedules("finance-and-legal"),
            pairs(&[
                ("daily-ledger-and-token-reconciliation", "0 6 * * *"),
                ("weekly-msa-dpa-redline-triage", "0 8 * * 1"),
                ("monthly-close-and-compliance-pack", "0 7 1 * *"),
            ])
        );
        assert_eq!(
            schedules("zero-human-company"),
            pairs(&[
                ("autonomous-goal-dispatch", "*/30 * * * *"),
                ("hourly-spend-and-policy-watchdog", "0 * * * *"),
                ("daily-trustee-audit-digest", "0 8 * * *"),
            ])
        );
        assert_eq!(
            schedules("zero-human-maintainer"),
            pairs(&[
                ("issue-and-pr-webhook-triage-sweep", "*/20 * * * *"),
                ("daily-dependency-and-security-audit", "0 4 * * *"),
            ])
        );
        let maintainer = spec("zero-human-maintainer");
        assert_eq!(maintainer.triggers.len(), 1);
        assert_eq!(maintainer.triggers[0].id, "issue-and-pr-webhook-triage");

        // The zero-human mechanisms of "How zero-human Mode Adapts the
        // Workspace Lifecycle" are declared options with the specified defaults.
        let option_default = |name: &str, key: &str| {
            let values = catalog.get(name).unwrap().manifest.resolve_options(&BTreeMap::new());
            let values = values.unwrap_or_else(|e| panic!("{name}: {e}"));
            values[key].clone()
        };
        for name in &SIX_TEMPLATES[4..] {
            assert_eq!(option_default(name, "min_review_vendors"), "3", "{name}");
            assert_eq!(
                option_default(name, "question_automation_mode"),
                "oracle-consensus",
                "{name}"
            );
        }
        assert_eq!(
            option_default("zero-human-maintainer", "daily_spend_cap_usd"),
            "50"
        );
    }

    /// The roles, escalation and spend of every shipped template are accepted
    /// by the real `ah-org-context` parser (closed `RequestCategory`
    /// vocabulary, no dangling roles).
    #[test]
    fn test_builtin_templates_org_blocks_pass_ah_org_context_validation() {
        let catalog = embedded_catalog();
        let quoted = |items: &[String]| {
            items.iter().map(|i| format!("\"{i}\"")).collect::<Vec<_>>().join(", ")
        };
        for name in SIX_TEMPLATES {
            let template = resolved_template(&catalog, name);
            let mut doc = String::from("schema = \"ah.org-context.v1\"\n");
            for role in &template.roles {
                doc.push_str(&format!(
                    "[[roles]]\nid = \"{}\"\ngrants = [{}]\n",
                    role.id,
                    quoted(&role.grants)
                ));
            }
            doc.push_str("[escalation]\n");
            for (category, chain) in &template.escalation {
                doc.push_str(&format!("\"{category}\" = [{}]\n", quoted(chain)));
            }
            doc.push_str("[spend]\n");
            for role in &template.roles {
                let monthly = match &role.monthly_spend_usd {
                    Some(OptionValue::Int(n)) => n.to_string(),
                    Some(OptionValue::Str(s)) => format!("\"{s}\""),
                    _ => continue,
                };
                doc.push_str(&format!("{} = {{ monthly_usd = {monthly} }}\n", role.id));
            }
            let org = ah_org_context::parse(&doc)
                .unwrap_or_else(|e| panic!("{name}: ah-org-context rejects it: {e}\n{doc}"));
            let escalation = org.escalation.as_ref().expect("escalation parsed");
            assert!(!escalation.default.is_empty(), "{name}");
            assert_eq!(
                escalation.by_category.len(),
                template.escalation.len() - 1,
                "{name}"
            );
        }
    }
}

#[cfg(test)]
mod department_practice_support {
    //! Checks shared by the finance (M4) and marketing (M5) tests for what
    //! operator decision K packages: a department practice that wraps one
    //! ah-lib skill (`specs/Enabled-Practices.md` § "The Standard Practice
    //! Set") and a department preset that depends on its department's
    //! connectors and that practice (`specs/Department-SaaS-Connectors.md` §
    //! "Department Preset Bundles"). They read the embedded built-ins through
    //! the real catalog, schema validation, payload loader and `--with`
    //! expansion; nothing is mocked.

    use super::*;
    use crate::schema::DEPARTMENT_PRESET_CATEGORY;
    use crate::store::DirExtensionStore;
    use crate::with_selection::expand_connector_selection_in;

    /// The packaged skill is `ah-lib/skills/<stem>.md` with its links re-rooted
    /// from `ah-lib/skills/` to `ah-lib/extensions/<name>/skills/`; this is the
    /// only rewrite the packaging makes.
    fn repackaged(standalone: &str) -> String {
        standalone.replace("](../../specs/", "](../../../../specs/")
    }

    /// The practice `name` is an opt-in, embedded built-in of exactly the
    /// `practice` category whose only part is one `[[skills]]` entry,
    /// `skills/<name>.md`; the payload loader accepts it; it ships its README;
    /// and the skill it ships is the standalone `ah-lib/skills/<stem>.md`
    /// (re-rooted links aside), whose front matter names the practice. Every
    /// relative link of the packaged copy resolves in the source tree.
    pub(super) fn assert_practice_wraps_skill(catalog: &BuiltinCatalog, name: &str, stem: &str) {
        let entry = catalog.get(name).unwrap_or_else(|| panic!("{name} is a built-in"));
        assert_eq!(entry.tier, AssetTier::Embedded, "{name}");
        let manifest = &entry.manifest;
        manifest.validate().unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(manifest.categories, ["practice"], "{name}");
        assert_eq!(manifest.default_enabled, None, "{name} is opt-in");
        assert!(
            manifest.provides.is_empty()
                && manifest.depends_on.is_empty()
                && manifest.conflicts.is_empty()
                && manifest.options.is_empty(),
            "{name} takes no slot, needs nothing and has no options"
        );
        assert!(
            manifest.mcp_servers.is_empty()
                && manifest.credentials.is_empty()
                && manifest.connector_policy.is_none()
                && manifest.prompt_fragments.is_empty()
                && manifest.schedules.is_empty(),
            "{name} contributes only its skill"
        );
        let skill_path = format!("skills/{name}.md");
        assert_eq!(
            manifest.skills.iter().map(|skill| skill.path.as_str()).collect::<Vec<_>>(),
            [skill_path.as_str()],
            "{name} has exactly one skill"
        );

        let dir = catalog.materialized_dir(name).unwrap().unwrap();
        let loaded = crate::load_extension(&dir).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(loaded.name(), name);
        assert!(dir.join("README.md").is_file(), "{name} ships its README");

        let packaged = std::fs::read_to_string(dir.join(&skill_path))
            .unwrap_or_else(|e| panic!("{name}: {skill_path}: {e}"));
        let standalone = AhLib::embedded()
            .skill(stem)
            .unwrap_or_else(|e| panic!("ah-lib/skills/{stem}.md: {e}"));
        assert!(
            standalone.starts_with(&format!("---\nname: {name}\n")),
            "ah-lib/skills/{stem}.md is the {name} skill"
        );
        assert_eq!(
            packaged,
            repackaged(&standalone),
            "{name}: {skill_path} is ah-lib/skills/{stem}.md with re-rooted links"
        );

        // The re-rooted links point at files that exist, read from the source
        // tree (the embedded tier has no `specs/`).
        let source_skills = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../ah-lib")
            .join(BUILTIN_CATEGORY)
            .join(name)
            .join("skills");
        let mut relative_links = 0;
        for (at, _) in packaged.match_indices("](") {
            let rest = &packaged[at + 2..];
            let target = rest.split(')').next().unwrap_or_default();
            let target = target.split('#').next().unwrap_or_default();
            if target.is_empty() || target.contains("://") || target.starts_with("mailto:") {
                continue;
            }
            relative_links += 1;
            assert!(
                source_skills.join(target).exists(),
                "{name}: {skill_path} links to {target}, which does not exist"
            );
        }
        assert!(
            relative_links > 0,
            "{name}: the skill's spec links are checked"
        );
    }

    /// The preset `name` is an embedded, opt-in pure `department-preset`
    /// bundle whose `depends_on` is exactly `members`, in that order; it
    /// ships its README; and `--with <name>` through the layered store (an
    /// empty installed store over the built-ins) selects the preset followed
    /// by exactly `members`, each resolving to an Extension of the catalog.
    pub(super) fn assert_preset_expands_to(catalog: &BuiltinCatalog, name: &str, members: &[&str]) {
        let entry = catalog.get(name).unwrap_or_else(|| panic!("{name} is a built-in"));
        assert_eq!(entry.tier, AssetTier::Embedded, "{name}");
        let manifest = &entry.manifest;
        manifest.validate().unwrap_or_else(|e| panic!("{name}: {e}"));
        assert!(manifest.has_category(DEPARTMENT_PRESET_CATEGORY), "{name}");
        assert_eq!(manifest.categories, [DEPARTMENT_PRESET_CATEGORY], "{name}");
        assert_eq!(manifest.default_enabled, None, "{name} is opt-in");
        assert_eq!(manifest.depends_on, members, "{name}");
        assert!(
            manifest.connector_policy.is_none()
                && manifest.mcp_servers.is_empty()
                && manifest.credentials.is_empty()
                && manifest.skills.is_empty(),
            "{name} only bundles"
        );
        let dir = catalog.materialized_dir(name).unwrap().unwrap();
        assert!(dir.join("README.md").is_file(), "{name} ships its README");

        let installed_root = tempfile::tempdir().unwrap();
        let installed = DirExtensionStore::new(vec![installed_root.path().to_path_buf()]);
        let store = LayeredExtensionStore::new(&installed, catalog);
        let mut expected = vec![name];
        expected.extend_from_slice(members);
        assert_eq!(
            expand_connector_selection_in(&[name.to_string()], &store)
                .unwrap_or_else(|e| panic!("--with {name}: {e}")),
            expected
        );
        for member in members {
            assert!(
                catalog.get(member).is_some(),
                "{name}: {member} is a built-in"
            );
        }
    }
}

#[cfg(test)]
mod finance_connector_tests {
    //! The four built-in Finance & Billing connector Extensions of milestone M4
    //! (`specs/Department-SaaS-Connectors.md` § "Finance & Billing
    //! Connectors"), as shipped: the manifests and payloads embedded in the
    //! binary, read through the real catalog, the real schema validation, the
    //! real `--with` expansion and the real launch refusal. Nothing is mocked;
    //! the only fixture is an empty installed-Extension store in a tempdir, so
    //! that what resolves is the built-in.

    use super::department_practice_support::{
        assert_practice_wraps_skill, assert_preset_expands_to,
    };
    use super::*;
    use crate::gateway_launch::{
        ConnectorCredentialDelivery, GatewayLaunchError, refuse_cleartext_write_gated_credentials,
    };
    use crate::schema::{FORBID_ALL_TOOLS, SAAS_CONNECTOR_CATEGORY, WriteGatedToolRule};
    use crate::store::DirExtensionStore;
    use crate::with_selection::expand_connector_selection_in;

    /// The four connector ids, and the `ah-mcp-connector` handler each serves
    /// its MCP server with.
    const FINANCE_CONNECTORS: [(&str, &str); 4] = [
        ("stripe-finance", "stripe"),
        ("quickbooks-accounting", "quickbooks"),
        ("xero-accounting", "xero"),
        ("mercury-brex-treasury", "mercury-brex"),
    ];

    /// QuickBooks' six read tools, which are write-gated (operator option 4).
    const QUICKBOOKS_READS: [&str; 6] = [
        "quickbooks.accounts.list",
        "quickbooks.bills.list",
        "quickbooks.reports.balance_sheet",
        "quickbooks.reports.profit_and_loss",
        "quickbooks.reports.general_ledger",
        "quickbooks.reports.trial_balance",
    ];

    fn catalog() -> (BuiltinCatalog, tempfile::TempDir) {
        let cache = tempfile::tempdir().unwrap();
        let catalog = BuiltinCatalog::discover(&AhLib::embedded())
            .with_cache_root(cache.path().to_path_buf());
        (catalog, cache)
    }

    fn policy<'c>(catalog: &'c BuiltinCatalog, name: &str) -> &'c crate::schema::ConnectorPolicy {
        catalog
            .get(name)
            .unwrap_or_else(|| panic!("{name} is a built-in"))
            .manifest
            .connector_policy
            .as_ref()
            .unwrap_or_else(|| panic!("{name} declares [connector_policy]"))
    }

    /// Each package resolves from the embedded tier, validates, is a
    /// `saas-connector` of the finance department that is not enabled by
    /// default, launches its MCP server as `ah-mcp-connector <handler> --mode
    /// …`, injects every credential as an environment variable, and ships the
    /// README and skills its manifest names; the payload loader accepts the
    /// materialized copy.
    #[test]
    fn test_finance_connector_packages_load_and_validate() {
        let (catalog, _cache) = catalog();
        assert_eq!(catalog.problems(), &[] as &[String]);
        for (name, handler) in FINANCE_CONNECTORS {
            let entry = catalog.get(name).unwrap_or_else(|| panic!("{name} is a built-in"));
            assert_eq!(entry.tier, AssetTier::Embedded, "{name}");
            let manifest = &entry.manifest;
            manifest.validate().unwrap_or_else(|e| panic!("{name}: {e}"));
            assert!(manifest.has_category(SAAS_CONNECTOR_CATEGORY), "{name}");
            assert_eq!(manifest.default_enabled, None, "{name} is opt-in");
            assert_eq!(policy(&catalog, name).department, "finance", "{name}");

            assert_eq!(manifest.mcp_servers.len(), 1, "{name}");
            let server = &manifest.mcp_servers[0];
            assert_eq!(
                server.command.as_deref(),
                Some("ah-mcp-connector"),
                "{name}"
            );
            let args = server.args.clone().unwrap_or_default();
            assert_eq!(
                args.first().map(String::as_str),
                Some(handler),
                "{name}: {args:?}"
            );
            assert_eq!(
                args.get(1).map(String::as_str),
                Some("--mode"),
                "{name}: {args:?}"
            );
            assert_eq!(
                args.len(),
                3,
                "{name}: the command line is exactly the closed grammar"
            );

            // QuickBooks gives the session no credential (operator option
            // 4): its one credential is the executor's.
            assert!(
                !manifest.credentials.is_empty() || name == "quickbooks-accounting",
                "{name} declares its credential"
            );
            for credential in manifest.credentials.iter().chain(&manifest.executor_credentials) {
                assert!(
                    matches!(credential.inject_as, crate::schema::InjectTarget::Env(_)),
                    "{name}: {} is injected as the environment variable the handler reads",
                    credential.name
                );
            }

            let dir = catalog.materialized_dir(name).unwrap().unwrap();
            let loaded = crate::load_extension(&dir).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!(loaded.name(), name);
            assert!(dir.join("README.md").is_file(), "{name} ships its README");
            assert!(!manifest.skills.is_empty(), "{name} ships a skill");
            for skill in &manifest.skills {
                let text = std::fs::read_to_string(dir.join(&skill.path))
                    .unwrap_or_else(|e| panic!("{name}: {}: {e}", skill.path));
                assert!(
                    text.starts_with("---\nname: "),
                    "{name}: {} has front matter",
                    skill.path
                );
                // The skill's `${options.…}` references resolve with the defaults.
                let values = manifest.resolve_options(&BTreeMap::new()).unwrap();
                crate::schema::interpolate_options(&text, &values)
                    .unwrap_or_else(|e| panic!("{name}: {}: {e}", skill.path));
            }
        }
    }

    /// Operator option 4 (2026-11-21; `specs/Department-SaaS-Connectors.md` §
    /// "QuickBooks gives the session no credential"): `quickbooks-accounting`
    /// declares no session `[[credentials]]`, so a launch has nothing to
    /// materialize or broker for it; its only credential is the executor's
    /// `qbo-write-oauth` (service `quickbooks`, Intuit's one accounting scope,
    /// in `QUICKBOOKS_ACCESS_TOKEN`). It has no read tier: each read is a
    /// `spend.approve` rule with no amount, its proposal under
    /// `departments/finance/inbox/quickbooks/reads`, declared `idempotent`
    /// (a read sent again changes nothing), and the gateway's decision for
    /// each is "hold". The server is started `write-gated`, with no mode
    /// option (`read-only` would serve nothing).
    #[test]
    fn test_quickbooks_gives_the_session_no_credential_and_holds_every_read() {
        let (catalog, _cache) = catalog();
        let manifest = &catalog.get("quickbooks-accounting").unwrap().manifest;
        assert!(
            manifest.credentials.is_empty(),
            "the session gets no QuickBooks credential: {:?}",
            manifest.credentials
        );
        let executor: Vec<(&str, Option<&str>, &[String])> = manifest
            .executor_credentials
            .iter()
            .map(|c| (c.name.as_str(), c.service.as_deref(), c.scopes.as_slice()))
            .collect();
        assert_eq!(
            executor,
            [(
                "qbo-write-oauth",
                Some("quickbooks"),
                &["com.intuit.quickbooks.accounting".to_string()][..]
            )]
        );
        assert_eq!(
            manifest.executor_credentials[0].inject_as,
            crate::schema::InjectTarget::Env("QUICKBOOKS_ACCESS_TOKEN".into())
        );
        assert!(
            !manifest.requires.credentials,
            "nothing is injected into a session"
        );

        let policy = policy(&catalog, "quickbooks-accounting");
        assert!(
            policy.read_only_tools.is_empty(),
            "{:?}",
            policy.read_only_tools
        );
        // (The capability of each QuickBooks read, `ledger.read`, is held by
        // `test_every_builtin_operation_has_the_sections_capability_and_tier`.)
        for tool in QUICKBOOKS_READS {
            let rule = policy
                .write_gated_tools
                .iter()
                .find(|rule| rule.tool == tool)
                .unwrap_or_else(|| panic!("{tool} is write-gated"));
            assert_eq!(rule.approval_category(), Some("spend.approve"), "{tool}");
            assert_eq!(rule.amount_field, None, "{tool}");
            assert_eq!(
                rule.artifact_dir, "departments/finance/inbox/quickbooks/reads",
                "{tool}"
            );
            assert!(rule.idempotent, "{tool}");
            assert_eq!(
                crate::capability::evaluate_connector_tool(policy, tool),
                crate::capability::ConnectorToolDecision::WriteGated(rule),
                "{tool}"
            );
        }
        // The writes keep their own rules and are not declared idempotent.
        assert!(
            policy
                .write_gated_tools
                .iter()
                .filter(|rule| !QUICKBOOKS_READS.contains(&rule.tool.as_str()))
                .all(|rule| !rule.idempotent)
        );
        assert_eq!(
            manifest.mcp_servers[0].args.as_deref(),
            Some(
                &[
                    "quickbooks".to_string(),
                    "--mode".into(),
                    "write-gated".into()
                ][..]
            )
        );
        assert!(manifest.option("access_mode").is_none());
    }

    /// `mercury-brex-treasury` is read-only at the protocol floor: it forbids
    /// every tool it does not list as read-only and has no write tier, and the
    /// schema refuses a write tier added beside the catch-all. Its MCP server
    /// is started in `read-only` mode with no option to change it.
    #[test]
    fn test_treasury_connector_has_no_write_tier() {
        let (catalog, _cache) = catalog();
        let treasury = policy(&catalog, "mercury-brex-treasury");
        assert_eq!(treasury.forbidden_tools, [FORBID_ALL_TOOLS]);
        assert!(treasury.write_gated_tools.is_empty());
        assert!(!treasury.read_only_tools.is_empty());
        let manifest = &catalog.get("mercury-brex-treasury").unwrap().manifest;
        assert_eq!(
            manifest.mcp_servers[0].args.as_deref(),
            Some(
                &[
                    "mercury-brex".to_string(),
                    "--mode".into(),
                    "read-only".into()
                ][..]
            )
        );
        assert!(manifest.option("access_mode").is_none());
        // Every tool it does not list, a transfer in particular, is refused.
        for tool in [
            "mercury.wires.create",
            "brex.transfers.create",
            "mercury.accounts.list.x",
        ] {
            assert!(
                matches!(
                    crate::capability::evaluate_connector_tool(treasury, tool),
                    crate::capability::ConnectorToolDecision::Forbidden(
                        crate::capability::ForbiddenReason::CatchAll
                    )
                ),
                "{tool}"
            );
        }
        let mut widened = manifest.clone();
        widened
            .connector_policy
            .as_mut()
            .unwrap()
            .write_gated_tools
            .push(WriteGatedToolRule {
                tool: "mercury.transfers.create".into(),
                capability: "payments.refund".into(),
                amount_field: Some("$.amount_usd".into()),
                artifact_dir: "departments/finance/outbox/transfers".into(),
                idempotent: false,
                escalate: Vec::new(),
            });
        let error = widened.validate().expect_err("a write tier beside the catch-all").to_string();
        assert!(error.contains("write_gated_tools must be empty"), "{error}");
    }

    /// Every write tool of the three write-gated finance connectors routes to
    /// `spend.approve`; the ones that move money name the amount the spend
    /// envelope is checked against; each writes its proposal under the finance
    /// outbox; and the gateway decision for each is "hold", under that rule.
    /// QuickBooks' reads are write-gated too (operator option 4), under
    /// `spend.approve` with no amount, their proposals in the QuickBooks
    /// inbox.
    #[test]
    fn test_finance_write_tools_route_to_spend_approve_with_amount_fields() {
        let (catalog, _cache) = catalog();
        // (connector, [(write tool, its amount field)])
        type Expected<'a> = (&'a str, &'a [(&'a str, Option<&'a str>)]);
        let expected: [Expected<'_>; 3] = [
            (
                "stripe-finance",
                &[
                    ("stripe.refunds.create", Some("$.amount_usd")),
                    ("stripe.credit_notes.create", Some("$.amount_usd")),
                    ("stripe.disputes.submit_evidence", None),
                ],
            ),
            (
                "quickbooks-accounting",
                &[
                    ("quickbooks.accounts.list", None),
                    ("quickbooks.bills.list", None),
                    ("quickbooks.reports.balance_sheet", None),
                    ("quickbooks.reports.profit_and_loss", None),
                    ("quickbooks.reports.general_ledger", None),
                    ("quickbooks.reports.trial_balance", None),
                    ("quickbooks.journal_entries.create", Some("$.total_usd")),
                    ("quickbooks.bills.categorize", None),
                    ("quickbooks.invoices.create", None),
                ],
            ),
            (
                "xero-accounting",
                &[
                    ("xero.bills.create_draft", Some("$.total_usd")),
                    ("xero.credit_notes.create_draft", Some("$.total_usd")),
                ],
            ),
        ];
        for (name, tools) in expected {
            let policy = policy(&catalog, name);
            let actual: Vec<(&str, Option<&str>)> = policy
                .write_gated_tools
                .iter()
                .map(|rule| (rule.tool.as_str(), rule.amount_field.as_deref()))
                .collect();
            assert_eq!(actual, tools, "{name}");
            for rule in &policy.write_gated_tools {
                assert_eq!(
                    rule.approval_category(),
                    Some("spend.approve"),
                    "{name}: {}",
                    rule.tool
                );
                let expected_dir = if QUICKBOOKS_READS.contains(&rule.tool.as_str()) {
                    "departments/finance/inbox/quickbooks/reads"
                } else {
                    "departments/finance/outbox/"
                };
                assert!(
                    rule.artifact_dir.starts_with(expected_dir),
                    "{name}: {}: {}",
                    rule.tool,
                    rule.artifact_dir
                );
                match crate::capability::evaluate_connector_tool(policy, &rule.tool) {
                    crate::capability::ConnectorToolDecision::WriteGated(held) => {
                        assert_eq!(held, rule, "{name}")
                    }
                    other => panic!("{name}: {} is {other:?}, not held", rule.tool),
                }
            }
            // A Stripe payout or any money-moving tool the connector forbids
            // is refused, never held.
            assert!(
                !policy.forbidden_tools.is_empty(),
                "{name} forbids its money movers"
            );
        }
        assert!(
            policy(&catalog, "stripe-finance")
                .forbidden_tools
                .iter()
                .any(|tool| tool == "stripe.payouts.create")
        );
    }

    /// Every `shield_patterns` name of every finance connector is a pattern of
    /// the Outbound Secret Shielding department registry, so none would
    /// silently not apply once the patterns are applied live (decision E).
    #[test]
    fn test_finance_shield_patterns_resolve_in_the_department_registry() {
        let (catalog, _cache) = catalog();
        for (name, _) in FINANCE_CONNECTORS {
            let names = &policy(&catalog, name).shield_patterns;
            assert!(!names.is_empty(), "{name} shields its department data");
            let resolved = ah_active_proxy::shield::resolve_patterns(names)
                .unwrap_or_else(|unknown| panic!("{name}: {unknown}"));
            assert_eq!(resolved.len(), names.len(), "{name}");
        }
    }

    /// `--with <connector>` through the layered store (an empty installed
    /// store over the built-ins) resolves each packaged finance connector to
    /// itself (they declare no `depends_on`), all four together in the order
    /// given with a duplicate folded, and an explicit version pin kept.
    #[test]
    fn test_with_expands_each_finance_connector() {
        let (catalog, _cache) = catalog();
        let installed_root = tempfile::tempdir().unwrap();
        let installed = DirExtensionStore::new(vec![installed_root.path().to_path_buf()]);
        let store = LayeredExtensionStore::new(&installed, &catalog);
        let strings = |items: &[&str]| items.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        for (name, _) in FINANCE_CONNECTORS {
            assert_eq!(
                expand_connector_selection_in(&strings(&[name]), &store).unwrap(),
                [name],
                "{name}"
            );
        }
        let all: Vec<&str> = FINANCE_CONNECTORS.iter().map(|(name, _)| *name).collect();
        let mut requested = strings(&all);
        requested.push("stripe-finance".into());
        assert_eq!(
            expand_connector_selection_in(&requested, &store).unwrap(),
            all
        );
        assert_eq!(
            expand_connector_selection_in(&strings(&["xero-accounting@1.0.0"]), &store).unwrap(),
            ["xero-accounting@1.0.0"]
        );
    }

    /// Decision K: `accounting-operations` is a built-in practice wrapping
    /// `ah-lib/skills/Accounting-Operations.md` as its one skill.
    #[test]
    fn test_accounting_operations_practice_wraps_the_skill() {
        let (catalog, _cache) = catalog();
        assert_eq!(catalog.problems(), &[] as &[String]);
        assert_practice_wraps_skill(&catalog, "accounting-operations", "Accounting-Operations");
    }

    /// Decision K: `--with finance-suite` selects the preset, the four finance
    /// connectors (Xero included) in catalog order and the
    /// `accounting-operations` practice, and nothing else. A connector named
    /// beside it keeps its pin and is not repeated, and requesting the
    /// practice first puts it first. On a launch path that cannot broker
    /// (decision C; M7d brokers the local and REST launches) a launch of the
    /// expanded stack is refused by its first credentialed write-gated
    /// connector.
    #[test]
    fn test_with_finance_suite_expands_to_the_practice_and_four_connectors() {
        let (catalog, _cache) = catalog();
        let members = [
            "stripe-finance",
            "quickbooks-accounting",
            "xero-accounting",
            "mercury-brex-treasury",
            "accounting-operations",
        ];
        assert_preset_expands_to(&catalog, "finance-suite", &members);
        for (name, _) in FINANCE_CONNECTORS {
            assert!(members.contains(&name), "finance-suite enables {name}");
        }

        let installed_root = tempfile::tempdir().unwrap();
        let installed = DirExtensionStore::new(vec![installed_root.path().to_path_buf()]);
        let store = LayeredExtensionStore::new(&installed, &catalog);
        let strings = |items: &[&str]| items.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            expand_connector_selection_in(
                &strings(&[
                    "accounting-operations",
                    "finance-suite",
                    "xero-accounting@1.0.0"
                ]),
                &store
            )
            .unwrap(),
            [
                "accounting-operations",
                "finance-suite",
                "xero-accounting@1.0.0",
                "stripe-finance",
                "quickbooks-accounting",
                "mercury-brex-treasury",
            ]
        );

        let stack: Vec<(&str, &ExtensionManifest)> = members
            .iter()
            .map(|name| (*name, &catalog.get(name).unwrap().manifest))
            .collect();
        assert!(matches!(
            refuse_cleartext_write_gated_credentials(stack, ConnectorCredentialDelivery::Cleartext),
            Err(GatewayLaunchError::CleartextWriteGatedCredential { extension, .. })
                if extension == "stripe-finance"
        ));
    }

    /// Operator decision C on a launch path that cannot broker (M7d brokers
    /// every connector credential on the local and REST launches): such a
    /// launch refuses every packaged write-gated finance connector because it
    /// declares a credential a launch would put into the sandbox in
    /// cleartext, naming the connector and its credential, while the
    /// read-only treasury connector launches. The refusal does not depend on
    /// the access mode option: it is about the declared write tier.
    /// QuickBooks, which gives the session no credential (operator option 4),
    /// has nothing to refuse and launches.
    #[test]
    fn test_decision_c_refuses_each_credentialed_write_gated_finance_connector() {
        let (catalog, _cache) = catalog();
        for (name, credential) in [
            ("stripe-finance", "stripe-restricted-key"),
            ("xero-accounting", "xero-oauth"),
        ] {
            let manifest = &catalog.get(name).unwrap().manifest;
            assert_eq!(
                refuse_cleartext_write_gated_credentials(
                    [(name, manifest)],
                    ConnectorCredentialDelivery::Cleartext
                ),
                Err(GatewayLaunchError::CleartextWriteGatedCredential {
                    extension: name.to_string(),
                    credential: credential.to_string(),
                }),
                "{name}"
            );
        }
        for name in ["mercury-brex-treasury", "quickbooks-accounting"] {
            let manifest = &catalog.get(name).unwrap().manifest;
            assert_eq!(
                refuse_cleartext_write_gated_credentials(
                    [(name, manifest)],
                    ConnectorCredentialDelivery::Cleartext
                ),
                Ok(()),
                "{name}"
            );
        }
        let treasury = &catalog.get("mercury-brex-treasury").unwrap().manifest;
        // In one launch with the treasury connector, the first write-gated one
        // is what refuses it.
        let stripe = &catalog.get("stripe-finance").unwrap().manifest;
        assert!(matches!(
            refuse_cleartext_write_gated_credentials([
                ("mercury-brex-treasury", treasury),
                ("stripe-finance", stripe),
            ], ConnectorCredentialDelivery::Cleartext),
            Err(GatewayLaunchError::CleartextWriteGatedCredential { extension, .. })
                if extension == "stripe-finance"
        ));
    }
}

#[cfg(test)]
mod marketing_connector_tests {
    //! The four built-in Marketing, Growth & CRM connector Extensions of
    //! milestone M5 (`specs/Department-SaaS-Connectors.md` § "Marketing,
    //! Growth & CRM Connectors"), as shipped: the manifests and payloads
    //! embedded in the binary, read through the real catalog, the real schema
    //! validation, the real tool-tier decision, the real `--with` expansion
    //! and the real launch refusal. Nothing is mocked; the only fixture is an
    //! empty installed-Extension store in a tempdir, so that what resolves is
    //! the built-in.

    use super::department_practice_support::{
        assert_practice_wraps_skill, assert_preset_expands_to,
    };
    use super::*;
    use crate::capability::{ConnectorToolDecision, ForbiddenReason, evaluate_connector_tool};
    use crate::gateway_launch::{
        ConnectorCredentialDelivery, GatewayLaunchError, refuse_cleartext_write_gated_credentials,
    };
    use crate::schema::{FORBID_ALL_TOOLS, SAAS_CONNECTOR_CATEGORY, WriteGatedToolRule};
    use crate::store::DirExtensionStore;
    use crate::with_selection::expand_connector_selection_in;

    /// The four connector ids, and the `ah-mcp-connector` handler each serves
    /// its MCP server with.
    const MARKETING_CONNECTORS: [(&str, &str); 4] = [
        ("hubspot-crm", "hubspot"),
        ("salesforce-crm", "salesforce"),
        ("google-analytics-search-console", "google-analytics"),
        ("cms-social-publisher", "cms-social"),
    ];

    /// `cms-social-publisher`'s one WordPress.com read (it also reads the
    /// scheduled queue, as `status: future`), write-gated under operator
    /// option 2.
    const WORDPRESS_READ: &str = "wordpress.posts.list";

    fn catalog() -> (BuiltinCatalog, tempfile::TempDir) {
        let cache = tempfile::tempdir().unwrap();
        let catalog = BuiltinCatalog::discover(&AhLib::embedded())
            .with_cache_root(cache.path().to_path_buf());
        (catalog, cache)
    }

    fn manifest<'c>(catalog: &'c BuiltinCatalog, name: &str) -> &'c ExtensionManifest {
        &catalog.get(name).unwrap_or_else(|| panic!("{name} is a built-in")).manifest
    }

    fn policy<'c>(catalog: &'c BuiltinCatalog, name: &str) -> &'c crate::schema::ConnectorPolicy {
        manifest(catalog, name)
            .connector_policy
            .as_ref()
            .unwrap_or_else(|| panic!("{name} declares [connector_policy]"))
    }

    /// Each package resolves from the embedded tier, validates, is a
    /// `saas-connector` of the marketing department that is not enabled by
    /// default, launches its MCP server as exactly `ah-mcp-connector
    /// <handler> --mode <mode>`, injects every credential as an environment
    /// variable, lists only exact egress hosts, and ships the README and
    /// skills its manifest names (their option references resolve); the
    /// payload loader accepts the materialized copy.
    #[test]
    fn test_marketing_connector_packages_load_and_validate() {
        let (catalog, _cache) = catalog();
        assert_eq!(catalog.problems(), &[] as &[String]);
        for (name, handler) in MARKETING_CONNECTORS {
            let entry = catalog.get(name).unwrap_or_else(|| panic!("{name} is a built-in"));
            assert_eq!(entry.tier, AssetTier::Embedded, "{name}");
            let manifest = &entry.manifest;
            manifest.validate().unwrap_or_else(|e| panic!("{name}: {e}"));
            assert!(manifest.has_category(SAAS_CONNECTOR_CATEGORY), "{name}");
            assert_eq!(manifest.default_enabled, None, "{name} is opt-in");
            let policy = policy(&catalog, name);
            assert_eq!(policy.department, "marketing", "{name}");
            for host in &policy.allowed_egress_hosts {
                assert!(
                    ah_domain_types::egress_host::validate_egress_host(host).is_ok(),
                    "{name}: {host} is an exact host"
                );
            }

            assert_eq!(manifest.mcp_servers.len(), 1, "{name}");
            let server = &manifest.mcp_servers[0];
            assert_eq!(
                server.command.as_deref(),
                Some("ah-mcp-connector"),
                "{name}"
            );
            let args = server.args.clone().unwrap_or_default();
            assert_eq!(
                args.len(),
                3,
                "{name}: exactly the closed grammar: {args:?}"
            );
            assert_eq!(args[0], handler, "{name}: {args:?}");
            assert_eq!(args[1], "--mode", "{name}: {args:?}");

            assert!(
                !manifest.credentials.is_empty(),
                "{name} declares its credentials"
            );
            for credential in &manifest.credentials {
                assert!(
                    matches!(credential.inject_as, crate::schema::InjectTarget::Env(_)),
                    "{name}: {} is injected as the environment variable the handler reads",
                    credential.name
                );
            }

            let dir = catalog.materialized_dir(name).unwrap().unwrap();
            let loaded = crate::load_extension(&dir).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!(loaded.name(), name);
            assert!(dir.join("README.md").is_file(), "{name} ships its README");
            assert!(!manifest.skills.is_empty(), "{name} ships a skill");
            let values = manifest.resolve_options(&BTreeMap::new()).unwrap();
            for skill in &manifest.skills {
                let text = std::fs::read_to_string(dir.join(&skill.path))
                    .unwrap_or_else(|e| panic!("{name}: {}: {e}", skill.path));
                assert!(
                    text.starts_with("---\nname: "),
                    "{name}: {} has front matter",
                    skill.path
                );
                crate::schema::interpolate_options(&text, &values)
                    .unwrap_or_else(|e| panic!("{name}: {}: {e}", skill.path));
            }
        }
    }

    /// The tool tiers as M5 packages them: each connector's read and write
    /// tiers, the analytics connector read-only at the protocol floor (`"*"`,
    /// no write tier, a fixed `read-only` mode and no option to change it),
    /// and the others with the `access_mode` option of the spec example.
    #[test]
    fn test_marketing_connector_tiers_and_read_only_floor() {
        let (catalog, _cache) = catalog();
        type Tiers<'a> = (&'a str, &'a [&'a str], &'a [&'a str]);
        let expected: [Tiers<'_>; 4] = [
            (
                "hubspot-crm",
                &[
                    "hubspot.contacts.list",
                    "hubspot.companies.list",
                    "hubspot.deals.list",
                    "hubspot.pipelines.list",
                    "hubspot.deals.search",
                    "hubspot.pipelines.summary",
                    "hubspot.marketing_emails.list",
                ],
                &[
                    "hubspot.deals.update_stage",
                    "hubspot.notes.create",
                    "hubspot.tasks.create",
                    "hubspot.sequences.enroll",
                ],
            ),
            (
                "salesforce-crm",
                &["salesforce.soql.query", "salesforce.pipeline.hygiene"],
                &[
                    "salesforce.opportunities.update_stage",
                    "salesforce.notes.create",
                ],
            ),
            (
                "google-analytics-search-console",
                &[
                    "ga4.reports.run",
                    "ga4.reports.landing_pages",
                    "gsc.sites.list",
                    "gsc.search_analytics.query",
                    "gsc.url_inspection.inspect",
                    "gsc.ctr_anomalies.detect",
                ],
                &[],
            ),
            // WordPress.com's read is write-gated (operator option 2): the
            // session holds no WordPress.com credential.
            (
                "cms-social-publisher",
                &[
                    "webflow.items.list",
                    "x.posts.list",
                    "linkedin.posts.list",
                    "cms.preview.render",
                ],
                &[
                    "wordpress.posts.list",
                    "wordpress.posts.publish",
                    "webflow.items.publish",
                    "x.posts.create",
                    "linkedin.posts.create",
                ],
            ),
        ];
        for (name, read, write) in expected {
            let policy = policy(&catalog, name);
            assert_eq!(
                policy.read_only_tool_names().collect::<Vec<_>>(),
                read,
                "{name}"
            );
            let writes: Vec<&str> =
                policy.write_gated_tools.iter().map(|rule| rule.tool.as_str()).collect();
            assert_eq!(writes, write, "{name}");
            for tool in read {
                assert_eq!(
                    evaluate_connector_tool(policy, tool).tier(),
                    Some(crate::connector_capability::ConnectorTier::ReadOnly),
                    "{name}: {tool}"
                );
            }
            let has_mode_option = manifest(&catalog, name).option("access_mode").is_some();
            assert_eq!(has_mode_option, !write.is_empty(), "{name}");
        }

        let analytics = policy(&catalog, "google-analytics-search-console");
        assert_eq!(analytics.forbidden_tools, [FORBID_ALL_TOOLS]);
        let manifest_ga = manifest(&catalog, "google-analytics-search-console");
        assert_eq!(
            manifest_ga.mcp_servers[0].args.as_deref(),
            Some(
                &[
                    "google-analytics".to_string(),
                    "--mode".into(),
                    "read-only".into()
                ][..]
            )
        );
        for tool in [
            "ga4.properties.delete",
            "gsc.sitemaps.submit",
            "ga4.reports.run.x",
        ] {
            assert!(
                matches!(
                    evaluate_connector_tool(analytics, tool),
                    ConnectorToolDecision::Forbidden(ForbiddenReason::CatchAll)
                ),
                "{tool}"
            );
        }
        let mut widened = manifest_ga.clone();
        widened
            .connector_policy
            .as_mut()
            .unwrap()
            .write_gated_tools
            .push(WriteGatedToolRule {
                tool: "gsc.sitemaps.submit".into(),
                capability: "cms.publish.public".into(),
                amount_field: None,
                artifact_dir: "departments/marketing/outbox/sitemaps".into(),
                idempotent: false,
                escalate: Vec::new(),
            });
        let error = widened.validate().expect_err("a write tier beside the catch-all").to_string();
        assert!(error.contains("write_gated_tools must be empty"), "{error}");
    }

    /// Every write tool of the three write-gated connectors, sequence
    /// enrolment included, routes to
    /// `publication.approve` with no amount field and an artifact directory
    /// under the marketing outbox, and the gateway decision for each is a
    /// hold under exactly that rule; the forbidden destructive tools (bulk
    /// contact purges, record and post deletion) are refused by name.
    /// WordPress.com's read is write-gated too (operator option 2), under
    /// `publication.approve` with no amount, its proposals in the marketing
    /// inbox.
    #[test]
    fn test_marketing_write_tools_route_to_publication_approve() {
        let (catalog, _cache) = catalog();
        for name in ["hubspot-crm", "salesforce-crm", "cms-social-publisher"] {
            let policy = policy(&catalog, name);
            assert!(!policy.write_gated_tools.is_empty(), "{name}");
            for rule in &policy.write_gated_tools {
                assert_eq!(
                    rule.approval_category(),
                    Some("publication.approve"),
                    "{name}: {}",
                    rule.tool
                );
                assert_eq!(
                    rule.amount_field, None,
                    "{name}: {} moves no money",
                    rule.tool
                );
                let expected_dir = if rule.tool == WORDPRESS_READ {
                    "departments/marketing/inbox/wordpress/reads"
                } else {
                    "departments/marketing/outbox/"
                };
                assert!(
                    rule.artifact_dir.starts_with(expected_dir),
                    "{name}: {}: {}",
                    rule.tool,
                    rule.artifact_dir
                );
                match evaluate_connector_tool(policy, &rule.tool) {
                    ConnectorToolDecision::WriteGated(held) => assert_eq!(held, rule, "{name}"),
                    other => panic!("{name}: {} is {other:?}, not held", rule.tool),
                }
            }
            assert!(!policy.forbidden_tools.is_empty(), "{name}");
            for tool in &policy.forbidden_tools {
                assert!(
                    matches!(
                        evaluate_connector_tool(policy, tool),
                        ConnectorToolDecision::Forbidden(ForbiddenReason::Listed)
                    ),
                    "{name}: {tool}"
                );
            }
        }
        // Sequence enrolment and a social post are held, never read-only.
        for (name, tool) in [
            ("hubspot-crm", "hubspot.sequences.enroll"),
            ("cms-social-publisher", "x.posts.create"),
        ] {
            assert!(
                matches!(
                    evaluate_connector_tool(policy(&catalog, name), tool),
                    ConnectorToolDecision::WriteGated(_)
                ),
                "{name}: {tool}"
            );
        }
        assert!(
            policy(&catalog, "hubspot-crm")
                .forbidden_tools
                .iter()
                .any(|tool| tool == "hubspot.contacts.batch_archive")
        );
    }

    /// Operator option 2 on the WordPress.com question (2026-11-23;
    /// `specs/Department-SaaS-Connectors.md` § "WordPress.com gives the
    /// session no credential" and § Marketing and CRM connector handlers,
    /// "WordPress.com: every call is an approved call"):
    /// `cms-social-publisher` declares no WordPress.com session credential,
    /// so a launch has nothing to materialize or broker for `wordpress-com`;
    /// its only WordPress.com credential is the executor's
    /// `wordpress-com-write-oauth` (scope `posts`, in
    /// `WORDPRESS_COM_ACCESS_TOKEN`). Webflow, X and LinkedIn keep their
    /// read-scoped session credentials. `wordpress.posts.list` (the posts and
    /// the scheduled queue) is a `publication.approve` rule with no amount,
    /// first in the write tier, its proposals under
    /// `departments/marketing/inbox/wordpress/reads`, declared `idempotent`,
    /// and the gateway's decision for it is "hold"; the other providers'
    /// reads stay read-only. The `access_mode` option stays: the other
    /// providers' reads are served in `read-only` mode too.
    #[test]
    fn test_cms_social_gives_the_session_no_wordpress_credential_and_holds_its_read() {
        let (catalog, _cache) = catalog();
        let manifest = manifest(&catalog, "cms-social-publisher");
        let session: Vec<(&str, Option<&str>, &[String])> = manifest
            .credentials
            .iter()
            .map(|c| (c.name.as_str(), c.service.as_deref(), c.scopes.as_slice()))
            .collect();
        assert_eq!(
            session,
            [
                (
                    "webflow-site-token",
                    Some("webflow"),
                    &["cms:read".to_string()][..]
                ),
                (
                    "x-oauth",
                    Some("x"),
                    &["tweet.read".to_string(), "users.read".to_string()][..]
                ),
                (
                    "linkedin-oauth",
                    Some("linkedin"),
                    &["r_organization_social".to_string()][..]
                ),
            ],
            "the session gets no WordPress.com credential"
        );
        assert!(
            manifest
                .credentials
                .iter()
                .all(|c| c.service.as_deref() != Some("wordpress-com")
                    && c.inject_as
                        != crate::schema::InjectTarget::Env("WORDPRESS_COM_ACCESS_TOKEN".into())),
            "{:?}",
            manifest.credentials
        );
        let wordpress: Vec<_> = manifest
            .executor_credentials
            .iter()
            .filter(|c| c.service.as_deref() == Some("wordpress-com"))
            .collect();
        assert_eq!(wordpress.len(), 1, "{wordpress:?}");
        assert_eq!(wordpress[0].name, "wordpress-com-write-oauth");
        assert_eq!(wordpress[0].scopes, ["posts"]);
        assert_eq!(
            wordpress[0].inject_as,
            crate::schema::InjectTarget::Env("WORDPRESS_COM_ACCESS_TOKEN".into())
        );

        let policy = policy(&catalog, "cms-social-publisher");
        assert!(
            !policy.read_only_tool_names().any(|tool| tool.starts_with("wordpress.")),
            "{:?}",
            policy.read_only_tools
        );
        let rule = &policy.write_gated_tools[0];
        assert_eq!(rule.tool, WORDPRESS_READ, "the read rule comes first");
        assert_eq!(rule.approval_category(), Some("publication.approve"));
        assert_eq!(rule.amount_field, None);
        assert_eq!(
            rule.artifact_dir,
            "departments/marketing/inbox/wordpress/reads"
        );
        assert!(rule.idempotent);
        assert_eq!(
            evaluate_connector_tool(policy, WORDPRESS_READ),
            ConnectorToolDecision::WriteGated(rule)
        );
        for tool in ["webflow.items.list", "x.posts.list", "linkedin.posts.list"] {
            assert_eq!(
                evaluate_connector_tool(policy, tool).tier(),
                Some(crate::connector_capability::ConnectorTier::ReadOnly),
                "{tool}"
            );
        }
        // The publications keep their rules and are not declared idempotent.
        let idempotent: Vec<&str> = policy
            .write_gated_tools
            .iter()
            .filter(|rule| rule.idempotent)
            .map(|rule| rule.tool.as_str())
            .collect();
        assert_eq!(idempotent, [WORDPRESS_READ]);
        assert!(manifest.option("access_mode").is_some());
        assert!(manifest.requires.credentials);
    }

    /// The staging-draft tools (a draft created on HubSpot, WordPress.com or
    /// Webflow) wait on operator decision P, which settles whether such a
    /// draft is read-only, write-gated or a tier of its own. No tier names
    /// them, so the gateway refuses each as unclassified (fail closed); the
    /// local preview, which sends nothing, stays a read tool.
    #[test]
    fn test_marketing_staging_drafts_are_unclassified_until_decision_p() {
        let (catalog, _cache) = catalog();
        for (name, tool) in [
            ("cms-social-publisher", "wordpress.posts.create_draft"),
            ("cms-social-publisher", "webflow.items.create_draft"),
            ("hubspot-crm", "hubspot.marketing_emails.create_draft"),
        ] {
            let policy = policy(&catalog, name);
            assert!(
                !policy.read_only_tool_names().any(|t| t == tool)
                    && !policy.write_gated_tools.iter().any(|rule| rule.tool == tool)
                    && !policy.forbidden_tools.iter().any(|t| t == tool),
                "{name} classifies {tool}"
            );
            assert!(
                matches!(
                    evaluate_connector_tool(policy, tool),
                    ConnectorToolDecision::Forbidden(ForbiddenReason::Unlisted)
                ),
                "{name}: {tool}"
            );
        }
        assert_eq!(
            evaluate_connector_tool(
                policy(&catalog, "cms-social-publisher"),
                "cms.preview.render"
            )
            .tier(),
            Some(crate::connector_capability::ConnectorTier::ReadOnly)
        );
    }

    /// The egress hosts are the fixed hosts the spec and the handlers'
    /// compile-time bases name. Salesforce declares only
    /// `login.salesforce.com`: the per-tenant My Domain host template is
    /// pending approval, and the exact-host rule still refuses a template.
    #[test]
    fn test_marketing_egress_hosts_are_the_fixed_documented_hosts() {
        let (catalog, _cache) = catalog();
        for (name, hosts) in [
            ("hubspot-crm", &["api.hubapi.com"][..]),
            ("salesforce-crm", &["login.salesforce.com"][..]),
            (
                "google-analytics-search-console",
                &[
                    "analyticsdata.googleapis.com",
                    "searchconsole.googleapis.com",
                ][..],
            ),
            (
                "cms-social-publisher",
                &[
                    "public-api.wordpress.com",
                    "api.webflow.com",
                    "api.x.com",
                    "api.linkedin.com",
                ][..],
            ),
        ] {
            assert_eq!(policy(&catalog, name).allowed_egress_hosts, hosts, "{name}");
        }
        let mut templated = manifest(&catalog, "salesforce-crm").clone();
        templated
            .connector_policy
            .as_mut()
            .unwrap()
            .allowed_egress_hosts
            .push("${options.instance_host}".into());
        assert!(
            templated.validate().is_err(),
            "the tenant host template is not implemented"
        );
    }

    /// Every `shield_patterns` name of every marketing connector is a pattern
    /// of the Outbound Secret Shielding department registry, and every
    /// connector that reads CRM people shields `crm_contact_pii`.
    #[test]
    fn test_marketing_shield_patterns_resolve_in_the_department_registry() {
        let (catalog, _cache) = catalog();
        for (name, _) in MARKETING_CONNECTORS {
            let names = &policy(&catalog, name).shield_patterns;
            assert!(!names.is_empty(), "{name} shields its department data");
            let resolved = ah_active_proxy::shield::resolve_patterns(names)
                .unwrap_or_else(|unknown| panic!("{name}: {unknown}"));
            assert_eq!(resolved.len(), names.len(), "{name}");
        }
        for name in ["hubspot-crm", "salesforce-crm"] {
            assert!(
                policy(&catalog, name).shield_patterns.iter().any(|p| p == "crm_contact_pii"),
                "{name}"
            );
        }
    }

    /// `--with <connector>` through the layered store resolves each packaged
    /// marketing connector to itself, all four in the order given with a
    /// duplicate folded and a version pin kept.
    #[test]
    fn test_with_expands_each_marketing_connector() {
        let (catalog, _cache) = catalog();
        let installed_root = tempfile::tempdir().unwrap();
        let installed = DirExtensionStore::new(vec![installed_root.path().to_path_buf()]);
        let store = LayeredExtensionStore::new(&installed, &catalog);
        let strings = |items: &[&str]| items.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        for (name, _) in MARKETING_CONNECTORS {
            assert_eq!(
                expand_connector_selection_in(&strings(&[name]), &store).unwrap(),
                [name],
                "{name}"
            );
        }
        let all: Vec<&str> = MARKETING_CONNECTORS.iter().map(|(name, _)| *name).collect();
        let mut requested = strings(&all);
        requested.push("hubspot-crm".into());
        assert_eq!(
            expand_connector_selection_in(&requested, &store).unwrap(),
            all
        );
        assert_eq!(
            expand_connector_selection_in(&strings(&["cms-social-publisher@1.0.0"]), &store)
                .unwrap(),
            ["cms-social-publisher@1.0.0"]
        );
    }

    /// Decision K: `marketing-operations` is a built-in practice wrapping
    /// `ah-lib/skills/Marketing-Operations.md` as its one skill.
    #[test]
    fn test_marketing_operations_practice_wraps_the_skill() {
        let (catalog, _cache) = catalog();
        assert_eq!(catalog.problems(), &[] as &[String]);
        assert_practice_wraps_skill(&catalog, "marketing-operations", "Marketing-Operations");
    }

    /// Decision K: `--with marketing-suite` selects the preset, the three
    /// connectors § Department Preset Bundles names (not `salesforce-crm`)
    /// and the `marketing-operations` practice, and nothing else; naming
    /// `salesforce-crm` beside it adds it. On a launch path that cannot
    /// broker (decision C; M7d brokers the local and REST launches) a launch
    /// of the expanded stack is refused by its first credentialed write-gated
    /// connector.
    #[test]
    fn test_with_marketing_suite_expands_to_the_practice_and_its_connectors() {
        let (catalog, _cache) = catalog();
        let members = [
            "hubspot-crm",
            "google-analytics-search-console",
            "cms-social-publisher",
            "marketing-operations",
        ];
        assert_preset_expands_to(&catalog, "marketing-suite", &members);

        let installed_root = tempfile::tempdir().unwrap();
        let installed = DirExtensionStore::new(vec![installed_root.path().to_path_buf()]);
        let store = LayeredExtensionStore::new(&installed, &catalog);
        let strings = |items: &[&str]| items.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            expand_connector_selection_in(&strings(&["marketing-suite", "salesforce-crm"]), &store)
                .unwrap(),
            [
                "marketing-suite",
                "salesforce-crm",
                "hubspot-crm",
                "google-analytics-search-console",
                "cms-social-publisher",
                "marketing-operations",
            ]
        );

        let stack: Vec<(&str, &ExtensionManifest)> =
            members.iter().map(|name| (*name, manifest(&catalog, name))).collect();
        assert!(matches!(
            refuse_cleartext_write_gated_credentials(stack, ConnectorCredentialDelivery::Cleartext),
            Err(GatewayLaunchError::CleartextWriteGatedCredential { extension, .. })
                if extension == "hubspot-crm"
        ));
    }

    /// Operator decision C on a launch path that cannot broker (M7d brokers
    /// every connector credential on the local and REST launches): such a
    /// launch refuses each credentialed write-gated marketing connector,
    /// naming the connector and its first credential, while the read-only
    /// analytics connector launches; combined with it, the write-gated one
    /// refuses the launch.
    #[test]
    fn test_decision_c_refuses_each_credentialed_write_gated_marketing_connector() {
        let (catalog, _cache) = catalog();
        for (name, credential) in [
            ("hubspot-crm", "hubspot-oauth"),
            ("salesforce-crm", "sf-oauth"),
            // WordPress.com has no session credential (operator option 2):
            // the first one is Webflow's.
            ("cms-social-publisher", "webflow-site-token"),
        ] {
            assert_eq!(
                refuse_cleartext_write_gated_credentials(
                    [(name, manifest(&catalog, name))],
                    ConnectorCredentialDelivery::Cleartext
                ),
                Err(GatewayLaunchError::CleartextWriteGatedCredential {
                    extension: name.to_string(),
                    credential: credential.to_string(),
                }),
                "{name}"
            );
        }
        let analytics = manifest(&catalog, "google-analytics-search-console");
        assert_eq!(
            refuse_cleartext_write_gated_credentials(
                [("google-analytics-search-console", analytics)],
                ConnectorCredentialDelivery::Cleartext
            ),
            Ok(())
        );
        assert!(matches!(
            refuse_cleartext_write_gated_credentials([
                ("google-analytics-search-console", analytics),
                ("hubspot-crm", manifest(&catalog, "hubspot-crm")),
            ], ConnectorCredentialDelivery::Cleartext),
            Err(GatewayLaunchError::CleartextWriteGatedCredential { extension, .. })
                if extension == "hubspot-crm"
        ));
    }
}

#[cfg(test)]
mod legal_connector_tests {
    //! The three built-in Legal, Ops & Knowledge connector Extensions and the
    //! `legal-suite` preset of milestone M6 (`specs/Department-SaaS-Connectors.md`
    //! § "Legal, Ops & Knowledge Connectors" and § "Department Preset
    //! Bundles"), as shipped: the manifests and payloads embedded in the
    //! binary, read through the real catalog, the real schema validation, the
    //! real tool-tier decision, the real `--with` expansion and the real
    //! launch refusal. Nothing is mocked; the only fixture is an empty
    //! installed-Extension store in a tempdir, so that what resolves is the
    //! built-in.

    use super::*;
    use crate::capability::{ConnectorToolDecision, ForbiddenReason, evaluate_connector_tool};
    use crate::gateway_launch::{
        ConnectorCredentialDelivery, GatewayLaunchError, refuse_cleartext_write_gated_credentials,
    };
    use crate::schema::{
        CredentialKind, DEPARTMENT_PRESET_CATEGORY, FORBID_ALL_TOOLS, SAAS_CONNECTOR_CATEGORY,
    };
    use crate::store::DirExtensionStore;
    use crate::with_selection::expand_connector_selection_in;

    /// The three connector ids, the `ah-mcp-connector` handler each serves
    /// its MCP server with, and its department.
    const LEGAL_CONNECTORS: [(&str, &str, &str); 3] = [
        ("docusign-pandadoc-legal", "docusign-pandadoc", "legal"),
        ("google-workspace-docs", "google-workspace", "legal"),
        ("notion-knowledge", "notion", "ops"),
    ];

    /// The write tools that waited on operator decision O (the catalog's
    /// conditional or two-category wording) and whose slice of M6's write
    /// tools is not built yet, per connector. The Notion writes left this list
    /// with M6 S1, the PandaDoc writes with M6 S2 and the DocuSign writes with
    /// M6 S3a ([`WRITE_TIERS`]).
    const UNCLASSIFIED: [(&str, &[&str]); 1] = [(
        "google-workspace-docs",
        &["gdocs.comments.reply", "gdocs.suggestions.create"],
    )];

    /// One write-gated rule of § Legal and knowledge connector handlers,
    /// "Write tools": `(tool, capability, artifact_dir, idempotent)`.
    type WriteRule = (&'static str, &'static str, &'static str, bool);

    /// One credential as its table gives it: `(name, service, kind, scopes,
    /// inject_as env)`.
    type DeclaredCredential = (
        &'static str,
        &'static str,
        CredentialKind,
        &'static [&'static str],
        &'static str,
    );

    /// A connector whose write tier is built: its `ah-mcp-connector`
    /// handler, its rules, its session credentials (unchanged by the write
    /// tier) and its executor credentials, each exactly as the subsection's
    /// tables give them. M6 S1 builds Notion, M6 S2 the PandaDoc tools of
    /// `docusign-pandadoc-legal` and M6 S3a its DocuSign tools (their rules
    /// only); the Google Workspace slice adds its row here. Until M6 S3b
    /// (operator decision (a): no DocuSign session credential) the session
    /// credentials keep `docusign-oauth`, and `docusign-write-oauth` is not
    /// declared: the executor binds every executor credential of a
    /// connector, so declaring it would fail an approved PandaDoc write for
    /// an operator who sealed only PandaDoc (§ Legal and knowledge connector
    /// handlers, "When `docusign-write-oauth` is declared").
    struct WriteTier {
        connector: &'static str,
        handler: &'static str,
        rules: &'static [WriteRule],
        session_credentials: &'static [DeclaredCredential],
        executor_credentials: &'static [DeclaredCredential],
    }

    const WRITE_TIERS: &[WriteTier] = &[
        WriteTier {
            connector: "notion-knowledge",
            handler: "notion",
            rules: &[
                (
                    "notion.pages.update",
                    "knowledge.write",
                    "departments/ops/outbox/notion-page-updates",
                    true,
                ),
                (
                    "notion.databases.create_row",
                    "knowledge.write",
                    "departments/ops/outbox/notion-rows",
                    false,
                ),
            ],
            session_credentials: &[(
                "notion-integration-token",
                "notion",
                CredentialKind::BearerToken,
                &["read_content"],
                "NOTION_ACCESS_TOKEN",
            )],
            executor_credentials: &[(
                "notion-write-token",
                "notion",
                CredentialKind::BearerToken,
                &["update_content", "insert_content"],
                "NOTION_ACCESS_TOKEN",
            )],
        },
        WriteTier {
            connector: "docusign-pandadoc-legal",
            handler: "docusign-pandadoc",
            rules: &[
                (
                    "pandadoc.documents.create_from_template",
                    "contracts.draft",
                    "departments/legal/outbox/contract-drafts",
                    false,
                ),
                (
                    "pandadoc.documents.send",
                    "contracts.send",
                    "departments/legal/outbox/signature-requests",
                    false,
                ),
                (
                    "docusign.envelopes.create_draft",
                    "contracts.draft",
                    "departments/legal/outbox/contract-drafts",
                    false,
                ),
                (
                    "docusign.envelopes.send",
                    "contracts.send",
                    "departments/legal/outbox/signature-requests",
                    false,
                ),
            ],
            session_credentials: &[
                (
                    "docusign-oauth",
                    "docusign",
                    CredentialKind::OauthSubscription,
                    &["signature"],
                    "DOCUSIGN_ACCESS_TOKEN",
                ),
                (
                    "pandadoc-oauth",
                    "pandadoc",
                    CredentialKind::BearerToken,
                    &["read"],
                    "PANDADOC_ACCESS_TOKEN",
                ),
            ],
            executor_credentials: &[(
                "pandadoc-write-oauth",
                "pandadoc",
                CredentialKind::BearerToken,
                &["read", "write"],
                "PANDADOC_ACCESS_TOKEN",
            )],
        },
    ];

    fn catalog() -> (BuiltinCatalog, tempfile::TempDir) {
        let cache = tempfile::tempdir().unwrap();
        let catalog = BuiltinCatalog::discover(&AhLib::embedded())
            .with_cache_root(cache.path().to_path_buf());
        (catalog, cache)
    }

    fn manifest<'c>(catalog: &'c BuiltinCatalog, name: &str) -> &'c ExtensionManifest {
        &catalog.get(name).unwrap_or_else(|| panic!("{name} is a built-in")).manifest
    }

    fn policy<'c>(catalog: &'c BuiltinCatalog, name: &str) -> &'c crate::schema::ConnectorPolicy {
        manifest(catalog, name)
            .connector_policy
            .as_ref()
            .unwrap_or_else(|| panic!("{name} declares [connector_policy]"))
    }

    /// Each package resolves from the embedded tier, validates, is a
    /// `saas-connector` of its department that is not enabled by default,
    /// starts exactly `ah-mcp-connector <handler> --mode <mode>`, injects
    /// every credential as an environment variable, lists only exact egress
    /// hosts, and ships the README and skills its manifest names (their
    /// option references resolve); the payload loader accepts the
    /// materialized copy.
    #[test]
    fn test_legal_connector_packages_load_and_validate() {
        let (catalog, _cache) = catalog();
        assert_eq!(catalog.problems(), &[] as &[String]);
        for (name, handler, department) in LEGAL_CONNECTORS {
            let entry = catalog.get(name).unwrap_or_else(|| panic!("{name} is a built-in"));
            assert_eq!(entry.tier, AssetTier::Embedded, "{name}");
            let manifest = &entry.manifest;
            manifest.validate().unwrap_or_else(|e| panic!("{name}: {e}"));
            assert!(manifest.has_category(SAAS_CONNECTOR_CATEGORY), "{name}");
            assert_eq!(manifest.default_enabled, None, "{name} is opt-in");
            let policy = policy(&catalog, name);
            assert_eq!(policy.department, department, "{name}");
            for host in &policy.allowed_egress_hosts {
                assert!(
                    ah_domain_types::egress_host::validate_egress_host(host).is_ok(),
                    "{name}: {host} is an exact host"
                );
            }
            assert_eq!(manifest.mcp_servers.len(), 1, "{name}");
            let server = &manifest.mcp_servers[0];
            assert_eq!(
                server.command.as_deref(),
                Some("ah-mcp-connector"),
                "{name}"
            );
            let args = server.args.clone().unwrap_or_default();
            assert_eq!(
                args.len(),
                3,
                "{name}: exactly the closed grammar: {args:?}"
            );
            assert_eq!(
                (args[0].as_str(), args[1].as_str()),
                (handler, "--mode"),
                "{name}"
            );
            assert!(
                !manifest.credentials.is_empty(),
                "{name} declares its credentials"
            );
            for credential in &manifest.credentials {
                assert!(
                    matches!(credential.inject_as, crate::schema::InjectTarget::Env(_)),
                    "{name}: {}",
                    credential.name
                );
            }
            let dir = catalog.materialized_dir(name).unwrap().unwrap();
            let loaded = crate::load_extension(&dir).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!(loaded.name(), name);
            assert!(dir.join("README.md").is_file(), "{name} ships its README");
            assert!(!manifest.skills.is_empty(), "{name} ships a skill");
            let values = manifest.resolve_options(&BTreeMap::new()).unwrap();
            for skill in &manifest.skills {
                let text = std::fs::read_to_string(dir.join(&skill.path))
                    .unwrap_or_else(|e| panic!("{name}: {}: {e}", skill.path));
                assert!(text.starts_with("---\nname: "), "{name}: {}", skill.path);
                crate::schema::interpolate_options(&text, &values)
                    .unwrap_or_else(|e| panic!("{name}: {}: {e}", skill.path));
            }
        }
    }

    /// The read and forbidden tiers as M6 packages them, and none of the
    /// three forbids `"*"`: the catch-all would classify the tools still
    /// waiting on their slice as forbidden rather than leave them undecided.
    /// A connector without a write tier yet (Google Workspace until its
    /// slice) fixes its mode at `read-only` with no `access_mode` option; one
    /// with a write tier (Notion, M6 S1; PandaDoc/DocuSign, M6 S2) is checked
    /// by `legal_connector_tiers_capabilities_and_modes`.
    #[test]
    fn test_legal_connector_tiers_and_fixed_read_only_modes() {
        let (catalog, _cache) = catalog();
        type Tiers<'a> = (&'a str, &'a [&'a str], &'a [&'a str]);
        let expected: [Tiers<'_>; 3] = [
            (
                "docusign-pandadoc-legal",
                &[
                    "pandadoc.documents.list",
                    "pandadoc.documents.details",
                    "docusign.envelopes.list",
                    "legal.clauses.diff",
                ],
                &["pandadoc.documents.delete", "docusign.envelopes.delete"],
            ),
            (
                "google-workspace-docs",
                &[
                    "gdrive.files.list",
                    "gdocs.documents.markdown",
                    "gdocs.comments.list",
                    "gsheets.values.get",
                ],
                &[
                    "gdrive.files.delete",
                    "gdrive.files.trash",
                    "gdrive.permissions.create",
                ],
            ),
            (
                "notion-knowledge",
                &[
                    "notion.search",
                    "notion.pages.get",
                    "notion.pages.markdown",
                    "notion.databases.query",
                ],
                &["notion.pages.archive", "notion.blocks.delete"],
            ),
        ];
        for (name, read, forbidden) in expected {
            let policy = policy(&catalog, name);
            assert_eq!(
                policy.read_only_tool_names().collect::<Vec<_>>(),
                read,
                "{name}"
            );
            let write_tier = WRITE_TIERS.iter().any(|tier| tier.connector == name);
            assert_eq!(
                policy.write_gated_tools.is_empty(),
                !write_tier,
                "{name}: a write tier exactly when its slice is built"
            );
            assert_eq!(policy.forbidden_tools, forbidden, "{name}");
            assert!(
                !policy.forbidden_tools.iter().any(|t| t == FORBID_ALL_TOOLS),
                "{name}"
            );
            for tool in read {
                assert_eq!(
                    evaluate_connector_tool(policy, tool).tier(),
                    Some(crate::connector_capability::ConnectorTier::ReadOnly),
                    "{name}: {tool}"
                );
            }
            for tool in forbidden {
                assert!(
                    matches!(
                        evaluate_connector_tool(policy, tool),
                        ConnectorToolDecision::Forbidden(ForbiddenReason::Listed)
                    ),
                    "{name}: {tool}"
                );
            }
            if !write_tier {
                let manifest = manifest(&catalog, name);
                assert!(manifest.option("access_mode").is_none(), "{name}");
                assert_eq!(
                    manifest.mcp_servers[0].args.as_ref().unwrap()[2],
                    "read-only",
                    "{name}"
                );
            }
        }
    }

    /// Operator decision O: the Google Docs suggestions and comment replies
    /// ("`legal.approve` for legal folders") and the DocuSign and PandaDoc
    /// drafts and sends (the column "`legal.approve` /
    /// `publication.approve`") wait on their slice of M6's write tools. No
    /// tier names any of them, so the gateway refuses each as unclassified
    /// (fail closed, `Unlisted`, not `CatchAll`); the clause diff, which
    /// sends nothing, is a read tool. The Notion writes have their rules
    /// since M6 S1, the PandaDoc writes since M6 S2 and the DocuSign writes
    /// since M6 S3a (`legal_connector_tiers_capabilities_and_modes`); changed
    /// with S3a: the DocuSign row of [`UNCLASSIFIED`] is gone, and the test
    /// asserts instead that both DocuSign writes are write-gated.
    #[test]
    fn test_legal_decision_o_tools_are_unclassified() {
        let (catalog, _cache) = catalog();
        for (name, tools) in UNCLASSIFIED {
            let policy = policy(&catalog, name);
            for tool in tools {
                assert!(
                    !policy.read_only_tool_names().any(|t| t == *tool)
                        && !policy.write_gated_tools.iter().any(|rule| rule.tool == *tool)
                        && !policy.forbidden_tools.iter().any(|t| t == tool),
                    "{name} classifies {tool}"
                );
                assert!(
                    matches!(
                        evaluate_connector_tool(policy, tool),
                        ConnectorToolDecision::Forbidden(ForbiddenReason::Unlisted)
                    ),
                    "{name}: {tool}"
                );
            }
        }
        assert_eq!(
            evaluate_connector_tool(
                policy(&catalog, "docusign-pandadoc-legal"),
                "legal.clauses.diff"
            )
            .tier(),
            Some(crate::connector_capability::ConnectorTier::ReadOnly)
        );
        for tool in ["docusign.envelopes.create_draft", "docusign.envelopes.send"] {
            assert_eq!(
                evaluate_connector_tool(policy(&catalog, "docusign-pandadoc-legal"), tool).tier(),
                Some(crate::connector_capability::ConnectorTier::WriteGated),
                "{tool} left the unclassified tools with M6 S3a"
            );
        }
    }

    /// The egress hosts are the fixed hosts of each handler's compile-time
    /// bases; DocuSign's per-account base URI host is not declared (the
    /// tenant host template is pending), only the fixed `account.docusign.com`.
    #[test]
    fn test_legal_egress_hosts_are_the_fixed_documented_hosts() {
        let (catalog, _cache) = catalog();
        for (name, hosts) in [
            (
                "docusign-pandadoc-legal",
                &["api.pandadoc.com", "account.docusign.com"][..],
            ),
            (
                "google-workspace-docs",
                &[
                    "www.googleapis.com",
                    "docs.googleapis.com",
                    "sheets.googleapis.com",
                ][..],
            ),
            ("notion-knowledge", &["api.notion.com"][..]),
        ] {
            assert_eq!(policy(&catalog, name).allowed_egress_hosts, hosts, "{name}");
        }
    }

    /// Every `shield_patterns` name resolves in the Outbound Secret Shielding
    /// department registry, and both legal-department connectors shield
    /// `contract_signatory_pii`.
    #[test]
    fn test_legal_shield_patterns_resolve_in_the_department_registry() {
        let (catalog, _cache) = catalog();
        for (name, _, _) in LEGAL_CONNECTORS {
            let names = &policy(&catalog, name).shield_patterns;
            assert!(!names.is_empty(), "{name}");
            let resolved = ah_active_proxy::shield::resolve_patterns(names)
                .unwrap_or_else(|unknown| panic!("{name}: {unknown}"));
            assert_eq!(resolved.len(), names.len(), "{name}");
        }
        for name in ["docusign-pandadoc-legal", "google-workspace-docs"] {
            assert!(
                policy(&catalog, name)
                    .shield_patterns
                    .iter()
                    .any(|p| p == "contract_signatory_pii"),
                "{name}"
            );
        }
    }

    /// `--with` resolves each legal connector to itself, and the packaged
    /// `legal-suite` preset (a `department-preset` depending on exactly the
    /// three, with no practice dependency, so decision K does not apply) to
    /// itself and the three in declaration order; a duplicate is folded.
    #[test]
    fn test_with_expands_each_legal_connector_and_the_legal_suite() {
        let (catalog, _cache) = catalog();
        let installed_root = tempfile::tempdir().unwrap();
        let installed = DirExtensionStore::new(vec![installed_root.path().to_path_buf()]);
        let store = LayeredExtensionStore::new(&installed, &catalog);
        let strings = |items: &[&str]| items.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        for (name, _, _) in LEGAL_CONNECTORS {
            assert_eq!(
                expand_connector_selection_in(&strings(&[name]), &store).unwrap(),
                [name]
            );
        }
        let suite = manifest(&catalog, "legal-suite");
        suite.validate().unwrap();
        assert!(suite.has_category(DEPARTMENT_PRESET_CATEGORY));
        assert_eq!(
            suite.depends_on,
            [
                "docusign-pandadoc-legal",
                "google-workspace-docs",
                "notion-knowledge"
            ]
        );
        assert!(suite.connector_policy.is_none() && suite.mcp_servers.is_empty());
        assert_eq!(
            expand_connector_selection_in(&strings(&["legal-suite", "notion-knowledge"]), &store)
                .unwrap(),
            [
                "legal-suite",
                "notion-knowledge",
                "docusign-pandadoc-legal",
                "google-workspace-docs"
            ]
        );
        assert_eq!(
            expand_connector_selection_in(&strings(&["legal-suite"]), &store).unwrap(),
            [
                "legal-suite",
                "docusign-pandadoc-legal",
                "google-workspace-docs",
                "notion-knowledge"
            ]
        );
    }

    /// Operator decision C, on a launch path that cannot broker (M7d brokers
    /// the local and REST launches), refuses a credentialed connector with a
    /// write tier. The legal connector without one yet (Google Workspace,
    /// until its slice) launches. Notion has a write tier since M6 S1 and
    /// PandaDoc/DocuSign since M6 S2, so each of them and `legal-suite` are
    /// refused on such a path (`legal_connector_tiers_capabilities_and_modes`).
    #[test]
    fn test_decision_c_lets_the_read_only_legal_connectors_launch() {
        let (catalog, _cache) = catalog();
        let docs = manifest(&catalog, "google-workspace-docs");
        assert!(!docs.credentials.is_empty(), "it is credentialed");
        assert_eq!(
            refuse_cleartext_write_gated_credentials(
                [("google-workspace-docs", docs)],
                ConnectorCredentialDelivery::Cleartext
            ),
            Ok(())
        );
    }

    /// § Legal and knowledge connector handlers, "The write-gated mode" and
    /// "Write tools", for each connector whose write tier is built
    /// ([`WRITE_TIERS`]; M6 S1 is Notion, M6 S2 the PandaDoc tools, M6 S3a
    /// the DocuSign tools):
    ///
    /// - its `write_gated_tools` are exactly the subsection's rules, in
    ///   order: capability, `artifact_dir`, `idempotent`, no `amount_field`
    ///   (none moves money) and no `escalate`; the gateway puts each in the
    ///   write tier under that capability, whose class and bundle are the
    ///   capability section's: `record` and `publication.approve` for
    ///   `knowledge.write`, `draft` and `legal.approve` for `contracts.draft`,
    ///   `binding` and `legal.approve` for `contracts.send`;
    /// - it declares `access_mode` exactly as `stripe-finance` does (an enum
    ///   of `read-only` and `write-gated`, default `write-gated`, label
    ///   "Connector access policy mode") and starts its server with
    ///   `<handler> --mode ${options.access_mode}`, which resolves to
    ///   `write-gated` by default and `read-only` when chosen;
    /// - its session credentials are unchanged and its executor credentials
    ///   are exactly the subsection's table;
    /// - operator decision C, as M7d left it: on a launch path that cannot
    ///   broker, it is refused naming the connector and its session
    ///   credential, whatever `access_mode` says (the refusal is about the
    ///   declared write tier), and so is the `legal-suite` stack; a brokered
    ///   launch (the local and REST task launches) lets both through. The
    ///   credential named is the first session credential, never an
    ///   executor credential (no launch puts one into the sandbox):
    ///   `docusign-oauth` for `docusign-pandadoc-legal` until M6 S3b drops
    ///   it, `pandadoc-oauth` after.
    #[test]
    fn legal_connector_tiers_capabilities_and_modes() {
        use crate::connector_capability::{CapabilityClass, ConnectorTier};

        let (catalog, _cache) = catalog();
        let credentials = |declared: &[crate::schema::Credential]| {
            declared
                .iter()
                .map(|c| {
                    (
                        c.name.clone(),
                        c.service.clone(),
                        c.kind,
                        c.scopes.clone(),
                        c.inject_as.clone(),
                    )
                })
                .collect::<Vec<_>>()
        };
        let expected_credentials = |table: &[DeclaredCredential]| {
            table
                .iter()
                .map(|(name, service, kind, scopes, env)| {
                    (
                        name.to_string(),
                        Some(service.to_string()),
                        *kind,
                        scopes.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
                        crate::schema::InjectTarget::Env(env.to_string()),
                    )
                })
                .collect::<Vec<_>>()
        };
        for tier in WRITE_TIERS {
            let name = tier.connector;
            let manifest = manifest(&catalog, name);
            let policy = policy(&catalog, name);

            // The rules.
            for rule in &policy.write_gated_tools {
                assert_eq!(rule.amount_field, None, "{name}: {}", rule.tool);
                assert!(rule.escalate.is_empty(), "{name}: {}", rule.tool);
            }
            let declared: Vec<(&str, &str, &str, bool)> = policy
                .write_gated_tools
                .iter()
                .map(|rule| {
                    (
                        rule.tool.as_str(),
                        rule.capability.as_str(),
                        rule.artifact_dir.as_str(),
                        rule.idempotent,
                    )
                })
                .collect();
            assert_eq!(declared, tier.rules, "{name}: the rules, in order");
            for (tool, capability, _, _) in tier.rules {
                let decision = evaluate_connector_tool(policy, tool);
                assert_eq!(
                    decision.tier(),
                    Some(ConnectorTier::WriteGated),
                    "{name}: {tool}"
                );
                let entry = decision.capability().unwrap_or_else(|| panic!("{tool}"));
                assert_eq!(entry.name, *capability, "{name}: {tool}");
                let (class, bundle) = match *capability {
                    "knowledge.write" => (CapabilityClass::Record, "publication.approve"),
                    "contracts.draft" => (CapabilityClass::Draft, "legal.approve"),
                    "contracts.send" => (CapabilityClass::Binding, "legal.approve"),
                    other => panic!("{name}: {tool}: no expectation for {other}"),
                };
                assert_eq!(entry.class, class, "{tool}");
                assert_eq!(entry.bundle.as_str(), bundle, "{tool}");
                assert!(entry.limit_fields.is_empty(), "{tool}");
            }

            // The mode option and the server's arguments.
            let option = manifest
                .option("access_mode")
                .unwrap_or_else(|| panic!("{name} declares access_mode"));
            assert_eq!(
                option.option_type,
                crate::schema::OptionType::Enum,
                "{name}"
            );
            assert_eq!(option.enum_values, ["read-only", "write-gated"], "{name}");
            assert_eq!(
                option.default,
                Some(crate::schema::OptionValue::Str("write-gated".into())),
                "{name}"
            );
            assert_eq!(
                option.label.as_deref(),
                Some("Connector access policy mode"),
                "{name}"
            );
            let args = manifest.mcp_servers[0].args.clone().unwrap_or_default();
            assert_eq!(
                args,
                [tier.handler, "--mode", "${options.access_mode}"],
                "{name}"
            );
            for (chosen, mode) in [(None, "write-gated"), (Some("read-only"), "read-only")] {
                let mut given = BTreeMap::new();
                if let Some(chosen) = chosen {
                    given.insert("access_mode".to_string(), chosen.to_string());
                }
                let values =
                    manifest.resolve_options(&given).unwrap_or_else(|e| panic!("{name}: {e}"));
                let resolved: Vec<String> = args
                    .iter()
                    .map(|arg| crate::schema::interpolate_options(arg, &values).unwrap())
                    .collect();
                assert_eq!(resolved, [tier.handler, "--mode", mode], "{name}");
            }

            // The credentials.
            assert_eq!(
                credentials(&manifest.credentials),
                expected_credentials(tier.session_credentials),
                "{name}: the session's credentials are unchanged"
            );
            assert_eq!(
                credentials(&manifest.executor_credentials),
                expected_credentials(tier.executor_credentials),
                "{name}: the executor credentials"
            );
            // What the approved-call executor binds for any call of the
            // connector: exactly its executor credentials, each into its
            // declared variable, and never a session credential (for
            // `docusign-pandadoc-legal` since M6 S3a: only
            // `pandadoc-write-oauth`, so a DocuSign call carries no
            // DocuSign credential at all until S3b, and a PandaDoc write
            // needs only PandaDoc's).
            let plan = crate::approved_call::plan_approved_call(
                name,
                "prop_01JE6D0C5GN000000000000001",
                manifest,
                true,
                crate::approved_call::ApprovedCallSandbox::default(),
                crate::approved_call::ApprovedCallSession::unregistered_on_trusted_server(),
            )
            .unwrap_or_else(|e| panic!("{name}: {e}"));
            let planned: Vec<(&str, &str, &str)> = plan
                .credentials
                .iter()
                .map(|b| (b.credential.as_str(), b.service.as_str(), b.env.as_str()))
                .collect();
            let expected_plan: Vec<(&str, &str, &str)> = tier
                .executor_credentials
                .iter()
                .map(|(name, service, _, _, env)| (*name, *service, *env))
                .collect();
            assert_eq!(planned, expected_plan, "{name}: the executor's bindings");
            for (session, ..) in tier.session_credentials {
                assert!(
                    !planned.iter().any(|(bound, ..)| bound == session),
                    "{name}: the executor never binds the session's {session}"
                );
            }

            // Operator decision C, as M7d left it.
            let session_credential = tier.session_credentials[0].0;
            assert_eq!(
                refuse_cleartext_write_gated_credentials(
                    [(name, manifest)],
                    ConnectorCredentialDelivery::Cleartext
                ),
                Err(GatewayLaunchError::CleartextWriteGatedCredential {
                    extension: name.to_string(),
                    credential: session_credential.to_string(),
                }),
                "{name}: refused where it cannot be brokered"
            );
            assert_eq!(
                refuse_cleartext_write_gated_credentials(
                    [(name, manifest)],
                    ConnectorCredentialDelivery::Brokered
                ),
                Ok(()),
                "{name}: a brokered launch lets it through"
            );
        }

        // `legal-suite`: its stack is refused where it cannot be brokered,
        // naming the first member with a write tier, and launches brokered.
        let suite = manifest(&catalog, "legal-suite");
        let members: Vec<(&str, &ExtensionManifest)> = suite
            .depends_on
            .iter()
            .map(|member| (member.as_str(), manifest(&catalog, member)))
            .collect();
        let first_with_a_write_tier = members
            .iter()
            .find(|(member, _)| WRITE_TIERS.iter().any(|tier| tier.connector == *member))
            .map(|(member, _)| *member)
            .expect("a legal-suite member has a write tier");
        assert!(matches!(
            refuse_cleartext_write_gated_credentials(
                members.iter().copied(),
                ConnectorCredentialDelivery::Cleartext
            ),
            Err(GatewayLaunchError::CleartextWriteGatedCredential { extension, .. })
                if extension == first_with_a_write_tier
        ));
        assert_eq!(
            refuse_cleartext_write_gated_credentials(
                members.iter().copied(),
                ConnectorCredentialDelivery::Brokered
            ),
            Ok(())
        );
    }
}

#[cfg(test)]
mod connector_capability_registry_tests {
    //! The registry test of `specs/Department-SaaS-Connectors.md` §
    //! "Capabilities and Grant Bundles for Connector Tool Calls": over every
    //! built-in `saas-connector`, the invariant the presets rely on, the
    //! capability and tier of each tool exactly as the section's tables give
    //! them, and the routing of each rule unchanged. It reads the real
    //! embedded manifests through the real catalog; no test double is used.

    use std::collections::{BTreeMap, BTreeSet};

    use super::*;
    use crate::capability::evaluate_connector_tool;
    use crate::connector_capability::{CapabilityClass, ConnectorTier, is_read_tier_class};
    use crate::schema::SAAS_CONNECTOR_CATEGORY;

    const R: Option<ConnectorTier> = Some(ConnectorTier::ReadOnly);
    const W: Option<ConnectorTier> = Some(ConnectorTier::WriteGated);

    /// `(connector, tool, capability, tier)` from the section's two tables.
    /// A tool whose tier is `None` is one of the tools that wait on decisions
    /// P and O: the section gives it a capability, and this slice keeps it in
    /// no tier.
    #[rustfmt::skip]
    const SECTION: &[(&str, &str, &str, Option<ConnectorTier>)] = &[
        // Read and local capabilities.
        ("stripe-finance", "stripe.balance.get", "payments.read", R),
        ("stripe-finance", "stripe.balance_transactions.list", "payments.read", R),
        ("stripe-finance", "stripe.customers.get", "payments.read", R),
        ("stripe-finance", "stripe.invoices.list", "payments.read", R),
        ("stripe-finance", "stripe.invoices.get", "payments.read", R),
        ("stripe-finance", "stripe.subscriptions.list", "payments.read", R),
        ("stripe-finance", "stripe.disputes.list", "payments.read", R),
        ("stripe-finance", "stripe.events.list", "payments.read", R),
        ("stripe-finance", "stripe.payouts.list", "payments.read", R),
        ("stripe-finance", "stripe.radar.early_fraud_warnings.list", "payments.read", R),
        ("quickbooks-accounting", "quickbooks.accounts.list", "ledger.read", W),
        ("quickbooks-accounting", "quickbooks.bills.list", "ledger.read", W),
        ("quickbooks-accounting", "quickbooks.reports.balance_sheet", "ledger.read", W),
        ("quickbooks-accounting", "quickbooks.reports.profit_and_loss", "ledger.read", W),
        ("quickbooks-accounting", "quickbooks.reports.general_ledger", "ledger.read", W),
        ("quickbooks-accounting", "quickbooks.reports.trial_balance", "ledger.read", W),
        ("xero-accounting", "xero.connections.list", "ledger.read", R),
        ("xero-accounting", "xero.bank_transactions.list", "ledger.read", R),
        ("xero-accounting", "xero.invoices.list", "ledger.read", R),
        ("xero-accounting", "xero.currencies.list", "ledger.read", R),
        ("xero-accounting", "xero.tracking_categories.list", "ledger.read", R),
        ("xero-accounting", "xero.reports.aged_payables", "ledger.read", R),
        ("xero-accounting", "xero.reports.aged_receivables", "ledger.read", R),
        ("xero-accounting", "xero.reports.profit_and_loss", "ledger.read", R),
        ("xero-accounting", "xero.reports.balance_sheet", "ledger.read", R),
        ("mercury-brex-treasury", "mercury.accounts.list", "treasury.read", R),
        ("mercury-brex-treasury", "mercury.accounts.get", "treasury.read", R),
        ("mercury-brex-treasury", "mercury.transactions.list", "treasury.read", R),
        ("mercury-brex-treasury", "brex.cash_accounts.list", "treasury.read", R),
        ("mercury-brex-treasury", "brex.cash_transactions.list", "treasury.read", R),
        ("mercury-brex-treasury", "brex.card_accounts.list", "treasury.read", R),
        ("mercury-brex-treasury", "brex.card_transactions.list", "treasury.read", R),
        ("hubspot-crm", "hubspot.contacts.list", "crm.read", R),
        ("hubspot-crm", "hubspot.companies.list", "crm.read", R),
        ("hubspot-crm", "hubspot.deals.list", "crm.read", R),
        ("hubspot-crm", "hubspot.pipelines.list", "crm.read", R),
        ("hubspot-crm", "hubspot.deals.search", "crm.read", R),
        ("hubspot-crm", "hubspot.pipelines.summary", "crm.read", R),
        ("salesforce-crm", "salesforce.soql.query", "crm.read", R),
        ("salesforce-crm", "salesforce.pipeline.hygiene", "crm.read", R),
        ("hubspot-crm", "hubspot.marketing_emails.list", "email.read", R),
        ("google-analytics-search-console", "ga4.reports.run", "analytics.read", R),
        ("google-analytics-search-console", "ga4.reports.landing_pages", "analytics.read", R),
        ("google-analytics-search-console", "gsc.sites.list", "analytics.read", R),
        ("google-analytics-search-console", "gsc.search_analytics.query", "analytics.read", R),
        ("google-analytics-search-console", "gsc.url_inspection.inspect", "analytics.read", R),
        ("google-analytics-search-console", "gsc.ctr_anomalies.detect", "analytics.read", R),
        ("cms-social-publisher", "webflow.items.list", "cms.read", R),
        ("cms-social-publisher", "wordpress.posts.list", "cms.read", W),
        ("cms-social-publisher", "x.posts.list", "social.read", R),
        ("cms-social-publisher", "linkedin.posts.list", "social.read", R),
        ("cms-social-publisher", "cms.preview.render", "cms.preview", R),
        ("google-workspace-docs", "gdrive.files.list", "docs.read", R),
        ("google-workspace-docs", "gdocs.documents.markdown", "docs.read", R),
        ("google-workspace-docs", "gdocs.comments.list", "docs.read", R),
        ("google-workspace-docs", "gsheets.values.get", "docs.read", R),
        ("notion-knowledge", "notion.search", "knowledge.read", R),
        ("notion-knowledge", "notion.pages.get", "knowledge.read", R),
        ("notion-knowledge", "notion.pages.markdown", "knowledge.read", R),
        ("notion-knowledge", "notion.databases.query", "knowledge.read", R),
        ("docusign-pandadoc-legal", "pandadoc.documents.list", "contracts.read", R),
        ("docusign-pandadoc-legal", "pandadoc.documents.details", "contracts.read", R),
        ("docusign-pandadoc-legal", "docusign.envelopes.list", "contracts.read", R),
        ("docusign-pandadoc-legal", "legal.clauses.diff", "contracts.diff", R),
        // Write capabilities.
        ("stripe-finance", "stripe.refunds.create", "payments.refund", W),
        ("stripe-finance", "stripe.credit_notes.create", "billing.credit_note.issue", W),
        ("xero-accounting", "xero.bills.create_draft", "billing.draft.create", W),
        ("xero-accounting", "xero.credit_notes.create_draft", "billing.draft.create", W),
        ("quickbooks-accounting", "quickbooks.invoices.create", "billing.invoice.create", W),
        ("quickbooks-accounting", "quickbooks.journal_entries.create", "ledger.journal_entry.post", W),
        ("quickbooks-accounting", "quickbooks.bills.categorize", "ledger.categorize", W),
        ("stripe-finance", "stripe.disputes.submit_evidence", "disputes.evidence.submit", W),
        ("cms-social-publisher", "wordpress.posts.create_draft", "cms.draft.create", None),
        ("cms-social-publisher", "webflow.items.create_draft", "cms.draft.create", None),
        ("cms-social-publisher", "wordpress.posts.publish", "cms.publish.public", W),
        ("cms-social-publisher", "webflow.items.publish", "cms.publish.public", W),
        ("cms-social-publisher", "x.posts.create", "social.post.public", W),
        ("cms-social-publisher", "linkedin.posts.create", "social.post.public", W),
        ("hubspot-crm", "hubspot.marketing_emails.create_draft", "email.draft.create", None),
        ("hubspot-crm", "hubspot.sequences.enroll", "email.sequence.enroll", W),
        ("hubspot-crm", "hubspot.deals.update_stage", "crm.record.update", W),
        ("hubspot-crm", "hubspot.notes.create", "crm.record.update", W),
        ("hubspot-crm", "hubspot.tasks.create", "crm.record.update", W),
        ("salesforce-crm", "salesforce.opportunities.update_stage", "crm.record.update", W),
        ("salesforce-crm", "salesforce.notes.create", "crm.record.update", W),
        ("google-workspace-docs", "gdocs.suggestions.create", "docs.suggest", None),
        ("google-workspace-docs", "gdocs.comments.reply", "docs.suggest", None),
        ("docusign-pandadoc-legal", "pandadoc.documents.create_from_template", "contracts.draft", W),
        ("docusign-pandadoc-legal", "docusign.envelopes.create_draft", "contracts.draft", W),
        ("docusign-pandadoc-legal", "pandadoc.documents.send", "contracts.send", W),
        ("docusign-pandadoc-legal", "docusign.envelopes.send", "contracts.send", W),
        ("notion-knowledge", "notion.pages.update", "knowledge.write", W),
        ("notion-knowledge", "notion.databases.create_row", "knowledge.write", W),
    ];

    /// The request category each connector's `write_gated_tools` rules
    /// named before capabilities replaced `approval_category`. Only these six
    /// connectors had rules.
    const CATEGORY_BEFORE: &[(&str, &str)] = &[
        ("stripe-finance", "spend.approve"),
        ("quickbooks-accounting", "spend.approve"),
        ("xero-accounting", "spend.approve"),
        ("hubspot-crm", "publication.approve"),
        ("salesforce-crm", "publication.approve"),
        ("cms-social-publisher", "publication.approve"),
    ];

    /// The connectors that gained their first rules after capabilities
    /// replaced `approval_category`, with the bundle their rules route to
    /// (M6's write tools: § Legal and knowledge connector handlers, "Write
    /// tools"). They had no category before, so their routing is the
    /// capability's bundle as the section's write table gives it: Notion's
    /// (M6 S1) and the writes of `docusign-pandadoc-legal` (PandaDoc's, M6
    /// S2, and DocuSign's, M6 S3a; `contracts.draft` and `contracts.send` are
    /// both `legal.approve`). The Google Workspace slice adds its own.
    const CATEGORY_SINCE: &[(&str, &str)] = &[
        ("notion-knowledge", "publication.approve"),
        ("docusign-pandadoc-legal", "legal.approve"),
    ];

    const CONNECTORS: [&str; 11] = [
        "stripe-finance",
        "quickbooks-accounting",
        "xero-accounting",
        "mercury-brex-treasury",
        "hubspot-crm",
        "salesforce-crm",
        "google-analytics-search-console",
        "cms-social-publisher",
        "google-workspace-docs",
        "notion-knowledge",
        "docusign-pandadoc-legal",
    ];

    fn catalog() -> (BuiltinCatalog, tempfile::TempDir) {
        let cache = tempfile::tempdir().unwrap();
        let catalog = BuiltinCatalog::discover(&AhLib::embedded())
            .with_cache_root(cache.path().to_path_buf());
        (catalog, cache)
    }

    /// Every operation of every built-in connector has exactly the
    /// capability and tier the section gives it; the P and O tools stay in
    /// no tier; the invariant holds; and there are 64 read and local
    /// operations.
    #[test]
    fn test_every_builtin_operation_has_the_sections_capability_and_tier() {
        let (catalog, _cache) = catalog();
        let connectors: BTreeSet<&str> = catalog
            .entries()
            .filter(|entry| entry.manifest.has_category(SAAS_CONNECTOR_CATEGORY))
            .map(|entry| entry.manifest.name.as_str())
            .collect();
        assert_eq!(connectors, CONNECTORS.into_iter().collect::<BTreeSet<_>>());

        // What the manifests declare: (connector, tool) -> (capability, tier).
        let mut declared: BTreeMap<(&str, &str), (&str, ConnectorTier)> = BTreeMap::new();
        let mut read_or_local = 0;
        for name in CONNECTORS {
            let manifest = &catalog.get(name).unwrap().manifest;
            manifest.validate().unwrap_or_else(|error| panic!("{name}: {error}"));
            let policy = manifest.connector_policy.as_ref().unwrap();
            for entry in &policy.read_only_tools {
                let capability = entry.capability_entry().expect("registered");
                // The invariant: the read tier holds only read and local.
                assert!(
                    is_read_tier_class(capability.class),
                    "{name}: {}",
                    entry.tool
                );
                read_or_local += 1;
                declared.insert(
                    (name, entry.tool.as_str()),
                    (entry.capability.as_str(), ConnectorTier::ReadOnly),
                );
            }
            for rule in &policy.write_gated_tools {
                let capability = rule.capability_entry().expect("registered");
                if is_read_tier_class(capability.class) {
                    read_or_local += 1;
                }
                assert!(rule.escalate.is_empty(), "{name}: {}", rule.tool);
                declared.insert(
                    (name, rule.tool.as_str()),
                    (rule.capability.as_str(), ConnectorTier::WriteGated),
                );
            }
            for adapter in &manifest.trigger_adapters {
                assert_eq!(
                    adapter.capability_entry().map(|c| c.class),
                    Some(CapabilityClass::Read),
                    "{name}: {}",
                    adapter.id
                );
            }
            // The decision of the gateway yields the same capability and tier.
            for ((connector, tool), (capability, tier)) in &declared {
                if *connector != name {
                    continue;
                }
                let decision = evaluate_connector_tool(policy, tool);
                assert_eq!(decision.tier(), Some(*tier), "{name}: {tool}");
                assert_eq!(
                    decision.capability().map(|c| c.name),
                    Some(*capability),
                    "{name}: {tool}"
                );
            }
        }
        assert_eq!(read_or_local, 64);

        let expected: BTreeMap<(&str, &str), (&str, ConnectorTier)> = SECTION
            .iter()
            .filter_map(|(c, t, cap, tier)| tier.map(|tier| ((*c, *t), (*cap, tier))))
            .collect();
        assert_eq!(declared, expected);
        // The tools waiting on P and O are in no tier: the gateway refuses
        // them, and none of them has a capability.
        for (connector, tool, _, tier) in SECTION {
            if tier.is_none() {
                let policy =
                    catalog.get(connector).unwrap().manifest.connector_policy.as_ref().unwrap();
                let decision = evaluate_connector_tool(policy, tool);
                assert_eq!(decision.tier(), None, "{connector}: {tool}");
                assert_eq!(decision.capability(), None, "{connector}: {tool}");
            }
        }
        // Every capability of the registry appears in the section's table.
        let named: BTreeSet<&str> = SECTION.iter().map(|(_, _, cap, _)| *cap).collect();
        let registry: BTreeSet<&str> = crate::connector_capability::CONNECTOR_CAPABILITIES
            .iter()
            .map(|c| c.name)
            .filter(|name| *name != "docs.suggest.legal")
            .collect();
        assert_eq!(
            named, registry,
            "docs.suggest.legal is selected by an escalate condition only"
        );
    }

    /// The manifests of every built-in connector, as the server's catalog
    /// lists them.
    fn builtin_connectors(catalog: &BuiltinCatalog) -> Vec<&ExtensionManifest> {
        catalog
            .entries()
            .filter(|entry| entry.manifest.has_category(SAAS_CONNECTOR_CATEGORY))
            .map(|entry| &entry.manifest)
            .collect()
    }

    /// One row of [`REGISTRY_ROWS`]: `(capability, class, bundle, refines,
    /// tiers, trigger operation, limit fields, default cancel window)`.
    type SectionRow = (
        &'static str,
        &'static str,
        &'static str,
        Option<&'static str>,
        &'static [&'static str],
        bool,
        &'static [&'static str],
        u64,
    );

    /// `(capability, class, bundle, refines, tiers, trigger operation, limit
    /// fields, default cancel window)` of every connector entry, from the
    /// section's tables: the read table's tiers, `write_gated` for every
    /// write, "amount" where the write table says so, `0` seconds for `read`
    /// and `local` and `600` otherwise, and no trigger operation, because no
    /// built-in connector declares a `[[trigger_adapters]]` entry yet (all of
    /// them wait on GW8).
    #[rustfmt::skip]
    const REGISTRY_ROWS: &[SectionRow] = &[
        ("payments.read", "read", "spend.approve", None, &["read_only"], false, &[], 0),
        ("ledger.read", "read", "spend.approve", None, &["read_only", "write_gated"], false, &[], 0),
        ("treasury.read", "read", "spend.approve", None, &["read_only"], false, &[], 0),
        ("crm.read", "read", "publication.approve", None, &["read_only"], false, &[], 0),
        ("email.read", "read", "publication.approve", None, &["read_only"], false, &[], 0),
        ("analytics.read", "read", "publication.approve", None, &["read_only"], false, &[], 0),
        ("cms.read", "read", "publication.approve", None, &["read_only", "write_gated"], false, &[], 0),
        ("social.read", "read", "publication.approve", None, &["read_only"], false, &[], 0),
        ("cms.preview", "local", "publication.approve", None, &["read_only"], false, &[], 0),
        ("docs.read", "read", "legal.approve", None, &["read_only"], false, &[], 0),
        ("knowledge.read", "read", "publication.approve", None, &["read_only"], false, &[], 0),
        ("contracts.read", "read", "legal.approve", None, &["read_only"], false, &[], 0),
        ("contracts.diff", "local", "legal.approve", None, &["read_only"], false, &[], 0),
        ("payments.refund", "spend", "spend.approve", None, &["write_gated"], false, &["amount"], 600),
        ("billing.credit_note.issue", "spend", "spend.approve", None, &["write_gated"], false, &["amount"], 600),
        ("billing.draft.create", "draft", "spend.approve", None, &["write_gated"], false, &["amount"], 600),
        ("billing.invoice.create", "spend", "spend.approve", None, &["write_gated"], false, &[], 600),
        ("ledger.journal_entry.post", "spend", "spend.approve", None, &["write_gated"], false, &["amount"], 600),
        ("ledger.categorize", "spend", "spend.approve", None, &["write_gated"], false, &[], 600),
        ("disputes.evidence.submit", "outward", "spend.approve", None, &["write_gated"], false, &[], 600),
        ("cms.draft.create", "draft", "publication.approve", None, &["write_gated"], false, &[], 600),
        ("cms.publish.public", "outward", "publication.approve", None, &["write_gated"], false, &[], 600),
        ("social.post.public", "outward", "publication.approve", None, &["write_gated"], false, &[], 600),
        ("email.draft.create", "draft", "publication.approve", None, &["write_gated"], false, &[], 600),
        ("email.sequence.enroll", "outward", "publication.approve", None, &["write_gated"], false, &[], 600),
        ("crm.record.update", "record", "publication.approve", None, &["write_gated"], false, &[], 600),
        ("docs.suggest", "outward", "publication.approve", None, &["write_gated"], false, &[], 600),
        ("docs.suggest.legal", "outward", "legal.approve", Some("docs.suggest"), &["write_gated"], false, &[], 600),
        ("contracts.draft", "draft", "legal.approve", None, &["write_gated"], false, &[], 600),
        ("contracts.send", "binding", "legal.approve", None, &["write_gated"], false, &[], 600),
        ("knowledge.write", "record", "publication.approve", None, &["write_gated"], false, &[], 600),
    ];

    /// The registry entries built from the built-in manifests are accepted by
    /// the generic layer beside the step capabilities, collide with none of
    /// them, and carry exactly the section's attributes.
    #[test]
    fn test_registry_entries_from_the_builtin_manifests_are_the_sections() {
        use ah_rest_api_contract::{Capability, CapabilityRegistry};

        use crate::connector_capability::{
            connector_capability_registry, connector_registry_entries,
        };

        let (catalog, _cache) = catalog();
        let connectors = builtin_connectors(&catalog);
        assert_eq!(connectors.len(), CONNECTORS.len());
        let entries = connector_registry_entries(connectors.iter().copied());
        type Row<'a> = (
            &'a str,
            &'a str,
            &'a str,
            Option<&'a str>,
            Vec<&'a str>,
            bool,
            Vec<&'a str>,
            u64,
        );
        let actual: Vec<Row<'_>> = entries
            .iter()
            .map(|entry| {
                assert_eq!(entry.family, entry.name.split('.').next().unwrap());
                (
                    entry.name.as_str(),
                    entry.class.as_str(),
                    entry.bundle.as_str(),
                    entry.refines.as_deref(),
                    entry.tiers.iter().map(String::as_str).collect(),
                    entry.has_trigger_operation,
                    entry.limit_fields.iter().map(|field| field.as_str()).collect(),
                    entry.default_cancel_window_seconds,
                )
            })
            .collect();
        let expected: Vec<Row<'_>> = REGISTRY_ROWS
            .iter()
            .map(
                |(name, class, bundle, refines, tiers, trigger, limits, window)| {
                    (
                        *name,
                        *class,
                        *bundle,
                        *refines,
                        tiers.to_vec(),
                        *trigger,
                        limits.to_vec(),
                        *window,
                    )
                },
            )
            .collect();
        assert_eq!(actual, expected);

        let registry = connector_capability_registry(connectors.iter().copied())
            .expect("the generic layer accepts the connector entries");
        let steps = CapabilityRegistry::steps();
        assert_eq!(
            registry.entries().count(),
            steps.entries().count() + REGISTRY_ROWS.len(),
            "no connector capability collides with a step capability"
        );
        for step in Capability::ALL {
            assert_eq!(
                registry.get(step.name()),
                steps.get(step.name()),
                "{}",
                step.name()
            );
        }
        for entry in &entries {
            assert_eq!(registry.get(&entry.name), Some(entry));
        }
    }

    /// The nesting invariant through the generic layer's own resolver: under
    /// the `standard` preset with no entries, in the session context, every
    /// operation of a built-in connector in tier `read_only` is `unattended`
    /// and every one in `write_gated` is `approval`, which is what each does
    /// today; and each of them is unattended under `unattended-reads` when it
    /// is under `standard`, so the presets nest (APR-AREQ8).
    #[test]
    fn test_standard_runs_the_read_tier_alone_and_holds_the_write_tier() {
        use ah_rest_api_contract::{
            Effect, Operation, PolicyContext, PolicyEffects, PolicyRef, Preset, resolve_effect,
        };

        use crate::connector_capability::connector_capability_registry;

        let (catalog, _cache) = catalog();
        let connectors = builtin_connectors(&catalog);
        let registry =
            connector_capability_registry(connectors.iter().copied()).expect("a valid registry");
        let empty = PolicyEffects::new();
        let effect = |preset: Preset, capability: &str, tier: ConnectorTier| {
            resolve_effect(
                &registry,
                PolicyRef {
                    preset,
                    effects: &empty,
                },
                &[],
                Operation::in_tier(capability, tier.token()),
                PolicyContext::Session,
            )
            .unwrap_or_else(|error| panic!("{capability}: {error}"))
            .effect
        };
        let mut operations = Vec::new();
        for manifest in &connectors {
            let policy = manifest.connector_policy.as_ref().expect("a connector policy");
            for entry in &policy.read_only_tools {
                operations.push((
                    entry.tool.as_str(),
                    entry.capability.as_str(),
                    ConnectorTier::ReadOnly,
                ));
            }
            for rule in &policy.write_gated_tools {
                operations.push((
                    rule.tool.as_str(),
                    rule.capability.as_str(),
                    ConnectorTier::WriteGated,
                ));
            }
        }
        assert!(operations.len() > 64, "{}", operations.len());
        for (tool, capability, tier) in operations {
            let expected = match tier {
                ConnectorTier::ReadOnly => Effect::Unattended,
                ConnectorTier::WriteGated => Effect::Approval,
            };
            let standard = effect(Preset::Standard, capability, tier);
            assert_eq!(
                standard,
                expected,
                "{tool}: {capability} [{}]",
                tier.token()
            );
            if standard == Effect::Unattended {
                assert_eq!(
                    effect(Preset::UnattendedReads, capability, tier),
                    Effect::Unattended,
                    "{tool}: {capability} [{}]",
                    tier.token()
                );
            }
        }
        // The same over the registry's own tier attribute, which is what the
        // capability listing resolves.
        for entry in registry.entries().filter(|entry| !entry.tiers.is_empty()) {
            for tier in ConnectorTier::ALL {
                if !entry.tiers.iter().any(|own| own == tier.token()) {
                    continue;
                }
                let expected = match tier {
                    ConnectorTier::ReadOnly => Effect::Unattended,
                    ConnectorTier::WriteGated => Effect::Approval,
                };
                assert_eq!(
                    effect(Preset::Standard, &entry.name, tier),
                    expected,
                    "{}",
                    entry.name
                );
            }
        }
    }

    /// Every rule routes, through its capability's bundle, to the request
    /// category it named before, so proposal routing is unchanged; a
    /// connector whose rules are newer routes to the bundle the section
    /// gives ([`CATEGORY_SINCE`]); and every rule whose capability takes
    /// amount limits has its `amount_field`.
    #[test]
    fn test_every_builtin_rule_routes_to_the_category_it_routed_to_before() {
        let (catalog, _cache) = catalog();
        let before: BTreeMap<&str, &str> =
            CATEGORY_BEFORE.iter().chain(CATEGORY_SINCE).copied().collect();
        for name in CONNECTORS {
            let policy = catalog.get(name).unwrap().manifest.connector_policy.as_ref().unwrap();
            match before.get(name) {
                None => assert!(policy.write_gated_tools.is_empty(), "{name}"),
                Some(category) => {
                    assert!(!policy.write_gated_tools.is_empty(), "{name}");
                    for rule in &policy.write_gated_tools {
                        assert_eq!(
                            rule.approval_category(),
                            Some(*category),
                            "{name}: {}",
                            rule.tool
                        );
                        let capability = rule.capability_entry().unwrap();
                        assert_eq!(
                            capability.takes_amount_limits(),
                            rule.amount_field.is_some(),
                            "{name}: {}",
                            rule.tool
                        );
                    }
                }
            }
        }
    }
}
