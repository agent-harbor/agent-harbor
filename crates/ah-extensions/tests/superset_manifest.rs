// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! EX10 verification tests for the **unified superset `extra.toml`**: the
//! presentation/classification fields (`title` / `readme` / `superseded_by`),
//! the `[[ui_plugins]]` fold of the Plugin-Framework bundle, the derived
//! `affects_sessions` classification, and the typed `[[options]]` schema with
//! `${options.<key>}` interpolation.

use std::collections::BTreeMap;
use std::path::Path;

use ah_extensions::{Extension, ExtensionError, OptionType, interpolate_options, load_extension};

/// A full superset manifest carrying every EX10 field, and agent-affecting
/// (it declares a skill + an MCP server), so `affects_sessions` derives `true`.
const SUPERSET_AGENT_AFFECTING: &str = r#"
name    = "repo-stats"
title   = "Repository Stats"
version = "1.0.0"
description = "Per-repo throughput, review latency, and CI health."
readme  = "docs/repo-stats.md"
superseded_by = "repo-stats-2"

[[skills]]
path = "skills/query-stats.md"

[[mcp_servers]]
name = "stats"
type = "http"
url  = "https://stats.example.com/mcp"
headers = { "X-Project" = "${options.project}" }

[[ui_plugins]]
path = "ui/repo-stats"

[[options]]
key         = "project"
type        = "string"
label       = "Project key"
description = "The forge project the stats panel scopes to."
required    = true

[[options]]
key     = "window"
type    = "enum"
enum    = ["7d", "30d", "90d"]
default = "30d"
label   = "Rollup window"
"#;

/// A pure `[[ui_plugins]]`-only Extension: no agent-affecting piece, so
/// `affects_sessions` derives `false`.
const SUPERSET_UI_ONLY: &str = r#"
name    = "stats-panel"
title   = "Stats Panel"
version = "1.0.0"
description = "A workspace panel with no agent-session effect."

[[ui_plugins]]
path = "ui/stats-panel"
"#;

#[test]
fn verify_superset_manifest_parses_and_derives_affects_sessions() {
    // --- Agent-affecting superset parses into the typed model. ---
    let extra = Extension::from_str(SUPERSET_AGENT_AFFECTING).expect("superset manifest parses");
    let m = &extra.manifest;

    assert_eq!(m.name, "repo-stats");
    assert_eq!(m.title.as_deref(), Some("Repository Stats"));
    assert_eq!(m.readme.as_deref(), Some("docs/repo-stats.md"));
    assert_eq!(m.superseded_by.as_deref(), Some("repo-stats-2"));
    assert_eq!(m.ui_plugins.len(), 1);
    assert_eq!(m.ui_plugins[0].path, "ui/repo-stats");
    assert_eq!(m.options.len(), 2);
    assert_eq!(m.options[0].key, "project");
    assert_eq!(m.options[0].option_type, OptionType::String);
    assert!(m.options[0].required);
    assert_eq!(m.options[1].key, "window");
    assert_eq!(m.options[1].option_type, OptionType::Enum);
    assert_eq!(m.options[1].enum_values, vec!["7d", "30d", "90d"]);

    // Agent-affecting (skills + MCP) ⇒ derives true.
    assert!(
        m.affects_sessions.is_none(),
        "not declared, so it is derived"
    );
    assert!(
        m.affects_sessions(),
        "agent-affecting Extension derives affects_sessions = true"
    );

    // --- UI-only Extension derives false. ---
    let ui_only = Extension::from_str(SUPERSET_UI_ONLY).expect("ui-only manifest parses");
    assert!(ui_only.manifest.affects_sessions.is_none());
    assert!(
        !ui_only.manifest.affects_sessions(),
        "a [[ui_plugins]]-only Extension derives affects_sessions = false"
    );

    // --- An explicit declaration overrides the derivation (both directions). ---
    // UI-only, but declared true → overrides the derived false.
    let ui_only_declared_true = r#"
name    = "stats-panel"
version = "1.0.0"
description = "UI-only, but declared session-affecting."
affects_sessions = true

[[ui_plugins]]
path = "ui/stats-panel"
"#;
    let overridden = Extension::from_str(ui_only_declared_true).expect("parses");
    assert_eq!(overridden.manifest.affects_sessions, Some(true));
    assert!(
        overridden.manifest.affects_sessions(),
        "an explicit affects_sessions = true overrides the derived false"
    );

    // Agent-affecting, but declared false → overrides the derived true.
    let agent_declared_false = r#"
name    = "repo-stats"
version = "1.0.0"
description = "Agent-affecting, but declared non-session-affecting."
affects_sessions = false

[[skills]]
path = "skills/query-stats.md"
"#;
    let overridden = Extension::from_str(agent_declared_false).expect("parses");
    assert_eq!(overridden.manifest.affects_sessions, Some(false));
    assert!(
        !overridden.manifest.affects_sessions(),
        "an explicit affects_sessions = false overrides the derived true"
    );
}

/// Write a self-contained superset Extension (manifest + skill payload + one UI
/// plugin dir) under `dir`, with the given `ah-plugin.json` body.
fn write_superset_extra(dir: &Path, plugin_json: &str) {
    std::fs::write(
        dir.join("extra.toml"),
        r#"
name = "repo-stats"
version = "1.0.0"
description = "Per-repo stats."

[[skills]]
path = "skills/query.md"

[[mcp_servers]]
name = "stats"
type = "http"
url  = "https://stats.example.com/mcp"
headers = { "X-Project" = "${options.project}", "X-Window" = "${options.window}" }

[[ui_plugins]]
path = "ui/repo-stats"

[[options]]
key      = "project"
type     = "string"
required = true

[[options]]
key     = "window"
type    = "enum"
enum    = ["7d", "30d", "90d"]
default = "30d"
"#,
    )
    .unwrap();
    std::fs::create_dir_all(dir.join("skills")).unwrap();
    std::fs::write(dir.join("skills/query.md"), "# query stats\n").unwrap();
    std::fs::create_dir_all(dir.join("ui/repo-stats")).unwrap();
    std::fs::write(dir.join("ui/repo-stats/ah-plugin.json"), plugin_json).unwrap();
}

const PLUGIN_JSON: &str = r#"{
  "id": "repo-stats",
  "version": "0.1.0",
  "main": "index.mjs",
  "surfaces": ["web"],
  "contributes": { "panels": [ { "id": "stats", "title": "Repo Stats" } ] },
  "capabilities": {}
}"#;

#[test]
fn verify_ui_plugins_fold_and_options_interpolate() {
    // --- load_extension validates the referenced ah-plugin.json and folds it. ---
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    write_superset_extra(dir, PLUGIN_JSON);

    let extra = load_extension(dir).expect("load_extension folds a valid ui_plugin");
    let ca_original = extra.content_address().to_string();

    // Changing ONLY the ui plugin's ah-plugin.json changes the content address,
    // proving the plugin bytes are folded into the address (not ignored).
    let mutated = PLUGIN_JSON.replace("\"Repo Stats\"", "\"Repository Statistics\"");
    std::fs::write(dir.join("ui/repo-stats/ah-plugin.json"), &mutated).unwrap();
    let extra2 = load_extension(dir).expect("load_extension still succeeds");
    assert_ne!(
        ca_original,
        extra2.content_address(),
        "the ui_plugin ah-plugin.json bytes must be folded into the content address"
    );

    // A missing ah-plugin.json is a hard error (the manifest promised it).
    std::fs::remove_file(dir.join("ui/repo-stats/ah-plugin.json")).unwrap();
    assert!(matches!(
        load_extension(dir),
        Err(ExtensionError::MissingPayload { .. })
    ));

    // An unparseable ah-plugin.json is a reported validation error.
    std::fs::write(dir.join("ui/repo-stats/ah-plugin.json"), "{ not json").unwrap();
    assert!(matches!(
        load_extension(dir),
        Err(ExtensionError::Validation(_))
    ));

    // An ah-plugin.json without a string `id` is rejected.
    std::fs::write(
        dir.join("ui/repo-stats/ah-plugin.json"),
        "{\"version\":\"1\"}",
    )
    .unwrap();
    assert!(matches!(
        load_extension(dir),
        Err(ExtensionError::Validation(_))
    ));

    // --- ${options.<key>} interpolation into an MCP-server field. ---
    std::fs::write(dir.join("ui/repo-stats/ah-plugin.json"), PLUGIN_JSON).unwrap();
    let extra = load_extension(dir).expect("reload");
    let m = &extra.manifest;
    let headers = m.mcp_servers[0].headers.as_ref().expect("headers");
    assert_eq!(headers.get("X-Project").unwrap(), "${options.project}");

    // The option's value resolves (provided override for the required key), and
    // the unset `window` falls through to its declared default.
    let overrides = BTreeMap::from([("project".to_string(), "storefront".to_string())]);
    let values = m.resolve_options(&overrides).expect("resolve with provided project");
    assert_eq!(
        interpolate_options(headers.get("X-Project").unwrap(), &values).unwrap(),
        "storefront"
    );
    assert_eq!(
        interpolate_options(headers.get("X-Window").unwrap(), &values).unwrap(),
        "30d",
        "an unset option resolves to its declared default"
    );

    // An unknown option key is a reported error (not silent).
    let unknown = BTreeMap::from([("nope".to_string(), "x".to_string())]);
    assert!(matches!(
        m.resolve_options(&unknown),
        Err(ExtensionError::Validation(_))
    ));
    assert!(matches!(
        interpolate_options("${options.nope}", &values),
        Err(ExtensionError::Validation(_))
    ));

    // A missing required option (no override, no default) is a reported error.
    assert!(matches!(
        m.resolve_options(&BTreeMap::new()),
        Err(ExtensionError::Validation(_))
    ));
}

#[test]
fn verify_unknown_superset_field_rejected() {
    // A typo'd TOP-LEVEL field fails as an unknown-field parse error.
    let typo_top = r#"
name    = "repo-stats"
titel   = "Repository Stats"
version = "1.0.0"
description = "x"
"#;
    match Extension::from_str(typo_top) {
        Err(ExtensionError::Parse(_)) => {}
        other => panic!("expected an unknown-field parse error, got {other:?}"),
    }

    // A typo'd PER-OPTION field fails the same way (deny_unknown_fields on the
    // ExtensionOption struct — no silent drift).
    let typo_option = r#"
name    = "repo-stats"
version = "1.0.0"
description = "x"

[[options]]
key  = "project"
type = "string"
labl = "Project key"
"#;
    match Extension::from_str(typo_option) {
        Err(ExtensionError::Parse(_)) => {}
        other => panic!("expected an unknown per-option field parse error, got {other:?}"),
    }

    // A typo'd PER-UI-PLUGIN field is likewise rejected.
    let typo_ui = r#"
name    = "repo-stats"
version = "1.0.0"
description = "x"

[[ui_plugins]]
dir = "ui/repo-stats"
"#;
    match Extension::from_str(typo_ui) {
        Err(ExtensionError::Parse(_)) => {}
        other => panic!("expected an unknown per-ui-plugin field parse error, got {other:?}"),
    }
}
