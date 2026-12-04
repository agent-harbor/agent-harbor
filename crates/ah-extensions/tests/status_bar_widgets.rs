// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah config`'s check of a contributed status row widget's name
//! (`specs/Session-Viewer-Status-Bar.md` § Configuration; operator decision
//! of 2026-11-23): a template naming a `<plugin-id>.<widget-id>` that no
//! enabled Extension declares is a warning naming the file, the key and the
//! widget, and the configuration still loads.
//!
//! No mocks: a real configuration file through the real loader, and a real
//! installed Extension (an `extension.toml` with a `[[ui_plugins]]` part and
//! its `ah-plugin.json`) in a real on-disk store. Both cases name the same
//! widget; only the Extension's enablement differs.

use std::path::{Path, PathBuf};

use ah_extensions::status_bar_widgets::{
    contributed_status_bar_widgets, undeclared_status_bar_widgets,
};
use ah_extensions::store::DirExtensionStore;
use config_core::{Scope, load_all, loader::read_layer, paths::Paths};

const WIDGET: &str = "ci-status.ci";

/// A store holding the Extension `ci`, whose UI plugin `ci-status` declares
/// the status row widget `ci` (and a slot of another location).
fn store(root: &Path) -> DirExtensionStore {
    let dir = root.join("ci");
    std::fs::create_dir_all(dir.join("ui/ci-status")).expect("mkdir");
    std::fs::write(
        dir.join("extension.toml"),
        "name = \"ci\"\nversion = \"1.0.0\"\ndescription = \"CI status.\"\n\
         [[ui_plugins]]\npath = \"ui/ci-status\"\n",
    )
    .expect("write extension.toml");
    std::fs::write(
        dir.join("ui/ci-status/ah-plugin.json"),
        r#"{ "id": "ci-status", "version": "0.1.0", "main": "index.mjs",
             "contributes": { "slots": [
               { "id": "ci", "location": "session-viewer.status-bar" },
               { "id": "badge", "location": "task-card-badge" } ] } }"#,
    )
    .expect("write ah-plugin.json");
    std::fs::write(
        dir.join("ui/ci-status/index.mjs"),
        "export function activate() {}\n",
    )
    .expect("write index.mjs");
    DirExtensionStore::new(vec![root.to_path_buf()])
}

/// The user configuration file with the template naming the widget, and the
/// Extension enabled or not.
fn config(dir: &Path, enabled: bool) -> PathBuf {
    let path = dir.join("config.toml");
    std::fs::write(
        &path,
        format!(
            "[tui.status-bar]\n\
             template = \"{{halts}} {{{WIDGET}}} {{spacer}} {{context}}\"\n\
             template-activity = \"{{cost}} {{spacer}} {{{WIDGET}:7}}\"\n\
             [extensions.ci]\n\
             enabled = {enabled}\n"
        ),
    )
    .expect("write config");
    path
}

/// What `ah config` reports for the user file at `path`: the configuration
/// loads (no layer fault), and these are its warnings.
fn warnings(path: &Path, store: &DirExtensionStore) -> Vec<String> {
    let paths = Paths {
        system: path.parent().expect("parent").join("nonexistent-system.toml"),
        user: path.to_path_buf(),
        repo: None,
        repo_user: None,
        cli_config: None,
    };
    let resolved = load_all(&paths, None).expect("resolve");
    assert!(
        resolved.layer_errors.is_empty(),
        "the configuration still loads: {:?}",
        resolved.layer_errors
    );
    let declared = contributed_status_bar_widgets(store, &resolved.json);
    let layer = read_layer(path, Scope::User).expect("the user layer reads");
    undeclared_status_bar_widgets(&layer.json, &declared)
        .iter()
        .map(|undeclared| undeclared.warning(path))
        .collect()
}

/// With the Extension enabled the widget is declared and nothing is
/// reported; disabling the Extension turns the same configuration into a
/// warning for each key that names the widget, naming the file, the key and
/// the widget, and the configuration still loads.
#[test]
fn an_undeclared_contributed_widget_is_a_warning_naming_the_file_key_and_widget() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let store = store(&tmp.path().join("extensions"));

    let enabled = config(tmp.path(), true);
    assert_eq!(warnings(&enabled, &store), Vec::<String>::new());

    let disabled = config(tmp.path(), false);
    let found = warnings(&disabled, &store);
    assert_eq!(found.len(), 2, "{found:#?}");
    let file = disabled.display().to_string();
    for (warning, key) in found.iter().zip([
        "tui.status-bar.template",
        "tui.status-bar.template-activity",
    ]) {
        assert!(
            warning.starts_with(&format!("warning: {file}: {key} ")),
            "{warning}"
        );
        assert!(warning.contains(&format!("`{{{WIDGET}}}`")), "{warning}");
    }

    // Vacuity guard: the declaration really comes from the installed plugin
    // manifest (its other slot is not a status row widget).
    let merged = serde_json::json!({ "extensions": { "ci": { "enabled": true } } });
    assert_eq!(
        contributed_status_bar_widgets(&store, &merged).into_iter().collect::<Vec<_>>(),
        [WIDGET]
    );
    // An enabled Extension that is not installed declares nothing.
    let empty = DirExtensionStore::new(vec![tmp.path().join("no-store")]);
    assert!(contributed_status_bar_widgets(&empty, &merged).is_empty());
}
