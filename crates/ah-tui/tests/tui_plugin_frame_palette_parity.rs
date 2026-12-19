// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! UIK-M3 — "plugin frame palette parity" (`specs/Design-System/UI-Kit.md`
//! § "`ah-tui-kit`: the TUI side", UIK-AREQ5).
//!
//! A plugin's TUI frame paints with the 16 ANSI colour indices
//! (`ah-tui-kit`). The compositor draws them in the TUI theme's roles: under
//! a theme made from WebUI tokens (`solarized-dark`, built exactly as the
//! `account` theme of TCT-AREQ3 will be) a frame's SGR 32 cell is drawn in
//! the theme's success colour at the `truecolor` rung, in that colour's
//! xterm-256 reduction at `256`, and under `none` no cell carries a colour
//! while the attributes stay.
//!
//! Each test writes its cell dump to its own log file under the target
//! directory and prints only that path on failure.

use std::path::PathBuf;

use ah_analytics::{AnalyticsStore, SnapshotFootprintInput};
use ah_plugin_protocol::compositor::composite_ansi_into_rect;
use ah_plugin_protocol::container::Scope;
use ah_plugin_protocol::palette::{ColorDepth, Glyphs, PluginTheme, ThemeBase, rgb_to_xterm256};
use ah_tui::theme::{TerminalBackground, Theme};
use ah_tui::view::analytics_view::render_analytics_screen;
use ah_tui::view::plugin_panel::{
    AnalyticsPluginSurface, LivePluginPanels, composite_plugin_tui_frame, plugin_frame_palette,
    plugin_theme,
};
use ah_tui::view_model::analytics_model::AnalyticsViewModel;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier};

const PANEL_ID: &str = "kit:panel";
/// "OK" in SGR 32 (green: the success tone), then "BAD" bold red (SGR 1;31).
const FRAME: &str = "\u{1b}[32mOK\u{1b}[0m \u{1b}[1;31mBAD\u{1b}[0m";

/// A log file for one test, with its cell dump.
fn log_path(test: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("plugin-frame-palette-parity");
    std::fs::create_dir_all(&dir).expect("log dir");
    dir.join(format!("{test}.log"))
}

fn dump(buf: &Buffer, area: Rect) -> String {
    let mut out = String::new();
    for y in area.y..area.y + area.height {
        for x in area.x..area.x + area.width {
            let c = &buf[(x, y)];
            out.push_str(&format!(
                "({x},{y}) {:?} fg={:?} bg={:?} mod={:?}\n",
                c.symbol(),
                c.fg,
                c.bg,
                c.modifier
            ));
        }
    }
    out
}

/// Writes the dump to the test's log and returns a hint naming it.
fn logged(test: &str, buf: &Buffer, area: Rect) -> String {
    let path = log_path(test);
    let text = dump(buf, area);
    std::fs::write(&path, &text).expect("write log");
    format!("log: {} ({} bytes)", path.display(), text.len())
}

fn find(buf: &Buffer, area: Rect, needle: &str) -> Option<(u16, u16)> {
    for y in area.y..area.y + area.height {
        let line: String = (area.x..area.x + area.width).map(|x| buf[(x, y)].symbol()).collect();
        if let Some(i) = line.find(needle) {
            return Some((area.x + line[..i].chars().count() as u16, y));
        }
    }
    None
}

fn composite(theme: &Theme, depth: ColorDepth, remap: bool) -> (Buffer, Rect) {
    let area = Rect::new(0, 0, 12, 2);
    let mut buf = Buffer::empty(area);
    if remap {
        let palette = plugin_frame_palette(theme, depth);
        composite_plugin_tui_frame(true, FRAME.as_bytes(), area, &mut buf, theme.bg, &palette);
    } else {
        composite_ansi_into_rect(FRAME.as_bytes(), area, &mut buf, theme.bg);
    }
    (buf, area)
}

/// The Analytics screen drawn through `TestBackend` with the plugin frame,
/// under `theme`; returns the buffer and the surface's owed theme events.
fn draw_screen(theme: &Theme) -> (Buffer, Vec<PluginTheme>) {
    let mut panels = LivePluginPanels::new(Rect::new(0, 0, 1, 1), Scope::Global, "24h", "dark");
    panels.open(PANEL_ID);
    panels.set_frame(PANEL_ID, FRAME.as_bytes().to_vec());
    let mut vm = AnalyticsViewModel::from_rollup(
        &AnalyticsStore::new(),
        None,
        None,
        SnapshotFootprintInput::default(),
    );
    vm.attach_plugin_surface(AnalyticsPluginSurface::new(panels));
    let mut terminal = Terminal::new(TestBackend::new(100, 40)).expect("terminal");
    terminal
        .draw(|f| {
            let area = f.area();
            render_analytics_screen(f, &mut vm, area, theme)
        })
        .expect("render");
    let events = vm
        .plugin_surface_mut()
        .expect("surface")
        .panels
        .take_theme_events()
        .into_iter()
        .map(|ev| serde_json::from_value(ev.event.value.expect("value")).expect("PluginTheme"))
        .collect();
    (terminal.backend().buffer().clone(), events)
}

#[test]
fn plugin_frame_palette_parity_draws_the_theme_success_colour() {
    let theme = Theme::solarized_dark();
    // Vacuity guard: the theme's success is an RGB colour, not the ANSI green
    // an un-remapped frame draws, so the two paths are told apart.
    assert!(
        matches!(theme.success, Color::Rgb(..)),
        "{:?}",
        theme.success
    );
    assert_ne!(theme.success, Color::Indexed(2));

    // Negative control: without the remap the frame's SGR 32 is ANSI green.
    let (raw, area) = composite(&theme, ColorDepth::TrueColor, false);
    let (x, y) = find(&raw, area, "OK").expect("OK composited");
    assert_eq!(
        raw[(x, y)].fg,
        Color::Indexed(2),
        "{}",
        logged("negative_control", &raw, area)
    );

    // Through the real Analytics screen (TestBackend), under the theme made
    // from WebUI tokens: the success cell is the theme's success colour.
    let (screen, events) = draw_screen(&theme);
    let full = Rect::new(0, 0, 100, 40);
    let hint = logged("screen_truecolor", &screen, full);
    let (x, y) = find(&screen, full, "OK").unwrap_or_else(|| panic!("OK on screen; {hint}"));
    assert_eq!(
        screen[(x, y)].fg,
        theme.success,
        "OK is drawn in the success colour; {hint}"
    );
    assert_eq!(screen[(x + 1, y)].fg, theme.success, "{hint}");
    let (bx, by) = find(&screen, full, "BAD").expect("BAD on screen");
    assert_eq!(screen[(bx, by)].fg, theme.error, "{hint}");
    assert!(screen[(bx, by)].modifier.contains(Modifier::BOLD), "{hint}");
    // The plugin was told the theme it was drawn with.
    assert_eq!(
        events,
        vec![PluginTheme {
            base: ThemeBase::Dark,
            depth: ColorDepth::TrueColor,
            glyphs: Glyphs::Unicode,
        }]
    );

    // At the 256 rung: the success colour reduced to the xterm-256 palette.
    let (b256, area) = composite(&theme, ColorDepth::Ansi256, true);
    let Color::Rgb(r, g, b) = theme.success else {
        unreachable!()
    };
    let (x, y) = find(&b256, area, "OK").expect("OK composited");
    let want = Color::Indexed(rgb_to_xterm256(r, g, b));
    assert!(rgb_to_xterm256(r, g, b) >= 16);
    assert_eq!(b256[(x, y)].fg, want, "{}", logged("rung_256", &b256, area));
}

#[test]
fn plugin_frame_palette_parity_drops_every_colour_at_none() {
    let theme = Theme::solarized_dark();
    let (buf, area) = composite(&theme, ColorDepth::None, true);
    let hint = logged("rung_none", &buf, area);
    // Vacuity guard: the frame's text is there.
    let (bx, by) = find(&buf, area, "BAD").unwrap_or_else(|| panic!("BAD composited; {hint}"));
    assert!(find(&buf, area, "OK").is_some(), "{hint}");
    for y in area.y..area.y + area.height {
        for x in area.x..area.x + area.width {
            let cell = &buf[(x, y)];
            assert_eq!(
                cell.fg,
                Color::Reset,
                "({x},{y}) carries a foreground; {hint}"
            );
            assert_eq!(
                cell.bg,
                Color::Reset,
                "({x},{y}) carries a background; {hint}"
            );
        }
    }
    // The attributes stay: "BAD" is still bold.
    assert!(buf[(bx, by)].modifier.contains(Modifier::BOLD), "{hint}");
}

#[test]
fn plugin_frame_palette_parity_keeps_indices_under_the_terminal_theme() {
    // The `terminal` theme is the 16-colour rung: the terminal's palette
    // draws the frame, so the index passes through.
    let theme = Theme::terminal(TerminalBackground::Dark);
    let (screen, events) = draw_screen(&theme);
    let full = Rect::new(0, 0, 100, 40);
    let (x, y) = find(&screen, full, "OK").expect("OK on screen");
    assert_eq!(
        screen[(x, y)].fg,
        Color::Indexed(2),
        "{}",
        logged("rung_16", &screen, full)
    );
    assert_eq!(events[0].depth, ColorDepth::Ansi16);
}

#[test]
fn plugin_theme_names_a_light_theme_light() {
    assert_eq!(
        plugin_theme(&Theme::solarized_light()).base,
        ThemeBase::Light
    );
    assert_eq!(plugin_theme(&Theme::solarized_dark()).base, ThemeBase::Dark);
    assert_eq!(plugin_theme(&Theme::default()).base, ThemeBase::Dark);
    assert_eq!(
        plugin_theme(&Theme::terminal(TerminalBackground::Light)).base,
        ThemeBase::Light
    );
}
