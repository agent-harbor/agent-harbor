// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The attached viewer's chrome (Live-Upgrades LU-M3): the status row, the
//! `Ctrl+^` palette and the screen repaint that follows the AH TUI.
//!
//! The viewer owns the terminal's last row, outside the agent's scrolling
//! region, so the agent's output never overwrites the row. The palette draws
//! over the agent's rows, and closing it repaints the agent's screen from the
//! screen model (`crate::attach_screen`).

/// The text the status row shows; the same caption as the in-process viewer's.
pub const STATUS_CAPTION: &str = "Ctrl+^ to execute AH commands";

/// The palette's entries, drawn in order above the status row.
pub const PALETTE_LINES: &[&str] = &[
    " F4   Switch to AH TUI ",
    " F10  Close session ",
    " Esc  Cancel ",
];

/// The rows the agent's terminal gets: the window minus the status row. A
/// window too short for a status row gives the agent the whole of it.
pub fn agent_viewport(rows: u16, cols: u16) -> (u16, u16) {
    (cols, rows.saturating_sub(1).max(1))
}

/// Escape stream that claims the last row for the status row: the agent's
/// scrolling region ends above it, and the caption is drawn in reverse video.
pub fn status_row(rows: u16, cols: u16) -> Vec<u8> {
    let scroll_bottom = rows.saturating_sub(1).max(1);
    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"\x1b7"); // save the cursor
    bytes.extend_from_slice(format!("\x1b[1;{scroll_bottom}r").as_bytes());
    bytes.extend_from_slice(format!("\x1b[{rows};1H\x1b[7m").as_bytes());
    let text: String = format!(" {STATUS_CAPTION}").chars().take(usize::from(cols)).collect();
    bytes.extend_from_slice(text.as_bytes());
    bytes.extend(std::iter::repeat_n(
        b' ',
        usize::from(cols).saturating_sub(text.chars().count()),
    ));
    bytes.extend_from_slice(b"\x1b[0m\x1b8"); // reset attributes, restore the cursor
    bytes
}

/// Escape stream that draws the palette over the rows above the status row.
pub fn palette(rows: u16, cols: u16) -> Vec<u8> {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"\x1b7");
    for (offset, line) in PALETTE_LINES.iter().enumerate() {
        let row = rows.saturating_sub(1 + PALETTE_LINES.len() as u16) + offset as u16;
        let padded: String = format!("{line:<width$}", width = usize::from(cols))
            .chars()
            .take(usize::from(cols))
            .collect();
        bytes.extend_from_slice(format!("\x1b[{};1H\x1b[7m{padded}\x1b[0m", row.max(1)).as_bytes());
    }
    bytes.extend_from_slice(b"\x1b8");
    bytes
}

/// Escape stream that repaints the agent's screen from a snapshot taken from
/// the screen model, then draws the status row again. Used when the palette or
/// the AH TUI closes, so the agent's screen comes back whole.
pub fn repaint(snapshot: &[u8], rows: u16, cols: u16) -> Vec<u8> {
    let mut bytes = b"\x1b[0m\x1b[2J\x1b[H".to_vec();
    bytes.extend_from_slice(snapshot);
    bytes.extend_from_slice(&status_row(rows, cols));
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The status row is the last line, with the caption, outside the agent's
    /// scrolling region.
    #[test]
    fn status_row_draws_the_caption_on_the_last_row() {
        let bytes = String::from_utf8_lossy(&status_row(40, 120)).to_string();
        assert!(
            bytes.contains("\x1b[1;39r"),
            "scroll region must end above the row"
        );
        assert!(bytes.contains("\x1b[40;1H"), "the row is the last one");
        assert!(bytes.contains(STATUS_CAPTION));
    }

    /// The palette names the AH TUI switch and the close command.
    #[test]
    fn palette_lists_the_tui_switch_and_close() {
        let bytes = String::from_utf8_lossy(&palette(40, 120)).to_string();
        assert!(bytes.contains("Switch to AH TUI"));
        assert!(bytes.contains("Close session"));
    }

    /// A repaint clears, paints the snapshot, then draws the status row.
    #[test]
    fn repaint_clears_then_paints_then_draws_the_status_row() {
        let bytes = repaint(b"SNAP", 40, 120);
        assert!(bytes.starts_with(b"\x1b[0m\x1b[2J\x1b[H"));
        let snap_at = bytes.windows(4).position(|w| w == b"SNAP").expect("snapshot");
        let row_at = bytes
            .windows(STATUS_CAPTION.len())
            .position(|w| w == STATUS_CAPTION.as_bytes())
            .expect("status row");
        assert!(snap_at < row_at);
    }

    /// The agent gets every row but the status row, and never zero rows.
    #[test]
    fn agent_viewport_leaves_the_status_row() {
        assert_eq!(agent_viewport(40, 120), (120, 39));
        assert_eq!(agent_viewport(1, 80), (80, 1));
    }
}
