// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! X7c — TUI on-screen plugin surface (EXPERIMENTAL Plugin Framework).
//!
//! Drives `ah-tui`'s real Analytics screen through the ratatui `TestBackend`
//! buffer harness and asserts that, behind `experimental.plugins`:
//!
//! * the plugin **panel container** (`LivePluginPanels` / `PanelContainer`) is
//!   composited into its host-allocated `Rect` — the container-owned tab strip
//!   names the open contribution and the focused panel's ANSI frame is VT-parsed
//!   into real cells (a repo-stats-style panel frame), and
//! * a **slot** contribution renders in its host-managed inline status-bar
//!   location, clamped + sanitized.
//!
//! With the flag off (no plugin surface attached — the default product) the same
//! Analytics screen renders exactly as today: none of the plugin panel / slot
//! content appears and the standard metric sections are unchanged.

use ah_analytics::{AnalyticsStore, SnapshotFootprintInput};
use ah_plugin_protocol::container::Scope;
use ah_plugin_protocol::messages::{BoxSize, SlotFrameParams};
use ah_plugin_protocol::slot::place_slot;
use ah_tui::theme::Theme;
use ah_tui::view::analytics_view::render_analytics_screen;
use ah_tui::view::plugin_panel::{AnalyticsPluginSurface, LivePluginPanels};
use ah_tui::view_model::analytics_model::AnalyticsViewModel;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Modifier;

const WIDTH: u16 = 80;
const HEIGHT: u16 = 40;

/// The repo-stats-style `panel/tui/frame` the plugin streams for its panel
/// (CRLF-separated so each row resets to column 0 under the VT parser).
const REPO_STATS_ANSI: &str = "\u{1b}[1mRepository Stats\u{1b}[0m\r\nproviders: forge, ci\r\nmerged commits: 12  merged PRs: 4";

/// The panel contribution id (matches `ah_plugin_protocol::repo_stats`).
const PANEL_ID: &str = "repo-stats:repo-overview";

/// The host-managed status-bar slot content (a task-badge-style summary).
const SLOT_TUI: &str = "repo-stats: 3 PRs CI ok";

/// Build a global-scope Analytics ViewModel (no session/project deep-link).
fn base_view_model() -> AnalyticsViewModel {
    AnalyticsViewModel::from_rollup(
        &AnalyticsStore::new(),
        None,
        None,
        SnapshotFootprintInput::default(),
    )
}

/// Build the experimental plugin surface: a live panel container with the
/// repo-stats panel open + a streamed frame, plus a host-placed status-bar slot.
fn plugin_surface() -> AnalyticsPluginSurface {
    // The placeholder area is irrelevant: the Analytics screen `place()`s the
    // container into its real host-allocated Rect at render time.
    let mut panels = LivePluginPanels::new(Rect::new(0, 0, 1, 1), Scope::Global, "24h", "dark");
    panels.open(PANEL_ID);
    panels.set_frame(PANEL_ID, REPO_STATS_ANSI.as_bytes().to_vec());

    let placed = place_slot(&SlotFrameParams {
        contribution_id: "repo-stats:badge".to_string(),
        location: "status-bar".to_string(),
        web: None,
        tui: Some(SLOT_TUI.to_string()),
        box_size: BoxSize::new(24, 1),
        extra: Default::default(),
    })
    .expect("status-bar is a known slot location");

    AnalyticsPluginSurface::new(panels).with_status_slot(placed)
}

fn render(vm: &mut AnalyticsViewModel) -> Buffer {
    let mut terminal = Terminal::new(TestBackend::new(WIDTH, HEIGHT)).expect("terminal");
    let area = Rect::new(0, 0, WIDTH, HEIGHT);
    terminal
        .draw(|f| render_analytics_screen(f, vm, area, &Theme::default()))
        .expect("render");
    terminal.backend().buffer().clone()
}

/// The full row text at `y`, trailing spaces trimmed.
fn row_text(buf: &Buffer, y: u16) -> String {
    (0..WIDTH)
        .map(|x| buf[(x, y)].symbol().to_string())
        .collect::<String>()
        .trim_end()
        .to_string()
}

/// Locate the first `(x, y)` cell at which `needle` begins in the buffer.
fn find_cell(buf: &Buffer, needle: &str) -> Option<(u16, u16)> {
    for y in 0..HEIGHT {
        let line = row_text(buf, y);
        if let Some(byte_idx) = line.find(needle) {
            // `find` returns a byte index; for our ASCII assertions it equals the
            // column of the first char.
            let col = line[..byte_idx].chars().count() as u16;
            return Some((col, y));
        }
    }
    None
}

fn contains(buf: &Buffer, needle: &str) -> bool {
    (0..HEIGHT).any(|y| row_text(buf, y).contains(needle))
}

#[test]
fn test_tui_analytics_renders_plugin_panel_and_slot() {
    // ---- Flag ON: attach the experimental plugin surface ----------------------
    let mut vm_on = base_view_model();
    vm_on.attach_plugin_surface(plugin_surface());
    assert!(vm_on.plugins_enabled());
    let on = render(&mut vm_on);

    // The Analytics chrome is still present (the screen is not replaced).
    assert!(contains(&on, "Analytics"), "analytics title still drawn");
    assert!(
        contains(&on, "Tokens"),
        "standard metric sections still drawn"
    );

    // The container-owned tab strip names the open panel contribution.
    assert!(
        contains(&on, PANEL_ID),
        "plugin panel tab strip names the contribution; got:\n{}",
        buffer_dump(&on)
    );

    // The focused panel's ANSI frame VT-parsed into real cells (repo-stats).
    assert!(
        contains(&on, "Repository Stats"),
        "VT-parsed panel title composited into cells"
    );
    assert!(
        contains(&on, "providers: forge, ci"),
        "VT-parsed panel row 2 composited into cells"
    );
    assert!(
        contains(&on, "merged commits: 12  merged PRs: 4"),
        "VT-parsed panel row 3 composited into cells"
    );

    // The panel title carries the frame's BOLD attribute (SGR 1) — proving the
    // cells came through the VT parser, not a plain string blit.
    let (tx, ty) = find_cell(&on, "Repository Stats").expect("title composited");
    assert!(
        on[(tx, ty)].modifier.contains(Modifier::BOLD),
        "composited panel title is bold (from the ANSI SGR 1 frame)"
    );
    // The non-bold body row is not bold.
    let (px, py) = find_cell(&on, "providers: forge").expect("body composited");
    assert!(
        !on[(px, py)].modifier.contains(Modifier::BOLD),
        "composited panel body is not bold"
    );

    // The slot renders in its host-managed status-bar location.
    assert!(
        contains(&on, SLOT_TUI),
        "slot contribution rendered in its host status-bar location; got:\n{}",
        buffer_dump(&on)
    );

    // ---- Flag OFF (default product): no surface attached -----------------------
    let mut vm_off = base_view_model();
    assert!(!vm_off.plugins_enabled());
    let off = render(&mut vm_off);

    // The Analytics screen renders exactly as today: standard sections present…
    assert!(
        contains(&off, "Analytics"),
        "analytics title drawn flag-off"
    );
    assert!(contains(&off, "Tokens"), "metric sections drawn flag-off");

    // …and NONE of the plugin panel / slot content is present or laid out.
    assert!(
        !contains(&off, PANEL_ID),
        "no plugin tab strip when the flag is off"
    );
    assert!(
        !contains(&off, "Repository Stats"),
        "no composited plugin panel when the flag is off"
    );
    assert!(
        !contains(&off, "providers: forge, ci"),
        "no composited plugin frame when the flag is off"
    );
    assert!(
        !contains(&off, SLOT_TUI),
        "no plugin slot when the flag is off"
    );
}

/// A whole-buffer text dump for assertion failure messages.
fn buffer_dump(buf: &Buffer) -> String {
    (0..HEIGHT).map(|y| row_text(buf, y)).collect::<Vec<_>>().join("\n")
}

/// Draw the Analytics screen with the plugin surface into a `width` x
/// `height` terminal, then take the box reports the dashboard sends after the
/// frame (`specs/Plugin-Framework.md` § Box size).
fn draw_and_take_box_reports(
    vm: &mut AnalyticsViewModel,
    width: u16,
    height: u16,
) -> Vec<ah_plugin_protocol::messages::ContributionResizeParams> {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("terminal");
    terminal
        .draw(|f| {
            let area = f.area();
            render_analytics_screen(f, vm, area, &Theme::default())
        })
        .expect("render");
    vm.plugin_surface_mut().expect("surface attached").panels.take_box_reports()
}

/// PF-AREQ3: the box a TUI plugin is told is the content rect of the band the
/// Analytics screen draws it into (inside the screen's border, less the tab
/// strip), never the terminal's size; it is sent after the first frame and
/// after a frame whose box changed, and an unchanged box is not resent.
#[test]
fn test_tui_analytics_reports_the_drawn_plugin_box_not_the_terminal_size() {
    let mut vm = base_view_model();
    vm.attach_plugin_surface(plugin_surface());

    let first = draw_and_take_box_reports(&mut vm, 120, 40);
    assert_eq!(
        first.len(),
        1,
        "one report after the first frame: {first:?}"
    );
    assert_eq!(first[0].contribution_id, PANEL_ID);
    assert_eq!(
        first[0].box_size,
        BoxSize::new(118, 6),
        "the band's content rect in a 120 x 40 terminal"
    );

    // The next frame at the same size changes nothing, so nothing is resent.
    assert!(draw_and_take_box_reports(&mut vm, 120, 40).is_empty());

    // Resized to 80 x 30: the band keeps its 7 rows and loses 40 columns.
    let resized = draw_and_take_box_reports(&mut vm, 80, 30);
    assert_eq!(resized.len(), 1, "{resized:?}");
    assert_eq!(resized[0].box_size, BoxSize::new(78, 6));
    assert!(draw_and_take_box_reports(&mut vm, 80, 30).is_empty());

    // Taller is not a new box: the band's height is fixed.
    assert!(draw_and_take_box_reports(&mut vm, 80, 50).is_empty());
}
