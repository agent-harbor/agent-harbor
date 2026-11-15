// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Every spelling a terminal sends for the live recorder's leader, decoded by
//! the recorder's real input path (`specs/ah-agent-record.md` §6.0.5
//! LRK-AREQ2).
//!
//! Layer: bytes written to a real pseudo-terminal, read by the same
//! `crossterm::event::read()` loop `record.rs` runs (the workspace's vendored
//! crossterm, which carries the modifyOtherKeys patch), and matched against
//! the default keymap's `keys:ah-leader`. Nothing is mocked. The routing of
//! the decoded events (leader mode, followers, presses only) is
//! `live_recorder_leader_key.rs`, which drives the real `SwitchableSession`
//! with these same events.
//!
//! The harness redirects this process's stdin to a PTY slave in raw mode, as
//! `pty_input_integration_tests.rs` does and for the same reasons (crossterm
//! reads `STDIN_FILENO` when it is a tty; the slave is made non-blocking so a
//! reader parked on it never holds a close). crossterm's event reader is a
//! process-wide singleton, so the harness is one per process, shared by the
//! tests behind a mutex: under nextest each test is its own process, under
//! `cargo test` the tests take turns. It is never torn down; the process exit
//! closes it.
//!
//! Each test writes one spelling followed by a sentinel `z` and collects the
//! key events crossterm reports before the sentinel, so a spelling crossterm
//! drops as unparseable yields no event rather than a timeout.

#![cfg(unix)]

mod common;

use std::io::Write;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::mpsc;
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use nix::pty::openpty;
use nix::sys::termios::{self, SetArg};

use ah_tui::settings::{KeyboardOperation, KeymapConfig};

/// The process's PTY and crossterm reader (see the module docs).
struct Harness {
    /// The PTY master: bytes written here are what the terminal sent.
    master: OwnedFd,
    /// Events from the reader thread.
    events: mpsc::Receiver<Event>,
}

impl Harness {
    fn new() -> Self {
        let pty = openpty(None, None).expect("openpty");
        let mut attrs = termios::tcgetattr(&pty.slave).expect("tcgetattr");
        termios::cfmakeraw(&mut attrs);
        termios::tcsetattr(&pty.slave, SetArg::TCSANOW, &attrs).expect("raw mode");
        // SAFETY: plain descriptor calls on descriptors this process owns.
        let redirected = unsafe { libc::dup2(pty.slave.as_raw_fd(), libc::STDIN_FILENO) };
        assert!(redirected >= 0, "dup2: {}", std::io::Error::last_os_error());
        drop(pty.slave);
        // SAFETY: as above.
        let flags = unsafe { libc::fcntl(libc::STDIN_FILENO, libc::F_GETFL) };
        assert!(flags >= 0, "F_GETFL: {}", std::io::Error::last_os_error());
        // SAFETY: as above.
        let set =
            unsafe { libc::fcntl(libc::STDIN_FILENO, libc::F_SETFL, flags | libc::O_NONBLOCK) };
        assert!(set >= 0, "F_SETFL: {}", std::io::Error::last_os_error());

        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            while let Ok(event) = crossterm::event::read() {
                if tx.send(event).is_err() {
                    break;
                }
            }
        });
        Harness {
            master: pty.master,
            events: rx,
        }
    }

    fn write(&self, bytes: &[u8]) {
        // SAFETY: the File borrows the master's descriptor and is forgotten,
        // so it never closes it.
        let mut file = unsafe { std::fs::File::from_raw_fd(self.master.as_raw_fd()) };
        file.write_all(bytes).expect("write to the PTY master");
        file.flush().expect("flush the PTY master");
        std::mem::forget(file);
    }

    /// Write `bytes` and a sentinel `z`, and return the key events crossterm
    /// reported before the sentinel.
    fn decode(&self, bytes: &[u8]) -> Vec<KeyEvent> {
        while self.events.try_recv().is_ok() {}
        let mut input = bytes.to_vec();
        input.push(b'z');
        self.write(&input);
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut keys = Vec::new();
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.events.recv_timeout(left) {
                Ok(Event::Key(key)) if key.code == KeyCode::Char('z') => return keys,
                Ok(Event::Key(key)) => keys.push(key),
                Ok(_) => {}
                Err(error) => panic!("no sentinel after {bytes:?}: {error}; keys so far {keys:?}"),
            }
        }
    }
}

/// The shared harness, locked for one test at a time.
fn harness() -> std::sync::MutexGuard<'static, Harness> {
    static HARNESS: OnceLock<Mutex<Harness>> = OnceLock::new();
    HARNESS
        .get_or_init(|| Mutex::new(Harness::new()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Decode `bytes`, log the result, and assert they are exactly one press of
/// `code` with `modifiers` that the default keymap takes as the leader.
fn assert_decodes_to_the_leader(name: &str, bytes: &[u8], code: KeyCode, modifiers: KeyModifiers) {
    let (mut log, path) = common::create_test_log(name);
    let keys = harness().decode(bytes);
    let _ = writeln!(log, "bytes={bytes:?} keys={keys:?}");
    assert_eq!(
        keys.len(),
        1,
        "{bytes:?} decodes to one key, got {keys:?} (log {})",
        path.display()
    );
    let key = keys[0];
    assert_eq!(
        (key.code, key.modifiers, key.kind),
        (code, modifiers, KeyEventKind::Press),
        "{bytes:?}"
    );
    assert!(
        KeymapConfig::default().matches(KeyboardOperation::AhLeader, &key),
        "{bytes:?} ({key:?}) is the leader"
    );
}

/// The legacy control byte 0x1E (`Ctrl+6`, or `Ctrl+Shift+6` where the host
/// takes `Ctrl+6`; through tmux with default settings).
#[test]
fn leader_raw_byte_0x1e() {
    assert_decodes_to_the_leader(
        "leader_raw_byte_0x1e",
        b"\x1e",
        KeyCode::Char('6'),
        KeyModifiers::CONTROL,
    );
}

/// CSI-u / kitty keyboard protocol, `Ctrl+6`: `CSI 54;5u`.
#[test]
fn leader_csi_u_54_ctrl() {
    assert_decodes_to_the_leader(
        "leader_csi_u_54_ctrl",
        b"\x1b[54;5u",
        KeyCode::Char('6'),
        KeyModifiers::CONTROL,
    );
}

/// CSI-u, `Ctrl+Shift+6` without alternate keys: `CSI 54;6u`.
#[test]
fn leader_csi_u_54_ctrl_shift() {
    assert_decodes_to_the_leader(
        "leader_csi_u_54_ctrl_shift",
        b"\x1b[54;6u",
        KeyCode::Char('6'),
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    );
}

/// CSI-u, the key reported as `^`: `CSI 94;5u`.
#[test]
fn leader_csi_u_94_ctrl() {
    assert_decodes_to_the_leader(
        "leader_csi_u_94_ctrl",
        b"\x1b[94;5u",
        KeyCode::Char('^'),
        KeyModifiers::CONTROL,
    );
}

/// kitty with alternate keys reported, `Ctrl+Shift+6`: `CSI 54:94;6u`, which
/// crossterm reports as the shifted key `^` with Control.
#[test]
fn leader_kitty_alternate_key_ctrl_shift() {
    assert_decodes_to_the_leader(
        "leader_kitty_alternate_key_ctrl_shift",
        b"\x1b[54:94;6u",
        KeyCode::Char('^'),
        KeyModifiers::CONTROL,
    );
}

/// xterm modifyOtherKeys (tmux's default `extended-keys-format`), `Ctrl+6`:
/// `CSI 27;5;54~`, decoded by the vendored crossterm's patch.
#[test]
fn leader_modify_other_keys_27_5_54() {
    assert_decodes_to_the_leader(
        "leader_modify_other_keys_27_5_54",
        b"\x1b[27;5;54~",
        KeyCode::Char('6'),
        KeyModifiers::CONTROL,
    );
}

/// modifyOtherKeys, `Ctrl+Shift+6`: `CSI 27;6;54~`.
#[test]
fn leader_modify_other_keys_27_6_54() {
    assert_decodes_to_the_leader(
        "leader_modify_other_keys_27_6_54",
        b"\x1b[27;6;54~",
        KeyCode::Char('6'),
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    );
}

/// modifyOtherKeys, the key reported as `^`: `CSI 27;5;94~`.
#[test]
fn leader_modify_other_keys_27_5_94() {
    assert_decodes_to_the_leader(
        "leader_modify_other_keys_27_5_94",
        b"\x1b[27;5;94~",
        KeyCode::Char('^'),
        KeyModifiers::CONTROL,
    );
}

/// Negative control: the kitty protocol's release of the leader
/// (`CSI 54;5:3u`) decodes as a release, which the live key router ignores
/// (`live_recorder_leader_key.rs`,
/// `lrk_leader_release_and_repeat_do_not_enter_leader_mode`), and a
/// modifyOtherKeys report of another key (`Ctrl+7`, `CSI 27;5;55~`) is not
/// the leader.
#[test]
fn leader_release_and_other_keys_are_not_a_leader_press() {
    let (mut log, _path) =
        common::create_test_log("leader_release_and_other_keys_are_not_a_leader_press");
    let keymap = KeymapConfig::default();
    let release = harness().decode(b"\x1b[54;5:3u");
    let _ = writeln!(log, "release={release:?}");
    assert_eq!(release.len(), 1, "{release:?}");
    assert_eq!(release[0].kind, KeyEventKind::Release, "{release:?}");
    let other = harness().decode(b"\x1b[27;5;55~");
    let _ = writeln!(log, "other={other:?}");
    assert_eq!(other.len(), 1, "{other:?}");
    assert_eq!(
        (other[0].code, other[0].modifiers),
        (KeyCode::Char('7'), KeyModifiers::CONTROL)
    );
    assert!(!keymap.matches(KeyboardOperation::AhLeader, &other[0]));
}
