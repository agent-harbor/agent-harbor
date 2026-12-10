// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **native pass-through** emitter (SAC-M12;
//! `specs/Shared-Agent-Configuration/Agent-Specific.md` § The native
//! pass-through): `agent-config.agents.<agent>.native` and
//! `.native-files.<id>`, leaves in the agent's own key names.
//!
//! The resolver already merged the leaves per leaf across layers, withheld a
//! repository or workspace layer's leaf until consented, and dropped a
//! launcher-owned leaf with an `ignored (launcher-owned)` value
//! (`ah_config_types::agent_config::launcher_owned`). Here each leaf is
//! delivered into the agent's session-private target the configuration
//! facet records ([`NativeTarget`]): merged into the same settings document
//! the shared keys go to, or as one `-c` override per leaf. A leaf runs
//! last, so a leaf for a shared concept is the most specific form of that
//! concept for this agent: the shared value's line is reported `ignored`,
//! shadowed by the leaf, and the leaf's value is the one delivered
//! (`README.md` § Per-agent forms and precedence).
//!
//! A leaf that sets the agent process's environment (`PROCESS_ENV_TABLES`:
//! Claude Code's `env`) is that environment by a second route, so a name
//! `agent-config.env` cannot set is refused there with the line
//! `agent-config.env` gets for it (`session_settings::env_name_refusal`;
//! `Session-Settings.md` § Session environment), whatever the configuration
//! facet says: a variable a launcher sets itself (the proxy and credential
//! variables, `ah_config_types::agent_config::launcher_env`), and a name
//! outside `[A-Za-z_][A-Za-z0-9_]*`. The refusal is this leaf's alone: no
//! validation drops the layer for it, as one does for `agent-config.env`, so
//! the layer's other leaves still apply.
//!
//! The Cursor CLI discards its whole `cli-config.json` on one unknown value,
//! so its leaves are delivered only at a path the facet's `known_paths`
//! lists. A target with no session-private location (an unmanaged home's
//! settings file) is reported `unsupported` by the settings documents'
//! delivery; nothing is ever written to the user's own configuration.
//!
//! [`strip_launcher_owned`] is the launchers' half of the launcher-owned
//! rule: a launcher that merges the session's settings document into its own
//! drops every launcher-owned path from it first.

use ah_config_types::agent_config::agents::{config_agent_name, is_gui_agent};
use ah_config_types::agent_config::launcher_owned::LAUNCHER_OWNED_NATIVE;
use ah_config_types::agent_config::{AgentConfigResolution, NativeLeaf};
use ah_scenario_format::agent_question::config_facet::agent_specific::{
    NativeTarget, OverrideFormat,
};
use ah_scenario_format::agent_question::config_facet::{ConfigSupport, NativeForm};
use serde_json::Value;

use super::agent_specific::toml_value_text;
use super::report::ReportResult;
use super::session_settings::{Effect, Facets, Outputs, doc_label, env_name_refusal};

/// The native tables whose keys are variables of the agent process's
/// environment, as (agent, target, the table's path). Claude Code applies its
/// settings document's `env` table to its own process at startup, and so to
/// every command it runs
/// (<https://code.claude.com/docs/en/settings#available-settings>), which
/// makes `agents.claude.native.env.<NAME>` a second way of setting what
/// `agent-config.env.<NAME>` sets.
const PROCESS_ENV_TABLES: &[(&str, &str, &[&str])] = &[("claude", "native", &["env"])];

/// The variable of the agent process's environment that a native leaf of
/// `agent`'s `target` at `path` sets, if any: the key of a
/// [`PROCESS_ENV_TABLES`] table the leaf is, or is under (a table under
/// `env.HTTPS_PROXY` still sets `HTTPS_PROXY`).
fn process_env_variable<'a>(agent: &str, target: &str, path: &'a [String]) -> Option<&'a str> {
    PROCESS_ENV_TABLES
        .iter()
        .filter(|(owner, owner_target, _)| *owner == agent && *owner_target == target)
        .find_map(|(_, _, table)| {
            let inside = path.len() > table.len() && table.iter().zip(path).all(|(a, b)| a == b);
            inside.then(|| path[table.len()].as_str())
        })
}

/// Plan every native leaf the resolution holds.
pub(super) fn plan(resolution: &AgentConfigResolution, facets: &Facets<'_>, out: &mut Outputs) {
    let launched = config_agent_name(facets.agent());
    let version = facets.target.version.as_deref().unwrap_or("of unknown version");
    for (agent, settings) in &resolution.agents {
        for (target, leaves) in &settings.native {
            for leaf in leaves {
                let dotted = format!("agent-config.agents.{agent}.{target}.{}", leaf.dotted());
                let name = format!("agents.{agent}.{target}.{}", leaf.dotted());
                if agent != launched {
                    out.refuse(
                        dotted,
                        name,
                        &leaf.layer,
                        ReportResult::Ignored,
                        format!("for {agent} only"),
                    );
                    continue;
                }
                // A leaf that is the agent process's environment never sets a
                // variable a launcher sets itself, nor one under a malformed
                // name that may stand for it: delivered, it would take the
                // agent off the launcher's proxy or credential route. It is
                // refused before the facet is read, as `agent-config.env`
                // refuses it (`plan_env`), so the two lines are the same.
                if let Some((result, reason)) =
                    process_env_variable(agent, target, &leaf.path).and_then(env_name_refusal)
                {
                    out.refuse(dotted, name, &leaf.layer, result, reason);
                    continue;
                }
                let facet_key = format!("agents.{agent}.{target}");
                let facet = facets.get(&facet_key);
                let refusal = match (facet.support, facet.native_form) {
                    _ if is_gui_agent(agent) => Some((
                        ReportResult::Unsupported,
                        "no-session-private-location: the GUI launcher has no session-private \
                         settings file"
                            .to_string(),
                    )),
                    (ConfigSupport::Unsupported(reason), _) => {
                        Some((ReportResult::Unsupported, reason.to_string()))
                    }
                    (ConfigSupport::Unverified(reason), _) => {
                        Some((ReportResult::Unsupported, format!("unverified: {reason}")))
                    }
                    (_, Some(NativeForm::NativePassThrough(_))) => None,
                    _ => Some((
                        ReportResult::Unsupported,
                        "unverified: the capability record names no native target".to_string(),
                    )),
                };
                if let Some((result, reason)) = refusal {
                    out.refuse(dotted, name, &leaf.layer, result, reason);
                    continue;
                }
                let Some(NativeForm::NativePassThrough(native_target)) = facet.native_form else {
                    continue;
                };
                if !facet.known_paths.is_empty() && !known(facet.known_paths, &leaf.path) {
                    out.refuse(
                        dotted,
                        name,
                        &leaf.layer,
                        ReportResult::Ignored,
                        format!(
                            "ignored (unknown to {} {version}): its settings file accepts only \
                             known keys",
                            agent_binary(agent)
                        ),
                    );
                    continue;
                }
                let (effects, mut native) = match render(native_target, leaf) {
                    Ok(rendered) => rendered,
                    Err(reason) => {
                        out.refuse(dotted, name, &leaf.layer, ReportResult::Unsupported, reason);
                        continue;
                    }
                };
                if agent == "claude" && leaf.path.first().is_some_and(|p| p == "hooks") {
                    native.push_str(
                        "; registered as written, not through Agent Harbor's hook shim: no \
                         translation, and not ordered with Agent Harbor's own hooks",
                    );
                }
                shadow_overlapping(out, &effects, &name, &leaf.layer.to_string());
                out.deliver(dotted, name, &leaf.layer, None, native, effects);
                if let Some(planned) = out.planned.last_mut() {
                    planned.line.layer = format!("native ({})", leaf.layer);
                }
            }
        }
    }
}

/// The executable the report names in a Cursor known-paths refusal.
fn agent_binary(agent: &str) -> &str {
    match agent {
        "cursor-cli" => "cursor-agent",
        other => other,
    }
}

/// Whether `path` is one of `known` (dotted paths), or under one.
fn known(known: &[&str], path: &[String]) -> bool {
    known.iter().any(|known| {
        let known: Vec<&str> = known.split('.').collect();
        known.len() <= path.len() && known.iter().zip(path).all(|(a, b)| a == b)
    })
}

/// A leaf's effects in `target`, and how the report names them.
fn render(target: NativeTarget, leaf: &NativeLeaf) -> Result<(Vec<Effect>, String), String> {
    match target {
        NativeTarget::Settings(doc) => Ok((
            vec![Effect::Set {
                doc,
                path: leaf.path.clone(),
                value: leaf.value.clone(),
            }],
            format!("`{}` = {} in {}", leaf.dotted(), leaf.value, doc_label(doc)),
        )),
        NativeTarget::Overrides { flag, format } => {
            let value = match format {
                OverrideFormat::Toml => toml_value_text(&leaf.value)?,
                OverrideFormat::Json => leaf.value.to_string(),
            };
            let argument = format!("{}={value}", leaf.dotted());
            let native = format!("`{flag} {argument}`");
            Ok((vec![Effect::Args(vec![flag.to_string(), argument])], native))
        }
        NativeTarget::HomeTomlFile(file) => Err(format!(
            "unverified: `{file}` in the agent's home is not delivered yet"
        )),
    }
}

/// The path an effect writes, for the overlap check: a settings document's
/// key, or a `-c <path>=<value>` override's path.
fn written_path(effect: &Effect) -> Option<(Option<String>, Vec<String>)> {
    match effect {
        Effect::Set { doc, path, .. } | Effect::Append { doc, path, .. } => {
            Some((Some(format!("{doc:?}")), path.clone()))
        }
        Effect::Args(args) if args.len() == 2 && args[0] == "-c" => {
            let (path, _) = args[1].split_once('=')?;
            Some((None, path.split('.').map(str::to_string).collect()))
        }
        _ => None,
    }
}

/// Mark every planned line that writes a path equal to, under or above one
/// of the leaf's `effects` as shadowed by the leaf: the leaf is the more
/// specific form for this agent, and the shared value is reported shadowed
/// here (`Agent-Specific.md` § Merge into the native target).
fn shadow_overlapping(out: &mut Outputs, effects: &[Effect], leaf_name: &str, layer: &str) {
    let written: Vec<_> = effects.iter().filter_map(written_path).collect();
    for planned in &mut out.planned {
        if !planned.line.result.reached_agent() {
            continue;
        }
        let overlaps = planned.effects.iter().filter_map(written_path).any(|(doc, path)| {
            written.iter().any(|(leaf_doc, leaf_path)| {
                *leaf_doc == doc && {
                    let common = path.len().min(leaf_path.len());
                    path[..common] == leaf_path[..common]
                }
            })
        });
        if overlaps {
            planned.line.result = ReportResult::Ignored;
            planned.line.detail = format!(
                "shadowed for this agent by the native leaf {leaf_name} ({layer}), the more \
                 specific form"
            );
            planned.effects.clear();
        }
    }
}

/// Remove every launcher-owned path of `agent` from a settings document the
/// launcher is about to merge into its own, except the paths in `keep` (a
/// launcher-owned path that is also a shared key's own form the launcher
/// consumes, such as Claude Code's `statusLine`, which it chains). This is
/// the launchers' half of `Agent-Specific.md`'s "a launcher-owned leaf is
/// never delivered": the resolver already drops such leaves, so it matters
/// only for a document that reached the launcher some other way. Returns the
/// paths removed.
pub fn strip_launcher_owned(agent: &str, document: &mut Value, keep: &[&str]) -> Vec<String> {
    let mut removed = Vec::new();
    for path in owned_paths(agent) {
        let dotted = path.join(".");
        if keep.contains(&dotted.as_str()) {
            continue;
        }
        if remove_path(document, path) {
            removed.push(dotted);
        }
    }
    removed
}

/// Drop every `-c <path>=<value>` pair of `args` whose path is a
/// launcher-owned path of `agent` or under one (Codex reads a later `-c`
/// over an earlier one, so such an override would replace the launcher's
/// own). A path above a launcher-owned one is kept: it is a shared key's own
/// form (Codex's `-c hooks={…}` carries `hooks.state` the launcher computed).
pub fn strip_launcher_owned_overrides(agent: &str, args: &[String]) -> Vec<String> {
    let owned = owned_paths(agent);
    let mut kept = Vec::with_capacity(args.len());
    let mut index = 0;
    while index < args.len() {
        if args[index] == "-c" {
            if let Some(value) = args.get(index + 1) {
                let path: Vec<&str> = value
                    .split_once('=')
                    .map_or(value.as_str(), |(path, _)| path)
                    .split('.')
                    .collect();
                let launcher_owned = owned.iter().any(|owned| {
                    owned.len() <= path.len() && owned.iter().zip(&path).all(|(a, b)| a == b)
                });
                if launcher_owned {
                    index += 2;
                    continue;
                }
            }
        }
        kept.push(args[index].clone());
        index += 1;
    }
    kept
}

fn owned_paths(agent: &str) -> &'static [&'static [&'static str]] {
    LAUNCHER_OWNED_NATIVE
        .iter()
        .find(|(owner, _)| *owner == agent)
        .map(|(_, paths)| *paths)
        .unwrap_or_default()
}

fn remove_path(document: &mut Value, path: &[&str]) -> bool {
    match path {
        [] => false,
        [last] => document.as_object_mut().and_then(|map| map.remove(*last)).is_some(),
        [first, rest @ ..] => document
            .as_object_mut()
            .and_then(|map| map.get_mut(*first))
            .is_some_and(|inner| remove_path(inner, rest)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launcher_owned_overrides_are_dropped_and_a_parent_kept() {
        let args: Vec<String> = [
            "-c",
            "model_provider=\"x\"",
            "-c",
            "model_verbosity=\"high\"",
            "-c",
            "hooks={}",
            "-c",
            "model_providers.x.base_url=\"u\"",
            "--sandbox",
            "read-only",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        assert_eq!(
            strip_launcher_owned_overrides("codex", &args),
            [
                "-c",
                "model_verbosity=\"high\"",
                "-c",
                "hooks={}",
                "--sandbox",
                "read-only"
            ]
        );
    }

    #[test]
    fn known_paths_match_a_path_or_its_children() {
        let path = |p: &[&str]| p.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(known(
            &["network.useHttp1ForAgent"],
            &path(&["network", "useHttp1ForAgent"])
        ));
        assert!(known(&["permissions"], &path(&["permissions", "allow"])));
        assert!(!known(&["permissions"], &path(&["perms"])));
        assert!(!known(&["sandbox.mode"], &path(&["sandbox"])));
    }

    #[test]
    fn launcher_owned_paths_are_stripped_from_a_settings_document() {
        let mut document = serde_json::json!({
            "apiKeyHelper": "/bin/echo",
            "language": "French",
            "permissions": {"defaultMode": "bypassPermissions", "allow": ["Read"]}
        });
        let removed = strip_launcher_owned("claude", &mut document, &["statusLine"]);
        assert_eq!(removed, vec!["apiKeyHelper", "permissions.defaultMode"]);
        assert_eq!(
            document,
            serde_json::json!({"language": "French", "permissions": {"allow": ["Read"]}})
        );
    }
}
