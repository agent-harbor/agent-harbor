// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **agent-specific keys** emitter (SAC-M12;
//! `specs/Shared-Agent-Configuration/Agent-Specific.md` § Per-agent keys):
//! `agent-config.agents.<agent>.<key>` for the concepts exactly one agent
//! has (`agents.claude.language`, `agents.codex.model-verbosity`, …).
//!
//! Support and form come only from the configuration facet
//! (`config_facet::agent_specific`, SAC-AREQ5); a key whose record is
//! `unverified` delivers nothing and is reported with the record's reason.
//! The values plan into the session settings' shared outputs, so a key that
//! shares a document with a shared key (Claude Code's `--settings`) lands in
//! the same document. Another agent's key is reported `ignored` ("for … only").

use ah_config_types::agent_config::agents::{config_agent_name, is_gui_agent};
use ah_config_types::agent_config::{AgentConfigResolution, LayerRef};
use ah_scenario_format::agent_question::config_facet::agent_specific::{
    KeyedConvert, SpecificForm,
};
use ah_scenario_format::agent_question::config_facet::{ConfigSupport, NativeForm};
use serde_json::{Map, Value};

use super::delivery::NativeSites;
use super::report::ReportResult;
use super::session_settings::{Effect, Facets, Outputs, doc_label, facet_loss, key_path};

/// The reason every agent-specific key of a GUI launcher is unsupported.
const GUI_NO_LOCATION: &str =
    "no-session-private-location: the GUI launcher has no session-private settings file";

/// Plan every agent-specific key the resolution sets.
pub(super) fn plan(resolution: &AgentConfigResolution, facets: &Facets<'_>, out: &mut Outputs) {
    let launched = config_agent_name(facets.agent());
    for (agent, settings) in &resolution.agents {
        for (key, value) in &settings.specific {
            let dotted = format!("agent-config.agents.{agent}.{key}");
            let name = format!("agents.{agent}.{key}");
            if agent != launched {
                out.refuse(
                    dotted,
                    name,
                    &value.layer,
                    ReportResult::Ignored,
                    format!("for {agent} only"),
                );
                continue;
            }
            if is_gui_agent(agent) {
                out.refuse(
                    dotted,
                    name,
                    &value.layer,
                    ReportResult::Unsupported,
                    GUI_NO_LOCATION.to_string(),
                );
                continue;
            }
            // A keyed map's entry (`formatters.black`) is read against the
            // map's record.
            let (base, entry) = match key.split_once('.') {
                Some((base, entry)) => (base, Some(entry)),
                None => (key.as_str(), None),
            };
            plan_one(
                facets,
                &format!("agents.{agent}.{base}"),
                entry,
                (dotted, name),
                &value.value,
                &value.layer,
                out,
            );
        }
    }
}

fn plan_one(
    facets: &Facets<'_>,
    facet_key: &str,
    entry: Option<&str>,
    (dotted, name): (String, String),
    value: &Value,
    layer: &LayerRef,
    out: &mut Outputs,
) {
    let facet = facets.get(facet_key);
    let form = match (facet.support, facet.native_form) {
        (ConfigSupport::Unsupported(reason), _) => {
            return out.refuse(
                dotted,
                name,
                layer,
                ReportResult::Unsupported,
                reason.to_string(),
            );
        }
        (ConfigSupport::Unverified(reason), _) => {
            return out.refuse(
                dotted,
                name,
                layer,
                ReportResult::Unsupported,
                format!("unverified: {reason}"),
            );
        }
        (_, Some(NativeForm::AgentSpecific(form))) => form,
        _ => {
            return out.refuse(
                dotted,
                name,
                layer,
                ReportResult::Unsupported,
                "unverified: the capability record names no agent-specific form".to_string(),
            );
        }
    };
    match render(form, entry, value) {
        Ok((effects, native)) => out.deliver(
            dotted,
            name,
            layer,
            facet_loss(&facet).map(str::to_string),
            native,
            effects,
        ),
        Err(reason) => out.refuse(dotted, name, layer, ReportResult::Unsupported, reason),
    }
}

/// A value's effects in `form`, and how the report names them. `entry` is a
/// keyed map's entry name.
pub(super) fn render(
    form: SpecificForm,
    entry: Option<&str>,
    value: &Value,
) -> Result<(Vec<Effect>, String), String> {
    match form {
        SpecificForm::Setting {
            doc,
            path,
            camel_case,
        } => {
            let value = if camel_case {
                camel_keys(value)
            } else {
                value.clone()
            };
            let native = format!("`{path}` = {value} in {}", doc_label(doc));
            Ok((
                vec![Effect::Set {
                    doc,
                    path: key_path(doc, path),
                    value,
                }],
                native,
            ))
        }
        SpecificForm::Fields { doc, fields } => {
            let mut effects = Vec::new();
            let mut native = Vec::new();
            for (field, path) in fields {
                if let Some(field_value) = value.get(*field) {
                    native.push(format!("`{path}` = {field_value}"));
                    effects.push(Effect::Set {
                        doc,
                        path: key_path(doc, path),
                        value: field_value.clone(),
                    });
                }
            }
            Ok((
                effects,
                format!("{} in {}", native.join(", "), doc_label(doc)),
            ))
        }
        SpecificForm::ConfigOverride { flag, path } => {
            let argument = format!("{path}={}", toml_value_text(value)?);
            let native = format!("`{flag} {argument}`");
            Ok((vec![Effect::Args(vec![flag.to_string(), argument])], native))
        }
        SpecificForm::Flag(flag) => {
            let text = scalar_or_joined(value, ",");
            let native = format!("`{flag} {text}`");
            Ok((vec![Effect::Args(vec![flag.to_string(), text])], native))
        }
        SpecificForm::FlagPerItem(flag) => {
            let mut args = Vec::new();
            for item in value.as_array().into_iter().flatten() {
                args.push(flag.to_string());
                args.push(scalar_or_joined(item, ","));
            }
            let native = format!("`{}`", args.join(" "));
            Ok((vec![Effect::Args(args)], native))
        }
        SpecificForm::Env { name, separator } => {
            let text = scalar_or_joined(value, separator);
            let native = format!("{name}={text} in the agent's environment");
            Ok((vec![Effect::Env(name.to_string(), text)], native))
        }
        SpecificForm::Keyed { doc, path, convert } => {
            let entry = entry.ok_or("a keyed map is delivered entry by entry")?;
            let value = match convert {
                KeyedConvert::AsWritten => value.clone(),
                KeyedConvert::OpenCodeFormatter => opencode_formatter(value),
            };
            let mut segments = key_path(doc, path);
            segments.push(entry.to_string());
            let native = format!("`{path}.{entry}` = {value} in {}", doc_label(doc));
            Ok((
                vec![Effect::Set {
                    doc,
                    path: segments,
                    value,
                }],
                native,
            ))
        }
        SpecificForm::FalseOnly { doc, path } => {
            if value == &Value::Bool(false) {
                let native = format!("`{path}` = false in {}", doc_label(doc));
                Ok((
                    vec![Effect::Set {
                        doc,
                        path: key_path(doc, path),
                        value: Value::Bool(false),
                    }],
                    native,
                ))
            } else {
                Ok((
                    Vec::new(),
                    "holds with no setting: the agent's default".to_string(),
                ))
            }
        }
        SpecificForm::ProjectFile(file) => {
            let contents = serde_json::to_vec_pretty(&cursor_worktrees(value))
                .map_err(|error| error.to_string())?;
            let (dir, name) = file.rsplit_once('/').unwrap_or(("", file));
            Ok((
                vec![Effect::File {
                    sites: NativeSites {
                        workspace: Some(leak_dir(dir)),
                        ..NativeSites::default()
                    },
                    relative: name.into(),
                    contents,
                }],
                format!("`{file}` in the workspace (delivery rule 3)"),
            ))
        }
    }
}

/// The only project-file directory the facet names (`.cursor`); a
/// `&'static str` because [`NativeSites`] holds one.
fn leak_dir(dir: &str) -> &'static str {
    match dir {
        ".cursor" => ".cursor",
        _ => "",
    }
}

/// Cursor's `.cursor/worktrees.json` from `worktree-setup`
/// (`setup-worktree`, `setup-worktree-unix`, `setup-worktree-windows`).
fn cursor_worktrees(value: &Value) -> Value {
    let mut out = Map::new();
    for (field, native) in [
        ("all", "setup-worktree"),
        ("unix", "setup-worktree-unix"),
        ("windows", "setup-worktree-windows"),
    ] {
        if let Some(commands) = value.get(field) {
            out.insert(native.to_string(), commands.clone());
        }
    }
    Value::Object(out)
}

/// An OpenCode formatter entry: `enabled = false` is `disabled = true`.
fn opencode_formatter(value: &Value) -> Value {
    let mut out = Map::new();
    for (field, field_value) in value.as_object().into_iter().flatten() {
        match field.as_str() {
            "enabled" => {
                if field_value == &Value::Bool(false) {
                    out.insert("disabled".to_string(), Value::Bool(true));
                }
            }
            other => {
                out.insert(other.to_string(), field_value.clone());
            }
        }
    }
    Value::Object(out)
}

/// A table's field names in camelCase (`exclude-default` →
/// `excludeDefault`), recursively; other values unchanged.
fn camel_keys(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            Value::Object(map.iter().map(|(key, value)| (camel(key), camel_keys(value))).collect())
        }
        other => other.clone(),
    }
}

fn camel(key: &str) -> String {
    let mut out = String::new();
    let mut upper = false;
    for c in key.chars() {
        if c == '-' {
            upper = true;
        } else if upper {
            out.extend(c.to_uppercase());
            upper = false;
        } else {
            out.push(c);
        }
    }
    out
}

/// A scalar as text, a list's entries joined with `separator`.
fn scalar_or_joined(value: &Value, separator: &str) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Array(items) => items
            .iter()
            .map(|item| scalar_or_joined(item, separator))
            .collect::<Vec<_>>()
            .join(separator),
        other => other.to_string(),
    }
}

/// A JSON value as a TOML value's text (Codex parses `-c` values as TOML):
/// `"low"`, `true`, `[1, 2]`, `{ a = 1 }`. JSON `null` has no TOML form.
pub(super) fn toml_value_text(value: &Value) -> Result<String, String> {
    let toml = toml::Value::try_from(value)
        .map_err(|error| format!("the value has no TOML form: {error}"))?;
    Ok(toml.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_render_in_each_form() {
        assert_eq!(toml_value_text(&Value::from("low")).unwrap(), "\"low\"");
        assert_eq!(
            toml_value_text(&serde_json::json!([1, 2])).unwrap(),
            "[1, 2]"
        );
        assert!(toml_value_text(&Value::Null).is_err());
        assert_eq!(camel("exclude-default"), "excludeDefault");
        assert_eq!(
            opencode_formatter(&serde_json::json!({"command": ["x"], "enabled": false})),
            serde_json::json!({"command": ["x"], "disabled": true})
        );
        assert_eq!(scalar_or_joined(&serde_json::json!(["a", "b"]), ":"), "a:b");
    }
}
