// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Simplified terminal state for the AH multiplexer.
//!
//! This module provides a simplified wrapper around vt100::Parser for terminal
//! state management without the snapshot tracking functionality of ah-recorder.
//! This avoids cyclic dependencies in the crate graph.

use std::sync::Arc;

/// Terminal feature flags that track which input-affecting modes are active
#[derive(Debug, Clone, Default)]
pub struct TermFeatures {
    pub mouse_1000: bool, // click
    pub mouse_1002: bool, // button-motion
    pub mouse_1003: bool, // any-motion
    pub sgr_mouse_1006: bool,
    pub focus_1004: bool,
    pub bracketed_paste_2004: bool,
    pub app_cursor_1: bool, // DECCKM
    /// The cursor shape the program selected with DECSCUSR (`CSI Ps SP q`).
    pub cursor_shape: crate::cursor::CursorShape,
}

/// Function type for writing replies to the terminal (used for cursor position reports, etc.)
pub type WriteReplyFn = Arc<dyn Fn(&[u8]) + Send + Sync>;

/// VT100 callbacks implementation for handling terminal queries and mode changes
#[derive(Clone)]
pub struct TermCallbacks {
    pub feats: Arc<std::sync::Mutex<TermFeatures>>,
    /// Where to write terminal replies (CPR, DA, etc.)
    pub write_reply: WriteReplyFn,
}

impl vt100::Callbacks for TermCallbacks {
    fn unhandled_csi(
        &mut self,
        screen: &mut vt100::Screen,
        i1: Option<u8>,
        i2: Option<u8>,
        params: &[&[u16]],
        action: char,
    ) {
        // Handle DEC Private Modes: CSI ? Pm h/l
        if i1 == Some(b'?') && (action == 'h' || action == 'l') {
            let set = action == 'h';
            if let Ok(mut feats) = self.feats.lock() {
                for p in params.iter() {
                    for &m in p.iter() {
                        match m {
                            1 => feats.app_cursor_1 = set,
                            1000 => feats.mouse_1000 = set,
                            1002 => feats.mouse_1002 = set,
                            1003 => feats.mouse_1003 = set,
                            1004 => feats.focus_1004 = set,
                            1006 => feats.sgr_mouse_1006 = set,
                            2004 => feats.bracketed_paste_2004 = set,
                            _ => {}
                        }
                    }
                }
            }
            return;
        }

        // DECSCUSR, `CSI Ps SP q`: the cursor shape (an undefined `Ps` is
        // ignored); DECSTR, `CSI ! p`, restores the default shape.
        if i2.is_none()
            && ((i1 == Some(b' ') && action == 'q') || (i1 == Some(b'!') && action == 'p'))
        {
            let ps = if action == 'q' {
                params.first().and_then(|p| p.first().copied()).unwrap_or(0)
            } else {
                0
            };
            if let (Some(shape), Ok(mut feats)) = (
                crate::cursor::CursorShape::from_decscusr(ps),
                self.feats.lock(),
            ) {
                feats.cursor_shape = shape;
            }
            return;
        }

        // Device Status Report request we must answer: CSI 6 n -> reply CSI row;col R
        if i1.is_none() && i2.is_none() && action == 'n' {
            if let Some(p) = params.first() {
                if p.first() == Some(&6) {
                    // Get 1-based cursor position from vt100 screen
                    let (row0, col0) = screen.cursor_position();
                    let (row, col) = (row0 + 1, col0 + 1);
                    let reply = format!("\x1b[{};{}R", row, col);
                    (self.write_reply)(reply.as_bytes());
                }
            }
        }
    }
}

/// Simplified terminal state for pane management
///
/// This wraps a vt100 parser and provides basic terminal state tracking
/// without the snapshot functionality of ah-recorder's TerminalState.
pub struct TerminalState {
    /// vt100 parser for terminal state reconstruction (contains callbacks)
    parser: vt100::Parser<TermCallbacks>,
    /// Current terminal feature flags (shared with callbacks)
    term_features: Arc<std::sync::Mutex<TermFeatures>>,
}

impl TerminalState {
    /// Create a new TerminalState with the given dimensions
    pub fn new(rows: u16, cols: u16) -> Self {
        TerminalState::new_with_scrollback(rows, cols, 10_000)
    }

    /// Create a new TerminalState with the given dimensions and scrollback
    pub fn new_with_scrollback(rows: u16, cols: u16, scrollback: usize) -> Self {
        let term_features = Arc::new(std::sync::Mutex::new(TermFeatures::default()));
        let callbacks = TermCallbacks {
            feats: term_features.clone(),
            write_reply: Arc::new(|_| {}), // no-op initially
        };
        let parser = vt100::Parser::new_with_callbacks(rows, cols, scrollback, callbacks);

        Self {
            parser,
            term_features,
        }
    }

    /// Process PTY data through the vt100 parser
    pub fn process_data(&mut self, data: &[u8]) {
        self.parser.process(data);
    }

    /// Set callbacks with a write_reply function for PTY interaction
    pub fn set_write_reply(&mut self, write_reply: WriteReplyFn) {
        self.parser.callbacks_mut().write_reply = write_reply;
    }

    /// Get current terminal features
    pub fn term_features(&self) -> TermFeatures {
        self.term_features.lock().unwrap().clone()
    }

    /// The program's cursor in this terminal's grid: position, visibility
    /// (DECTCEM) and shape (DECSCUSR).
    pub fn pane_cursor(&self) -> crate::cursor::PaneCursor {
        let screen = self.parser.screen();
        let (row, col) = screen.cursor_position();
        crate::cursor::PaneCursor {
            row,
            col,
            visible: !screen.hide_cursor(),
            shape: self.term_features.lock().map(|f| f.cursor_shape).unwrap_or_default(),
        }
    }

    /// Resize the terminal
    pub fn resize(&mut self, cols: u16, rows: u16) {
        self.parser.screen_mut().set_size(rows, cols);
    }

    /// Get the terminal dimensions (rows, cols)
    pub fn dimensions(&self) -> (u16, u16) {
        let size = self.parser.screen().size();
        (size.0, size.1)
    }

    /// Get the underlying vt100 parser (for rendering operations)
    pub fn parser(&self) -> &vt100::Parser<TermCallbacks> {
        &self.parser
    }

    /// Get the underlying vt100 parser (mutable, for advanced operations)
    pub fn parser_mut(&mut self) -> &mut vt100::Parser<TermCallbacks> {
        &mut self.parser
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_terminal_state_basic() {
        let mut state = TerminalState::new(24, 80);

        let (rows, cols) = state.dimensions();
        assert_eq!(rows, 24);
        assert_eq!(cols, 80);

        state.process_data(b"Hello World\n");
        let screen = state.parser().screen();
        // Use row_by_global_index to get row content as a string
        let content = screen.row_by_global_index(0);
        assert!(content.contains("Hello World"));
    }

    #[test]
    fn test_terminal_state_resize() {
        let mut state = TerminalState::new(24, 80);

        state.resize(100, 40);
        let (rows, cols) = state.dimensions();
        assert_eq!(rows, 40);
        assert_eq!(cols, 100);
    }

    #[test]
    fn test_term_features() {
        let state = TerminalState::new(24, 80);
        let feats = state.term_features();
        assert!(!feats.mouse_1000);
        assert!(!feats.bracketed_paste_2004);
    }
}
