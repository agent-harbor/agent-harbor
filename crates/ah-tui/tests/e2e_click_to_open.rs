// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session-Viewer-UI-Extensions M5 — click-to-open-file E2E.
//!
//! Spawns the **real** production session-viewer loop (the `click_to_open_harness`
//! binary runs `run_session_viewer` → `SwitchableSession`) in a real PTY, using
//! the **new** `tui-testing` `click_text` primitive to click a cited file path,
//! and asserts the resolved file opens in-viewer. This exercises the full chain
//! end-to-end: executor-side link emission (the real M4 scanner) → source-map
//! span → clickable hit zone drawn by the real render → the real
//! `handle_mouse_click` input path → in-viewer file open (per the active
//! `file-open-split-mode`).
//!
//! Placement note: this asserts the **in-viewer** placement (built-in `ah` mux,
//! `file-open-split-mode = none` full-screen), which is deterministic in a
//! headless PTY. Launching an external `$EDITOR` process in CI is fragile and is
//! covered instead by the command-assembly / external-mux unit tests
//! (`tests/click_to_open.rs`), so it is intentionally not spawned here.

#![cfg(unix)]

use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;
use std::time::Duration;
use tui_testing::TestedTerminalProgram;

const HARNESS_BIN: &str = env!("CARGO_BIN_EXE_click_to_open_harness");

#[tokio::test]
async fn e2e_click_file_path_opens_editor_in_session_viewer() {
    let log_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/test-logs/ah-tui/click-to-open");
    std::fs::create_dir_all(&log_dir).expect("create click-to-open E2E log directory");
    let log_path = log_dir.join(format!(
        "e2e-click-{}-{}.log",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    let mut log = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&log_path)
        .expect("create unique click-to-open E2E log");
    writeln!(log, "harness={HARNESS_BIN}").expect("write E2E log");
    let log_hint = || {
        let size = std::fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or(0);
        format!("log={} ({size} bytes)", log_path.display())
    };

    // A real workspace with a file the seeded terminal line cites.
    let dir = std::env::temp_dir().join(format!("ah-m5-e2e-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("notes.txt"), "HELLO-FROM-OPENED-FILE\n").unwrap();

    let mut runner = TestedTerminalProgram::new(HARNESS_BIN)
        .arg("--workspace")
        .arg(dir.to_str().unwrap())
        .arg("--file")
        .arg("notes.txt")
        .arg("--cols")
        .arg("60")
        .arg("--rows")
        .arg("12")
        .width(60)
        .height(12)
        .spawn()
        .await
        .unwrap_or_else(|error| panic!("spawn click-to-open harness: {error}; {}", log_hint()));

    // The seeded agent line cites the file — it renders as a clickable link.
    runner
        .wait_for_text("notes.txt", Duration::from_secs(20))
        .await
        .unwrap_or_else(|error| {
            writeln!(
                log,
                "initial_screen={:?}\nerror={error}",
                runner.screen_text()
            )
            .expect("write E2E failure log");
            panic!("cited path did not render; {}", log_hint())
        });

    // Click the path by content (new tui-testing primitive). This drives the
    // real click → open path in the running viewer.
    runner.click_text("notes.txt", 0).await.unwrap_or_else(|error| {
        writeln!(
            log,
            "pre_click_screen={:?}\nerror={error}",
            runner.screen_text()
        )
        .expect("write E2E failure log");
        panic!("click cited path: {error}; {}", log_hint())
    });

    // The resolved file opens in-viewer (full-screen): its content is now shown.
    runner
        .wait_for_text("HELLO-FROM-OPENED-FILE", Duration::from_secs(10))
        .await
        .unwrap_or_else(|e| {
            writeln!(
                log,
                "post_click_screen={:?}\nerror={e}",
                runner.screen_text()
            )
            .expect("write E2E failure log");
            panic!(
                "opened file content did not appear after click; screen was:\n{}\nerr: {e}; {}",
                runner.screen_text(),
                log_hint()
            )
        });

    writeln!(
        log,
        "final_screen={:?}\nresult=passed",
        runner.screen_text()
    )
    .expect("write successful E2E log");

    let _ = runner.send("q").await;
    let _ = std::fs::remove_dir_all(&dir);
}
