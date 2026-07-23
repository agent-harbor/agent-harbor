// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **`extras` named config fragment** (EX11): the single, source-agnostic
//! home for *all* Extras state — enablement, per-extra options, and the admin
//! disabled/remediation state — expressed as per-extra keys in the
//! Configuration-System Reform's `config_fragments` table (CFG3) and merged by
//! the general engine (CFG1). Extras adds **no bespoke tables**: this module is
//! the typed read/write *projection* over the generic fragment document, so the
//! CLI / REST / WebUI edit the same subtree the resolver reads.
//!
//! Keys, per Extra `<name>` (a `name[@version]` reference):
//!
//! - **Enablement:** [`enabled_key`] → `extras.<name>.enabled = true | false`.
//! - **Options:** [`option_key`] → `extras.<name>.options.<key> = <value>`.
//! - **Disabled state:** [`disabled_key`] → `extras.<name>.disabled = true`,
//!   with [`disabled_reason_key`], the inline [`remediation_key`] message
//!   string, the [`remediation_file_key`] file reference, and the
//!   [`disabled_md_key`] rendered markdown.
//!
//! Because the keys are **per-extra** and namespace-disjoint, the effective
//! enabled set is the UNION of every scope's enabled Extras **by construction**
//! under the standard merge — no bespoke union-of-three pass. Security-critical
//! grants and the admin disabled marker ride the reform's universal **pins**
//! (the fragment's `enforced` array): a pinned `extras.<name>.enabled` binds
//! higher layers, and a pinned `extras.<name>.disabled = true` is the fail-safe
//! that no higher-precedence layer can resurrect.
//!
//! See `specs/Public/Extras.md` §"Configuration-Backed Enablement" and
//! `specs/Public/Configuration.md` §"`[extras]` Section".

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value as J};

/// The stable fragment name this projection owns in the CFG3 `config_fragments`
/// store (`fragment_name = "extras"`), at each scope (`org` | `team` |
/// `workspace` | `repo`).
pub const FRAGMENT_NAME: &str = "extras";

/// The dotted key path for an Extra's enablement: `extras.<name>.enabled`.
pub fn enabled_key(name: &str) -> String {
    format!("extras.{name}.enabled")
}

/// The dotted key path for one option value: `extras.<name>.options.<key>`.
pub fn option_key(name: &str, key: &str) -> String {
    format!("extras.{name}.options.{key}")
}

/// The dotted key path for the admin disabled marker: `extras.<name>.disabled`.
pub fn disabled_key(name: &str) -> String {
    format!("extras.{name}.disabled")
}

/// The dotted key path for the disabled reason: `extras.<name>.disabled-reason`.
pub fn disabled_reason_key(name: &str) -> String {
    format!("extras.{name}.disabled-reason")
}

/// The dotted key path for the rendered disabled/remediation markdown:
/// `extras.<name>.disabled-md`.
pub fn disabled_md_key(name: &str) -> String {
    format!("extras.{name}.disabled-md")
}

/// The dotted key path for the inline remediation message string:
/// `extras.<name>.remediation`.
pub fn remediation_key(name: &str) -> String {
    format!("extras.{name}.remediation")
}

/// The dotted key path for the remediation file reference:
/// `extras.<name>.remediation-file`.
pub fn remediation_file_key(name: &str) -> String {
    format!("extras.{name}.remediation-file")
}

/// A builder for the `extras` fragment's `(document, enforced)` pair — the typed
/// write projection a CLI/REST/WebOnboarding editor uses to persist Extras state
/// into one scope's fragment (via the CFG3 store) or to inject it into the merge
/// (via [`config_core::InjectedLayer`]). Accumulates per-extra keys into an
/// `extras`-rooted document plus the `enforced` pins array.
#[derive(Debug, Clone, Default)]
pub struct ExtrasFragment {
    /// The `extras.*` subtree keyed by Extra name.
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

    /// Set `extras.<name>.enabled = <enabled>`.
    pub fn set_enabled(&mut self, name: &str, enabled: bool) -> &mut Self {
        self.entry(name).insert("enabled".to_string(), J::Bool(enabled));
        self
    }

    /// Set one option value `extras.<name>.options.<key> = <value>`.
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

    /// Set the admin disabled marker `extras.<name>.disabled = <disabled>`.
    pub fn set_disabled(&mut self, name: &str, disabled: bool) -> &mut Self {
        self.entry(name).insert("disabled".to_string(), J::Bool(disabled));
        self
    }

    /// Set `extras.<name>.disabled-reason`.
    pub fn set_disabled_reason(&mut self, name: &str, reason: &str) -> &mut Self {
        self.entry(name)
            .insert("disabled-reason".to_string(), J::String(reason.to_string()));
        self
    }

    /// Set `extras.<name>.disabled-md` (rendered remediation markdown).
    pub fn set_disabled_md(&mut self, name: &str, markdown: &str) -> &mut Self {
        self.entry(name)
            .insert("disabled-md".to_string(), J::String(markdown.to_string()));
        self
    }

    /// Set the inline `extras.<name>.remediation` message string.
    pub fn set_remediation(&mut self, name: &str, message: &str) -> &mut Self {
        self.entry(name)
            .insert("remediation".to_string(), J::String(message.to_string()));
        self
    }

    /// Set the `extras.<name>.remediation-file` file reference.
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

    /// Pin `extras.<name>.enabled` (a grant pin — mandatory-true / forbidden-false).
    pub fn pin_enabled(&mut self, name: &str) -> &mut Self {
        self.pin(enabled_key(name))
    }

    /// Pin `extras.<name>.disabled` (the admin disabled-marker fail-safe pin).
    pub fn pin_disabled(&mut self, name: &str) -> &mut Self {
        self.pin(disabled_key(name))
    }

    /// The assembled `extras`-rooted fragment document.
    pub fn document(&self) -> J {
        let mut root = Map::new();
        root.insert("extras".to_string(), J::Object(self.extras.clone()));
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
    /// `"extras"` fragment label, ready for `load_all_with_injected`. The pins
    /// ride the layer's `enforced` array, so the reform's universal
    /// foundation-upward masking applies with no special-casing.
    pub fn into_injected_layer(self, scope: config_core::Scope) -> config_core::InjectedLayer {
        let (document, pins) = self.into_parts();
        config_core::InjectedLayer::with_fragment_and_pins(scope, document, FRAGMENT_NAME, pins)
    }
}

/// One Extra's admin disabled/remediation state, read back from the merged
/// configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisabledExtra {
    /// The Extra name (the `extras.<name>` key segment).
    pub name: String,
    /// `extras.<name>.disabled-reason`, if set.
    pub reason: Option<String>,
    /// The inline `extras.<name>.remediation` message string, if set.
    pub remediation: Option<String>,
    /// The `extras.<name>.remediation-file` file reference, if set.
    pub remediation_file: Option<String>,
    /// The rendered `extras.<name>.disabled-md` markdown, if set.
    pub markdown: Option<String>,
}

/// The `extras.*` subtree of a merged configuration document, if present.
fn extras_subtree(merged: &J) -> Option<&Map<String, J>> {
    merged.get("extras").and_then(|v| v.as_object())
}

/// Read an optional string field off one Extra's per-extra object.
fn str_field(entry: &J, key: &str) -> Option<String> {
    entry.get(key).and_then(|v| v.as_str()).map(|s| s.to_string())
}

/// The set of Extra names whose merged `extras.<name>.enabled` key is `true`.
/// This is the raw enablement flag set — [`effective_enabled_set`] additionally
/// removes the admin-disabled Extras.
pub fn enabled_flags(merged: &J) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    if let Some(obj) = extras_subtree(merged) {
        for (name, entry) in obj {
            if entry.get("enabled").and_then(|e| e.as_bool()) == Some(true) {
                out.insert(name.clone());
            }
        }
    }
    out
}

/// The admin-disabled Extras (merged `extras.<name>.disabled == true`), keyed by
/// name, each carrying its reason / remediation string / remediation file /
/// markdown.
pub fn disabled_extras(merged: &J) -> BTreeMap<String, DisabledExtra> {
    let mut out = BTreeMap::new();
    if let Some(obj) = extras_subtree(merged) {
        for (name, entry) in obj {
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
/// of every scope's `extras.<name>.enabled = true` keys, minus any Extra whose
/// merged `extras.<name>.disabled` key is `true` (the pinned admin fail-safe).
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

/// Read one option value at `extras.<name>.options.<key>` from merged config.
pub fn option_value<'a>(merged: &'a J, name: &str, key: &str) -> Option<&'a J> {
    merged.get("extras")?.get(name)?.get("options")?.get(key)
}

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
        assert_eq!(doc["extras"]["figma-wireframing"]["enabled"], J::Bool(true));
        assert_eq!(doc["extras"]["repo-stats"]["options"]["window"], "90d");
        assert_eq!(doc["extras"]["legacy"]["disabled"], J::Bool(true));
        assert_eq!(
            doc["extras"]["legacy"]["disabled-reason"],
            "removed from catalog"
        );
        assert_eq!(
            frag.pins(),
            &[
                "extras.figma-wireframing.enabled".to_string(),
                "extras.legacy.disabled".to_string()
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
}
