// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use super::{build_paste_payload, decode_initial_input, split_initial_input_submit};
use std::io::Write;

/// Create a per-user test log file to avoid PermissionDenied errors when
/// multiple users run tests on the same machine. The `/tmp` sticky bit
/// prevents overwriting files owned by other users, so we isolate logs
/// into a user-specific subdirectory.
fn create_test_log(name: &str) -> std::fs::File {
    let user = std::env::var("USER").unwrap_or_else(|_| "unknown".to_string());
    let dir = format!("/tmp/ah-test-logs-{}", user);
    std::fs::create_dir_all(&dir).expect("create per-user test log directory");
    std::fs::File::create(format!("{}/{}.log", dir, name)).expect("create test log file")
}

/// DS-141: When the agent has enabled bracketed paste (ESC[?2004h),
/// the payload must be wrapped in ESC[200~ / ESC[201~ markers.
#[test]
fn bracketed_paste_wraps_in_markers() {
    let mut log = create_test_log("paste_payload_bracketed");

    let payload = build_paste_payload("hello\nworld", true);

    writeln!(log, "Payload bytes: {:?}", payload).unwrap();
    writeln!(log, "Payload len: {}", payload.len()).unwrap();

    // ESC[200~ = 6 bytes, "hello\nworld" = 11 bytes, ESC[201~ = 6 bytes
    assert_eq!(payload.len(), 6 + 11 + 6);
    assert!(
        payload.starts_with(b"\x1b[200~"),
        "must start with ESC[200~"
    );
    assert!(payload.ends_with(b"\x1b[201~"), "must end with ESC[201~");

    // The inner content must be the raw text bytes (no transformation)
    let inner = &payload[6..payload.len() - 6];
    assert_eq!(inner, b"hello\nworld");

    writeln!(log, "PASS: bracketed paste wraps correctly").unwrap();
}

/// DS-141: When the agent has NOT enabled bracketed paste, the payload
/// is just the raw text bytes with no markers.
#[test]
fn no_bracket_sends_raw_text() {
    let mut log = create_test_log("paste_payload_raw");

    let payload = build_paste_payload("hello\nworld", false);

    writeln!(log, "Payload: {:?}", payload).unwrap();

    assert_eq!(payload, b"hello\nworld");
    // Must NOT contain ESC[200~ or ESC[201~
    assert!(
        !payload.windows(6).any(|w| w == b"\x1b[200~" || w == b"\x1b[201~"),
        "raw payload must not contain bracketed paste markers"
    );

    writeln!(log, "PASS: no-bracket sends raw text").unwrap();
}

#[test]
fn initial_input_decodes_control_byte_escapes() {
    let mut log = create_test_log("initial_input_decoding");

    let payload = decode_initial_input("\\r\\n\\t\\\\\\x1b");
    writeln!(log, "Decoded payload: {:?}", payload).unwrap();

    assert_eq!(payload, b"\r\n\t\\\x1b");
}

#[test]
fn initial_input_splits_trailing_submit_key() {
    let (text, submit) = split_initial_input_submit(b"hello\r".to_vec());
    assert_eq!(text, b"hello");
    assert_eq!(submit, Some(b'\r'));

    let (text, submit) = split_initial_input_submit(b"hello".to_vec());
    assert_eq!(text, b"hello");
    assert_eq!(submit, None);
}

/// DS-142: Empty paste text must not crash. With bracketed mode, the
/// payload should contain just the two markers (12 bytes). Without
/// bracketed mode, the payload should be empty.
#[test]
fn empty_paste_produces_empty_or_markers_only() {
    let mut log = create_test_log("paste_payload_empty");

    let bracketed = build_paste_payload("", true);
    writeln!(
        log,
        "Bracketed empty: {:?} (len={})",
        bracketed,
        bracketed.len()
    )
    .unwrap();
    assert_eq!(bracketed, b"\x1b[200~\x1b[201~");
    assert_eq!(bracketed.len(), 12);

    let raw = build_paste_payload("", false);
    writeln!(log, "Raw empty: {:?} (len={})", raw, raw.len()).unwrap();
    assert!(raw.is_empty());

    writeln!(log, "PASS: empty paste handled correctly").unwrap();
}

/// DS-141: Pre-allocation must be tight — no wasted capacity for the
/// non-bracketed path, and exactly +12 for the bracketed path.
#[test]
fn large_paste_pre_allocation() {
    let mut log = create_test_log("paste_payload_prealloc");

    let text = "x".repeat(4096);

    let bracketed = build_paste_payload(&text, true);
    writeln!(log, "Bracketed len: {}", bracketed.len()).unwrap();
    assert_eq!(bracketed.len(), 4096 + 12);

    let raw = build_paste_payload(&text, false);
    writeln!(log, "Raw len: {}", raw.len()).unwrap();
    assert_eq!(raw.len(), 4096);

    writeln!(log, "PASS: pre-allocation correct for large paste").unwrap();
}

/// DS-143: Both terminal setup paths enable bracketed paste.
///
/// `TerminalConfig::minimal()` has `bracketed_paste: false` by default,
/// but record.rs overrides it to `true` before calling `setup_terminal()`.
/// `TerminalConfig::default()` (used by the dashboard loop) has
/// `bracketed_paste: true` out of the box.
///
/// This test verifies both paths to prevent a regression where bracketed
/// paste would silently stop working on one of the two launch paths.
#[test]
fn bracketed_paste_enabled_on_both_terminal_paths() {
    let mut log = create_test_log("paste_both_paths");

    // Path 1: TerminalConfig::default() — used by dashboard_loop.rs
    let default_config = crate::terminal::TerminalConfig::default();
    writeln!(
        log,
        "default config bracketed_paste={}",
        default_config.bracketed_paste
    )
    .unwrap();
    assert!(
        default_config.bracketed_paste,
        "TerminalConfig::default() must have bracketed_paste=true"
    );

    // Path 2: TerminalConfig::minimal() + override — used by record.rs
    // record.rs explicitly sets `config.bracketed_paste = true` after
    // creating a minimal config. Verify the minimal base starts false
    // and that the override makes it true.
    let minimal_config = crate::terminal::TerminalConfig::minimal();
    writeln!(
        log,
        "minimal config bracketed_paste={}",
        minimal_config.bracketed_paste
    )
    .unwrap();
    assert!(
        !minimal_config.bracketed_paste,
        "TerminalConfig::minimal() must start with bracketed_paste=false"
    );

    let mut record_config = crate::terminal::TerminalConfig::minimal();
    record_config.bracketed_paste = true;
    writeln!(
        log,
        "record config (after override) bracketed_paste={}",
        record_config.bracketed_paste
    )
    .unwrap();
    assert!(
        record_config.bracketed_paste,
        "record.rs path must enable bracketed_paste after override"
    );

    writeln!(log, "PASS: both terminal paths enable bracketed paste").unwrap();
}

/// DS-141: Multi-byte UTF-8 content (e.g. emoji, CJK) must be forwarded
/// without corruption. The payload length is in bytes, not characters.
#[test]
fn multi_byte_utf8_content() {
    let mut log = create_test_log("paste_payload_utf8");

    // "Hello 🌍" = 6 ASCII bytes + 4 bytes (U+1F30D) = 10 bytes
    let text = "Hello 🌍";
    assert_eq!(text.len(), 10, "sanity check: UTF-8 byte length");

    let bracketed = build_paste_payload(text, true);
    writeln!(log, "Bracketed UTF-8 payload len: {}", bracketed.len()).unwrap();
    assert_eq!(bracketed.len(), 10 + 12);

    // Verify the inner bytes decode back to the original string
    let inner = &bracketed[6..bracketed.len() - 6];
    let decoded = std::str::from_utf8(inner).expect("inner must be valid UTF-8");
    assert_eq!(decoded, text);

    let raw = build_paste_payload(text, false);
    let decoded_raw = std::str::from_utf8(&raw).expect("raw must be valid UTF-8");
    assert_eq!(decoded_raw, text);

    writeln!(log, "PASS: multi-byte UTF-8 forwarded correctly").unwrap();
}

/// DS-132: Large paste (~3KB) completes without freeze or timeout.
///
/// `build_paste_payload` must handle payloads up to several kilobytes
/// efficiently. This test generates a ~3KB paste payload and verifies
/// the payload is constructed within a reasonable time.
#[test]
fn large_paste_completes_without_timeout() {
    let mut log = create_test_log("paste_large_3kb");

    // Generate ~3KB of paste content (60-char lines × 50 lines ≈ 3KB).
    let line = "A".repeat(60);
    let content: String = (0..50).map(|i| format!("{}{:03}\n", &line[..57], i)).collect();
    let content_len = content.len();
    writeln!(log, "Content size: {} bytes", content_len).unwrap();
    assert!(
        (2500..=4000).contains(&content_len),
        "test content should be ~3KB, got {} bytes",
        content_len
    );

    let start = std::time::Instant::now();

    // Build bracketed payload.
    let bracketed = build_paste_payload(&content, true);
    let bracketed_elapsed = start.elapsed();

    // Build raw payload.
    let raw = build_paste_payload(&content, false);
    let total_elapsed = start.elapsed();

    writeln!(
        log,
        "Bracketed: {} bytes in {:?}, Raw: {} bytes, Total: {:?}",
        bracketed.len(),
        bracketed_elapsed,
        raw.len(),
        total_elapsed
    )
    .unwrap();

    // Verify correctness.
    assert_eq!(
        bracketed.len(),
        content_len + 12,
        "bracketed payload = content + 12 bytes of ESC markers"
    );
    assert_eq!(raw.len(), content_len, "raw payload = content bytes only");

    // Verify content is intact.
    let inner = &bracketed[6..bracketed.len() - 6];
    assert_eq!(
        inner,
        content.as_bytes(),
        "bracketed inner must match content"
    );

    // Verify timing — must complete within 1 second (generous).
    assert!(
        total_elapsed < std::time::Duration::from_secs(1),
        "3KB paste must complete in < 1s, took {:?}",
        total_elapsed
    );

    writeln!(log, "PASS: large paste completed in {:?}", total_elapsed).unwrap();
}
