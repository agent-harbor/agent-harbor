// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests of `HeadlessPaneFilter`. Split out of `record.rs` to keep it under
//! the repository's file-size limit; they reach the recorder through `super`.

use super::HeadlessPaneFilter;
use std::io::Write;
use std::time::SystemTime;

struct TestLog {
    file: std::fs::File,
    path: std::path::PathBuf,
}

impl TestLog {
    fn new(test_name: &str) -> Self {
        let mut dir = std::env::temp_dir();
        dir.push("ah_tui_logs");
        std::fs::create_dir_all(&dir).expect("create log directory");

        let timestamp =
            SystemTime::now().duration_since(std::time::UNIX_EPOCH).expect("valid time");
        let file_name = format!(
            "{}_{}_{}.log",
            test_name,
            std::process::id(),
            timestamp.as_nanos()
        );
        dir.push(file_name);
        let file = std::fs::File::create(&dir).expect("create log file");
        Self { file, path: dir }
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        let _ = self.file.flush();
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr(),
                "test log: {} ({} bytes)",
                self.path.display(),
                size
            );
        }
    }
}

/// Helper: filter a single chunk and return the output bytes.
fn filter_one(data: &[u8]) -> Vec<u8> {
    let mut f = HeadlessPaneFilter::new(24, 80);
    let mut out = Vec::new();
    f.filter_chunk(data, &mut out);
    f.flush_pending(&mut out);
    out
}

/// Helper: filter across two chunks and return the combined output.
fn filter_two(chunk1: &[u8], chunk2: &[u8]) -> Vec<u8> {
    let mut f = HeadlessPaneFilter::new(24, 80);
    let mut out = Vec::new();
    f.filter_chunk(chunk1, &mut out);
    f.filter_chunk(chunk2, &mut out);
    f.flush_pending(&mut out);
    out
}

#[test]
fn headless_filter_single_enable() {
    let mut log = TestLog::new("headless_filter_single_enable");
    let result = filter_one(b"\x1b[?1000h");
    let _ = writeln!(log.file, "input=ESC[?1000h, output={:?}", result);
    assert!(result.is_empty(), "X11 mouse enable should be stripped");
}

#[test]
fn headless_filter_single_disable() {
    let mut log = TestLog::new("headless_filter_single_disable");
    let result = filter_one(b"\x1b[?1000l");
    let _ = writeln!(log.file, "input=ESC[?1000l, output={:?}", result);
    assert!(result.is_empty(), "X11 mouse disable should be stripped");
}

#[test]
fn headless_filter_all_mouse_modes() {
    let mut log = TestLog::new("headless_filter_all_mouse_modes");
    // Test each individual mouse mode (enable and disable).
    let modes = [
        (b"\x1b[?9h" as &[u8], "X10 compat enable"),
        (b"\x1b[?9l", "X10 compat disable"),
        (b"\x1b[?1000h", "X11 Normal enable"),
        (b"\x1b[?1000l", "X11 Normal disable"),
        (b"\x1b[?1002h", "Button Event enable"),
        (b"\x1b[?1002l", "Button Event disable"),
        (b"\x1b[?1003h", "Any Event enable"),
        (b"\x1b[?1003l", "Any Event disable"),
        (b"\x1b[?1005h", "UTF-8 Mouse enable"),
        (b"\x1b[?1005l", "UTF-8 Mouse disable"),
        (b"\x1b[?1006h", "SGR Extended enable"),
        (b"\x1b[?1006l", "SGR Extended disable"),
        (b"\x1b[?1015h", "URXVT Extended enable"),
        (b"\x1b[?1015l", "URXVT Extended disable"),
        (b"\x1b[?1016h", "SGR Pixel enable"),
        (b"\x1b[?1016l", "SGR Pixel disable"),
    ];
    for (seq, label) in modes {
        let result = filter_one(seq);
        let _ = writeln!(log.file, "{label}: output={:?}", result);
        assert!(
            result.is_empty(),
            "{label} should be stripped, got {result:?}"
        );
    }
}

#[test]
fn headless_filter_all_alt_screen_modes() {
    let mut log = TestLog::new("headless_filter_all_alt_screen_modes");
    // All alternate screen mode variants should be stripped.
    let modes = [
        (b"\x1b[?47h" as &[u8], "alt screen old enable"),
        (b"\x1b[?47l", "alt screen old disable"),
        (b"\x1b[?1047h", "alt screen clear enable"),
        (b"\x1b[?1047l", "alt screen clear disable"),
        (b"\x1b[?1049h", "alt screen+cursor enable"),
        (b"\x1b[?1049l", "alt screen+cursor disable"),
    ];
    for (seq, label) in modes {
        let result = filter_one(seq);
        let _ = writeln!(log.file, "{label}: output={:?}", result);
        assert!(
            result.is_empty(),
            "{label} should be stripped, got {result:?}"
        );
    }
}

#[test]
fn headless_filter_multiple_in_one_chunk() {
    let mut log = TestLog::new("headless_filter_multiple_in_one_chunk");
    // Multiple stripped sequences concatenated in a single chunk.
    let mut input = Vec::new();
    input.extend_from_slice(b"\x1b[?1000h");
    input.extend_from_slice(b"\x1b[?1006h");
    input.extend_from_slice(b"\x1b[?1003h");
    let result = filter_one(&input);
    let _ = writeln!(log.file, "output={:?}", result);
    assert!(
        result.is_empty(),
        "multiple stripped sequences should all be removed"
    );
}

#[test]
fn headless_filter_combined_form_all_stripped() {
    let mut log = TestLog::new("headless_filter_combined_form_all_stripped");
    // Combined form: \x1b[?1000;1006h — both are stripped modes.
    let result = filter_one(b"\x1b[?1000;1006h");
    let _ = writeln!(log.file, "input=ESC[?1000;1006h, output={:?}", result);
    assert!(
        result.is_empty(),
        "combined all-stripped form should be discarded entirely"
    );
}

#[test]
fn headless_filter_combined_form_mixed() {
    let mut log = TestLog::new("headless_filter_combined_form_mixed");
    // Combined form: \x1b[?1000;25h — 1000 is stripped, 25 is cursor show.
    let result = filter_one(b"\x1b[?1000;25h");
    let _ = writeln!(log.file, "input=ESC[?1000;25h, output={:?}", result);
    assert_eq!(
        result, b"\x1b[?25h",
        "mixed form should keep non-stripped modes"
    );
}

#[test]
fn headless_filter_combined_form_mixed_multiple() {
    let mut log = TestLog::new("headless_filter_combined_form_mixed_multiple");
    // \x1b[?25;1000;7;1006l — stripped modes 1000/1006 removed, 25/7 kept.
    let result = filter_one(b"\x1b[?25;1000;7;1006l");
    let _ = writeln!(log.file, "input=ESC[?25;1000;7;1006l, output={:?}", result);
    assert_eq!(
        result, b"\x1b[?25;7l",
        "mixed form should keep all non-stripped modes in order"
    );
}

#[test]
fn headless_filter_combined_alt_screen_and_mouse_stripped() {
    let mut log = TestLog::new("headless_filter_combined_alt_screen_and_mouse_stripped");
    // Combined form mixing alt screen (1049) and mouse (1000) — both stripped.
    let result = filter_one(b"\x1b[?1049;1000h");
    let _ = writeln!(log.file, "input=ESC[?1049;1000h, output={:?}", result);
    assert!(
        result.is_empty(),
        "combined alt-screen + mouse should be stripped entirely"
    );
}

#[test]
fn headless_filter_combined_alt_screen_mixed() {
    let mut log = TestLog::new("headless_filter_combined_alt_screen_mixed");
    // Combined form: \x1b[?1049;25h — 1049 is stripped, 25 is cursor show.
    let result = filter_one(b"\x1b[?1049;25h");
    let _ = writeln!(log.file, "input=ESC[?1049;25h, output={:?}", result);
    assert_eq!(
        result, b"\x1b[?25h",
        "mixed alt-screen form should keep non-stripped modes"
    );
}

#[test]
fn headless_filter_normal_escapes_pass_through() {
    let mut log = TestLog::new("headless_filter_normal_escapes_pass_through");
    // CSI sequences that are NOT DEC private mode (no '?') should pass through.
    let input = b"\x1b[2J"; // Clear screen
    let result = filter_one(input);
    let _ = writeln!(log.file, "input=ESC[2J, output={:?}", result);
    assert_eq!(
        result,
        input.as_slice(),
        "non-DEC-private CSI should pass through"
    );
}

#[test]
fn headless_filter_dec_private_non_stripped_passes_through() {
    let mut log = TestLog::new("headless_filter_dec_private_non_stripped_passes_through");
    // DEC private modes that are NOT in HEADLESS_STRIPPED_MODES should pass through.
    let input = b"\x1b[?25h"; // Show cursor
    let result = filter_one(input);
    let _ = writeln!(log.file, "input=ESC[?25h, output={:?}", result);
    assert_eq!(
        result,
        input.as_slice(),
        "DEC show cursor should pass through"
    );
}

#[test]
fn headless_filter_non_escape_data_passes_through() {
    let mut log = TestLog::new("headless_filter_non_escape_data_passes_through");
    let input = b"Hello, world!\n";
    let result = filter_one(input);
    let _ = writeln!(log.file, "output_len={}", result.len());
    assert_eq!(
        result,
        input.as_slice(),
        "plain text should pass through unchanged"
    );
}

#[test]
fn headless_filter_interleaved_data() {
    let mut log = TestLog::new("headless_filter_interleaved_data");
    // Normal text, then stripped sequence, then more text.
    let mut input = Vec::new();
    input.extend_from_slice(b"before");
    input.extend_from_slice(b"\x1b[?1003h");
    input.extend_from_slice(b"after");
    let result = filter_one(&input);
    let _ = writeln!(log.file, "output={:?}", String::from_utf8_lossy(&result));
    assert_eq!(
        result, b"beforeafter",
        "only stripped sequence should be removed"
    );
}

#[test]
fn headless_filter_split_across_chunks() {
    let mut log = TestLog::new("headless_filter_split_across_chunks");
    // Split \x1b[?1000h at various boundary points.
    let full = b"\x1b[?1000h";

    for split_at in 1..full.len() {
        let chunk1 = &full[..split_at];
        let chunk2 = &full[split_at..];
        let result = filter_two(chunk1, chunk2);
        let _ = writeln!(
            log.file,
            "split_at={split_at}: chunk1={chunk1:?}, chunk2={chunk2:?}, output={result:?}"
        );
        assert!(
            result.is_empty(),
            "split at {split_at} should still strip: got {result:?}"
        );
    }
}

#[test]
fn headless_filter_split_with_surrounding_data() {
    let mut log = TestLog::new("headless_filter_split_with_surrounding_data");
    // "hello\x1b[?10" in chunk 1, "03hworld" in chunk 2.
    let result = filter_two(b"hello\x1b[?10", b"03hworld");
    let _ = writeln!(log.file, "output={:?}", String::from_utf8_lossy(&result));
    assert_eq!(
        result, b"helloworld",
        "stripped seq split across chunks with surrounding data"
    );
}

#[test]
fn headless_filter_non_csi_escape_passes_through() {
    let mut log = TestLog::new("headless_filter_non_csi_escape_passes_through");
    // ESC followed by something other than '[' — e.g. ESC 'c' (RIS).
    let input = b"\x1bc";
    let result = filter_one(input);
    let _ = writeln!(log.file, "input=ESC c, output={:?}", result);
    assert_eq!(
        result,
        input.as_slice(),
        "non-CSI escape should pass through"
    );
}

#[test]
fn headless_filter_empty_input() {
    let mut log = TestLog::new("headless_filter_empty_input");
    let result = filter_one(b"");
    let _ = writeln!(log.file, "output_len={}", result.len());
    assert!(result.is_empty(), "empty input should produce empty output");
}

#[test]
fn headless_filter_alternate_screen_stripped() {
    let mut log = TestLog::new("headless_filter_alternate_screen_stripped");
    // DEC alternate screen sequences (1049) are now stripped to keep the pane
    // in primary screen for dead-pane scroll and copy-mode scrollback.
    let enable = b"\x1b[?1049h";
    let disable = b"\x1b[?1049l";
    let result_enable = filter_one(enable);
    let result_disable = filter_one(disable);
    let _ = writeln!(
        log.file,
        "enable={:?}, disable={:?}",
        result_enable, result_disable
    );
    assert!(
        result_enable.is_empty(),
        "alt screen enable should be stripped"
    );
    assert!(
        result_disable.is_empty(),
        "alt screen disable should be stripped"
    );
}

#[test]
fn headless_filter_bracketed_paste_passes_through() {
    let mut log = TestLog::new("headless_filter_bracketed_paste_passes_through");
    // Bracketed paste mode (2004) is NOT a stripped mode.
    let enable = b"\x1b[?2004h";
    let disable = b"\x1b[?2004l";
    let result_enable = filter_one(enable);
    let result_disable = filter_one(disable);
    let _ = writeln!(
        log.file,
        "enable={:?}, disable={:?}",
        result_enable, result_disable
    );
    assert_eq!(
        result_enable,
        enable.as_slice(),
        "bracketed paste enable should pass through"
    );
    assert_eq!(
        result_disable,
        disable.as_slice(),
        "bracketed paste disable should pass through"
    );
}

#[test]
fn headless_filter_realistic_agent_startup() {
    let mut log = TestLog::new("headless_filter_realistic_agent_startup");
    // Simulate a realistic sequence: agent enters alt screen, enables mouse modes,
    // shows cursor, then sends some output. Alt screen and mouse are stripped.
    let mut input = Vec::new();
    input.extend_from_slice(b"\x1b[?1049h"); // Enter alt screen (stripped)
    input.extend_from_slice(b"\x1b[?25l"); // Hide cursor (kept)
    input.extend_from_slice(b"\x1b[?1000h"); // X11 mouse (stripped)
    input.extend_from_slice(b"\x1b[?1002h"); // Button event mouse (stripped)
    input.extend_from_slice(b"\x1b[?1003h"); // Any event mouse (stripped)
    input.extend_from_slice(b"\x1b[?1006h"); // SGR extended mouse (stripped)
    input.extend_from_slice(b"Agent output here\r\n");
    input.extend_from_slice(b"\x1b[?25h"); // Show cursor (kept)

    let result = filter_one(&input);
    let _ = writeln!(log.file, "output={:?}", String::from_utf8_lossy(&result));

    // Expected: hide cursor, output, show cursor — no alt screen or mouse seqs.
    let mut expected = Vec::new();
    expected.extend_from_slice(b"\x1b[?25l");
    expected.extend_from_slice(b"Agent output here\r\n");
    expected.extend_from_slice(b"\x1b[?25h");
    assert_eq!(
        result, expected,
        "realistic startup should strip alt screen and mouse sequences"
    );
}

/// agy's sign-in interstitial (HL19, `specs/ah-agent-record.md` § 7.2):
/// a line on the main screen, a switch to the alternate screen, which is
/// cleared and gets the banner, the leave, and the session drawn from the
/// cursor the leave restores, clearing only from there down.
const MAIN_LINE: &[u8] = b"main screen line\r\n";
const BANNER: &str = "You are currently not signed in.";
fn agy_like_stream() -> Vec<u8> {
    let mut stream = Vec::new();
    stream.extend_from_slice(MAIN_LINE);
    stream.extend_from_slice(b"\x1b[?1049h\x1b[H\x1b[2J");
    stream.extend_from_slice(b"Welcome to the Antigravity CLI. ");
    stream.extend_from_slice(BANNER.as_bytes());
    stream.extend_from_slice(b"\r\nSigning in...\r\n\r\nSelect login method:\r\n");
    stream.extend_from_slice(b"\x1b[?1049l");
    stream.extend_from_slice(b"session prompt >\x1b[J");
    stream
}

/// The pane's visible text after `output` is written to a 24x80 terminal.
fn pane_after(output: &[u8]) -> String {
    let mut pane = vt100::Parser::new(24, 80, 0);
    pane.process(output);
    pane.screen().contents()
}

/// The leave redraws the main screen saved at the switch, in its place in
/// the stream: the banner is gone from the pane, the main screen's line
/// is back, and the session lands under it, where the agent drew it. The
/// switches themselves never reach the pane. Fails with the leave
/// ignored, as before HL19 (the banner stays above the session).
#[test]
fn headless_filter_leave_redraws_the_main_screen() {
    let mut log = TestLog::new("headless_filter_leave_redraws_the_main_screen");
    let output = filter_one(&agy_like_stream());
    let pane = pane_after(&output);
    let _ = writeln!(
        log.file,
        "output={:?}\npane:\n{pane}",
        String::from_utf8_lossy(&output)
    );
    assert!(
        !pane.contains(BANNER),
        "the banner is not on the pane:\n{pane}"
    );
    assert!(
        !pane.contains("Select login method"),
        "nor the menu:\n{pane}"
    );
    assert_eq!(
        pane.lines().take(2).collect::<Vec<_>>(),
        ["main screen line", "session prompt >"],
        "the main screen is back, the session under it:\n{pane}"
    );
    assert!(
        !output.windows(5).any(|w| w == b"\x1b[?10" || w == b"\x1b[?47"),
        "no alternate-screen switch reaches the pane: {:?}",
        String::from_utf8_lossy(&output)
    );
}

/// The same stream, split at every byte: the switches are recognised
/// across chunk boundaries and the pane model is fed in order.
#[test]
fn headless_filter_leave_redraws_across_chunk_boundaries() {
    let mut log = TestLog::new("headless_filter_leave_redraws_across_chunks");
    let stream = agy_like_stream();
    let mut f = HeadlessPaneFilter::new(24, 80);
    let mut output = Vec::new();
    for byte in &stream {
        f.filter_chunk(std::slice::from_ref(byte), &mut output);
    }
    f.flush_pending(&mut output);
    let pane = pane_after(&output);
    let _ = writeln!(log.file, "pane:\n{pane}");
    assert_eq!(
        pane,
        pane_after(&filter_one(&stream)),
        "chunking changes nothing"
    );
    assert!(
        !pane.contains(BANNER),
        "the banner is not on the pane:\n{pane}"
    );
}

/// A switch combined with mouse modes (`CSI ? 1049 ; 1006 h`) and with a
/// mode that is kept (`CSI ? 1049 ; 2004 l`) is emulated too; a second
/// switch before the leave keeps the first saved screen, and a leave
/// without a switch writes nothing.
#[test]
fn headless_filter_emulates_combined_and_repeated_switches() {
    let mut log = TestLog::new("headless_filter_emulates_combined_switches");
    let mut stream = Vec::new();
    stream.extend_from_slice(MAIN_LINE);
    stream.extend_from_slice(b"\x1b[?1049;1006h\x1b[H\x1b[2J");
    stream.extend_from_slice(BANNER.as_bytes());
    stream.extend_from_slice(b"\x1b[?47h");
    stream.extend_from_slice(b"\x1b[?1049;2004l");
    let output = filter_one(&stream);
    let pane = pane_after(&output);
    let _ = writeln!(
        log.file,
        "output={:?}\npane:\n{pane}",
        String::from_utf8_lossy(&output)
    );
    assert!(
        !pane.contains(BANNER),
        "the banner is not on the pane:\n{pane}"
    );
    assert!(
        pane.starts_with("main screen line"),
        "the first saved screen:\n{pane}"
    );
    assert!(
        output.windows(8).any(|w| w == b"\x1b[?2004l"),
        "the kept mode still reaches the pane: {:?}",
        String::from_utf8_lossy(&output)
    );
    assert!(
        filter_one(b"\x1b[?1049l").is_empty(),
        "a leave without a switch"
    );
}

/// The pane model follows a resize: a main screen of the new size is
/// redrawn whole (a line below the old last row survives the leave).
#[test]
fn headless_filter_redraw_follows_a_resize() {
    let mut log = TestLog::new("headless_filter_redraw_follows_a_resize");
    let mut f = HeadlessPaneFilter::new(5, 40);
    f.resize(10, 40);
    let mut stream = Vec::new();
    stream.extend_from_slice(b"\x1b[9;1Hrow nine");
    stream.extend_from_slice(b"\x1b[?1049h\x1b[H\x1b[2J");
    stream.extend_from_slice(BANNER.as_bytes());
    stream.extend_from_slice(b"\x1b[?1049l");
    let mut output = Vec::new();
    f.filter_chunk(&stream, &mut output);
    let mut pane = vt100::Parser::new(10, 40, 0);
    pane.process(&output);
    let text = pane.screen().contents();
    let _ = writeln!(log.file, "pane:\n{text}");
    assert!(
        text.contains("row nine"),
        "the resized main screen is redrawn:\n{text}"
    );
    assert!(
        !text.contains(BANNER),
        "the banner is not on the pane:\n{text}"
    );
}

/// One 20x6 main screen of the cases where the vt100 fork follows tmux
/// and upstream vt100 does not (`specs/ah-agent-record.md` § 7.2, "Where
/// the parser follows xterm"): a cursor up after a last-column character,
/// a character with VS16, an emoji ZWJ sequence and an IND.
const FORK_CASES: &str = "\x1b[2;1Habcdefghijklmnopqrst\x1b[AX\
    \x1b[3;1H\u{26a0}\u{fe0f}Y\
    \x1b[4;1H\u{2764}\u{fe0f}\u{200d}\u{1f525}W\
    \x1b[5;1Hp\x1bDq";

/// The cells tmux 3.6a lays [`FORK_CASES`] out in, as (row, column,
/// contents, two columns wide), measured in a detached 20x6 session
/// written with `stty -opost`; its cursor ends at row 5, column 2.
fn tmux_layout_of_fork_cases() -> Vec<(u16, u16, String, bool)> {
    let mut cells = vec![(0, 19, "X".to_string(), false)];
    cells.extend(('a'..='t').zip(0..).map(|(c, col)| (1, col, c.to_string(), false)));
    cells.extend([
        (2, 0, "\u{26a0}\u{fe0f}".to_string(), true),
        (2, 2, "Y".to_string(), false),
        (3, 0, "\u{2764}\u{fe0f}\u{200d}\u{1f525}".to_string(), true),
        (3, 2, "W".to_string(), false),
        (4, 0, "p".to_string(), false),
        (5, 1, "q".to_string(), false),
    ]);
    cells
}

/// The headless mirror redraws the main screen it saved at a switch to
/// the alternate screen, from its own model of the pane, as tmux showed
/// it before the switch: the model is the fork's parser, with no filter
/// of its own. The pane is stood in for by a 20x6 vt100 screen fed the
/// mirror's whole output; the redraw positions every row and the cursor
/// absolutely, so what it shows after the leave is the redraw (fed to
/// tmux, the redraw gives the same layout). Fails with the fork at
/// 2a2fc6a: X wraps onto row 1, the VS16 character and the heart are
/// narrow cells, and `q` is printed on `p`'s row.
#[test]
fn headless_filter_redraws_the_main_screen_as_tmux_laid_it_out() {
    let mut log = TestLog::new("headless_filter_redraws_the_main_screen_as_tmux_laid_it_out");
    let mut f = HeadlessPaneFilter::new(6, 20);
    let mut stream = FORK_CASES.as_bytes().to_vec();
    stream.extend_from_slice(b"\x1b[?1049h\x1b[H\x1b[2J");
    stream.extend_from_slice(BANNER.as_bytes());
    stream.extend_from_slice(b"\x1b[?1049l");
    let mut output = Vec::new();
    f.filter_chunk(&stream, &mut output);
    let _ = writeln!(log.file, "output={:?}", String::from_utf8_lossy(&output));
    let mut pane = vt100::Parser::new(6, 20, 0);
    pane.process(&output);
    let screen = pane.screen();
    let mut cells = Vec::new();
    for row in 0..6 {
        for col in 0..20 {
            if let Some(cell) = screen.cell(row, col).filter(|cell| cell.has_contents()) {
                cells.push((row, col, cell.contents().to_string(), cell.is_wide()));
            }
        }
    }
    assert_eq!(
        cells,
        tmux_layout_of_fork_cases(),
        "the pane's cells after the leave, as (row, column, contents, wide)"
    );
    assert_eq!(screen.cursor_position(), (5, 2), "the pane's cursor");
}

/// The restore the headless teardown writes on a pane.
const PANE_RESTORE: &[u8] = b"\x1b[?1049l\x1b[?1006l\x1b[?1003l\x1b[?1002l\x1b[?1000l\x1b[r";

/// An agent's output that draws two full-screen frames, and the recorded
/// terminal state it leaves, which has frame scrollback to dump. Frame lines
/// count toward the scrollback cap, so the cap must leave room for them.
fn framed_agent() -> (&'static [u8], ah_recorder::TerminalState) {
    let output: &[u8] = b"\x1b[?1049h\x1b[HFRAME-ONE\r\n\x1b[HFRAME-TWO\x1b[?1049lANSWER\r\n";
    let mut state = ah_recorder::TerminalState::new_with_scrollback(5, 40, 100);
    state.process_data(output);
    assert!(
        state.frame_scrollback_line_count() > 0,
        "the stand-in output draws frames"
    );
    (output, state)
}

/// The overlay key toggles the headless overlay only when stdout is a
/// terminal; on a pipe or a file it is the agent's key like any other
/// (`specs/ah-agent-record.md` § 7.2). Other keys are never the toggle.
#[test]
fn headless_overlay_key_toggles_only_on_a_terminal_stdout() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let mut log = TestLog::new("headless_overlay_key_toggles_only_on_a_terminal_stdout");
    let f2 = KeyEvent::new(KeyCode::F(2), KeyModifiers::NONE);
    let f3 = KeyEvent::new(KeyCode::F(3), KeyModifiers::NONE);
    let x = KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE);
    // (key, overlay key, stdout is a terminal, toggles)
    let rows = [
        (f2, 2, true, true),
        (f2, 2, false, false),
        (f3, 3, true, true),
        (f3, 2, true, false),
        (x, 2, true, false),
        (x, 2, false, false),
    ];
    for (key, overlay_key, stdout_is_terminal, toggles) in rows {
        let got = super::is_headless_overlay_toggle(&key, overlay_key, stdout_is_terminal);
        let _ = writeln!(
            log.file,
            "key={:?} overlay_key={overlay_key} stdout_is_terminal={stdout_is_terminal} \
             toggles={got}",
            key.code
        );
        assert_eq!(
            got, toggles,
            "{:?} with --overlay-key {overlay_key}, stdout a terminal: {stdout_is_terminal}",
            key.code
        );
    }
}

/// A stdout that is not a terminal (a pipe or a file, a one-shot launch's
/// result) gets the agent's bytes unchanged, and nothing at the end: no
/// restore of a pane's modes, no frame dump
/// (`specs/CLI/direct-launchers.md` § "One-shot launches end after the
/// answer"). Fails with the mirror filtering, or the teardown writing,
/// regardless of what stdout is.
#[test]
fn headless_mirror_off_a_terminal_writes_only_the_agents_bytes() {
    let mut log = TestLog::new("headless_mirror_off_a_terminal_writes_only_the_agents_bytes");
    let (agent_output, state) = framed_agent();
    let mut mirror = super::HeadlessMirror::new(false, 5, 40);
    let mut out = Vec::new();
    for chunk in agent_output.chunks(7) {
        mirror.mirror_chunk(chunk, &mut out);
    }
    mirror.write_teardown(&mut out, &state);
    let _ = writeln!(log.file, "output={:?}", String::from_utf8_lossy(&out));
    assert_eq!(
        out,
        agent_output,
        "stdout holds exactly the agent's bytes; got {:?}",
        String::from_utf8_lossy(&out)
    );
}

/// On a terminal (a tmux pane) the mirror still filters for the pane and
/// the teardown still restores the pane's modes and dumps the frames.
#[test]
fn headless_mirror_on_a_terminal_restores_the_pane_and_dumps_frames() {
    let mut log = TestLog::new("headless_mirror_on_a_terminal_restores_the_pane_and_dumps_frames");
    let (agent_output, state) = framed_agent();
    let mut mirror = super::HeadlessMirror::new(true, 5, 40);
    let mut mirrored = Vec::new();
    mirror.mirror_chunk(agent_output, &mut mirrored);
    let mut teardown = Vec::new();
    mirror.write_teardown(&mut teardown, &state);
    let _ = writeln!(
        log.file,
        "mirrored={:?}\nteardown={:?}",
        String::from_utf8_lossy(&mirrored),
        String::from_utf8_lossy(&teardown)
    );
    assert!(
        !mirrored.windows(8).any(|w| w == b"\x1b[?1049h"),
        "the pane's mirror strips the alternate-screen switch"
    );
    assert!(
        teardown.starts_with(PANE_RESTORE),
        "the teardown restores the pane's modes first"
    );
    let dump = String::from_utf8_lossy(&teardown[PANE_RESTORE.len()..]).into_owned();
    assert!(
        dump.contains("FRAME-ONE"),
        "the teardown dumps the captured frames: {dump:?}"
    );
}
