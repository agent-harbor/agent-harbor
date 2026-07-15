// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session-Viewer-UI-Extensions M3 — the `ah-mux-ah` floating-overlay building
//! block and the layered overlay pass over `ah-mux-ah` pane content.
//!
//! These are lowest-layer unit tests (per
//! `docs/contributors/Designing-Automated-Tests.md`): they drive the concrete
//! building blocks against a `ratatui` `Buffer` — no TTY, no trait — and assert
//! deterministic cell contents / z-order.

use ah_mux_ah::overlay::{FloatingOverlay, OverlayStyle, render_floating_overlay};
use ah_mux_ah::pane::AhPane;
use ah_mux_ah::render::render_terminal_state;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

/// Read a row of `len` symbols starting at `(x, y)` into a `String`.
fn row_text(buf: &Buffer, x: u16, y: u16, len: u16) -> String {
    (x..x + len).map(|cx| buf.cell((cx, y)).unwrap().symbol().to_string()).collect()
}

/// The new `ah-mux-ah` floating-overlay building block renders its content on
/// top within the viewer surface and disappears again on `keys:dismiss-overlay`
/// (modeled by [`FloatingOverlay::dismiss`]).
#[test]
fn test_ah_mux_floating_overlay_building_block_renders_and_dismisses() {
    let area = Rect::new(0, 0, 40, 12);
    let style = OverlayStyle::default();

    // A menu overlay listing two candidates, second one selected.
    let mut overlay = FloatingOverlay::menu(
        "disambiguation",
        Rect::new(5, 3, 24, 4),
        " Open which? ",
        ["src/a.rs".to_string(), "src/b.rs".to_string()],
        1,
    );

    // Rendered: the overlay content appears inside its box (offset by the
    // border), on top of the surface.
    let mut buf = Buffer::empty(area);
    render_floating_overlay(&overlay, &mut buf, &style);
    let inner_row0 = row_text(&buf, 6, 4, 8);
    let inner_row1 = row_text(&buf, 6, 5, 8);
    assert_eq!(
        inner_row0, "src/a.rs",
        "first candidate rendered inside box"
    );
    assert_eq!(
        inner_row1, "src/b.rs",
        "second candidate rendered inside box"
    );
    // The selected (second) item is highlighted with the selected-item style.
    let selected_cell = buf.cell((6, 5)).unwrap();
    assert_eq!(
        selected_cell.style().bg,
        style.selected_item.bg,
        "selected candidate carries the highlight background"
    );

    // Selection moves and re-renders correctly.
    overlay.select_prev();
    assert_eq!(overlay.selected_index(), Some(0));

    // Dismiss (keys:dismiss-overlay) → nothing is drawn on a fresh surface.
    overlay.dismiss();
    assert!(!overlay.is_visible());
    let mut buf2 = Buffer::empty(area);
    render_floating_overlay(&overlay, &mut buf2, &style);
    assert_eq!(
        buf2,
        Buffer::empty(area),
        "a dismissed overlay draws nothing at all"
    );
}

/// The overlay pass draws the popup on top of `ah-mux-ah` pane content: the
/// popup cells overwrite the pane underneath (z-order), while pane content
/// outside the popup rectangle is untouched (clipping).
#[test]
fn test_overlay_pass_renders_popup_over_mux_pane_content() {
    let area = Rect::new(0, 0, 40, 10);

    // Bottom pass: an ah-mux-ah pane full of recognizable content.
    let mut pane = AhPane::new("session".to_string(), 40, 10);
    // 9 lines of 40 'X's, CRLF-separated with no trailing newline, so rows 0..8
    // are filled and no scroll drops the top line.
    let line = "X".repeat(40);
    let filler: Vec<&str> = vec![line.as_str(); 9];
    pane.terminal_state_mut().process_data(filler.join("\r\n").as_bytes());

    let mut buf = Buffer::empty(area);
    render_terminal_state(pane.terminal_state(), area, &mut buf);
    // Sanity: the pane painted 'X' everywhere the popup will later cover / leave.
    assert_eq!(buf.cell((2, 2)).unwrap().symbol(), "X");
    assert_eq!(buf.cell((30, 2)).unwrap().symbol(), "X");

    // Overlay pass: a popup box over the left-middle of the surface.
    let popup_rect = Rect::new(4, 1, 16, 5);
    let overlay = FloatingOverlay::menu("popup", popup_rect, " Popup ", ["hello".to_string()], 0);
    let style = OverlayStyle::default();
    render_floating_overlay(&overlay, &mut buf, &style);

    // z-order: inside the popup, the pane 'X's are gone. The popup border sits
    // on the popup edge; the item text is written in the inner area.
    for y in popup_rect.y..popup_rect.y + popup_rect.height {
        for x in popup_rect.x..popup_rect.x + popup_rect.width {
            assert_ne!(
                buf.cell((x, y)).unwrap().symbol(),
                "X",
                "pane content at ({x},{y}) must be overwritten by the popup"
            );
        }
    }
    // The item text is present inside the popup.
    assert_eq!(row_text(&buf, 5, 2, 5), "hello", "popup item drawn on top");

    // Clipping: pane content well outside the popup rectangle is untouched.
    assert_eq!(
        buf.cell((30, 2)).unwrap().symbol(),
        "X",
        "content right of popup preserved"
    );
    assert_eq!(
        buf.cell((2, 8)).unwrap().symbol(),
        "X",
        "content below popup preserved"
    );
    assert_eq!(
        buf.cell((0, 0)).unwrap().symbol(),
        "X",
        "top-left corner preserved"
    );
}
