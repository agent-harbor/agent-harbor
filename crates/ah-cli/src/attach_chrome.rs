// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The attached viewer's chrome (Live-Upgrades LU-M3): the status row, the
//! `Ctrl+^` palette, the version popup and the screen repaint that follows
//! the AH TUI.
//!
//! The viewer owns the terminal's last row, outside the agent's scrolling
//! region, so the agent's output never overwrites the row. The palette and
//! the version popup draw over the agent's rows, and closing them repaints
//! the agent's screen from the screen model (`crate::attach_screen`).

/// The text the status row shows; the same caption as the in-process viewer's
/// in its plain form (`specs/ah-agent-record.md` §6.0.5 LRK-AREQ2).
pub const STATUS_CAPTION: &str = "Ctrl+6 to execute AH commands";

/// One palette row: a command's name and its full key sequence, as the
/// in-process palette shows them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub name: String,
    pub keys: String,
}

/// The palette's rows: the in-process palette's own entries, so the two never
/// drift apart (`ah_tui::live_keys::attach_palette_entries`, the shared
/// `palette_entries` with the switch named by this viewer's own follower,
/// `Ctrl+6 t`, which the key scanner reads, rather than the live recorder's
/// `Tab`), with the default keymap the recorder uses. Commands without a
/// binding are left out, as they are in
/// the in-process palette. The recorded-changes command is offered only when
/// the session takes snapshots (`snapshots`,
/// `specs/Session-Viewer-Status-Bar.md` SVSB-AREQ1); the attached viewer has
/// no inbox source, so the inbox steps are never offered.
pub fn palette_rows(snapshots: ah_tui::view_model::FsSnapshotMode) -> Vec<Row> {
    let keymap = ah_tui::settings::KeymapConfig::default();
    let available = ah_tui::live_keys::LiveCommandAvailability {
        inbox: false,
        recorded_changes: snapshots.records_changes(),
        // The attached viewer draws no status-row popup (it has no ratatui
        // frame), so it does not offer the account popup.
        account_popup: false,
        // Nor New conversation: the attached viewer runs no such command
        // (its leader reads only the keys of `LEADER_COMMANDS`), and it is
        // offered only where it can act
        // (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ18).
        new_conversation: false,
    };
    ah_tui::live_keys::attach_palette_entries(
        &keymap,
        available,
        ah_tui::live_keys::LeaderForm::Plain,
    )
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

/// Escape stream that draws the version popup
/// (`specs/Session-Viewer-Status-Bar.md` § The version popup in the attach
/// viewer) over a `rows` by `cols` window: the shared status-row popup
/// (`popup`, with the version popup's content from `versions` and the default
/// theme) drawn into an off-screen ratatui buffer the size of the window,
/// then the popup's rectangle of that buffer written row by row, each row
/// positioned with `CUP`, each cell's colors and modifiers as SGR, the
/// attributes reset at the end. The frame, title, padding, size, scroll
/// markers and colors are the shared popup's; nothing outside the rectangle
/// is written, and the cursor is restored to where the agent left it.
///
/// The attach row draws no item the popup belongs to, so it is anchored at
/// the status row's right end: its right edge at the window's right edge and
/// its bottom border on the row above the status row. The attach viewer has
/// no usage source, so its `Model` row reads `unknown`. `popup` keeps the
/// layout drawn, which its keys and clicks act on.
pub fn version_popup(
    popup: &mut ah_tui::view::status_popup::StatusPopup,
    versions: &ah_tui::view_model::version_popup::VersionPopupModel,
    rows: u16,
    cols: u16,
) -> Vec<u8> {
    let Some((buffer, rect)) = version_popup_buffer(popup, versions, rows, cols) else {
        return Vec::new();
    };
    let mut bytes = b"\x1b7".to_vec(); // save the cursor
    bytes.extend_from_slice(&cells_as_escapes(&buffer, rect));
    bytes.extend_from_slice(b"\x1b8"); // restore it
    bytes
}

/// The off-screen frame [`version_popup`] writes from: the whole window's
/// buffer with the popup drawn, and the popup's rectangle in it. `None` only
/// if ratatui's in-memory backend fails, which it does not.
pub fn version_popup_buffer(
    popup: &mut ah_tui::view::status_popup::StatusPopup,
    versions: &ah_tui::view_model::version_popup::VersionPopupModel,
    rows: u16,
    cols: u16,
) -> Option<(ratatui::buffer::Buffer, ratatui::layout::Rect)> {
    let theme = ah_tui::theme::Theme::default();
    let usage = ah_tui::view_model::context_breakdown::SessionUsage::default();
    // ratatui hands out a `Frame` only through a `Terminal`; its in-memory
    // backend is the off-screen buffer (nothing is drawn to a terminal).
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(cols, rows))
        .inspect_err(|error| tracing::warn!(%error, "attach: no off-screen frame"))
        .ok()?;
    let mut rect = ratatui::layout::Rect::default();
    let drawn = terminal.draw(|frame| {
        let content = ah_tui::view::version_popup::version_popup_content(
            versions,
            &usage,
            frame.area().width,
            &theme,
        );
        rect = popup.render(frame, frame.area(), None, &content, &theme).rect;
    });
    if let Err(error) = drawn {
        tracing::warn!(%error, "attach: could not draw the version popup");
        return None;
    }
    Some((terminal.backend().buffer().clone(), rect))
}

/// The cells of `buffer` inside `rect` as an escape stream: each row
/// positioned with `CUP`, each cell's colors and modifiers as SGR, the
/// attributes reset at the end. The cells a wide symbol covers after its
/// first are skipped, as ratatui's own diff skips them, so the terminal's
/// wide character is not overwritten.
fn cells_as_escapes(buffer: &ratatui::buffer::Buffer, rect: ratatui::layout::Rect) -> Vec<u8> {
    use ratatui::backend::Backend as _;
    use unicode_width::UnicodeWidthStr as _;
    let rect = rect.intersection(buffer.area);
    let mut cells = Vec::with_capacity(usize::from(rect.width) * usize::from(rect.height));
    for y in rect.top()..rect.bottom() {
        let mut skip = 0usize;
        for x in rect.left()..rect.right() {
            if skip > 0 {
                skip -= 1;
                continue;
            }
            let cell = &buffer[(x, y)];
            skip = cell.symbol().width().saturating_sub(1);
            cells.push((x, y, cell));
        }
    }
    let mut bytes = Vec::new();
    // Writing into a `Vec` cannot fail.
    if let Err(error) = ratatui::backend::CrosstermBackend::new(&mut bytes).draw(cells.into_iter())
    {
        tracing::warn!(%error, "attach: could not encode the version popup");
    }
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

/// The placeholder's line while the runner replaces the agent
/// (`specs/Live-Upgrades.md` § Stop and resume, step 2): `Upgrading <agent>
/// <from> → <to> — the conversation resumes`. A version the runner did not
/// know (`?`, or empty) is left out rather than shown as a question mark. The
/// frame does not name the agent, so the viewer says "the agent".
pub fn replacing_line(from: &str, to: &str) -> String {
    let known = |version: &str| !version.is_empty() && version != "?";
    let versions = match (known(from), known(to)) {
        (true, true) => format!(" {from} \u{2192} {to}"),
        (true, false) => format!(" {from}"),
        (false, true) => format!(" to {to}"),
        (false, false) => String::new(),
    };
    format!("Upgrading the agent{versions} \u{2014} the conversation resumes")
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
    placeholder_with_line(agent_rows, rows, cols, title, &upgrading_line(version))
}

/// [`placeholder`] with the line to show: the viewer's own upgrade says
/// [`upgrading_line`], the agent's says [`replacing_line`].
pub fn placeholder_with_line(
    agent_rows: &[String],
    rows: u16,
    cols: u16,
    title: &str,
    line: &str,
) -> Vec<u8> {
    let width = usize::from(cols);
    let mut bytes = b"\x1b[?25l\x1b[0m\x1b[2J".to_vec();
    let room = usize::from(rows.saturating_sub(1).max(1));
    for (index, row) in agent_rows.iter().take(room).enumerate() {
        let row: String = row.chars().take(width).collect();
        bytes.extend_from_slice(format!("\x1b[{};1H\x1b[2m{row}\x1b[0m", index + 1).as_bytes());
    }
    let lines = [title.to_string(), line.to_string()];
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

    /// The agent's placeholder names the versions the runner knows and leaves
    /// out the ones it does not, and is drawn like the viewer's own.
    #[test]
    fn replacing_line_names_the_known_versions() {
        assert_eq!(
            replacing_line("2.1.312", "2.1.320"),
            "Upgrading the agent 2.1.312 \u{2192} 2.1.320 \u{2014} the conversation resumes"
        );
        assert_eq!(
            replacing_line("2.1.312", "?"),
            "Upgrading the agent 2.1.312 \u{2014} the conversation resumes"
        );
        assert_eq!(
            replacing_line("", "2.1.320"),
            "Upgrading the agent to 2.1.320 \u{2014} the conversation resumes"
        );
        assert_eq!(
            replacing_line("?", "?"),
            "Upgrading the agent \u{2014} the conversation resumes"
        );
        let agent = vec!["agent row".to_string()];
        let bytes = String::from_utf8_lossy(&placeholder_with_line(
            &agent,
            40,
            120,
            "session abc",
            &replacing_line("1", "2"),
        ))
        .to_string();
        assert!(bytes.contains("\x1b[1;1H\x1b[2magent row"), "{bytes:?}");
        assert!(
            bytes.contains("Upgrading the agent 1 \u{2192} 2"),
            "{bytes:?}"
        );
        assert!(bytes.contains(STATUS_CAPTION));
    }

    /// The palette names the AH TUI switch and the close command.
    #[test]
    fn palette_lists_the_rows_it_is_given() {
        let rows = palette_rows(ah_tui::view_model::FsSnapshotMode::Enabled);
        let bytes = String::from_utf8_lossy(&palette(40, 120, "", &rows)).to_string();
        // The switch's name is its operation's description, the same one the
        // in-process palette shows.
        let switch =
            ah_tui::settings::KeyboardOperation::ToggleAgentActivityUi.english_description();
        assert!(bytes.contains(&switch), "{bytes:?}");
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

    /// The switch row names the keys this viewer switches on, leader `t`
    /// (`specs/TUI-Keyboard-Shortcuts.md`: attach reads `t` or `F4`), not the
    /// live recorder's `Ctrl+6 Tab`, and lists no workspace tool.
    #[test]
    fn palette_rows_name_the_attach_switch_follower() {
        use ah_tui::view_model::FsSnapshotMode;
        let name = ah_tui::settings::KeyboardOperation::ToggleAgentActivityUi
            .english_description()
            .to_string();
        let rows = palette_rows(FsSnapshotMode::Enabled);
        let switch = rows.iter().find(|row| row.name == name).expect("the switch is listed");
        assert_eq!(switch.keys, "Ctrl+6 t", "{rows:?}");
        assert!(
            !rows.iter().any(|row| row.keys.ends_with(" Tab")),
            "{rows:?}"
        );
        assert!(
            !rows.iter().any(|row| row.name.starts_with("Open another")),
            "attach opens no workspace tool: {rows:?}"
        );
        let shown = String::from_utf8_lossy(&palette(40, 120, "", &rows)).to_string();
        assert!(shown.contains("Ctrl+6 t"), "{shown:?}");
        // SVSB-AREQ18: no New conversation, which the attached viewer cannot run.
        let new = ah_tui::settings::KeyboardOperation::NewConversation.english_description();
        assert!(!rows.iter().any(|row| row.name == new), "{rows:?}");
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
                keys: "Ctrl+6 F10".into(),
            },
            Row {
                name: "Switch to AH TUI".into(),
                keys: "Ctrl+6 t".into(),
            },
        ];
        assert_eq!(filtered_rows(&rows, "").len(), 2);
        assert_eq!(filtered_rows(&rows, "clos")[0].name, "Close session");
        assert_eq!(filtered_rows(&rows, "F10")[0].name, "Close session");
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

    /// The vt100 color a ratatui color is written as: crossterm's SGR for it
    /// (`ratatui::backend::CrosstermBackend`), read back by the screen model.
    fn vt_color(color: ratatui::style::Color) -> vt100::Color {
        use ratatui::style::Color;
        match color {
            Color::Reset => vt100::Color::Default,
            Color::Rgb(r, g, b) => vt100::Color::Rgb(r, g, b),
            Color::Indexed(index) => vt100::Color::Idx(index),
            Color::Black => vt100::Color::Idx(0),
            Color::Red => vt100::Color::Idx(1),
            Color::Green => vt100::Color::Idx(2),
            Color::Yellow => vt100::Color::Idx(3),
            Color::Blue => vt100::Color::Idx(4),
            Color::Magenta => vt100::Color::Idx(5),
            Color::Cyan => vt100::Color::Idx(6),
            Color::Gray => vt100::Color::Idx(7),
            Color::DarkGray => vt100::Color::Idx(8),
            Color::LightRed => vt100::Color::Idx(9),
            Color::LightGreen => vt100::Color::Idx(10),
            Color::LightYellow => vt100::Color::Idx(11),
            Color::LightBlue => vt100::Color::Idx(12),
            Color::LightMagenta => vt100::Color::Idx(13),
            Color::LightCyan => vt100::Color::Idx(14),
            Color::White => vt100::Color::Idx(15),
        }
    }

    /// The version popup's sources for a session whose record names
    /// `claude` `9.8.7-fixture`, a version no default produces.
    fn fixture_versions() -> ah_tui::view_model::version_popup::VersionPopupModel {
        ah_tui::view_model::version_popup::VersionPopupModel::new(
            crate::session_attach_terminal::attach_version_sources(
                &crate::session_attach_terminal::AttachAgentRecord::Recorded {
                    software: ah_domain_types::AgentSoftware::Claude,
                    version: "9.8.7-fixture".to_string(),
                },
            ),
        )
    }

    /// § The version popup in the attach viewer, "Drawing" and "Placement":
    /// the escape stream writes exactly the cells the shared `StatusPopup`
    /// draws with the version popup's content at the same size on
    /// `TestBackend` (symbol, colors and modifiers of every cell of its
    /// rectangle), at the status row's right end, and nothing outside it.
    /// At 120x40 the whole content shows, its bottom border on row 39 of 40;
    /// on a 50x10 window the 9 content rows do not fit in the 9 rows above
    /// the status row, so the content scrolls and the bottom border carries
    /// the `↓` marker. (At 50x12 the attach content fits exactly.)
    #[test]
    fn the_version_popup_writes_the_shared_popups_cells_and_nothing_else() {
        use ah_tui::view::status_popup::{MORE_BELOW_MARKER, render_status_popup};
        for (cols, rows, scrolls) in [(120u16, 40u16, false), (50, 10, true)] {
            let versions = fixture_versions();
            // The reference: the shared popup as every ratatui view draws it.
            let mut reference_popup = ah_tui::view::version_popup::version_popup();
            let mut terminal =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(cols, rows))
                    .expect("terminal");
            terminal
                .draw(|frame| {
                    render_status_popup(
                        frame,
                        &mut reference_popup,
                        None,
                        &ah_tui::view_model::context_breakdown::SessionUsage::default(),
                        &mut ah_tui::status_widgets::StatusWidgetHost::default(),
                        ah_tui::view::status_popup::PopupModels {
                            versions: Some(&versions),
                            ..Default::default()
                        },
                        &ah_tui::theme::Theme::default(),
                    );
                })
                .expect("draw");
            let reference = terminal.backend().buffer().clone();
            let layout = reference_popup.layout().expect("drawn");
            let rect = layout.rect;
            let title: String =
                (rect.x + 1..rect.x + 11).map(|x| reference[(x, rect.y)].symbol()).collect();
            assert_eq!(title, " Versions ", "{cols}x{rows}");
            assert_eq!(
                rect.x + rect.width,
                cols,
                "{cols}x{rows}: right edge at the window's"
            );
            assert_eq!(
                rect.y + rect.height,
                rows - 1,
                "{cols}x{rows}: bottom border on the row above the status row"
            );
            let marker = reference[(rect.x + rect.width - 2, rect.y + rect.height - 1)].symbol();
            assert_eq!(
                marker == MORE_BELOW_MARKER,
                scrolls,
                "{cols}x{rows}: {layout:?}"
            );

            let mut popup = ah_tui::view::version_popup::version_popup();
            let bytes = version_popup(&mut popup, &versions, rows, cols);
            assert_eq!(popup.layout().map(|l| l.rect), Some(rect));
            let mut screen = vt100::Parser::new(rows, cols, 0);
            screen.process(&bytes);
            let screen = screen.screen();
            for y in 0..rows {
                for x in 0..cols {
                    let cell = screen.cell(y, x).expect("cell");
                    if !rect.contains((x, y).into()) {
                        assert!(
                            !cell.has_contents()
                                && cell.bgcolor() == vt100::Color::Default
                                && cell.fgcolor() == vt100::Color::Default,
                            "{cols}x{rows}: ({x},{y}) outside the popup was written: {cell:?}"
                        );
                        continue;
                    }
                    let want = &reference[(x, y)];
                    let got = if cell.has_contents() {
                        cell.contents()
                    } else {
                        " "
                    };
                    assert_eq!(got, want.symbol(), "{cols}x{rows}: symbol at ({x},{y})");
                    assert_eq!(
                        (cell.fgcolor(), cell.bgcolor()),
                        (vt_color(want.fg), vt_color(want.bg)),
                        "{cols}x{rows}: colors at ({x},{y})"
                    );
                    use ratatui::style::Modifier;
                    assert_eq!(
                        (
                            cell.bold(),
                            cell.dim(),
                            cell.italic(),
                            cell.underline(),
                            cell.inverse()
                        ),
                        (
                            want.modifier.contains(Modifier::BOLD),
                            want.modifier.contains(Modifier::DIM),
                            want.modifier.contains(Modifier::ITALIC),
                            want.modifier.contains(Modifier::UNDERLINED),
                            want.modifier.contains(Modifier::REVERSED)
                        ),
                        "{cols}x{rows}: modifiers at ({x},{y})"
                    );
                }
            }
            // The rows that name the session's agent, as the record does.
            let text: Vec<String> = (rect.y..rect.y + rect.height)
                .map(|y| screen.contents_between(y, rect.x, y, rect.x + rect.width))
                .collect();
            if !scrolls {
                assert!(
                    text.iter()
                        .any(|row| row.contains("Claude Code") && row.contains("9.8.7-fixture")),
                    "{text:#?}"
                );
            }
            // Each row is positioned on its own, and the attributes and the
            // cursor are restored at the end.
            let stream = String::from_utf8_lossy(&bytes);
            assert!(stream.starts_with("\x1b7"), "{stream:?}");
            assert!(stream.ends_with("\x1b[0m\x1b8"), "{stream:?}");
            for y in rect.y..rect.y + rect.height {
                let cup = format!("\x1b[{};{}H", y + 1, rect.x + 1);
                assert!(stream.contains(&cup), "{cols}x{rows}: no {cup:?}");
            }
        }
    }

    /// The popup keeps the layout it was drawn with, so its keys and clicks
    /// act on what the window shows: `Down` scrolls the 50x10 popup, a click
    /// outside closes it.
    #[test]
    fn the_drawn_popup_takes_its_keys_and_clicks() {
        use ah_tui::view::status_popup::{PopupClickOutcome, PopupKeyOutcome};
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let versions = fixture_versions();
        let mut popup = ah_tui::view::version_popup::version_popup();
        version_popup(&mut popup, &versions, 10, 50);
        assert_eq!(popup.scroll(), 0);
        assert_eq!(
            popup.handle_key(&KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)),
            PopupKeyOutcome::Taken
        );
        assert_eq!(popup.scroll(), 1);
        let bytes =
            String::from_utf8_lossy(&version_popup(&mut popup, &versions, 10, 50)).to_string();
        assert!(bytes.contains(ah_tui::view::status_popup::MORE_ABOVE_MARKER));
        let rect = popup.layout().expect("drawn").rect;
        assert_eq!(popup.handle_click(rect.x, rect.y), PopupClickOutcome::Taken);
        // The popup fills the 50 columns above the status row: the status row
        // is outside it.
        assert_eq!(rect, ratatui::layout::Rect::new(0, 0, 50, 9));
        assert_eq!(popup.handle_click(0, 9), PopupClickOutcome::Close);
    }

    /// The agent gets every row but the status row, and never zero rows.
    #[test]
    fn agent_viewport_leaves_the_status_row() {
        assert_eq!(agent_viewport(40, 120), (120, 39));
        assert_eq!(agent_viewport(1, 80), (80, 1));
    }
}
