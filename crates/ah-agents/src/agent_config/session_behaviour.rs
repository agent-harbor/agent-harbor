// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **session behaviour** keys SAC-M11 promoted
//! (`specs/Shared-Agent-Configuration/Session-Settings.md` § Session
//! behaviour): `checkpointing`, `compaction.auto` and `.threshold`,
//! `context-window`, `max-turns`, `headless-timeout`,
//! `session-retention-days`, `prompt-history`, `session-titles`,
//! `ask-user`, `output-style` and `output-styles.<name>`,
//! `context.read-other-agents`; and the per-agent model keys of § Model and
//! reasoning effort, `agents.<agent>.fallback-models` and
//! `.secondary-model`.
//!
//! Support and form come only from the configuration facet
//! (`config_facet::promoted`); the values plan into the session settings'
//! shared outputs, so a key that shares a document with another is
//! delivered in the same document.

use std::path::PathBuf;

use ah_config_types::agent_config::{AgentConfigResolution, OutputStyleEntry, ResolvedItem};
use ah_scenario_format::agent_question::config_facet::promoted::{
    ASK_USER, CHECKPOINTING, COMPACTION_AUTO, COMPACTION_THRESHOLD, CONTEXT_WINDOW,
    FALLBACK_MODELS, HEADLESS_TIMEOUT, MAX_TURNS, OUTPUT_STYLE, OUTPUT_STYLES, PROMPT_HISTORY,
    PromotedForm, READ_OTHER_AGENTS, SECONDARY_MODEL, SESSION_RETENTION_DAYS, SESSION_TITLES,
};

use super::delivery::NativeSites;
use super::promoted_forms::{
    Number, PlanContext, plan_bool, plan_list, plan_number, plan_text, promoted_form,
};
use super::report::ReportResult;
use super::session_settings::{Effect, Facets, Outputs, facet_loss};
use super::{ItemSource, applies_to, read_file_reference};

/// Plan every session behaviour key the resolution sets.
pub(super) fn plan(
    resolution: &AgentConfigResolution,
    facets: &Facets<'_>,
    context: &PlanContext,
    out: &mut Outputs,
) {
    if let Some(value) = &resolution.checkpointing {
        plan_bool(facets, CHECKPOINTING, "checkpointing", value, out);
    }
    // The threshold before the switch: where both are one variable (Goose's
    // `GOOSE_AUTO_COMPACT_THRESHOLD`), `compaction.auto = false` is the later
    // write and wins.
    if let Some(value) = &resolution.compaction_threshold {
        plan_number(
            facets,
            context,
            COMPACTION_THRESHOLD,
            "compaction.threshold",
            Number::Share(value.value),
            &value.layer,
            out,
        );
    }
    if let Some(value) = &resolution.compaction_auto {
        plan_bool(facets, COMPACTION_AUTO, "compaction.auto", value, out);
    }
    if let Some(value) = &resolution.context_window {
        plan_number(
            facets,
            context,
            CONTEXT_WINDOW,
            "context-window",
            Number::Whole(value.value),
            &value.layer,
            out,
        );
    }
    if let Some(value) = &resolution.max_turns {
        plan_number(
            facets,
            context,
            MAX_TURNS,
            "max-turns",
            Number::Whole(u64::from(value.value)),
            &value.layer,
            out,
        );
    }
    if let Some(value) = &resolution.headless_timeout {
        match ah_config_types::agent_config::validate::parse_duration_secs(&value.value) {
            Ok(secs) => plan_number(
                facets,
                context,
                HEADLESS_TIMEOUT,
                "headless-timeout",
                Number::Whole(secs),
                &value.layer,
                out,
            ),
            Err(problem) => out.refuse(
                "agent-config.headless-timeout".to_string(),
                "headless-timeout".to_string(),
                &value.layer,
                ReportResult::Unsupported,
                problem,
            ),
        }
    }
    if let Some(value) = &resolution.session_retention_days {
        plan_number(
            facets,
            context,
            SESSION_RETENTION_DAYS,
            "session-retention-days",
            Number::Whole(u64::from(value.value)),
            &value.layer,
            out,
        );
    }
    if let Some(value) = &resolution.prompt_history {
        plan_bool(facets, PROMPT_HISTORY, "prompt-history", value, out);
    }
    if let Some(value) = &resolution.session_titles {
        plan_bool(facets, SESSION_TITLES, "session-titles", value, out);
    }
    if let Some(value) = &resolution.ask_user {
        plan_bool(facets, ASK_USER, "ask-user", value, out);
    }
    if let Some(value) = &resolution.output_style {
        plan_text(facets, OUTPUT_STYLE, "output-style", value, out);
    }
    for style in resolution.output_styles.values() {
        plan_output_style(facets, style, out);
    }
    if let Some(value) = &resolution.context.read_other_agents {
        plan_bool(
            facets,
            READ_OTHER_AGENTS,
            "context.read-other-agents",
            value,
            out,
        );
    }
    plan_per_agent_models(resolution, facets, out);
}

/// `agents.<agent>.fallback-models` and `.secondary-model`: the launched
/// agent's own are planned; another agent's are `ignored` ("for … only").
fn plan_per_agent_models(
    resolution: &AgentConfigResolution,
    facets: &Facets<'_>,
    out: &mut Outputs,
) {
    for (agent, settings) in &resolution.agents {
        let for_target = applies_to(Some(std::slice::from_ref(agent)), facets.agent());
        if let Some(models) = &settings.fallback_models {
            let name = format!("agents.{agent}.{FALLBACK_MODELS}");
            if for_target {
                let facet_key = format!("agents.{}.{FALLBACK_MODELS}", facets.agent().cli_arg());
                plan_list(facets, &facet_key, &name, &models.value, &models.layer, out);
            } else {
                out.refuse(
                    format!("agent-config.{name}"),
                    name,
                    &models.layer,
                    ReportResult::Ignored,
                    format!("for {agent} only"),
                );
            }
        }
        if let Some(model) = &settings.secondary_model {
            let name = format!("agents.{agent}.{SECONDARY_MODEL}");
            if for_target {
                let facet_key = format!("agents.{}.{SECONDARY_MODEL}", facets.agent().cli_arg());
                plan_text(facets, &facet_key, &name, model, out);
            } else {
                out.refuse(
                    format!("agent-config.{name}"),
                    name,
                    &model.layer,
                    ReportResult::Ignored,
                    format!("for {agent} only"),
                );
            }
        }
    }
}

/// Claude Code's output-style directory: `output-styles/` of its
/// configuration directory in the managed home, or of the workspace's
/// `.claude/` (rule 3), each read as Claude Code reads custom styles.
const OUTPUT_STYLE_SITES: NativeSites = NativeSites {
    launch: None,
    home: Some(".claude/output-styles"),
    workspace: Some(".claude/output-styles"),
};

/// One `output-styles.<name>` definition.
fn plan_output_style(
    facets: &Facets<'_>,
    style: &ResolvedItem<OutputStyleEntry>,
    out: &mut Outputs,
) {
    let name = format!("output-styles.{}", style.name);
    let key = format!("agent-config.{name}");
    let layer = &style.defined_by;
    if !applies_to(style.entry.agents.as_deref(), facets.agent()) {
        let agents = style.entry.agents.clone().unwrap_or_default().join(", ");
        return out.refuse(
            key,
            name,
            layer,
            ReportResult::Ignored,
            format!("for {agents} only"),
        );
    }
    let facet = facets.get(OUTPUT_STYLES);
    match promoted_form(&facet) {
        Ok(PromotedForm::OutputStyleFiles) => {}
        Ok(_) => {
            return out.refuse(
                key,
                name,
                layer,
                ReportResult::Unsupported,
                "unverified: the capability record's form is not output-style files".to_string(),
            );
        }
        Err((result, reason)) => return out.refuse(key, name, layer, result, reason),
    }
    let source = ItemSource::Config(layer.clone());
    let prompt = match (&style.entry.prompt, &style.entry.prompt_file) {
        (Some(prompt), _) => prompt.clone(),
        (None, Some(file)) => match read_file_reference(file, &source) {
            Ok((_, text)) => text,
            Err(problem) => {
                return out.refuse(key, name, layer, ReportResult::Unsupported, problem);
            }
        },
        (None, None) => String::new(),
    };
    // Claude Code's output-style file: YAML frontmatter `name`,
    // `description` and `keep-coding-instructions`, then the instructions
    // (https://code.claude.com/docs/en/output-styles).
    let mut frontmatter = serde_yaml::Mapping::new();
    frontmatter.insert("name".into(), style.name.clone().into());
    if let Some(description) = &style.entry.description {
        frontmatter.insert("description".into(), description.clone().into());
    }
    if let Some(keep) = style.entry.keep_coding_instructions {
        frontmatter.insert("keep-coding-instructions".into(), keep.into());
    }
    let yaml = serde_yaml::to_string(&frontmatter).unwrap_or_default();
    let contents = format!("---\n{yaml}---\n\n{}\n", prompt.trim_end());
    out.deliver(
        key,
        name,
        layer,
        facet_loss(&facet).map(str::to_string),
        format!(
            "`output-styles/{}.md` in Claude Code's configuration",
            style.name
        ),
        vec![Effect::File {
            sites: OUTPUT_STYLE_SITES,
            relative: PathBuf::from(format!("{}.md", style.name)),
            contents: contents.into_bytes(),
        }],
    );
}
