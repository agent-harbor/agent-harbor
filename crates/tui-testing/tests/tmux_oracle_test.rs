// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests for the real-terminal (`tmux`) oracle in `tui_testing::tmux_oracle`.

#![cfg(unix)]

use std::io::Write as _;
use std::time::Duration;

use tui_testing::tmux_oracle::{
    TmuxTerminal, assert_screen_rows_match, assert_vt100_matches_tmux, diff_screen_rows,
    expand_tabs, replay_bytes_in_tmux, tmux_available,
};

#[test]
fn expand_tabs_and_diff_screen_rows_report_exact_mismatch() {
    assert_eq!(expand_tabs("a\tb\tc"), "a       b       c");
    assert_eq!(expand_tabs("\tX"), "        X");

    let a = vec!["row 0".to_string(), "row 1 good".to_string()];
    let b = vec!["row 0".to_string(), "row 1 drift".to_string()];
    assert!(diff_screen_rows("direct", &a, "ah", &a).is_none());

    let diff = diff_screen_rows("direct", &a, "ah", &b).expect("expected diff");
    assert!(
        diff.contains("1 of 2 rows differed"),
        "unexpected diff: {diff}"
    );
    assert!(diff.contains("row 01"), "unexpected diff: {diff}");
    assert!(diff.contains("row 1 good"), "unexpected diff: {diff}");
    assert!(diff.contains("row 1 drift"), "unexpected diff: {diff}");
    assert!(assert_screen_rows_match("direct", &a, "ah", &b).is_err());
}

#[test]
fn vt100_matches_real_tmux_on_cbt_hpa_rep_and_unicode_tables() {
    if !tmux_available() {
        let _ = writeln!(std::io::stderr(), "skipping: tmux unavailable");
        return;
    }

    let stream = concat!(
        "\x1b[2J\x1b[H",
        "\x1b[6`\u{2584}\u{2580}\u{2580}\u{2584} \x1b[7bAntigravity CLI\r\n",
        "\u{250c}\u{2500}\x1b[9b\u{252c}\u{2500}\x1b[9b\u{2510}\r\n",
        "\u{2502} Sequence \u{2502} Code     \u{2502}\r\n",
        "\u{2514}\u{2500}\x1b[9b\u{2534}\u{2500}\x1b[9b\u{2518}\r\n",
        "prefix: ........................................................",
        "\x1b[7Z",
        "REPLACED",
    );

    let snap = assert_vt100_matches_tmux(80, 12, stream.as_bytes())
        .expect("vt100 and real tmux must agree on HPA/REP/CBT + box drawing");
    assert_eq!(
        snap.rows[0],
        "     \u{2584}\u{2580}\u{2580}\u{2584}        Antigravity CLI"
    );
    assert!(snap.rows[4].starts_with("prefix: REPLACED"));
    assert_eq!(snap.cursor, (4, 16));

    // Also verify replay_bytes_in_tmux preserves literal newline semantics under stty -opost.
    let lf_only = b"abc\ndef";
    let lf_snap = replay_bytes_in_tmux(40, 6, lf_only).expect("replay lf-only");
    assert_eq!(lf_snap.rows[0], "abc");
    assert_eq!(lf_snap.rows[1], "   def");
    assert_eq!(lf_snap.cursor, (1, 6));
}

#[test]
fn tmux_terminal_drives_interactive_shell_and_captures_settled_output() {
    if !tmux_available() {
        let _ = writeln!(std::io::stderr(), "skipping: tmux unavailable");
        return;
    }

    let script =
        "printf 'READY> ' ; IFS= read -r line ; printf '\\nECHO:%s\\nDONE\\n' \"$line\" ; sleep 30";
    let term = TmuxTerminal::start_script_temp("echo", script, 80, 10)
        .expect("start private tmux terminal");

    term.wait_until(
        Duration::from_secs(10),
        |_| {},
        |screen| screen.contains("READY>"),
    )
    .expect("shell prompt should appear");

    term.type_text("hello parity").expect("type text");
    term.send_keys(&["Enter"]).expect("send Enter");

    let final_screen = term
        .wait_until(
            Duration::from_secs(10),
            |_| {},
            |screen| screen.contains("DONE"),
        )
        .expect("echo output should appear");
    assert!(
        final_screen.contains("ECHO:hello parity"),
        "unexpected screen:\n{final_screen}"
    );

    let settled = term
        .wait_until_settled(Duration::from_millis(200), Duration::from_secs(3))
        .expect("wait_until_settled");
    assert!(settled.contains("ECHO:hello parity"));
}
