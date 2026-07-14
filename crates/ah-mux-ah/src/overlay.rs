// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Floating-overlay building block for the AH multiplexer
//! (Session-Viewer-UI-Extensions M3).
//!
//! The session viewer composes its own on-screen surface from `ah-mux-ah`'s
//! building blocks (panes, terminal state, the split/layout tree, the render
//! helpers). Popups — the click-to-open disambiguation menu (M5), the
//! status-bar view-switcher sub-menu, quick file previews — are drawn on top of
//! that surface in a later *overlay pass*. This module adds the missing piece:
//! a **floating-overlay pane type** ([`FloatingOverlay`]) plus a **render
//! helper** ([`render_floating_overlay`]) that draws the overlay z-topmost, with
//! correct clipping.
//!
//! This is deliberately a *building block the viewer composes directly*, not a
//! new method on the AH-agnostic [`ah_mux_core::Multiplexer`] trait and not
//! something dispatched to an outer multiplexer: all viewer overlays are drawn
//! internally, inside the viewer's own Ratatui surface, whether Agent Harbor
//! runs directly in a terminal or as one sub-window of an outer mux.

use ratatui::buffer::Buffer;
use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::symbols::border;
use ratatui::text::Line;
use ratatui::widgets::{Block, Borders, Clear, Padding, Widget};

/// A single selectable line inside a [`FloatingOverlay`] (e.g. one candidate in
/// a disambiguation menu or one view in the status-bar sub-menu).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverlayItem {
    /// The visible text of the item.
    pub text: String,
    /// Whether this item is the highlighted / active one.
    pub selected: bool,
}

impl OverlayItem {
    /// A plain, unselected item.
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            selected: false,
        }
    }

    /// A highlighted / active item.
    pub fn selected(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            selected: true,
        }
    }
}

/// A floating overlay: a z-top box (menu / popup / preview) drawn on top of the
/// viewer's pane content within its own surface.
///
/// The overlay owns its screen [`Rect`] (where it floats), an optional title,
/// its content lines, a visibility flag (so it can be dismissed without being
/// removed), and a `z_index` used to order multiple overlays in the overlay
/// pass.
#[derive(Debug, Clone)]
pub struct FloatingOverlay {
    /// Stable identifier (so the compositor can find/dismiss it).
    pub id: String,
    /// Where the overlay floats on the surface.
    pub area: Rect,
    /// Optional title rendered into the top border.
    pub title: Option<String>,
    /// The content lines of the overlay.
    pub items: Vec<OverlayItem>,
    /// z-order among overlays (higher is drawn later, i.e. on top).
    pub z_index: u8,
    visible: bool,
}

impl FloatingOverlay {
    /// Build an empty, visible overlay at `area`.
    pub fn new(id: impl Into<String>, area: Rect) -> Self {
        Self {
            id: id.into(),
            area,
            title: None,
            items: Vec::new(),
            z_index: 0,
            visible: true,
        }
    }

    /// Build a menu overlay whose `selected`-th item is highlighted.
    pub fn menu(
        id: impl Into<String>,
        area: Rect,
        title: impl Into<String>,
        items: impl IntoIterator<Item = String>,
        selected: usize,
    ) -> Self {
        let items = items
            .into_iter()
            .enumerate()
            .map(|(i, text)| OverlayItem {
                text,
                selected: i == selected,
            })
            .collect();
        Self {
            id: id.into(),
            area,
            title: Some(title.into()),
            items,
            z_index: 0,
            visible: true,
        }
    }

    /// Whether the overlay is currently drawn.
    pub fn is_visible(&self) -> bool {
        self.visible
    }

    /// Dismiss the overlay (hide without removing). Mirrors `keys:dismiss-overlay`.
    pub fn dismiss(&mut self) {
        self.visible = false;
    }

    /// Re-show a previously dismissed overlay.
    pub fn show(&mut self) {
        self.visible = true;
    }

    /// The overlay's screen rectangle.
    pub fn area(&self) -> Rect {
        self.area
    }

    /// Index of the currently selected item, if any.
    pub fn selected_index(&self) -> Option<usize> {
        self.items.iter().position(|i| i.selected)
    }

    /// Move the selection to the next item (wrapping).
    pub fn select_next(&mut self) {
        self.move_selection(1);
    }

    /// Move the selection to the previous item (wrapping).
    pub fn select_prev(&mut self) {
        self.move_selection(-1);
    }

    /// Select the item at `index` (no-op when out of range).
    pub fn select(&mut self, index: usize) {
        if index >= self.items.len() {
            return;
        }
        for (i, item) in self.items.iter_mut().enumerate() {
            item.selected = i == index;
        }
    }

    fn move_selection(&mut self, delta: isize) {
        if self.items.is_empty() {
            return;
        }
        let len = self.items.len() as isize;
        let cur = self.selected_index().unwrap_or(0) as isize;
        let next = (cur + delta).rem_euclid(len) as usize;
        for (i, item) in self.items.iter_mut().enumerate() {
            item.selected = i == next;
        }
    }
}

/// Visual styling for [`render_floating_overlay`].
#[derive(Debug, Clone)]
pub struct OverlayStyle {
    /// Border style.
    pub border: Style,
    /// Title style.
    pub title: Style,
    /// Style for the overlay background fill.
    pub background: Style,
    /// Style for ordinary (unselected) items.
    pub item: Style,
    /// Style for the selected / highlighted item.
    pub selected_item: Style,
    /// Border characters.
    pub border_set: border::Set,
}

impl Default for OverlayStyle {
    fn default() -> Self {
        Self {
            border: Style::default().fg(Color::LightBlue),
            title: Style::default().fg(Color::White).add_modifier(Modifier::BOLD),
            background: Style::default().bg(Color::Black),
            item: Style::default().fg(Color::Gray),
            selected_item: Style::default()
                .fg(Color::Black)
                .bg(Color::LightBlue)
                .add_modifier(Modifier::BOLD),
            border_set: border::ROUNDED,
        }
    }
}

/// Clamp `inner` so it lies within `outer`.
fn clamp_rect(inner: Rect, outer: Rect) -> Rect {
    let x = inner.x.max(outer.x);
    let y = inner.y.max(outer.y);
    let max_x = (inner.x + inner.width).min(outer.x + outer.width);
    let max_y = (inner.y + inner.height).min(outer.y + outer.height);
    Rect {
        x,
        y,
        width: max_x.saturating_sub(x),
        height: max_y.saturating_sub(y),
    }
}

/// Compute a rectangle of `width`×`height` centered inside `area`.
///
/// This is the single positioning helper reused by every centered overlay/modal
/// (the output-inspection modal, the snapshot-management modal, the sudo-approval
/// dialog, …) so the centering math lives in one place rather than being
/// hand-rolled per modal.
pub fn centered_overlay_rect(area: Rect, width: u16, height: u16) -> Rect {
    let x = area.x + area.width.saturating_sub(width) / 2;
    let y = area.y + area.height.saturating_sub(height) / 2;
    Rect {
        x,
        y,
        width,
        height,
    }
}

/// The chrome of a floating overlay box — everything *except* its content. This
/// is the shared building block every viewer overlay/modal draws its box with:
/// the [`Clear`] pass (so no pane cell bleeds through), the optional background
/// fill, and the bordered [`Block`] (with optional title/padding). Callers then
/// draw their own rich content into the inner [`Rect`] returned by
/// [`render_overlay_box`].
///
/// Keeping this one primitive means the overlay z-order/clipping mechanics are
/// implemented **once** and reused, rather than each modal re-deriving its own
/// `Clear` + `Block` + `inner()` sequence.
#[derive(Debug, Clone)]
pub struct OverlayBoxSpec {
    /// Where the box floats (clamped to the buffer before drawing).
    pub area: Rect,
    /// Which borders to draw (default: all four).
    pub borders: Borders,
    /// Optional border character set (e.g. [`border::ROUNDED`]); `None` = plain.
    pub border_set: Option<border::Set>,
    /// Optional explicit border style; `None` lets the border inherit
    /// [`Self::background`] (matching the historical bespoke output modal).
    pub border_style: Option<Style>,
    /// The block background/base style (fills the box, drawn under content).
    pub background: Style,
    /// Optional title rendered into the top border.
    pub title: Option<Line<'static>>,
    /// Optional style applied to the title text.
    pub title_style: Option<Style>,
    /// Optional title alignment.
    pub title_alignment: Option<Alignment>,
    /// Inner padding subtracted from the returned content rect.
    pub padding: Padding,
    /// When `true`, every cell of the box is filled with a blank of
    /// [`Self::background`] before the block is drawn (what the floating-menu
    /// overlay does); modals leave this `false` and rely on the block fill.
    pub fill_background: bool,
}

impl OverlayBoxSpec {
    /// A default box at `area`: all borders, plain set, inherited border style,
    /// default background, no title/padding, no extra fill.
    pub fn new(area: Rect) -> Self {
        Self {
            area,
            borders: Borders::ALL,
            border_set: None,
            border_style: None,
            background: Style::default(),
            title: None,
            title_style: None,
            title_alignment: None,
            padding: Padding::ZERO,
            fill_background: false,
        }
    }
}

/// Draw an overlay box's chrome (the [`Clear`], optional fill, and bordered
/// [`Block`]) z-topmost onto `buf`, returning the inner content [`Rect`] the
/// caller should draw into. The box is clipped to the buffer bounds; a fully
/// clipped-away box returns a zero-sized rect.
pub fn render_overlay_box(spec: &OverlayBoxSpec, buf: &mut Buffer) -> Rect {
    let area = clamp_rect(spec.area, *buf.area());
    if area.width == 0 || area.height == 0 {
        return Rect {
            x: area.x,
            y: area.y,
            width: 0,
            height: 0,
        };
    }

    // z-order: clear the pane content underneath the box.
    Clear.render(area, buf);
    if spec.fill_background {
        for y in area.y..area.y + area.height {
            for x in area.x..area.x + area.width {
                if let Some(cell) = buf.cell_mut((x, y)) {
                    cell.set_symbol(" ");
                    cell.set_style(spec.background);
                }
            }
        }
    }

    let mut block = Block::default()
        .borders(spec.borders)
        .style(spec.background)
        .padding(spec.padding);
    if let Some(border_style) = spec.border_style {
        block = block.border_style(border_style);
    }
    if let Some(set) = spec.border_set {
        block = block.border_set(set);
    }
    if let Some(title) = &spec.title {
        block = block.title(title.clone());
        if let Some(alignment) = spec.title_alignment {
            block = block.title_alignment(alignment);
        }
        if let Some(title_style) = spec.title_style {
            block = block.title_style(title_style);
        }
    }
    let inner = block.inner(area);
    block.render(area, buf);
    inner
}

/// Draw a floating overlay z-topmost onto `buf`, on top of whatever pane content
/// is already there. No-op when the overlay is dismissed or fully clipped away.
///
/// The overlay box (Clear + background fill + bordered title) is drawn by the
/// shared [`render_overlay_box`] primitive, then its items are written into the
/// returned inner area — the selected one highlighted. Everything is clipped to
/// the buffer bounds so an overlay near the edge never panics or draws outside
/// its box.
pub fn render_floating_overlay(overlay: &FloatingOverlay, buf: &mut Buffer, style: &OverlayStyle) {
    if !overlay.is_visible() {
        return;
    }

    let title = overlay.title.as_ref().map(|t| Line::from(t.clone()));
    let title_style = overlay.title.as_ref().map(|_| style.title);
    let spec = OverlayBoxSpec {
        area: overlay.area,
        borders: Borders::ALL,
        border_set: Some(style.border_set),
        border_style: Some(style.border),
        background: style.background,
        title,
        title_style,
        title_alignment: None,
        padding: Padding::ZERO,
        fill_background: true,
    };
    let inner = render_overlay_box(&spec, buf);

    // Items, clipped to the inner area.
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let max_rows = inner.height as usize;
    for (row, item) in overlay.items.iter().take(max_rows).enumerate() {
        let y = inner.y + row as u16;
        let item_style = if item.selected {
            style.selected_item
        } else {
            style.item
        };
        // Fill the whole inner row with the item style (so a selected item shows
        // a full-width highlight bar), then write the (clipped) text.
        for x in inner.x..inner.x + inner.width {
            if let Some(cell) = buf.cell_mut((x, y)) {
                cell.set_symbol(" ");
                cell.set_style(item_style);
            }
        }
        let mut col = inner.x;
        for ch in item.text.chars() {
            if col >= inner.x + inner.width {
                break;
            }
            if let Some(cell) = buf.cell_mut((col, y)) {
                cell.set_symbol(&ch.to_string());
                cell.set_style(item_style);
            }
            col += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlay_dismiss_hides_it() {
        let mut overlay = FloatingOverlay::new("o", Rect::new(0, 0, 10, 3));
        assert!(overlay.is_visible());
        overlay.dismiss();
        assert!(!overlay.is_visible());
    }

    #[test]
    fn menu_selection_wraps() {
        let mut overlay = FloatingOverlay::menu(
            "m",
            Rect::new(0, 0, 20, 6),
            "views",
            ["a".to_string(), "b".to_string(), "c".to_string()],
            0,
        );
        assert_eq!(overlay.selected_index(), Some(0));
        overlay.select_prev();
        assert_eq!(overlay.selected_index(), Some(2));
        overlay.select_next();
        assert_eq!(overlay.selected_index(), Some(0));
    }

    #[test]
    fn dismissed_overlay_renders_nothing() {
        let mut buf = Buffer::empty(Rect::new(0, 0, 20, 6));
        let mut overlay =
            FloatingOverlay::menu("m", Rect::new(1, 1, 10, 3), "t", ["x".to_string()], 0);
        overlay.dismiss();
        render_floating_overlay(&overlay, &mut buf, &OverlayStyle::default());
        // Nothing drawn: buffer stays empty spaces.
        let content: String =
            (0..10).map(|x| buf.cell((x, 1)).unwrap().symbol().to_string()).collect();
        assert!(content.trim().is_empty());
    }
}
