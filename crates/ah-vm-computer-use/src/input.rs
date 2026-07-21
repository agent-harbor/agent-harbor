// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Pointer + keyboard input **sequence builders** (VM2).
//!
//! These are pure functions that turn a high-level intent (`type("Ab!")`,
//! `key("ctrl+c")`, `click(x, y)`) into an ordered list of [`InputEvent`]s —
//! the exact `PointerEvent` / `KeyEvent` messages, in the exact order, that must
//! go on the wire. They touch no socket, so unit tests assert the precise event
//! ordering and (via [`InputEvent::to_bytes`]) the precise wire bytes with no
//! server. [`crate::client::VncClient`]'s input methods are thin wrappers that
//! encode these sequences over the live stream.
//!
//! # Keysyms
//!
//! Keys are identified by **X11 keysyms** (RFC 6143 §7.5.4). For printable
//! ASCII (`0x20..=0x7e`) the keysym is simply the character's code point, so
//! `'A'` is `0x41` and `'!'` is `0x21`. Characters that a US keyboard produces
//! only with Shift held (uppercase letters and the shifted symbols) are wrapped
//! in a `Shift_L` press/release by [`type_text`]; the keysym itself is still the
//! shifted character. Named keys (Return, Tab, arrows, …) and modifiers live in
//! the [`keysym`] constants and the `0xff00` keysym range.

use crate::error::{Result, RfbError};
use crate::rfb::{self, BUTTON_LEFT, BUTTON_MIDDLE, BUTTON_RIGHT};

/// X11 keysym constants for the non-printable keys VM2 needs (RFC 6143 refers to
/// the X Window System keysym encoding; these are the canonical `keysymdef.h`
/// values).
pub mod keysym {
    // Whitespace / editing.
    /// `Return` / Enter.
    pub const RETURN: u32 = 0xff0d;
    /// `Tab`.
    pub const TAB: u32 = 0xff09;
    /// `Escape`.
    pub const ESCAPE: u32 = 0xff1b;
    /// `BackSpace`.
    pub const BACKSPACE: u32 = 0xff08;
    /// `Delete`.
    pub const DELETE: u32 = 0xffff;
    /// `space` (also the printable-ASCII code point `0x20`).
    pub const SPACE: u32 = 0x0020;

    // Navigation.
    /// `Home`.
    pub const HOME: u32 = 0xff50;
    /// `Left` arrow.
    pub const LEFT: u32 = 0xff51;
    /// `Up` arrow.
    pub const UP: u32 = 0xff52;
    /// `Right` arrow.
    pub const RIGHT: u32 = 0xff53;
    /// `Down` arrow.
    pub const DOWN: u32 = 0xff54;
    /// `Page_Up`.
    pub const PAGE_UP: u32 = 0xff55;
    /// `Page_Down`.
    pub const PAGE_DOWN: u32 = 0xff56;
    /// `End`.
    pub const END: u32 = 0xff57;

    // Modifiers (left-hand variants; VM2 always emits the `_L` form).
    /// `Shift_L`.
    pub const SHIFT_L: u32 = 0xffe1;
    /// `Control_L`.
    pub const CONTROL_L: u32 = 0xffe3;
    /// `Alt_L` (a.k.a. Option on macOS).
    pub const ALT_L: u32 = 0xffe9;
    /// `Meta_L`.
    pub const META_L: u32 = 0xffe7;
    /// `Super_L` — the macOS Command key maps here.
    pub const SUPER_L: u32 = 0xffeb;
}

/// A mouse button, mapped to its RFB `PointerEvent` button-mask bit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseButton {
    /// Primary (left) button — mask bit `0`.
    Left,
    /// Middle button — mask bit `1`.
    Middle,
    /// Secondary (right) button — mask bit `2`.
    Right,
}

impl MouseButton {
    /// The `PointerEvent` button-mask bit for this button.
    pub fn mask(self) -> u8 {
        match self {
            MouseButton::Left => BUTTON_LEFT,
            MouseButton::Middle => BUTTON_MIDDLE,
            MouseButton::Right => BUTTON_RIGHT,
        }
    }
}

/// One RFB input message: either a `KeyEvent` or a `PointerEvent`.
///
/// Sequence builders return `Vec<InputEvent>` so tests can assert the ordered
/// list directly; [`InputEvent::encode`] / [`InputEvent::to_bytes`] produce the
/// exact wire bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputEvent {
    /// A `KeyEvent`: press (`down = true`) or release the given keysym.
    Key {
        /// `true` for key-press, `false` for key-release.
        down: bool,
        /// The X11 keysym.
        keysym: u32,
    },
    /// A `PointerEvent`: pointer at `(x, y)` with `button_mask` held.
    Pointer {
        /// Bitmask of currently-pressed buttons (see [`MouseButton::mask`]).
        button_mask: u8,
        /// X coordinate in framebuffer pixels.
        x: u16,
        /// Y coordinate in framebuffer pixels.
        y: u16,
    },
}

impl InputEvent {
    /// A key-press event.
    pub fn key_down(keysym: u32) -> Self {
        InputEvent::Key { down: true, keysym }
    }

    /// A key-release event.
    pub fn key_up(keysym: u32) -> Self {
        InputEvent::Key {
            down: false,
            keysym,
        }
    }

    /// A pointer event.
    pub fn pointer(button_mask: u8, x: u16, y: u16) -> Self {
        InputEvent::Pointer { button_mask, x, y }
    }

    /// Encode this event onto `w` using the RFB codec.
    pub fn encode<W: std::io::Write>(&self, w: &mut W) -> Result<()> {
        match *self {
            InputEvent::Key { down, keysym } => rfb::write_key_event(w, down, keysym),
            InputEvent::Pointer { button_mask, x, y } => {
                rfb::write_pointer_event(w, button_mask, x, y)
            }
        }
    }

    /// The exact wire bytes for this event.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut buf = Vec::new();
        // Encoding to an in-memory Vec is infallible.
        self.encode(&mut buf).expect("encoding to Vec cannot fail");
        buf
    }
}

/// Encode a whole slice of events to a single byte buffer, in order.
pub fn encode_all(events: &[InputEvent]) -> Vec<u8> {
    let mut buf = Vec::new();
    for e in events {
        e.encode(&mut buf).expect("encoding to Vec cannot fail");
    }
    buf
}

// ---------------------------------------------------------------------------
// Character -> keysym mapping
// ---------------------------------------------------------------------------

/// The X11 keysym for a printable ASCII character plus whether a US keyboard
/// needs Shift held to produce it.
///
/// For printable ASCII the keysym equals the code point; `needs_shift` is true
/// for uppercase letters and the shifted symbols. Returns `None` for anything
/// outside printable ASCII (callers map `\n`/`\t` before reaching here).
fn ascii_keysym(c: char) -> Option<(u32, bool)> {
    if !c.is_ascii() {
        return None;
    }
    match c {
        ' '..='~' => Some((c as u32, requires_shift(c))),
        _ => None,
    }
}

/// Whether producing `c` on a US keyboard requires Shift held.
fn requires_shift(c: char) -> bool {
    c.is_ascii_uppercase()
        || matches!(
            c,
            '!' | '@'
                | '#'
                | '$'
                | '%'
                | '^'
                | '&'
                | '*'
                | '('
                | ')'
                | '_'
                | '+'
                | '{'
                | '}'
                | '|'
                | ':'
                | '"'
                | '<'
                | '>'
                | '?'
                | '~'
        )
}

// ---------------------------------------------------------------------------
// type(text)
// ---------------------------------------------------------------------------

/// Build the `KeyEvent` sequence that types `text`.
///
/// Each character becomes a key-down/key-up pair. Characters that need Shift
/// (uppercase letters, shifted symbols) are wrapped: `Shift_L` down → key down
/// → key up → `Shift_L` up. `\n`/`\r` map to Return and `\t` to Tab. An
/// unsupported character (non-ASCII) is an error, so callers get a precise
/// failure rather than a silently-dropped keystroke.
pub fn type_text(text: &str) -> Result<Vec<InputEvent>> {
    let mut events = Vec::new();
    for c in text.chars() {
        let (keysym, shift) = match c {
            '\n' | '\r' => (keysym::RETURN, false),
            '\t' => (keysym::TAB, false),
            _ => ascii_keysym(c)
                .ok_or_else(|| RfbError::Malformed(format!("cannot type character {c:?}")))?,
        };
        if shift {
            events.push(InputEvent::key_down(keysym::SHIFT_L));
            events.push(InputEvent::key_down(keysym));
            events.push(InputEvent::key_up(keysym));
            events.push(InputEvent::key_up(keysym::SHIFT_L));
        } else {
            events.push(InputEvent::key_down(keysym));
            events.push(InputEvent::key_up(keysym));
        }
    }
    Ok(events)
}

// ---------------------------------------------------------------------------
// key(combo)
// ---------------------------------------------------------------------------

/// Resolve a modifier name (case-insensitive) to its keysym.
fn modifier_keysym(name: &str) -> Option<u32> {
    match name.to_ascii_lowercase().as_str() {
        "shift" => Some(keysym::SHIFT_L),
        "ctrl" | "control" => Some(keysym::CONTROL_L),
        "alt" | "opt" | "option" => Some(keysym::ALT_L),
        "meta" => Some(keysym::META_L),
        "cmd" | "command" | "super" | "win" => Some(keysym::SUPER_L),
        _ => None,
    }
}

/// Resolve a named key (case-insensitive) to its keysym.
fn named_key_keysym(name: &str) -> Option<u32> {
    match name.to_ascii_lowercase().as_str() {
        "return" | "enter" => Some(keysym::RETURN),
        "tab" => Some(keysym::TAB),
        "escape" | "esc" => Some(keysym::ESCAPE),
        "backspace" | "bksp" => Some(keysym::BACKSPACE),
        "delete" | "del" => Some(keysym::DELETE),
        "space" => Some(keysym::SPACE),
        "home" => Some(keysym::HOME),
        "end" => Some(keysym::END),
        "left" => Some(keysym::LEFT),
        "right" => Some(keysym::RIGHT),
        "up" => Some(keysym::UP),
        "down" => Some(keysym::DOWN),
        "pageup" | "pgup" => Some(keysym::PAGE_UP),
        "pagedown" | "pgdn" => Some(keysym::PAGE_DOWN),
        _ => None,
    }
}

/// Resolve the final key token of a combo: a named key, else a single printable
/// ASCII character (whose keysym is its code point). Its Shift requirement is
/// **not** auto-applied here — modifiers in a combo are explicit.
fn key_token_keysym(token: &str) -> Result<u32> {
    if let Some(k) = named_key_keysym(token) {
        return Ok(k);
    }
    let mut chars = token.chars();
    if let (Some(c), None) = (chars.next(), chars.next()) {
        if let Some((keysym, _shift)) = ascii_keysym(c) {
            return Ok(keysym);
        }
    }
    Err(RfbError::Malformed(format!("unknown key: {token:?}")))
}

/// Parse a `mod+mod+key` combo (e.g. `return`, `ctrl+c`, `cmd+q`) into its
/// press/release sequence: press each modifier in order, press then release the
/// key, then release the modifiers in **reverse** order.
///
/// Modifier names: `shift`, `ctrl`/`control`, `alt`/`opt`/`option`, `meta`,
/// `cmd`/`command`/`super`/`win`. The macOS Command key maps to `Super_L`.
pub fn key_combo(combo: &str) -> Result<Vec<InputEvent>> {
    let parts: Vec<&str> = combo.split('+').filter(|p| !p.is_empty()).collect();
    if parts.is_empty() {
        return Err(RfbError::Malformed("empty key combo".into()));
    }
    let (key_token, mod_tokens) = parts.split_last().expect("non-empty checked above");

    let mut modifiers = Vec::with_capacity(mod_tokens.len());
    for m in mod_tokens {
        let ks = modifier_keysym(m)
            .ok_or_else(|| RfbError::Malformed(format!("unknown modifier: {m:?}")))?;
        modifiers.push(ks);
    }
    let key = key_token_keysym(key_token)?;

    let mut events = Vec::with_capacity(modifiers.len() * 2 + 2);
    for &m in &modifiers {
        events.push(InputEvent::key_down(m));
    }
    events.push(InputEvent::key_down(key));
    events.push(InputEvent::key_up(key));
    for &m in modifiers.iter().rev() {
        events.push(InputEvent::key_up(m));
    }
    Ok(events)
}

// ---------------------------------------------------------------------------
// pointer sequences
// ---------------------------------------------------------------------------

/// A pointer move to `(x, y)` with no buttons held (a single `PointerEvent`).
pub fn move_seq(x: u16, y: u16) -> Vec<InputEvent> {
    vec![InputEvent::pointer(0, x, y)]
}

/// A click of `button` at `(x, y)`: move (mask 0) → button-down → button-up,
/// all at the same coordinates.
pub fn click_seq(x: u16, y: u16, button: MouseButton) -> Vec<InputEvent> {
    vec![
        InputEvent::pointer(0, x, y),
        InputEvent::pointer(button.mask(), x, y),
        InputEvent::pointer(0, x, y),
    ]
}

/// A drag of `button` from `(x0, y0)` to `(x1, y1)`: move to the start, press,
/// move to the end with the button still held, then release.
pub fn drag_seq(from: (u16, u16), to: (u16, u16), button: MouseButton) -> Vec<InputEvent> {
    let (x0, y0) = from;
    let (x1, y1) = to;
    let mask = button.mask();
    vec![
        InputEvent::pointer(0, x0, y0),
        InputEvent::pointer(mask, x0, y0),
        InputEvent::pointer(mask, x1, y1),
        InputEvent::pointer(0, x1, y1),
    ]
}

#[cfg(test)]
mod tests {
    use super::keysym::*;
    use super::*;

    #[test]
    fn key_event_bytes_match_codec() {
        // InputEvent::to_bytes must equal the rfb codec's own output.
        let mut expected = Vec::new();
        rfb::write_key_event(&mut expected, true, 0x41).unwrap();
        assert_eq!(InputEvent::key_down(0x41).to_bytes(), expected);

        let mut ep = Vec::new();
        rfb::write_pointer_event(&mut ep, BUTTON_LEFT, 7, 9).unwrap();
        assert_eq!(InputEvent::pointer(BUTTON_LEFT, 7, 9).to_bytes(), ep);
    }

    #[test]
    fn ascii_keysyms_and_shift() {
        // Letters: keysym is the code point; uppercase needs shift.
        assert_eq!(ascii_keysym('a'), Some((0x61, false)));
        assert_eq!(ascii_keysym('A'), Some((0x41, true)));
        assert_eq!(ascii_keysym('z'), Some((0x7a, false)));
        // Digits: no shift.
        assert_eq!(ascii_keysym('0'), Some((0x30, false)));
        assert_eq!(ascii_keysym('9'), Some((0x39, false)));
        // Unshifted symbols.
        assert_eq!(ascii_keysym(' '), Some((0x20, false)));
        assert_eq!(ascii_keysym('-'), Some((0x2d, false)));
        assert_eq!(ascii_keysym('='), Some((0x3d, false)));
        assert_eq!(ascii_keysym(';'), Some((0x3b, false)));
        // Shifted symbols: keysym is the shifted char's code point, needs shift.
        assert_eq!(ascii_keysym('!'), Some((0x21, true)));
        assert_eq!(ascii_keysym('@'), Some((0x40, true)));
        assert_eq!(ascii_keysym('_'), Some((0x5f, true)));
        assert_eq!(ascii_keysym('?'), Some((0x3f, true)));
        assert_eq!(ascii_keysym('~'), Some((0x7e, true)));
        // Non-ASCII is unsupported.
        assert_eq!(ascii_keysym('é'), None);
    }

    #[test]
    fn type_wraps_shifted_chars_in_shift() {
        // "Ab!" — uppercase A (shifted), lowercase b (plain), '!' (shifted).
        let seq = type_text("Ab!").unwrap();
        assert_eq!(
            seq,
            vec![
                // A: Shift down, A down, A up, Shift up
                InputEvent::key_down(SHIFT_L),
                InputEvent::key_down(0x41),
                InputEvent::key_up(0x41),
                InputEvent::key_up(SHIFT_L),
                // b: down, up (no shift)
                InputEvent::key_down(0x62),
                InputEvent::key_up(0x62),
                // !: Shift down, ! down, ! up, Shift up
                InputEvent::key_down(SHIFT_L),
                InputEvent::key_down(0x21),
                InputEvent::key_up(0x21),
                InputEvent::key_up(SHIFT_L),
            ]
        );
    }

    #[test]
    fn type_maps_newline_and_tab() {
        let seq = type_text("\t\n").unwrap();
        assert_eq!(
            seq,
            vec![
                InputEvent::key_down(TAB),
                InputEvent::key_up(TAB),
                InputEvent::key_down(RETURN),
                InputEvent::key_up(RETURN),
            ]
        );
    }

    #[test]
    fn type_rejects_non_ascii() {
        assert!(type_text("café").is_err());
    }

    #[test]
    fn key_combo_ctrl_c_order() {
        // Modifier pressed before, released after; key pressed/released between.
        let seq = key_combo("ctrl+c").unwrap();
        assert_eq!(
            seq,
            vec![
                InputEvent::key_down(CONTROL_L),
                InputEvent::key_down(0x63),
                InputEvent::key_up(0x63),
                InputEvent::key_up(CONTROL_L),
            ]
        );
    }

    #[test]
    fn key_combo_multi_modifier_reverse_release() {
        // cmd+shift+q — press cmd, shift, q; release q, shift, cmd (reverse).
        let seq = key_combo("cmd+shift+q").unwrap();
        assert_eq!(
            seq,
            vec![
                InputEvent::key_down(SUPER_L),
                InputEvent::key_down(SHIFT_L),
                InputEvent::key_down(0x71),
                InputEvent::key_up(0x71),
                InputEvent::key_up(SHIFT_L),
                InputEvent::key_up(SUPER_L),
            ]
        );
    }

    #[test]
    fn key_combo_named_keys() {
        assert_eq!(
            key_combo("return").unwrap(),
            vec![InputEvent::key_down(RETURN), InputEvent::key_up(RETURN)]
        );
        assert_eq!(
            key_combo("cmd+q").unwrap(),
            vec![
                InputEvent::key_down(SUPER_L),
                InputEvent::key_down(0x71),
                InputEvent::key_up(0x71),
                InputEvent::key_up(SUPER_L),
            ]
        );
        // Case-insensitive names.
        assert_eq!(key_combo("ESC").unwrap(), key_combo("escape").unwrap());
    }

    #[test]
    fn key_combo_rejects_unknown() {
        assert!(key_combo("frobnicate+c").is_err());
        assert!(key_combo("ctrl+nope").is_err());
        assert!(key_combo("").is_err());
    }

    #[test]
    fn click_is_move_down_up() {
        let seq = click_seq(100, 200, MouseButton::Left);
        assert_eq!(
            seq,
            vec![
                InputEvent::pointer(0, 100, 200),
                InputEvent::pointer(BUTTON_LEFT, 100, 200),
                InputEvent::pointer(0, 100, 200),
            ]
        );
        // Right-click uses the right button mask.
        let right = click_seq(5, 6, MouseButton::Right);
        assert_eq!(right[1], InputEvent::pointer(BUTTON_RIGHT, 5, 6));
    }

    #[test]
    fn move_and_drag_sequences() {
        assert_eq!(move_seq(3, 4), vec![InputEvent::pointer(0, 3, 4)]);

        let seq = drag_seq((10, 20), (30, 40), MouseButton::Left);
        assert_eq!(
            seq,
            vec![
                InputEvent::pointer(0, 10, 20),
                InputEvent::pointer(BUTTON_LEFT, 10, 20),
                InputEvent::pointer(BUTTON_LEFT, 30, 40),
                InputEvent::pointer(0, 30, 40),
            ]
        );
    }

    #[test]
    fn encode_all_concatenates_in_order() {
        let seq = click_seq(1, 2, MouseButton::Left);
        let mut expected = Vec::new();
        for e in &seq {
            e.encode(&mut expected).unwrap();
        }
        assert_eq!(encode_all(&seq), expected);
        // 3 pointer events × 6 bytes each.
        assert_eq!(encode_all(&seq).len(), 18);
    }
}
