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
//! See `specs/Public/Plugin-Framework.md`.

use std::collections::HashMap;

use ah_plugin_protocol::container::{PanelContainer, Scope};
use ah_plugin_protocol::messages::{
    ContributionEventParams, ContributionOpenParams, ContributionResizeParams,
};
use ah_plugin_protocol::slot::PlacedSlot;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};

/// Composite a plugin's ANSI terminal frame into `area` of `buf`.
///
/// When `enabled` is false (the default product), this draws nothing — the
/// plugin surface is never exposed. When true, the ANSI frame is VT-parsed into a
/// virtual terminal sized to `area` and composited into the box; a plugin can
/// never draw outside its `Rect`.
pub fn composite_plugin_tui_frame(
    enabled: bool,
    ansi: &[u8],
    area: Rect,
    buf: &mut Buffer,
    default_bg: Color,
) {
    if !enabled {
        return;
    }
    ah_plugin_protocol::compositor::composite_ansi_into_rect(ansi, area, buf, default_bg);
}

/// The Analytics screen's **live** plugin-panel container on the TUI.
///
/// It owns an [`ah_plugin_protocol::container::PanelContainer`] (the layout,
/// scope, time range, and focus) plus the latest ANSI frame streamed for each
/// open contribution. Each render **re-composites** the focused panel's most
/// recent frame through the VT parser (so streamed updates are live), draws the
/// container-owned tab strip, and clips every panel to its `Rect`. Key events are
/// forwarded to the focused contribution only, and a layout change yields
/// `contribution/resize` messages the host relays to the plugins.
///
/// Everything is gated behind `experimental.plugins`: when disabled, [`render`]
/// draws nothing and no plugin content ever reaches the screen.
///
/// [`render`]: LivePluginPanels::render
#[derive(Debug, Clone)]
pub struct LivePluginPanels {
    container: PanelContainer,
    /// The latest ANSI frame per contribution id (the streamed live frame).
    frames: HashMap<String, Vec<u8>>,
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
    /// whose box changed (so the host asks the plugin to re-render to the new size).
    pub fn on_resize(&mut self, area: Rect) -> Vec<ContributionResizeParams> {
        self.container.set_area(area)
    }

    /// Reposition the container to `area` for **render-time** layout, updating
    /// each open panel's box. Unlike [`on_resize`], this discards the
    /// `contribution/resize` messages: the host relays those over the event path
    /// (e.g. when the terminal resizes), whereas this is the pure layout
    /// reposition the Analytics screen performs while drawing so the composited
    /// box always lands in the host-allocated `Rect`.
    pub fn place(&mut self, area: Rect) {
        let _ = self.container.set_area(area);
    }

    /// Render the container: the tab strip plus the focused panel's latest frame,
    /// composited into the content `Rect`. No-op (nothing drawn) when disabled.
    pub fn render(&self, enabled: bool, buf: &mut Buffer, default_bg: Color) {
        if !enabled {
            return;
        }
        self.render_tab_strip(buf, default_bg);

        let content = self.container.content_rect();
        if let Some(id) = self.container.focused_id() {
            if let Some(ansi) = self.frames.get(id) {
                ah_plugin_protocol::compositor::composite_ansi_into_rect(
                    ansi, content, buf, default_bg,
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
        panels.render(true, &mut buf, Color::Reset);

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
        panels.render(false, &mut buf, Color::Reset);
        // Gated off: the buffer stays blank.
        for y in 0..5 {
            assert_eq!(row_text(&buf, y, 20), "");
        }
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
