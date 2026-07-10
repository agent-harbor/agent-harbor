// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent-Capability-Model **CM0** — deterministic parse + playback-dispatch tests
//! for the agent-restricted native mode-transition event
//! (`enterPlanMode` / `enterMode`).
//!
//! These tests exercise the WHOLE CM0 surface without a real agent:
//! - the scenario-format parse of the new timeline events + their
//!   agent-restriction metadata, and
//! - the capability-model-resolved playback dispatch
//!   ([`EnterModeData::dispatch`]) that decides, per agent, whether to DRIVE the
//!   native mode entry, SKIP as a benign no-op, or FAIL.

use ah_scenario_format::agent_question::{ModeEntryMechanism, QuestionAgent};
use ah_scenario_format::{EnterModeData, EnterModeDispatch, TaggedTimelineEvent, TimelineEvent};

/// Parse a single timeline event from a YAML fragment.
fn parse_event(yaml: &str) -> TimelineEvent {
    let tagged: TaggedTimelineEvent =
        serde_yaml::from_str(yaml).expect("timeline event must parse");
    tagged.event
}

/// Extract the `(payload, is_plan_sugar)` for an enterMode / enterPlanMode event.
fn as_enter_mode(event: &TimelineEvent) -> (&EnterModeData, bool) {
    match event {
        TimelineEvent::EnterPlanMode {
            enter_plan_mode, ..
        } => (enter_plan_mode, true),
        TimelineEvent::EnterMode { enter_mode, .. } => (enter_mode, false),
        other => panic!("expected an enterMode/enterPlanMode event, got {other:?}"),
    }
}

/// CM0: an agent-restricted `enterPlanMode` event drives ONLY the matching agent
/// (Codex) into plan mode via its native mechanism; a non-matching agent skips.
#[test]
fn test_enter_plan_mode_agent_restricted_drives_only_matching_agent() {
    let event = parse_event(
        r#"
enterPlanMode:
  agents: [codex]
"#,
    );
    let (data, is_plan_sugar) = as_enter_mode(&event);
    assert!(
        is_plan_sugar,
        "enterPlanMode parses as the plan-sugar variant"
    );

    // The matching agent (Codex) is DRIVEN into plan mode via its real native
    // entry: the launch-time config override that makes `request_user_input`
    // available in codex's default collaboration mode (codex-cli 0.128.0 has no
    // `/plan` slash command). This is a LaunchFlag applied on the codex command
    // line, not injected into the PTY.
    let codex = data.dispatch(is_plan_sugar, QuestionAgent::Codex, None);
    match codex {
        EnterModeDispatch::Drive { mode_id, mechanism } => {
            assert_eq!(mode_id, "plan");
            assert_eq!(
                mechanism,
                ModeEntryMechanism::LaunchFlag("-c features.default_mode_request_user_input=true")
            );
        }
        other => panic!("Codex must be driven into plan mode, got {other:?}"),
    }

    // A non-matching agent (Claude) is skipped by the `agents` restriction — a
    // benign recorded no-op, NOT an error.
    let claude = data.dispatch(is_plan_sugar, QuestionAgent::Claude, None);
    assert!(
        claude.is_skip(),
        "Claude is not in the `agents` restriction and must skip, got {claude:?}"
    );

    // `exceptAgents` is the inverse restriction: every agent except the listed
    // ones executes.
    let except = parse_event(
        r#"
enterPlanMode:
  exceptAgents: [claude]
"#,
    );
    let (except_data, sugar) = as_enter_mode(&except);
    assert!(
        except_data.dispatch(sugar, QuestionAgent::Claude, None).is_skip(),
        "Claude is excluded by exceptAgents"
    );
    assert!(
        except_data.dispatch(sugar, QuestionAgent::Codex, None).is_drive(),
        "Codex is not excluded and has plan mode → drive"
    );
}

/// CM0: an agent that genuinely LACKS the requested mode skips the
/// enterMode/enterPlanMode event as a recorded no-op (never an error).
#[test]
fn test_enter_mode_skips_agent_lacking_mode_as_noop() {
    // A general enterMode targeting `plan`, with NO explicit agent restriction:
    // every agent is considered, but only those that offer the mode drive it.
    let event = parse_event(
        r#"
enterMode:
  modeId: plan
"#,
    );
    let (data, is_plan_sugar) = as_enter_mode(&event);
    assert!(!is_plan_sugar, "enterMode is NOT the plan-sugar variant");

    // Codex genuinely offers plan mode → drive.
    assert!(
        data.dispatch(is_plan_sugar, QuestionAgent::Codex, None).is_drive(),
        "Codex offers plan mode and must drive"
    );

    // Grok and Claude genuinely lack a plan mode (their question tools are not
    // Plan-mode-gated) → benign skip, NOT a failure.
    for agent in [
        QuestionAgent::Grok,
        QuestionAgent::Claude,
        QuestionAgent::OpenCode,
    ] {
        let dispatch = data.dispatch(is_plan_sugar, agent, None);
        assert!(
            dispatch.is_skip() && !dispatch.is_fail(),
            "{} lacks plan mode → recorded skip (no-op), got {dispatch:?}",
            agent.label()
        );
    }
}

/// CM0: the `requiresMode` predicate includes/excludes agents based on the
/// capability model's (agent, version) mode resolution — not a hard-coded list.
#[test]
fn test_enter_mode_requires_mode_predicate_uses_capability_model() {
    let event = parse_event(
        r#"
enterMode:
  modeId: plan
  requiresMode: plan
"#,
    );
    let (data, is_plan_sugar) = as_enter_mode(&event);

    // The capability model resolves Codex → offers plan mode → included → drive.
    assert!(
        data.dispatch(is_plan_sugar, QuestionAgent::Codex, None).is_drive(),
        "requiresMode:plan includes Codex (capability model resolves plan mode)"
    );

    // The capability model resolves Grok/Claude → no plan mode → excluded → skip,
    // with the skip reason attributing the predicate.
    let grok = data.dispatch(is_plan_sugar, QuestionAgent::Grok, None);
    match grok {
        EnterModeDispatch::Skip { reason } => {
            assert!(
                reason.contains("requiresMode") || reason.to_lowercase().contains("plan"),
                "skip reason should cite the capability predicate: {reason}"
            );
        }
        other => panic!("Grok must be excluded by the requiresMode predicate, got {other:?}"),
    }

    // `enterPlanMode` defaults `requiresMode` to `plan`, so it excludes agents
    // that genuinely lack plan mode via the SAME capability resolution.
    let sugar_event = parse_event("enterPlanMode: {}\n");
    let (sugar_data, sugar) = as_enter_mode(&sugar_event);
    assert!(
        sugar_data.dispatch(sugar, QuestionAgent::Claude, None).is_skip(),
        "enterPlanMode's default requiresMode:plan excludes Claude"
    );
    assert!(
        sugar_data.dispatch(sugar, QuestionAgent::Codex, None).is_drive(),
        "enterPlanMode drives Codex (has plan mode)"
    );
}

/// CM0 validation: `agents` and `exceptAgents` are mutually exclusive.
#[test]
fn test_enter_mode_agents_and_except_agents_mutually_exclusive() {
    let event = parse_event(
        r#"
enterMode:
  modeId: plan
  agents: [codex]
  exceptAgents: [claude]
"#,
    );
    let (data, _) = as_enter_mode(&event);
    assert!(
        data.validate().is_err(),
        "agents + exceptAgents together must be rejected by validation"
    );
}
