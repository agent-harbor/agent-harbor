// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The renderers the SAC-M11 emitters share
//! (`specs/Shared-Agent-Configuration/Session-Settings.md` § Session
//! behaviour, § Tools and shell, § Terminal presentation; `Agent-Sandbox.md`;
//! `LSP.md`): a number and its conversion, a string, a list, a tool removal,
//! a key table. Each reads the facet's form
//! (`ah_scenario_format::agent_question::config_facet::promoted`) and plans
//! into the session settings' shared outputs
//! ([`super::session_settings`]), so every settings document, session file
//! and flag is delivered once, by the same delivery rules.

use std::path::PathBuf;

use ah_config_types::agent_config::{AgentConfigResolution, LayerRef, Sourced};
use ah_scenario_format::agent_question::config_facet::promoted::{
    ListStyle, NumberForm, PromotedForm, ToolRef, model_context_window,
};
use ah_scenario_format::agent_question::config_facet::session_settings::Target;
use ah_scenario_format::agent_question::config_facet::{ConfigFacet, ConfigSupport, NativeForm};
use serde_json::Value;

use super::delivery::{AgentHome, DeliveryPlanner};
use super::report::ReportResult;
use super::session_settings::{
    Effect, Facets, Outputs, doc_label, facet_loss, key_path, plan_switch, render_write,
};
use super::{TargetAgent, applies_to, tools};

/// What the promoted emitters need of the launch beyond the facet.
#[derive(Clone, Debug)]
pub struct PlanContext {
    /// The model the agent runs: the launch's own, else the configured
    /// `agents.<agent>.model` (Session-Settings.md § Model and reasoning
    /// effort). The compaction conversions read its context window.
    pub model: Option<String>,
    /// The agent's home for this launch.
    pub home: AgentHome,
    /// The workspace (rule 3's project root).
    pub workspace: PathBuf,
}

impl PlanContext {
    /// The context of a launch of `target` planned by `delivery`.
    pub fn new(
        resolution: &AgentConfigResolution,
        target: &TargetAgent,
        delivery: &DeliveryPlanner<'_>,
    ) -> Self {
        let configured = resolution.agents.iter().find_map(|(agent, settings)| {
            applies_to(Some(std::slice::from_ref(agent)), target.agent)
                .then(|| settings.model.as_ref().map(|model| model.value.clone()))
                .flatten()
        });
        Self {
            model: delivery.launch_model().map(str::to_string).or(configured),
            home: delivery.context().home.clone(),
            workspace: delivery.context().workspace.clone(),
        }
    }
}

/// The promoted form of a delivering facet, or the line's refusal.
pub(super) fn promoted_form(facet: &ConfigFacet) -> Result<PromotedForm, (ReportResult, String)> {
    match facet.support {
        ConfigSupport::Unsupported(reason) => Err((ReportResult::Unsupported, reason.to_string())),
        ConfigSupport::Unverified(reason) => {
            Err((ReportResult::Unsupported, format!("unverified: {reason}")))
        }
        ConfigSupport::Supported | ConfigSupport::Partial(_) => match facet.native_form {
            Some(NativeForm::Promoted(form)) => Ok(form),
            _ => Err((
                ReportResult::Unsupported,
                "unverified: the capability record names no form for this key".to_string(),
            )),
        },
    }
}

/// A numeric value of a promoted key.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Number {
    /// A whole number (`max-turns`, `context-window`, days, seconds).
    Whole(u64),
    /// A share of the context window (`compaction.threshold`).
    Share(f64),
}

/// `value` converted by `convert` for an agent whose launch model has the
/// context window `window` (tokens, and whether it is the agent's assumed
/// default): the native value, and a note on the conversion for the
/// report, or why the value has no form.
pub fn convert_number(
    convert: NumberForm,
    value: Number,
    window: Option<(u64, bool)>,
) -> Result<(Value, Option<String>), String> {
    let whole = |value: Number| match value {
        Number::Whole(whole) => Ok(whole),
        Number::Share(_) => Err("the agent's form takes a whole number".to_string()),
    };
    let share = |value: Number| match value {
        Number::Share(share) => Ok(share),
        Number::Whole(_) => Err("the agent's form takes a share of the context window".to_string()),
    };
    let window_of = |window: Option<(u64, bool)>| {
        window.ok_or_else(|| {
            "the agent takes it as tokens of the launch model's context window, and that \
             window is not recorded for this launch's model"
                .to_string()
        })
    };
    let assumed = |(tokens, assumed): (u64, bool)| {
        if assumed {
            format!(
                "of the {tokens}-token window the agent assumes when its model's own is not \
                 recorded (a model with a larger window compacts earlier)"
            )
        } else {
            format!("of the launch model's {tokens}-token window")
        }
    };
    Ok(match convert {
        NumberForm::Integer => (Value::from(whole(value)?), None),
        NumberForm::Fraction => (Value::from(share(value)?), None),
        NumberForm::OpenFraction => {
            let share = share(value)?;
            if share >= 1.0 {
                return Err(
                    "the agent takes a share strictly below 1; 1 turns automatic compaction off"
                        .to_string(),
                );
            }
            (Value::from(share), None)
        }
        NumberForm::Percent => {
            let percent = (share(value)? * 100.0).round() as u64;
            (Value::from(percent), Some(format!("{percent} percent")))
        }
        NumberForm::Millis => {
            let millis = whole(value)?.saturating_mul(1000);
            (Value::from(millis), Some(format!("{millis} ms")))
        }
        NumberForm::DaysSuffix => (Value::String(format!("{}d", whole(value)?)), None),
        NumberForm::DurationSecs => (Value::String(format!("{}s", whole(value)?)), None),
        NumberForm::WindowTokens { min, max } => {
            let window = window_of(window)?;
            let tokens = (share(value)? * window.0 as f64).round() as u64;
            if tokens < min || tokens > max {
                return Err(format!(
                    "{tokens} tokens ({}) is outside the {min}–{max} the agent keeps; it would \
                     drop the value",
                    assumed(window)
                ));
            }
            (
                Value::from(tokens),
                Some(format!("{tokens} tokens {}", assumed(window))),
            )
        }
        NumberForm::ReservedTokens => {
            let window = window_of(window)?;
            let tokens = ((1.0 - share(value)?) * window.0 as f64).round() as u64;
            (
                Value::from(tokens),
                Some(format!("{tokens} tokens left free {}", assumed(window))),
            )
        }
    })
}

/// Plan one numeric key (`facet_key`, reported as `name`).
pub(super) fn plan_number(
    facets: &Facets<'_>,
    context: &PlanContext,
    facet_key: &str,
    name: &str,
    value: Number,
    layer: &LayerRef,
    out: &mut Outputs,
) {
    let key = format!("agent-config.{name}");
    let facet = facets.get(facet_key);
    let form = match promoted_form(&facet) {
        Ok(form) => form,
        Err((result, reason)) => return out.refuse(key, name.to_string(), layer, result, reason),
    };
    let PromotedForm::Number { target, convert } = form else {
        return out.refuse(
            key,
            name.to_string(),
            layer,
            ReportResult::Unsupported,
            "unverified: the capability record's form is not a number".to_string(),
        );
    };
    let window = model_context_window(
        facets.agent(),
        facets.target.version.as_deref(),
        context.model.as_deref(),
    );
    match convert_number(convert, value, window) {
        Ok((native, note)) => {
            let (effect, mut text) = render_write(target, &native);
            if let Some(note) = note {
                text = format!("{text} ({note})");
            }
            out.deliver(
                key,
                name.to_string(),
                layer,
                facet_loss(&facet).map(str::to_string),
                text,
                effect.into_iter().collect(),
            );
        }
        Err(reason) => out.refuse(
            key,
            name.to_string(),
            layer,
            ReportResult::Unsupported,
            reason,
        ),
    }
}

/// Plan one string key through a [`PromotedForm::Text`],
/// [`PromotedForm::TextInObject`] or [`PromotedForm::NamedText`].
pub(super) fn plan_text(
    facets: &Facets<'_>,
    facet_key: &str,
    name: &str,
    value: &Sourced<String>,
    out: &mut Outputs,
) {
    let key = format!("agent-config.{name}");
    let facet = facets.get(facet_key);
    let form = match promoted_form(&facet) {
        Ok(form) => form,
        Err((result, reason)) => {
            return out.refuse(key, name.to_string(), &value.layer, result, reason);
        }
    };
    let (target, native) = match form {
        PromotedForm::Text(target) => (target, Value::String(value.value.clone())),
        PromotedForm::TextInObject { target, field } => {
            let mut object = serde_json::Map::new();
            object.insert(field.to_string(), Value::String(value.value.clone()));
            (target, Value::Object(object))
        }
        PromotedForm::NamedText {
            target,
            names,
            custom,
        } => match names.iter().find(|(shared, _)| *shared == value.value) {
            Some((_, native)) => (target, Value::String((*native).to_string())),
            None if custom => (target, Value::String(value.value.clone())),
            None => {
                return out.refuse(
                    key,
                    name.to_string(),
                    &value.layer,
                    ReportResult::Unsupported,
                    format!(
                        "the agent has no `{}` style (its built-in styles are {})",
                        value.value,
                        names.iter().map(|(shared, _)| *shared).collect::<Vec<_>>().join(", ")
                    ),
                );
            }
        },
        _ => {
            return out.refuse(
                key,
                name.to_string(),
                &value.layer,
                ReportResult::Unsupported,
                "unverified: the capability record's form is not a string".to_string(),
            );
        }
    };
    let (effect, text) = render_write(target, &native);
    out.deliver(
        key,
        name.to_string(),
        &value.layer,
        facet_loss(&facet).map(str::to_string),
        text,
        effect.into_iter().collect(),
    );
}

/// The launch arguments of one removal or list flag carrying `items`.
pub fn list_flag_args(flag: &str, style: ListStyle, items: &[String]) -> Vec<String> {
    match style {
        ListStyle::Repeated | ListStyle::Array | ListStyle::DenyObject => {
            items.iter().flat_map(|item| [flag.to_string(), item.clone()]).collect()
        }
        ListStyle::CommaJoined => vec![flag.to_string(), items.join(",")],
        ListStyle::SpaceJoined => vec![flag.to_string(), items.join(" ")],
    }
}

/// The effects and the report text of `items` at `target` in `style`.
pub(super) fn render_list(
    target: Target,
    style: ListStyle,
    items: &[String],
) -> (Vec<Effect>, String) {
    match (target, style) {
        (Target::Flag(flag), _) => {
            let args = list_flag_args(flag, style, items);
            let text = format!("`{}`", args.join(" "));
            (vec![Effect::Args(args)], text)
        }
        (Target::Setting { doc, path }, ListStyle::CommaJoined) => {
            let value = Value::String(items.join(","));
            let text = format!("`{path}` = {value} in {}", doc_label(doc));
            (
                vec![Effect::Set {
                    doc,
                    path: key_path(doc, path),
                    value,
                }],
                text,
            )
        }
        (Target::Setting { doc, path }, ListStyle::DenyObject) => {
            let effects = items
                .iter()
                .map(|item| {
                    let mut segments = key_path(doc, path);
                    segments.push(item.clone());
                    Effect::Set {
                        doc,
                        path: segments,
                        value: Value::String("deny".to_string()),
                    }
                })
                .collect();
            let entries: Vec<String> =
                items.iter().map(|item| format!("{item:?}: \"deny\"")).collect();
            (
                effects,
                format!("`{path}` {{{}}} in {}", entries.join(", "), doc_label(doc)),
            )
        }
        (Target::Setting { doc, path }, _) => {
            let effects = items
                .iter()
                .map(|item| Effect::Append {
                    doc,
                    path: key_path(doc, path),
                    value: Value::String(item.clone()),
                })
                .collect();
            let shown = Value::from(items.to_vec());
            (
                effects,
                format!("`{path}` gains {shown} in {}", doc_label(doc)),
            )
        }
        (Target::ConfigOverride { flag, path }, _) => {
            let value = Value::from(items.to_vec());
            let (effect, text) = render_write(Target::ConfigOverride { flag, path }, &value);
            (effect.into_iter().collect(), text)
        }
        (Target::Env(name), _) => {
            let value = Value::String(items.join(","));
            let (effect, text) = render_write(Target::Env(name), &value);
            (effect.into_iter().collect(), text)
        }
        (Target::BareFlag(flag), _) => (Vec::new(), format!("unverified: `{flag}` takes no list")),
    }
}

/// The removal of one native tool `name` through the agent's removal form.
pub(super) fn removal_effects(
    target: Target,
    style: ListStyle,
    prefix: &str,
    name: &str,
) -> (Vec<Effect>, String) {
    let native = format!("{prefix}{name}");
    match target {
        Target::Flag(flag) => (
            vec![Effect::ToolRemoval {
                flag,
                style,
                name: native.clone(),
            }],
            format!("`{native}` removed with `{flag}`"),
        ),
        _ => render_list(target, style, &[native]),
    }
}

/// Whether `target`'s tool removals fall back to a bare `deny` rule
/// ([`PromotedForm::DenyRuleFallback`]): its `disabled-tools` record
/// delivers in that form.
pub fn removes_by_deny_rule(target: &TargetAgent) -> bool {
    let facet =
        target.facet(ah_scenario_format::agent_question::config_facet::promoted::DISABLED_TOOLS);
    facet.support.delivers()
        && matches!(
            facet.native_form,
            Some(NativeForm::Promoted(PromotedForm::DenyRuleFallback))
        )
}

/// One tool removal that falls back to a bare `deny` rule: the report line's
/// key and name, the neutral tool and the layer that asked for it.
#[derive(Clone, Debug)]
pub struct DenyFallback {
    /// The dotted key of the line (`agent-config.disabled-tools`).
    pub key: String,
    /// The line's name (`disabled-tools web-fetch`, `subagent-delegation`).
    pub name: String,
    /// The neutral tool the rule denies.
    pub tool: String,
    /// The layer the value came from.
    pub layer: LayerRef,
}

/// The tool removals of `resolution` that `target` takes as bare `deny`
/// rules (`Session-Settings.md` § Tools and shell: "Elsewhere
/// `partial(offered, refused)`: a bare `deny` rule for the tool"): each
/// `disabled-tools` entry, and each switch whose `false` removes a neutral
/// tool through the `disabled-tools` form (`subagent-delegation`,
/// `web-search`, `web-fetch`). The permission emitter
/// (`super::permissions`) decides and delivers them in the agent's rule
/// form; the session-settings emitters leave their lines to it. Empty when
/// the agent removes tools natively.
pub fn deny_fallbacks(
    resolution: &AgentConfigResolution,
    target: &TargetAgent,
) -> Vec<DenyFallback> {
    use ah_scenario_format::agent_question::config_facet::promoted::{
        SUBAGENT_DELEGATION, WEB_FETCH, WEB_SEARCH,
    };
    if !removes_by_deny_rule(target) {
        return Vec::new();
    }
    let mut out = Vec::new();
    if let Some(tools) = &resolution.disabled_tools {
        for tool in &tools.value {
            out.push(DenyFallback {
                key: "agent-config.disabled-tools".to_string(),
                name: format!("disabled-tools {tool}"),
                tool: tool.clone(),
                layer: tools.layer.clone(),
            });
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
        let Some(value) = value.as_ref().filter(|value| !value.value) else {
            continue;
        };
        let facet = target.facet(facet_key);
        if let (
            true,
            Some(NativeForm::Promoted(PromotedForm::ToolSwitch(ToolRef::Neutral(tool)))),
        ) = (facet.support.delivers(), facet.native_form)
        {
            out.push(DenyFallback {
                key: format!("agent-config.{name}"),
                name: name.to_string(),
                tool: tool.to_string(),
                layer: value.layer.clone(),
            });
        }
    }
    out
}

/// How `agent` removes a tool: its `disabled-tools` record's form.
pub(super) fn removal_form(
    facets: &Facets<'_>,
) -> Result<(Target, ListStyle, &'static str, Option<&'static str>), String> {
    let facet =
        facets.get(ah_scenario_format::agent_question::config_facet::promoted::DISABLED_TOOLS);
    match promoted_form(&facet) {
        Ok(PromotedForm::RemoveTools {
            target,
            style,
            prefix,
        }) => Ok((target, style, prefix, facet_loss(&facet))),
        Ok(_) => Err("unverified: the agent's disabled-tools record names no removal".to_string()),
        Err((_, reason)) => Err(reason),
    }
}

/// The native name of the neutral tool `tool` as the agent's removal form
/// spells it: its permission key for a deny-object form (OpenCode), its tool
/// name otherwise; `Ok(None)` when the agent has no such tool, so removing it
/// holds with nothing to do.
pub fn native_tool_name(
    agent: ah_domain_types::AgentSoftware,
    tool: &str,
    style: ListStyle,
) -> Result<Option<&'static str>, &'static str> {
    let mapping = match style {
        ListStyle::DenyObject => tools::permission_keys(agent, tool),
        _ => tools::native_tool(agent, tool),
    };
    match mapping {
        tools::ToolMapping::Native(names) => Ok(names.first().copied()),
        tools::ToolMapping::Absent(_) => Ok(None),
        tools::ToolMapping::Unnamed(reason) => Err(reason),
    }
}

/// Plan a boolean key: a [`SessionForm::Switch`], or a
/// [`PromotedForm::ToolSwitch`] whose `false` removes a tool through the
/// agent's `disabled-tools` form.
pub(super) fn plan_bool(
    facets: &Facets<'_>,
    facet_key: &str,
    name: &str,
    value: &Sourced<bool>,
    out: &mut Outputs,
) {
    let facet = facets.get(facet_key);
    let Some(NativeForm::Promoted(PromotedForm::ToolSwitch(tool))) =
        facet.support.delivers().then_some(facet.native_form).flatten()
    else {
        return plan_switch(facets, facet_key, name, value, "the agent's default", out);
    };
    let key = format!("agent-config.{name}");
    if value.value {
        return out.deliver(
            key,
            name.to_string(),
            &value.layer,
            None,
            "holds with no setting: the tool stays available".to_string(),
            Vec::new(),
        );
    }
    let (target, style, prefix, removal_loss) = match removal_form(facets) {
        Ok(form) => form,
        Err(reason) => {
            return out.refuse(
                key,
                name.to_string(),
                &value.layer,
                ReportResult::Unsupported,
                reason,
            );
        }
    };
    let native = match tool {
        ToolRef::Native(native) => Some(native),
        ToolRef::Neutral(neutral) => match native_tool_name(facets.agent(), neutral, style) {
            Ok(native) => native,
            Err(reason) => {
                return out.refuse(
                    key,
                    name.to_string(),
                    &value.layer,
                    ReportResult::Unsupported,
                    format!("the `{neutral}` tool cannot be removed: {reason}"),
                );
            }
        },
    };
    let Some(native) = native else {
        return out.deliver(
            key,
            name.to_string(),
            &value.layer,
            None,
            "holds with no setting: the agent has no such tool".to_string(),
            Vec::new(),
        );
    };
    let (effects, text) = removal_effects(target, style, prefix, native);
    let loss = facet_loss(&facet).or(removal_loss).map(str::to_string);
    out.deliver(key, name.to_string(), &value.layer, loss, text, effects);
}

/// Plan a list key through a [`PromotedForm::List`].
pub(super) fn plan_list(
    facets: &Facets<'_>,
    facet_key: &str,
    name: &str,
    items: &[String],
    layer: &LayerRef,
    out: &mut Outputs,
) {
    let key = format!("agent-config.{name}");
    let facet = facets.get(facet_key);
    match promoted_form(&facet) {
        Ok(PromotedForm::List { target, style }) => {
            let (effects, text) = render_list(target, style, items);
            out.deliver(
                key,
                name.to_string(),
                layer,
                facet_loss(&facet).map(str::to_string),
                text,
                effects,
            );
        }
        Ok(_) => out.refuse(
            key,
            name.to_string(),
            layer,
            ReportResult::Unsupported,
            "unverified: the capability record's form is not a list".to_string(),
        ),
        Err((result, reason)) => out.refuse(key, name.to_string(), layer, result, reason),
    }
}

/// A JSON value as a TOML inline value (`-c` overrides are parsed as TOML:
/// <https://toml.io/en/v1.0.0#inline-table>). Keys are always quoted, so a
/// key holding `:` or `.` stays one key.
pub fn toml_inline(value: &Value) -> String {
    match value {
        Value::Object(map) => {
            let entries: Vec<String> = map
                .iter()
                .map(|(key, value)| {
                    format!("{} = {}", Value::String(key.clone()), toml_inline(value))
                })
                .collect();
            format!("{{{}}}", entries.join(", "))
        }
        Value::Array(items) => {
            let items: Vec<String> = items.iter().map(toml_inline).collect();
            format!("[{}]", items.join(", "))
        }
        // A JSON string, number or boolean is spelled the same in TOML for
        // the values written here (no control characters).
        other => other.to_string(),
    }
}

/// Plan a key table through a [`PromotedForm::Table`]: a settings document
/// gets the table as is; a `-c` override gets it as a TOML inline table.
pub(super) fn plan_table(
    facets: &Facets<'_>,
    facet_key: &str,
    name: &str,
    table: Value,
    layer: &LayerRef,
    out: &mut Outputs,
) {
    let key = format!("agent-config.{name}");
    let facet = facets.get(facet_key);
    match promoted_form(&facet) {
        Ok(PromotedForm::Table(Target::ConfigOverride { flag, path })) => {
            let argument = format!("{path}={}", toml_inline(&table));
            out.deliver(
                key,
                name.to_string(),
                layer,
                facet_loss(&facet).map(str::to_string),
                format!("`{flag} {argument}`"),
                vec![Effect::Args(vec![flag.to_string(), argument])],
            );
        }
        Ok(PromotedForm::Table(target)) => {
            let (effect, text) = render_write(target, &table);
            out.deliver(
                key,
                name.to_string(),
                layer,
                facet_loss(&facet).map(str::to_string),
                text,
                effect.into_iter().collect(),
            );
        }
        Ok(_) => out.refuse(
            key,
            name.to_string(),
            layer,
            ReportResult::Unsupported,
            "unverified: the capability record's form is not a key table".to_string(),
        ),
        Err((result, reason)) => out.refuse(key, name.to_string(), layer, result, reason),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_convert_per_form() {
        let window = Some((200_000, false));
        assert_eq!(
            convert_number(NumberForm::Percent, Number::Share(0.7), None).unwrap().0,
            Value::from(70)
        );
        assert_eq!(
            convert_number(NumberForm::Fraction, Number::Share(0.7), None).unwrap().0,
            Value::from(0.7)
        );
        assert_eq!(
            convert_number(
                NumberForm::WindowTokens {
                    min: 100_000,
                    max: 1_000_000
                },
                Number::Share(0.7),
                window
            )
            .unwrap()
            .0,
            Value::from(140_000)
        );
        // 0.4 × 200 000 is below Claude Code's floor: dropped by the agent,
        // so refused here.
        assert!(
            convert_number(
                NumberForm::WindowTokens {
                    min: 100_000,
                    max: 1_000_000
                },
                Number::Share(0.4),
                window
            )
            .is_err()
        );
        assert!(
            convert_number(
                NumberForm::WindowTokens {
                    min: 1,
                    max: u64::MAX
                },
                Number::Share(0.7),
                None
            )
            .is_err()
        );
        assert_eq!(
            convert_number(NumberForm::ReservedTokens, Number::Share(0.75), window)
                .unwrap()
                .0,
            Value::from(50_000)
        );
        assert_eq!(
            convert_number(NumberForm::DaysSuffix, Number::Whole(30), None).unwrap().0,
            Value::from("30d")
        );
        assert_eq!(
            convert_number(NumberForm::Millis, Number::Whole(30), None).unwrap().0,
            Value::from(30_000)
        );
        assert!(convert_number(NumberForm::OpenFraction, Number::Share(1.0), None).is_err());
    }

    #[test]
    fn toml_inline_quotes_keys() {
        let value = serde_json::json!({"agent-harbor": {"filesystem": {":workspace_roots": {"**/.env": "deny"}}, "on": true}});
        assert_eq!(
            toml_inline(&value),
            r#"{"agent-harbor" = {"filesystem" = {":workspace_roots" = {"**/.env" = "deny"}}, "on" = true}}"#
        );
    }

    #[test]
    fn list_flags_are_spelled_per_style() {
        let items = vec!["a".to_string(), "b".to_string()];
        assert_eq!(
            list_flag_args("--add-dir", ListStyle::Repeated, &items),
            ["--add-dir", "a", "--add-dir", "b"]
        );
        assert_eq!(
            list_flag_args("--disallowedTools", ListStyle::CommaJoined, &items),
            ["--disallowedTools", "a,b"]
        );
    }
}
