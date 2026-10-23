// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **`extensions` named config fragment** (EX11; renamed from `extras` by
//! Enabled-Practices EP1): the single, source-agnostic
//! home for *all* Extras state — enablement, per-extra options, and the admin
//! disabled/remediation state — expressed as per-extra keys in the
//! Configuration-System Reform's `config_fragments` table (CFG3) and merged by
//! the general engine (CFG1). Extras adds **no bespoke tables**: this module is
//! the typed read/write *projection* over the generic fragment document, so the
//! CLI / REST / WebUI edit the same subtree the resolver reads.
//!
//! Keys, per Extra `<name>` (a `name[@version]` reference):
//!
//! - **Enablement:** [`enabled_key`] → `extensions.<name>.enabled = true | false`.
//! - **Options:** [`option_key`] → `extensions.<name>.options.<key> = <value>`.
//! - **Disabled state:** [`disabled_key`] → `extensions.<name>.disabled = true`,
//!   with [`disabled_reason_key`], the inline [`remediation_key`] message
//!   string, the [`remediation_file_key`] file reference, and the
//!   [`disabled_md_key`] rendered markdown.
//!
//! Because the keys are **per-extra** and namespace-disjoint, the effective
//! enabled set is the UNION of every scope's enabled Extras **by construction**
//! under the standard merge — no bespoke union-of-three pass. Security-critical
//! grants and the admin disabled marker ride the reform's universal **pins**
//! (the fragment's `enforced` array): a pinned `extensions.<name>.enabled` binds
//! higher layers, and a pinned `extensions.<name>.disabled = true` is the fail-safe
//! that no higher-precedence layer can resurrect.
//!
//! The per-Extension keys share the `extensions` table with the `[extensions]`
//! section's own keys (`default`, `trust`), which are therefore reserved names
//! ([`ah_config_types::extensions::RESERVED_EXTENSION_NAMES`]) that every
//! reader here skips.
//!
//! # The legacy `extras` fragment
//!
//! Before EP1 the fragment was named `extras` and its keys were
//! `extras.<name>.*`. Stored fragments are migrated: the database by the
//! `20261017000200_extensions_fragment` migration on both engines, and any
//! other durable copy (the install-time [`crate::install::FileFragmentStore`]
//! and its journals) on read through [`migrate_legacy_document`], the one
//! statement of the renaming rule in Rust.
//!
//! See `specs/Extensions.md` §"Configuration-Backed Enablement" and
//! `specs/Configuration.md` §"`[extensions]` Section".

use std::collections::{BTreeMap, BTreeSet};

use ah_config_types::extensions::is_reserved_extension_name;

use serde_json::{Map, Value as J};

/// The stable fragment name this projection owns in the CFG3 `config_fragments`
/// store (`fragment_name = "extensions"`), at each scope (`org` | `team` |
/// `workspace` | `repo`).
pub const FRAGMENT_NAME: &str = "extensions";

/// The fragment's name before Enabled-Practices EP1. No reader looks it up any
/// more; it names what the migrations rename.
pub const LEGACY_FRAGMENT_NAME: &str = "extras";

/// The legacy document root and key prefix (`extras.<name>.*`).
const LEGACY_ROOT: &str = "extras";

/// Rewrite a fragment `(document, enforced)` pair written under the legacy
/// `extras` spelling into the `extensions` spelling, in place. Returns whether
/// anything changed.
///
/// - The `extras` subtree moves to `extensions`. When both exist, the entries
///   are merged per Extension name and an entry already under `extensions` wins
///   (it was written after the rename, so it is the newer intent).
/// - Every pin `extras.<rest>` becomes `extensions.<rest>`, de-duplicated and
///   in order.
///
/// Other top-level keys are untouched, so a document holding another
/// subsystem's keys keeps them.
pub fn migrate_legacy_document(document: &mut J, enforced: &mut Vec<String>) -> bool {
    let mut changed = false;
    if let Some(root) = document.as_object_mut() {
        if let Some(legacy) = root.remove(LEGACY_ROOT) {
            changed = true;
            let current =
                root.entry("extensions".to_string()).or_insert_with(|| J::Object(Map::new()));
            // A non-table legacy value carries no per-Extension keys; a
            // non-table current value is left for the reader to reject.
            if let (J::Object(legacy), Some(current)) = (legacy, current.as_object_mut()) {
                for (name, entry) in legacy {
                    current.entry(name).or_insert(entry);
                }
            }
        }
    }
    let mut seen = BTreeSet::new();
    let mut renamed = Vec::with_capacity(enforced.len());
    for pin in enforced.drain(..) {
        let pin = match pin.strip_prefix("extras.") {
            Some(rest) => {
                changed = true;
                format!("extensions.{rest}")
            }
            None if pin == LEGACY_ROOT => {
                changed = true;
                "extensions".to_string()
            }
            None => pin,
        };
        if seen.insert(pin.clone()) {
            renamed.push(pin);
        } else {
            changed = true;
        }
    }
    *enforced = renamed;
    changed
}

/// The per-Extension entries of an `extensions` table: every key that is not
/// one of the section's own reserved keys (`default`, `trust`).
pub fn per_extension_entries(subtree: &Map<String, J>) -> impl Iterator<Item = (&String, &J)> {
    subtree.iter().filter(|(name, _)| !is_reserved_extension_name(name))
}

/// The dotted key path for an Extra's enablement: `extensions.<name>.enabled`.
pub fn enabled_key(name: &str) -> String {
    format!("extensions.{name}.enabled")
}

/// The dotted key path for one option value: `extensions.<name>.options.<key>`.
pub fn option_key(name: &str, key: &str) -> String {
    format!("extensions.{name}.options.{key}")
}

/// The dotted key path for the admin disabled marker: `extensions.<name>.disabled`.
pub fn disabled_key(name: &str) -> String {
    format!("extensions.{name}.disabled")
}

/// The dotted key path for the disabled reason: `extensions.<name>.disabled-reason`.
pub fn disabled_reason_key(name: &str) -> String {
    format!("extensions.{name}.disabled-reason")
}

/// The dotted key path for the rendered disabled/remediation markdown:
/// `extensions.<name>.disabled-md`.
pub fn disabled_md_key(name: &str) -> String {
    format!("extensions.{name}.disabled-md")
}

/// The dotted key path for the inline remediation message string:
/// `extensions.<name>.remediation`.
pub fn remediation_key(name: &str) -> String {
    format!("extensions.{name}.remediation")
}

/// The dotted key path for the remediation file reference:
/// `extensions.<name>.remediation-file`.
pub fn remediation_file_key(name: &str) -> String {
    format!("extensions.{name}.remediation-file")
}

/// A builder for the `extras` fragment's `(document, enforced)` pair — the typed
/// write projection a CLI/REST/WebOnboarding editor uses to persist Extras state
/// into one scope's fragment (via the CFG3 store) or to inject it into the merge
/// (via [`config_core::InjectedLayer`]). Accumulates per-extra keys into an
/// `extensions`-rooted document plus the `enforced` pins array.
#[derive(Debug, Clone, Default)]
pub struct ExtrasFragment {
    /// The `extensions.*` subtree keyed by Extra name.
    extras: Map<String, J>,
    /// The non-overridable pins (dotted key paths) carried in `enforced`.
    pins: Vec<String>,
}

impl ExtrasFragment {
    /// An empty fragment.
    pub fn new() -> Self {
        Self::default()
    }

    /// Mutable access to one Extra's per-extra object, creating it if absent.
    fn entry(&mut self, name: &str) -> &mut Map<String, J> {
        self.extras
            .entry(name.to_string())
            .or_insert_with(|| J::Object(Map::new()))
            .as_object_mut()
            .expect("per-extra fragment entry is an object")
    }

    /// Set `extensions.<name>.enabled = <enabled>`.
    pub fn set_enabled(&mut self, name: &str, enabled: bool) -> &mut Self {
        self.entry(name).insert("enabled".to_string(), J::Bool(enabled));
        self
    }

    /// Set one option value `extensions.<name>.options.<key> = <value>`.
    pub fn set_option(&mut self, name: &str, key: &str, value: impl Into<J>) -> &mut Self {
        let entry = self.entry(name);
        entry
            .entry("options".to_string())
            .or_insert_with(|| J::Object(Map::new()))
            .as_object_mut()
            .expect("options subtree is an object")
            .insert(key.to_string(), value.into());
        self
    }

    /// Set the admin disabled marker `extensions.<name>.disabled = <disabled>`.
    pub fn set_disabled(&mut self, name: &str, disabled: bool) -> &mut Self {
        self.entry(name).insert("disabled".to_string(), J::Bool(disabled));
        self
    }

    /// Set `extensions.<name>.disabled-reason`.
    pub fn set_disabled_reason(&mut self, name: &str, reason: &str) -> &mut Self {
        self.entry(name)
            .insert("disabled-reason".to_string(), J::String(reason.to_string()));
        self
    }

    /// Set `extensions.<name>.disabled-md` (rendered remediation markdown).
    pub fn set_disabled_md(&mut self, name: &str, markdown: &str) -> &mut Self {
        self.entry(name)
            .insert("disabled-md".to_string(), J::String(markdown.to_string()));
        self
    }

    /// Set the inline `extensions.<name>.remediation` message string.
    pub fn set_remediation(&mut self, name: &str, message: &str) -> &mut Self {
        self.entry(name)
            .insert("remediation".to_string(), J::String(message.to_string()));
        self
    }

    /// Set the `extensions.<name>.remediation-file` file reference.
    pub fn set_remediation_file(&mut self, name: &str, file_ref: &str) -> &mut Self {
        self.entry(name).insert(
            "remediation-file".to_string(),
            J::String(file_ref.to_string()),
        );
        self
    }

    /// Pin a dotted key path (add it to the fragment's `enforced` array),
    /// de-duplicating.
    pub fn pin(&mut self, key: impl Into<String>) -> &mut Self {
        let key = key.into();
        if !self.pins.contains(&key) {
            self.pins.push(key);
        }
        self
    }

    /// Pin `extensions.<name>.enabled` (a grant pin — mandatory-true / forbidden-false).
    pub fn pin_enabled(&mut self, name: &str) -> &mut Self {
        self.pin(enabled_key(name))
    }

    /// Pin `extensions.<name>.disabled` (the admin disabled-marker fail-safe pin).
    pub fn pin_disabled(&mut self, name: &str) -> &mut Self {
        self.pin(disabled_key(name))
    }

    /// The assembled `extensions`-rooted fragment document.
    pub fn document(&self) -> J {
        let mut root = Map::new();
        root.insert("extensions".to_string(), J::Object(self.extras.clone()));
        J::Object(root)
    }

    /// The fragment's non-overridable pins.
    pub fn pins(&self) -> &[String] {
        &self.pins
    }

    /// Consume into `(document, enforced)` for persisting via the CFG3
    /// `config_fragments` store (`ah_local_db::NewConfigFragment`).
    pub fn into_parts(self) -> (J, Vec<String>) {
        (self.document(), self.pins)
    }

    /// Consume into a [`config_core::InjectedLayer`] tagged with `scope` and the
    /// `"extensions"` fragment label, ready for `load_all_with_injected`. The pins
    /// ride the layer's `enforced` array, so the reform's universal
    /// foundation-upward masking applies with no special-casing.
    pub fn into_injected_layer(self, scope: config_core::Scope) -> config_core::InjectedLayer {
        let (document, pins) = self.into_parts();
        config_core::InjectedLayer::with_fragment_and_pins(scope, document, FRAGMENT_NAME, pins)
    }
}

/// The admin-supplied remediation an EX16 removal → disabled transition carries:
/// a `disabled-reason`, an inline `remediation` message string, a
/// `remediation-file` reference, and the pre-rendered `disabled-md` markdown.
/// Every field is optional; the removal helper writes only the fields that are
/// `Some`, and never overwrites a `disabled-reason` an admin already supplied.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RemovalRemediation {
    /// `extensions.<name>.disabled-reason`, e.g. "removed from the offered catalog".
    pub reason: Option<String>,
    /// The inline `extensions.<name>.remediation` message string.
    pub remediation: Option<String>,
    /// The `extensions.<name>.remediation-file` file reference (an
    /// `ah-db://$org|$team/<name>` virtual file, an `ah-lib://<path>` asset, or a
    /// repo-relative path).
    pub remediation_file: Option<String>,
    /// The pre-rendered `extensions.<name>.disabled-md` markdown, when the caller has
    /// already resolved the `remediation-file` through the `ah-file-ref` resolver.
    pub markdown: Option<String>,
}

/// Mutable access to the `extensions.<name>` object inside an `extensions`-rooted fragment
/// document, creating the intermediate objects as needed and leaving every other
/// key (including `extensions.<name>.enabled`) untouched.
///
/// This is the shared write cursor the EX16 state-machine helpers operate through,
/// so the REST reload path and the CLI edit the same subtree the resolver reads.
pub fn per_extra_entry<'a>(document: &'a mut J, name: &str) -> &'a mut Map<String, J> {
    document
        .as_object_mut()
        .expect("extras fragment document is an object")
        .entry("extensions".to_string())
        .or_insert_with(|| J::Object(Map::new()))
        .as_object_mut()
        .expect("extras subtree is an object")
        .entry(name.to_string())
        .or_insert_with(|| J::Object(Map::new()))
        .as_object_mut()
        .expect("per-extra entry is an object")
}

/// Whether an `extensions`-rooted fragment document carries an enablement row for
/// `name` (`extensions.<name>.enabled` present, regardless of its value). Only orgs
/// that actually enabled an Extra need the removal → disabled fail-safe.
pub fn has_enabled_key(document: &J, name: &str) -> bool {
    document
        .get("extensions")
        .and_then(|e| e.get(name))
        .and_then(|entry| entry.get("enabled"))
        .is_some()
}

/// Remove `key` from the fragment's `enforced` pins array, if present.
fn unpin(enforced: &mut Vec<String>, key: &str) {
    enforced.retain(|pin| pin != key);
}

/// **EX16 removal → disabled transition** on an `extensions`-rooted `(document,
/// enforced)` pair: set `extensions.<name>.disabled = true`, write the admin
/// remediation fields that are provided (never overwriting an existing
/// `disabled-reason`), and **pin** `extensions.<name>.disabled` in the `enforced`
/// array — leaving the enabling `extensions.<name>.enabled` key untouched, so the
/// pinned disabled marker shadows it as the fail-safe.
pub fn apply_removed_disabled(
    document: &mut J,
    enforced: &mut Vec<String>,
    name: &str,
    remediation: &RemovalRemediation,
) {
    let entry = per_extra_entry(document, name);
    entry.insert("disabled".to_string(), J::Bool(true));
    if let Some(reason) = &remediation.reason {
        entry
            .entry("disabled-reason".to_string())
            .or_insert_with(|| J::String(reason.clone()));
    }
    if let Some(message) = &remediation.remediation {
        entry.insert("remediation".to_string(), J::String(message.clone()));
    }
    if let Some(file_ref) = &remediation.remediation_file {
        entry.insert("remediation-file".to_string(), J::String(file_ref.clone()));
    }
    if let Some(markdown) = &remediation.markdown {
        entry.insert("disabled-md".to_string(), J::String(markdown.clone()));
    }
    let pin = disabled_key(name);
    if !enforced.contains(&pin) {
        enforced.push(pin);
    }
}

/// **EX16 re-add transition** (the disabled → re-enabled edge): clear the disabled
/// state — remove `extensions.<name>.disabled`, `disabled-reason`, `remediation`,
/// `remediation-file`, and `disabled-md` — AND remove the `extensions.<name>.disabled`
/// pin, so the retained `extensions.<name>.enabled` key resumes governing enablement.
/// The enabling key is left untouched.
pub fn clear_disabled(document: &mut J, enforced: &mut Vec<String>, name: &str) {
    if let Some(entry) = document
        .get_mut("extensions")
        .and_then(|e| e.get_mut(name))
        .and_then(|e| e.as_object_mut())
    {
        for key in [
            "disabled",
            "disabled-reason",
            "remediation",
            "remediation-file",
            "disabled-md",
        ] {
            entry.remove(key);
        }
    }
    unpin(enforced, &disabled_key(name));
}

/// Remove the enabling `extensions.<name>.enabled` key (and drop its pin, if any).
pub fn remove_enabled(document: &mut J, enforced: &mut Vec<String>, name: &str) {
    if let Some(entry) = document
        .get_mut("extensions")
        .and_then(|e| e.get_mut(name))
        .and_then(|e| e.as_object_mut())
    {
        entry.remove("enabled");
    }
    unpin(enforced, &enabled_key(name));
}

/// **EX16 explicit-removal transition**: clear BOTH the disabled keys (and the
/// disabled pin) and the enabling key (and its pin). A deliberate removal takes
/// the Extra out of the fragment entirely, unlike the fail-safe disabled state.
pub fn clear_all(document: &mut J, enforced: &mut Vec<String>, name: &str) {
    clear_disabled(document, enforced, name);
    remove_enabled(document, enforced, name);
}

/// One Extra's admin disabled/remediation state, read back from the merged
/// configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisabledExtra {
    /// The Extra name (the `extensions.<name>` key segment).
    pub name: String,
    /// `extensions.<name>.disabled-reason`, if set.
    pub reason: Option<String>,
    /// The inline `extensions.<name>.remediation` message string, if set.
    pub remediation: Option<String>,
    /// The `extensions.<name>.remediation-file` file reference, if set.
    pub remediation_file: Option<String>,
    /// The rendered `extensions.<name>.disabled-md` markdown, if set.
    pub markdown: Option<String>,
}

/// The `extensions.*` subtree of a merged configuration document, if present.
fn extras_subtree(merged: &J) -> Option<&Map<String, J>> {
    merged.get("extensions").and_then(|v| v.as_object())
}

/// Read an optional string field off one Extra's per-extra object.
fn str_field(entry: &J, key: &str) -> Option<String> {
    entry.get(key).and_then(|v| v.as_str()).map(|s| s.to_string())
}

/// The set of Extra names whose merged `extensions.<name>.enabled` key is `true`.
/// This is the raw enablement flag set — [`effective_enabled_set`] additionally
/// removes the admin-disabled Extras.
pub fn enabled_flags(merged: &J) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    if let Some(obj) = extras_subtree(merged) {
        for (name, entry) in per_extension_entries(obj) {
            if entry.get("enabled").and_then(|e| e.as_bool()) == Some(true) {
                out.insert(name.clone());
            }
        }
    }
    out
}

/// The admin-disabled Extras (merged `extensions.<name>.disabled == true`), keyed by
/// name, each carrying its reason / remediation string / remediation file /
/// markdown.
pub fn disabled_extras(merged: &J) -> BTreeMap<String, DisabledExtra> {
    let mut out = BTreeMap::new();
    if let Some(obj) = extras_subtree(merged) {
        for (name, entry) in per_extension_entries(obj) {
            if entry.get("disabled").and_then(|d| d.as_bool()) == Some(true) {
                out.insert(
                    name.clone(),
                    DisabledExtra {
                        name: name.clone(),
                        reason: str_field(entry, "disabled-reason"),
                        remediation: str_field(entry, "remediation"),
                        remediation_file: str_field(entry, "remediation-file"),
                        markdown: str_field(entry, "disabled-md"),
                    },
                );
            }
        }
    }
    out
}

/// The effective enabled set from merged config **by construction**: the union
/// of every scope's `extensions.<name>.enabled = true` keys, minus any Extra whose
/// merged `extensions.<name>.disabled` key is `true` (the pinned admin fail-safe).
///
/// This is the EX11 configuration projection of the base default set; EX12
/// layers per-task/per-role overrides and the entitlement gate on top.
pub fn effective_enabled_set(merged: &J) -> BTreeSet<String> {
    let mut set = enabled_flags(merged);
    for name in disabled_extras(merged).keys() {
        set.remove(name);
    }
    set
}

/// Read one option value at `extensions.<name>.options.<key>` from merged config.
pub fn option_value<'a>(merged: &'a J, name: &str, key: &str) -> Option<&'a J> {
    merged.get("extensions")?.get(name)?.get("options")?.get(key)
}

/// Extensions fragment builder type alias for `ExtrasFragment`.
pub type ExtensionsFragment = ExtrasFragment;
/// Disabled extension info type alias for `DisabledExtra`.
pub type DisabledExtension = DisabledExtra;
/// Disabled extensions query alias for `disabled_extras`.
pub use disabled_extras as disabled_extensions;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builder_document_and_pins_shape() {
        let mut frag = ExtrasFragment::new();
        frag.set_enabled("figma-wireframing", true)
            .set_option("repo-stats", "window", "90d")
            .set_disabled("legacy", true)
            .set_disabled_reason("legacy", "removed from catalog")
            .pin_enabled("figma-wireframing")
            .pin_disabled("legacy");

        let doc = frag.document();
        assert_eq!(
            doc["extensions"]["figma-wireframing"]["enabled"],
            J::Bool(true)
        );
        assert_eq!(doc["extensions"]["repo-stats"]["options"]["window"], "90d");
        assert_eq!(doc["extensions"]["legacy"]["disabled"], J::Bool(true));
        assert_eq!(
            doc["extensions"]["legacy"]["disabled-reason"],
            "removed from catalog"
        );
        assert_eq!(
            frag.pins(),
            &[
                "extensions.figma-wireframing.enabled".to_string(),
                "extensions.legacy.disabled".to_string()
            ]
        );
    }

    #[test]
    fn readers_extract_enabled_disabled_and_options() {
        let mut frag = ExtrasFragment::new();
        frag.set_enabled("a", true)
            .set_enabled("b", false)
            .set_enabled("c", true)
            .set_disabled("c", true)
            .set_disabled_md("c", "## gone")
            .set_option("a", "k", "v");
        let doc = frag.document();

        assert_eq!(
            enabled_flags(&doc),
            BTreeSet::from(["a".to_string(), "c".to_string()])
        );
        // c is enabled but disabled → excluded from the effective set.
        assert_eq!(
            effective_enabled_set(&doc),
            BTreeSet::from(["a".to_string()])
        );
        assert_eq!(
            disabled_extras(&doc)["c"].markdown.as_deref(),
            Some("## gone")
        );
        assert_eq!(
            option_value(&doc, "a", "k").and_then(|v| v.as_str()),
            Some("v")
        );
    }

    /// The section's own keys share the table and are never read as an
    /// Extension: an `enabled`/`disabled` field under `default` or `trust`
    /// enables or disables nothing.
    #[test]
    fn readers_skip_the_reserved_section_keys() {
        let merged = serde_json::json!({ "extensions": {
            "default": ["x"],
            "trust": { "unsigned": "warn", "enabled": true, "disabled": true },
            "real": { "enabled": true }
        }});
        assert_eq!(enabled_flags(&merged), BTreeSet::from(["real".to_string()]));
        assert!(disabled_extras(&merged).is_empty());
    }

    /// The legacy `extras` spelling moves to `extensions` with its pins, merging
    /// per name with an entry already written under the new spelling winning.
    #[test]
    fn legacy_documents_migrate_with_their_pins() {
        let mut document = serde_json::json!({
            "extras": {
                "a": { "enabled": true },
                "b": { "enabled": false, "options": { "k": "old" } }
            },
            "extensions": { "b": { "enabled": true } },
            "other": 1
        });
        let mut enforced = vec![
            "extensions.a.enabled".to_string(),
            "extensions.a.enabled".to_string(),
            "unrelated.key".to_string(),
        ];
        assert!(migrate_legacy_document(&mut document, &mut enforced));
        assert_eq!(
            document,
            serde_json::json!({
                "extensions": { "a": { "enabled": true }, "b": { "enabled": true } },
                "other": 1
            })
        );
        assert_eq!(
            enforced,
            vec![
                "extensions.a.enabled".to_string(),
                "unrelated.key".to_string()
            ]
        );
        // Idempotent: a migrated document is left as it is.
        let before = document.clone();
        assert!(!migrate_legacy_document(&mut document, &mut enforced));
        assert_eq!(document, before);
    }
}
