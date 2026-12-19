// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Compositing an experimental plugin's TUI frame into a host-allocated `Rect`.
//!
//! Agent Harbor owns the ratatui layout and allocates each plugin contribution a
//! `Rect`; the plugin renders the box content as an ANSI terminal frame. This
//! module runs a VT parser over that frame (via
//! [`ah_plugin_protocol::compositor`]) and blits the resulting screen grid into
//! the `Rect`, clipped to the box. Everything here is gated behind
//! `experimental.plugins`: when the framework is disabled the compositor is a
//! no-op and no plugin content is ever drawn.
//!
//! See `specs/Plugin-Framework.md`.

use std::collections::{HashMap, HashSet};

use ah_plugin_protocol::container::{PanelContainer, Scope};
use ah_plugin_protocol::messages::{
    BoxSize, ContributionEventParams, ContributionOpenParams, ContributionResizeParams,
};
use ah_plugin_protocol::palette::{ColorDepth, FramePalette, Glyphs, PluginTheme, ThemeBase};
use ah_plugin_protocol::slot::PlacedSlot;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};

use crate::theme::Theme;

/// The colour rung plugin frames are drawn at under `theme`
/// (`specs/TUI-Color-Theme.md` TCT-AREQ4). The one place the TUI's fallback
/// ladder plugs in: the ladder's detection (`NO_COLOR`, `[tui]
/// color_depth`, terminfo) is not built in `ah-tui` yet, so today a
/// `terminal` theme (TCT-AREQ2) is `16` and every other theme `truecolor`.
pub fn plugin_color_depth(theme: &Theme) -> ColorDepth {
    if theme.terminal_palette {
        ColorDepth::Ansi16
    } else {
        ColorDepth::TrueColor
    }
}

/// The glyph set plugins are told to draw with (TCT-AREQ4). The TUI has no
/// ASCII mode yet, so this is `unicode`; the `[tui] glyphs` setting plugs in
/// here.
pub fn plugin_glyphs(_theme: &Theme) -> Glyphs {
    Glyphs::Unicode
}

/// Whether `theme` is light: its page colour's relative luminance is above
/// one half (an RGB theme), or it is the light `terminal` mapping.
fn theme_is_light(theme: &Theme) -> bool {
    match theme.bg {
        Color::Rgb(r, g, b) => {
            // Rec. 709 luma of the sRGB channels, 0..=1; precise enough to
            // tell a light page from a dark one.
            let luma =
                (0.2126 * f32::from(r) + 0.7152 * f32::from(g) + 0.0722 * f32::from(b)) / 255.0;
            luma > 0.5
        }
        // The `terminal` themes: the light mapping's surface is colour 7.
        _ => theme.terminal_palette && theme.surface == Color::Gray,
    }
}

/// The value of the `theme` contribution event for `theme`:
/// `{ base, depth, glyphs }` (`specs/Design-System/UI-Kit.md`
/// § "`ah-tui-kit`: the TUI side").
pub fn plugin_theme(theme: &Theme) -> PluginTheme {
    PluginTheme {
        base: if theme_is_light(theme) {
            ThemeBase::Light
        } else {
            ThemeBase::Dark
        },
        depth: plugin_color_depth(theme),
        glyphs: plugin_glyphs(theme),
    }
}

/// The palette a plugin frame is composited with under `theme` at `depth`:
/// TCT-AREQ2's role mapping read the other way, so index `i` is drawn in the
/// colour of the role the `terminal` theme paints with index `i`
/// (`specs/Design-System/UI-Kit.md` § Palette parity). The dark or light
/// mapping follows the theme's base. Indices TCT-AREQ2 gives no TUI role take
/// the nearest status role (magenta the warning, cyan the primary), and a
/// bright index its normal one's role. Bright black (8) is the muted text as
/// a foreground and the raised surface as a background.
pub fn plugin_frame_palette(theme: &Theme, depth: ColorDepth) -> FramePalette {
    let light = theme_is_light(theme);
    let (black, white, bright_white) = if light {
        (theme.text, theme.surface, theme.surface_raised)
    } else {
        (theme.surface, theme.text, theme.text)
    };
    let table = |bright_black: Color| -> [Color; 16] {
        let normal = [
            black,
            theme.error,
            theme.success,
            theme.warning,
            theme.primary,
            theme.warning,
            theme.primary,
            white,
        ];
        let mut out = [Color::Reset; 16];
        out[..8].copy_from_slice(&normal);
        out[8..].copy_from_slice(&normal);
        out[8] = bright_black;
        out[15] = bright_white;
        out
    };
    FramePalette::new(
        depth,
        table(theme.muted),
        table(theme.surface_raised),
        theme.text,
    )
}

/// Composite a plugin's ANSI terminal frame into `area` of `buf`.
///
/// When `enabled` is false (the default product), this draws nothing — the
/// plugin surface is never exposed. When true, the ANSI frame is VT-parsed into a
/// virtual terminal sized to `area` and composited into the box; a plugin can
/// never draw outside its `Rect`.
///
/// The frame's 16 ANSI colours are drawn in the theme's roles at `palette`'s
/// rung ([`plugin_frame_palette`]).
pub fn composite_plugin_tui_frame(
    enabled: bool,
    ansi: &[u8],
    area: Rect,
    buf: &mut Buffer,
    default_bg: Color,
    palette: &FramePalette,
) {
    if !enabled {
        return;
    }
    ah_plugin_protocol::compositor::composite_ansi_into_rect_with(
        ansi, area, buf, default_bg, palette,
    );
}

/// The Analytics screen's **live** plugin-panel container on the TUI.
///
/// It owns an [`ah_plugin_protocol::container::PanelContainer`] (the layout,
/// scope, time range, and focus) plus the latest ANSI frame streamed for each
/// open contribution. Each render **re-composites** the focused panel's most
/// recent frame through the VT parser (so streamed updates are live), draws the
/// container-owned tab strip, and clips every panel to its `Rect`. Key events are
/// forwarded to the focused contribution only, and the real box each panel is
/// drawn into is reported to its plugin as `contribution/resize` (see
/// [`take_box_reports`]).
///
/// Everything is gated behind `experimental.plugins`: when disabled, [`render`]
/// draws nothing and no plugin content ever reaches the screen.
///
/// [`render`]: LivePluginPanels::render
/// [`take_box_reports`]: LivePluginPanels::take_box_reports
#[derive(Debug, Clone)]
pub struct LivePluginPanels {
    container: PanelContainer,
    /// The latest ANSI frame per contribution id (the streamed live frame).
    frames: HashMap<String, Vec<u8>>,
    /// The box last reported to the host per contribution id
    /// (`contribution/resize`), so an unchanged box is never resent.
    reported: HashMap<String, BoxSize>,
    /// The contributions already sent the current `theme` event, so it is
    /// sent once per contribution and again only when the theme changes.
    themed: HashSet<String>,
    /// Whether the screen has set the theme it draws with
    /// ([`set_theme`](LivePluginPanels::set_theme)); no `theme` event is
    /// sent before, since the container's initial theme is only a default.
    theme_set: bool,
    /// Whether the screen has laid the container out ([`place`]) at least
    /// once. Until then its area is a placeholder, not a box to report.
    ///
    /// [`place`]: LivePluginPanels::place
    placed: bool,
}

impl LivePluginPanels {
    /// Create the container over `area` with the given initial scope/range/theme.
    pub fn new(
        area: Rect,
        scope: Scope,
        time_range: impl Into<String>,
        theme: impl Into<String>,
    ) -> Self {
        Self {
            container: PanelContainer::new(area, scope, time_range, theme),
            frames: HashMap::new(),
            reported: HashMap::new(),
            themed: HashSet::new(),
            theme_set: false,
            placed: false,
        }
    }

    /// Access the underlying container (scope/time-range/focus queries + mutators).
    pub fn container(&self) -> &PanelContainer {
        &self.container
    }

    /// Mutable access to the underlying container (scope/time-range broadcasts).
    pub fn container_mut(&mut self) -> &mut PanelContainer {
        &mut self.container
    }

    /// Open a panel contribution; returns the `contribution/open` to relay.
    pub fn open(&mut self, contribution_id: impl Into<String>) -> ContributionOpenParams {
        self.container.open(contribution_id)
    }

    /// Store the latest streamed ANSI frame for a contribution (re-composited on
    /// the next render). This is the live-frame path: each `panel/tui/frame`
    /// replaces the previous frame and the VT parser re-runs on render.
    pub fn set_frame(&mut self, contribution_id: impl Into<String>, ansi: impl Into<Vec<u8>>) {
        self.frames.insert(contribution_id.into(), ansi.into());
    }

    /// Route a key to the focused panel only, returning the `contribution/event`.
    pub fn on_key(&self, key: &str) -> Option<ContributionEventParams> {
        self.container.handle_key(key)
    }

    /// Move focus to the next / previous open panel.
    pub fn focus_next(&mut self) {
        self.container.focus_next();
    }
    pub fn focus_prev(&mut self) {
        self.container.focus_prev();
    }

    /// Re-lay-out for a new area, returning a `contribution/resize` per panel
    /// whose box changed in the container. The live dashboard does not send
    /// these: it lays the container out with [`place`] while drawing and
    /// reports the drawn boxes with [`take_box_reports`].
    ///
    /// [`place`]: LivePluginPanels::place
    /// [`take_box_reports`]: LivePluginPanels::take_box_reports
    pub fn on_resize(&mut self, area: Rect) -> Vec<ContributionResizeParams> {
        self.container.set_area(area)
    }

    /// Reposition the container to `area` for **render-time** layout, updating
    /// each open panel's box. The Analytics screen calls this while drawing, so
    /// the composited box always lands in the host-allocated `Rect` and the box
    /// [`take_box_reports`] reports is the one actually drawn. Unlike
    /// [`on_resize`], it returns no `contribution/resize`: the dashboard reports
    /// boxes after the frame with [`take_box_reports`], which deduplicates them.
    ///
    /// [`take_box_reports`]: LivePluginPanels::take_box_reports
    /// [`on_resize`]: LivePluginPanels::on_resize
    pub fn place(&mut self, area: Rect) {
        let _ = self.container.set_area(area);
        self.placed = true;
    }

    /// The `contribution/resize` messages that tell each plugin the real size of
    /// its box (`specs/Plugin-Framework.md` § Box size), and records them as
    /// reported.
    ///
    /// The box is the container's content `Rect` as the screen last laid it out
    /// with [`place`] (the band less the tab strip), never the terminal's size.
    /// A contribution is reported once it has a frame (the dashboard opens a
    /// contribution on its first frame, so this is right after that frame is
    /// drawn) and again whenever its box differs from the one last reported; an
    /// unchanged box yields nothing. Nothing is reported before the first
    /// layout, nor for an empty box (a terminal too small to show the band).
    ///
    /// [`place`]: LivePluginPanels::place
    pub fn take_box_reports(&mut self) -> Vec<ContributionResizeParams> {
        if !self.placed {
            return Vec::new();
        }
        let content = self.container.content_rect();
        if content.width == 0 || content.height == 0 {
            return Vec::new();
        }
        let size = BoxSize::new(content.width, content.height);
        let mut out = Vec::new();
        for panel in self.container.panels() {
            let id = &panel.contribution_id;
            if !self.frames.contains_key(id) || self.reported.get(id) == Some(&size) {
                continue;
            }
            self.reported.insert(id.clone(), size);
            out.push(ContributionResizeParams {
                contribution_id: id.clone(),
                box_size: size,
                extra: Default::default(),
            });
        }
        out
    }

    /// Forget which boxes were reported, so [`take_box_reports`] reports every
    /// contribution with a frame again at its current box. The feed calls this
    /// when its frame stream (re)connects: the server it now talks to may be a
    /// new process that never received a box (a restarted `ah-rest-server` keeps
    /// no box across the restart), and the plugin would otherwise render for its
    /// `minSize` until the box next changes. Within one connection an unchanged
    /// box is still sent once.
    ///
    /// [`take_box_reports`]: LivePluginPanels::take_box_reports
    pub fn forget_box_reports(&mut self) {
        self.reported.clear();
    }

    /// Set the theme the TUI draws with (`{ base, depth, glyphs }`). When it
    /// differs from the last one, every contribution is due a new `theme`
    /// event ([`take_theme_events`](Self::take_theme_events)).
    pub fn set_theme(&mut self, theme: PluginTheme) {
        if !self.theme_set || self.container.theme() != theme {
            let _ = self.container.set_theme(theme);
            self.themed.clear();
            self.theme_set = true;
        }
    }

    /// The `theme` contribution events still owed: one per contribution that
    /// has a frame and has not been told the current theme, recorded as sent.
    /// None before the screen first [sets the theme](Self::set_theme).
    /// The value is `{ base, depth, glyphs }` (`specs/Design-System/UI-Kit.md`
    /// § "`ah-tui-kit`: the TUI side"), so the plugin can pick its glyphs.
    pub fn take_theme_events(&mut self) -> Vec<ContributionEventParams> {
        if !self.theme_set {
            return Vec::new();
        }
        let theme = self.container.theme();
        let mut out = Vec::new();
        for panel in self.container.panels() {
            let id = &panel.contribution_id;
            if !self.frames.contains_key(id) || self.themed.contains(id) {
                continue;
            }
            self.themed.insert(id.clone());
            out.push(theme.event(id.clone()));
        }
        out
    }

    /// Forget which contributions were sent the theme, so
    /// [`take_theme_events`](Self::take_theme_events) sends it again (the
    /// feed calls this on a new connection, as for the boxes).
    pub fn forget_theme_events(&mut self) {
        self.themed.clear();
    }

    /// Render the container: the tab strip plus the focused panel's latest frame,
    /// composited into the content `Rect` with `palette` (the theme's roles at
    /// its rung, [`plugin_frame_palette`]). No-op (nothing drawn) when disabled.
    pub fn render(
        &self,
        enabled: bool,
        buf: &mut Buffer,
        default_bg: Color,
        palette: &FramePalette,
    ) {
        if !enabled {
            return;
        }
        let strip_bg = palette.background(default_bg);
        self.render_tab_strip(buf, strip_bg);

        let content = self.container.content_rect();
        if let Some(id) = self.container.focused_id() {
            if let Some(ansi) = self.frames.get(id) {
                ah_plugin_protocol::compositor::composite_ansi_into_rect_with(
                    ansi, content, buf, default_bg, palette,
                );
            }
        }
    }

    /// Draw the one-row scope/panel tab strip the container owns.
    fn render_tab_strip(&self, buf: &mut Buffer, default_bg: Color) {
        let area = self.container.area();
        if area.width == 0 || area.height == 0 {
            return;
        }
        let y = area.y;
        // Clear the strip row.
        for x in area.x..area.x.saturating_add(area.width) {
            let cell = &mut buf[(x, y)];
            cell.set_char(' ');
            cell.set_style(Style::default().bg(default_bg));
        }
        // Write each open panel's id, the focused one in reverse video.
        let mut x = area.x;
        let end = area.x.saturating_add(area.width);
        let focus = self.container.focus_index();
        for (i, panel) in self.container.panels().iter().enumerate() {
            let mut label = String::from(" ");
            label.push_str(&panel.contribution_id);
            label.push(' ');
            let style = if i == focus {
                Style::default().add_modifier(Modifier::REVERSED)
            } else {
                Style::default().bg(default_bg)
            };
            for ch in label.chars() {
                if x >= end {
                    return;
                }
                let cell = &mut buf[(x, y)];
                cell.set_char(ch);
                cell.set_style(style);
                x = x.saturating_add(1);
            }
        }
    }
}

/// The Analytics screen's host-owned plugin surface (X7c): the live panel
/// container plus the slot placed in the screen's host-managed status-bar
/// location. Present **only** when `experimental.plugins` is on — the Analytics
/// screen carries `Option<AnalyticsPluginSurface>` and it is `None` on the
/// default product, so no plugin content is ever laid out or drawn when the flag
/// is off.
#[derive(Debug, Clone)]
pub struct AnalyticsPluginSurface {
    /// The live panel container composited into the screen's plugin `Rect`.
    pub panels: LivePluginPanels,
    /// The slot placed in the screen's host-managed status-bar location, if any.
    pub status_slot: Option<PlacedSlot>,
}

impl AnalyticsPluginSurface {
    /// Wrap a live panel container as the Analytics screen's plugin surface.
    pub fn new(panels: LivePluginPanels) -> Self {
        Self {
            panels,
            status_slot: None,
        }
    }

    /// Attach a host-placed slot (already clamped + sanitized by the host slot
    /// placer) to the status-bar location.
    pub fn with_status_slot(mut self, slot: PlacedSlot) -> Self {
        self.status_slot = Some(slot);
        self
    }
}

/// Composite a host-placed [`PlacedSlot`] into an inline `area` (the status-bar
/// row the host manages). The slot's TUI content is already sanitized and
/// width-clamped to its allocated box by [`ah_plugin_protocol::slot::place_slot`];
/// this additionally clamps to `area` so the slot can never disturb the host
/// layout. No-op when disabled or when the slot carries no TUI content.
pub fn render_slot_into(
    slot: &PlacedSlot,
    enabled: bool,
    area: Rect,
    buf: &mut Buffer,
    default_bg: Color,
) {
    if !enabled || area.width == 0 || area.height == 0 {
        return;
    }
    let Some(text) = slot.tui.as_deref() else {
        return;
    };
    // The host owns placement + a hard size cap: clamp the drawable width to the
    // smaller of the allocated box and the inline area.
    let max_w = area.width.min(slot.box_size.w);
    let y = area.y;
    let end = area.x.saturating_add(max_w);
    // Clear the slot cells to the theme background first.
    for x in area.x..end {
        let cell = &mut buf[(x, y)];
        cell.set_char(' ');
        cell.set_style(Style::default().bg(default_bg));
    }
    let mut x = area.x;
    for ch in text.chars() {
        if x >= end {
            break;
        }
        let cell = &mut buf[(x, y)];
        cell.set_char(ch);
        cell.set_style(Style::default().bg(default_bg));
        x = x.saturating_add(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The `16` rung under the `terminal` theme: colours pass through.
    fn pass_through() -> FramePalette {
        plugin_frame_palette(
            &Theme::terminal(crate::theme::TerminalBackground::Dark),
            ColorDepth::Ansi16,
        )
    }

    /// TCT-AREQ2 read the other way: each index's role, dark and light, and
    /// bright black's foreground (muted) and background (raised surface).
    #[test]
    fn frame_palette_reads_the_terminal_mapping_the_other_way() {
        let dark = Theme::solarized_dark();
        let p = plugin_frame_palette(&dark, ColorDepth::TrueColor);
        let roles = [
            dark.surface,
            dark.error,
            dark.success,
            dark.warning,
            dark.primary,
            dark.warning,
            dark.primary,
            dark.text,
            dark.muted,
            dark.error,
            dark.success,
            dark.warning,
            dark.primary,
            dark.warning,
            dark.primary,
            dark.text,
        ];
        assert_eq!(p.fg, roles);
        let mut bg = roles;
        bg[8] = dark.surface_raised;
        assert_eq!(p.bg, bg);
        assert_eq!(p.default_fg, dark.text);

        let light = Theme::solarized_light();
        let p = plugin_frame_palette(&light, ColorDepth::TrueColor);
        assert_eq!(p.fg[0], light.text);
        assert_eq!(p.fg[7], light.surface);
        assert_eq!(p.fg[15], light.surface_raised);
        assert_eq!(p.fg[8], light.muted);
        assert_eq!(p.bg[8], light.surface_raised);
        assert_eq!(p.fg[2], light.success);
    }

    /// The `theme` event is sent once per contribution with a frame, only
    /// after the screen set the theme, again when it changes, and again
    /// after the feed forgets (a new connection).
    #[test]
    fn theme_events_are_sent_once_per_contribution_and_theme() {
        let mut panels =
            LivePluginPanels::new(Rect::new(0, 0, 20, 5), Scope::Global, "24h", "dark");
        panels.open("p:a");
        panels.open("p:b");
        panels.set_frame("p:a", b"A".to_vec());
        assert!(
            panels.take_theme_events().is_empty(),
            "nothing before the screen sets the theme"
        );

        let dark = plugin_theme(&Theme::solarized_dark());
        panels.set_theme(dark);
        let sent = panels.take_theme_events();
        assert_eq!(
            sent.len(),
            1,
            "only the contribution with a frame: {sent:?}"
        );
        assert_eq!(sent[0].contribution_id, "p:a");
        assert_eq!(sent[0].event.event_type, "theme");
        assert_eq!(
            sent[0].event.value,
            Some(serde_json::json!({ "base": "dark", "depth": "truecolor", "glyphs": "unicode" }))
        );
        panels.set_theme(dark);
        assert!(
            panels.take_theme_events().is_empty(),
            "an unchanged theme is not resent"
        );

        panels.set_frame("p:b", b"B".to_vec());
        let sent = panels.take_theme_events();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].contribution_id, "p:b");

        panels.set_theme(plugin_theme(&Theme::solarized_light()));
        let sent = panels.take_theme_events();
        assert_eq!(sent.len(), 2, "a new theme goes to every contribution");
        assert_eq!(sent[0].event.value.as_ref().unwrap()["base"], "light");
        assert!(panels.take_theme_events().is_empty());

        panels.forget_theme_events();
        assert_eq!(
            panels.take_theme_events().len(),
            2,
            "resent after a reconnection"
        );
    }

    fn esc(s: &str) -> Vec<u8> {
        s.replace('~', "\u{1b}").into_bytes()
    }

    #[test]
    fn disabled_flag_draws_nothing() {
        let area = Rect::new(0, 0, 20, 3);
        let mut buf = Buffer::empty(area);
        composite_plugin_tui_frame(
            false,
            &esc("~[1mHello~[0m Panel"),
            area,
            &mut buf,
            Color::Reset,
            &pass_through(),
        );
        // Buffer remains blank because the framework is gated off.
        assert_eq!(buf[(0, 0)].symbol(), " ");
        assert_eq!(buf[(4, 0)].symbol(), " ");
    }

    #[test]
    fn enabled_flag_composites_ansi_into_rect() {
        let area = Rect::new(0, 0, 20, 3);
        let mut buf = Buffer::empty(area);
        composite_plugin_tui_frame(
            true,
            &esc("~[1mHello~[0m Panel"),
            area,
            &mut buf,
            Color::Reset,
            &pass_through(),
        );

        let row0: String = (0..11).map(|c| buf[(c, 0)].symbol().to_string()).collect();
        assert_eq!(row0, "Hello Panel");
        // "Hello" is bold; the space after it is not.
        assert!(buf[(0, 0)].modifier.contains(ratatui::style::Modifier::BOLD));
        assert!(!buf[(5, 0)].modifier.contains(ratatui::style::Modifier::BOLD));
    }

    fn row_text(buf: &Buffer, y: u16, w: u16) -> String {
        (0..w)
            .map(|x| buf[(x, y)].symbol().to_string())
            .collect::<String>()
            .trim_end()
            .to_string()
    }

    #[test]
    fn live_container_composites_focused_frame_and_tab_strip() {
        // A 20x5 container with two open panels; the focused one's live frame is
        // composited below the one-row tab strip.
        let area = Rect::new(0, 0, 20, 5);
        let mut panels = LivePluginPanels::new(area, Scope::Session, "24h", "dark");
        let open_a = panels.open("plug:a");
        panels.open("plug:b");
        // Opening carries the container box (area minus the tab strip row).
        assert_eq!(open_a.box_size.h, 4);

        panels.set_frame("plug:a", esc("~[1mAAA~[0m"));
        panels.set_frame("plug:b", b"BBB".to_vec());

        let mut buf = Buffer::empty(area);
        panels.render(true, &mut buf, Color::Reset, &pass_through());

        // The tab strip (row 0) names both panels.
        let strip = row_text(&buf, 0, 20);
        assert!(strip.contains("plug:a"), "strip: {strip:?}");
        assert!(strip.contains("plug:b"), "strip: {strip:?}");
        // The focused panel's frame is composited into the content area (row 1).
        assert_eq!(row_text(&buf, 1, 20), "AAA");
        // The non-focused panel's frame is NOT drawn.
        assert!(!row_text(&buf, 2, 20).contains("BBB"));
    }

    #[test]
    fn live_container_disabled_draws_nothing() {
        let area = Rect::new(0, 0, 20, 5);
        let mut panels = LivePluginPanels::new(area, Scope::Session, "24h", "dark");
        panels.open("plug:a");
        panels.set_frame("plug:a", b"AAA".to_vec());
        let mut buf = Buffer::empty(area);
        panels.render(false, &mut buf, Color::Reset, &pass_through());
        // Gated off: the buffer stays blank.
        for y in 0..5 {
            assert_eq!(row_text(&buf, y, 20), "");
        }
    }

    /// The box a plugin is told is the container's content rect as the screen
    /// laid it out, sent once it has a frame and again only when it changes.
    #[test]
    fn box_reports_carry_the_drawn_content_rect_once_per_change() {
        // Opened the way the live feed opens a contribution: over a placeholder
        // area, before the screen has laid the container out.
        let mut panels = LivePluginPanels::new(Rect::new(0, 0, 1, 1), Scope::Global, "24h", "dark");
        panels.open("plug:a");
        panels.set_frame("plug:a", b"A".to_vec());
        assert!(
            panels.take_box_reports().is_empty(),
            "nothing is reported before the first layout"
        );

        // The Analytics band of a 120 x 40 terminal: 118 columns (inside the
        // screen border), 7 rows of which the tab strip takes one.
        panels.place(Rect::new(1, 31, 118, 7));
        let first = panels.take_box_reports();
        assert_eq!(first.len(), 1, "{first:?}");
        assert_eq!(first[0].contribution_id, "plug:a");
        assert_eq!(first[0].box_size, BoxSize::new(118, 6));

        // Unchanged: every later frame lays the band out again, nothing is resent.
        assert!(panels.take_box_reports().is_empty());
        panels.place(Rect::new(1, 31, 118, 7));
        panels.set_frame("plug:a", b"A2".to_vec());
        assert!(panels.take_box_reports().is_empty(), "same box, no resend");
        // Moving the band without resizing it is not a new box either.
        panels.place(Rect::new(1, 21, 118, 7));
        assert!(panels.take_box_reports().is_empty(), "same size, no resend");

        // A terminal resized to 80 columns.
        panels.place(Rect::new(1, 21, 78, 7));
        let second = panels.take_box_reports();
        assert_eq!(second.len(), 1, "{second:?}");
        assert_eq!(second[0].box_size, BoxSize::new(78, 6));
        assert!(panels.take_box_reports().is_empty());
    }

    /// A contribution without a frame is not reported; one opened later is
    /// reported on its own first frame, and the others are not resent.
    #[test]
    fn box_reports_wait_for_each_contributions_first_frame() {
        let mut panels = LivePluginPanels::new(Rect::new(0, 0, 1, 1), Scope::Global, "24h", "dark");
        panels.open("plug:a");
        panels.place(Rect::new(1, 1, 50, 5));
        assert!(panels.take_box_reports().is_empty(), "no frame yet");
        panels.set_frame("plug:a", b"A".to_vec());
        let a = panels.take_box_reports();
        assert_eq!(a.len(), 1);
        assert_eq!(a[0].box_size, BoxSize::new(50, 4));

        panels.open("plug:b");
        assert!(panels.take_box_reports().is_empty(), "b has no frame yet");
        panels.set_frame("plug:b", b"B".to_vec());
        let b = panels.take_box_reports();
        assert_eq!(b.len(), 1, "{b:?}");
        assert_eq!(b[0].contribution_id, "plug:b");
        assert_eq!(b[0].box_size, BoxSize::new(50, 4));
    }

    /// A band too small to hold any content row reports nothing, and the box
    /// is reported once the band has room again.
    #[test]
    fn box_reports_skip_an_empty_box() {
        let mut panels = LivePluginPanels::new(Rect::new(0, 0, 1, 1), Scope::Global, "24h", "dark");
        panels.open("plug:a");
        panels.set_frame("plug:a", b"A".to_vec());
        panels.place(Rect::new(0, 0, 80, 1));
        assert!(
            panels.take_box_reports().is_empty(),
            "only the tab strip fits"
        );
        panels.place(Rect::new(0, 0, 0, 7));
        assert!(panels.take_box_reports().is_empty(), "no column fits");
        panels.place(Rect::new(0, 0, 80, 7));
        let r = panels.take_box_reports();
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].box_size, BoxSize::new(80, 6));
    }

    #[test]
    fn live_container_routes_keys_to_focus_and_resizes() {
        let area = Rect::new(0, 0, 20, 5);
        let mut panels = LivePluginPanels::new(area, Scope::Session, "24h", "dark");
        panels.open("plug:a");
        panels.open("plug:b");

        // Keys route to the focused panel only.
        let ev = panels.on_key("Enter").expect("focused panel receives key");
        assert_eq!(ev.contribution_id, "plug:a");
        panels.focus_next();
        let ev2 = panels.on_key("j").expect("new focus receives key");
        assert_eq!(ev2.contribution_id, "plug:b");

        // A layout change yields a resize per open panel.
        let resizes = panels.on_resize(Rect::new(0, 0, 40, 9));
        assert_eq!(resizes.len(), 2);
        assert!(resizes.iter().all(|r| r.box_size.w == 40 && r.box_size.h == 8));
    }
}
