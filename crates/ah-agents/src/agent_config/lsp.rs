// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! **Language servers** (SAC-M11;
//! `specs/Shared-Agent-Configuration/LSP.md`): `agent-config.lsp.enabled`
//! and `agent-config.lsp.servers.<name>`, rendered in the launched agent's
//! shape ([`LspShape`]).
//!
//! A server is a command the agent runs, so a repository or workspace
//! layer's definition has already been withheld by the resolver until
//! consented (README § Security). Each server gets its own report line; the
//! agents that read every server from one file get that file once, holding
//! every server of the launch, and each server's line depends on it.
//!
//! Language servers are this session's own: a form the agent reads only from
//! a managed home its concurrent sessions share (Grok's `lsp.json` and
//! `config.toml`, Copilot's `lsp-config.json`, Qwen's `.lsp.json` and
//! `settings.json`) would start them, or switch them, in every other session
//! of the agent, so there it is refused `no-session-private-location`
//! (`session_settings::keep_out_of_shared_home`).

use std::collections::BTreeMap;
use std::path::PathBuf;

use ah_config_types::agent_config::{AgentConfigResolution, LspServerEntry, ResolvedItem};
use ah_scenario_format::agent_question::config_facet::promoted::{
    LSP_ENABLED, LSP_SERVERS, LspShape, PromotedForm,
};
use ah_scenario_format::agent_question::config_facet::session_settings::SettingsDoc;
use serde_json::{Map, Value, json};

use super::applies_to;
use super::delivery::{LaunchSite, NativeSites};
use super::promoted_forms::{PlanContext, plan_bool, promoted_form};
use super::report::ReportResult;
use super::session_settings::{Effect, Facets, Outputs, doc_label, facet_loss};

/// Plan `lsp.enabled` and every server for the launched agent.
pub(super) fn plan(
    resolution: &AgentConfigResolution,
    facets: &Facets<'_>,
    context: &PlanContext,
    out: &mut Outputs,
) {
    let first = out.planned.len();
    plan_lines(resolution, facets, out);
    out.keep_out_of_shared_home(first, &context.home);
}

/// `lsp.enabled` and every server's line, in the agent's native form.
fn plan_lines(resolution: &AgentConfigResolution, facets: &Facets<'_>, out: &mut Outputs) {
    if let Some(value) = &resolution.lsp.enabled {
        plan_bool(facets, LSP_ENABLED, "lsp.enabled", value, out);
    }
    let mut servers: Vec<&ResolvedItem<LspServerEntry>> = Vec::new();
    for server in resolution.lsp.servers.values() {
        if applies_to(server.entry.agents.as_deref(), facets.agent()) {
            servers.push(server);
        } else {
            let agents = server.entry.agents.clone().unwrap_or_default().join(", ");
            out.refuse(
                format!("agent-config.lsp.servers.{}", server.name),
                format!("lsp.servers.{}", server.name),
                &server.defined_by,
                ReportResult::Ignored,
                format!("for {agents} only"),
            );
            mark_required(out, server);
        }
    }
    if servers.is_empty() {
        return;
    }
    let facet = facets.get(LSP_SERVERS);
    let shape = match promoted_form(&facet) {
        Ok(PromotedForm::Lsp(shape)) => Ok(shape),
        Ok(_) => Err((
            ReportResult::Unsupported,
            "unverified: the capability record's form is not language servers".to_string(),
        )),
        Err(refusal) => Err(refusal),
    };
    // The one file holding every server, for the agents that read one.
    let shared = shape.as_ref().ok().and_then(|shape| shared_files(*shape, &servers));
    for server in servers {
        let key = format!("agent-config.lsp.servers.{}", server.name);
        let name = format!("lsp.servers.{}", server.name);
        let layer = &server.defined_by;
        let shape = match &shape {
            Ok(shape) => *shape,
            Err((result, reason)) => {
                out.refuse(key, name, layer, *result, reason.clone());
                mark_required(out, server);
                continue;
            }
        };
        let (effects, native) = match shape {
            LspShape::OpenCode => {
                let doc = SettingsDoc::OpenCodeConfig;
                (
                    vec![Effect::Set {
                        doc,
                        path: vec!["lsp".to_string(), server.name.clone()],
                        value: opencode_server(&server.entry),
                    }],
                    format!("`lsp.{}` in {}", server.name, doc_label(doc)),
                )
            }
            _ => {
                let (files, native) = shared.clone().unwrap_or_default();
                (files, native)
            }
        };
        // Copilot CLI's `lsp-config.json` has no `env`: only a server that
        // sets one loses it.
        let loss = facet_loss(&facet).filter(|_| {
            shape != LspShape::Copilot
                || server.entry.env.as_ref().is_some_and(|env| !env.is_empty())
        });
        out.deliver(key, name, layer, loss.map(str::to_string), native, effects);
        mark_required(out, server);
    }
}

/// A `required = true` server's line fails the launch when not delivered.
fn mark_required(out: &mut Outputs, server: &ResolvedItem<LspServerEntry>) {
    if server.entry.required == Some(true) {
        if let Some(planned) = out.planned.last_mut() {
            planned.line.required = true;
        }
    }
}

fn argv(entry: &LspServerEntry) -> (String, Vec<String>) {
    let command = entry.command.clone().unwrap_or_default();
    let mut parts = command.into_iter();
    (parts.next().unwrap_or_default(), parts.collect())
}

fn env_object(entry: &LspServerEntry) -> Option<Value> {
    entry.env.as_ref().filter(|env| !env.is_empty()).map(|env| json!(env))
}

/// OpenCode 1.19's `lsp.<name>`: the argv, the extensions (the language ids
/// have no form) and the environment.
fn opencode_server(entry: &LspServerEntry) -> Value {
    let languages = entry.languages.clone().unwrap_or_default();
    let mut server = Map::new();
    server.insert(
        "command".into(),
        json!(entry.command.clone().unwrap_or_default()),
    );
    server.insert(
        "extensions".into(),
        json!(languages.keys().cloned().collect::<Vec<_>>()),
    );
    if let Some(env) = env_object(entry) {
        server.insert("env".into(), env);
    }
    Value::Object(server)
}

/// The `.lsp.json` shape Claude Code, Grok Build and Qwen Code read:
/// `command` (the program), `args`, `extensionToLanguage`, `env`.
fn lsp_json_server(entry: &LspServerEntry) -> Value {
    let (command, args) = argv(entry);
    let mut server = Map::new();
    server.insert("command".into(), json!(command));
    server.insert("args".into(), json!(args));
    server.insert(
        "extensionToLanguage".into(),
        json!(entry.languages.clone().unwrap_or_default()),
    );
    if let Some(env) = env_object(entry) {
        server.insert("env".into(), env);
    }
    Value::Object(server)
}

/// Copilot CLI's `lspServers.<name>`: `command`, `args`, `fileExtensions`
/// (required; measured with `copilot lsp list`).
fn copilot_server(entry: &LspServerEntry) -> Value {
    let (command, args) = argv(entry);
    json!({
        "command": command,
        "args": args,
        "fileExtensions": entry.languages.clone().unwrap_or_default(),
    })
}

/// Claude Code reads a session plugin's `.lsp.json` from `--plugin-dir`.
const CLAUDE_LSP_PLUGIN: NativeSites = NativeSites {
    launch: Some(LaunchSite {
        dir: "claude-lsp-plugin",
        inner: "",
        args: |dir| vec!["--plugin-dir".to_string(), dir.display().to_string()],
    }),
    home: None,
    workspace: None,
};

/// `$GROK_HOME/lsp.json`, in the managed home's `.grok` (rule 2).
const GROK_LSP: NativeSites = NativeSites {
    launch: None,
    home: Some(".grok"),
    workspace: None,
};

/// `$COPILOT_HOME/lsp-config.json`, in the managed home's `.copilot`.
const COPILOT_LSP: NativeSites = NativeSites {
    launch: None,
    home: Some(".copilot"),
    workspace: None,
};

/// Qwen Code's `.lsp.json` in the session's home.
const QWEN_LSP: NativeSites = NativeSites {
    launch: None,
    home: Some(""),
    workspace: None,
};

fn pretty(value: &Value) -> Vec<u8> {
    let mut bytes = serde_json::to_vec_pretty(value).unwrap_or_default();
    bytes.push(b'\n');
    bytes
}

/// The file effects every server's line carries for the agents that read
/// one file of servers, and how the report names it; `None` for OpenCode,
/// whose servers are keys of its configuration document.
fn shared_files(
    shape: LspShape,
    servers: &[&ResolvedItem<LspServerEntry>],
) -> Option<(Vec<Effect>, String)> {
    let by_name = |render: fn(&LspServerEntry) -> Value| -> Value {
        let map: BTreeMap<String, Value> = servers
            .iter()
            .map(|server| (server.name.clone(), render(&server.entry)))
            .collect();
        json!(map)
    };
    let file = |sites: NativeSites, relative: &str, value: &Value| Effect::File {
        sites,
        relative: PathBuf::from(relative),
        contents: pretty(value),
    };
    match shape {
        LspShape::OpenCode => None,
        LspShape::Grok => Some((
            vec![file(GROK_LSP, "lsp.json", &by_name(lsp_json_server))],
            "the managed home's $GROK_HOME/lsp.json".to_string(),
        )),
        LspShape::Qwen => Some((
            vec![file(QWEN_LSP, ".lsp.json", &by_name(lsp_json_server))],
            "the managed home's ~/.lsp.json".to_string(),
        )),
        LspShape::Copilot => Some((
            vec![file(
                COPILOT_LSP,
                "lsp-config.json",
                &json!({ "lspServers": by_name(copilot_server) }),
            )],
            "the managed home's $COPILOT_HOME/lsp-config.json".to_string(),
        )),
        LspShape::Claude => Some((
            vec![
                file(
                    CLAUDE_LSP_PLUGIN,
                    ".claude-plugin/plugin.json",
                    &json!({
                        "name": "agent-harbor-lsp",
                        "description": "Language servers from Agent Harbor's agent-config for this session",
                        "version": "0.0.0",
                    }),
                ),
                file(CLAUDE_LSP_PLUGIN, ".lsp.json", &by_name(lsp_json_server)),
            ],
            "`.lsp.json` of a session plugin (`--plugin-dir`)".to_string(),
        )),
    }
}
