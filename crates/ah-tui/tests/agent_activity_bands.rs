// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Agent Activity cards are bands of background colour, not boxes, and
//! their details open in place (`specs/Agent-Activity-TUI-PRD.md` AAT-AREQ1,
//! AAT-AREQ2; `specs/Activity-Feed-Presentation.md` AFP-AREQ1, AFP-AREQ8).

#[path = "support/user_config_home.rs"]
mod user_config_home;

mod support;

use ah_tui::theme::Theme;
use ah_tui::view_model::agent_session_model::{AgentSessionMouseAction, AgentSessionViewModel};
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::KeyCode;
use support::{apply_keys, key, render_buffer, render_hits};

const W: u16 = 90;
const H: u16 = 44;

/// A diff of `n` added lines.
fn diff(n: usize) -> String {
    let mut text = String::from("--- a/src/config.rs\n+++ b/src/config.rs\n@@ -1,1 +1,12 @@\n");
    for i in 0..n {
        text.push_str(&format!("+let field_{i} = {i};\n"));
    }
    text
}

/// A session with a card of every common kind, the last a running command
/// (the Hero Card).
fn events() -> Vec<ah_core::SessionEvent> {
    let ts = chrono::Utc::now();
    vec![
        ah_core::SessionEvent::UserInput {
            author: "you".into(),
            content: "Add a parser for the config file.\nKeep the old format working.".into(),
            ts,
        },
        ah_core::SessionEvent::Thought {
            thought: "I will read the config module first.\n\n- check the loader\n- check the tests\n\n```rust\nfn main() {}\n```"
                .into(),
            reasoning: None,
            ts,
        },
        ah_core::SessionEvent::FileEdit {
            file_path: "src/config.rs".into(),
            lines_added: 12,
            lines_removed: 0,
            description: Some(diff(12)),
            ts,
        },
        // A message between the edit and the command keeps the edit its own
        // card (consecutive tools are grouped at the default style).
        ah_core::SessionEvent::Thought {
            thought: "Now the tests.".into(),
            reasoning: None,
            ts,
        },
        ah_core::SessionEvent::ToolUse {
            tool_name: "Bash".into(),
            tool_execution_id: "t1".into(),
            tool_args: "{\"command\":\"cargo test\"}".into(),
            status: ah_domain_types::task::ToolStatus::Started,
            ts,
        },
        ah_core::SessionEvent::ToolResult {
            tool_name: "Bash".into(),
            tool_execution_id: "t1".into(),
            tool_output: "test result: ok. 3 passed".into(),
            status: ah_domain_types::task::ToolStatus::Completed,
            ts,
        },
        ah_core::SessionEvent::Thought {
            thought: "The tests pass.".into(),
            reasoning: None,
            ts,
        },
        ah_core::SessionEvent::ToolUse {
            tool_name: "Bash".into(),
            tool_execution_id: "t2".into(),
            tool_args: "{\"command\":\"cargo build\"}".into(),
            status: ah_domain_types::task::ToolStatus::Started,
            ts,
        },
    ]
}

fn session() -> AgentSessionViewModel {
    let mut vm = support::vm_with_events("bands", events(), 50);
    vm.set_show_task_entry(false);
    vm
}

fn row_text(buffer: &Buffer, y: u16) -> String {
    (0..buffer.area.width).map(|x| buffer[(x, y)].symbol().to_string()).collect()
}

fn is_box_drawing(symbol: &str) -> bool {
    symbol.chars().any(|c| ('\u{2500}'..='\u{257f}').contains(&c))
}

/// Every cell of the view above the status row that is a box-drawing
/// character: the cards and their bodies have none (AAT-AREQ1).
fn box_cells(buffer: &Buffer) -> Vec<String> {
    let mut found = Vec::new();
    for y in 0..buffer.area.height.saturating_sub(1) {
        for x in 0..buffer.area.width {
            let symbol = buffer[(x, y)].symbol();
            if is_box_drawing(symbol) {
                found.push(format!("({x},{y}) {symbol:?} in {:?}", row_text(buffer, y)));
            }
        }
    }
    found
}

/// The header rows the view registered (a click toggles the card), by row.
fn headers(vm: &AgentSessionViewModel) -> Vec<(usize, u16)> {
    let hits = render_hits(vm, W, H);
    let mut rows: Vec<(usize, u16)> = hits
        .zones()
        .iter()
        .filter_map(|zone| match zone.action {
            AgentSessionMouseAction::ToggleCard(idx) => Some((idx, zone.rect.y)),
            _ => None,
        })
        .collect();
    rows.sort_by_key(|(_, y)| *y);
    rows
}

/// No cell of any card is a box-drawing character, at rest, with each card
/// selected, and with each card open, in every bundled theme.
///
/// @spec specs/Agent-Activity-TUI-PRD.md#aat-areq1-cards-are-bands-of-background-colour-not-boxes
#[test]
fn no_box_drawing_cell_inside_a_card() {
    for theme in [
        Theme::default(),
        Theme::high_contrast(),
        Theme::solarized_light(),
    ] {
        let mut vm = session();
        let rest = render_buffer(&vm, W, H, &theme);
        assert!(
            box_cells(&rest).is_empty(),
            "at rest: {:#?}",
            box_cells(&rest)
        );
        let cards = headers(&vm).len();
        assert!(cards >= 5, "every card has a header row: {cards}");
        for _ in 0..cards {
            apply_keys(&mut vm, &[key(KeyCode::Up)]);
            let selected = render_buffer(&vm, W, H, &theme);
            assert!(
                box_cells(&selected).is_empty(),
                "selected: {:#?}",
                box_cells(&selected)
            );
            apply_keys(&mut vm, &[key(KeyCode::Enter)]);
            let open = render_buffer(&vm, W, H, &theme);
            assert!(box_cells(&open).is_empty(), "open: {:#?}", box_cells(&open));
        }
    }
}

/// The check above can fail: a frame with a box has its cells reported.
#[test]
fn a_box_is_caught() {
    let mut buffer = Buffer::empty(ratatui::layout::Rect::new(0, 0, 4, 3));
    buffer[(1, 1)].set_symbol("\u{256d}");
    assert_eq!(box_cells(&buffer).len(), 1);
}

/// The selected card is its whole band in `surface_selected`, the agent's
/// cards in `surface`, the user's in `surface_raised`; the separating row
/// between two cards is the base colour.
///
/// @spec specs/Agent-Activity-TUI-PRD.md#aat-areq1-cards-are-bands-of-background-colour-not-boxes
#[test]
fn selection_is_a_band() {
    let theme = Theme::default();
    let mut vm = session();
    apply_keys(&mut vm, &[key(KeyCode::Up), key(KeyCode::Up)]);
    let selected = vm.selected().expect("a card is selected");
    let rows = headers(&vm);
    let buffer = render_buffer(&vm, W, H, &theme);
    let (_, sel_y) = *rows.iter().find(|(idx, _)| *idx == selected).expect("its header");
    let mid = W / 2;
    assert_eq!(
        buffer[(mid, sel_y)].bg,
        theme.surface_selected,
        "the selected band"
    );
    let (other, other_y) = *rows
        .iter()
        .find(|(idx, y)| *idx != selected && row_text(&buffer, *y).contains("THOUGHT"))
        .expect("another agent card");
    assert_ne!(other, selected);
    assert_eq!(
        buffer[(mid, other_y)].bg,
        theme.surface,
        "an agent card's band"
    );
    let (_, user_y) = *rows
        .iter()
        .find(|(_, y)| row_text(&buffer, *y).contains("YOU WROTE"))
        .expect("the user's card");
    assert_eq!(
        buffer[(mid, user_y)].bg,
        theme.surface_raised,
        "the user's card is told apart by its background alone"
    );
    assert_eq!(
        buffer[(mid, other_y.saturating_sub(1))].bg,
        theme.bg,
        "one base row separates two cards: {:?}",
        row_text(&buffer, other_y.saturating_sub(1))
    );
}

/// At rest a card shows its clamp and `… +N lines` and `▸`; `Enter` opens it
/// in place (`▾`, every line), its header and rest lines and every row above
/// it keep their rows (AFP-AREQ8); `Escape` closes it; `Space` and a click
/// on the header row toggle it too.
///
/// @spec specs/Agent-Activity-TUI-PRD.md#aat-areq2-details-are-collapsed-and-open-in-place
/// @spec specs/Activity-Feed-Presentation.md
#[test]
fn a_card_opens_in_place_and_moves_nothing() {
    let theme = Theme::default();
    let mut vm = session();
    // Select the EDITED card (12 diff lines; the default style shows 4).
    let edited = vm
        .activity()
        .iter()
        .position(|row| {
            matches!(
                row,
                ah_tui::view_model::task_execution::AgentActivityRow::AgentEdit { .. }
            )
        })
        .expect("an edit row");
    for _ in 0..20 {
        if vm.selected() == Some(edited) {
            break;
        }
        apply_keys(&mut vm, &[key(KeyCode::Up)]);
    }
    assert_eq!(vm.selected(), Some(edited));
    let before = render_buffer(&vm, W, H, &theme);
    let (_, header_y) = *headers(&vm).iter().find(|(idx, _)| *idx == edited).unwrap();
    let header = row_text(&before, header_y);
    assert!(header.contains("EDITED"), "{header:?}");
    assert!(header.contains('\u{25b8}'), "closed mark: {header:?}");
    let clamp_row = (header_y + 1..H).find(|y| row_text(&before, *y).contains("\u{2026} +"));
    let clamp_row = clamp_row.expect("the rest clamp says how many lines are hidden");
    assert!(
        row_text(&before, clamp_row).contains(" lines"),
        "{:?}",
        row_text(&before, clamp_row)
    );

    apply_keys(&mut vm, &[key(KeyCode::Enter)]);
    assert!(vm.is_card_open(edited));
    let open = render_buffer(&vm, W, H, &theme);
    for y in 0..clamp_row {
        let (was, is) = (row_text(&before, y), row_text(&open, y));
        if y == header_y {
            assert_eq!(
                was.replace('\u{25b8}', "\u{25be}"),
                is,
                "the header keeps its row"
            );
        } else {
            assert_eq!(was, is, "row {y} moved when the card opened");
        }
    }
    assert!(
        !row_text(&open, clamp_row).contains("\u{2026} +"),
        "open: no clamp"
    );
    let all: String = (0..H).map(|y| row_text(&open, y)).collect();
    assert!(all.contains("field_11"), "open shows every line");

    apply_keys(&mut vm, &[key(KeyCode::Esc)]);
    assert!(!vm.is_card_open(edited), "Escape closes the open card");
    assert_eq!(
        (0..H)
            .map(|y| row_text(&render_buffer(&vm, W, H, &theme), y))
            .collect::<Vec<_>>(),
        (0..H).map(|y| row_text(&before, y)).collect::<Vec<_>>(),
        "closed again, the view is as before"
    );

    apply_keys(&mut vm, &[key(KeyCode::Char(' '))]);
    assert!(vm.is_card_open(edited), "Space opens");
    apply_keys(&mut vm, &[key(KeyCode::Char(' '))]);
    assert!(!vm.is_card_open(edited), "Space closes");

    vm.handle_mouse_action(AgentSessionMouseAction::ToggleCard(edited));
    assert!(vm.is_card_open(edited), "a click on the header opens");
}

/// The outlined style (AAT-AREQ3) draws the same cards with the same header
/// and body text, each inside a box: only the chrome differs.
///
/// @spec specs/Agent-Activity-TUI-PRD.md#aat-areq3-two-card-styles-the-same-information
#[test]
fn outlined_style_shows_the_same_text() {
    let words = |buffer: &Buffer| -> Vec<String> {
        let mut out = Vec::new();
        for y in 0..buffer.area.height.saturating_sub(1) {
            let row: String = row_text(buffer, y)
                .chars()
                .filter(|c| !('\u{2500}'..='\u{257f}').contains(c))
                .collect();
            let row = row.split_whitespace().collect::<Vec<_>>().join(" ");
            if !row.is_empty() {
                out.push(row);
            }
        }
        out
    };
    let mut vm = session();
    apply_keys(&mut vm, &[key(KeyCode::Home)]);
    let bands = Theme::default();
    let outlined = Theme {
        activity_card_style: ah_tui::theme::ActivityCardStyle::Outlined,
        ..Theme::default()
    };
    let tall = 80;
    let a = render_buffer(&vm, W, tall, &bands);
    let b = render_buffer(&vm, W, tall, &outlined);
    assert!(box_cells(&a).is_empty(), "bands have no box");
    assert!(!box_cells(&b).is_empty(), "outlined draws boxes");
    assert_eq!(words(&a), words(&b), "the same text in both styles");
}
