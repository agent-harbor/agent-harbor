// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The attached viewer's screen model (Live-Upgrades LU-M3).
//!
//! The viewer runs the agent's output through a terminal model of its own,
//! as tmux does for a pane. The model is what lets the viewer draw over the
//! agent's screen (the status row, the `Ctrl+^` palette) and repaint after a
//! redraw, and it is the one source of the snapshot a late viewer, or an
//! upgraded viewer, starts from: the screen's contents, cursor position and
//! input modes, as one escape stream.

use vt100::Parser;

/// A terminal model of one session's screen.
pub struct AttachScreen {
    parser: Parser,
}

impl AttachScreen {
    /// A blank screen of `rows` by `cols`, with no scrollback: the agent's
    /// screen is the one the viewer shows.
    pub fn new(rows: u16, cols: u16) -> Self {
        Self {
            parser: Parser::new(rows, cols, 0),
        }
    }

    /// Feed the agent's output (raw PTY bytes) into the model.
    pub fn feed(&mut self, bytes: &[u8]) {
        self.parser.process(bytes);
    }

    /// Resize the model to the viewer's window.
    pub fn resize(&mut self, rows: u16, cols: u16) {
        self.parser.screen_mut().set_size(rows, cols);
    }

    /// The screen's cursor position, `(row, col)`, zero-based.
    pub fn cursor(&self) -> (u16, u16) {
        self.parser.screen().cursor_position()
    }

    /// The escape stream that paints this screen on an empty terminal: the
    /// contents, the cursor and the input modes (application cursor keys,
    /// mouse protocol, a hidden cursor). Replaying it into a fresh model gives
    /// the same screen.
    pub fn snapshot(&self) -> Vec<u8> {
        self.parser.screen().state_formatted()
    }

    /// The screen's text, one string per row, without attributes: what the
    /// "upgrading" placeholder dims beneath its line.
    pub fn rows_text(&self) -> Vec<String> {
        let (_, cols) = self.parser.screen().size();
        self.parser.screen().rows(0, cols).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::AttachScreen;

    /// The snapshot of a screen, replayed into an empty model, gives the same
    /// contents and the same cursor.
    #[test]
    fn snapshot_repaints_contents_and_cursor() {
        let mut screen = AttachScreen::new(5, 20);
        screen.feed(b"hello\r\nworld");
        let mut replica = AttachScreen::new(5, 20);
        replica.feed(&screen.snapshot());
        assert_eq!(replica.cursor(), screen.cursor());
        assert_eq!(replica.cursor(), (1, 5));
        assert_eq!(
            replica.parser.screen().contents(),
            screen.parser.screen().contents()
        );
    }

    /// Input modes the agent set survive the snapshot: a late viewer must
    /// send the same keys the agent expects (application cursor keys here).
    #[test]
    fn snapshot_carries_application_cursor_mode() {
        let mut screen = AttachScreen::new(5, 20);
        screen.feed(b"\x1b[?1h");
        assert!(screen.parser.screen().application_cursor());
        let mut replica = AttachScreen::new(5, 20);
        replica.feed(&screen.snapshot());
        assert!(replica.parser.screen().application_cursor());
    }

    /// A hidden cursor stays hidden in the snapshot.
    #[test]
    fn snapshot_carries_a_hidden_cursor() {
        let mut screen = AttachScreen::new(5, 20);
        screen.feed(b"\x1b[?25l");
        let mut replica = AttachScreen::new(5, 20);
        replica.feed(&screen.snapshot());
        assert!(replica.parser.screen().hide_cursor());
    }

    /// The rows' text is the screen's, row by row, without attributes.
    #[test]
    fn rows_text_is_the_plain_screen() {
        let mut screen = AttachScreen::new(3, 20);
        screen.feed(b"\x1b[1mbold\x1b[0m\r\nplain");
        assert_eq!(screen.rows_text(), vec!["bold", "plain", ""]);
    }

    /// Resizing keeps the contents that still fit.
    #[test]
    fn resize_keeps_contents() {
        let mut screen = AttachScreen::new(5, 20);
        screen.feed(b"keep");
        screen.resize(10, 40);
        assert!(screen.parser.screen().contents().starts_with("keep"));
    }
}
