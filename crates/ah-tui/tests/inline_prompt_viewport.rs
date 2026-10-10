// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests for the inline (non-alternate-screen) prompt editor's viewport.
//!
//! Two things are covered here:
//!
//! 1. That the pinned ratatui actually supports `Viewport::Inline` and
//!    `insert_before` — the feasibility claim this feature rests on, asserted
//!    against the real dependency rather than taken from docs.
//! 2. That the shared autocomplete popup renders correctly when the viewport is
//!    *offset* from the terminal origin. `Frame::area()` for an inline viewport
//!    carries the viewport's absolute `y`, and the popup placement used to
//!    compare that absolute row against a bare height, which silently rendered
//!    nothing inline.

use ah_tui::theme::Theme;
use ah_tui::view::autocomplete::render_autocomplete;
use ah_tui::view::hit_test::HitTestRegistry;
use ah_tui::view_model::MouseAction;
use ah_tui::view_model::autocomplete::{
    InlineAutocomplete, Item, MenuContext, ScoredMatch, Trigger,
};
use ratatui::backend::{Backend, TestBackend};
use ratatui::layout::{Position, Rect};
use ratatui::text::Line;
use ratatui::widgets::{Paragraph, Widget};
use ratatui::{Terminal, TerminalOptions, Viewport};
use tui_textarea::TextArea;

/// Build a terminal whose inline viewport starts at `cursor_row`.
///
/// `compute_inline_size` derives the viewport from the *live* cursor position,
/// so seeding the backend's cursor is what produces an offset viewport — the
/// same thing that happens in a real shell with scrollback above.
fn inline_terminal(
    width: u16,
    height: u16,
    cursor_row: u16,
    viewport_height: u16,
) -> Terminal<TestBackend> {
    let mut backend = TestBackend::new(width, height);
    backend
        .set_cursor_position(Position {
            x: 0,
            y: cursor_row,
        })
        .expect("TestBackend must accept a cursor position");
    Terminal::with_options(
        backend,
        TerminalOptions {
            viewport: Viewport::Inline(viewport_height),
        },
    )
    .expect("inline viewport must be constructible on the pinned ratatui")
}

#[test]
fn inline_viewport_is_honored_and_supports_insert_before() {
    let mut terminal = inline_terminal(20, 10, 0, 3);

    terminal
        .draw(|f| {
            assert_eq!(f.area().height, 3, "inline viewport height must be honored");
            Paragraph::new(Line::from("hello")).render(f.area(), f.buffer_mut());
        })
        .expect("draw must succeed");

    // `insert_before` is a documented no-op for Fullscreen/Fixed viewports and
    // only does real work for an inline one. Its success here is what lets an
    // inline UI push content into scrollback.
    terminal
        .insert_before(1, |buf| {
            Paragraph::new(Line::from("scrollback")).render(buf.area, buf);
        })
        .expect("insert_before must succeed on an inline viewport");
}

#[test]
fn inline_viewport_sits_below_existing_output() {
    // Cursor on row 16 of a 24-row terminal: the viewport must be carved out
    // below it, leaving rows 0..16 (the scrollback) alone.
    let mut terminal = inline_terminal(80, 24, 16, 6);

    let area = terminal.get_frame().area();
    assert_eq!(
        area.y, 16,
        "inline viewport must start at the cursor row, not the terminal origin"
    );
    assert_eq!(area.height, 6);
    assert_eq!(area.x, 0);
    assert_eq!(area.width, 80);
}

/// One fake completion result, enough to force the dropdown to render.
fn one_result(label: &str) -> ScoredMatch {
    ScoredMatch {
        item: Item {
            id: label.to_string(),
            context: MenuContext::Trigger(Trigger::At),
            label: label.to_string(),
            detail: None,
            replacement: label.to_string(),
            command_source: None,
        },
        score: 100,
        indices: vec![],
    }
}

/// Render the autocomplete popup over an edit area inside `terminal`'s viewport
/// and return the full back buffer for inspection.
fn render_popup_in_viewport(terminal: &mut Terminal<TestBackend>, labels: &[&str]) {
    let mut textarea = TextArea::new(vec!["@ma".to_string()]);
    // Put the caret at the end of the token, as it would be while completing.
    textarea.move_cursor(tui_textarea::CursorMove::End);

    let mut autocomplete = InlineAutocomplete::new_for_test();
    autocomplete.set_test_state(true, "ma", labels.iter().copied().map(one_result).collect());
    assert!(autocomplete.is_open(), "test state must open the dropdown");

    let theme = Theme::default();
    terminal
        .draw(|frame| {
            let area = frame.area();
            // Mirror the inline editor's layout: edit rows plus a footer row.
            let edit_area = Rect {
                x: area.x,
                y: area.y,
                width: area.width,
                height: area.height.saturating_sub(1),
            };
            frame.render_widget(&textarea, edit_area);

            let mut hits: HitTestRegistry<MouseAction> = HitTestRegistry::new();
            render_autocomplete(
                autocomplete.menu_state(),
                frame,
                edit_area,
                &textarea,
                &theme,
                theme.surface,
                &mut hits,
            );
        })
        .expect("draw must succeed");
}

/// Flatten the terminal buffer into one string per row.
fn rows(terminal: &Terminal<TestBackend>) -> Vec<String> {
    let buffer = terminal.backend().buffer();
    let area = buffer.area;
    (area.y..area.y + area.height)
        .map(|y| {
            (area.x..area.x + area.width)
                .map(|x| buffer[(x, y)].symbol().to_string())
                .collect::<String>()
        })
        .collect()
}

#[test]
fn autocomplete_popup_renders_inside_an_offset_inline_viewport() {
    // This is the regression test for the popup-placement fix. Before it, the
    // placement compared an absolute caret row against a bare viewport height,
    // so with an offset viewport the popup was pushed out of bounds and the
    // bounds guard returned early, drawing nothing at all.
    let mut terminal = inline_terminal(80, 24, 14, 8);
    render_popup_in_viewport(&mut terminal, &["main.rs", "manifest.toml"]);

    let rendered = rows(&terminal).join("\n");
    assert!(
        rendered.contains("main.rs"),
        "the completion item must actually be drawn inside the inline viewport, got:\n{rendered}"
    );
}

#[test]
fn offset_viewport_popup_never_draws_above_the_viewport() {
    // Scrollback above the viewport must stay untouched: the popup is clipped to
    // `frame.area()`, so nothing may land on rows before the viewport's top.
    let mut terminal = inline_terminal(80, 24, 14, 8);
    let viewport_top = terminal.get_frame().area().y;
    assert!(viewport_top > 0, "test needs a genuinely offset viewport");

    render_popup_in_viewport(&mut terminal, &["main.rs", "manifest.toml"]);

    for (idx, row) in rows(&terminal).iter().enumerate() {
        if (idx as u16) < viewport_top {
            assert!(
                row.trim().is_empty(),
                "row {idx} is above the viewport (top={viewport_top}) and must stay blank, got {row:?}"
            );
        }
    }
}

#[test]
fn fullscreen_popup_placement_is_unchanged() {
    // The placement fix must be a no-op for a fullscreen viewport, where the
    // area origin is already (0, 0).
    let backend = TestBackend::new(80, 24);
    let mut terminal = Terminal::new(backend).expect("fullscreen terminal");
    assert_eq!(terminal.get_frame().area().y, 0);

    render_popup_in_viewport(&mut terminal, &["main.rs", "manifest.toml"]);

    let rendered = rows(&terminal).join("\n");
    assert!(
        rendered.contains("main.rs"),
        "fullscreen popup rendering must still work, got:\n{rendered}"
    );
}
