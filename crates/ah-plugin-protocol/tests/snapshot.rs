// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! X1 — T2 consumer golden: a golden `panel/tui/frame` ANSI frame VT-parses to
//! the expected text cell-grid snapshot (pure Rust, no terminal). The companion
//! WebUI half (a golden `panel/web/frame` → serialized DOM snapshot) lives in the
//! JS Plugin Host under the same test name. Also proves the new X1 Core→Host
//! messages round-trip through their typed params.

mod common;

use ah_plugin_protocol::compositor::render_ansi_to_grid;
use ah_plugin_protocol::messages::{
    ContributionEventParams, ContributionResizeParams, Message, PanelTuiFrameParams,
};

#[test]
fn test_panel_golden_frame_renders_to_snapshot() {
    // The golden ANSI frame VT-parses into a deterministic 20x3 cell grid.
    let tui_msg: Message = serde_json::from_value(common::load_golden("panel_tui_frame")).unwrap();
    let tui: PanelTuiFrameParams = tui_msg.params_as().unwrap();
    let ansi = tui.ansi.expect("tui golden carries an ansi frame");

    let grid = render_ansi_to_grid(ansi.as_bytes(), 20, 3);

    // Byte-exact text cell-grid snapshot: row 0 renders the frame, the rest blank.
    assert_eq!(
        grid.rows,
        vec!["Hello Panel".to_string(), String::new(), String::new()]
    );
    // "Hello" (row 0, cols 0..=4) is bold; nothing else is.
    let expected_bold: Vec<(u16, u16)> = (0..5).map(|c| (0u16, c)).collect();
    assert_eq!(grid.bold_cells, expected_bold);
}

#[test]
fn test_x1_messages_roundtrip_through_typed_params() {
    // contribution/event
    let ev_msg: Message =
        serde_json::from_value(common::load_golden("contribution_event")).unwrap();
    let ev: ContributionEventParams = ev_msg.params_as().unwrap();
    assert_eq!(ev.contribution_id, "hello-panel:hello");
    assert_eq!(ev.surface, "web");
    assert_eq!(ev.event.event_type, "action");
    assert_eq!(ev.event.name.as_deref(), Some("refresh"));

    // contribution/resize
    let rz_msg: Message =
        serde_json::from_value(common::load_golden("contribution_resize")).unwrap();
    let rz: ContributionResizeParams = rz_msg.params_as().unwrap();
    assert_eq!(rz.contribution_id, "hello-panel:hello");
    assert_eq!(rz.box_size.w, 30);
    assert_eq!(rz.box_size.h, 8);

    // Serializing back yields the same method + params (no field loss).
    let round = Message::notification("contribution/event", &ev);
    assert_eq!(round.method, "contribution/event");
    let re: ContributionEventParams = round.params_as().unwrap();
    assert_eq!(re, ev);
}
