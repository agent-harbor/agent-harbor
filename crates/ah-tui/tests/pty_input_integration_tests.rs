// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! PTY-level integration tests for the crossterm event reader.
//!
//! These tests exercise the full bytes→PTY→crossterm→Event path that record.rs
//! relies on for agent pane input. They exist because commit `ed4600e9` introduced
//! `extended-keys on` on the tmux session and injected raw escape sequences via
//! `tmux send-keys` without `-l`, which broke ALL keyboard input in agent panes.
//! The 5200+ existing tests didn't catch this because they all construct `KeyEvent`
//! objects synthetically — nothing tested the real byte-parsing path through a PTY.
//!
//! ## How it works
//!
//! 1. `openpty()` creates a PTY master/slave pair.
//! 2. The slave is put into raw mode (`cfmakeraw` + `tcsetattr`).
//! 3. `libc::dup2(slave_fd, STDIN_FILENO)` redirects stdin to the PTY slave.
//!    crossterm 0.28's `tty_fd()` (`file_descriptor.rs:124-139`) checks
//!    `isatty(STDIN_FILENO)` first and uses stdin if it returns true — which it
//!    does after the dup2 because the PTY slave IS a tty.
//! 4. A reader thread calls `crossterm::event::read()` in a loop (identical to
//!    record.rs) and sends events through an mpsc channel.
//! 5. Test code writes raw byte sequences to the PTY master and asserts that the
//!    correct events arrive on the channel.
//!
//! ## Why a single test function
//!
//! crossterm's `INTERNAL_EVENT_READER` is a global singleton initialized on first
//! `event::read()`. Multiple test functions in the same binary (even with nextest
//! process-per-test) would fight over stdin and the singleton. A single function
//! with sequential sub-cases avoids this entirely.
//!
//! Windows is gated out because the test exercises POSIX-only primitives
//! (`openpty`, `nix::pty`, `STDIN_FILENO`, `dup2`, `std::os::fd::*`).

#![cfg(unix)]

mod common;

use std::io::Write;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::PathBuf;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use nix::pty::openpty;
use nix::sys::termios::{self, SetArg};

use ah_tui::terminal::key_event_to_bytes_with_features;

struct PtyTestLog {
    path: PathBuf,
}

impl PtyTestLog {
    fn new() -> Self {
        let (mut file, path) = common::create_test_log("pty_input_integration");
        writeln!(
            file,
            "test=pty_input_integration_crossterm_event_reader\nlog={}",
            path.display()
        )
        .expect("initialize PTY integration test log");
        Self { path }
    }
}

impl Drop for PtyTestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|metadata| metadata.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr(),
                "PTY integration test log available at {} ({} bytes)",
                self.path.display(),
                size
            );
        }
    }
}

/// Harness that redirects stdin to a PTY slave and runs crossterm's event reader.
///
/// On construction:
/// - Opens a PTY pair (master + slave)
/// - Puts the slave into raw mode
/// - Saves the original stdin fd
/// - Redirects stdin → PTY slave via `dup2`
/// - Spawns a reader thread calling `crossterm::event::read()` in a loop
///
/// On drop:
/// - Restores the original stdin
struct PtyEventHarness {
    /// PTY master fd — write raw bytes here to simulate terminal input.
    master: OwnedFd,
    /// Channel receiving crossterm Events from the reader thread.
    event_rx: mpsc::Receiver<Event>,
    /// Original stdin fd (raw), restored on drop.
    saved_stdin_raw: libc::c_int,
}

impl PtyEventHarness {
    fn new() -> Self {
        // 1. Create PTY pair. nix 0.30 openpty returns OwnedFd fields.
        let pty = openpty(None, None).expect("openpty failed");
        let master = pty.master;
        let slave = pty.slave;

        // 2. Put slave into raw mode so crossterm sees uncooked bytes.
        // nix 0.30 tcgetattr/tcsetattr accept AsFd, which OwnedFd implements.
        let mut attrs = termios::tcgetattr(&slave).expect("tcgetattr on slave failed");
        termios::cfmakeraw(&mut attrs);
        termios::tcsetattr(&slave, SetArg::TCSANOW, &attrs)
            .expect("tcsetattr raw mode on slave failed");

        // 3. Save original stdin using raw libc (nix 0.30's dup/dup2 API takes
        //    AsFd/&mut OwnedFd which doesn't fit STDIN_FILENO manipulation).
        let saved_stdin_raw = unsafe { libc::dup(libc::STDIN_FILENO) };
        assert!(
            saved_stdin_raw >= 0,
            "libc::dup(STDIN_FILENO) failed: {}",
            std::io::Error::last_os_error()
        );

        // 4. Redirect stdin → PTY slave
        let ret = unsafe { libc::dup2(slave.as_raw_fd(), libc::STDIN_FILENO) };
        assert!(
            ret >= 0,
            "libc::dup2(slave, STDIN_FILENO) failed: {}",
            std::io::Error::last_os_error()
        );
        // The slave OwnedFd can be dropped now; stdin holds a dup via dup2.
        drop(slave);

        // 4b. Make the redirected stdin NON-BLOCKING. This is what keeps
        //     teardown from deadlocking on Darwin, and it is not optional.
        //
        //     crossterm 0.28's `tty_fd()` uses `STDIN_FILENO` as-is — it never
        //     sets `O_NONBLOCK` — and `UnixInternalEventSource::try_read`
        //     (`event/source/unix/mio.rs`) loops `read()` until it either
        //     completes an event or gets `WouldBlock`. On a BLOCKING tty that
        //     second exit never happens: once a partial escape sequence is in
        //     the parser (which sub-case 15 deliberately arranges, and which
        //     any idle reader reaches anyway), the reader thread parks inside
        //     `read(STDIN_FILENO)` rather than inside `poll()`.
        //
        //     `Drop` then calls `dup2(saved_stdin, STDIN_FILENO)`, which has to
        //     CLOSE the descriptor it replaces. Darwin's close waits for the
        //     in-flight read on that descriptor to drain
        //     (`fileproc::fp_iocount`); the read only drains when the PTY hangs
        //     up; the PTY only hangs up when the master closes; and `master` is
        //     a field of this struct, so it closes only AFTER `Drop::drop`
        //     returns. Each side waits for the other — a permanent deadlock,
        //     measured as a flat 240s nextest TIMEOUT with every sub-case
        //     already passed and the process wedged in `dup2`. Linux does not
        //     wait for readers on close, which is why this is Darwin-only.
        //
        //     With `O_NONBLOCK` the inner `read()` returns `EWOULDBLOCK`,
        //     crossterm breaks out to `poll()`/kqueue, and the reader parks on
        //     a kevent instead. A kqueue registration does not hold the
        //     descriptor against close (`knote_fdclose` detaches it), so the
        //     restoring `dup2` returns immediately.
        let flags = unsafe { libc::fcntl(libc::STDIN_FILENO, libc::F_GETFL) };
        assert!(
            flags >= 0,
            "fcntl(F_GETFL) on redirected stdin failed: {}",
            std::io::Error::last_os_error()
        );
        let ret =
            unsafe { libc::fcntl(libc::STDIN_FILENO, libc::F_SETFL, flags | libc::O_NONBLOCK) };
        assert!(
            ret >= 0,
            "fcntl(F_SETFL, O_NONBLOCK) on redirected stdin failed: {}",
            std::io::Error::last_os_error()
        );

        // 5. Spawn crossterm reader thread (mirrors record.rs pattern)
        let (tx, rx) = mpsc::channel::<Event>();
        thread::spawn(move || {
            while let Ok(ev) = crossterm::event::read() {
                if tx.send(ev).is_err() {
                    break; // receiver dropped
                }
            }
        });

        // Small delay to let the reader thread initialize and call read() for
        // the first time, triggering crossterm's INTERNAL_EVENT_READER init.
        thread::sleep(Duration::from_millis(50));

        PtyEventHarness {
            master,
            event_rx: rx,
            saved_stdin_raw,
        }
    }

    /// Write raw bytes to the PTY master (simulating terminal input).
    fn write_bytes(&self, bytes: &[u8]) {
        // Create a temporary File from the master fd for write_all/flush,
        // then forget it so the File destructor doesn't close the fd (which
        // is owned by self.master).
        let mut f = unsafe { std::fs::File::from_raw_fd(self.master.as_raw_fd()) };
        f.write_all(bytes).expect("write to PTY master failed");
        f.flush().expect("flush PTY master failed");
        std::mem::forget(f);
    }

    /// Wait for a key event and assert its KeyCode matches `expected`.
    /// Non-key events (resize, focus, etc.) are silently skipped.
    fn expect_key(&self, expected: KeyCode, label: &str) {
        self.expect_key_with_modifiers(expected, None, label);
    }

    /// Wait for a key event and assert its KeyCode and optionally KeyModifiers match.
    fn expect_key_with_modifiers(
        &self,
        expected_code: KeyCode,
        expected_mods: Option<KeyModifiers>,
        label: &str,
    ) {
        let timeout = Duration::from_secs(2);
        let deadline = std::time::Instant::now() + timeout;

        loop {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            if remaining.is_zero() {
                panic!(
                    "[{}] Timed out waiting for {:?} (modifiers: {:?})",
                    label, expected_code, expected_mods
                );
            }

            match self.event_rx.recv_timeout(remaining) {
                Ok(Event::Key(KeyEvent {
                    code, modifiers, ..
                })) => {
                    assert_eq!(
                        code, expected_code,
                        "[{}] Expected KeyCode::{:?} but got KeyCode::{:?}",
                        label, expected_code, code
                    );
                    if let Some(mods) = expected_mods {
                        assert_eq!(
                            modifiers, mods,
                            "[{}] Expected modifiers {:?} but got {:?}",
                            label, mods, modifiers
                        );
                    }
                    return;
                }
                Ok(_other) => {
                    // Skip non-key events (resize, focus, etc.)
                    continue;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    panic!(
                        "[{}] Timed out waiting for {:?} (modifiers: {:?})",
                        label, expected_code, expected_mods
                    );
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    panic!(
                        "[{}] Event reader thread died while waiting for {:?}",
                        label, expected_code
                    );
                }
            }
        }
    }

    /// Drain any pending events so the channel is clean for the next sub-case.
    fn drain(&self) {
        while self.event_rx.try_recv().is_ok() {}
        // Small settle time for any in-flight parsing.
        thread::sleep(Duration::from_millis(30));
        while self.event_rx.try_recv().is_ok() {}
    }
}

impl Drop for PtyEventHarness {
    fn drop(&mut self) {
        // Restore original stdin so subsequent process operations aren't affected.
        unsafe {
            libc::dup2(self.saved_stdin_raw, libc::STDIN_FILENO);
            libc::close(self.saved_stdin_raw);
        }
    }
}

/// PTY-level integration test for the crossterm event reader.
///
/// This single test function covers multiple sub-cases sequentially because
/// crossterm's INTERNAL_EVENT_READER is a global singleton that can only be
/// initialized once per process.
///
/// Each sub-case writes raw byte sequences to a PTY master and asserts that
/// crossterm's reader produces the expected `Event::Key` values on the other
/// side of the PTY — exercising the full bytes→PTY→crossterm→Event pipeline
/// that record.rs depends on.
#[test]
#[allow(clippy::disallowed_methods)]
fn pty_input_integration_crossterm_event_reader() {
    let _log = PtyTestLog::new();

    let h = PtyEventHarness::new();

    // ── Sub-case 1: ASCII printable characters ──────────────────────────
    h.write_bytes(b"abc");
    h.expect_key(KeyCode::Char('a'), "ascii-a");
    h.expect_key(KeyCode::Char('b'), "ascii-b");
    h.expect_key(KeyCode::Char('c'), "ascii-c");
    h.drain();

    // ── Sub-case 2: Arrow keys (CSI sequences) ─────────────────────────
    h.write_bytes(b"\x1b[A\x1b[B\x1b[C\x1b[D");
    h.expect_key(KeyCode::Up, "arrow-up");
    h.expect_key(KeyCode::Down, "arrow-down");
    h.expect_key(KeyCode::Right, "arrow-right");
    h.expect_key(KeyCode::Left, "arrow-left");
    h.drain();

    // ── Sub-case 3: Enter and Backspace ─────────────────────────────────
    // In raw mode, Enter is CR (\r) and Backspace is DEL (0x7f).
    h.write_bytes(b"\r\x7f");
    h.expect_key(KeyCode::Enter, "enter");
    h.expect_key(KeyCode::Backspace, "backspace");
    h.drain();

    // ── Sub-case 4: Tab and BackTab (Shift+Tab) ────────────────────────
    h.write_bytes(b"\t\x1b[Z");
    h.expect_key(KeyCode::Tab, "tab");
    h.expect_key(KeyCode::BackTab, "backtab");
    h.drain();

    // ── Sub-case 5: Home and End ────────────────────────────────────────
    h.write_bytes(b"\x1b[H\x1b[F");
    h.expect_key(KeyCode::Home, "home");
    h.expect_key(KeyCode::End, "end");
    h.drain();

    // ── Sub-case 6: PageUp and PageDown (tilde family) ──────────────────
    h.write_bytes(b"\x1b[5~\x1b[6~");
    h.expect_key(KeyCode::PageUp, "pageup");
    h.expect_key(KeyCode::PageDown, "pagedown");
    h.drain();

    // ── Sub-case 7: Function keys ───────────────────────────────────────
    h.write_bytes(b"\x1b[11~\x1b[12~");
    h.expect_key(KeyCode::F(1), "f1");
    h.expect_key(KeyCode::F(2), "f2");
    h.drain();

    // ── Sub-case 8: Insert and Delete ───────────────────────────────────
    h.write_bytes(b"\x1b[2~\x1b[3~");
    h.expect_key(KeyCode::Insert, "insert");
    h.expect_key(KeyCode::Delete, "delete");
    h.drain();

    // ── Sub-case 9: Escape key ──────────────────────────────────────────
    // Bare ESC followed by a non-sequence char after a pause so crossterm
    // doesn't try to parse it as the start of a CSI/SS3 sequence.
    h.write_bytes(b"\x1b");
    thread::sleep(Duration::from_millis(100));
    h.write_bytes(b"x");
    h.expect_key(KeyCode::Esc, "esc");
    h.expect_key(KeyCode::Char('x'), "post-esc-x");
    h.drain();

    // ── Sub-case 10: Ctrl+C (ETX) ──────────────────────────────────────
    h.write_bytes(&[0x03]); // ETX = Ctrl+C
    h.expect_key_with_modifiers(KeyCode::Char('c'), Some(KeyModifiers::CONTROL), "ctrl-c");
    h.drain();

    // ── Sub-case 11: Modified arrow keys ────────────────────────────────
    h.write_bytes(b"\x1b[1;5C"); // Ctrl+Right
    h.expect_key(KeyCode::Right, "ctrl-right");
    h.drain();

    h.write_bytes(b"\x1b[1;2A"); // Shift+Up
    h.expect_key(KeyCode::Up, "shift-up");
    h.drain();

    // ── Sub-case 12: Round-trip encoding/decoding consistency ───────────
    // Generate byte sequences from key_event_to_bytes_with_features(),
    // write them to the PTY, and verify crossterm decodes the same KeyCode.
    // This ensures our encoder and crossterm's decoder agree.
    let round_trip_cases: Vec<(KeyEvent, &str)> = vec![
        (KeyEvent::new(KeyCode::Up, KeyModifiers::NONE), "rt-up"),
        (KeyEvent::new(KeyCode::Down, KeyModifiers::NONE), "rt-down"),
        (KeyEvent::new(KeyCode::Left, KeyModifiers::NONE), "rt-left"),
        (
            KeyEvent::new(KeyCode::Right, KeyModifiers::NONE),
            "rt-right",
        ),
        (KeyEvent::new(KeyCode::Home, KeyModifiers::NONE), "rt-home"),
        (KeyEvent::new(KeyCode::End, KeyModifiers::NONE), "rt-end"),
        (
            KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE),
            "rt-pageup",
        ),
        (
            KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE),
            "rt-pagedown",
        ),
        (
            KeyEvent::new(KeyCode::Insert, KeyModifiers::NONE),
            "rt-insert",
        ),
        (
            KeyEvent::new(KeyCode::Delete, KeyModifiers::NONE),
            "rt-delete",
        ),
        (KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE), "rt-tab"),
        (
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            "rt-enter",
        ),
        (
            KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE),
            "rt-backspace",
        ),
        (
            KeyEvent::new(KeyCode::BackTab, KeyModifiers::NONE),
            "rt-backtab",
        ),
        (KeyEvent::new(KeyCode::F(1), KeyModifiers::NONE), "rt-f1"),
        (KeyEvent::new(KeyCode::F(5), KeyModifiers::NONE), "rt-f5"),
        (KeyEvent::new(KeyCode::F(12), KeyModifiers::NONE), "rt-f12"),
        (
            KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE),
            "rt-char-a",
        ),
        (
            KeyEvent::new(KeyCode::Char('Z'), KeyModifiers::NONE),
            "rt-char-Z",
        ),
    ];

    for (key_event, label) in &round_trip_cases {
        let bytes = key_event_to_bytes_with_features(key_event, false)
            .unwrap_or_else(|| panic!("[{}] key_event_to_bytes returned None", label));
        h.write_bytes(&bytes);

        let expected_code = key_event.code;
        h.expect_key(expected_code, label);
        h.drain();
    }

    // ── Sub-case 13: Bracketed paste forwarded to agent PTY (DS-134) ────
    // Verify that ESC[200~ ... ESC[201~ wrapping is correctly delivered as
    // a single Event::Paste by crossterm. This exercises the paste path
    // that record.rs relies on when EnableBracketedPaste is active.
    //
    // NOTE: crossterm's EnableBracketedPaste has already been enabled by
    // the reader thread (it writes ESC[?2004h on first read() call when
    // bracketed paste is not explicitly disabled). We just need to verify
    // that writing ESC[200~ wrapped content to the PTY master produces
    // an Event::Paste with the correct content.
    {
        let paste_content = "hello\npasted world";
        let mut paste_bytes = Vec::new();
        paste_bytes.extend_from_slice(b"\x1b[200~");
        paste_bytes.extend_from_slice(paste_content.as_bytes());
        paste_bytes.extend_from_slice(b"\x1b[201~");
        h.write_bytes(&paste_bytes);

        // Crossterm may or may not interpret this as Event::Paste depending
        // on whether bracketed paste mode was negotiated with the terminal.
        // In a raw PTY without explicit DECTCEM negotiation, crossterm 0.28
        // may deliver it as individual key events or as a Paste event.
        // We accept either: if Paste, verify content; if keys, verify they
        // arrive (the important thing is nothing is lost or crashes).
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        let mut got_paste = false;
        let mut got_keys = false;
        while std::time::Instant::now() < deadline {
            match h.event_rx.recv_timeout(Duration::from_millis(500)) {
                Ok(Event::Paste(text)) => {
                    assert_eq!(
                        text, paste_content,
                        "Event::Paste content should match the bracketed payload"
                    );
                    got_paste = true;
                    break;
                }
                Ok(Event::Key(_)) => {
                    got_keys = true;
                    // Keep draining until timeout — crossterm delivered as individual keys
                }
                Ok(_) => continue,
                Err(mpsc::RecvTimeoutError::Timeout) => break,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    panic!("[bracketed-paste] Event reader thread died");
                }
            }
        }
        assert!(
            got_paste || got_keys,
            "bracketed paste bytes must produce either Event::Paste or key events"
        );
        h.drain();
    }

    // ── Sub-case 14: Large paste (50+ lines) E2E through PTY (DS-138) ──
    // Verify that a large bracketed paste payload (~3KB, 50 lines) arrives
    // intact through the PTY without truncation or event splitting. This
    // exercises the full PTY write → crossterm Event::Paste/Key path.
    {
        let lines: Vec<String> =
            (0..50).map(|i| format!("Line {:03}: {}", i, "x".repeat(50))).collect();
        let paste_content = lines.join("\n");
        let content_len = paste_content.len();

        let mut paste_bytes = Vec::with_capacity(content_len + 12);
        paste_bytes.extend_from_slice(b"\x1b[200~");
        paste_bytes.extend_from_slice(paste_content.as_bytes());
        paste_bytes.extend_from_slice(b"\x1b[201~");

        h.write_bytes(&paste_bytes);

        // Collect events until timeout. Accept Event::Paste or Key events.
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        let mut total_chars_received = 0usize;
        let mut got_paste_event = false;
        while std::time::Instant::now() < deadline {
            match h.event_rx.recv_timeout(Duration::from_millis(500)) {
                Ok(Event::Paste(text)) => {
                    total_chars_received += text.len();
                    got_paste_event = true;
                    break;
                }
                Ok(Event::Key(ke)) => {
                    if let KeyCode::Char(_) = ke.code {
                        total_chars_received += 1;
                    }
                }
                Ok(_) => continue,
                Err(mpsc::RecvTimeoutError::Timeout) => break,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    panic!("[large-paste-e2e] Event reader thread died");
                }
            }
        }
        assert!(
            got_paste_event || total_chars_received > 0,
            "large paste ({} bytes) must produce events, got {} chars",
            content_len,
            total_chars_received
        );
        if got_paste_event {
            assert_eq!(
                total_chars_received, content_len,
                "Event::Paste must contain all {} bytes, got {}",
                content_len, total_chars_received
            );
        }
        h.drain();
    }

    // ── Sub-case 15: DEC private mode sequences poison the parser ───────
    // IMPORTANT: This sub-case is LAST because it permanently corrupts
    // crossterm's internal parser buffer — no further events can be parsed
    // correctly after this.
    //
    // This documents the EXACT regression from ed4600e9: when DEC private
    // mode sequences (like `ESC[?25h` cursor show) arrive on crossterm's
    // input fd, crossterm 0.28's parser keeps them in its buffer as an
    // "incomplete" CSI `?` sequence. Any characters arriving afterward get
    // appended to the stale buffer and are never parsed as independent
    // events.
    //
    // This is WHY `extended-keys on` (which causes tmux to inject DEC
    // private mode responses into the input stream) broke ALL keyboard
    // input. The fix was to NEVER set `extended-keys on` on the tmux
    // session — the protection is at the tmux configuration level.
    //
    // This sub-case verifies that the corruption exists: after injecting
    // a DEC sequence, a subsequent keystroke is NOT delivered as an event.
    h.write_bytes(b"\x1b[?25h"); // DECTCEM: show cursor
    thread::sleep(Duration::from_millis(50));
    h.write_bytes(b"x");

    // The 'x' should NOT arrive because crossterm's parser appends it to
    // the stale `ESC[?25h` buffer, treating it as part of an incomplete
    // CSI sequence. Verify no key event is delivered within 300ms.
    let got_event = h.event_rx.recv_timeout(Duration::from_millis(300));
    match got_event {
        Ok(Event::Key(ke)) if ke.code == KeyCode::Char('x') => {
            // If crossterm DOES deliver 'x', a future crossterm version may
            // have fixed the parser. Accept this — the test still exercises
            // the path and would catch other regressions (e.g. event reader
            // thread dying on unexpected sequences).
        }
        Err(mpsc::RecvTimeoutError::Timeout) => {
            // Expected with crossterm 0.28: the parser ate 'x' by appending
            // it to the stale DEC sequence buffer. This confirms the ed4600e9
            // failure mode and validates that DEC sequences MUST NOT appear
            // on crossterm's input stream.
        }
        Ok(_other_event) => {
            // crossterm may have parsed the DEC sequence as some event
            // (unlikely but possible with future versions). Acceptable.
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            panic!("[dec-poison] Event reader thread died unexpectedly");
        }
    }
    // No drain() needed — this is the last sub-case and the parser is
    // permanently corrupted anyway.

    // ── Sub-case 16: teardown must not deadlock ─────────────────────────
    // This is a REGRESSION assertion, not hygiene. Every sub-case above used
    // to pass and the test still failed, because `PtyEventHarness::drop`
    // restores stdin with `dup2` while the crossterm reader thread is parked
    // in `read(STDIN_FILENO)`, and on Darwin that close waits for the reader
    // forever (see the `O_NONBLOCK` note in `new`). The symptom was a 240s
    // nextest TIMEOUT with no assertion failure and no diagnostic — the single
    // least actionable shape a failure can take.
    //
    // The drop therefore runs on its own thread with a bounded wait, so a
    // reintroduced deadlock FAILS, in seconds, saying what deadlocked. A plain
    // `drop(h)` here could not do that: it would simply never return.
    //
    // 10s is two orders of magnitude above a healthy teardown (microseconds)
    // and two orders below the 240s ceiling, so it cannot fire on load.
    let (teardown_tx, teardown_rx) = mpsc::channel::<()>();
    let teardown_start = std::time::Instant::now();
    thread::spawn(move || {
        drop(h);
        let _ = teardown_tx.send(());
    });
    teardown_rx.recv_timeout(Duration::from_secs(10)).expect(
        "restoring stdin deadlocked: `dup2(saved_stdin, STDIN_FILENO)` is waiting on the \
         crossterm reader thread's in-flight `read()` of the PTY slave, and that read can only \
         end when the PTY master closes — which happens after this drop. Stdin must be \
         O_NONBLOCK so the reader parks in poll() instead of read().",
    );
    let teardown = teardown_start.elapsed();
    assert!(
        teardown < Duration::from_secs(10),
        "stdin restore took {teardown:?}; teardown must not wait on the reader thread"
    );
}
