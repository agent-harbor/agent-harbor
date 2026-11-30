// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The status row widgets the enabled Extensions contribute, and the
//! configured names that none of them declares
//! (`specs/Session-Viewer-Status-Bar.md` § Configuration, SVSB-AREQ8 and
//! SVSB-AREQ9; decided by the operator on 2026-11-23).
//!
//! A template (`[tui.status-bar] template`, `template-<view>`), the
//! `drop-order` and the `tiers` may name a contributed widget as
//! `<plugin-id>.<widget-id>`. The configuration loader checks only the name's
//! shape: it does not know which Extensions are installed. `ah config` checks
//! the rest here: it reads each enabled Extension's `[[ui_plugins]]`
//! `ah-plugin.json` (the manifest [`crate::payload`] already validates at
//! install), takes the `contributes.slots[]` of location
//! `session-viewer.status-bar`, and reports every configured name no enabled
//! Extension declares as a **warning** naming the file, the key and the
//! widget. It is a warning, not a configuration error, because a shared
//! configuration may name an Extension that is not installed on every
//! machine; the configuration still loads, and the session viewer still
//! rejects such a template when it starts (it learns the declared widgets
//! from the plugin host's `hello`).

use std::collections::BTreeSet;
use std::path::Path;

use ah_config_types::status_bar_template::{
    DROP_ORDER_KEY, TEMPLATE_KEYS, TIERS_KEY, TemplateEntry, is_contributed_name, parse_template,
};
use serde_json::Value as J;

use crate::fragment::{disabled_extensions, enabled_flags};
use crate::schema::load_extension;
use crate::store::ExtensionStore;

/// The slot location of a status row widget (Plugin-Framework.md
/// § Extension Points, `slot`).
pub const STATUS_BAR_LOCATION: &str = "session-viewer.status-bar";

/// The status row widgets, as `<plugin-id>.<widget-id>`, that the Extensions
/// enabled in the merged configuration `merged` declare in `store`: each
/// enabled (and not admin-disabled) Extension's `[[ui_plugins]]`, each
/// plugin's `contributes.slots[]` of location `session-viewer.status-bar`.
///
/// An enabled Extension that is not installed in `store`, does not load, or
/// whose plugin manifest does not parse contributes nothing: that is exactly
/// the case the warning is for.
pub fn contributed_status_bar_widgets<S: ExtensionStore + ?Sized>(
    store: &S,
    merged: &J,
) -> BTreeSet<String> {
    let disabled = disabled_extensions(merged);
    let mut out = BTreeSet::new();
    for name in enabled_flags(merged).into_iter().filter(|n| !disabled.contains_key(n)) {
        let Some(dir) = store.extension_dir(&name) else {
            continue;
        };
        let Ok(extra) = load_extension(&dir) else {
            continue;
        };
        for plugin in &extra.manifest.ui_plugins {
            let path = dir.join(&plugin.path).join("ah-plugin.json");
            out.extend(status_bar_widgets_of_manifest_file(&path));
        }
    }
    out
}

/// The status row widgets one plugin manifest (`ah-plugin.json`) declares;
/// none when it cannot be read or parsed.
fn status_bar_widgets_of_manifest_file(path: &Path) -> Vec<String> {
    std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<J>(&bytes).ok())
        .map(|manifest| status_bar_widgets_of_manifest(&manifest))
        .unwrap_or_default()
}

/// The status row widgets a parsed plugin manifest declares, as
/// `<plugin-id>.<slot-id>`.
pub fn status_bar_widgets_of_manifest(manifest: &J) -> Vec<String> {
    let Some(id) = manifest.get("id").and_then(J::as_str).filter(|id| !id.is_empty()) else {
        return Vec::new();
    };
    manifest
        .pointer("/contributes/slots")
        .and_then(J::as_array)
        .into_iter()
        .flatten()
        .filter(|slot| slot.get("location").and_then(J::as_str) == Some(STATUS_BAR_LOCATION))
        .filter_map(|slot| slot.get("id").and_then(J::as_str))
        .map(|slot| format!("{id}.{slot}"))
        .collect()
}

/// A configured contributed widget no enabled Extension declares.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndeclaredWidget {
    /// The dotted key that names it, e.g. `tui.status-bar.template`.
    pub key: String,
    /// The widget, `<plugin-id>.<widget-id>`.
    pub widget: String,
}

impl UndeclaredWidget {
    /// The warning `ah config` prints for it, naming the file the key is set
    /// in, the key and the widget.
    pub fn warning(&self, file: &Path) -> String {
        format!(
            "warning: {}: {} names the status row widget `{{{}}}`, which no enabled Extension \
             contributes; the session viewer will reject this template until an Extension \
             declaring it is installed and enabled",
            file.display(),
            self.key,
            self.widget
        )
    }
}

/// The contributed widgets the `[tui.status-bar]` keys of `layer` (one
/// configuration layer's document) name that are not in `declared`, in key
/// order (the template keys, then `drop-order`, then `tiers`), each key's
/// names in their order, a name once per key. A key whose value does not
/// parse is skipped: the loader already reports it as a fault.
pub fn undeclared_status_bar_widgets(
    layer: &J,
    declared: &BTreeSet<String>,
) -> Vec<UndeclaredWidget> {
    let Some(section) = layer.pointer("/tui/status-bar").and_then(J::as_object) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut report = |key: &str, names: Vec<String>| {
        let mut seen = BTreeSet::new();
        for widget in names {
            if !declared.contains(&widget) && seen.insert(widget.clone()) {
                out.push(UndeclaredWidget {
                    key: format!("tui.status-bar.{key}"),
                    widget,
                });
            }
        }
    };
    for key in TEMPLATE_KEYS {
        let Some(text) = section.get(*key).and_then(J::as_str) else {
            continue;
        };
        let Ok(entries) = parse_template(text) else {
            continue;
        };
        let names = entries
            .into_iter()
            .filter_map(|entry| match entry {
                TemplateEntry::Contributed(name) => Some(name),
                _ => None,
            })
            .collect();
        report(key, names);
    }
    if let Some(order) = section.get(DROP_ORDER_KEY).and_then(J::as_array) {
        let names = order
            .iter()
            .filter_map(J::as_str)
            .filter(|name| is_contributed_name(name))
            .map(str::to_string)
            .collect();
        report(DROP_ORDER_KEY, names);
    }
    if let Some(tiers) = section.get(TIERS_KEY).and_then(J::as_object) {
        let names = tiers.keys().filter(|name| is_contributed_name(name)).cloned().collect();
        report(TIERS_KEY, names);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_manifest_declares_only_its_status_bar_slots() {
        let manifest = json!({
            "id": "ci-status",
            "contributes": { "slots": [
                { "id": "ci", "location": "session-viewer.status-bar" },
                { "id": "badge", "location": "task-card-badge" },
                { "location": "session-viewer.status-bar" },
            ] }
        });
        assert_eq!(status_bar_widgets_of_manifest(&manifest), ["ci-status.ci"]);
        assert!(status_bar_widgets_of_manifest(&json!({ "contributes": {} })).is_empty());
    }

    #[test]
    fn each_key_names_its_undeclared_widgets_once() {
        let layer = json!({ "tui": { "status-bar": {
            "template": "{halts} {ci-status.ci} {nobody.nothing} {spacer} {nobody.nothing}",
            "template-activity": "{cost} {spacer} {context}",
            "template-post-record": "{halts} {bad",
            "drop-order": ["nobody.else", "cost", "ci-status.ci"],
            "tiers": { "nobody.tier": 2, "tools": 1 },
        } } });
        let declared = BTreeSet::from(["ci-status.ci".to_string()]);
        let found = undeclared_status_bar_widgets(&layer, &declared);
        let pairs: Vec<(&str, &str)> =
            found.iter().map(|w| (w.key.as_str(), w.widget.as_str())).collect();
        assert_eq!(
            pairs,
            [
                ("tui.status-bar.template", "nobody.nothing"),
                ("tui.status-bar.drop-order", "nobody.else"),
                ("tui.status-bar.tiers", "nobody.tier"),
            ]
        );
        assert_eq!(
            found[0].warning(Path::new("/home/u/.config/agent-harbor/config.toml")),
            "warning: /home/u/.config/agent-harbor/config.toml: tui.status-bar.template names \
             the status row widget `{nobody.nothing}`, which no enabled Extension contributes; \
             the session viewer will reject this template until an Extension declaring it is \
             installed and enabled"
        );
        assert!(undeclared_status_bar_widgets(&json!({}), &declared).is_empty());
    }
}
