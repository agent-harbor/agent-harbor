// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! T2 — a single static frame renders on **both** surfaces: the WebUI HTML frame
//! is relayed into its contribution box over the SSE fan-out (demuxed by
//! contribution id), and the TUI ANSI frame VT-parses and composites into the
//! host-allocated `Rect`.

mod common;

use ah_plugin_protocol::compositor::render_ansi_to_grid;
use ah_plugin_protocol::messages::{Message, PanelTuiFrameParams, PanelWebFrameParams};
use ah_plugin_protocol::relay::{WEB_FRAME_EVENT, WebFramePayload, web_frame_to_sse};

#[test]
fn test_static_frame_renders_on_both_surfaces() {
    // ---- WebUI surface: HTML frame morphs into its box via the SSE relay ----
    let web_msg: Message = serde_json::from_value(common::load_golden("panel_web_frame")).unwrap();
    let web: PanelWebFrameParams = web_msg.params_as().unwrap();

    let sse = web_frame_to_sse(&web);
    assert_eq!(sse.event, WEB_FRAME_EVENT);
    let payload: WebFramePayload = serde_json::from_str(&sse.data).unwrap();
    // The frame is routed to the correct contribution box (the demux key)...
    assert_eq!(payload.contribution_id, "hello-panel:hello");
    // ...carries the plugin's HTML fragment verbatim for the browser to morph...
    assert_eq!(
        payload.html,
        "<div class=\"hello-panel\"><h2>Hello, Panel!</h2><p>tick 0</p></div>"
    );
    // ...and preserves the requested morph strategy.
    assert_eq!(payload.morph, "outer");

    // ---- TUI surface: ANSI frame composites into a fixed 20x3 Rect ----
    let tui_msg: Message = serde_json::from_value(common::load_golden("panel_tui_frame")).unwrap();
    let tui: PanelTuiFrameParams = tui_msg.params_as().unwrap();
    let ansi = tui.ansi.expect("tui golden carries an ansi frame");

    let grid = render_ansi_to_grid(ansi.as_bytes(), 20, 3);
    assert_eq!(grid.rows.len(), 3, "box height is respected");
    assert_eq!(grid.rows[0], "Hello Panel");
    assert_eq!(grid.rows[1], "");
    assert_eq!(grid.rows[2], "");

    // "Hello" (cols 0..=4 of row 0) is rendered bold; the space and "Panel" are not.
    let expected_bold: Vec<(u16, u16)> = (0..5).map(|c| (0u16, c)).collect();
    assert_eq!(grid.bold_cells, expected_bold);
}

/// A frame that would overflow its box is clipped to the `Rect` — a plugin can
/// never draw outside the host-allocated region. The virtual terminal is sized
/// to the box, so content is confined to exactly `w`×`h` cells.
#[test]
fn test_ansi_frame_clipped_to_box() {
    let ansi = b"OVERFLOWING LINE THAT IS FAR TOO WIDE FOR THE BOX";
    let grid = render_ansi_to_grid(ansi, 8, 6);
    assert_eq!(grid.rows.len(), 6, "exactly the box height, nothing more");
    for row in &grid.rows {
        assert!(
            row.chars().count() <= 8,
            "no row exceeds the box width (got {:?})",
            row
        );
    }
    // Some of the frame content is visible inside the box (it is not blank),
    // confirming the frame was composited but confined to the 8x6 region.
    assert!(
        grid.rows.iter().any(|r| !r.is_empty()),
        "the composited box should contain some of the frame content"
    );
}

/// Each text attribute a frame draws with (bold, dim, italic, underline,
/// reverse) lands on its own cells, and plain text carries none of them
/// (issues/2026-11-03-the-session-viewer-drops-the-dim-attribute-so-claude-codes-suggestions-look-typed.org).
#[test]
fn test_ansi_frame_keeps_each_text_attribute() {
    use ah_plugin_protocol::compositor::composite_ansi_into_rect;
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;
    use ratatui::style::{Color, Modifier};

    let ansi = b"\x1b[1mB\x1b[0m\x1b[2mD\x1b[0m\x1b[3mI\x1b[0m\x1b[4mU\x1b[0m\x1b[7mR\x1b[0mP";
    let area = Rect::new(0, 0, 8, 1);
    let mut buf = Buffer::empty(area);
    composite_ansi_into_rect(ansi, area, &mut buf, Color::Reset);

    let all = Modifier::BOLD
        | Modifier::DIM
        | Modifier::ITALIC
        | Modifier::UNDERLINED
        | Modifier::REVERSED;
    let expected = [
        ("B", Modifier::BOLD),
        ("D", Modifier::DIM),
        ("I", Modifier::ITALIC),
        ("U", Modifier::UNDERLINED),
        ("R", Modifier::REVERSED),
        ("P", Modifier::empty()),
    ];
    for (col, (symbol, modifier)) in expected.into_iter().enumerate() {
        let cell = &buf[(col as u16, 0)];
        assert_eq!(cell.symbol(), symbol, "col {col}");
        assert_eq!(cell.modifier & all, modifier, "attributes of {symbol:?}");
    }
}

/// A wide cell holding more than one character (an emoji cluster, a
/// character with VS16) is drawn with all its characters, without a ZWJ it
/// ends with, as one grapheme over both its columns; a cell in the last
/// column the parser kept one column wide draws its first character
/// (specs/Plugin-Framework.md, "The Frame Protocol", TUI "Cells").
/// Drawing only the first character dropped the rest of each cluster
/// (issues/2026-11-09-the-plugin-compositor-draws-only-the-first-character-of-a-cell.org).
#[test]
fn test_ansi_frame_draws_a_wide_cell_whole() {
    use ah_plugin_protocol::compositor::composite_ansi_into_rect;
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;
    use ratatui::style::Color;

    let ansi = "\u{2764}\u{fe0f}\u{200d}\u{1f525}A\u{1f1e7}\u{1f1ec}B\u{1f44d}\u{1f3fd}C\u{26a0}\u{fe0f}D\r\n\
        \u{1f9d1}\u{200d}E\x1b[2;12H\u{26a0}\u{fe0f}";
    let area = Rect::new(0, 0, 12, 2);
    let mut buf = Buffer::empty(area);
    composite_ansi_into_rect(ansi.as_bytes(), area, &mut buf, Color::Reset);

    let expected = [
        (0, 0, "\u{2764}\u{fe0f}\u{200d}\u{1f525}"),
        (2, 0, "A"),
        (3, 0, "\u{1f1e7}\u{1f1ec}"),
        (5, 0, "B"),
        (6, 0, "\u{1f44d}\u{1f3fd}"),
        (8, 0, "C"),
        (9, 0, "\u{26a0}\u{fe0f}"),
        (11, 0, "D"),
        // ADULT and a trailing ZWJ: drawn without the ZWJ
        (0, 1, "\u{1f9d1}"),
        (2, 1, "E"),
        // VS16 in the last column: one column wide, its first character
        (11, 1, "\u{26a0}"),
    ];
    for (col, row, symbol) in expected {
        assert_eq!(buf[(col, row)].symbol(), symbol, "row {row}, col {col}");
    }
}
