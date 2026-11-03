// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The hardware cursor of a surface that hosts nested terminals
//! (`specs/ah-agent-record.md` §6.0.6, "The cursor").
//!
//! A program running in a pane moves, hides and reshapes its terminal's
//! cursor. A surface that draws the pane's grid itself (the session viewer,
//! a multiplexer) must do what tmux does: keep that cursor per pane
//! ([`PaneCursor`], in the pane's own grid), and, when it draws a frame, put
//! the one hardware cursor where the focused pane's cursor shows on screen,
//! with that pane's visibility and shape. An overlay of the surface's own
//! that takes the keys (a command palette, an input box) owns the cursor
//! while it is open; when it closes, the pane's cursor is shown again.
//!
//! [`FrameCursor::resolve`] makes that decision for one frame from what each
//! candidate offers; [`CursorShapeSync`] writes a shape change to the
//! terminal only when the shape changes, since ratatui positions and shows
//! the cursor but has no notion of its shape.
//!
//! References: DECTCEM (`CSI ? 25 h/l`) and DECSCUSR (`CSI Ps SP q`),
//! <https://invisible-island.net/xterm/ctlseqs/ctlseqs.html#h3-Functions-using-CSI-_-ordered-by-the-final-character_s_>.

use ratatui::layout::{Position, Rect};

/// A cursor shape, as DECSCUSR (`CSI Ps SP q`) selects it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum CursorShape {
    /// `Ps = 0`: the terminal's own default (the user's configured shape).
    #[default]
    Default,
    /// `Ps = 1`.
    BlinkingBlock,
    /// `Ps = 2`.
    SteadyBlock,
    /// `Ps = 3`.
    BlinkingUnderline,
    /// `Ps = 4`.
    SteadyUnderline,
    /// `Ps = 5`.
    BlinkingBar,
    /// `Ps = 6`.
    SteadyBar,
}

impl CursorShape {
    /// The shape DECSCUSR's parameter `ps` selects, or `None` for a parameter
    /// xterm does not define (a terminal ignores the sequence then).
    pub fn from_decscusr(ps: u16) -> Option<Self> {
        Some(match ps {
            0 => Self::Default,
            1 => Self::BlinkingBlock,
            2 => Self::SteadyBlock,
            3 => Self::BlinkingUnderline,
            4 => Self::SteadyUnderline,
            5 => Self::BlinkingBar,
            6 => Self::SteadyBar,
            _ => return None,
        })
    }

    /// DECSCUSR's parameter for this shape.
    pub fn decscusr(self) -> u16 {
        match self {
            Self::Default => 0,
            Self::BlinkingBlock => 1,
            Self::SteadyBlock => 2,
            Self::BlinkingUnderline => 3,
            Self::SteadyUnderline => 4,
            Self::BlinkingBar => 5,
            Self::SteadyBar => 6,
        }
    }

    /// The DECSCUSR sequence that selects this shape.
    pub fn sequence(self) -> Vec<u8> {
        format!("\x1b[{} q", self.decscusr()).into_bytes()
    }
}

/// A pane's cursor, as the program in the pane last set it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PaneCursor {
    /// The cursor's row in the pane's grid (0 is the grid's top row).
    pub row: u16,
    /// The cursor's column in the pane's grid.
    pub col: u16,
    /// Whether the program shows the cursor (DECTCEM).
    pub visible: bool,
    /// The shape the program selected (DECSCUSR).
    pub shape: CursorShape,
}

/// Where a pane's grid is drawn on screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PaneViewport {
    /// The screen cells the pane's rows are drawn in.
    pub area: Rect,
    /// The grid row drawn on `area`'s top row. It is negative while the
    /// viewer shows history above the grid (scrolled up), and positive when
    /// the grid's top rows are above the area (a grid taller than the area,
    /// bottom-aligned).
    pub top_grid_row: i64,
}

impl PaneViewport {
    /// The screen cell of the grid cell (`row`, `col`), or `None` when that
    /// cell is not drawn in the area (scrolled off, or outside it).
    pub fn screen_cell(&self, row: u16, col: u16) -> Option<Position> {
        let offset = i64::from(row) - self.top_grid_row;
        if offset < 0 || offset >= i64::from(self.area.height) || col >= self.area.width {
            return None;
        }
        Some(Position::new(
            self.area.x + col,
            self.area.y + offset as u16,
        ))
    }
}

impl PaneCursor {
    /// The screen cell this cursor is on when the pane is drawn in
    /// `viewport`, shown or not; `None` when its row is not on screen.
    pub fn placed(&self, viewport: PaneViewport) -> Option<Position> {
        viewport.screen_cell(self.row, self.col)
    }
}

/// What an overlay of the surface's own asks of the cursor while it has the
/// focus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OverlayCursor {
    /// Where its input's cursor is; `None` hides the cursor (a menu with no
    /// text input).
    pub position: Option<Position>,
    /// The shape for its input. Agent Harbor's own inputs use the terminal's
    /// default shape.
    pub shape: CursorShape,
}

impl OverlayCursor {
    /// An overlay that shows the cursor at `position`, in the terminal's
    /// default shape.
    pub fn at(position: Position) -> Self {
        Self {
            position: Some(position),
            shape: CursorShape::Default,
        }
    }

    /// An overlay that hides the cursor.
    pub fn hidden() -> Self {
        Self {
            position: None,
            shape: CursorShape::Default,
        }
    }
}

/// The hardware cursor for one frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FrameCursor {
    /// The cell the cursor is moved to; `None` leaves it where the frame's
    /// drawing left it (and it is hidden).
    pub position: Option<Position>,
    /// Whether it is shown (only ever with a `position`). A program may keep
    /// a hidden cursor at its input, which a terminal still uses: an input
    /// method opens its composition there, and a screen reader follows it.
    /// tmux therefore moves the hardware cursor to a pane's hidden cursor as
    /// well, and so does a [`FrameCursor`] built from a pane.
    pub visible: bool,
    /// Its shape. A hidden cursor keeps the shape of whoever owns it, so
    /// the terminal does not switch shapes back and forth while the owner
    /// hides and shows it.
    pub shape: CursorShape,
}

impl FrameCursor {
    /// Decide the frame's cursor. The topmost focused overlay owns it
    /// (`overlay`; the caller passes the one drawn last); otherwise the
    /// focused pane does (`pane`, its cursor and where it is drawn); with
    /// neither, the cursor is hidden in the default shape.
    pub fn resolve(
        overlay: Option<OverlayCursor>,
        pane: Option<(PaneCursor, PaneViewport)>,
    ) -> Self {
        if let Some(overlay) = overlay {
            return Self {
                position: overlay.position,
                visible: overlay.position.is_some(),
                shape: overlay.shape,
            };
        }
        match pane {
            Some((cursor, viewport)) => {
                let position = cursor.placed(viewport);
                Self {
                    position,
                    visible: cursor.visible && position.is_some(),
                    shape: cursor.shape,
                }
            }
            None => Self::default(),
        }
    }

    /// Where ratatui is to show the cursor (`Frame::set_cursor_position`):
    /// the position when the cursor is visible.
    pub fn shown_at(&self) -> Option<Position> {
        self.position.filter(|_| self.visible)
    }

    /// The bytes that move a hidden cursor to its position after the frame
    /// is drawn (CUP, 1-based), since ratatui only positions a cursor it
    /// shows; empty for a visible cursor or one with no position.
    pub fn hidden_placement(&self) -> Vec<u8> {
        match self.position {
            Some(position) if !self.visible => {
                format!("\x1b[{};{}H", position.y + 1, position.x + 1).into_bytes()
            }
            _ => Vec::new(),
        }
    }
}

/// Writes DECSCUSR to the terminal when the frame cursor's shape changes.
///
/// The shape on the terminal is unknown until the first sync (a terminal
/// setup may have set one), so the first sync always writes.
#[derive(Debug, Clone, Default)]
pub struct CursorShapeSync {
    written: Option<CursorShape>,
}

impl CursorShapeSync {
    /// The bytes that select `shape` on the terminal, empty when it is
    /// already selected.
    pub fn sync(&mut self, shape: CursorShape) -> Vec<u8> {
        if self.written == Some(shape) {
            return Vec::new();
        }
        self.written = Some(shape);
        shape.sequence()
    }

    /// The shape last written, if any.
    pub fn written(&self) -> Option<CursorShape> {
        self.written
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn viewport(top_grid_row: i64) -> PaneViewport {
        PaneViewport {
            area: Rect::new(2, 1, 20, 10),
            top_grid_row,
        }
    }

    fn cursor(row: u16, col: u16) -> PaneCursor {
        PaneCursor {
            row,
            col,
            visible: true,
            shape: CursorShape::SteadyUnderline,
        }
    }

    #[test]
    fn decscusr_round_trips_and_ignores_undefined_parameters() {
        for ps in 0..=6 {
            let shape = CursorShape::from_decscusr(ps).expect("defined");
            assert_eq!(shape.decscusr(), ps);
        }
        assert_eq!(CursorShape::from_decscusr(7), None);
        assert_eq!(CursorShape::SteadyBar.sequence(), b"\x1b[6 q");
    }

    #[test]
    fn a_pane_cursor_is_offset_by_the_area_and_the_scroll_position() {
        assert_eq!(cursor(3, 4).placed(viewport(0)), Some(Position::new(6, 4)));
        // Scrolled up by 5 rows: the grid starts 5 rows lower on screen.
        assert_eq!(cursor(3, 4).placed(viewport(-5)), Some(Position::new(6, 9)));
        // Scrolled up so far that the cursor's row is below the area.
        assert_eq!(cursor(3, 4).placed(viewport(-7)), None);
        // A grid taller than the area, bottom-aligned: its top rows are above.
        assert_eq!(cursor(3, 4).placed(viewport(2)), Some(Position::new(6, 2)));
        assert_eq!(cursor(1, 4).placed(viewport(2)), None);
        // A column past the area's width is not drawn.
        assert_eq!(cursor(3, 20).placed(viewport(0)), None);
    }

    #[test]
    fn a_hidden_pane_cursor_is_placed_but_not_shown() {
        let hidden = PaneCursor {
            visible: false,
            ..cursor(3, 4)
        };
        let frame = FrameCursor::resolve(None, Some((hidden, viewport(0))));
        assert_eq!(frame.position, Some(Position::new(6, 4)));
        assert!(!frame.visible);
        assert_eq!(frame.shown_at(), None);
        assert_eq!(frame.hidden_placement(), b"\x1b[5;7H");
        assert_eq!(frame.shape, CursorShape::SteadyUnderline);

        let shown = FrameCursor::resolve(None, Some((cursor(3, 4), viewport(0))));
        assert_eq!(shown.shown_at(), Some(Position::new(6, 4)));
        assert!(shown.hidden_placement().is_empty());

        let scrolled_off = FrameCursor::resolve(None, Some((cursor(3, 4), viewport(-7))));
        assert_eq!((scrolled_off.position, scrolled_off.visible), (None, false));
        assert!(scrolled_off.hidden_placement().is_empty());
    }

    #[test]
    fn a_focused_overlay_owns_the_cursor_and_the_pane_gets_it_back() {
        let pane = Some((cursor(3, 4), viewport(0)));
        let open = FrameCursor::resolve(Some(OverlayCursor::at(Position::new(9, 9))), pane);
        assert_eq!(open.shown_at(), Some(Position::new(9, 9)));
        assert_eq!(open.shape, CursorShape::Default);
        let menu = FrameCursor::resolve(Some(OverlayCursor::hidden()), pane);
        assert_eq!((menu.position, menu.visible), (None, false));
        let closed = FrameCursor::resolve(None, pane);
        assert_eq!(closed.shown_at(), Some(Position::new(6, 4)));
        assert_eq!(closed.shape, CursorShape::SteadyUnderline);
        assert_eq!(FrameCursor::resolve(None, None), FrameCursor::default());
    }

    #[test]
    fn the_shape_is_written_once_per_change() {
        let mut sync = CursorShapeSync::default();
        assert_eq!(sync.sync(CursorShape::Default), b"\x1b[0 q");
        assert!(sync.sync(CursorShape::Default).is_empty());
        assert_eq!(sync.sync(CursorShape::SteadyBar), b"\x1b[6 q");
        assert_eq!(sync.written(), Some(CursorShape::SteadyBar));
    }
}
