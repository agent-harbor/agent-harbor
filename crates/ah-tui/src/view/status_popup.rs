// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The shared status-row popup (`specs/Session-Viewer-Status-Bar.md`
//! SVSB-AREQ11, § The shared status-row popup).
//!
//! Every popup the status row and its leader-mode row open (the context
//! breakdown, the cost popup, the version popup, the account popup, the
//! halts popup, a contributed widget's panel popup and the inbox list) is
//! drawn and driven by [`StatusPopup`]. A popup supplies only its **content**
//! ([`PopupContent`]): its title, its width, its rows (each optionally with a
//! one-row widget drawn over it and a click target), and, when it opens, the
//! keys it acts on besides the shared ones ([`ContentKey`]). Everything else
//! is decided here, the same for every popup:
//!
//! - the frame: an accent border, the title in the top border, one blank
//!   column of padding on each side, the app surface filling the box;
//! - the size and placement: the content's size, clamped to the screen and
//!   to the rows above the anchor, its bottom border on the row above the
//!   anchor, its left edge at the anchor's left edge, moved left to stay on
//!   screen; anchored at the status row's right end when its item is not
//!   drawn ([`popup_rect`]);
//! - the keys: `Esc` closes, `Up`/`Down`/`PgUp`/`PgDn`/`Home`/`End` scroll,
//!   the content's own keys run its actions, every other key does nothing
//!   ([`StatusPopup::handle_key`]);
//! - the scrolling, with `↑` and `↓` in the border while rows are hidden;
//! - the clicks: inside, the content's target under it or nothing; outside,
//!   the popup closes and nothing else happens
//!   ([`StatusPopup::handle_click`]);
//! - the resize and too-small rules: every frame lays the popup out again
//!   for the current screen and the anchor as the frame draws it.
//!
//! The viewers that host popups ([`crate::switchable::SwitchableSession`] and
//! [`crate::viewer::ViewerContextBreakdown`]) hold at most one open
//! [`StatusPopup`], build its content each frame from their view models, find
//! its anchor in the frame's hit zones ([`find_anchor`]), and run the
//! [`PopupAction`]s it hands back.

use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::Line;
use ratatui::widgets::{Paragraph, Sparkline};

use crate::theme::Theme;
use crate::view::hit_test::HitZone;
use crate::view_model::agent_session_model::AgentSessionMouseAction;
use crate::view_model::session_viewer_model::SessionViewerMouseAction;

/// Drawn in the top border's last cell before its right corner while rows
/// are hidden above (§ The shared status-row popup, "Scrolling").
pub const MORE_ABOVE_MARKER: &str = "\u{2191}";
/// Drawn in the bottom border's last cell before its right corner while rows
/// are hidden below.
pub const MORE_BELOW_MARKER: &str = "\u{2193}";

/// Which status-row popup is open. A viewer holds at most one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StatusPopupKind {
    /// The context breakdown (§ Context breakdown), anchored to `N% ctx`.
    ContextBreakdown,
    /// The cost popup (§ Cost popup), anchored to the cost or the spending
    /// rate segment.
    Cost,
    /// The version popup (§ Version popup, SVSB-AREQ12), anchored to the
    /// leader-mode row's version item while that row draws it, and at the
    /// status row's right end otherwise.
    Version,
    /// The account popup (§ Account popup, SVSB-AREQ7), anchored to the
    /// runway segment while the row draws it, and at the status row's right
    /// end otherwise.
    Account,
    /// A contributed widget's panel popup (§ Contributed widgets), anchored
    /// to the widget the row draws at `widget` among its contributed widgets.
    Panel {
        /// The panel's contribution id (`<plugin-id>:<panel-id>`), which its
        /// frames carry.
        contribution_id: String,
        /// The widget's index among the template's contributed widgets, the
        /// index its hit zone carries.
        widget: usize,
    },
    /// The inbox list (operator decision Q1 of 2026-11-21), anchored to the
    /// bell: one row per item waiting on the operator, a highlight the arrows
    /// move, `Enter` going to the highlighted item.
    Inbox,
    /// The halts popup (§ Halts popup, SVSB-AREQ19), anchored to the halts
    /// indicator: the session's non-zero prevented-halt leaves by name with
    /// their counts, then `Open analytics`.
    Halts,
    /// The confirmation before a popup a link from the operating system asked
    /// for opens (`specs/Intents.md` § Deciding, "Asking";
    /// [`crate::view::link_confirmation`]), at the status row's right end.
    LinkConfirmation {
        /// The popup that opens when it is confirmed.
        popup: ah_core::dashboard_wire::ViewerPopup,
    },
}

/// What a content key or a content click target does. The hosting viewer
/// runs it on its view models.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PopupAction {
    /// Ask the context breakdown endpoint again (the context breakdown's `r`).
    RefreshContextBreakdown,
    /// Toggle **Show real cost** (the cost popup's `Space`, `Enter` and its
    /// checkbox).
    ToggleRealCost,
    /// Open the account picker to switch the session's account (the account
    /// popup's **Switch Account** button, its `Enter` and its click target).
    SwitchAccount,
    /// Go to the inbox list's `n`-th item (its `Enter` and its rows' click
    /// targets).
    OpenInboxItem(usize),
    /// Open the host's Session Analytics view (the halts popup's
    /// `Open analytics` row and its `Enter`, SVSB-AREQ19).
    OpenAnalytics,
    /// Confirm a link's popup (the link confirmation's `o` and its confirm
    /// row); ignored for the first 500 ms.
    ConfirmLink,
    /// Cancel a link's popup (the link confirmation's `Enter`, the default,
    /// and its Cancel row).
    CancelLink,
    /// Open the account popup in place of this one (the cost popup's
    /// `Account` row, SVSB-AREQ17).
    OpenAccountPopup,
}

/// A key a popup's content acts on besides the shared ones.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContentKey {
    /// The key, whatever its modifiers.
    pub code: KeyCode,
    /// What it does.
    pub action: PopupAction,
}

/// A one-row widget drawn over a content row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RowWidget {
    /// A sparkline of these values, scaled to their maximum, in the accent
    /// color; its newest values are the rightmost.
    Sparkline(Vec<u64>),
}

/// One row of a popup's content.
#[derive(Debug, Clone, Default)]
pub struct PopupRow {
    /// The row's styled text, at most the content's width.
    pub line: Line<'static>,
    /// A widget drawn over the row, if any.
    pub widget: Option<RowWidget>,
    /// What a click on the row does, if anything.
    pub target: Option<PopupAction>,
}

impl PopupRow {
    /// A row of text with no widget and no target.
    pub fn text(line: Line<'static>) -> Self {
        Self {
            line,
            ..Self::default()
        }
    }
}

/// A popup's body.
#[derive(Debug, Clone)]
pub enum PopupBody {
    /// Rows the shared popup draws, scrolled when there are more than it
    /// shows.
    Rows(Vec<PopupRow>),
    /// A box the content draws itself, at most `rows` tall, after the shared
    /// popup has drawn the frame: the contributed panel popup, which the
    /// plugin renders for the box it gets and which never scrolls.
    Canvas {
        /// The most rows the box takes.
        rows: u16,
    },
}

/// What a popup supplies (§ The shared status-row popup): everything else is
/// the shared popup's.
#[derive(Debug, Clone)]
pub struct PopupContent {
    /// The title, drawn in the top border.
    pub title: String,
    /// The popup's width in columns, border included; it is narrower on a
    /// narrower screen.
    pub width: u16,
    /// The rows, or the box the content draws.
    pub body: PopupBody,
}

impl PopupContent {
    /// The width the content's rows have when the popup is `width` columns
    /// wide: less the border and the padding column on each side.
    pub fn row_width(width: u16) -> usize {
        usize::from(width.saturating_sub(4))
    }

    /// The content's row width on a screen `screen_width` columns wide: what
    /// a content builder lays its rows out for.
    pub fn row_width_on(width: u16, screen_width: u16) -> usize {
        Self::row_width(width.min(screen_width))
    }

    fn row_count(&self) -> usize {
        match &self.body {
            PopupBody::Rows(rows) => rows.len(),
            PopupBody::Canvas { rows } => usize::from(*rows),
        }
    }
}

/// Where an open popup was drawn by the last frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PopupLayout {
    /// The whole popup, border included. A click outside it closes it.
    pub rect: Rect,
    /// The content's box: inside the border and the padding columns. `None`
    /// when the room is too small for the border and one row of content.
    pub body: Option<Rect>,
    /// The first content row shown (the scroll position).
    pub first_row: usize,
    /// How many content rows are shown.
    pub shown_rows: usize,
    /// How many rows the content has.
    pub total_rows: usize,
}

impl PopupLayout {
    /// The highest scroll position: the last row at the popup's bottom.
    fn max_scroll(&self) -> usize {
        self.total_rows.saturating_sub(self.shown_rows)
    }

    /// Whether rows are hidden above the shown ones.
    pub fn more_above(&self) -> bool {
        self.body.is_some() && self.first_row > 0
    }

    /// Whether rows are hidden below the shown ones.
    pub fn more_below(&self) -> bool {
        self.body.is_some() && self.first_row + self.shown_rows < self.total_rows
    }
}

/// What a key did to an open popup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PopupKeyOutcome {
    /// `Esc`: the popup closes; the host drops it.
    Close,
    /// A content key: the host runs the action.
    Action(PopupAction),
    /// A scroll key, or a key nothing uses: the popup took it.
    Taken,
}

/// What a left click did while a popup is open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PopupClickOutcome {
    /// Outside the popup: it closes and nothing else happens; the host drops
    /// it.
    Close,
    /// On a shown content row with a target: the host runs the action.
    Action(PopupAction),
    /// Inside the popup, on nothing.
    Taken,
}

/// The one open status-row popup of a viewer (SVSB-AREQ11).
#[derive(Debug, Clone)]
pub struct StatusPopup {
    kind: StatusPopupKind,
    /// Which of the zones that open this popup it is anchored to: `0` for
    /// the first (and for a popup opened from the keyboard), `1` for the
    /// second (the spending rate, of the cost popup's two segments).
    anchor_index: usize,
    /// The content's own keys.
    keys: &'static [ContentKey],
    /// The scroll position: the first content row shown.
    scroll: usize,
    /// The click targets of the last frame's content, by row.
    targets: Vec<Option<PopupAction>>,
    /// Where the last frame drew it.
    layout: Option<PopupLayout>,
    /// A list popup's highlighted row (the inbox list): `Up`/`Down` move it
    /// instead of scrolling, the scroll follows it, and `Enter` runs its
    /// row's target. `None` for the other popups.
    selected: Option<usize>,
}

impl StatusPopup {
    /// A popup of `kind` opened from the keyboard or from its first segment,
    /// acting on `keys` besides the shared ones.
    pub fn open(kind: StatusPopupKind, keys: &'static [ContentKey]) -> Self {
        Self::open_at(kind, keys, 0)
    }

    /// A popup of `kind` anchored to the `anchor_index`-th of the zones that
    /// open it (the one that was clicked).
    pub fn open_at(
        kind: StatusPopupKind,
        keys: &'static [ContentKey],
        anchor_index: usize,
    ) -> Self {
        Self {
            kind,
            anchor_index,
            keys,
            scroll: 0,
            targets: Vec::new(),
            layout: None,
            selected: None,
        }
    }

    /// A list popup of `kind` (the inbox list): its rows are choices, the
    /// first highlighted; `Up`/`Down` move the highlight, `Enter` runs the
    /// highlighted row's target.
    pub fn open_list(kind: StatusPopupKind) -> Self {
        Self {
            selected: Some(0),
            ..Self::open(kind, &[])
        }
    }

    /// A list popup's highlighted row; `None` for the other popups.
    pub fn selected(&self) -> Option<usize> {
        self.selected
    }

    /// Which popup this is.
    pub fn kind(&self) -> &StatusPopupKind {
        &self.kind
    }

    /// Which of the zones that open it the popup is anchored to.
    pub fn anchor_index(&self) -> usize {
        self.anchor_index
    }

    /// Where the last frame drew it, if a frame has.
    pub fn layout(&self) -> Option<PopupLayout> {
        self.layout
    }

    /// The scroll position: the first content row shown.
    pub fn scroll(&self) -> usize {
        self.scroll
    }

    /// A key while the popup is open: it takes every key
    /// (§ The shared status-row popup, "Focus" and "Keys").
    pub fn handle_key(&mut self, key: &KeyEvent) -> PopupKeyOutcome {
        let shown = self.layout.map_or(0, |layout| layout.shown_rows);
        let max = self.layout.map_or(0, |layout| layout.max_scroll());
        let page = shown.saturating_sub(1).max(1);
        if let Some(selected) = self.selected {
            let last = self.targets.len().saturating_sub(1);
            let moved = match key.code {
                KeyCode::Up => Some(selected.saturating_sub(1)),
                KeyCode::Down => Some((selected + 1).min(last)),
                KeyCode::PageUp => Some(selected.saturating_sub(page)),
                KeyCode::PageDown => Some((selected + page).min(last)),
                KeyCode::Home => Some(0),
                KeyCode::End => Some(last),
                KeyCode::Enter => {
                    return match self.targets.get(selected).copied().flatten() {
                        Some(action) => PopupKeyOutcome::Action(action),
                        None => PopupKeyOutcome::Taken,
                    };
                }
                _ => None,
            };
            if let Some(row) = moved {
                self.selected = Some(row);
                // The scroll follows the highlight.
                if row < self.scroll {
                    self.scroll = row;
                } else if shown > 0 && row >= self.scroll + shown {
                    self.scroll = row + 1 - shown;
                }
                return PopupKeyOutcome::Taken;
            }
        }
        match key.code {
            KeyCode::Esc => return PopupKeyOutcome::Close,
            KeyCode::Up => self.scroll = self.scroll.saturating_sub(1),
            KeyCode::Down => self.scroll = (self.scroll + 1).min(max),
            KeyCode::PageUp => self.scroll = self.scroll.saturating_sub(page),
            KeyCode::PageDown => self.scroll = (self.scroll + page).min(max),
            KeyCode::Home => self.scroll = 0,
            KeyCode::End => self.scroll = max,
            code => {
                if let Some(key) = self.keys.iter().find(|key| key.code == code) {
                    return PopupKeyOutcome::Action(key.action);
                }
            }
        }
        PopupKeyOutcome::Taken
    }

    /// A left click at (`col`, `row`) while the popup is open
    /// (§ The shared status-row popup, "Clicks"). A popup no frame has drawn
    /// yet has no inside, so any click closes it.
    pub fn handle_click(&mut self, col: u16, row: u16) -> PopupClickOutcome {
        let Some(layout) = self.layout else {
            return PopupClickOutcome::Close;
        };
        if !contains(layout.rect, col, row) {
            return PopupClickOutcome::Close;
        }
        let target = layout.body.filter(|body| contains(*body, col, row)).and_then(|body| {
            let index = layout.first_row + usize::from(row - body.y);
            self.targets.get(index).copied().flatten()
        });
        match target {
            Some(action) => PopupClickOutcome::Action(action),
            None => PopupClickOutcome::Taken,
        }
    }

    /// Draw the popup on `area` (the whole screen) for this frame: its frame,
    /// placed by [`popup_rect`] above `anchor` (the cells of its item as this
    /// frame draws them; `None` when the frame does not draw it), and
    /// `content`'s rows from the scroll position, which is moved up only as
    /// far as needed for the last row to be at the popup's bottom or above.
    /// Returns where it was drawn; a [`PopupBody::Canvas`] content draws into
    /// [`PopupLayout::body`] itself.
    pub fn render(
        &mut self,
        frame: &mut Frame<'_>,
        area: Rect,
        anchor: Option<Rect>,
        content: &PopupContent,
        theme: &Theme,
    ) -> PopupLayout {
        let total_rows = content.row_count();
        let rect = popup_rect(area, anchor, content.width, total_rows);
        let border = Style::default().fg(theme.accent).bg(theme.bg);
        let spec = ah_mux_ah::overlay::OverlayBoxSpec {
            border_style: Some(border),
            background: Style::default().bg(theme.bg).fg(theme.text),
            title: Some(Line::from(format!(" {} ", content.title))),
            title_style: Some(border),
            fill_background: true,
            ..ah_mux_ah::overlay::OverlayBoxSpec::new(rect)
        };
        let inner = ah_mux_ah::overlay::render_overlay_box(&spec, frame.buffer_mut());
        // "Too small": the border and one row of one column of content, with
        // its padding columns, must fit; otherwise only the border is drawn.
        let body = (inner.width > 2 && inner.height > 0).then(|| Rect {
            x: inner.x + 1,
            width: inner.width - 2,
            ..inner
        });
        let shown_rows = body.map_or(0, |body| usize::from(body.height).min(total_rows));
        let mut layout = PopupLayout {
            rect,
            body,
            first_row: 0,
            shown_rows,
            total_rows,
        };
        // A canvas never scrolls: it is as tall as the popup lets it be.
        if matches!(content.body, PopupBody::Canvas { .. }) {
            layout.total_rows = shown_rows;
        }
        self.scroll = self.scroll.min(layout.max_scroll());
        layout.first_row = self.scroll;
        self.targets.clear();
        if let PopupBody::Rows(rows) = &content.body {
            // A list's highlight stays on a row as the rows change.
            if let Some(selected) = self.selected.as_mut() {
                *selected = (*selected).min(rows.len().saturating_sub(1));
            }
        }
        if let (Some(body), PopupBody::Rows(rows)) = (body, &content.body) {
            self.targets = rows.iter().map(|row| row.target).collect();
            let shown = &rows[layout.first_row..layout.first_row + shown_rows];
            let highlight = Style::default().fg(theme.bg).bg(theme.accent);
            let lines: Vec<Line<'static>> = shown
                .iter()
                .enumerate()
                .map(|(offset, row)| {
                    if self.selected == Some(layout.first_row + offset) {
                        let mut line = row.line.clone();
                        for span in &mut line.spans {
                            span.style = span.style.patch(highlight);
                        }
                        line.style(highlight)
                    } else {
                        row.line.clone()
                    }
                })
                .collect();
            frame.render_widget(Paragraph::new(lines), body);
            for (offset, row) in shown.iter().enumerate() {
                let Some(RowWidget::Sparkline(values)) = &row.widget else {
                    continue;
                };
                let room = usize::from(body.width);
                let tail = &values[values.len().saturating_sub(room)..];
                frame.render_widget(
                    Sparkline::default()
                        .data(tail)
                        .style(Style::default().fg(theme.accent).bg(theme.bg)),
                    Rect {
                        y: body.y + offset as u16,
                        height: 1,
                        ..body
                    },
                );
            }
        }
        let marker_x = (rect.x + rect.width).saturating_sub(2);
        let buffer = frame.buffer_mut();
        if layout.more_above() {
            if let Some(cell) = buffer.cell_mut((marker_x, rect.y)) {
                cell.set_symbol(MORE_ABOVE_MARKER).set_style(border);
            }
        }
        if layout.more_below() {
            if let Some(cell) = buffer.cell_mut((marker_x, rect.y + rect.height - 1)) {
                cell.set_symbol(MORE_BELOW_MARKER).set_style(border);
            }
        }
        self.layout = Some(layout);
        layout
    }
}

/// The popup's box on `area` (the whole screen) for content `width` columns
/// wide (border included) with `rows` rows (§ The shared status-row popup,
/// "Size", "Placement" and "The anchor"):
///
/// - it is `width` wide, at most the screen's width, and `rows` plus 2 tall,
///   at most the rows from the top of the screen to the anchor's row;
/// - its bottom border is on the row above the anchor's row;
/// - its left edge is at the anchor's left edge, moved left as far as needed
///   to keep its right edge on the screen, never left of its first column;
/// - with no anchor (the frame does not draw the item) the anchor is the
///   status row's right end: the bottom row of `area`, and the popup's right
///   edge at the screen's right edge.
pub fn popup_rect(area: Rect, anchor: Option<Rect>, width: u16, rows: usize) -> Rect {
    let width = width.min(area.width);
    let right_end = area.x + area.width.saturating_sub(width);
    let (anchor_row, left) = match anchor {
        Some(anchor) => (anchor.y, anchor.x),
        None => (area.y + area.height.saturating_sub(1), right_end),
    };
    let anchor_row = anchor_row.clamp(area.y, area.y + area.height.saturating_sub(1));
    let room = anchor_row - area.y;
    let height = u16::try_from(rows.saturating_add(2)).unwrap_or(u16::MAX).min(room);
    Rect {
        x: left.min(right_end).max(area.x),
        y: anchor_row - height,
        width,
        height,
    }
}

/// A status row action that opens a status-row popup: the hit zones the
/// anchor is looked up in.
pub trait OpensStatusPopup {
    /// Whether a click on a zone of this action opens `kind`.
    fn opens(&self, kind: &StatusPopupKind) -> bool;
}

impl OpensStatusPopup for SessionViewerMouseAction {
    fn opens(&self, kind: &StatusPopupKind) -> bool {
        match (self, kind) {
            (Self::OpenContextBreakdown, StatusPopupKind::ContextBreakdown) => true,
            (Self::OpenCostPopup, StatusPopupKind::Cost) => true,
            (Self::OpenVersionPopup, StatusPopupKind::Version) => true,
            (Self::OpenAccountPopup, StatusPopupKind::Account) => true,
            (Self::OpenInbox, StatusPopupKind::Inbox) => true,
            (Self::OpenHaltsPopup, StatusPopupKind::Halts) => true,
            (Self::ContributedWidget(index), StatusPopupKind::Panel { widget, .. }) => {
                index == widget
            }
            _ => false,
        }
    }
}

/// The Agent Activity view draws no version item (leader mode changes no row
/// there), so nothing in its row opens the version popup.
impl OpensStatusPopup for AgentSessionMouseAction {
    fn opens(&self, kind: &StatusPopupKind) -> bool {
        match (self, kind) {
            (Self::OpenContextBreakdown, StatusPopupKind::ContextBreakdown) => true,
            (Self::OpenCostPopup, StatusPopupKind::Cost) => true,
            (Self::OpenAccountPopup, StatusPopupKind::Account) => true,
            (Self::OpenInbox, StatusPopupKind::Inbox) => true,
            (Self::OpenHaltsPopup, StatusPopupKind::Halts) => true,
            (Self::ContributedWidget(index), StatusPopupKind::Panel { widget, .. }) => {
                index == widget
            }
            _ => false,
        }
    }
}

/// The anchor of `popup` in a frame whose hit zones are `zones`: the cells of
/// the `anchor_index`-th zone that opens it, or `None` when the frame does not
/// draw it (§ The shared status-row popup, "The anchor").
pub fn find_anchor<A: OpensStatusPopup>(zones: &[HitZone<A>], popup: &StatusPopup) -> Option<Rect> {
    zones
        .iter()
        .filter(|zone| zone.action.opens(popup.kind()))
        .nth(popup.anchor_index())
        .map(|zone| zone.rect)
}

/// Which of the zones that open `kind` the clicked cells `clicked` are: the
/// index [`StatusPopup::open_at`] takes.
pub fn anchor_index_of<A: OpensStatusPopup>(
    zones: &[HitZone<A>],
    kind: &StatusPopupKind,
    clicked: Rect,
) -> usize {
    zones
        .iter()
        .filter(|zone| zone.action.opens(kind))
        .position(|zone| zone.rect == clicked)
        .unwrap_or(0)
}

/// What the status row's popups read from the hosting view besides its usage
/// source and its contributed widgets: the version popup's model, and the
/// published prevented-halt leaves the halts popup lists.
#[derive(Debug, Clone, Copy, Default)]
pub struct PopupModels<'a> {
    /// The view's version model; a view without one gets the version popup
    /// of a model with no sources.
    pub versions: Option<&'a crate::view_model::version_popup::VersionPopupModel>,
    /// The non-zero leaves of the session's published prevented-halts level,
    /// as the view model holds them
    /// ([`crate::view_model::session_indicators::SessionIndicatorsViewModel::halts_leaves`]).
    pub halts_leaves: &'a [ah_domain_types::PreventedHaltLeafCount],
}

/// The content of the status row's popup `kind` this frame, on a screen
/// `screen_width` columns wide: the context breakdown and the cost popup from
/// the view's usage source `usage`, a panel popup from the contributed
/// widgets' host `widgets`, the version popup from the view's version model
/// (`models.versions`, and `usage` for the model), the halts popup from the
/// published leaves (`models.halts_leaves`). Every viewer that hosts the
/// popups builds their content here, so each popup has the same content in
/// every view; the attach viewer, which draws no ratatui frame, builds the
/// version popup's the same way and writes its cells
/// (`crates/ah-cli/src/attach_chrome.rs`).
pub fn status_popup_content(
    kind: &StatusPopupKind,
    usage: &crate::view_model::context_breakdown::SessionUsage,
    widgets: &crate::status_widgets::StatusWidgetHost,
    models: PopupModels<'_>,
    screen_width: u16,
    theme: &Theme,
) -> PopupContent {
    match kind {
        StatusPopupKind::ContextBreakdown => {
            crate::view::context_breakdown::context_popup_content(usage, screen_width, theme)
        }
        StatusPopupKind::Cost => crate::view::cost_popup::cost_popup_content(
            &crate::view_model::cost_popup::CostPopupViewModel::from_usage(usage),
            screen_width,
            theme,
        ),
        StatusPopupKind::Version => match models.versions {
            Some(versions) => crate::view::version_popup::version_popup_content(
                versions,
                usage,
                screen_width,
                theme,
            ),
            None => crate::view::version_popup::version_popup_content(
                &crate::view_model::version_popup::VersionPopupModel::default(),
                usage,
                screen_width,
                theme,
            ),
        },
        StatusPopupKind::Account => {
            crate::view::account_popup::account_popup_content(usage, screen_width, theme)
        }
        StatusPopupKind::Panel {
            contribution_id, ..
        } => widgets.panel_content(contribution_id),
        // The host that holds the inbox source builds the list
        // ([`crate::view::inbox_popup::inbox_popup_content`]); a viewer with
        // no inbox has nothing to list.
        StatusPopupKind::Inbox => {
            crate::view::inbox_popup::inbox_popup_content(&[], screen_width, theme)
        }
        StatusPopupKind::Halts => {
            crate::view::halts_popup::halts_popup_content(models.halts_leaves, screen_width, theme)
        }
        StatusPopupKind::LinkConfirmation { popup } => {
            crate::view::link_confirmation::link_confirmation_content(*popup, theme)
        }
    }
}

/// Draw `popup` for this frame with its content ([`status_popup_content`]),
/// above `anchor`; a panel popup's plugin frame is composited into the
/// content box the shared popup laid out. Returns where it was drawn.
pub fn render_status_popup(
    frame: &mut Frame<'_>,
    popup: &mut StatusPopup,
    anchor: Option<Rect>,
    usage: &crate::view_model::context_breakdown::SessionUsage,
    widgets: &mut crate::status_widgets::StatusWidgetHost,
    models: PopupModels<'_>,
    theme: &Theme,
) -> PopupLayout {
    let area = frame.area();
    let content = status_popup_content(popup.kind(), usage, widgets, models, area.width, theme);
    let layout = popup.render(frame, area, anchor, &content, theme);
    if let (
        StatusPopupKind::Panel {
            contribution_id, ..
        },
        Some(body),
    ) = (popup.kind(), layout.body)
    {
        widgets.draw_panel(contribution_id, body, frame.buffer_mut(), theme);
    }
    layout
}

fn contains(rect: Rect, col: u16, row: u16) -> bool {
    col >= rect.x && col < rect.x + rect.width && row >= rect.y && row < rect.y + rect.height
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Placement (§ The shared status-row popup): above the anchor, left
    /// edges aligned, clamped at the right and left screen edges, at the
    /// row's right end without an anchor, and no taller than the room above.
    #[test]
    fn the_box_sits_above_its_anchor_and_stays_on_screen() {
        let area = Rect::new(0, 0, 120, 40);
        assert_eq!(
            popup_rect(area, Some(Rect::new(10, 39, 6, 1)), 48, 5),
            Rect::new(10, 32, 48, 7)
        );
        assert_eq!(
            popup_rect(area, Some(Rect::new(110, 39, 6, 1)), 48, 5),
            Rect::new(72, 32, 48, 7),
            "moved left to keep the right edge on screen"
        );
        assert_eq!(
            popup_rect(Rect::new(0, 0, 30, 40), Some(Rect::new(5, 39, 6, 1)), 48, 5),
            Rect::new(0, 32, 30, 7),
            "never wider than the screen, never left of its first column"
        );
        assert_eq!(
            popup_rect(area, None, 48, 5),
            Rect::new(72, 32, 48, 7),
            "the row's right end"
        );
        assert_eq!(
            popup_rect(area, Some(Rect::new(10, 39, 6, 1)), 48, 100),
            Rect::new(10, 0, 48, 39),
            "no taller than the rows above the anchor"
        );
        assert_eq!(
            popup_rect(Rect::new(0, 0, 40, 1), None, 48, 5).height,
            0,
            "no room at all"
        );
    }
}
