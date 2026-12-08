// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **terminal presentation** keys SAC-M11 promoted
//! (`specs/Shared-Agent-Configuration/Session-Settings.md` § Terminal
//! presentation): `ui.vim-mode`, `ui.editor`, `ui.screen`,
//! `ui.show-thinking`, `ui.transcript-detail`, `ui.show-costs`, `ui.tips`,
//! and the per-agent `agents.<agent>.keymap`.
//!
//! They are read from the user's own layers only: the resolver has already
//! reported a repository or workspace layer's value `ignored: not a user
//! layer`. `ui.screen = "fullscreen"` is launcher-owned for Codex and Grok
//! Build, whose launchers keep the recorded session inline; the facet says
//! so ([`LAUNCHER_OWNED`]), and the value is reported `ignored`.

use ah_config_types::agent_config::{AgentConfigResolution, TranscriptDetail, UiScreen};
use ah_scenario_format::agent_question::config_facet::ConfigSupport;
use ah_scenario_format::agent_question::config_facet::promoted::{
    KEYMAP, LAUNCHER_OWNED, PromotedForm, UI_EDITOR, UI_SCREEN, UI_SHOW_COSTS, UI_SHOW_THINKING,
    UI_TIPS, UI_TRANSCRIPT_DETAIL, UI_VIM_MODE,
};
use serde_json::Value;

use super::applies_to;
use super::promoted_forms::{PlanContext, plan_bool, plan_table, promoted_form};
use super::report::ReportResult;
use super::session_settings::{Facets, Outputs, facet_loss, plan_choice, render_write, shell_join};

/// Plan every promoted `ui.*` key and the keymap.
pub(super) fn plan(
    resolution: &AgentConfigResolution,
    facets: &Facets<'_>,
    _context: &PlanContext,
    out: &mut Outputs,
) {
    let ui = &resolution.ui;
    for (facet_key, name, value) in [
        (UI_VIM_MODE, "ui.vim-mode", &ui.vim_mode),
        (UI_SHOW_THINKING, "ui.show-thinking", &ui.show_thinking),
        (UI_SHOW_COSTS, "ui.show-costs", &ui.show_costs),
        (UI_TIPS, "ui.tips", &ui.tips),
    ] {
        if let Some(value) = value {
            plan_bool(facets, facet_key, name, value, out);
        }
    }
    if let Some(editor) = &ui.editor {
        let key = "agent-config.ui.editor".to_string();
        let name = "ui.editor".to_string();
        let facet = facets.get(UI_EDITOR);
        match promoted_form(&facet) {
            Ok(PromotedForm::JoinedArgv(target)) => {
                let command = shell_join(&editor.value);
                let (effect, text) = render_write(target, &Value::String(command));
                out.deliver(
                    key,
                    name,
                    &editor.layer,
                    facet_loss(&facet).map(str::to_string),
                    text,
                    effect.into_iter().collect(),
                );
            }
            Ok(_) => out.refuse(
                key,
                name,
                &editor.layer,
                ReportResult::Unsupported,
                "unverified: the capability record's form is not an editor command".to_string(),
            ),
            Err((result, reason)) => out.refuse(key, name, &editor.layer, result, reason),
        }
    }
    if let Some(screen) = &ui.screen {
        let choice = match screen.value {
            UiScreen::Inline => "inline",
            UiScreen::Fullscreen => "fullscreen",
        };
        let facet = facets.get(UI_SCREEN);
        let unverified = match facet.feature(choice) {
            ConfigSupport::Unverified(reason) if facet.support.delivers() => {
                facet.features.iter().any(|(name, _)| *name == choice).then_some(reason)
            }
            _ => None,
        };
        if let Some(reason) = unverified {
            out.refuse(
                "agent-config.ui.screen".to_string(),
                "ui.screen".to_string(),
                &screen.layer,
                ReportResult::Unsupported,
                format!("unverified: {reason}"),
            );
        } else if facet.support.delivers()
            && facet.feature(choice) == ConfigSupport::Unsupported(LAUNCHER_OWNED)
        {
            out.refuse(
                "agent-config.ui.screen".to_string(),
                "ui.screen".to_string(),
                &screen.layer,
                ReportResult::Ignored,
                LAUNCHER_OWNED.to_string(),
            );
        } else {
            plan_choice(
                facets,
                UI_SCREEN,
                "ui.screen",
                choice,
                &screen.layer,
                "the launcher keeps the session inline",
                out,
            );
        }
    }
    if let Some(detail) = &ui.transcript_detail {
        let choice = match detail.value {
            TranscriptDetail::Low => "low",
            TranscriptDetail::Medium => "medium",
            TranscriptDetail::High => "high",
        };
        plan_choice(
            facets,
            UI_TRANSCRIPT_DETAIL,
            "ui.transcript-detail",
            choice,
            &detail.layer,
            "the agent's default",
            out,
        );
    }
    for (agent, settings) in &resolution.agents {
        let Some(keymap) = &settings.keymap else {
            continue;
        };
        let name = format!("agents.{agent}.{KEYMAP}");
        if !applies_to(Some(std::slice::from_ref(agent)), facets.agent()) {
            out.refuse(
                format!("agent-config.{name}"),
                name,
                &keymap.layer,
                ReportResult::Ignored,
                format!("for {agent} only"),
            );
            continue;
        }
        let facet_key = format!("agents.{}.{KEYMAP}", facets.agent().cli_arg());
        let table = serde_json::to_value(&keymap.value).unwrap_or(Value::Null);
        plan_table(facets, &facet_key, &name, table, &keymap.layer, out);
    }
}
