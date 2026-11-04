// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! LU-M5 draft capture (Live-Upgrades.md § Safe checkpoint, OD-4): the
//! half-typed input line is read from the screen at the checkpoint, kept in a
//! 0600 file outside the capture, and typed back after the resume without
//! being submitted.

use ah_agent_activity::{Draft, DraftStore, bracketed_paste, read_screen_draft};

#[test]
fn draft_is_read_from_the_input_line() {
    let screen = [
        "earlier output",
        "",
        "> fix the flaky test",
        "  ? for shortcuts",
    ];
    assert_eq!(
        read_screen_draft(&screen, "> "),
        Draft::Text("fix the flaky test".into())
    );
}

#[test]
fn empty_input_line_is_an_empty_draft() {
    let screen = ["done", "> "];
    assert_eq!(read_screen_draft(&screen, "> "), Draft::Empty);
}

/// A collapsed paste is not the text the person typed in full, so it cannot be
/// restored whole (OD-4): it counts as not readable.
#[test]
fn collapsed_paste_is_unreadable() {
    let screen = ["> [Pasted text #1 +40 lines]"];
    assert_eq!(read_screen_draft(&screen, "> "), Draft::Unreadable);
}

#[test]
fn no_idle_prompt_on_screen_is_unreadable() {
    let screen = ["a menu", "  1. Yes", "  2. No"];
    assert_eq!(read_screen_draft(&screen, "> "), Draft::Unreadable);
}

/// The paste markers make the restored text one paste, so a newline in it is
/// not a submit.
#[test]
fn bracketed_paste_wraps_text_without_submitting_it() {
    let bytes = bracketed_paste("line one\nline two");
    assert_eq!(bytes, b"\x1b[200~line one\nline two\x1b[201~".to_vec());
    assert!(!bytes.contains(&b'\r'));
}

#[test]
fn draft_file_is_private_and_removed_after_restore() {
    let dir = tempfile::tempdir().unwrap();
    let store = DraftStore::new(dir.path());
    let path = store.write("session-1", "my half-typed prompt").unwrap();

    assert_eq!(store.read("session-1").unwrap(), "my half-typed prompt");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "the draft is the person's own text");
    }

    store.remove("session-1").unwrap();
    assert!(!path.exists(), "deleted after a successful restore");
}
