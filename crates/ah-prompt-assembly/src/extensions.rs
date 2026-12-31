// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Extensions a session's prompt is assembled from.
//!
//! A session's prompt reads the `[[prompt_fragments]]` of its **role's**
//! resolved Extension set: `UNION(task session set, role set) \ role.without`
//! (`specs/Extensions.md` § "Per-Role & Sub-Agent Extensions"). The launch path
//! resolves the task set (the CLI and the REST server each have their own
//! enablement resolution); this module turns names into loaded Extensions with
//! their option overrides, and computes a role's set from the task set and the
//! configuration's per-role selections.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use ah_extensions::enablement::ExtensionFacts;
use ah_extensions::store::{ExtensionStore, link_note, ref_name};
use ah_extensions::{ExtensionManifest, VersionIdentity};
use anyhow::Context as _;

use crate::snapshot::ExtensionVersion;

/// One Extension of a session's role set, loaded for assembly.
#[derive(Clone, Debug)]
pub struct AssemblyExtension {
    /// Its version identity (name, version, content address).
    pub identity: VersionIdentity,
    /// The directory it was loaded from (prompt programs run from here).
    pub dir: PathBuf,
    /// Its manifest.
    pub manifest: ExtensionManifest,
    /// The option overrides for it: stored `extensions.<name>.options.<key>`
    /// values with any per-task selections on top. Declared defaults are
    /// applied at assembly, and only for an Extension that contributes text.
    pub option_overrides: BTreeMap<String, String>,
    /// Where its enablement came from, for the snapshot.
    pub origin: String,
    /// The payload bytes captured with the content address.
    files: BTreeMap<String, Vec<u8>>,
}

impl AssemblyExtension {
    /// Load the Extension at `dir`, capturing its payload.
    ///
    /// # Errors
    ///
    /// When the manifest or a declared payload file cannot be captured.
    pub fn load(
        dir: &Path,
        option_overrides: BTreeMap<String, String>,
        origin: impl Into<String>,
    ) -> anyhow::Result<Self> {
        let (extra, files) = ah_extensions::load_extension_payload(dir)
            .with_context(|| format!("loading the Extension at {}", dir.display()))?;
        Ok(Self {
            identity: extra.version_identity(),
            dir: dir.to_path_buf(),
            manifest: extra.manifest,
            option_overrides,
            origin: origin.into(),
            files,
        })
    }

    /// The Extension's name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.identity.name
    }

    /// Its version identity in the snapshot's form.
    #[must_use]
    pub fn version(&self) -> ExtensionVersion {
        ExtensionVersion {
            name: self.identity.name.clone(),
            version: self.identity.version.clone(),
            content_hash: self.identity.content_hash.clone(),
        }
    }

    /// A captured payload file's bytes.
    #[must_use]
    pub fn payload_file(&self, path: &str) -> Option<&[u8]> {
        self.files.get(path).map(Vec::as_slice)
    }
}

/// A scalar configuration value as option text: strings verbatim, booleans and
/// numbers in their JSON spelling; anything else is not an option value.
fn scalar_text(value: &serde_json::Value) -> Option<String> {
    match value {
        serde_json::Value::String(text) => Some(text.clone()),
        serde_json::Value::Bool(flag) => Some(flag.to_string()),
        serde_json::Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

/// The option overrides for `name`: the stored per-scope values in the merged
/// configuration, with `per_task` values winning.
#[must_use]
pub fn option_overrides(
    config: &serde_json::Value,
    name: &str,
    per_task: Option<&BTreeMap<String, String>>,
) -> BTreeMap<String, String> {
    let mut overrides: BTreeMap<String, String> = config
        .get("extensions")
        .and_then(|extensions| extensions.get(name))
        .and_then(|entry| entry.get("options"))
        .and_then(serde_json::Value::as_object)
        .map(|options| {
            options
                .iter()
                .filter_map(|(key, value)| scalar_text(value).map(|text| (key.clone(), text)))
                .collect()
        })
        .unwrap_or_default();
    if let Some(per_task) = per_task {
        overrides.extend(per_task.iter().map(|(key, value)| (key.clone(), value.clone())));
    }
    overrides
}

/// Load the Extensions named by `references` from `store`, in order.
///
/// `per_task` carries per-task option selections by Extension name; `origin`
/// describes why each is in the set; `pins` are versions a sub-session
/// inherited from its parent, and an Extension whose installed content no
/// longer matches its pin is refused rather than silently assembled from
/// another version.
///
/// # Errors
///
/// When a named Extension is not installed, cannot be loaded, or differs from
/// its pin.
pub fn load_extensions(
    references: &[String],
    store: &dyn ExtensionStore,
    config: &serde_json::Value,
    per_task: &BTreeMap<String, BTreeMap<String, String>>,
    origin: &dyn Fn(&str) -> String,
    pins: &BTreeMap<String, ExtensionVersion>,
) -> anyhow::Result<Vec<AssemblyExtension>> {
    let mut loaded = Vec::with_capacity(references.len());
    for reference in references {
        let not_installed = || {
            anyhow::anyhow!(
                "the session's Extension '{reference}' is not installed, so its prompt fragments \
                 cannot be assembled{}",
                link_note(store, [reference.as_str()])
            )
        };
        let name = ref_name(reference).ok_or_else(not_installed)?;
        let dir = store.extension_dir(&name).ok_or_else(not_installed)?;
        let extension = AssemblyExtension::load(
            &dir,
            option_overrides(config, &name, per_task.get(&name)),
            origin(&name),
        )?;
        if let Some(pin) = pins.get(&name) {
            anyhow::ensure!(
                extension.identity.content_hash == pin.content_hash,
                "the parent session assembled Extension '{name}' at {}@{} (blake3:{}), and the \
                 installed copy is {}@{} (blake3:{}); a sub-session inherits its parent's \
                 Extension versions, so it is refused rather than assembled from another version",
                pin.name,
                pin.version,
                pin.content_hash,
                extension.identity.name,
                extension.identity.version,
                extension.identity.content_hash
            );
        }
        loaded.push(extension);
    }
    Ok(loaded)
}

/// The role's Extension set from the task's session set and the
/// configuration's per-role selections (`[roles.<role>]`, `[[review_agents]]`),
/// plus any launch-time additions and removals for the role.
///
/// A role-named Extension that does not affect sessions is not eligible and is
/// reported back, as `ah_extensions::role::resolve_role_extensions` does.
pub fn role_extension_set(
    role: &str,
    task_set: &[String],
    config: &serde_json::Value,
    extra_additions: &[String],
    extra_removals: &[String],
    store: &dyn ExtensionStore,
) -> ah_extensions::role::ResolvedRoleExtensions {
    let configured = ah_extensions::role::configured_role_extensions(config)
        .remove(role)
        .unwrap_or_default();
    let mut additions = configured.additions();
    additions.extend(extra_additions.iter().cloned());
    let mut removals = configured.removals().to_vec();
    removals.extend(extra_removals.iter().cloned());
    ah_extensions::role::resolve_role_extensions(role, task_set, &additions, &removals, |name| {
        ExtensionFacts::from_store(store, name)
    })
}
