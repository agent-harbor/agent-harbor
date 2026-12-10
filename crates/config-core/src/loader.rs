// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! TOML loading and JSON validation functionality

use anyhow::Result;
use serde_json::Value as J;
use std::path::Path;

/// Parse TOML string to JSON value for schema validation
pub fn parse_toml_to_json(toml_str: &str) -> Result<J> {
    let toml: toml::Value = toml_str.parse::<toml::Value>()?;
    Ok(toml_to_json(toml))
}

/// Convert TOML value to JSON value for schema validation
fn toml_to_json(t: toml::Value) -> J {
    // Round-trip TOML -> JSON for schema validation + merging.
    // toml::Value implements Serialize; convert via serde_json.
    serde_json::to_value(t).expect("TOML->JSON conversion should not fail")
}

/// The configuration schema as JSON, built once per process: the document
/// [`compiled_schema`] validates with, and the one [`crate::cli_value`] reads a
/// key's value types from.
pub fn schema_json() -> &'static J {
    use std::sync::OnceLock;

    static SCHEMA: OnceLock<J> = OnceLock::new();
    SCHEMA.get_or_init(|| {
        let rs = schemars::schema_for!(crate::schema::SchemaRoot);
        serde_json::to_value(rs).unwrap()
    })
}

/// The compiled configuration schema, built once per process.
fn compiled_schema() -> &'static jsonschema::JSONSchema {
    use jsonschema::{Draft, JSONSchema};
    use std::sync::OnceLock;

    static VALIDATOR: OnceLock<JSONSchema> = OnceLock::new();
    VALIDATOR.get_or_init(|| {
        JSONSchema::options()
            .with_draft(Draft::Draft202012)
            .compile(schema_json())
            .expect("Schema compilation should not fail")
    })
}

/// Validate JSON against the configuration schema.
///
/// The error is built from [`schema_faults`], so it names each failing key and
/// a schema-derived reason and never quotes a value: `jsonschema`'s own
/// `Display` embeds the instance, which is where a secret would be.
pub fn validate_against_schema(v: &J) -> Result<()> {
    let faults = schema_faults(v);
    if !faults.is_empty() {
        anyhow::bail!(
            "Config schema validation failed: {}",
            crate::LayerFault::join(&faults)
        );
    }

    Ok(())
}

/// Validate against the configuration schema, describing each failure as a
/// [`crate::LayerFault`] that names its **key** and never its value.
///
/// `jsonschema`'s own `Display` is "`12345` is not of types "null", "string"":
/// it quotes the offending value and does not say which key carried it, which
/// is the wrong half of the information in both directions. A configuration
/// value is as likely as not a secret, and the key is what an operator has to
/// edit. So the key comes from `ValidationError::instance_path` and the reason
/// from `ValidationError::kind` — a schema-derived description, never the
/// instance.
pub fn schema_faults(v: &J) -> Vec<crate::LayerFault> {
    let Err(errors) = compiled_schema().validate(v) else {
        return Vec::new();
    };
    errors
        .map(|error| crate::LayerFault::Key {
            key: dotted_instance_path(&error.instance_path),
            problem: redacted_schema_problem(&error.kind),
        })
        .collect()
}

/// `/default-agents/0/agent/software` → `default-agents.0.agent.software`.
///
/// The empty pointer is the document itself, which is what a failure of a
/// root-level keyword (`required`, `type`) reports.
fn dotted_instance_path(path: &jsonschema::paths::JSONPointer) -> String {
    let dotted = path.to_string().trim_start_matches('/').replace('/', ".");
    if dotted.is_empty() {
        "(the file's top level)".to_string()
    } else {
        dotted
    }
}

/// A value-free description of one schema failure.
///
/// Every arm quotes only **schema**-sourced text (a required property's name,
/// the permitted `enum` options, an unexpected key's name). The instance is
/// never read, because that is where a secret would be.
fn redacted_schema_problem(kind: &jsonschema::error::ValidationErrorKind) -> String {
    use jsonschema::error::ValidationErrorKind as K;
    match kind {
        K::Required { property } => {
            format!("missing required key {property}")
        }
        K::AdditionalProperties { unexpected } => {
            format!("unexpected key(s): {}", unexpected.join(", "))
        }
        K::Type { .. } => "the value has the wrong type".to_string(),
        K::Enum { options } => format!("the value is not one of {options}"),
        K::Constant { expected_value } => format!("the value must be {expected_value}"),
        K::OneOfNotValid | K::OneOfMultipleValid | K::AnyOf => {
            "the value matches none of the permitted shapes".to_string()
        }
        K::FalseSchema => "no value is permitted here".to_string(),
        K::Pattern { pattern } => format!("the value does not match {pattern}"),
        K::Format { format } => format!("the value is not a valid {format}"),
        _ => "the value does not validate".to_string(),
    }
}

/// Represents a loaded configuration layer
#[derive(Debug, Clone)]
pub struct Layer {
    pub scope: crate::Scope,
    pub json: J,
}

/// Load and validate a configuration layer from file
///
/// The error deliberately carries no value from the file; use
/// [`read_layer`] when the **faults** (the keys or the line) are wanted.
pub fn read_layer_from_file(path: &Path, scope: crate::Scope) -> Result<Layer> {
    read_layer(path, scope).map_err(|failure| match failure {
        LayerReadFailure::Unreadable(error) => {
            anyhow::Error::new(error).context(format!("reading config file {path:?}"))
        }
        LayerReadFailure::Invalid(faults) => {
            anyhow::anyhow!("{}", crate::LayerFault::join(&faults))
        }
    })
}

/// Why [`read_layer`] could not produce a layer.
#[derive(Debug)]
pub enum LayerReadFailure {
    /// The bytes could not be obtained at all.
    Unreadable(std::io::Error),
    /// The bytes were read and are not a valid configuration layer. Carries the
    /// **value-free** faults: a TOML position, or the keys the schema rejected.
    Invalid(Vec<crate::LayerFault>),
}

/// Load and validate a configuration layer from file, describing a failure as
/// [`crate::LayerFault`]s that name the file's **keys and positions** and never
/// its values.
///
/// This is the one place that turns a `toml` or `jsonschema` error — both of
/// which quote the offending value in their `Display` — into something that can
/// be printed to an operator's terminal. See
/// [`crate::LayerLoadError`] for why the distinction between *unreadable* and
/// *invalid* is kept, and [`schema_faults`] for why the key rather than the
/// value is the useful half.
pub fn read_layer(path: &Path, scope: crate::Scope) -> Result<Layer, LayerReadFailure> {
    let content = std::fs::read_to_string(path).map_err(LayerReadFailure::Unreadable)?;
    parse_layer(&content, scope).map_err(LayerReadFailure::Invalid)
}

/// Parse and validate a configuration layer from bytes already in hand.
///
/// [`read_layer`] without the read: the workspace-file layer of a pinned
/// dedicated source comes out of a Git object, not a working-tree path, and it
/// must go through exactly the same TOML, `[general]` and schema handling as a
/// file — two parsers is how a key valid in one layer becomes invalid in another.
/// The faults are value-free for the same reason as [`read_layer`]'s.
pub fn parse_layer(content: &str, scope: crate::Scope) -> Result<Layer, Vec<crate::LayerFault>> {
    let toml = content
        .parse::<toml::Value>()
        .map_err(|error| vec![crate::LayerFault::from_toml_error(content, &error)])?;
    let mut json = toml_to_json(toml);
    // `[multiplexer.navigation]` moves out of the root key `multiplexer`
    // before `[general] multiplexer` (the multiplexer choice) is hoisted to it.
    let navigation_faults = ah_config_types::multiplexer_navigation::normalize_layer(&mut json);
    flatten_general_section(&mut json);
    unwrap_legacy_default_agents_table(&mut json);
    // The legacy `[[server]]` array reads as the `[servers.<name>]` catalog
    // (`specs/Configuration.md` § "Connected Server Catalog"), so every
    // consumer of the layer or the merged document, and `remote-server` /
    // `--server` names, see one catalog whatever the spelling.
    ah_config_types::server::alias_legacy_server_array(&mut json);
    // A role's or a profile's retired `extras` key reads as `extensions`;
    // `ah config` warns of it, naming the file
    // (`ah_config_types::extensions::retired_extras_keys`).
    let extras_key_faults = ah_config_types::extensions::rename_retired_extras_keys(&mut json);
    // `tui.status-bar.tiers` and `drop-order` are retired by the widgets'
    // priorities in the template (SVSB-AREQ15): each is a fault naming the
    // replacement, and is taken out before the schema check so that the
    // schema, which no longer knows it, does not report it again.
    let status_bar_retired_faults =
        ah_config_types::status_bar_template::take_retired_keys(&mut json);

    let mut faults: Vec<crate::LayerFault> = navigation_faults
        .into_iter()
        .chain(extras_key_faults)
        .chain(status_bar_retired_faults)
        .map(|(key, problem)| crate::LayerFault::Key { key, problem })
        .collect();
    faults.extend(multiplexer_navigation_faults(&json, scope));
    faults.extend(retired_key_faults(&json));
    faults.extend(reserved_extension_name_faults(&json));
    faults.extend(status_bar_template_faults(&json));
    faults.extend(agent_config_faults(&json));
    faults.extend(schema_faults(&json));
    if !faults.is_empty() {
        return Err(faults);
    }

    Ok(Layer { scope, json })
}

/// The retired top-level table, and the one that replaced it.
///
/// The Extensions rebrand moved the default set and the install-trust policy
/// from `[extras]` to `[extensions]` with no alias
/// (`milestones/2026-09-25-Extensions.milestones.org`, M2), and Enabled
/// Practices EP1 moved the per-Extension `extras.<name>.*` keys (enablement,
/// options, disabled state, grants) under `extensions.<name>.*` too. The root
/// schema leaves unknown top-level tables open, so without this rule an old
/// `[extras.trust] unsigned = "refuse"` or `[extras.figma] disabled = true`
/// would load cleanly and **silently stop applying** — a security-critical
/// restriction quietly gone. Every key under `[extras]` is therefore a fault of
/// the layer, reported by name with its replacement through the same path as a
/// schema failure (`specs/Configuration.md` §"A layer that does not load"):
/// refused under the strict policy, warned about loudly under the lenient one.
const RETIRED_TABLE: (&str, &str) = ("extras", "extensions");

/// One [`crate::LayerFault`] per leaf key under the retired `[extras]` table in
/// `json`, each naming its `extensions.*` replacement (the same path with the
/// table renamed). A non-table `extras` value is one fault at `extras`.
///
/// The value itself is never quoted, for the same reason as [`schema_faults`].
pub fn retired_key_faults(json: &J) -> Vec<crate::LayerFault> {
    let (retired, replacement) = RETIRED_TABLE;
    let Some(value) = json.get(retired) else {
        return Vec::new();
    };
    let mut leaves = Vec::new();
    collect_leaf_paths(value, retired.to_string(), &mut leaves);
    leaves
        .into_iter()
        .map(|key| {
            let renamed = format!("{replacement}{}", &key[retired.len()..]);
            crate::LayerFault::Key {
                key,
                problem: format!("retired key; it is now {renamed}"),
            }
        })
        .collect()
}

/// Every leaf's dotted path under `value` (rooted at `prefix`). An empty table
/// is a leaf of its own, so `[extras.figma]` with no keys is still reported.
fn collect_leaf_paths(value: &J, prefix: String, out: &mut Vec<String>) {
    match value.as_object() {
        Some(map) if !map.is_empty() => {
            for (key, child) in map {
                collect_leaf_paths(child, format!("{prefix}.{key}"), out);
            }
        }
        _ => out.push(prefix),
    }
}

/// Faults for per-Extension keys written under a name the `[extensions]`
/// section reserves for itself (`ah_config_types::extensions::reserved_name_faults`):
/// such a layer would otherwise fail later, at typed extraction, with an error
/// that does not say why, or configure nothing at all.
pub fn reserved_extension_name_faults(json: &J) -> Vec<crate::LayerFault> {
    ah_config_types::extensions::reserved_name_faults(json)
        .into_iter()
        .map(|(key, problem)| crate::LayerFault::Key { key, problem })
        .collect()
}

/// Faults for `[multiplexer.navigation]`
/// (`specs/Terminal-Multiplexers/TUI-Multiplexers-Overview.md` § External
/// focus commands): its commands run programs, so a repository's or a
/// workspace's layer that sets them is refused, naming each key.
pub fn multiplexer_navigation_faults(json: &J, scope: crate::Scope) -> Vec<crate::LayerFault> {
    use ah_config_types::multiplexer_navigation::{LayerKind, layer_faults};
    let kind = match scope {
        crate::Scope::Repo
        | crate::Scope::RepoUser
        | crate::Scope::DbRepo
        | crate::Scope::WorkspaceFile
        | crate::Scope::DbWorkspace => LayerKind::RepositoryOrWorkspace,
        _ => LayerKind::Host,
    };
    layer_faults(json, kind)
        .into_iter()
        .map(|(key, problem)| crate::LayerFault::Key { key, problem })
        .collect()
}

/// One [`crate::LayerFault`] per problem of the layer's `[agent-config]`
/// section that its schema cannot state: an item name, a prompt template
/// (an unknown `$name`, an unbalanced `!{` or `@{`), a permission rule, a
/// neutral tool name, a hook matcher, a missing or doubled field
/// (`ah_config_types::agent_config::validate::layer_faults`,
/// `specs/Shared-Agent-Configuration/`). Each names its dotted key and never
/// the value; the layer is named by the [`crate::LayerLoadError`] that
/// carries them.
pub fn agent_config_faults(json: &J) -> Vec<crate::LayerFault> {
    ah_config_types::agent_config::validate::layer_faults(json)
        .into_iter()
        .map(|(key, problem)| crate::LayerFault::Key { key, problem })
        .collect()
}

/// Faults for the status row's templates
/// (`ah_config_types::status_bar_template::layer_faults`,
/// `specs/Session-Viewer-Status-Bar.md` SVSB-AREQ8, SVSB-AREQ15): a template
/// naming an unknown widget, a third `{spacer}`, text with no widget before it or a bad
/// priority is a configuration error the layer's warning names, with its
/// file.
pub fn status_bar_template_faults(json: &J) -> Vec<crate::LayerFault> {
    ah_config_types::status_bar_template::layer_faults(json)
        .into_iter()
        .map(|(key, problem)| crate::LayerFault::Key { key, problem })
        .collect()
}

/// Hoist keys from the `[general]` TOML section to the root level.
///
/// The onboarding wizard (`ah onboard`) and the TUI settings dialog persist
/// several user-facing options under a `[general]` table in the TOML config
/// file (e.g. `[general].multiplexer`, `[general].agents`).  The config
/// system, however, expects these keys as **root-level** properties — the
/// `Config` struct uses `#[serde(flatten)]` and has no `general` field.
///
/// This function bridges the gap: any key found inside `general` is promoted
/// to the root level, unless a key with the same name already exists there
/// (root-level keys take precedence).  The `general` object itself is then
/// removed so it does not trip the schema validator.
pub fn flatten_general_section(json: &mut J) {
    let general = match json.as_object_mut().and_then(|o| o.remove("general")) {
        Some(g) => g,
        None => return,
    };

    let general_obj = match general {
        J::Object(map) => map,
        other => {
            // `general` is not a table — put it back unchanged so the schema
            // validator can report the problem.
            json.as_object_mut()
                .expect("json is an object")
                .insert("general".to_string(), other);
            return;
        }
    };

    let root = json.as_object_mut().expect("json is an object");
    for (key, value) in general_obj {
        // Root-level keys take precedence over [general] keys.
        root.entry(&key).or_insert(value);
    }
}

/// The key of the default agent selections: a top-level array of
/// `AgentChoice` entries (`specs/Configuration.md`, `default-agents`).
const DEFAULT_AGENTS_KEY: &str = "default-agents";

/// The one key of the table the TUI Settings dialog used to write
/// `default-agents` as.
const LEGACY_DEFAULT_AGENTS_SUBKEY: &str = "agents";

/// Read the `default-agents` shapes the TUI Settings dialog wrote before
/// FSA2w as the top-level array the schema defines.
///
/// From its first version (commit 9c031e6ee) until FSA2w the dialog saved the
/// selection as a table, `[default-agents] agents = [...]`, and clearing the
/// selection left an empty `[default-agents]` table. The schema
/// (`ah_config_types::ui`, `default_agents: Option<Vec<AgentChoice>>`) rejects
/// both, and a rejected key drops the whole layer (`specs/Configuration.md`,
/// "A layer that does not load"), so every user who saved Settings with an
/// agent selected lost their entire user file at the next start. The dialog
/// now writes the array and replaces the table on its next save; this keeps
/// the files it already wrote loading meanwhile:
///
/// - a table whose only key is `agents` holding an array becomes that array;
/// - an empty table is removed (no selection, as when the key is absent).
///
/// Any other table is left for the schema to report, as are the array form
/// and every other value.
pub fn unwrap_legacy_default_agents_table(json: &mut J) {
    let Some(root) = json.as_object_mut() else {
        return;
    };
    let Some(J::Object(table)) = root.get(DEFAULT_AGENTS_KEY) else {
        return;
    };
    let replacement = match table.get(LEGACY_DEFAULT_AGENTS_SUBKEY) {
        None if table.is_empty() => None,
        Some(agents @ J::Array(_)) if table.len() == 1 => Some(agents.clone()),
        _ => return,
    };
    match replacement {
        Some(agents) => {
            root.insert(DEFAULT_AGENTS_KEY.to_string(), agents);
        }
        None => {
            root.remove(DEFAULT_AGENTS_KEY);
        }
    }
}
