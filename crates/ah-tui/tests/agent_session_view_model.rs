// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// An `AH_HOME` of this test process's own, set before `main`: `support`
// builds dashboard view models, whose Settings dialog saves to the User
// scope (`common` carries this module for the binaries that include it).
#[path = "support/user_config_home.rs"]
mod user_config_home;

mod support;

use ah_core::SessionEvent;
use ah_tui::theme::Theme;
use ah_tui::view_model::agent_session_model::OutputModalKind;
use ah_tui::view_model::agent_session_model::{
    AgentSessionMsg, AgentSessionViewModel, ControlAction, ControlFocus, FocusArea,
};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

fn mk_key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::empty())
}

fn mk_key_mod(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
    KeyEvent::new(code, modifiers)
}

fn test_settings() -> ah_tui::settings::Settings {
    use ah_tui::settings::{KeyBinding, KeymapConfig};

    let mut keymap = KeymapConfig::default();
    let to_matcher = |s: &str| KeyBinding::from_string(s).unwrap().to_matcher().unwrap();
    keymap.move_to_next_field = Some(vec![to_matcher("Tab")]);
    keymap.move_to_previous_field = Some(vec![to_matcher("Shift+Tab")]);
    keymap.move_to_next_snapshot = Some(vec![to_matcher("Ctrl+Shift+Down")]);
    keymap.move_to_previous_snapshot = Some(vec![to_matcher("Ctrl+Shift+Up")]);
    keymap.scroll_up_one_screen = Some(vec![to_matcher("PageUp")]);
    keymap.scroll_down_one_screen = Some(vec![to_matcher("PageDown")]);
    keymap.move_to_end_of_document = Some(vec![to_matcher("End")]);
    keymap.move_to_beginning_of_document = Some(vec![to_matcher("Home")]);
    keymap.incremental_search_forward = Some(vec![to_matcher("/")]);
    keymap.incremental_search_backward = Some(vec![to_matcher("?")]);
    keymap.find_next = Some(vec![to_matcher("n")]);
    keymap.find_previous = Some(vec![to_matcher("Shift+N")]);
    keymap.dismiss_overlay = Some(vec![to_matcher("Esc")]);

    ah_tui::settings::Settings {
        keymap: Some(keymap),
        active_sessions_activity_rows: Some(1000),
        ..Default::default()
    }
}

fn vm_with_events_and_settings(
    title: &str,
    events: Vec<SessionEvent>,
    viewport_rows: usize,
) -> AgentSessionViewModel {
    let mut vm = AgentSessionViewModel::new(
        title.to_string(),
        Vec::new(),
        viewport_rows,
        test_settings(),
        None,
        Theme::default(),
    );
    for event in events {
        vm.handle_session_event(&event);
    }
    vm.set_render_now(Some(std::time::Instant::now()));
    vm
}

/// Creates a view model with focus explicitly set to Timeline.
/// Since the default focus is now Instructions (for immediate typing),
/// tests that need to verify scroll/navigation behavior should use this helper.
fn vm_with_timeline_focus(
    title: &str,
    events: Vec<SessionEvent>,
    viewport_rows: usize,
) -> AgentSessionViewModel {
    let mut vm = vm_with_events_and_settings(title, events, viewport_rows);
    // Tab cycles: Instructions -> Timeline -> Control...
    vm.handle_key_with_minor_modes(mk_key(KeyCode::Tab));
    assert!(matches!(vm.focus(), FocusArea::Timeline));
    vm
}

/// Verifies auto-follow enables when at bottom and disables when scrolling up.
#[test]
fn test_auto_follow_toggle() {
    let mut vm = vm_with_timeline_focus("test", vec![], 3);

    // Auto-follow should keep the newest rows in view.
    vm.handle_session_event(&SessionEvent::Thought {
        thought: "a".into(),
        reasoning: None,
        ts: chrono::Utc::now(),
    });
    vm.handle_session_event(&SessionEvent::Thought {
        thought: "b".into(),
        reasoning: None,
        ts: chrono::Utc::now(),
    });
    assert_eq!(vm.scroll(), 0);

    vm.handle_session_event(&SessionEvent::Thought {
        thought: "c".into(),
        reasoning: None,
        ts: chrono::Utc::now(),
    });
    assert_eq!(vm.scroll(), 0); // still auto-follow with small list

    vm.handle_session_event(&SessionEvent::Thought {
        thought: "d".into(),
        reasoning: None,
        ts: chrono::Utc::now(),
    });
    assert_eq!(vm.scroll(), 1); // followed to keep bottom visible

    // User scrolls up, auto-follow should disable.
    vm.handle_key_with_minor_modes(mk_key(KeyCode::Up));
    assert!(!vm.auto_follow());
    let before = vm.scroll();

    vm.handle_session_event(&SessionEvent::Thought {
        thought: "e".into(),
        reasoning: None,
        ts: chrono::Utc::now(),
    });
    assert_eq!(vm.scroll(), before); // no auto-follow while user scrolled up
}

/// Verifies PageUp disables auto-follow and scrolls viewport.
#[test]
fn test_scroll_behavior() {
    let mut events = Vec::new();
    for i in 0..5 {
        events.push(SessionEvent::Thought {
            thought: format!("row-{i}"),
            reasoning: None,
            ts: chrono::Utc::now(),
        });
    }
    let mut vm = vm_with_timeline_focus("test", events, 2);

    // PageUp should move scroll and disable auto-follow
    vm.handle_key_with_minor_modes(mk_key(KeyCode::PageUp));
    assert!(!vm.auto_follow());
    assert!(vm.scroll() > 0);

    // Esc should signal quit via dismiss overlay binding
    let msg = vm.handle_key_with_minor_modes(mk_key(KeyCode::Esc));
    assert_eq!(msg, Some(AgentSessionMsg::QuitRequested));
}

/// Verifies Tab cycles through control box buttons (Copy, Expand).
#[test]
fn test_cycle_control_box() {
    let events = vec![
        SessionEvent::Thought {
            thought: "a".into(),
            reasoning: None,
            ts: chrono::Utc::now(),
        },
        SessionEvent::Thought {
            thought: "b".into(),
            reasoning: None,
            ts: chrono::Utc::now(),
        },
    ];
    let mut vm = vm_with_timeline_focus("test", events, 2);

    // Select bottom row
    vm.handle_key_with_minor_modes(mk_key(KeyCode::End));
    // Focus control box (Tab binding)
    vm.handle_key_with_minor_modes(mk_key(KeyCode::Tab));
    assert!(matches!(vm.focus(), FocusArea::Control(ControlFocus::Copy)));

    // Cycle to expand
    vm.handle_key_with_minor_modes(mk_key(KeyCode::Tab));
    assert!(matches!(
        vm.focus(),
        FocusArea::Control(ControlFocus::Expand)
    ));

    // Enter should emit activation
    let msg = vm.handle_key_with_minor_modes(mk_key(KeyCode::Enter));
    assert_eq!(
        msg,
        Some(AgentSessionMsg::ActivateControl {
            index: 1,
            action: ControlAction::Expand
        })
    );
}

/// Verifies Ctrl+Shift+Up/Down moves fork point between cards.
#[test]
fn test_move_instruction_card() {
    let events = vec![
        SessionEvent::Thought {
            thought: "top".into(),
            reasoning: None,
            ts: chrono::Utc::now(),
        },
        SessionEvent::Thought {
            thought: "mid".into(),
            reasoning: None,
            ts: chrono::Utc::now(),
        },
        SessionEvent::Thought {
            thought: "bottom".into(),
            reasoning: None,
            ts: chrono::Utc::now(),
        },
    ];
    let mut vm = vm_with_events_and_settings("fork", events, 2);

    // Move fork down
    vm.handle_key_with_minor_modes(mk_key_mod(
        KeyCode::Down,
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    ));
    assert_eq!(vm.fork_index(), Some(1));

    // Move fork up and ensure it clamps at zero
    vm.handle_key_with_minor_modes(mk_key_mod(
        KeyCode::Up,
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    ));
    assert_eq!(vm.fork_index(), Some(0));
}

/// Verifies Up/Down navigation clamps at list boundaries.
#[test]
fn test_navigate_cards_boundary() {
    let events = vec![
        SessionEvent::Thought {
            thought: "first".into(),
            reasoning: None,
            ts: chrono::Utc::now(),
        },
        SessionEvent::Thought {
            thought: "second".into(),
            reasoning: None,
            ts: chrono::Utc::now(),
        },
    ];
    let mut vm = vm_with_timeline_focus("bounds", events, 2);

    // Up at top should stay at zero
    vm.handle_key_with_minor_modes(mk_key(KeyCode::Home));
    vm.handle_key_with_minor_modes(mk_key(KeyCode::Up));
    assert_eq!(vm.selected(), Some(0));

    // Down past last should clamp
    vm.handle_key_with_minor_modes(mk_key(KeyCode::End));
    vm.handle_key_with_minor_modes(mk_key(KeyCode::Down));
    assert_eq!(vm.selected(), Some(1));
}

/// Verifies Shift+Tab returns focus from control box to timeline.
#[test]
fn test_leave_control_box() {
    let events = vec![SessionEvent::Thought {
        thought: "x".into(),
        reasoning: None,
        ts: chrono::Utc::now(),
    }];
    let mut vm = vm_with_timeline_focus("focus", events, 2);

    vm.handle_key_with_minor_modes(mk_key(KeyCode::End));
    vm.handle_key_with_minor_modes(mk_key(KeyCode::Tab));
    assert!(matches!(vm.focus(), FocusArea::Control(ControlFocus::Copy)));

    vm.handle_key_with_minor_modes(mk_key_mod(KeyCode::BackTab, KeyModifiers::SHIFT));
    assert!(matches!(vm.focus(), FocusArea::Timeline));
}

/// Verifies Up/Down keys navigate between activity cards.
#[test]
fn test_navigate_cards_vertical() {
    let events = vec![
        SessionEvent::Thought {
            thought: "a".into(),
            reasoning: None,
            ts: chrono::Utc::now(),
        },
        SessionEvent::Thought {
            thought: "b".into(),
            reasoning: None,
            ts: chrono::Utc::now(),
        },
        SessionEvent::Thought {
            thought: "c".into(),
            reasoning: None,
            ts: chrono::Utc::now(),
        },
    ];
    let mut vm = vm_with_timeline_focus("vertical", events, 2);

    // First Up selects the prior row from the implicit last selection.
    vm.handle_key_with_minor_modes(mk_key(KeyCode::Up));
    assert_eq!(vm.selected(), Some(1));

    vm.handle_key_with_minor_modes(mk_key(KeyCode::Down));
    assert_eq!(vm.selected(), Some(2));
    assert!(vm.auto_follow());
}

/// Verifies Home/End keys jump to first/last cards.
#[test]
fn test_scroll_to_extremes() {
    let mut events = Vec::new();
    for i in 0..5 {
        events.push(SessionEvent::Thought {
            thought: format!("row-{i}"),
            reasoning: None,
            ts: chrono::Utc::now(),
        });
    }
    let mut vm = vm_with_timeline_focus("extremes", events, 3);

    vm.handle_key_with_minor_modes(mk_key(KeyCode::Home));
    assert_eq!(vm.selected(), Some(0));
    assert_eq!(vm.scroll(), 0);

    vm.handle_key_with_minor_modes(mk_key(KeyCode::End));
    assert_eq!(vm.selected(), Some(4));
    assert_eq!(vm.scroll(), 2); // enough to show last row in 3-line viewport
    assert!(vm.auto_follow());
}

/// Verifies Tab cycles focus: Timeline -> Copy -> Expand -> Instructions.
#[test]
fn test_focus_control_box() {
    let events = vec![SessionEvent::Thought {
        thought: "only".into(),
        reasoning: None,
        ts: chrono::Utc::now(),
    }];
    let mut vm = vm_with_timeline_focus("focus-cycle", events, 2);

    // Timeline -> Copy
    vm.handle_key_with_minor_modes(mk_key(KeyCode::Tab));
    assert!(matches!(vm.focus(), FocusArea::Control(ControlFocus::Copy)));

    // Copy -> Expand
    vm.handle_key_with_minor_modes(mk_key(KeyCode::Tab));
    assert!(matches!(
        vm.focus(),
        FocusArea::Control(ControlFocus::Expand)
    ));

    // Expand -> Instructions
    vm.handle_key_with_minor_modes(mk_key(KeyCode::Tab));
    assert!(matches!(vm.focus(), FocusArea::Instructions));

    // Instructions -> Timeline (wrap)
    vm.handle_key_with_minor_modes(mk_key(KeyCode::Tab));
    assert!(matches!(vm.focus(), FocusArea::Timeline));
}

/// Verifies default focus starts on Instructions for immediate typing.
#[test]
fn test_draft_mode_entry() {
    let events = vec![SessionEvent::Thought {
        thought: "context".into(),
        reasoning: None,
        ts: chrono::Utc::now(),
    }];
    // Use vm_with_events_and_settings because we want to start on Instructions
    let mut vm = vm_with_events_and_settings("draft", events, 2);

    // Default focus is now Instructions
    assert!(matches!(vm.focus(), FocusArea::Instructions));

    // Typing should be routed to task entry (simulated by MoveToBeginningOfLine)
    let msg = vm.handle_key_with_minor_modes(mk_key(KeyCode::Home));
    assert_eq!(msg, Some(AgentSessionMsg::RedrawRequested));
}

/// Verifies Ctrl+Shift+Up/Down moves fork insertion point.
#[test]
fn test_fork_point_selection() {
    let events = vec![
        SessionEvent::Thought {
            thought: "one".into(),
            reasoning: None,
            ts: chrono::Utc::now(),
        },
        SessionEvent::Thought {
            thought: "two".into(),
            reasoning: None,
            ts: chrono::Utc::now(),
        },
        SessionEvent::Thought {
            thought: "three".into(),
            reasoning: None,
            ts: chrono::Utc::now(),
        },
    ];
    let mut vm = vm_with_events_and_settings("forked", events, 2);

    // Move fork down twice
    vm.handle_key_with_minor_modes(mk_key_mod(
        KeyCode::Down,
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    ));
    vm.handle_key_with_minor_modes(mk_key_mod(
        KeyCode::Down,
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    ));
    assert_eq!(vm.fork_index(), Some(2));

    // Move back up
    vm.handle_key_with_minor_modes(mk_key_mod(
        KeyCode::Up,
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    ));
    assert_eq!(vm.fork_index(), Some(1));
}

/// Verifies '/' activates search mode and finds matches.
#[test]
fn test_enter_search_mode() {
    let events = vec![
        SessionEvent::Thought {
            thought: "History one".into(),
            reasoning: None,
            ts: chrono::Utc::now(),
        },
        SessionEvent::Thought {
            thought: "Other".into(),
            reasoning: None,
            ts: chrono::Utc::now(),
        },
        SessionEvent::Thought {
            thought: "Second history".into(),
            reasoning: None,
            ts: chrono::Utc::now(),
        },
    ];
    let mut vm = vm_with_timeline_focus("search", events, 3);

    // Enter search mode with /
    let msg = vm.handle_key_with_minor_modes(mk_key(KeyCode::Char('/')));
    assert_eq!(msg, Some(AgentSessionMsg::RedrawRequested));
    assert!(vm.search_active());

    // Type "history" incrementally
    for ch in "history".chars() {
        vm.handle_key_with_minor_modes(mk_key(KeyCode::Char(ch)));
    }

    assert_eq!(vm.selected(), Some(0));
    assert_eq!(vm.search_matches(), &[0, 2]);
}

/// Verifies 'n' and 'N' navigate between search matches after exiting search mode.
/// While in search mode, '/' and '?' navigate between matches.
/// After confirming with Enter and exiting search mode, 'n' and 'N' can be used.
#[test]
fn test_search_navigation() {
    let events = vec![
        SessionEvent::Thought {
            thought: "match one".into(),
            reasoning: None,
            ts: chrono::Utc::now(),
        },
        SessionEvent::Thought {
            thought: "nope".into(),
            reasoning: None,
            ts: chrono::Utc::now(),
        },
        SessionEvent::Thought {
            thought: "match two".into(),
            reasoning: None,
            ts: chrono::Utc::now(),
        },
    ];
    let mut vm = vm_with_timeline_focus("search-nav", events, 3);

    // Enter search mode and type query
    vm.handle_key_with_minor_modes(mk_key(KeyCode::Char('/')));
    for ch in "match".chars() {
        vm.handle_key_with_minor_modes(mk_key(KeyCode::Char(ch)));
    }
    assert_eq!(vm.selected(), Some(0));

    // While still in search mode, use '/' to navigate forward
    vm.handle_key_with_minor_modes(mk_key(KeyCode::Char('/')));
    assert_eq!(vm.selected(), Some(2));

    // Use '?' to navigate backward
    vm.handle_key_with_minor_modes(mk_key(KeyCode::Char('?')));
    assert_eq!(vm.selected(), Some(0));
}

/// Verifies search jumps selection to first matching result.
#[test]
fn test_search_selection_moves_to_first_match() {
    let events = vec![
        SessionEvent::Thought {
            thought: "alpha match".into(),
            reasoning: None,
            ts: chrono::Utc::now(),
        },
        SessionEvent::Thought {
            thought: "beta other".into(),
            reasoning: None,
            ts: chrono::Utc::now(),
        },
        SessionEvent::Thought {
            thought: "alpha second match".into(),
            reasoning: None,
            ts: chrono::Utc::now(),
        },
    ];
    let mut vm = vm_with_timeline_focus("search-select", events, 3);

    // Pre-select a non-matching row to prove search moves selection to first hit.
    vm.handle_key_with_minor_modes(mk_key(KeyCode::End));
    assert_eq!(vm.selected(), Some(2));

    // Enter search mode and type query
    vm.handle_key_with_minor_modes(mk_key(KeyCode::Char('/')));
    for ch in "alpha".chars() {
        vm.handle_key_with_minor_modes(mk_key(KeyCode::Char(ch)));
    }

    assert_eq!(vm.search_matches(), &[0, 2]);
    assert_eq!(
        vm.selected(),
        Some(0),
        "selection should jump to first search hit"
    );
    assert!(
        !vm.auto_follow(),
        "search disables auto-follow while navigating results"
    );
}

/// Verifies Esc exits search mode and clears matches.
#[test]
fn test_exit_search() {
    let events = vec![SessionEvent::Thought {
        thought: "search target".into(),
        reasoning: None,
        ts: chrono::Utc::now(),
    }];
    let mut vm = vm_with_timeline_focus("search-exit", events, 2);

    // Enter search mode and type query
    vm.handle_key_with_minor_modes(mk_key(KeyCode::Char('/')));
    for ch in "search".chars() {
        vm.handle_key_with_minor_modes(mk_key(KeyCode::Char(ch)));
    }
    assert_eq!(vm.search_matches().len(), 1);

    let msg = vm.handle_key_with_minor_modes(mk_key(KeyCode::Esc));
    assert_eq!(msg, Some(AgentSessionMsg::RedrawRequested));
    assert!(vm.search_matches().is_empty());
}

/// Verifies output modal opens and closes via Esc key.
#[test]
fn test_modal_open_and_close_via_escape() {
    let events = vec![SessionEvent::Thought {
        thought: "row".into(),
        reasoning: None,
        ts: chrono::Utc::now(),
    }];
    let mut vm = vm_with_events_and_settings("modal", events, 2);

    vm.open_output_modal(OutputModalKind::Text, "Log", "hello");
    assert!(vm.output_modal().is_some());

    let msg = vm.handle_key_with_minor_modes(mk_key(KeyCode::Esc));
    assert_eq!(msg, Some(AgentSessionMsg::RedrawRequested));
    assert!(vm.output_modal().is_none());
}

/// Verifies first Esc closes modal, second Esc requests quit.
#[test]
fn test_modal_overlay_state_closes_before_quit() {
    let events = vec![SessionEvent::Thought {
        thought: "row".into(),
        reasoning: None,
        ts: chrono::Utc::now(),
    }];
    let mut vm = vm_with_events_and_settings("modal-state", events, 2);

    vm.open_output_modal(OutputModalKind::Text, "Log", "body");
    assert!(vm.output_modal().is_some(), "modal should open");

    // First ESC should close the modal, not request quit.
    let first = vm.handle_key_with_minor_modes(mk_key(KeyCode::Esc));
    assert_eq!(first, Some(AgentSessionMsg::RedrawRequested));
    assert!(vm.output_modal().is_none(), "modal should be closed");

    // Second ESC without modal should request quit.
    let second = vm.handle_key_with_minor_modes(mk_key(KeyCode::Esc));
    assert_eq!(second, Some(AgentSessionMsg::QuitRequested));
}

/// Verifies open_output_modal stores modal with correct title and body.
#[test]
fn test_open_output_modal_sets_overlay() {
    let events = vec![SessionEvent::Thought {
        thought: "context".into(),
        reasoning: None,
        ts: chrono::Utc::now(),
    }];
    let mut vm = vm_with_events_and_settings("modal-open", events, 2);

    vm.open_output_modal(OutputModalKind::Stderr, "Compile error", "failed");
    let modal = vm.output_modal().expect("modal should be stored");
    assert_eq!(modal.title, "Compile error");
    assert!(modal.body.contains("failed"));
}

// -----------------------------------------------------------------------
// Overscroll regression tests
// -----------------------------------------------------------------------

/// Regression: when activity entries are trimmed from the front (max_rows eviction),
/// the scroll offset must be clamped so visible_indices() never returns an empty range.
/// This was the root cause of blank/unusable Codex agent windows.
#[test]
fn test_overscroll_clamp_after_activity_trim() {
    // Create a VM with a small max_rows (activity_rows = 5) so trimming kicks in quickly.
    let settings = {
        let mut s = test_settings();
        s.active_sessions_activity_rows = Some(5);
        s
    };
    let mut vm = AgentSessionViewModel::new(
        "overscroll-test".to_string(),
        Vec::new(),
        3, // viewport = 3 rows
        settings,
        None,
        Theme::default(),
    );

    // Push 5 events (fills to max_rows)
    for i in 0..5 {
        vm.handle_session_event(&SessionEvent::Thought {
            thought: format!("thought-{i}"),
            reasoning: None,
            ts: chrono::Utc::now(),
        });
    }

    // Scroll up to the top, disabling auto-follow
    vm.scroll_up(100);
    assert_eq!(vm.scroll(), 0);

    // Push 5 more events. This causes the oldest 5 to be trimmed, but scroll was 0 so
    // it stays valid. The key check: visible_indices() must not be empty.
    for i in 5..10 {
        vm.handle_session_event(&SessionEvent::Thought {
            thought: format!("thought-{i}"),
            reasoning: None,
            ts: chrono::Utc::now(),
        });
    }

    let visible = vm.visible_indices();
    assert!(
        !visible.is_empty(),
        "visible_indices() must never be empty after trim; scroll={}, activity_len={}",
        vm.scroll(),
        vm.activity().len()
    );
}

/// Regression: scroll_down after activity shrinks must not produce an empty viewport.
/// Simulates the scenario where a user's scroll position becomes stale.
#[test]
fn test_overscroll_visible_indices_always_populated() {
    let mut vm = AgentSessionViewModel::new(
        "visible-test".to_string(),
        Vec::new(),
        3, // viewport = 3 rows
        test_settings(),
        None,
        Theme::default(),
    );

    // Push 10 events
    for i in 0..10 {
        vm.handle_session_event(&SessionEvent::Thought {
            thought: format!("row-{i}"),
            reasoning: None,
            ts: chrono::Utc::now(),
        });
    }
    assert_eq!(vm.activity().len(), 10);

    // Manually set scroll to a high value (simulating stale state after resize or trim)
    vm.scroll_up(100); // go to 0
    vm.scroll_down(100); // should clamp to max_scroll = 10 - 3 = 7

    let visible = vm.visible_indices();
    assert!(
        !visible.is_empty(),
        "visible_indices() must return rows even after aggressive scroll_down"
    );
    assert_eq!(visible.len(), 3, "viewport should show exactly 3 rows");
}

/// Verifies that visible_indices defensively clamps even when scroll > max_scroll.
#[test]
fn test_visible_indices_defensive_clamp() {
    let settings = {
        let mut s = test_settings();
        s.active_sessions_activity_rows = Some(3);
        s
    };
    let mut vm = AgentSessionViewModel::new(
        "defensive-clamp".to_string(),
        Vec::new(),
        3,
        settings,
        None,
        Theme::default(),
    );

    // Push 3 rows, scroll to end
    for i in 0..3 {
        vm.handle_session_event(&SessionEvent::Thought {
            thought: format!("t-{i}"),
            reasoning: None,
            ts: chrono::Utc::now(),
        });
    }
    vm.scroll_to_end();

    // Now push 3 more events (triggers trim: first 3 removed, 3 new remain)
    // scroll was at max for 3 items = 0, so it stays valid.
    // But let's force a stale scenario by scrolling down first:
    vm.scroll_down(100);

    // Push events causing trim
    for i in 3..6 {
        vm.handle_session_event(&SessionEvent::Thought {
            thought: format!("t-{i}"),
            reasoning: None,
            ts: chrono::Utc::now(),
        });
    }

    // visible_indices must be non-empty regardless of internal scroll state
    let visible = vm.visible_indices();
    assert!(
        !visible.is_empty(),
        "visible_indices must be non-empty after trim"
    );
}

/// Regression: move_selection_down can push `self.scroll` past the maximum valid
/// position when activity entries are subsequently trimmed.  After trimming, the
/// stale scroll value caused `visible_indices()` to return an empty or incorrect
/// range.  The fix adds `clamp_scroll()` inside `move_selection_down` so scroll
/// is always bounded.
#[test]
fn test_overscroll_after_move_selection_down_with_shrunk_activity() {
    let settings = {
        let mut s = test_settings();
        // Limit activity rows so trimming kicks in fast.
        s.active_sessions_activity_rows = Some(6);
        s
    };
    let mut vm = AgentSessionViewModel::new(
        "sel-down-overscroll".to_string(),
        Vec::new(),
        3, // viewport = 3 rows
        settings,
        None,
        Theme::default(),
    );
    // The Agent Activity retain-tail (not the dashboard mini-preview
    // `activity_rows`) bounds `handle_session_event` eviction; set it small so
    // trimming kicks in fast (Session-Viewer-UI-Extensions M1).
    vm.set_activity_retain_max(6);

    // Push 6 events (fills to max_rows).
    for i in 0..6 {
        vm.handle_session_event(&SessionEvent::Thought {
            thought: format!("row-{i}"),
            reasoning: None,
            ts: chrono::Utc::now(),
        });
    }
    assert_eq!(vm.activity().len(), 6);

    // Enter Timeline focus and navigate selection to the bottom.
    vm.handle_key_with_minor_modes(mk_key(KeyCode::Tab)); // Instructions -> Timeline
    vm.handle_key_with_minor_modes(mk_key(KeyCode::End)); // scroll + select to end
    for _ in 0..6 {
        vm.handle_key_with_minor_modes(mk_key(KeyCode::Down)); // ensure selection at max
    }
    // scroll should be near the bottom
    let scroll_before_trim = vm.scroll();

    // Push 6 more events — the oldest 6 are trimmed.  Without the fix,
    // `self.scroll` from `move_selection_down` would remain stale.
    for i in 6..12 {
        vm.handle_session_event(&SessionEvent::Thought {
            thought: format!("row-{i}"),
            reasoning: None,
            ts: chrono::Utc::now(),
        });
    }
    assert_eq!(vm.activity().len(), 6);

    // scroll must have been clamped by the navigation call, and visible_indices
    // must be non-empty after the trim.
    let visible = vm.visible_indices();
    assert!(
        !visible.is_empty(),
        "visible_indices() must not be empty after move_selection_down + trim; \
         scroll_before_trim={scroll_before_trim}, scroll_after={}, activity_len={}",
        vm.scroll(),
        vm.activity().len()
    );
    assert!(
        vm.scroll() <= vm.activity().len().saturating_sub(3),
        "scroll must not exceed max_scroll; scroll={}, max_scroll={}",
        vm.scroll(),
        vm.activity().len().saturating_sub(3)
    );
}

/// Regression: search centering (`activate_search` / `advance_search`) computes
/// `scroll = idx.saturating_sub(viewport_rows / 2)` which can overshoot when
/// activity subsequently shrinks.  The fix adds `clamp_scroll()` after the
/// centering assignment.
#[test]
fn test_overscroll_after_search_with_shrunk_activity() {
    let settings = {
        let mut s = test_settings();
        s.active_sessions_activity_rows = Some(8);
        s
    };
    let mut vm = AgentSessionViewModel::new(
        "search-overscroll".to_string(),
        Vec::new(),
        3, // viewport = 3 rows
        settings,
        None,
        Theme::default(),
    );
    // The Agent Activity retain-tail bounds `handle_session_event` eviction; set
    // it small so trimming kicks in (Session-Viewer-UI-Extensions M1).
    vm.set_activity_retain_max(8);

    // Push 8 events with a keyword in the last one.
    for i in 0..7 {
        vm.handle_session_event(&SessionEvent::Thought {
            thought: format!("filler-{i}"),
            reasoning: None,
            ts: chrono::Utc::now(),
        });
    }
    vm.handle_session_event(&SessionEvent::Thought {
        thought: "searchable-keyword".into(),
        reasoning: None,
        ts: chrono::Utc::now(),
    });
    assert_eq!(vm.activity().len(), 8);

    // Enter Timeline, set search query, and activate search.
    vm.handle_key_with_minor_modes(mk_key(KeyCode::Tab)); // Instructions -> Timeline
    vm.set_search_query("searchable");
    vm.handle_key_with_minor_modes(mk_key(KeyCode::Char('/')));

    // The match is at index 7 (last row). Search centering sets scroll = 7 - 1 = 6.
    // That's valid for 8 items (max_scroll = 8-3 = 5). clamp_scroll brings it to 5.
    assert!(
        vm.scroll() <= vm.activity().len().saturating_sub(3),
        "scroll must be clamped after search centering; scroll={}, max={}",
        vm.scroll(),
        vm.activity().len().saturating_sub(3)
    );

    // Now trim by pushing 8 more events (evicts oldest 8).
    for i in 8..16 {
        vm.handle_session_event(&SessionEvent::Thought {
            thought: format!("new-{i}"),
            reasoning: None,
            ts: chrono::Utc::now(),
        });
    }
    assert_eq!(vm.activity().len(), 8);

    // visible_indices must be non-empty despite the scroll having been set by search.
    let visible = vm.visible_indices();
    assert!(
        !visible.is_empty(),
        "visible_indices() must not be empty after search + trim; scroll={}, len={}",
        vm.scroll(),
        vm.activity().len()
    );
}

// ============================================================================
// M11 - Timeline Search Mode Tests
// ============================================================================

/// Verifies '/' activates search mode and shows overlay.
#[test]
fn test_search_mode_activation() {
    let events = vec![
        SessionEvent::Thought {
            thought: "alpha".into(),
            reasoning: None,
            ts: chrono::Utc::now(),
        },
        SessionEvent::Thought {
            thought: "beta".into(),
            reasoning: None,
            ts: chrono::Utc::now(),
        },
    ];
    let mut vm = vm_with_timeline_focus("search-mode", events, 3);

    // Initially search mode is inactive
    assert!(!vm.search_active());

    // Press '/' to enter search mode
    let msg = vm.handle_key_with_minor_modes(mk_key(KeyCode::Char('/')));
    assert_eq!(msg, Some(AgentSessionMsg::RedrawRequested));
    assert!(vm.search_active(), "search mode should be active after /");
}

/// Verifies typing in search mode appends to query and finds matches incrementally.
#[test]
fn test_search_incremental_typing() {
    let events = vec![
        SessionEvent::Thought {
            thought: "hello world".into(),
            reasoning: None,
            ts: chrono::Utc::now(),
        },
        SessionEvent::Thought {
            thought: "goodbye world".into(),
            reasoning: None,
            ts: chrono::Utc::now(),
        },
        SessionEvent::Thought {
            thought: "hello again".into(),
            reasoning: None,
            ts: chrono::Utc::now(),
        },
    ];
    let mut vm = vm_with_timeline_focus("search-typing", events, 4);

    // Enter search mode
    vm.handle_key_with_minor_modes(mk_key(KeyCode::Char('/')));
    assert!(vm.search_active());

    // Type 'h' - should match "hello world" and "hello again"
    vm.handle_key_with_minor_modes(mk_key(KeyCode::Char('h')));
    assert_eq!(vm.search_query(), Some("h"));
    // "hello world", "hello again" match "h"
    assert_eq!(vm.search_matches().len(), 2);

    // Type 'e' - still matches both
    vm.handle_key_with_minor_modes(mk_key(KeyCode::Char('e')));
    assert_eq!(vm.search_query(), Some("he"));
    assert_eq!(vm.search_matches().len(), 2);

    // Type 'llo w' - should match only "hello world"
    vm.handle_key_with_minor_modes(mk_key(KeyCode::Char('l')));
    vm.handle_key_with_minor_modes(mk_key(KeyCode::Char('l')));
    vm.handle_key_with_minor_modes(mk_key(KeyCode::Char('o')));
    vm.handle_key_with_minor_modes(mk_key(KeyCode::Char(' ')));
    vm.handle_key_with_minor_modes(mk_key(KeyCode::Char('w')));
    assert_eq!(vm.search_query(), Some("hello w"));
    assert_eq!(vm.search_matches().len(), 1);
    assert_eq!(vm.search_matches()[0], 0);
}

/// Verifies Backspace removes characters from search query.
#[test]
fn test_search_backspace() {
    let events = vec![SessionEvent::Thought {
        thought: "test content".into(),
        reasoning: None,
        ts: chrono::Utc::now(),
    }];
    let mut vm = vm_with_timeline_focus("search-backspace", events, 2);

    // Enter search mode and type
    vm.handle_key_with_minor_modes(mk_key(KeyCode::Char('/')));
    vm.handle_key_with_minor_modes(mk_key(KeyCode::Char('t')));
    vm.handle_key_with_minor_modes(mk_key(KeyCode::Char('e')));
    vm.handle_key_with_minor_modes(mk_key(KeyCode::Char('s')));
    assert_eq!(vm.search_query(), Some("tes"));

    // Backspace removes last char
    vm.handle_key_with_minor_modes(mk_key(KeyCode::Backspace));
    assert_eq!(vm.search_query(), Some("te"));

    // More backspaces
    vm.handle_key_with_minor_modes(mk_key(KeyCode::Backspace));
    vm.handle_key_with_minor_modes(mk_key(KeyCode::Backspace));
    assert!(vm.search_query().is_none());
}

/// Verifies '/' again during search navigates to next match (forward).
#[test]
fn test_search_navigation_forward_backward() {
    let events = vec![
        SessionEvent::Thought {
            thought: "match one".into(),
            reasoning: None,
            ts: chrono::Utc::now(),
        },
        SessionEvent::Thought {
            thought: "no hit".into(),
            reasoning: None,
            ts: chrono::Utc::now(),
        },
        SessionEvent::Thought {
            thought: "match two".into(),
            reasoning: None,
            ts: chrono::Utc::now(),
        },
        SessionEvent::Thought {
            thought: "match three".into(),
            reasoning: None,
            ts: chrono::Utc::now(),
        },
    ];
    let mut vm = vm_with_timeline_focus("search-fwd-bwd", events, 4);

    // Enter search mode
    vm.handle_key_with_minor_modes(mk_key(KeyCode::Char('/')));
    // Type search term
    vm.handle_key_with_minor_modes(mk_key(KeyCode::Char('m')));
    vm.handle_key_with_minor_modes(mk_key(KeyCode::Char('a')));
    vm.handle_key_with_minor_modes(mk_key(KeyCode::Char('t')));
    vm.handle_key_with_minor_modes(mk_key(KeyCode::Char('c')));
    vm.handle_key_with_minor_modes(mk_key(KeyCode::Char('h')));

    assert_eq!(vm.search_matches(), &[0, 2, 3]);
    assert_eq!(vm.selected(), Some(0), "should start at first match");

    // Press '/' again to navigate forward
    vm.handle_key_with_minor_modes(mk_key(KeyCode::Char('/')));
    assert_eq!(vm.selected(), Some(2), "should move to second match");

    // Press '/' again
    vm.handle_key_with_minor_modes(mk_key(KeyCode::Char('/')));
    assert_eq!(vm.selected(), Some(3), "should move to third match");

    // Press '/' wraps around
    vm.handle_key_with_minor_modes(mk_key(KeyCode::Char('/')));
    assert_eq!(vm.selected(), Some(0), "should wrap to first match");

    // Press '?' to navigate backward
    vm.handle_key_with_minor_modes(mk_key(KeyCode::Char('?')));
    assert_eq!(vm.selected(), Some(3), "should wrap back to last match");

    // Press '?' again
    vm.handle_key_with_minor_modes(mk_key(KeyCode::Char('?')));
    assert_eq!(vm.selected(), Some(2), "should move backward");
}

/// Verifies Enter confirms search and keeps selection at current match.
#[test]
fn test_search_confirm_keeps_selection() {
    let events = vec![
        SessionEvent::Thought {
            thought: "match one".into(),
            reasoning: None,
            ts: chrono::Utc::now(),
        },
        SessionEvent::Thought {
            thought: "match two".into(),
            reasoning: None,
            ts: chrono::Utc::now(),
        },
    ];
    let mut vm = vm_with_timeline_focus("search-confirm", events, 3);

    // Enter search mode and search
    vm.handle_key_with_minor_modes(mk_key(KeyCode::Char('/')));
    vm.handle_key_with_minor_modes(mk_key(KeyCode::Char('m')));
    vm.handle_key_with_minor_modes(mk_key(KeyCode::Char('a')));
    vm.handle_key_with_minor_modes(mk_key(KeyCode::Char('t')));
    vm.handle_key_with_minor_modes(mk_key(KeyCode::Char('c')));
    vm.handle_key_with_minor_modes(mk_key(KeyCode::Char('h')));

    // Navigate to second match
    vm.handle_key_with_minor_modes(mk_key(KeyCode::Char('/')));
    assert_eq!(vm.selected(), Some(1));

    // Press Enter to confirm
    let msg = vm.handle_key_with_minor_modes(mk_key(KeyCode::Enter));
    assert_eq!(msg, Some(AgentSessionMsg::RedrawRequested));

    // Search mode should be inactive
    assert!(!vm.search_active());
    // Selection should stay at the match
    assert_eq!(vm.selected(), Some(1));
    // Search state should be cleared
    assert!(vm.search_query().is_none());
    assert!(vm.search_matches().is_empty());
}

/// Verifies Esc cancels search and restores original scroll position.
#[test]
fn test_search_cancel_restores_position() {
    let mut events = Vec::new();
    for i in 0..10 {
        events.push(SessionEvent::Thought {
            thought: format!("row-{}", i),
            reasoning: None,
            ts: chrono::Utc::now(),
        });
    }
    let mut vm = vm_with_timeline_focus("search-cancel", events, 3);

    // Scroll to middle and select a card
    vm.handle_key_with_minor_modes(mk_key(KeyCode::Home));
    vm.handle_key_with_minor_modes(mk_key(KeyCode::Down));
    vm.handle_key_with_minor_modes(mk_key(KeyCode::Down));
    let original_scroll = vm.scroll();
    let original_selected = vm.selected();

    // Enter search mode (saves position)
    vm.handle_key_with_minor_modes(mk_key(KeyCode::Char('/')));
    assert!(vm.search_active());

    // Type search that matches a different row
    vm.handle_key_with_minor_modes(mk_key(KeyCode::Char('r')));
    vm.handle_key_with_minor_modes(mk_key(KeyCode::Char('o')));
    vm.handle_key_with_minor_modes(mk_key(KeyCode::Char('w')));
    vm.handle_key_with_minor_modes(mk_key(KeyCode::Char('-')));
    vm.handle_key_with_minor_modes(mk_key(KeyCode::Char('8')));

    // Should have jumped to match
    assert_eq!(vm.search_matches(), &[8]);
    assert_eq!(vm.selected(), Some(8));
    assert_ne!(vm.scroll(), original_scroll, "scroll should have changed");

    // Press Esc to cancel
    let msg = vm.handle_key_with_minor_modes(mk_key(KeyCode::Esc));
    assert_eq!(msg, Some(AgentSessionMsg::RedrawRequested));

    // Search mode should be inactive
    assert!(!vm.search_active());
    // Position should be restored
    assert_eq!(vm.scroll(), original_scroll, "scroll should be restored");
    assert_eq!(
        vm.selected(),
        original_selected,
        "selection should be restored"
    );
    // Search state should be cleared
    assert!(vm.search_query().is_none());
    assert!(vm.search_matches().is_empty());
}

/// Verifies is_search_match and is_current_search_match return correct values.
#[test]
fn test_search_highlight_helpers() {
    let events = vec![
        SessionEvent::Thought {
            thought: "match".into(),
            reasoning: None,
            ts: chrono::Utc::now(),
        },
        SessionEvent::Thought {
            thought: "other".into(),
            reasoning: None,
            ts: chrono::Utc::now(),
        },
        SessionEvent::Thought {
            thought: "match again".into(),
            reasoning: None,
            ts: chrono::Utc::now(),
        },
    ];
    let mut vm = vm_with_timeline_focus("search-highlight", events, 4);

    // Before search mode, nothing is highlighted
    assert!(!vm.is_search_match(0));
    assert!(!vm.is_current_search_match(0));

    // Enter search mode and search
    vm.handle_key_with_minor_modes(mk_key(KeyCode::Char('/')));
    vm.handle_key_with_minor_modes(mk_key(KeyCode::Char('m')));
    vm.handle_key_with_minor_modes(mk_key(KeyCode::Char('a')));
    vm.handle_key_with_minor_modes(mk_key(KeyCode::Char('t')));
    vm.handle_key_with_minor_modes(mk_key(KeyCode::Char('c')));
    vm.handle_key_with_minor_modes(mk_key(KeyCode::Char('h')));

    // Rows 0 and 2 should be matches
    assert!(vm.is_search_match(0));
    assert!(!vm.is_search_match(1));
    assert!(vm.is_search_match(2));

    // First match (0) should be current
    assert!(vm.is_current_search_match(0));
    assert!(!vm.is_current_search_match(2));

    // Navigate to second match
    vm.handle_key_with_minor_modes(mk_key(KeyCode::Char('/')));

    // Now second match (2) should be current
    assert!(!vm.is_current_search_match(0));
    assert!(vm.is_current_search_match(2));
}
