// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **agent's own sandbox** (SAC-M11;
//! `specs/Shared-Agent-Configuration/Agent-Sandbox.md`):
//! `agent-config.agent-sandbox`, rendered in the launched agent's shape.
//!
//! The resolver has already merged the table monotonically (a looser value
//! from a repository or workspace layer is withheld until consented), so
//! what reaches this module is in effect. Each field gets its own report
//! line. Which fields an agent carries is the configuration facet's: the
//! `agent-sandbox` record's form names the agent's shape
//! ([`SandboxShape`]) and its features say, per field, supported, partial
//! (with the loss) or not.
//!
//! Translation (`Agent-Sandbox.md` § Translation): a field the agent cannot
//! express is delivered as the nearest value that is no looser (an
//! `allow-list` network becomes off), reported `partial(<field> → <value>)`.
//! When only a looser value exists, the field is a **weakening**: reported
//! `unsupported` with that word, and with `strict = true` the line is
//! required, so the launch fails before the agent starts. A field that only
//! loosens (a writable path, an allowed domain, `enabled = false`) and has no
//! form leaves the agent stricter than asked: `unsupported`, never a
//! weakening.
//!
//! The sandbox is this session's own. An agent that reads it only from its
//! home (Copilot's `settings.json`, Cursor's `sandbox.json`, Grok's
//! `config.toml` and `sandbox.toml`, Qwen's `settings.json`) would hand one
//! session's looser value to every concurrent session of the agent when that
//! home is the managed home they share, and a teardown would put it back
//! under them; there each such field is refused `no-session-private-location`
//! (`session_settings::keep_out_of_shared_home`), a weakening when its value
//! narrows, so `strict = true` still fails the launch. A field whose own line
//! writes nothing goes with the line that carries it (Copilot's
//! `allowed-domains` with the `network` line's `allowedHosts`, Grok's
//! `filesystem` and paths with its one profile); a field that holds on its
//! own (Copilot's sandbox writes the workspace) stays.

use std::path::PathBuf;

use ah_config_types::agent_config::{
    AgentConfigResolution, LayerRef, ResolvedAgentSandbox, SandboxFilesystem, SandboxNetwork,
};
use ah_scenario_format::agent_question::config_facet::ConfigSupport;
use ah_scenario_format::agent_question::config_facet::promoted::{
    AGENT_SANDBOX, PromotedForm, SandboxShape,
};
use ah_scenario_format::agent_question::config_facet::session_settings::SettingsDoc;
use serde_json::{Value, json};

use super::delivery::NativeSites;
use super::promoted_forms::{PlanContext, promoted_form, toml_inline};
use super::report::ReportResult;
use super::session_settings::{
    Effect, Facets, Outputs, doc_label, dotted, keep_out_of_shared_home,
};

/// One field's plan: its effects, how the report names them, and its loss.
struct FieldPlan {
    effects: Vec<Effect>,
    native: String,
    loss: Option<String>,
    /// The field whose line writes the setting this field holds through,
    /// when its own line writes nothing (Copilot's `allowed-domains` ride
    /// the `network` line's `allowedHosts`; Grok's one profile carries
    /// `filesystem` and the paths): the field is delivered only with that
    /// line.
    carried_by: Option<&'static str>,
}

/// Why a field is not delivered, and whether that weakens the sandbox.
struct FieldRefusal {
    reason: String,
    weakening: bool,
}

type Planned = Result<FieldPlan, FieldRefusal>;

fn fs_id(value: SandboxFilesystem) -> &'static str {
    match value {
        SandboxFilesystem::ReadOnly => "read-only",
        SandboxFilesystem::WorkspaceWrite => "workspace-write",
        SandboxFilesystem::FullAccess => "full-access",
    }
}

/// Whether a field's value narrows the agent's behaviour, so losing it
/// weakens the sandbox.
fn narrows(sandbox: &ResolvedAgentSandbox, field: &str) -> bool {
    match field {
        "enabled" => sandbox.enabled.as_ref().is_some_and(|v| v.value),
        "filesystem" => sandbox
            .filesystem
            .as_ref()
            .is_some_and(|v| v.value != SandboxFilesystem::FullAccess),
        "denied-paths" | "denied-domains" => true,
        "network" => sandbox.network.as_ref().is_some_and(|v| v.value != SandboxNetwork::On),
        "auto-allow-shell" => sandbox.auto_allow_shell.as_ref().is_some_and(|v| !v.value),
        // writable-paths and allowed-domains only widen.
        _ => false,
    }
}

fn set(doc: SettingsDoc, path: &str, value: Value) -> Effect {
    Effect::Set {
        doc,
        path: dotted(path),
        value,
    }
}

fn append(doc: SettingsDoc, path: &str, values: &[String]) -> Vec<Effect> {
    values
        .iter()
        .map(|value| Effect::Append {
            doc,
            path: dotted(path),
            value: Value::String(value.clone()),
        })
        .collect()
}

fn ok(effects: Vec<Effect>, native: impl Into<String>) -> Planned {
    Ok(FieldPlan {
        effects,
        native: native.into(),
        loss: None,
        carried_by: None,
    })
}

fn holds(native: impl Into<String>) -> Planned {
    carried(None, native)
}

/// A field that holds with no setting of its own, through the setting of
/// the `by` field's line when there is one ([`FieldPlan::carried_by`]).
fn carried(by: Option<&'static str>, native: impl Into<String>) -> Planned {
    Ok(FieldPlan {
        effects: Vec::new(),
        native: format!("holds with no setting: {}", native.into()),
        loss: None,
        carried_by: by,
    })
}

fn lost(reason: impl Into<String>, weakening: bool) -> Planned {
    Err(FieldRefusal {
        reason: reason.into(),
        weakening,
    })
}

fn values(list: &[ah_config_types::agent_config::Sourced<String>]) -> Vec<String> {
    list.iter().map(|value| value.value.clone()).collect()
}

/// Plan the agent sandbox, one line per field set.
pub(super) fn plan(
    resolution: &AgentConfigResolution,
    facets: &Facets<'_>,
    context: &PlanContext,
    out: &mut Outputs,
) {
    let sandbox = &resolution.agent_sandbox;
    if sandbox.is_empty() {
        return;
    }
    let facet = facets.get(AGENT_SANDBOX);
    let shape = promoted_form(&facet).and_then(|form| match form {
        PromotedForm::Sandbox(shape) => Ok(shape),
        _ => Err((
            ReportResult::Unsupported,
            "unverified: the capability record's form is not a sandbox".to_string(),
        )),
    });
    let strict = sandbox.strict();
    let mut fields = Vec::new();
    for (field, layer) in set_fields(sandbox) {
        let key = format!("agent-config.agent-sandbox.{field}");
        let name = format!("agent-sandbox.{field}");
        let weakens = narrows(sandbox, field);
        let shape = match &shape {
            Ok(shape) => *shape,
            Err((result, reason)) => {
                let reason = if weakens {
                    format!("weakening: {reason}")
                } else {
                    reason.clone()
                };
                out.refuse(key, name, &layer, *result, reason);
                mark_required(out, strict && weakens);
                continue;
            }
        };
        let feature = facet.feature(field);
        let planned = match feature {
            ConfigSupport::Unsupported(reason) => lost(reason, weakens),
            ConfigSupport::Unverified(reason) => lost(format!("unverified: {reason}"), weakens),
            ConfigSupport::Supported | ConfigSupport::Partial(_) => {
                plan_field(shape, field, sandbox, context)
            }
        };
        fields.push(FieldLine {
            field,
            key,
            name,
            layer,
            weakens,
            planned,
        });
    }
    keep_out_of_shared_home_fields(&mut fields, context);
    for FieldLine {
        key,
        name,
        layer,
        planned,
        ..
    } in fields
    {
        match planned {
            // A partial feature names what some values lose; the shape
            // reports the loss of the value at hand (an allow-list delivered
            // as off), so a value the agent carries exactly is delivered.
            Ok(plan) => out.deliver(key, name, &layer, plan.loss, plan.native, plan.effects),
            Err(refusal) => {
                let reason = if refusal.weakening {
                    format!("weakening: {}", refusal.reason)
                } else {
                    format!("{} (the agent stays stricter than asked)", refusal.reason)
                };
                out.refuse(key, name, &layer, ReportResult::Unsupported, reason);
                mark_required(out, strict && refusal.weakening);
            }
        }
    }
    if let Some(value) = &sandbox.strict {
        out.deliver(
            "agent-config.agent-sandbox.strict".to_string(),
            "agent-sandbox.strict".to_string(),
            &value.layer,
            None,
            format!(
                "Agent Harbor applies it at launch: a weakening field {} the launch",
                if value.value {
                    "fails"
                } else {
                    "does not fail"
                }
            ),
            Vec::new(),
        );
    }
}

/// One field's line before it is reported.
struct FieldLine {
    field: &'static str,
    key: String,
    name: String,
    layer: LayerRef,
    /// Whether the field's value narrows the agent, so losing it weakens the
    /// sandbox.
    weakens: bool,
    planned: Planned,
}

/// Refuse the fields that would write into a managed home the agent's
/// concurrent sessions share (`keep_out_of_shared_home`), and with each the
/// fields its line carries ([`FieldPlan::carried_by`]); a field that holds
/// on its own stays. Each refusal is a weakening when the field's value
/// narrows the agent (the module's rule for a field that is not delivered).
fn keep_out_of_shared_home_fields(fields: &mut [FieldLine], context: &PlanContext) {
    let mut refused: Vec<(&'static str, String)> = Vec::new();
    for line in fields.iter_mut() {
        let Ok(plan) = &mut line.planned else {
            continue;
        };
        if let Err(not_placed) = keep_out_of_shared_home(&mut plan.effects, &context.home) {
            let reason = not_placed.reason();
            line.planned = lost(reason.clone(), line.weakens);
            refused.push((line.field, reason));
        }
    }
    for line in fields.iter_mut() {
        let Ok(FieldPlan {
            carried_by: Some(carrier),
            ..
        }) = &line.planned
        else {
            continue;
        };
        let carrier = *carrier;
        if let Some((_, reason)) = refused.iter().find(|(field, _)| *field == carrier) {
            line.planned = lost(
                format!("{reason} (the `{carrier}` line carries this field)"),
                line.weakens,
            );
        }
    }
}

/// With `strict = true`, a weakening line fails the launch.
fn mark_required(out: &mut Outputs, required: bool) {
    if required {
        if let Some(planned) = out.planned.last_mut() {
            planned.line.required = true;
            planned.line.detail.push_str("; `strict = true` fails the launch");
        }
    }
}

/// The fields the resolution sets, in the spec's order, with their layers.
fn set_fields(sandbox: &ResolvedAgentSandbox) -> Vec<(&'static str, LayerRef)> {
    let mut fields = Vec::new();
    let mut push = |field: &'static str, layer: Option<&LayerRef>| {
        if let Some(layer) = layer {
            fields.push((field, layer.clone()));
        }
    };
    push("enabled", sandbox.enabled.as_ref().map(|v| &v.layer));
    push("filesystem", sandbox.filesystem.as_ref().map(|v| &v.layer));
    push(
        "writable-paths",
        sandbox.writable_paths.first().map(|v| &v.layer),
    );
    push(
        "denied-paths",
        sandbox.denied_paths.first().map(|v| &v.layer),
    );
    push("network", sandbox.network.as_ref().map(|v| &v.layer));
    push(
        "allowed-domains",
        sandbox.allowed_domains.first().map(|v| &v.layer),
    );
    push(
        "denied-domains",
        sandbox.denied_domains.first().map(|v| &v.layer),
    );
    push(
        "auto-allow-shell",
        sandbox.auto_allow_shell.as_ref().map(|v| &v.layer),
    );
    fields
}

/// One field rendered in `shape`.
fn plan_field(
    shape: SandboxShape,
    field: &str,
    sandbox: &ResolvedAgentSandbox,
    context: &PlanContext,
) -> Planned {
    match shape {
        SandboxShape::Claude => claude(field, sandbox),
        SandboxShape::Codex => codex(field, sandbox),
        SandboxShape::Gemini => gemini(field, sandbox),
        SandboxShape::Copilot => copilot(field, sandbox, context),
        SandboxShape::CursorCli => cursor(field, sandbox),
        SandboxShape::Antigravity => antigravity(field, sandbox),
        SandboxShape::Grok => grok(field, sandbox),
        SandboxShape::Muse => muse(field, sandbox),
        SandboxShape::Minimax => minimax(field, sandbox),
        SandboxShape::Qwen => qwen(field, sandbox),
    }
}

fn enabled(sandbox: &ResolvedAgentSandbox) -> bool {
    sandbox.enabled.as_ref().is_none_or(|v| v.value)
}

fn filesystem(sandbox: &ResolvedAgentSandbox) -> SandboxFilesystem {
    sandbox
        .filesystem
        .as_ref()
        .map_or(SandboxFilesystem::WorkspaceWrite, |v| v.value)
}

fn network(sandbox: &ResolvedAgentSandbox) -> SandboxNetwork {
    sandbox.network.as_ref().map_or(SandboxNetwork::Off, |v| v.value)
}

fn in_doc(doc: SettingsDoc, what: &str) -> String {
    format!("{what} in {}", doc_label(doc))
}

// ------------------------------------------------------------- Claude Code
fn claude(field: &str, sandbox: &ResolvedAgentSandbox) -> Planned {
    let doc = SettingsDoc::ClaudeSettings;
    match field {
        "enabled" => {
            let on = enabled(sandbox);
            let mut effects = vec![set(doc, "sandbox.enabled", Value::Bool(on))];
            if on {
                // Without it, `dangerouslyDisableSandbox` lets a command out.
                effects.push(set(
                    doc,
                    "sandbox.allowUnsandboxedCommands",
                    Value::Bool(false),
                ));
            }
            ok(
                effects,
                in_doc(
                    doc,
                    &format!("`sandbox.enabled` = {on}, `allowUnsandboxedCommands` = false"),
                ),
            )
        }
        "filesystem" => match filesystem(sandbox) {
            SandboxFilesystem::WorkspaceWrite => {
                holds("Claude Code's sandbox writes the workspace")
            }
            SandboxFilesystem::ReadOnly => lost(
                "Claude Code's sandbox has no read-only mode; only the looser `workspace-write` \
                 exists",
                true,
            ),
            SandboxFilesystem::FullAccess => {
                lost("Claude Code's sandbox has no full-access mode", false)
            }
        },
        "writable-paths" => {
            let paths = values(&sandbox.writable_paths);
            ok(
                append(doc, "sandbox.filesystem.allowWrite", &paths),
                in_doc(
                    doc,
                    &format!("`sandbox.filesystem.allowWrite` gains {paths:?}"),
                ),
            )
        }
        "denied-paths" => {
            let globs = values(&sandbox.denied_paths);
            let mut effects = append(doc, "sandbox.filesystem.denyRead", &globs);
            effects.extend(append(doc, "sandbox.filesystem.denyWrite", &globs));
            ok(
                effects,
                in_doc(
                    doc,
                    &format!("`sandbox.filesystem.denyRead` and `denyWrite` gain {globs:?}"),
                ),
            )
        }
        "network" => match network(sandbox) {
            SandboxNetwork::On => ok(
                vec![set(doc, "sandbox.network.allowedDomains", json!(["*"]))],
                in_doc(doc, "`sandbox.network.allowedDomains` = [\"*\"]"),
            ),
            // `strictAllowlist` makes an unlisted host denied instead of
            // prompted for (2.1.322's settings schema).
            value => {
                let domains = if value == SandboxNetwork::AllowList {
                    values(&sandbox.allowed_domains)
                } else {
                    Vec::new()
                };
                ok(
                    vec![
                        set(doc, "sandbox.network.allowedDomains", json!(domains)),
                        set(doc, "sandbox.network.strictAllowlist", Value::Bool(true)),
                    ],
                    in_doc(
                        doc,
                        &format!(
                            "`sandbox.network.allowedDomains` = {domains:?}, `strictAllowlist` = true"
                        ),
                    ),
                )
            }
        },
        "allowed-domains" => {
            if network(sandbox) != SandboxNetwork::AllowList {
                return holds("the domains apply only with `network = \"allow-list\"`");
            }
            holds("carried by the `network` line's `sandbox.network.allowedDomains`")
        }
        "denied-domains" => {
            let domains = values(&sandbox.denied_domains);
            ok(
                append(doc, "sandbox.network.deniedDomains", &domains),
                in_doc(
                    doc,
                    &format!("`sandbox.network.deniedDomains` gains {domains:?}"),
                ),
            )
        }
        "auto-allow-shell" => {
            let auto = sandbox.auto_allow_shell.as_ref().is_some_and(|v| v.value);
            ok(
                vec![set(
                    doc,
                    "sandbox.autoAllowBashIfSandboxed",
                    Value::Bool(auto),
                )],
                in_doc(doc, &format!("`sandbox.autoAllowBashIfSandboxed` = {auto}")),
            )
        }
        _ => lost("no such field", false),
    }
}

// ------------------------------------------------------------------- Codex
/// Codex's sandbox mode for the resolved table.
fn codex_mode(sandbox: &ResolvedAgentSandbox) -> &'static str {
    if !enabled(sandbox) {
        return "danger-full-access";
    }
    match filesystem(sandbox) {
        SandboxFilesystem::ReadOnly => "read-only",
        SandboxFilesystem::WorkspaceWrite => "workspace-write",
        SandboxFilesystem::FullAccess => "danger-full-access",
    }
}

/// The `[permissions.agent-harbor]` profile the denied paths and domains
/// go to (Codex 0.167.1: a relative glob must sit under
/// `":workspace_roots"`), named by `default_permissions`.
fn codex_profile(sandbox: &ResolvedAgentSandbox) -> Vec<Effect> {
    let mut filesystem = serde_json::Map::new();
    let mut roots = serde_json::Map::new();
    for glob in values(&sandbox.denied_paths) {
        if glob.starts_with('/') || glob.starts_with("~/") {
            filesystem.insert(glob, json!("deny"));
        } else {
            roots.insert(glob, json!("deny"));
        }
    }
    if !roots.is_empty() {
        filesystem.insert(":workspace_roots".to_string(), Value::Object(roots));
    }
    let mut profile = serde_json::Map::new();
    profile.insert("extends".to_string(), json!(":workspace"));
    if !filesystem.is_empty() {
        profile.insert("filesystem".to_string(), Value::Object(filesystem));
    }
    let domains: serde_json::Map<String, Value> = values(&sandbox.denied_domains)
        .into_iter()
        .map(|host| (host, json!("deny")))
        .collect();
    if !domains.is_empty() {
        profile.insert("network".to_string(), json!({ "domains": domains }));
    }
    let table = json!({ "agent-harbor": Value::Object(profile) });
    vec![
        Effect::Args(vec![
            "-c".to_string(),
            "default_permissions=\"agent-harbor\"".to_string(),
        ]),
        Effect::Args(vec![
            "-c".to_string(),
            format!("permissions={}", toml_inline(&table)),
        ]),
    ]
}

fn codex(field: &str, sandbox: &ResolvedAgentSandbox) -> Planned {
    match field {
        "enabled" | "filesystem" => {
            let mode = codex_mode(sandbox);
            // `enabled` and `filesystem` share the one flag; the second line
            // names it without passing it again.
            if field == "filesystem" && sandbox.enabled.is_some() {
                return holds(format!(
                    "carried by `--sandbox {mode}` on the `enabled` line"
                ));
            }
            ok(
                vec![Effect::Args(vec![
                    "--sandbox".to_string(),
                    mode.to_string(),
                ])],
                format!("`--sandbox {mode}`"),
            )
        }
        "writable-paths" => {
            let paths = values(&sandbox.writable_paths);
            let argument = format!(
                "sandbox_workspace_write.writable_roots={}",
                toml_inline(&json!(paths))
            );
            ok(
                vec![Effect::Args(vec!["-c".to_string(), argument.clone()])],
                format!("`-c {argument}`"),
            )
        }
        "network" => {
            let (access, loss) = match network(sandbox) {
                SandboxNetwork::On => (true, None),
                SandboxNetwork::Off => (false, None),
                SandboxNetwork::AllowList => (
                    false,
                    Some(
                        "network allow-list → off: whether a `[permissions]` domain table denies \
                         unlisted hosts was not established"
                            .to_string(),
                    ),
                ),
            };
            let argument = format!("sandbox_workspace_write.network_access={access}");
            Ok(FieldPlan {
                effects: vec![Effect::Args(vec!["-c".to_string(), argument.clone()])],
                native: format!("`-c {argument}`"),
                loss,
                carried_by: None,
            })
        }
        "allowed-domains" => lost(
            "the domains have no form while the network is delivered as off",
            false,
        ),
        "denied-paths" => ok(
            codex_profile(sandbox),
            "a `[permissions.agent-harbor]` profile (`-c default_permissions=\"agent-harbor\"`, \
             `-c permissions={…}`) with each path `deny`",
        ),
        "denied-domains" => {
            if !sandbox.denied_paths.is_empty() {
                return holds(
                    "carried by the `denied-paths` line's `[permissions.agent-harbor]` profile",
                );
            }
            ok(
                codex_profile(sandbox),
                "a `[permissions.agent-harbor]` profile with each domain `deny`",
            )
        }
        _ => lost("Codex has no form for it", narrows(sandbox, field)),
    }
}

// -------------------------------------------------------------- Gemini CLI
fn gemini(field: &str, sandbox: &ResolvedAgentSandbox) -> Planned {
    let doc = SettingsDoc::GeminiSystemSettings;
    match field {
        "enabled" => {
            let on = enabled(sandbox);
            ok(
                vec![set(doc, "tools.sandbox", Value::Bool(on))],
                in_doc(doc, &format!("`tools.sandbox` = {on}")),
            )
        }
        "writable-paths" => {
            let paths = values(&sandbox.writable_paths);
            ok(
                append(doc, "tools.sandboxAllowedPaths", &paths),
                in_doc(doc, &format!("`tools.sandboxAllowedPaths` gains {paths:?}")),
            )
        }
        "network" => {
            let (access, loss) = match network(sandbox) {
                SandboxNetwork::On => (true, None),
                SandboxNetwork::Off => (false, None),
                SandboxNetwork::AllowList => (false, Some("network allow-list → off".to_string())),
            };
            Ok(FieldPlan {
                effects: vec![set(doc, "tools.sandboxNetworkAccess", Value::Bool(access))],
                native: in_doc(doc, &format!("`tools.sandboxNetworkAccess` = {access}")),
                loss,
                carried_by: None,
            })
        }
        _ => lost("Gemini CLI has no form for it", narrows(sandbox, field)),
    }
}

// ------------------------------------------------------------- Copilot CLI
fn copilot(field: &str, sandbox: &ResolvedAgentSandbox, context: &PlanContext) -> Planned {
    let doc = SettingsDoc::CopilotSettings;
    let policy = "sandbox.userPolicy";
    match field {
        "enabled" => {
            let on = enabled(sandbox);
            ok(
                vec![set(doc, "sandbox.enabled", Value::Bool(on))],
                in_doc(doc, &format!("`sandbox.enabled` = {on}")),
            )
        }
        "filesystem" => match filesystem(sandbox) {
            SandboxFilesystem::WorkspaceWrite => {
                holds("Copilot CLI's sandbox writes the workspace")
            }
            SandboxFilesystem::ReadOnly => {
                let workspace = context.workspace.display().to_string();
                ok(
                    append(
                        doc,
                        &format!("{policy}.filesystem.readonlyPaths"),
                        std::slice::from_ref(&workspace),
                    ),
                    in_doc(
                        doc,
                        &format!("`{policy}.filesystem.readonlyPaths` gains {workspace:?}"),
                    ),
                )
            }
            SandboxFilesystem::FullAccess => {
                lost("Copilot CLI's sandbox has no full-access mode", false)
            }
        },
        "writable-paths" => {
            let paths = values(&sandbox.writable_paths);
            ok(
                append(doc, &format!("{policy}.filesystem.readwritePaths"), &paths),
                in_doc(
                    doc,
                    &format!("`{policy}.filesystem.readwritePaths` gains {paths:?}"),
                ),
            )
        }
        "denied-paths" => {
            let paths = values(&sandbox.denied_paths);
            ok(
                append(doc, &format!("{policy}.filesystem.deniedPaths"), &paths),
                in_doc(
                    doc,
                    &format!("`{policy}.filesystem.deniedPaths` gains {paths:?}"),
                ),
            )
        }
        "network" => {
            let outbound = network(sandbox) == SandboxNetwork::On;
            let mut effects = vec![set(
                doc,
                &format!("{policy}.network.allowOutbound"),
                Value::Bool(outbound),
            )];
            let mut native = format!("`{policy}.network.allowOutbound` = {outbound}");
            if network(sandbox) == SandboxNetwork::AllowList {
                let hosts = values(&sandbox.allowed_domains);
                effects.extend(append(
                    doc,
                    &format!("{policy}.network.allowedHosts"),
                    &hosts,
                ));
                native.push_str(&format!(", `allowedHosts` gains {hosts:?}"));
            }
            ok(effects, in_doc(doc, &native))
        }
        "allowed-domains" => carried(
            Some("network"),
            "carried by the `network` line's `allowedHosts`",
        ),
        "denied-domains" => {
            let hosts = values(&sandbox.denied_domains);
            ok(
                append(doc, &format!("{policy}.network.blockedHosts"), &hosts),
                in_doc(
                    doc,
                    &format!("`{policy}.network.blockedHosts` gains {hosts:?}"),
                ),
            )
        }
        _ => lost("Copilot CLI has no form for it", narrows(sandbox, field)),
    }
}

// -------------------------------------------------------------- Cursor CLI
fn cursor(field: &str, sandbox: &ResolvedAgentSandbox) -> Planned {
    let doc = SettingsDoc::CursorSandbox;
    match field {
        "enabled" => {
            let mode = if enabled(sandbox) {
                "enabled"
            } else {
                "disabled"
            };
            ok(
                vec![Effect::Args(vec![
                    "--sandbox".to_string(),
                    mode.to_string(),
                ])],
                format!("`--sandbox {mode}`"),
            )
        }
        "filesystem" => {
            let kind = match filesystem(sandbox) {
                SandboxFilesystem::ReadOnly => "workspace_readonly",
                SandboxFilesystem::WorkspaceWrite => "workspace_readwrite",
                SandboxFilesystem::FullAccess => "insecure_none",
            };
            ok(
                vec![set(doc, "type", Value::String(kind.to_string()))],
                in_doc(doc, &format!("`type` = {kind:?}")),
            )
        }
        "writable-paths" => {
            let paths = values(&sandbox.writable_paths);
            ok(
                append(doc, "additionalReadwritePaths", &paths),
                in_doc(doc, &format!("`additionalReadwritePaths` gains {paths:?}")),
            )
        }
        "denied-domains" => {
            let hosts = values(&sandbox.denied_domains);
            ok(
                append(doc, "networkPolicy.deny", &hosts),
                in_doc(doc, &format!("`networkPolicy.deny` gains {hosts:?}")),
            )
        }
        _ => lost("Cursor CLI has no form for it", narrows(sandbox, field)),
    }
}

// --------------------------------------------------------- Antigravity CLI
fn antigravity(field: &str, sandbox: &ResolvedAgentSandbox) -> Planned {
    match field {
        // One argument, so the launcher's own `--sandbox=false` is replaced
        // rather than repeated (`antigravity.rs`).
        "enabled" => {
            let argument = format!("--sandbox={}", enabled(sandbox));
            ok(
                vec![Effect::Args(vec![argument.clone()])],
                format!("`{argument}`"),
            )
        }
        "auto-allow-shell" => {
            let doc = SettingsDoc::AgySettings;
            let mode = if sandbox.auto_allow_shell.as_ref().is_some_and(|v| v.value) {
                "proceed-in-sandbox"
            } else {
                "request-review"
            };
            ok(
                vec![set(doc, "toolPermission", Value::String(mode.to_string()))],
                in_doc(doc, &format!("`toolPermission` = {mode:?}")),
            )
        }
        _ => lost(
            "Antigravity CLI has no form for it",
            narrows(sandbox, field),
        ),
    }
}

// -------------------------------------------------------------- Grok Build
/// Grok's built-in profile for the resolved table.
fn grok_base(sandbox: &ResolvedAgentSandbox) -> &'static str {
    if !enabled(sandbox) {
        return "off";
    }
    match filesystem(sandbox) {
        SandboxFilesystem::ReadOnly => "read-only",
        SandboxFilesystem::WorkspaceWrite => "workspace",
        SandboxFilesystem::FullAccess => "off",
    }
}

/// Whether the table needs a generated profile (paths or a restricted
/// network beyond a built-in profile).
fn grok_needs_profile(sandbox: &ResolvedAgentSandbox) -> bool {
    grok_base(sandbox) != "off"
        && (!sandbox.writable_paths.is_empty()
            || !sandbox.denied_paths.is_empty()
            || network(sandbox) != SandboxNetwork::On)
}

/// The generated `sandbox.toml`: one profile extending the built-in one,
/// with the paths and the network restriction (Grok's `18-sandbox.md`).
fn grok_profile_file(sandbox: &ResolvedAgentSandbox) -> Effect {
    let mut profile = toml::map::Map::new();
    profile.insert(
        "extends".into(),
        toml::Value::String(grok_base(sandbox).into()),
    );
    // Literal directories only: Grok skips a glob in `read_write`.
    let writable: Vec<toml::Value> = values(&sandbox.writable_paths)
        .into_iter()
        .filter(|path| !path.contains(['*', '?', '[']))
        .map(toml::Value::String)
        .collect();
    if !writable.is_empty() {
        profile.insert("read_write".into(), toml::Value::Array(writable));
    }
    let denied: Vec<toml::Value> =
        values(&sandbox.denied_paths).into_iter().map(toml::Value::String).collect();
    if !denied.is_empty() {
        profile.insert("deny".into(), toml::Value::Array(denied));
    }
    if network(sandbox) != SandboxNetwork::On {
        profile.insert("restrict_network".into(), toml::Value::Boolean(true));
    }
    let mut profiles = toml::map::Map::new();
    profiles.insert(GROK_PROFILE.into(), toml::Value::Table(profile));
    let mut root = toml::map::Map::new();
    root.insert("profiles".into(), toml::Value::Table(profiles));
    let text = format!(
        "# Agent Harbor agent-config agent-sandbox for this session\n{}",
        toml::to_string(&toml::Value::Table(root)).unwrap_or_default()
    );
    Effect::File {
        sites: GROK_SANDBOX_SITES,
        relative: PathBuf::from("sandbox.toml"),
        contents: text.into_bytes(),
    }
}

/// The generated profile's name.
const GROK_PROFILE: &str = "agent-harbor";

/// `$GROK_HOME/sandbox.toml`: the launcher's `GROK_HOME` is the managed
/// home's `.grok` (rule 2; never the user's own).
const GROK_SANDBOX_SITES: NativeSites = NativeSites {
    launch: None,
    home: Some(".grok"),
    workspace: None,
};

fn grok(field: &str, sandbox: &ResolvedAgentSandbox) -> Planned {
    let doc = SettingsDoc::GrokConfig;
    let profile_owner = if !sandbox.writable_paths.is_empty() {
        "writable-paths"
    } else if !sandbox.denied_paths.is_empty() {
        "denied-paths"
    } else {
        "network"
    };
    // The line that writes `[sandbox] profile` (none: Grok's default).
    let profile_line = if sandbox.enabled.is_some() {
        Some("enabled")
    } else if sandbox.filesystem.is_some() {
        Some("filesystem")
    } else {
        None
    };
    match field {
        "enabled" | "filesystem" => {
            if field == "filesystem" && sandbox.enabled.is_some() {
                return carried(
                    Some("enabled"),
                    "carried by the `enabled` line's `[sandbox] profile`",
                );
            }
            let profile = if grok_needs_profile(sandbox) {
                GROK_PROFILE
            } else {
                grok_base(sandbox)
            };
            ok(
                vec![set(
                    doc,
                    "sandbox.profile",
                    Value::String(profile.to_string()),
                )],
                in_doc(doc, &format!("`[sandbox] profile` = {profile:?}")),
            )
        }
        "writable-paths" | "denied-paths" | "network" => {
            if grok_base(sandbox) == "off" {
                return if narrows(sandbox, field) {
                    lost(
                        "the sandbox is off, so the profile's restriction has no effect",
                        true,
                    )
                } else {
                    carried(profile_line, "the sandbox is off")
                };
            }
            if !grok_needs_profile(sandbox) {
                return carried(profile_line, "Grok's built-in profile");
            }
            let mut effects = Vec::new();
            if field == profile_owner {
                effects.push(grok_profile_file(sandbox));
                // A profile set here, not only on the `enabled` line, so a
                // table that sets no `enabled` still selects it.
                if sandbox.enabled.is_none() && sandbox.filesystem.is_none() {
                    effects.push(set(
                        doc,
                        "sandbox.profile",
                        Value::String(GROK_PROFILE.into()),
                    ));
                }
            }
            let what = match field {
                "writable-paths" => "`read_write`",
                "denied-paths" => "`deny`",
                _ => "`restrict_network = true`",
            };
            let globs: Vec<String> = values(&sandbox.writable_paths)
                .into_iter()
                .filter(|path| path.contains(['*', '?', '[']))
                .collect();
            let loss = match field {
                "writable-paths" if !globs.is_empty() => Some(format!(
                    "`read_write` takes literal directories only: the globs {} are skipped",
                    globs.join(", ")
                )),
                "denied-paths" => Some(
                    "on Linux a glob covers the files present at launch (bubblewrap)".to_string(),
                ),
                "network" if network(sandbox) == SandboxNetwork::AllowList => Some(
                    "network allow-list → restricted (no domain list); `restrict_network` blocks \
                     child processes on Linux only"
                        .to_string(),
                ),
                "network" => Some(
                    "`restrict_network` blocks child processes on Linux only (a no-op on macOS)"
                        .to_string(),
                ),
                _ => None,
            };
            Ok(FieldPlan {
                effects,
                native: format!(
                    "{what} in the `[profiles.{GROK_PROFILE}]` profile of the managed home's \
                     $GROK_HOME/sandbox.toml"
                ),
                loss,
                carried_by: (field != profile_owner).then_some(profile_owner),
            })
        }
        "auto-allow-shell" => {
            let auto = sandbox.auto_allow_shell.as_ref().is_some_and(|v| v.value);
            ok(
                vec![set(doc, "sandbox.auto_allow_bash", Value::Bool(auto))],
                in_doc(doc, &format!("`[sandbox] auto_allow_bash` = {auto}")),
            )
        }
        _ => lost("Grok Build has no form for it", narrows(sandbox, field)),
    }
}

// -------------------------------------------------------------------- Muse
fn muse(field: &str, sandbox: &ResolvedAgentSandbox) -> Planned {
    match field {
        "enabled" => {
            if !enabled(sandbox) {
                return ok(
                    vec![Effect::Args(vec!["--disable-sandbox".to_string()])],
                    "`--disable-sandbox`",
                );
            }
            if sandbox.network.is_some() {
                return holds("on (the `network` line's `--sandbox-network` keeps it on)");
            }
            // An explicit network mode keeps the launcher from passing its
            // own `--disable-sandbox` (`muse.rs`); `off` is the default.
            ok(
                vec![Effect::Args(vec![
                    "--sandbox-network".to_string(),
                    "restricted".to_string(),
                ])],
                "the sandbox on, `--sandbox-network restricted`",
            )
        }
        "filesystem" => match filesystem(sandbox) {
            SandboxFilesystem::ReadOnly => ok(
                vec![Effect::Args(vec![
                    "--permission-profile".to_string(),
                    ":read-only".to_string(),
                ])],
                "`--permission-profile :read-only`",
            ),
            SandboxFilesystem::WorkspaceWrite => holds("Muse's sandbox writes the workspace"),
            SandboxFilesystem::FullAccess => lost("Muse's sandbox has no full-access mode", false),
        },
        "network" => {
            if !enabled(sandbox) {
                return holds("the sandbox is off");
            }
            let (mode, loss) = match network(sandbox) {
                SandboxNetwork::On => ("enabled", None),
                SandboxNetwork::Off => ("restricted", None),
                SandboxNetwork::AllowList => (
                    "restricted",
                    Some("network allow-list → restricted".to_string()),
                ),
            };
            Ok(FieldPlan {
                effects: vec![Effect::Args(vec![
                    "--sandbox-network".to_string(),
                    mode.to_string(),
                ])],
                native: format!("`--sandbox-network {mode}`"),
                loss,
                carried_by: None,
            })
        }
        _ => lost("Muse has no form for it", narrows(sandbox, field)),
    }
}

// ------------------------------------------------------------ MiniMax Code
fn minimax(field: &str, sandbox: &ResolvedAgentSandbox) -> Planned {
    let doc = SettingsDoc::MinimaxSettings;
    let effects = match field {
        "enabled" => vec![set(doc, "sandbox.enabled", Value::Bool(enabled(sandbox)))],
        "filesystem" => {
            let mode = match filesystem(sandbox) {
                SandboxFilesystem::ReadOnly => "read_only",
                SandboxFilesystem::WorkspaceWrite => "workspace_write",
                SandboxFilesystem::FullAccess => "full_access",
            };
            vec![set(
                doc,
                "sandbox.filesystem.policy.mode",
                Value::String(mode.into()),
            )]
        }
        "denied-paths" => {
            let globs = values(&sandbox.denied_paths);
            let mut effects = append(doc, "sandbox.filesystem.denyRead", &globs);
            effects.extend(append(doc, "sandbox.filesystem.denyWrite", &globs));
            effects
        }
        "network" => {
            let mode = if network(sandbox) == SandboxNetwork::On {
                "allow_all"
            } else {
                "deny"
            };
            let effects = vec![set(
                doc,
                "sandbox.network.policy.mode",
                Value::String(mode.into()),
            )];
            if network(sandbox) == SandboxNetwork::AllowList {
                return Ok(FieldPlan {
                    effects,
                    native: in_doc(doc, "`sandbox.network.policy.mode` = \"deny\""),
                    loss: Some("network allow-list → deny".to_string()),
                    carried_by: None,
                });
            }
            effects
        }
        "denied-domains" => append(
            doc,
            "sandbox.network.deniedDomains",
            &values(&sandbox.denied_domains),
        ),
        _ => return lost("MiniMax Code has no form for it", narrows(sandbox, field)),
    };
    ok(effects, in_doc(doc, &format!("`sandbox` ({field})")))
}

// --------------------------------------------------------------- Qwen Code
fn qwen(field: &str, sandbox: &ResolvedAgentSandbox) -> Planned {
    let doc = SettingsDoc::QwenSettings;
    match field {
        "enabled" => {
            let on = enabled(sandbox);
            ok(
                vec![set(doc, "tools.sandbox", Value::Bool(on))],
                in_doc(doc, &format!("`tools.sandbox` = {on}")),
            )
        }
        "filesystem" => match filesystem(sandbox) {
            SandboxFilesystem::FullAccess => {
                lost("Qwen Code's sandbox has no full-access mode", false)
            }
            value => {
                let mode = fs_id(value);
                ok(
                    vec![set(
                        doc,
                        "tools.executionSandbox.filesystem",
                        Value::String(mode.into()),
                    )],
                    in_doc(
                        doc,
                        &format!("`tools.executionSandbox.filesystem` = {mode:?}"),
                    ),
                )
            }
        },
        "network" => {
            let (mode, loss) = match network(sandbox) {
                SandboxNetwork::On => ("open", None),
                SandboxNetwork::Off => ("closed", None),
                SandboxNetwork::AllowList => {
                    ("closed", Some("network allow-list → off".to_string()))
                }
            };
            Ok(FieldPlan {
                effects: vec![set(
                    doc,
                    "tools.executionSandbox.network",
                    Value::String(mode.into()),
                )],
                native: in_doc(doc, &format!("`tools.executionSandbox.network` = {mode:?}")),
                loss,
                carried_by: None,
            })
        }
        _ => lost("Qwen Code has no form for it", narrows(sandbox, field)),
    }
}
