// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The live recorder mirrors the agent's mouse tracking onto its own terminal
//! and forwards mouse events in the agent's encoding
//! (`specs/ah-agent-record.md` §6.0.5 LRK-AREQ8).
//!
//! Layer: pure functions, no TTY. The real binary in tmux (a wheel event
//! reaching a tracking agent, copy mode for one that tracks nothing) is
//! covered by `ah-cli`'s `recorder_terminal_input_e2e`
//! (`recorder_forwards_wheel_to_a_mouse_tracking_agent`,
//! `recorder_leaves_wheel_to_tmux_when_the_agent_tracks_no_mouse`).
//!
//! # The API these tests expect (written before the implementation)
//!
//! A new module `ah_tui::live_mouse`:
//! ```ignore
//! #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
//! pub enum AgentMouseMode { #[default] None, Press /* 9 */, PressRelease /* 1000 */,
//!                           ButtonMotion /* 1002 */, AnyMotion /* 1003 */ }
//! #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
//! pub enum AgentMouseEncoding { #[default] Default /* X10 */, Utf8 /* 1005 */,
//!                               Sgr /* 1006, 1016 */, Urxvt /* 1015 */ }
//! #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
//! pub struct AgentMouseTracking { pub mode: AgentMouseMode, pub encoding: AgentMouseEncoding }
//! impl AgentMouseTracking {
//!     /// What the agent asked for, from its terminal state.
//!     pub fn from_terminal_state(state: &ah_recorder::TerminalState) -> Self;
//! }
//! /// Re-encode a mouse event the recorder read (crossterm, 0-based, in the
//! /// recorder's terminal) for the agent: 1-based coordinates relative to
//! /// `agent_area` (the agent's terminal inside the recorder's, i.e. minus
//! /// the gutter). `None` when the event is outside `agent_area` or is a kind
//! /// the agent's mode does not report.
//! pub fn encode_mouse_for_agent(event: &MouseEvent, tracking: AgentMouseTracking,
//!                               agent_area: ratatui::layout::Rect) -> Option<Vec<u8>>;
//! /// The modes the recorder has enabled on its own terminal.
//! #[derive(Default)] pub struct MouseMirror { .. }
//! impl MouseMirror {
//!     pub fn new() -> Self;
//!     /// The DEC private mode sequences to write to the recorder's terminal
//!     /// so it tracks what the agent tracks (plus 1006 while any mode is on);
//!     /// empty when nothing changes.
//!     pub fn sync(&mut self, tracking: AgentMouseTracking) -> Vec<u8>;
//!     /// Disable every mode it enabled (recorder exit, agent exit).
//!     pub fn release(&mut self) -> Vec<u8>;
//! }
//! ```

use std::collections::BTreeSet;
use std::io::Write as _;
use std::path::PathBuf;

use ah_recorder::TerminalState;
use ah_tui::live_mouse::{
    AgentMouseEncoding, AgentMouseMode, AgentMouseTracking, MouseMirror, encode_mouse_for_agent,
};
use ratatui::crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;

struct TestLog {
    file: std::fs::File,
    path: PathBuf,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah_tui_test_logs");
        std::fs::create_dir_all(&dir).expect("create log dir");
        let path = dir.join(format!("{name}-{}.log", std::process::id()));
        let file = std::fs::File::create(&path).expect("create log");
        Self { file, path }
    }

    fn line(&mut self, text: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", text.as_ref());
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let _ = self.file.flush();
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr(),
                "log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

/// The agent's terminal inside the recorder's: a 2-column gutter, one row
/// down (so the 1-based agent cell of recorder cell (12, 6) is (11, 6)).
const AGENT_AREA: Rect = Rect {
    x: 2,
    y: 1,
    width: 80,
    height: 24,
};

fn tracking(mode: AgentMouseMode, encoding: AgentMouseEncoding) -> AgentMouseTracking {
    AgentMouseTracking { mode, encoding }
}

fn event(kind: MouseEventKind, column: u16, row: u16, modifiers: KeyModifiers) -> MouseEvent {
    MouseEvent {
        kind,
        column,
        row,
        modifiers,
    }
}

fn at(kind: MouseEventKind) -> MouseEvent {
    event(kind, 12, 6, KeyModifiers::NONE)
}

fn show(bytes: &Option<Vec<u8>>) -> String {
    match bytes {
        Some(b) => format!("{:?}", String::from_utf8_lossy(b)),
        None => "None".into(),
    }
}

/// Split the bytes a mirror writes into `(mode, 'h' | 'l')` DEC private mode
/// changes, failing on anything else, so the order of independent sequences
/// is not pinned.
fn dec_modes(bytes: &[u8]) -> BTreeSet<(u16, char)> {
    let text = std::str::from_utf8(bytes).expect("ASCII");
    let mut modes = BTreeSet::new();
    let mut rest = text;
    while !rest.is_empty() {
        let body = rest
            .strip_prefix("\x1b[?")
            .unwrap_or_else(|| panic!("only DEC private mode changes: {text:?}"));
        let end = body.find(['h', 'l']).unwrap_or_else(|| panic!("terminated: {text:?}"));
        let action = body.as_bytes()[end] as char;
        for mode in body[..end].split(';') {
            modes.insert((mode.parse().expect("mode number"), action));
        }
        rest = &body[end + 1..];
    }
    modes
}

fn set(items: &[(u16, char)]) -> BTreeSet<(u16, char)> {
    items.iter().copied().collect()
}

/// The wheel in SGR: buttons 64/65 (66/67 horizontal), 1-based coordinates
/// relative to the agent's terminal; modifiers add 4/8/16.
#[test]
fn lrk_mouse_wheel_is_reencoded_as_sgr_relative_to_the_agent() {
    let mut log = TestLog::new("lrk_mouse_wheel_is_reencoded_as_sgr_relative_to_the_agent");
    let sgr = tracking(AgentMouseMode::PressRelease, AgentMouseEncoding::Sgr);
    let cases: Vec<(MouseEvent, Option<&[u8]>)> = vec![
        (at(MouseEventKind::ScrollUp), Some(b"\x1b[<64;11;6M")),
        (at(MouseEventKind::ScrollDown), Some(b"\x1b[<65;11;6M")),
        (at(MouseEventKind::ScrollLeft), Some(b"\x1b[<66;11;6M")),
        (at(MouseEventKind::ScrollRight), Some(b"\x1b[<67;11;6M")),
        (
            event(MouseEventKind::ScrollUp, 12, 6, KeyModifiers::CONTROL),
            Some(b"\x1b[<80;11;6M"),
        ),
        // The agent's top-left cell is (1, 1).
        (
            event(MouseEventKind::ScrollUp, 2, 1, KeyModifiers::NONE),
            Some(b"\x1b[<64;1;1M"),
        ),
        // Left of the agent (the gutter) and below it (the status row).
        (
            event(MouseEventKind::ScrollUp, 1, 6, KeyModifiers::NONE),
            None,
        ),
        (
            event(MouseEventKind::ScrollUp, 12, 25, KeyModifiers::NONE),
            None,
        ),
    ];
    for (ev, expected) in cases {
        let got = encode_mouse_for_agent(&ev, sgr, AGENT_AREA);
        log.line(format!("{ev:?} -> {}", show(&got)));
        assert_eq!(got.as_deref(), expected, "{ev:?} -> {}", show(&got));
    }
}

/// Presses, releases, drags and motion follow the agent's mode: 9 reports
/// presses only, 1000 presses/releases/wheel, 1002 adds drags, 1003 motion.
#[test]
fn lrk_mouse_event_kinds_follow_the_agents_mode() {
    let mut log = TestLog::new("lrk_mouse_event_kinds_follow_the_agents_mode");
    let down = at(MouseEventKind::Down(MouseButton::Left));
    let up = at(MouseEventKind::Up(MouseButton::Left));
    let drag = at(MouseEventKind::Drag(MouseButton::Left));
    let moved = at(MouseEventKind::Moved);
    let wheel = at(MouseEventKind::ScrollUp);
    let sgr = AgentMouseEncoding::Sgr;
    type Row = (AgentMouseMode, MouseEvent, Option<&'static [u8]>);
    let cases: Vec<Row> = vec![
        (AgentMouseMode::None, wheel, None),
        (AgentMouseMode::None, down, None),
        (AgentMouseMode::Press, down, Some(b"\x1b[<0;11;6M")),
        (AgentMouseMode::Press, up, None),
        (AgentMouseMode::PressRelease, down, Some(b"\x1b[<0;11;6M")),
        (AgentMouseMode::PressRelease, up, Some(b"\x1b[<0;11;6m")),
        (AgentMouseMode::PressRelease, drag, None),
        (AgentMouseMode::PressRelease, moved, None),
        (AgentMouseMode::ButtonMotion, drag, Some(b"\x1b[<32;11;6M")),
        (AgentMouseMode::ButtonMotion, moved, None),
        (AgentMouseMode::AnyMotion, moved, Some(b"\x1b[<35;11;6M")),
        (AgentMouseMode::AnyMotion, wheel, Some(b"\x1b[<64;11;6M")),
    ];
    for (mode, ev, expected) in cases {
        let got = encode_mouse_for_agent(&ev, tracking(mode, sgr), AGENT_AREA);
        log.line(format!("{mode:?} {:?} -> {}", ev.kind, show(&got)));
        assert_eq!(
            got.as_deref(),
            expected,
            "{mode:?} {:?} -> {}",
            ev.kind,
            show(&got)
        );
    }
}

/// Without 1006 the agent gets the encoding it asked for: X10 (`ESC [ M` and
/// three bytes of 32 + value), URXVT (`ESC [ 32+b ; x ; y M`).
#[test]
fn lrk_mouse_uses_the_agents_encoding_when_it_is_not_sgr() {
    let mut log = TestLog::new("lrk_mouse_uses_the_agents_encoding_when_it_is_not_sgr");
    let wheel = at(MouseEventKind::ScrollUp);
    let cases: Vec<(AgentMouseEncoding, Vec<u8>)> = vec![
        (
            AgentMouseEncoding::Default,
            vec![0x1b, b'[', b'M', 32 + 64, 32 + 11, 32 + 6],
        ),
        (
            AgentMouseEncoding::Utf8,
            vec![0x1b, b'[', b'M', 32 + 64, 32 + 11, 32 + 6],
        ),
        (AgentMouseEncoding::Urxvt, b"\x1b[96;11;6M".to_vec()),
    ];
    for (encoding, expected) in cases {
        let got = encode_mouse_for_agent(
            &wheel,
            tracking(AgentMouseMode::PressRelease, encoding),
            AGENT_AREA,
        );
        log.line(format!("{encoding:?} -> {}", show(&got)));
        assert_eq!(got, Some(expected), "{encoding:?} -> {}", show(&got));
    }
}

/// The recorder enables on its terminal what the agent tracks, always with
/// 1006, disables it when the agent does, and enables nothing for an agent
/// that tracks nothing.
#[test]
fn lrk_mouse_mirror_follows_the_agents_tracking_transitions() {
    let mut log = TestLog::new("lrk_mouse_mirror_follows_the_agents_tracking_transitions");
    let mut mirror = MouseMirror::new();
    // The modes on the recorder's terminal, applying every change written.
    let mut on: BTreeSet<u16> = BTreeSet::new();
    let mut step = |log: &mut TestLog, mirror: &mut MouseMirror, t: AgentMouseTracking| {
        let bytes = mirror.sync(t);
        log.line(format!("{t:?} -> {:?}", String::from_utf8_lossy(&bytes)));
        let changes = dec_modes(&bytes);
        for &(mode, action) in &changes {
            if action == 'h' {
                on.insert(mode);
            } else {
                on.remove(&mode);
            }
        }
        (changes, on.clone())
    };
    let modes = |items: &[u16]| items.iter().copied().collect::<BTreeSet<u16>>();
    let none = AgentMouseTracking::default();
    let (changes, _) = step(&mut log, &mut mirror, none);
    assert_eq!(changes, set(&[]), "no tracking, no modes");

    let click_sgr = tracking(AgentMouseMode::PressRelease, AgentMouseEncoding::Sgr);
    let (changes, _) = step(&mut log, &mut mirror, click_sgr);
    assert_eq!(changes, set(&[(1000, 'h'), (1006, 'h')]));
    let (changes, _) = step(&mut log, &mut mirror, click_sgr);
    assert_eq!(changes, set(&[]), "no change, nothing written");

    // The agent's encoding is the agent's; the recorder stays on SGR.
    let click_x10 = tracking(AgentMouseMode::PressRelease, AgentMouseEncoding::Default);
    let (changes, now) = step(&mut log, &mut mirror, click_x10);
    assert_eq!(changes, set(&[]));
    assert_eq!(now, modes(&[1000, 1006]));

    let drag = tracking(AgentMouseMode::ButtonMotion, AgentMouseEncoding::Default);
    let (changes, now) = step(&mut log, &mut mirror, drag);
    assert!(changes.contains(&(1002, 'h')), "{changes:?}");
    assert!(now.contains(&1002) && now.contains(&1006), "{now:?}");

    let (_, now) = step(&mut log, &mut mirror, none);
    assert_eq!(
        now,
        modes(&[]),
        "the agent disabled tracking, so does the recorder"
    );

    // X10 (9) is mirrored too.
    let x10 = tracking(AgentMouseMode::Press, AgentMouseEncoding::Default);
    let (changes, _) = step(&mut log, &mut mirror, x10);
    assert_eq!(changes, set(&[(9, 'h'), (1006, 'h')]));

    // Release undoes everything the mirror enabled, once.
    let released = mirror.release();
    log.line(format!(
        "release -> {:?}",
        String::from_utf8_lossy(&released)
    ));
    assert_eq!(dec_modes(&released), set(&[(9, 'l'), (1006, 'l')]));
    assert!(mirror.release().is_empty(), "nothing left to release");
}

/// The agent's tracking is read from its terminal state as it enables and
/// disables modes.
#[test]
fn lrk_mouse_tracking_is_read_from_the_agents_terminal_state() {
    let mut log = TestLog::new("lrk_mouse_tracking_is_read_from_the_agents_terminal_state");
    let mut state = TerminalState::new(24, 80);
    let read = |log: &mut TestLog, state: &TerminalState, what: &str| {
        let t = AgentMouseTracking::from_terminal_state(state);
        log.line(format!("{what}: {t:?}"));
        t
    };
    assert_eq!(
        read(&mut log, &state, "initial"),
        AgentMouseTracking::default()
    );
    state.process_data(b"\x1b[?1000h\x1b[?1006h");
    assert_eq!(
        read(&mut log, &state, "1000+1006"),
        tracking(AgentMouseMode::PressRelease, AgentMouseEncoding::Sgr)
    );
    state.process_data(b"\x1b[?1003h");
    assert_eq!(
        read(&mut log, &state, "1003").mode,
        AgentMouseMode::AnyMotion
    );
    state.process_data(b"\x1b[?1003l\x1b[?1000l\x1b[?1006l");
    assert_eq!(
        read(&mut log, &state, "all off"),
        AgentMouseTracking::default()
    );
}
