// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// An `AH_HOME` of this test process's own, set before `main`: `support`
// builds dashboard view models, whose Settings dialog saves to the User
// scope (`common` carries this module for the binaries that include it).
#[path = "support/user_config_home.rs"]
mod user_config_home;

mod support;

use ah_tui::view_model::agent_session_model::AgentSessionMouseAction;
use support::{render_hits, render_snapshot, vm_with_events};

/// Verifies each card header registers a toggle hit zone (AAT-AREQ2).
#[test]
fn registers_a_header_toggle_zone_per_card() {
    let events = vec![
        ah_core::SessionEvent::Thought {
            thought: "first".into(),
            reasoning: None,
            ts: chrono::Utc::now(),
        },
        ah_core::SessionEvent::Thought {
            thought: "second".into(),
            reasoning: None,
            ts: chrono::Utc::now(),
        },
    ];
    let vm = vm_with_events("hit-session", events, 4);

    let hits = render_hits(&vm, 80, 24);
    // Each card's header row toggles it (AAT-AREQ2); there are no
    // copy/expand buttons (AAT-AREQ1).
    let toggles: Vec<_> = hits
        .zones()
        .iter()
        .filter(|z| matches!(z.action, AgentSessionMouseAction::ToggleCard(_)))
        .collect();
    assert_eq!(toggles.len(), 2, "one header zone per card");
    assert!(
        toggles.iter().all(|z| z.rect.height == 1),
        "a header is one row"
    );
    assert!(
        !hits.zones().iter().any(|z| matches!(
            z.action,
            AgentSessionMouseAction::Copy(_) | AgentSessionMouseAction::Expand(_)
        )),
        "no control-box buttons"
    );
}

/// Verifies fork hit zone targets the correct visible card index.
#[test]
fn fork_hit_zone_targets_last_visible_index() {
    let events = vec![
        ah_core::SessionEvent::Thought {
            thought: "top".into(),
            reasoning: None,
            ts: chrono::Utc::now(),
        },
        ah_core::SessionEvent::Thought {
            thought: "mid".into(),
            reasoning: None,
            ts: chrono::Utc::now(),
        },
    ];
    let mut vm = vm_with_events("fork", events, 2);
    vm.set_fork_tooltip(true);
    vm.set_fork_index(Some(1));

    let hits = render_hits(&vm, 80, 18);
    let fork_hit = hits
        .zones()
        .iter()
        .find(|z| matches!(z.action, AgentSessionMouseAction::ForkHere(_)))
        .expect("fork hit zone");

    if let AgentSessionMouseAction::ForkHere(idx) = fork_hit.action {
        assert_eq!(idx, 1);
    }
}

/// Verifies fork tooltip renders above the target card.
#[test]
fn fork_tooltip_renders_near_target_card() {
    let events = vec![
        ah_core::SessionEvent::Thought {
            thought: "top".into(),
            reasoning: None,
            ts: chrono::Utc::now(),
        },
        ah_core::SessionEvent::Thought {
            thought: "bottom".into(),
            reasoning: None,
            ts: chrono::Utc::now(),
        },
    ];
    let mut vm = vm_with_events("fork-tooltip", events, 2);
    vm.set_fork_tooltip(true);
    vm.set_fork_index(Some(0));

    let snapshot = render_snapshot("agent_session_hit_fork_tooltip", &vm, 80, 22);
    let lines: Vec<&str> = snapshot.lines().collect();
    let tooltip_row = lines
        .iter()
        .position(|line| line.contains("Click here to fork"))
        .expect("tooltip row");
    let first_card_row =
        lines.iter().position(|line| line.contains("THOUGHT")).expect("card header");
    assert!(
        tooltip_row <= first_card_row,
        "tooltip should sit above first visible card"
    );
}
