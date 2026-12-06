// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M16 (ACM-AREQ2): the screen-facts facet of the capability model — which of
//! Agent Harbor's status-row facts each agent's own screen shows, per agent
//! and version — and the upkeep check that compares the record with a
//! release's captured screen (ACM-AREQ1, step (b)).
//!
//! No mocks: the records are the authored ones, and the screens are the
//! checked-in captures of real agents (`crates/ah-agent-activity/tests/fixtures`),
//! read as the upkeep check reads a new release's capture.
//!
//! @tag agent-capability-model
//! @spec specs/Agent-Capability-Model.md

use ah_domain_types::AgentSoftware;
use ah_scenario_format::agent_question::{
    QuestionAgent, ScreenFact, TrackingRecord, UpkeepTestReport, propose_model_update,
    recognize_screen_facts, screen_facts, screen_facts_diff,
};

/// agy 1.3.5's idle screen: its footer ends in the model's name.
const AGY_IDLE: &str =
    include_str!("../../ah-agent-activity/tests/fixtures/idle-prompts/agy-idle.screen");
/// The model the capture's provider served agy.
const AGY_MODEL: &str = "gpt-6-astra";
/// Claude Code's screen after a turn: its footer is the permission-mode line,
/// though its start-up banner names the model.
const CLAUDE_AFTER_TURN: &str =
    include_str!("../../ah-agent-activity/tests/fixtures/idle-prompts/claude-after-turn.screen");
/// The model Claude Code's banner names in that capture.
const CLAUDE_MODEL: &str = "Opus 5.5";

/// The lookup follows the registry's version-scope rules: agy's record holds
/// from 1.3.5; a version below it, an unknown version under a `From` record,
/// and an agent with no record answer no record, which differs from Claude
/// Code's explicit empty record.
#[test]
fn m16_screen_facts_records_and_upkeep_check() {
    assert_eq!(
        screen_facts(AgentSoftware::AntiGravity, Some("1.3.5")),
        Some(&[ScreenFact::Model][..])
    );
    assert_eq!(
        screen_facts(AgentSoftware::AntiGravity, Some("1.6.0")),
        Some(&[ScreenFact::Model][..])
    );
    assert_eq!(
        screen_facts(AgentSoftware::AntiGravity, Some("1.2.9")),
        None
    );
    assert_eq!(screen_facts(AgentSoftware::AntiGravity, None), None);
    assert_eq!(
        screen_facts(AgentSoftware::Claude, Some("2.1.312")),
        Some(&[][..])
    );
    assert_eq!(screen_facts(AgentSoftware::Claude, None), Some(&[][..]));
    assert_eq!(screen_facts(AgentSoftware::Codex, Some("0.154.0")), None);

    // The recognizers agree with the records on the captures. Vacuity guard:
    // agy's model is recognized, so agreement is not an empty match.
    assert_eq!(
        recognize_screen_facts(AGY_IDLE, AGY_MODEL),
        [ScreenFact::Model]
    );
    assert!(
        screen_facts_diff(
            AgentSoftware::AntiGravity,
            Some("1.3.5"),
            AGY_IDLE,
            AGY_MODEL
        )
        .is_empty()
    );
    assert!(recognize_screen_facts(CLAUDE_AFTER_TURN, CLAUDE_MODEL).is_empty());
    assert!(
        screen_facts_diff(
            AgentSoftware::Claude,
            Some("2.1.312"),
            CLAUDE_AFTER_TURN,
            CLAUDE_MODEL
        )
        .is_empty()
    );

    // A capture showing a fact the record lacks yields a facet-diff line: the
    // Claude Code screen with the model added to its footer.
    let with_model = format!("{CLAUDE_AFTER_TURN}  {CLAUDE_MODEL} · 45% context left\n");
    let diff = screen_facts_diff(
        AgentSoftware::Claude,
        Some("2.1.400"),
        &with_model,
        CLAUDE_MODEL,
    );
    assert_eq!(
        diff,
        [
            "claude 2.1.400: screen shows model, recorded: not shown",
            "claude 2.1.400: screen shows context, recorded: not shown",
        ]
    );
    // A recorded fact the screen no longer shows, and a version with no
    // record, each yield a line too.
    assert_eq!(
        screen_facts_diff(
            AgentSoftware::AntiGravity,
            Some("1.4.0"),
            CLAUDE_AFTER_TURN,
            AGY_MODEL
        ),
        ["agy 1.4.0: screen does not show model, recorded: shown"]
    );
    assert_eq!(
        screen_facts_diff(
            AgentSoftware::AntiGravity,
            Some("1.2.0"),
            AGY_IDLE,
            AGY_MODEL
        ),
        ["agy 1.2.0: no screen-facts record covers this version"]
    );

    // The upkeep proposal cites the lines (ACM-AREQ1 step (c)).
    let record = TrackingRecord {
        agent: QuestionAgent::Claude,
        version: "2.1.400".to_string(),
    };
    let report = UpkeepTestReport {
        fixture_validation_pass: true,
        recognizer_pass: true,
        matrices_pass: true,
        facet_diff: diff.clone(),
        config_facet_diff: Vec::new(),
    };
    let proposal = propose_model_update(&record, &report);
    for line in &diff {
        assert!(proposal.evidence.contains(line), "{:?}", proposal.evidence);
    }
}
