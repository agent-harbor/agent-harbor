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

/// One palette row: a command's name and its full key sequence, as the
/// in-process palette shows them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub name: String,
    pub keys: String,
}

/// The palette's rows: the in-process palette's own entries, so the two never
/// drift apart (`ah_tui::live_keys::palette_entries`), with the default keymap
/// the recorder uses. Commands without a binding are left out, as they are in
/// the in-process palette. The recorded-changes command is offered only when
/// the session takes snapshots (`snapshots`,
/// `specs/Session-Viewer-Status-Bar.md` SVSB-AREQ1); the attached viewer has
/// no inbox source, so the inbox steps are never offered.
pub fn palette_rows(snapshots: ah_tui::view_model::FsSnapshotMode) -> Vec<Row> {
    let keymap = ah_tui::settings::KeymapConfig::default();
    let available = ah_tui::live_keys::LiveCommandAvailability {
        inbox: false,
        recorded_changes: snapshots.records_changes(),
    };
    ah_tui::live_keys::palette_entries(&keymap, available)
        .into_iter()
        .filter(|entry| !entry.keys.is_empty())
        .map(|entry| Row {
            name: entry.name,
            keys: entry.keys,
        })
        .collect()
}

/// The rows the palette shows for what the user has typed: every row whose
/// name or keys contain each typed word, case-insensitively. An empty filter
/// shows every row.
pub fn filtered_rows(rows: &[Row], filter: &str) -> Vec<Row> {
    let words: Vec<String> = filter.split_whitespace().map(str::to_lowercase).collect();
    rows.iter()
        .filter(|row| {
            let haystack = format!("{} {}", row.name, row.keys).to_lowercase();
            words.iter().all(|word| haystack.contains(word))
        })
        .cloned()
        .collect()
}

/// The rows the agent's terminal gets: the window minus the status row. A
/// window too short for a status row gives the agent the whole of it.
pub fn agent_viewport(rows: u16, cols: u16) -> (u16, u16) {
    (cols, rows.saturating_sub(1).max(1))
}

/// Escape stream that claims the last row for the status row: the agent's
/// scrolling region ends above it, and the caption is drawn in reverse video,
/// followed by `notice` when the viewer has something to report (a failed
/// upgrade, `specs/Live-Upgrades.md` § Failure).
pub fn status_row(rows: u16, cols: u16, notice: Option<&str>) -> Vec<u8> {
    let scroll_bottom = rows.saturating_sub(1).max(1);
    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"\x1b7"); // save the cursor
    bytes.extend_from_slice(format!("\x1b[1;{scroll_bottom}r").as_bytes());
    bytes.extend_from_slice(format!("\x1b[{rows};1H\x1b[7m").as_bytes());
    let caption = match notice {
        Some(notice) => format!(" {STATUS_CAPTION} | {notice}"),
        None => format!(" {STATUS_CAPTION}"),
    };
    let text: String = caption.chars().take(usize::from(cols)).collect();
    bytes.extend_from_slice(text.as_bytes());
    bytes.extend(std::iter::repeat_n(
        b' ',
        usize::from(cols).saturating_sub(text.chars().count()),
    ));
    bytes.extend_from_slice(b"\x1b[0m\x1b8"); // reset attributes, restore the cursor
    bytes
}

/// Escape stream that draws the palette over the rows above the status row:
/// the filter the user has typed on the first line, then the rows it leaves.
/// Rows past the space above the status row are not drawn.
pub fn palette(rows: u16, cols: u16, filter: &str, shown: &[Row]) -> Vec<u8> {
    let width = usize::from(cols);
    let mut lines = vec![format!("  > {filter}")];
    lines.extend(shown.iter().map(|row| format!("  {}  {}", row.keys, row.name)));
    let room = usize::from(rows.saturating_sub(2));
    lines.truncate(room.max(1));
    let top = rows.saturating_sub(1 + lines.len() as u16).max(1);
    let mut bytes = b"\x1b7".to_vec();
    // Clear the whole palette area first: a narrowed list is shorter than the one
    // it replaces, and the rows it leaves must not survive under the new ones.
    let area_top = rows.saturating_sub(1 + room as u16).max(1);
    for row in area_top..rows.saturating_sub(1).max(area_top) {
        bytes.extend_from_slice(format!("\x1b[{row};1H\x1b[2K").as_bytes());
    }
    for (offset, line) in lines.iter().enumerate() {
        let padded: String = format!("{line:<width$}").chars().take(width).collect();
        bytes.extend_from_slice(
            format!("\x1b[{};1H\x1b[7m{padded}\x1b[0m", top + offset as u16).as_bytes(),
        );
    }
    bytes.extend_from_slice(b"\x1b8");
    bytes
}

/// Escape stream that repaints the agent's screen from a snapshot taken from
/// the screen model, then draws the status row again. Used when the palette or
/// the AH TUI closes, so the agent's screen comes back whole.
pub fn repaint(snapshot: &[u8], rows: u16, cols: u16, notice: Option<&str>) -> Vec<u8> {
    let mut bytes = b"\x1b[0m\x1b[2J\x1b[H".to_vec();
    bytes.extend_from_slice(snapshot);
    bytes.extend_from_slice(&status_row(rows, cols, notice));
    bytes
}

/// The placeholder's line (`specs/Live-Upgrades.md` § Restart in place, step 1).
pub fn upgrading_line(version: &str) -> String {
    format!("Upgrading the viewer to {version} — the agent keeps running")
}

/// Escape stream that draws the "upgrading" placeholder over the whole window
/// while the viewer restarts (`specs/Live-Upgrades.md` § Restart in place):
/// `agent_rows`, the text of the agent's last screen, dimmed beneath, with
/// `title` and the [`upgrading_line`] in reverse video across the middle, so
/// the pane never flashes empty. The status row is drawn as usual. The cursor
/// is hidden until the new viewer paints the agent's screen, whose snapshot
/// sets it again.
pub fn placeholder(
    agent_rows: &[String],
    rows: u16,
    cols: u16,
    title: &str,
    version: &str,
) -> Vec<u8> {
    let width = usize::from(cols);
    let mut bytes = b"\x1b[?25l\x1b[0m\x1b[2J".to_vec();
    let room = usize::from(rows.saturating_sub(1).max(1));
    for (index, line) in agent_rows.iter().take(room).enumerate() {
        let line: String = line.chars().take(width).collect();
        bytes.extend_from_slice(format!("\x1b[{};1H\x1b[2m{line}\x1b[0m", index + 1).as_bytes());
    }
    let lines = [title.to_string(), upgrading_line(version)];
    let middle = room.saturating_sub(lines.len()) / 2 + 1;
    for (offset, line) in lines.iter().enumerate() {
        let line: String = line.chars().take(width).collect();
        let pad = width.saturating_sub(line.chars().count()) / 2;
        bytes.extend_from_slice(
            format!(
                "\x1b[{};1H\x1b[2K\x1b[{}G\x1b[1;7m{line}\x1b[0m",
                middle + offset,
                pad + 1
            )
            .as_bytes(),
        );
    }
    bytes.extend_from_slice(&status_row(rows, cols, None));
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The status row is the last line, with the caption, outside the agent's
    /// scrolling region.
    #[test]
    fn status_row_draws_the_caption_on_the_last_row() {
        let bytes = String::from_utf8_lossy(&status_row(40, 120, None)).to_string();
        assert!(
            bytes.contains("\x1b[1;39r"),
            "scroll region must end above the row"
        );
        assert!(bytes.contains("\x1b[40;1H"), "the row is the last one");
        assert!(bytes.contains(STATUS_CAPTION));
    }

    /// A notice follows the caption on the status row, cut at the window's
    /// width.
    #[test]
    fn status_row_carries_a_notice_after_the_caption() {
        let bytes =
            String::from_utf8_lossy(&status_row(40, 120, Some("upgrade failed"))).to_string();
        assert!(bytes.contains(&format!(" {STATUS_CAPTION} | upgrade failed")));
        let narrow =
            String::from_utf8_lossy(&status_row(40, 20, Some("upgrade failed"))).to_string();
        assert!(!narrow.contains("upgrade failed"), "{narrow:?}");
    }

    /// The placeholder dims the agent's last screen, names the session and the
    /// version on top of it, and keeps the status row.
    #[test]
    fn placeholder_draws_the_line_over_the_dimmed_screen() {
        let agent = vec!["agent row one".to_string(), "agent row two".to_string()];
        let bytes = String::from_utf8_lossy(&placeholder(&agent, 40, 120, "session abc", "0.7.1"))
            .to_string();
        assert!(bytes.contains("\x1b[1;1H\x1b[2magent row one"), "{bytes:?}");
        assert!(bytes.contains("\x1b[2;1H\x1b[2magent row two"), "{bytes:?}");
        assert!(bytes.contains("session abc"));
        assert!(bytes.contains(&upgrading_line("0.7.1")));
        assert!(upgrading_line("0.7.1").starts_with("Upgrading the viewer to 0.7.1"));
        let line_at = bytes.find(&upgrading_line("0.7.1")).expect("line");
        let dimmed_at = bytes.find("agent row two").expect("dimmed row");
        assert!(
            dimmed_at < line_at,
            "the line is drawn over the dimmed screen"
        );
        assert!(bytes.contains(STATUS_CAPTION));
    }

    /// The placeholder fits any window: it draws no agent row onto the status
    /// row, and a one-row window still gets its line.
    #[test]
    fn placeholder_fits_small_windows() {
        let agent: Vec<String> = (0..10).map(|row| format!("row {row}")).collect();
        let bytes = String::from_utf8_lossy(&placeholder(&agent, 4, 30, "t", "v")).to_string();
        assert!(
            bytes.contains("row 2") && !bytes.contains("row 3"),
            "{bytes:?}"
        );
        let tiny = String::from_utf8_lossy(&placeholder(&agent, 1, 10, "t", "v")).to_string();
        assert!(tiny.contains("Upgrading"), "{tiny:?}");
    }

    /// The palette names the AH TUI switch and the close command.
    #[test]
    fn palette_lists_the_rows_it_is_given() {
        let rows = palette_rows(ah_tui::view_model::FsSnapshotMode::Enabled);
        let bytes = String::from_utf8_lossy(&palette(40, 120, "", &rows)).to_string();
        assert!(bytes.contains("Switch between native and Agent Activity UI"));
        assert!(bytes.contains("Close session, return to dashboard"));
    }

    /// SVSB-AREQ1: a session that takes no snapshots is not offered the
    /// recorded-changes command in the attached viewer's palette; one that
    /// takes them is, and every other row is the same in both.
    #[test]
    fn palette_rows_offer_recorded_changes_only_with_snapshots() {
        use ah_tui::view_model::FsSnapshotMode;
        let name = ah_tui::settings::KeyboardOperation::ShowRecordedChanges
            .english_description()
            .to_string();
        let with = palette_rows(FsSnapshotMode::Enabled);
        let without = palette_rows(FsSnapshotMode::Disabled);
        assert!(with.iter().any(|row| row.name == name), "{with:?}");
        assert!(!without.iter().any(|row| row.name == name), "{without:?}");
        let others: Vec<_> = with.iter().filter(|row| row.name != name).cloned().collect();
        assert_eq!(without, others);
        let shown = String::from_utf8_lossy(&palette(40, 120, "", &without)).to_string();
        assert!(!shown.contains(&name), "{shown:?}");
    }

    /// A repaint clears, paints the snapshot, then draws the status row.
    #[test]
    fn repaint_clears_then_paints_then_draws_the_status_row() {
        let bytes = repaint(b"SNAP", 40, 120, None);
        assert!(bytes.starts_with(b"\x1b[0m\x1b[2J\x1b[H"));
        let snap_at = bytes.windows(4).position(|w| w == b"SNAP").expect("snapshot");
        let row_at = bytes
            .windows(STATUS_CAPTION.len())
            .position(|w| w == STATUS_CAPTION.as_bytes())
            .expect("status row");
        assert!(snap_at < row_at);
    }

    /// The filter keeps the rows whose name or keys contain every typed word,
    /// case-insensitively; an empty filter keeps them all.
    #[test]
    fn filter_narrows_by_name_or_keys() {
        let rows = vec![
            Row {
                name: "Close session".into(),
                keys: "Ctrl+^ F10".into(),
            },
            Row {
                name: "Switch to AH TUI".into(),
                keys: "Ctrl+^ F4".into(),
            },
        ];
        assert_eq!(filtered_rows(&rows, "").len(), 2);
        assert_eq!(filtered_rows(&rows, "clos")[0].name, "Close session");
        assert_eq!(filtered_rows(&rows, "F4")[0].name, "Switch to AH TUI");
        assert!(filtered_rows(&rows, "zzz").is_empty());
    }

    /// A redraw clears the palette's rows before drawing, so a narrowed list
    /// does not leave the rows it dropped on the screen.
    #[test]
    fn palette_clears_its_area_before_drawing() {
        let rows = palette_rows(ah_tui::view_model::FsSnapshotMode::Enabled);
        let bytes = String::from_utf8_lossy(&palette(40, 120, "clos", &rows[..1])).to_string();
        assert!(
            bytes.contains("\x1b[2K"),
            "the palette area must be cleared"
        );
        let clear_at = bytes.find("\x1b[2K").expect("clear");
        let draw_at = bytes.find("> clos").expect("filter line");
        assert!(clear_at < draw_at, "clearing must come before drawing");
    }

    /// The agent gets every row but the status row, and never zero rows.
    #[test]
    fn agent_viewport_leaves_the_status_row() {
        assert_eq!(agent_viewport(40, 120), (120, 39));
        assert_eq!(agent_viewport(1, 80), (80, 1));
    }
}
