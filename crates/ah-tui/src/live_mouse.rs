// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The live recorder's mouse: it follows the agent's mouse tracking
//! (`specs/ah-agent-record.md` §6.0.5 LRK-AREQ8).
//!
//! tmux (with `mouse on`) and most terminal emulators deliver mouse events to
//! the program in a pane only while that program has enabled mouse tracking;
//! otherwise they act on the wheel themselves (tmux enters copy mode). The
//! live recorder sits between the outer terminal and the agent, so it
//! **mirrors** the agent's tracking mode onto its own terminal
//! ([`MouseMirror`]) and re-encodes each event it reads for the agent, in the
//! encoding the agent asked for and at agent-relative coordinates
//! ([`encode_mouse_for_agent`]). An agent that tracks no mouse mode gets no
//! mirrored mode, so the outer terminal keeps its wheel scrolling and its
//! text selection.
//!
//! Everything here is pure (bytes in, bytes out) so it is tested without a
//! TTY; the recorder loop in `record.rs` writes the bytes through
//! [`crate::terminal::write_mouse_mirror`], which also records what is
//! enabled so every exit path (`cleanup_terminal`) can disable it.
//!
//! The mode and encoding numbers and the report formats are xterm's:
//! <https://invisible-island.net/xterm/ctlseqs/ctlseqs.html#h2-Mouse-Tracking>.

use ah_recorder::TerminalState;
use ratatui::crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;

/// The mouse tracking mode the agent enabled (DEC private modes; the last one
/// set wins, as in xterm).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AgentMouseMode {
    /// No tracking: the terminal keeps the mouse.
    #[default]
    None,
    /// `?9` (X10): button presses only.
    Press,
    /// `?1000` (VT200): presses, releases and wheel steps.
    PressRelease,
    /// `?1002`: as `?1000`, plus motion while a button is held (drags).
    ButtonMotion,
    /// `?1003`: as `?1002`, plus motion with no button held.
    AnyMotion,
}

impl AgentMouseMode {
    /// The DEC private mode number that enables this mode; `None` for
    /// [`AgentMouseMode::None`].
    pub fn dec_mode(self) -> Option<u16> {
        match self {
            AgentMouseMode::None => None,
            AgentMouseMode::Press => Some(9),
            AgentMouseMode::PressRelease => Some(1000),
            AgentMouseMode::ButtonMotion => Some(1002),
            AgentMouseMode::AnyMotion => Some(1003),
        }
    }
}

/// The encoding the agent asked mouse reports to use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AgentMouseEncoding {
    /// The default (X10) form: `ESC [ M` and three bytes of `32 + value`.
    #[default]
    Default,
    /// `?1005`: the default form with each value written as a UTF-8 character.
    Utf8,
    /// `?1006` (SGR): `ESC [ < b ; x ; y M` (press) / `m` (release). `?1016`
    /// (SGR with pixel coordinates) is treated as SGR: the recorder reports
    /// cells, the only unit it knows of the agent's terminal.
    Sgr,
    /// `?1015` (URXVT): `ESC [ 32+b ; x ; y M`.
    Urxvt,
}

/// What the agent asked of the mouse: its tracking mode and report encoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AgentMouseTracking {
    pub mode: AgentMouseMode,
    pub encoding: AgentMouseEncoding,
}

impl AgentMouseTracking {
    /// What the agent asked for, from its terminal state.
    ///
    /// The tracking mode (`?9`/`?1000`/`?1002`/`?1003`) is the vt100 parser's,
    /// which keeps the last one set. Each encoding (`?1005`, `?1006`, `?1015`,
    /// `?1016`) is an independent flag of [`ah_recorder::TermFeatures`]; when
    /// the agent has enabled more than one, SGR (`?1006` or `?1016`) wins, then
    /// URXVT, then UTF-8 (`specs/ah-agent-record.md` §6.0.5 LRK-AREQ8): an
    /// agent enabling several asks for the most capable one it knows.
    pub fn from_terminal_state(state: &TerminalState) -> Self {
        let screen = state.parser().screen();
        let mode = match screen.mouse_protocol_mode() {
            vt100::MouseProtocolMode::None => AgentMouseMode::None,
            vt100::MouseProtocolMode::Press => AgentMouseMode::Press,
            vt100::MouseProtocolMode::PressRelease => AgentMouseMode::PressRelease,
            vt100::MouseProtocolMode::ButtonMotion => AgentMouseMode::ButtonMotion,
            vt100::MouseProtocolMode::AnyMotion => AgentMouseMode::AnyMotion,
        };
        let feats = state.term_features();
        let encoding = if feats.sgr_mouse_1006 || feats.sgr_pixel_mouse_1016 {
            AgentMouseEncoding::Sgr
        } else if feats.urxvt_mouse_1015 {
            AgentMouseEncoding::Urxvt
        } else if feats.utf8_mouse_1005 {
            AgentMouseEncoding::Utf8
        } else {
            AgentMouseEncoding::Default
        };
        Self { mode, encoding }
    }

    /// Whether the agent tracks the mouse at all.
    pub fn is_tracking(&self) -> bool {
        self.mode != AgentMouseMode::None
    }
}

/// The area the agent's terminal occupies inside the recorder's: the
/// session viewer's terminal area (right of the gutter, above the status
/// row), bottom-aligned to the agent's screen size. While the viewer follows
/// the agent (it does whenever the agent is written to), the bottom rows of
/// that area are the agent's screen.
pub fn agent_area(terminal_area: Rect, agent_rows: u16, agent_cols: u16) -> Rect {
    let height = agent_rows.min(terminal_area.height);
    Rect {
        x: terminal_area.x,
        y: terminal_area.y + terminal_area.height - height,
        width: agent_cols.min(terminal_area.width),
        height,
    }
}

/// The button number of xterm's reports for `button` (0 left, 1 middle,
/// 2 right).
fn button_code(button: MouseButton) -> u16 {
    match button {
        MouseButton::Left => 0,
        MouseButton::Middle => 1,
        MouseButton::Right => 2,
    }
}

/// The modifier bits xterm adds to the button number: Shift 4, Meta 8,
/// Control 16.
fn modifier_bits(modifiers: KeyModifiers) -> u16 {
    let mut bits = 0;
    if modifiers.contains(KeyModifiers::SHIFT) {
        bits |= 4;
    }
    if modifiers.contains(KeyModifiers::ALT) {
        bits |= 8;
    }
    if modifiers.contains(KeyModifiers::CONTROL) {
        bits |= 16;
    }
    bits
}

/// Re-encode a mouse event the recorder read (crossterm, 0-based, in the
/// recorder's terminal) for the agent: 1-based coordinates relative to
/// `agent_area` (the agent's terminal inside the recorder's, i.e. minus the
/// gutter). `None` when the event is outside `agent_area`, is a kind the
/// agent's mode does not report, or cannot be written in the agent's
/// encoding (a default-encoding coordinate past 223).
pub fn encode_mouse_for_agent(
    event: &MouseEvent,
    tracking: AgentMouseTracking,
    agent_area: Rect,
) -> Option<Vec<u8>> {
    let inside = event.column >= agent_area.x
        && event.row >= agent_area.y
        && event.column < agent_area.x.saturating_add(agent_area.width)
        && event.row < agent_area.y.saturating_add(agent_area.height);
    if !inside {
        return None;
    }
    let x = event.column - agent_area.x + 1;
    let y = event.row - agent_area.y + 1;

    // (button number before modifiers, whether this is a release)
    let (button, release) = match (tracking.mode, event.kind) {
        (AgentMouseMode::None, _) => return None,
        (_, MouseEventKind::Down(button)) => (button_code(button), false),
        (_, MouseEventKind::ScrollUp) => (64, false),
        (_, MouseEventKind::ScrollDown) => (65, false),
        (_, MouseEventKind::ScrollLeft) => (66, false),
        (_, MouseEventKind::ScrollRight) => (67, false),
        // X10 reports presses only.
        (AgentMouseMode::Press, _) => return None,
        (_, MouseEventKind::Up(button)) => (button_code(button), true),
        (AgentMouseMode::ButtonMotion | AgentMouseMode::AnyMotion, MouseEventKind::Drag(b)) => {
            (32 + button_code(b), false)
        }
        // Motion with no button: "button 3" plus the motion bit.
        (AgentMouseMode::AnyMotion, MouseEventKind::Moved) => (32 + 3, false),
        _ => return None,
    };
    // X10 mode carries no modifiers.
    let button = if tracking.mode == AgentMouseMode::Press {
        button
    } else {
        button + modifier_bits(event.modifiers)
    };

    match tracking.encoding {
        AgentMouseEncoding::Sgr => {
            let end = if release { 'm' } else { 'M' };
            Some(format!("\x1b[<{button};{x};{y}{end}").into_bytes())
        }
        AgentMouseEncoding::Urxvt => {
            // A release is "button 3", as in the default form.
            let b = if release { 3 + (button & !3) } else { button };
            Some(format!("\x1b[{};{x};{y}M", 32 + b).into_bytes())
        }
        AgentMouseEncoding::Default | AgentMouseEncoding::Utf8 => {
            let b = if release { 3 + (button & !3) } else { button };
            let mut out = b"\x1b[M".to_vec();
            for value in [b, x, y] {
                let code = 32 + u32::from(value);
                if tracking.encoding == AgentMouseEncoding::Utf8 {
                    let ch = char::from_u32(code)?;
                    let mut buf = [0_u8; 4];
                    out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                } else {
                    out.push(u8::try_from(code).ok()?);
                }
            }
            Some(out)
        }
    }
}

/// The SGR encoding mode the recorder asks of its terminal while it mirrors
/// any tracking mode, so every event it reads parses unambiguously.
const SGR_ENCODING_MODE: u16 = 1006;

/// The mouse modes the recorder has enabled on its own terminal, mirroring
/// the agent's ([`MouseMirror::sync`]).
#[derive(Debug, Default)]
pub struct MouseMirror {
    /// The tracking mode currently enabled on the recorder's terminal.
    mode: Option<u16>,
    /// Whether `?1006` is enabled on the recorder's terminal.
    sgr: bool,
}

impl MouseMirror {
    pub fn new() -> Self {
        Self::default()
    }

    /// The DEC private mode sequences to write to the recorder's terminal so it
    /// tracks what the agent tracks (plus 1006 while any mode is on); empty
    /// when nothing changes. The agent's encoding is not mirrored: the
    /// recorder always reads SGR and re-encodes each event for the agent.
    pub fn sync(&mut self, tracking: AgentMouseTracking) -> Vec<u8> {
        let target = tracking.mode.dec_mode();
        let mut out = Vec::new();
        if self.mode != target {
            if let Some(old) = self.mode.take() {
                out.extend_from_slice(format!("\x1b[?{old}l").as_bytes());
            }
            if let Some(new) = target {
                out.extend_from_slice(format!("\x1b[?{new}h").as_bytes());
                self.mode = Some(new);
            }
        }
        let want_sgr = target.is_some();
        if want_sgr != self.sgr {
            let action = if want_sgr { 'h' } else { 'l' };
            out.extend_from_slice(format!("\x1b[?{SGR_ENCODING_MODE}{action}").as_bytes());
            self.sgr = want_sgr;
        }
        out
    }

    /// Disable every mode it enabled (recorder exit, agent exit).
    pub fn release(&mut self) -> Vec<u8> {
        self.sync(AgentMouseTracking::default())
    }

    /// The DEC private modes currently enabled on the recorder's terminal, for
    /// the cleanup bookkeeping of [`crate::terminal::write_mouse_mirror`].
    pub fn enabled_modes(&self) -> Vec<u16> {
        self.mode.into_iter().chain(self.sgr.then_some(SGR_ENCODING_MODE)).collect()
    }

    /// Whether the recorder currently mirrors a tracking mode.
    pub fn is_mirroring(&self) -> bool {
        self.mode.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(kind: MouseEventKind, column: u16, row: u16) -> MouseEvent {
        MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }
    }

    /// The agent's area is the bottom of the viewer's terminal area, clipped to
    /// it.
    #[test]
    fn agent_area_is_bottom_aligned_and_clipped() {
        let area = Rect::new(3, 0, 80, 24);
        assert_eq!(agent_area(area, 24, 78), Rect::new(3, 0, 78, 24));
        assert_eq!(agent_area(area, 20, 78), Rect::new(3, 4, 78, 20));
        assert_eq!(agent_area(area, 30, 100), Rect::new(3, 0, 80, 24));
    }

    /// Releases in URXVT and default encodings are "button 3" with the
    /// modifier bits kept; a default-encoding coordinate past 223 has no
    /// encoding, UTF-8 writes it as a two-byte character.
    #[test]
    fn releases_and_large_coordinates_per_encoding() {
        let area = Rect::new(0, 0, 400, 50);
        let up = MouseEvent {
            modifiers: KeyModifiers::SHIFT,
            ..at(MouseEventKind::Up(MouseButton::Left), 0, 0)
        };
        let t = |encoding| AgentMouseTracking {
            mode: AgentMouseMode::PressRelease,
            encoding,
        };
        assert_eq!(
            encode_mouse_for_agent(&up, t(AgentMouseEncoding::Urxvt), area),
            Some(b"\x1b[39;1;1M".to_vec())
        );
        assert_eq!(
            encode_mouse_for_agent(&up, t(AgentMouseEncoding::Default), area),
            Some(vec![0x1b, b'[', b'M', 32 + 7, 33, 33])
        );
        assert_eq!(
            encode_mouse_for_agent(&up, t(AgentMouseEncoding::Sgr), area),
            Some(b"\x1b[<4;1;1m".to_vec())
        );
        let far = at(MouseEventKind::Down(MouseButton::Right), 299, 0);
        assert_eq!(
            encode_mouse_for_agent(&far, t(AgentMouseEncoding::Default), area),
            None
        );
        let utf8 = encode_mouse_for_agent(&far, t(AgentMouseEncoding::Utf8), area).unwrap();
        let mut expected = vec![0x1b, b'[', b'M', 32 + 2];
        expected.extend_from_slice("\u{14c}".as_bytes()); // 32 + 300
        expected.push(33);
        assert_eq!(utf8, expected);
    }

    /// X10 drops modifiers; a wheel step is a press and is reported.
    #[test]
    fn x10_reports_wheel_presses_without_modifiers() {
        let area = Rect::new(0, 0, 80, 24);
        let wheel = MouseEvent {
            modifiers: KeyModifiers::CONTROL,
            ..at(MouseEventKind::ScrollDown, 4, 2)
        };
        let t = AgentMouseTracking {
            mode: AgentMouseMode::Press,
            encoding: AgentMouseEncoding::Sgr,
        };
        assert_eq!(
            encode_mouse_for_agent(&wheel, t, area),
            Some(b"\x1b[<65;5;3M".to_vec())
        );
    }

    /// When the agent enables several encodings, SGR (`?1006` or `?1016`)
    /// wins, then URXVT (`?1015`), then UTF-8 (`?1005`), whatever the order it
    /// set them in; resetting the winner falls back to the next one still on
    /// (LRK-AREQ8).
    #[test]
    fn encoding_precedence_is_sgr_then_urxvt_then_utf8() {
        let encoding_after = |data: &[u8]| {
            let mut state = TerminalState::new(24, 80);
            state.process_data(b"\x1b[?1000h");
            state.process_data(data);
            AgentMouseTracking::from_terminal_state(&state).encoding
        };
        let cases: &[(&[u8], AgentMouseEncoding)] = &[
            (b"", AgentMouseEncoding::Default),
            (b"\x1b[?1005h", AgentMouseEncoding::Utf8),
            (b"\x1b[?1006h\x1b[?1005h", AgentMouseEncoding::Sgr),
            (b"\x1b[?1005h\x1b[?1006h", AgentMouseEncoding::Sgr),
            (b"\x1b[?1006h\x1b[?1015h", AgentMouseEncoding::Sgr),
            (b"\x1b[?1015h\x1b[?1006h", AgentMouseEncoding::Sgr),
            (b"\x1b[?1015h\x1b[?1016h", AgentMouseEncoding::Sgr),
            (b"\x1b[?1015h\x1b[?1005h", AgentMouseEncoding::Urxvt),
            (b"\x1b[?1005h\x1b[?1015h", AgentMouseEncoding::Urxvt),
            (
                b"\x1b[?1005;1015;1006h\x1b[?1006l",
                AgentMouseEncoding::Urxvt,
            ),
            (
                b"\x1b[?1005h\x1b[?1015h\x1b[?1015l",
                AgentMouseEncoding::Utf8,
            ),
            (
                b"\x1b[?1005h\x1b[?1006h\x1b[?1006l",
                AgentMouseEncoding::Utf8,
            ),
        ];
        for (data, expected) in cases {
            assert_eq!(
                encoding_after(data),
                *expected,
                "{:?}",
                String::from_utf8_lossy(data)
            );
        }
    }

    /// The bookkeeping lists exactly what is on.
    #[test]
    fn enabled_modes_follow_sync_and_release() {
        let mut mirror = MouseMirror::new();
        assert!(mirror.enabled_modes().is_empty() && !mirror.is_mirroring());
        mirror.sync(AgentMouseTracking {
            mode: AgentMouseMode::AnyMotion,
            encoding: AgentMouseEncoding::Default,
        });
        assert_eq!(mirror.enabled_modes(), vec![1003, 1006]);
        assert!(mirror.is_mirroring());
        assert_eq!(mirror.release(), b"\x1b[?1003l\x1b[?1006l".to_vec());
        assert!(mirror.enabled_modes().is_empty());
    }
}
