// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session-Viewer-UI-Extensions M5 — new `tui-testing` primitives.
//!
//! Validates the mouse **move / hover**, button-held **drag**, and
//! **content-addressed clicking** (`find_text` / `click_text`) primitives by
//! driving the `mouse-echo` guest in a real PTY: it locates the `[OPEN-FILE]`
//! label by content, sends a hover / click / drag at the located cell, and
//! asserts the guest echoes the same cell back — proving the primitives land on
//! the right cells without hard-coding coordinates.

#![cfg(unix)]

use std::time::Duration;
use tui_testing::TestedTerminalProgram;

const MOUSE_ECHO_BIN: &str = env!("CARGO_BIN_EXE_mouse-echo");

#[tokio::test]
async fn test_tui_testing_mouse_move_and_click_text_primitives() {
    let mut runner = TestedTerminalProgram::new(MOUSE_ECHO_BIN)
        .width(60)
        .height(20)
        .spawn()
        .await
        .expect("spawn mouse-echo guest");

    // Wait for the anchor UI to render.
    runner
        .wait_for_text("OPEN-FILE", Duration::from_secs(10))
        .await
        .expect("anchor label rendered");

    // Content addressing: the label is at a deterministic cell (row 1, col 11).
    let (col, row) = runner.find_text("OPEN-FILE").expect("locate OPEN-FILE");
    assert_eq!(
        (col, row),
        (11, 1),
        "find_text lands on the label's first cell"
    );
    // find_all_text finds exactly the one occurrence.
    assert_eq!(runner.find_all_text("OPEN-FILE").len(), 1);

    // The middle cell of the 9-char label the primitives click / hover.
    let mid = col + ("OPEN-FILE".len() as u16) / 2; // 11 + 4 = 15

    // Hover (mouse move): the guest echoes MOVE at the hovered cell.
    runner.hover_text("OPEN-FILE").await.expect("hover the label");
    runner
        .wait_for_text(&format!("MOVE {mid} {row}"), Duration::from_secs(5))
        .await
        .unwrap_or_else(|e| panic!("hover did not land on ({mid},{row}): {e}"));

    // Content-addressed click: the guest echoes CLICK at the clicked cell.
    let clicked = runner.click_text("OPEN-FILE", 0).await.expect("click the label");
    assert_eq!(
        clicked,
        (mid, row),
        "click_text clicks the label's middle cell"
    );
    runner
        .wait_for_text(&format!("CLICK {mid} {row}"), Duration::from_secs(5))
        .await
        .unwrap_or_else(|e| panic!("click did not land on ({mid},{row}): {e}"));

    // Button-held drag: from the label to a cell two rows down.
    runner
        .send_mouse_drag(mid, row, mid, row + 2)
        .await
        .expect("drag from the label");
    runner
        .wait_for_text(&format!("DRAG {mid} {}", row + 2), Duration::from_secs(5))
        .await
        .unwrap_or_else(|e| panic!("drag did not land on ({mid},{}): {e}", row + 2));

    // Requesting a missing occurrence is an error, not a panic.
    assert!(runner.click_text("OPEN-FILE", 5).await.is_err());

    let _ = runner.send("q").await;
}
