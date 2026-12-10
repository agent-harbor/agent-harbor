// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **tools and shell** keys SAC-M11 promoted
//! (`specs/Shared-Agent-Configuration/Session-Settings.md` § Tools and
//! shell): `disabled-tools`, `subagent-delegation`, `web-search`,
//! `web-fetch`, `shell`, `shell-timeout-secs`, `tool-environment`,
//! `additional-directories` and `dangerous-command-guard`.
//!
//! `shell`, `tool-environment`, `additional-directories` and
//! `dangerous-command-guard` are security-critical: the resolver has already
//! withheld a repository or workspace layer's value that is not consented
//! (README § Security), so what reaches this module is in effect. Support and
//! form come only from the configuration facet (`config_facet::promoted`).

use ah_config_types::agent_config::validate::{NeutralTool, parse_neutral_tool};
use ah_config_types::agent_config::{AgentConfigResolution, Sourced, ToolEnvInherit};
use ah_scenario_format::agent_question::config_facet::promoted::{
    ADDITIONAL_DIRECTORIES, DANGEROUS_COMMAND_GUARD, DISABLED_TOOLS, PromotedForm, SHELL,
    SHELL_TIMEOUT_SECS, SUBAGENT_DELEGATION, TOOL_ENVIRONMENT, WEB_FETCH, WEB_SEARCH,
};
use serde_json::Value;

use super::promoted_forms::{
    Number, PlanContext, native_tool_name, plan_bool, plan_list, plan_number, promoted_form,
    removal_effects, removes_by_deny_rule, render_list,
};
use super::report::ReportResult;
use super::session_settings::{Facets, Outputs, facet_loss, literal_value, render_write};
use super::tools;

/// Plan every tools-and-shell key the resolution sets.
pub(super) fn plan(
    resolution: &AgentConfigResolution,
    facets: &Facets<'_>,
    context: &PlanContext,
    out: &mut Outputs,
) {
    // Removals that fall back to a bare `deny` rule are the permission
    // emitter's lines (`promoted_forms::deny_fallbacks`).
    let by_deny_rule = removes_by_deny_rule(facets.target);
    if let Some(tools) = &resolution.disabled_tools.as_ref().filter(|_| !by_deny_rule) {
        for tool in &tools.value {
            plan_disabled_tool(facets, tool, &tools.layer, out);
        }
    }
    for (facet_key, name, value) in [
        (
            SUBAGENT_DELEGATION,
            "subagent-delegation",
            &resolution.subagent_delegation,
        ),
        (WEB_SEARCH, "web-search", &resolution.web_search),
        (WEB_FETCH, "web-fetch", &resolution.web_fetch),
    ] {
        if let Some(value) = value {
            let tool_switch = matches!(
                facets.get(facet_key).native_form,
                Some(
                    ah_scenario_format::agent_question::config_facet::NativeForm::Promoted(
                        PromotedForm::ToolSwitch(_)
                    )
                )
            );
            if by_deny_rule && tool_switch && !value.value {
                continue;
            }
            plan_bool(facets, facet_key, name, value, out);
        }
    }
    if let Some(shell) = &resolution.shell {
        plan_shell(facets, shell, out);
    }
    if let Some(value) = &resolution.shell_timeout_secs {
        plan_number(
            facets,
            context,
            SHELL_TIMEOUT_SECS,
            "shell-timeout-secs",
            Number::Whole(u64::from(value.value)),
            &value.layer,
            out,
        );
    }
    plan_tool_environment(resolution, facets, out);
    for path in &resolution.additional_directories {
        let expanded = expand_home(&path.value);
        plan_list(
            facets,
            ADDITIONAL_DIRECTORIES,
            "additional-directories",
            std::slice::from_ref(&expanded),
            &path.layer,
            out,
        );
        if let Some(planned) = out.planned.last_mut() {
            planned.line.name = format!("additional-directories {}", path.value);
        }
    }
    if let Some(value) = &resolution.dangerous_command_guard {
        plan_bool(
            facets,
            DANGEROUS_COMMAND_GUARD,
            "dangerous-command-guard",
            value,
            out,
        );
    }
}

/// A `~/`-relative path made absolute against the invoking user's home, as
/// configuration file references are (`specs/Configuration.md` § "File
/// references and virtual files"); any other path as written.
fn expand_home(path: &str) -> String {
    match (path.strip_prefix("~/"), dirs::home_dir()) {
        (Some(rest), Some(home)) => home.join(rest).display().to_string(),
        _ => path.to_string(),
    }
}

/// One `disabled-tools` entry: removed through the agent's removal form.
fn plan_disabled_tool(
    facets: &Facets<'_>,
    tool: &str,
    layer: &ah_config_types::agent_config::LayerRef,
    out: &mut Outputs,
) {
    let key = "agent-config.disabled-tools".to_string();
    let name = format!("disabled-tools {tool}");
    let facet = facets.get(DISABLED_TOOLS);
    let (target, style, prefix) = match promoted_form(&facet) {
        Ok(PromotedForm::RemoveTools {
            target,
            style,
            prefix,
        }) => (target, style, prefix),
        Ok(_) => {
            return out.refuse(
                key,
                name,
                layer,
                ReportResult::Unsupported,
                "unverified: the capability record's form is not a tool removal".to_string(),
            );
        }
        Err((result, reason)) => return out.refuse(key, name, layer, result, reason),
    };
    let native = match parse_neutral_tool(tool) {
        Ok(NeutralTool::Builtin(builtin)) => native_tool_name(facets.agent(), builtin, style)
            .map(|native| native.map(str::to_string))
            .map_err(str::to_string),
        Ok(NeutralTool::Mcp { server, tool }) => {
            tools::native_mcp_tool(facets.agent(), &server, tool.as_deref())
                .map(Some)
                .map_err(str::to_string)
        }
        Err(problem) => Err(problem),
    };
    match native {
        Ok(Some(native)) => {
            let (effects, text) = removal_effects(target, style, prefix, &native);
            out.deliver(
                key,
                name,
                layer,
                facet_loss(&facet).map(str::to_string),
                text,
                effects,
            );
        }
        Ok(None) => out.deliver(
            key,
            name,
            layer,
            None,
            "holds with no setting: the agent has no such tool".to_string(),
            Vec::new(),
        ),
        Err(reason) => out.refuse(
            key,
            name,
            layer,
            ReportResult::Unsupported,
            format!("the tool cannot be removed: {reason}"),
        ),
    }
}

/// `shell`: the program, where the agent takes it; an agent that takes only
/// some shells (Claude Code: bash and zsh) refuses another.
fn plan_shell(facets: &Facets<'_>, shell: &Sourced<String>, out: &mut Outputs) {
    let key = "agent-config.shell".to_string();
    let name = "shell".to_string();
    let facet = facets.get(SHELL);
    match promoted_form(&facet) {
        Ok(PromotedForm::ShellPath { target, families }) => {
            let program = std::path::Path::new(&shell.value)
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            if !families.is_empty() && !families.iter().any(|family| program.contains(family)) {
                return out.refuse(
                    key,
                    name,
                    &shell.layer,
                    ReportResult::Unsupported,
                    format!(
                        "the agent's shell tool takes {} only, not `{program}`",
                        families.join(" or ")
                    ),
                );
            }
            let (effect, text) = render_write(target, &Value::String(shell.value.clone()));
            out.deliver(
                key,
                name,
                &shell.layer,
                None,
                text,
                effect.into_iter().collect(),
            );
        }
        Ok(_) => out.refuse(
            key,
            name,
            &shell.layer,
            ReportResult::Unsupported,
            "unverified: the capability record's form is not a shell".to_string(),
        ),
        Err((result, reason)) => out.refuse(key, name, &shell.layer, result, reason),
    }
}

fn inherit_id(inherit: ToolEnvInherit) -> &'static str {
    match inherit {
        ToolEnvInherit::All => "all",
        ToolEnvInherit::Core => "core",
        ToolEnvInherit::None => "none",
    }
}

/// `tool-environment.inherit` and `.exclude`, each its own line.
fn plan_tool_environment(
    resolution: &AgentConfigResolution,
    facets: &Facets<'_>,
    out: &mut Outputs,
) {
    let environment = &resolution.tool_environment;
    if environment.inherit.is_none() && environment.exclude.is_none() {
        return;
    }
    let facet = facets.get(TOOL_ENVIRONMENT);
    let form = match promoted_form(&facet) {
        Ok(PromotedForm::ToolEnvironment {
            inherit,
            exclude,
            style,
            exact_names,
            enable,
        }) => Ok((inherit, exclude, style, exact_names, enable)),
        Ok(_) => Err((
            ReportResult::Unsupported,
            "unverified: the capability record's form is not a tool environment".to_string(),
        )),
        Err(refusal) => Err(refusal),
    };
    if let Some(inherit) = &environment.inherit {
        let key = "agent-config.tool-environment.inherit".to_string();
        let name = "tool-environment.inherit".to_string();
        match &form {
            Ok((Some(target), ..)) => {
                let (effect, text) = render_write(
                    *target,
                    &Value::String(inherit_id(inherit.value).to_string()),
                );
                out.deliver(
                    key,
                    name,
                    &inherit.layer,
                    None,
                    text,
                    effect.into_iter().collect(),
                );
            }
            Ok((None, ..)) => out.refuse(
                key,
                name,
                &inherit.layer,
                ReportResult::Unsupported,
                facet_loss(&facet).unwrap_or("the agent has no form for `inherit`").to_string(),
            ),
            Err((result, reason)) => out.refuse(key, name, &inherit.layer, *result, reason.clone()),
        }
    }
    if let Some(exclude) = &environment.exclude {
        let key = "agent-config.tool-environment.exclude".to_string();
        let name = "tool-environment.exclude".to_string();
        match &form {
            Ok((_, target, style, exact_names, enable)) => {
                let (kept, globs): (Vec<String>, Vec<String>) = exclude
                    .value
                    .iter()
                    .cloned()
                    .partition(|name| !*exact_names || !name.contains(['*', '?']));
                if kept.is_empty() {
                    return out.refuse(
                        key,
                        name,
                        &exclude.layer,
                        ReportResult::Unsupported,
                        "the agent matches exact variable names only, and every entry is a glob"
                            .to_string(),
                    );
                }
                let (mut effects, mut text) = render_list(*target, *style, &kept);
                for write in enable.iter() {
                    let value = literal_value(write.value);
                    let (effect, enabled) = render_write(write.target, &value);
                    effects.extend(effect);
                    text = format!("{enabled}, {text}");
                }
                let mut losses: Vec<String> = Vec::new();
                if let Some(loss) = facet_loss(&facet) {
                    losses.push(loss.to_string());
                }
                if !globs.is_empty() {
                    losses.push(format!("the globs {} have no form", globs.join(", ")));
                }
                let loss = (!losses.is_empty()).then(|| losses.join("; "));
                out.deliver(key, name, &exclude.layer, loss, text, effects);
            }
            Err((result, reason)) => out.refuse(key, name, &exclude.layer, *result, reason.clone()),
        }
    }
}
