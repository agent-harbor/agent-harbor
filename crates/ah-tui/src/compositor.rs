// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Consolidated view-composition layer for the session viewer
//! (Session-Viewer-UI-Extensions M3).
//!
//! The session viewer is a **self-contained Ratatui surface** that composes its
//! on-screen layout — split panes, full-screen views, and floating popups —
//! directly from [`ah_mux_ah`]'s building blocks:
//!
//! - state-carrying types: [`ah_mux_ah::pane::AhPane`] /
//!   [`ah_mux_ah::terminal_state::TerminalState`];
//! - the split/layout tree: [`ah_mux_ah::layout::LayoutNode`] /
//!   [`ah_mux_ah::layout::SplitDirection`];
//! - the render helpers: [`ah_mux_ah::render::render_pane_with_border`] /
//!   [`render_terminal_state`](ah_mux_ah::render::render_terminal_state);
//! - the floating-overlay building block added in M3:
//!   [`ah_mux_ah::overlay::FloatingOverlay`] /
//!   [`render_floating_overlay`](ah_mux_ah::overlay::render_floating_overlay).
//!
//! It does **not** drive the AH-agnostic [`ah_mux_core::Multiplexer`] trait; the
//! trait is for backend adapters, while the viewer composes the concrete
//! building blocks itself. Splits, popups, focus and z-order are implemented
//! **once** here and reused by every feature that stacks something on the
//! viewer: the two switchable primary views (M2), the tool-execution follower
//! panes (`show-sandbox-execution` / `Ctrl+Shift+T`), and — once built on this
//! layer later — the editor split and the click-to-open disambiguation popup
//! (M5). How a new pane is laid out reuses the existing `SplitMode` algorithm
//! ([`ah_tui_multiplexer::view_placement_for_split_mode`]: `none` = full-screen,
//! else split) rather than a parallel scheme.
//!
//! Each frame is drawn in ordered passes — pane content (bottom), viewer chrome
//! (status bar / footer), then an **overlay pass** that draws popups and the
//! status-bar sub-menu on top of the pane content. [`ViewCompositor::render_layer`]
//! performs the hosted-pane + overlay passes; the primary view and chrome are
//! drawn by the viewer just before it.

use ah_domain_types::SplitMode;
use ah_mux_ah::cursor::{FrameCursor, PaneViewport};
use ah_mux_ah::layout::LayoutNode;
use ah_mux_ah::overlay::{FloatingOverlay, OverlayStyle, render_floating_overlay};
use ah_mux_ah::pane::AhPane;
use ah_mux_ah::render::{BorderStyle, render_pane_with_border, render_terminal_state};
use ah_tui_multiplexer::{ViewPlacement, view_placement_for_split_mode};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::widgets::{Block, Borders};

/// Layout-tree id used for the primary (active) session view leaf.
const PRIMARY_ID: &str = "__ah_primary__";

/// A view hosted inside the session viewer's own surface, composed from
/// `ah-mux-ah` building blocks. This backs the in-viewer editor split / opened
/// file (M5) and the tool-execution follower panes.
pub struct HostedView {
    /// Stable identifier (opened-file path, `execution-id`, …).
    pub id: String,
    /// Human-readable title (shown in the switcher / pane border).
    pub title: String,
    /// The pane content — an `ah-mux-ah` building block (vt100 → ratatui).
    pub pane: AhPane,
    /// Where the view is laid out, from the shared `SplitMode` algorithm.
    pub placement: ViewPlacement,
    /// Whether the pane hosts a **live process in its own PTY** (the M5
    /// click-to-open editor) that must be pumped (`read_and_process`) and driven
    /// by keystrokes, versus a **read-only** byte-fed snapshot (the M3
    /// tool-execution follower / a static file preview). Only interactive views
    /// participate in the production loop's PTY pump + input/resize routing; the
    /// read-only case renders exactly as before (snapshot parity).
    pub interactive: bool,
    /// The process has exited and the PTY has reached EOF, but its final terminal
    /// state has not necessarily been presented yet. Keeping this separate from
    /// child state prevents a fast command from being removed in the same event
    /// loop turn that drains its last output.
    exit_observed: bool,
    /// A composed frame has presented the terminal state captured at exit. Only
    /// after this becomes true may the production pump remove the hosted view.
    final_frame_rendered: bool,
}

/// Result of pumping the interactive hosted panes' PTYs one round
/// ([`ViewCompositor::pump_interactive_panes`]).
#[derive(Debug, Default)]
pub struct InteractivePumpOutcome {
    /// At least one pane produced output that was folded into its terminal state
    /// (the caller should redraw).
    pub had_output: bool,
    /// At least one pane reached EOF and needs a composed frame before removal.
    pub final_frame_pending: bool,
    /// Ids of interactive views whose child process has exited (the caller should
    /// close them and return focus to the session view).
    pub exited: Vec<String>,
}

/// Resolved rectangles for one composed frame.
#[derive(Debug, Clone, Default)]
pub struct CompositorLayout {
    /// Rectangle for the primary (active) view, or `None` when a full-screen
    /// hosted view is in front and the primary is hidden underneath.
    pub primary: Option<Rect>,
    /// `id` → rectangle for each hosted split view (excludes a front
    /// full-screen view, reported via [`Self::full_screen_front`]).
    pub splits: Vec<(String, Rect)>,
    /// The id and rectangle of the front full-screen hosted view, if any.
    pub full_screen_front: Option<(String, Rect)>,
}

/// The single view-composition layer. Owns the hosted views and the overlay
/// stack, computes layout from the shared `SplitMode` algorithm, and performs
/// the hosted-pane + overlay rendering passes.
pub struct ViewCompositor {
    hosted: Vec<HostedView>,
    /// Index into `hosted` that currently has focus (for the split borders).
    focused_hosted: Option<usize>,
    overlays: Vec<FloatingOverlay>,
    border_style: BorderStyle,
    overlay_style: OverlayStyle,
}

impl Default for ViewCompositor {
    fn default() -> Self {
        Self::new()
    }
}

impl ViewCompositor {
    /// A fresh compositor with no hosted views and no overlays.
    pub fn new() -> Self {
        Self {
            hosted: Vec::new(),
            focused_hosted: None,
            overlays: Vec::new(),
            border_style: BorderStyle::default(),
            overlay_style: OverlayStyle::default(),
        }
    }

    // ── Hosted views ──────────────────────────────────────────────────────

    /// Host a view laid out per `split_mode` (the shared session-launcher
    /// algorithm: `none` = full-screen, else split). Returns the view id.
    pub fn host_view(
        &mut self,
        id: impl Into<String>,
        title: impl Into<String>,
        pane: AhPane,
        split_mode: SplitMode,
    ) -> String {
        self.host_view_inner(id, title, pane, split_mode, false)
    }

    /// Host an **interactive** view — a pane running a live process in its own
    /// PTY (the M5 click-to-open editor). Unlike [`Self::host_view`] (read-only,
    /// byte-fed), an interactive view is pumped by
    /// [`Self::pump_interactive_panes`] and receives keystrokes/resizes while
    /// focused. Returns the view id.
    pub fn host_interactive_view(
        &mut self,
        id: impl Into<String>,
        title: impl Into<String>,
        pane: AhPane,
        split_mode: SplitMode,
    ) -> String {
        self.host_view_inner(id, title, pane, split_mode, true)
    }

    fn host_view_inner(
        &mut self,
        id: impl Into<String>,
        title: impl Into<String>,
        pane: AhPane,
        split_mode: SplitMode,
        interactive: bool,
    ) -> String {
        let placement = view_placement_for_split_mode(split_mode);
        let id = id.into();
        self.hosted.push(HostedView {
            id: id.clone(),
            title: title.into(),
            pane,
            placement,
            interactive,
            exit_observed: false,
            final_frame_rendered: false,
        });
        // Newly hosted view takes focus.
        self.focused_hosted = Some(self.hosted.len() - 1);
        id
    }

    /// Close (remove) a hosted view; layout restores to whatever remains.
    /// Returns `true` if a view was removed.
    pub fn close_view(&mut self, id: &str) -> bool {
        if let Some(pos) = self.hosted.iter().position(|h| h.id == id) {
            self.hosted.remove(pos);
            self.focused_hosted = if self.hosted.is_empty() {
                None
            } else {
                Some(self.hosted.len() - 1)
            };
            true
        } else {
            false
        }
    }

    /// All hosted views.
    pub fn hosted(&self) -> &[HostedView] {
        &self.hosted
    }

    /// Number of hosted views.
    pub fn hosted_len(&self) -> usize {
        self.hosted.len()
    }

    /// Immutable access to a hosted view's pane (an `ah-mux-ah` building block).
    pub fn hosted_pane(&self, id: &str) -> Option<&AhPane> {
        self.hosted.iter().find(|h| h.id == id).map(|h| &h.pane)
    }

    /// Mutable access to a hosted view's pane (e.g. to feed it PTY bytes).
    pub fn hosted_pane_mut(&mut self, id: &str) -> Option<&mut AhPane> {
        self.hosted.iter_mut().find(|h| h.id == id).map(|h| &mut h.pane)
    }

    /// Whether any hosted view is a split (co-visible beside the primary).
    pub fn has_split(&self) -> bool {
        self.hosted.iter().any(|h| !h.placement.is_full_screen())
    }

    /// Whether a full-screen hosted view is in front (primary hidden).
    pub fn has_full_screen_front(&self) -> bool {
        self.front_full_screen_index().is_some()
    }

    /// The last-hosted full-screen view is the one in front.
    fn front_full_screen_index(&self) -> Option<usize> {
        self.hosted
            .iter()
            .enumerate()
            .rev()
            .find(|(_, h)| h.placement.is_full_screen())
            .map(|(i, _)| i)
    }

    /// Focus a hosted view by id (for split-border rendering / input routing).
    pub fn focus_view(&mut self, id: &str) -> bool {
        if let Some(pos) = self.hosted.iter().position(|h| h.id == id) {
            self.focused_hosted = Some(pos);
            true
        } else {
            false
        }
    }

    /// Bring a hosted view to the front and focus it: it moves to the end
    /// of the hosting order, so a full-screen view is the one in front
    /// ([`Self::has_full_screen_front`]) and a split view is drawn last.
    /// Returns `false` when no view has that id.
    pub fn raise_view(&mut self, id: &str) -> bool {
        let Some(pos) = self.hosted.iter().position(|h| h.id == id) else {
            return false;
        };
        let view = self.hosted.remove(pos);
        self.hosted.push(view);
        self.focused_hosted = Some(self.hosted.len() - 1);
        true
    }

    // ── Interactive (live-PTY) hosted panes ───────────────────────────────

    /// Whether the currently-focused hosted view is an interactive editor pane
    /// whose child is still running — the gate for routing keystrokes to it
    /// instead of the session viewer.
    pub fn has_interactive_focus(&self) -> bool {
        self.focused_hosted
            .and_then(|i| self.hosted.get(i))
            .map(|h| h.interactive && h.pane.is_running())
            .unwrap_or(false)
    }

    /// The hardware cursor while a live interactive hosted pane has the focus
    /// (`specs/ah-agent-record.md` §6.0.6 CUR-AREQ2): that pane's program's
    /// cursor, in the rectangle [`Self::render_layer`] draws it in for
    /// `area` (inside the border of a split, the whole area when it is in
    /// front full-screen). `None` while no such pane has the focus.
    pub fn focused_pane_cursor(&self, area: Rect) -> Option<FrameCursor> {
        if !self.has_interactive_focus() {
            return None;
        }
        let view = self.hosted.get(self.focused_hosted?)?;
        let layout = self.compute_layout(area);
        let content = match &layout.full_screen_front {
            Some((id, rect)) if *id == view.id => *rect,
            // Another view is in front of the focused one: it is not drawn.
            Some(_) => return Some(FrameCursor::default()),
            None => {
                let (_, rect) = layout.splits.iter().find(|(id, _)| *id == view.id)?;
                Block::default().borders(Borders::ALL).inner(*rect)
            }
        };
        let viewport = PaneViewport {
            area: content,
            top_grid_row: 0,
        };
        Some(FrameCursor::resolve(
            None,
            Some((view.pane.terminal_state().pane_cursor(), viewport)),
        ))
    }

    /// The focused hosted view's pane when it is a live interactive editor
    /// (for `pane.write` input routing); `None` otherwise.
    pub fn focused_interactive_pane_mut(&mut self) -> Option<&mut AhPane> {
        let idx = self.focused_hosted?;
        let h = self.hosted.get_mut(idx)?;
        if h.interactive && h.pane.is_running() {
            Some(&mut h.pane)
        } else {
            None
        }
    }

    /// Non-blockingly drain every interactive hosted pane's PTY into its terminal
    /// state, reap exited children, and report which views ended. Read-only
    /// (follower / preview) views are untouched, so this is a cheap no-op when no
    /// editor pane is open. Does **not** remove exited views — the caller closes
    /// them (so it can also drop the switcher entry / restore focus).
    pub fn pump_interactive_panes(&mut self) -> InteractivePumpOutcome {
        let mut outcome = InteractivePumpOutcome::default();
        for h in &mut self.hosted {
            if !h.interactive {
                continue;
            }
            if h.pane.has_pty() {
                // Drain all currently available output even after child exit:
                // process status and final PTY delivery are independent events.
                loop {
                    match h.pane.read_and_process() {
                        Ok(n) if n > 0 => outcome.had_output = true,
                        _ => break,
                    }
                }
            }
            h.pane.check_child_status();
            if h.pane.output_drain_complete() {
                if h.final_frame_rendered {
                    outcome.exited.push(h.id.clone());
                } else if !h.exit_observed {
                    h.exit_observed = true;
                    outcome.final_frame_pending = true;
                }
            }
        }
        outcome
    }

    /// Propagate a terminal resize to the interactive hosted panes so the live
    /// editor's PTY tracks the on-screen geometry. Full-screen views take the
    /// whole area; split views take the bordered inner area.
    pub fn resize_interactive_panes(&mut self, area: Rect) {
        let layout = self.compute_layout(area);
        for h in self.hosted.iter_mut().filter(|h| h.interactive) {
            let rect =
                if layout.full_screen_front.as_ref().map(|(id, _)| id == &h.id).unwrap_or(false) {
                    layout.full_screen_front.as_ref().map(|(_, r)| *r)
                } else {
                    layout.splits.iter().find(|(id, _)| id == &h.id).map(|(_, r)| *r)
                };
            if let Some(rect) = rect {
                // Full-screen renders with no border; splits inset a 1-cell border
                // (see `render_pane_with_border` / `render_layer`).
                let (cols, rows) = if h.placement.is_full_screen() {
                    (rect.width, rect.height)
                } else {
                    (
                        rect.width.saturating_sub(2).max(1),
                        rect.height.saturating_sub(2).max(1),
                    )
                };
                let _ = h.pane.resize(cols, rows);
            }
        }
    }

    // ── Layout (reuses the shared SplitMode algorithm) ────────────────────

    /// Resolve rectangles for `area`. When a full-screen hosted view is in
    /// front, it takes the whole area and the primary is hidden. Otherwise the
    /// primary and each split view are laid out with `ah-mux-ah`'s layout tree.
    pub fn compute_layout(&self, area: Rect) -> CompositorLayout {
        // A front full-screen view hides everything beneath it.
        if let Some(front) = self.front_full_screen_index() {
            return CompositorLayout {
                primary: None,
                splits: Vec::new(),
                full_screen_front: Some((self.hosted[front].id.clone(), area)),
            };
        }

        let splits: Vec<&HostedView> =
            self.hosted.iter().filter(|h| !h.placement.is_full_screen()).collect();

        if splits.is_empty() {
            return CompositorLayout {
                primary: Some(area),
                splits: Vec::new(),
                full_screen_front: None,
            };
        }

        // Build the split tree from ah-mux-ah's layout building block, chaining
        // each split off the last one so the primary keeps a real leaf.
        let mut layout = LayoutNode::new_pane(PRIMARY_ID.to_string());
        let mut anchor = PRIMARY_ID.to_string();
        for h in &splits {
            let dir = h
                .placement
                .split_direction()
                .map(Into::into)
                .unwrap_or(ah_mux_ah::layout::SplitDirection::Horizontal);
            layout.split_pane(&anchor, dir, h.id.clone());
            anchor = h.id.clone();
        }
        layout.calculate_layout(area);

        let primary = layout.get_pane_rect(PRIMARY_ID);
        let split_rects = splits
            .iter()
            .filter_map(|h| layout.get_pane_rect(&h.id).map(|r| (h.id.clone(), r)))
            .collect();

        CompositorLayout {
            primary,
            splits: split_rects,
            full_screen_front: None,
        }
    }

    // ── Overlays ──────────────────────────────────────────────────────────

    /// Push a floating overlay onto the overlay stack (drawn in the overlay
    /// pass, on top of pane content). Higher `z_index` is drawn later.
    pub fn push_overlay(&mut self, overlay: FloatingOverlay) {
        self.overlays.push(overlay);
    }

    /// Dismiss (hide) the top-most visible overlay — `keys:dismiss-overlay`.
    /// Returns `true` if an overlay was dismissed.
    pub fn dismiss_top_overlay(&mut self) -> bool {
        if let Some(overlay) = self.overlays.iter_mut().rev().find(|o| o.is_visible()) {
            overlay.dismiss();
            true
        } else {
            false
        }
    }

    /// Remove all dismissed overlays from the stack.
    pub fn prune_overlays(&mut self) {
        self.overlays.retain(|o| o.is_visible());
    }

    /// Remove every overlay with the given id (so a re-opened popup, e.g. the
    /// status-bar view switcher, replaces its previous instance rather than
    /// stacking duplicates). Returns `true` when at least one was removed.
    pub fn remove_overlay(&mut self, id: &str) -> bool {
        let before = self.overlays.len();
        self.overlays.retain(|o| o.id != id);
        self.overlays.len() != before
    }

    /// All overlays (including dismissed ones still on the stack).
    pub fn overlays(&self) -> &[FloatingOverlay] {
        &self.overlays
    }

    /// Mutable access to the overlay with the given id (e.g. to move the
    /// selection in a disambiguation popup).
    pub fn overlay_mut(&mut self, id: &str) -> Option<&mut FloatingOverlay> {
        self.overlays.iter_mut().find(|o| o.id == id)
    }

    /// Whether any overlay is currently visible.
    pub fn has_visible_overlay(&self) -> bool {
        self.overlays.iter().any(|o| o.is_visible())
    }

    /// Whether the compositor has anything to draw over the primary view
    /// (a hosted view or a visible overlay). When `false`, the viewer can skip
    /// the whole layered pass and render the primary exactly as before.
    pub fn needs_layer(&self) -> bool {
        !self.hosted.is_empty() || self.has_visible_overlay()
    }

    // ── Rendering passes ──────────────────────────────────────────────────

    /// Draw the hosted-pane pass and the overlay pass on top of `buf`, which
    /// already holds the primary view content and viewer chrome.
    ///
    /// - A front full-screen hosted view covers `area` entirely.
    /// - Otherwise each split view paints its own rectangle beside the primary.
    /// - Finally every visible overlay is drawn z-topmost (in `z_index` order),
    ///   overwriting the pane cells underneath.
    pub fn render_layer(&mut self, area: Rect, buf: &mut Buffer, primary_focused: bool) {
        let layout = self.compute_layout(area);

        if let Some((id, rect)) = &layout.full_screen_front {
            if let Some(view) = self.hosted.iter_mut().find(|h| &h.id == id) {
                render_terminal_state(view.pane.terminal_state(), *rect, buf);
                if view.exit_observed {
                    view.final_frame_rendered = true;
                }
            }
        } else {
            for (id, rect) in &layout.splits {
                if let Some((idx, view)) =
                    self.hosted.iter_mut().enumerate().find(|(_, h)| &h.id == id)
                {
                    let focused = !primary_focused && self.focused_hosted == Some(idx);
                    render_pane_with_border(&view.pane, *rect, buf, focused, &self.border_style);
                    if view.exit_observed {
                        view.final_frame_rendered = true;
                    }
                }
            }
        }

        // Overlay pass — draw popups / sub-menus on top, ordered by z_index.
        let mut ordered: Vec<&FloatingOverlay> = self.overlays.iter().collect();
        ordered.sort_by_key(|o| o.z_index);
        for overlay in ordered {
            render_floating_overlay(overlay, buf, &self.overlay_style);
        }
    }
}

// ── Status-bar view switcher ───────────────────────────────────────────────

/// Which composed view a switcher entry refers to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ViewRef {
    /// The native vt100 SessionViewer (M2).
    PrimaryNative,
    /// The Agent Activity timeline (M2).
    PrimaryActivity,
    /// A hosted view (opened file / follower pane) by id.
    Hosted(String),
}

/// One entry in the status-bar view switcher.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwitcherEntry {
    /// Display label.
    pub label: String,
    /// The view this entry selects.
    pub view: ViewRef,
}

/// The status-bar view switcher: shows the current view and cycles/selects among
/// the session's primary views and opened files.
///
/// It **generalizes** the M2 Native ⇄ Activity toggle: with no files open it is
/// exactly that two-way toggle; as full-screen views/files are opened it grows
/// into the full list. The same switcher governs the tool-execution follower
/// panes, which are hosted views on the compositor.
pub struct ViewSwitcher {
    entries: Vec<SwitcherEntry>,
    current: usize,
}

impl ViewSwitcher {
    /// Build the switcher with just the two primary views, `active` in front.
    pub fn primary(active_is_activity: bool) -> Self {
        let entries = vec![
            SwitcherEntry {
                label: "Native".to_string(),
                view: ViewRef::PrimaryNative,
            },
            SwitcherEntry {
                label: "Activity".to_string(),
                view: ViewRef::PrimaryActivity,
            },
        ];
        Self {
            entries,
            current: if active_is_activity { 1 } else { 0 },
        }
    }

    /// Build the switcher with only the Agent Activity primary view — used for
    /// structured-only sessions that have **no** native third-party TUI to switch
    /// to (e.g. the ACP interactive path, which seeds no recorded PTY). Without a
    /// `PrimaryNative` entry the F6 view-switcher cycle can never land on the empty
    /// native view, and the M2 Native ⇄ Activity toggle has nothing to flip to.
    pub fn activity_only() -> Self {
        Self {
            entries: vec![SwitcherEntry {
                label: "Activity".to_string(),
                view: ViewRef::PrimaryActivity,
            }],
            current: 0,
        }
    }

    /// Number of views in the switcher.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the switcher is empty (never, in practice).
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The switcher entries (primary views + opened files), in order.
    pub fn entries(&self) -> &[SwitcherEntry] {
        &self.entries
    }

    /// The index of the currently displayed view.
    pub fn current_index(&self) -> usize {
        self.current
    }

    /// The label of the currently displayed view.
    pub fn current_label(&self) -> &str {
        self.entries.get(self.current).map(|e| e.label.as_str()).unwrap_or("")
    }

    /// The currently displayed view.
    pub fn current_view(&self) -> Option<&ViewRef> {
        self.entries.get(self.current).map(|e| &e.view)
    }

    /// Move to the next view (wrapping) and return it.
    pub fn cycle_next(&mut self) -> Option<&ViewRef> {
        if self.entries.is_empty() {
            return None;
        }
        self.current = (self.current + 1) % self.entries.len();
        self.current_view()
    }

    /// Move to the previous view (wrapping) and return it.
    pub fn cycle_prev(&mut self) -> Option<&ViewRef> {
        if self.entries.is_empty() {
            return None;
        }
        self.current = (self.current + self.entries.len() - 1) % self.entries.len();
        self.current_view()
    }

    /// Select a view by index; returns `false` when out of range.
    pub fn select(&mut self, index: usize) -> bool {
        if index < self.entries.len() {
            self.current = index;
            true
        } else {
            false
        }
    }

    /// Select the entry matching `view`, if present.
    pub fn select_view(&mut self, view: &ViewRef) -> bool {
        if let Some(pos) = self.entries.iter().position(|e| &e.view == view) {
            self.current = pos;
            true
        } else {
            false
        }
    }

    /// Sync the switcher's current entry to the active primary UI (called when
    /// the M2 Native ⇄ Activity toggle flips outside the switcher).
    pub fn set_active_primary(&mut self, active_is_activity: bool) {
        let target = if active_is_activity {
            ViewRef::PrimaryActivity
        } else {
            ViewRef::PrimaryNative
        };
        self.select_view(&target);
    }

    /// Add an opened-file / hosted view (keeps the current selection).
    pub fn add_view(&mut self, label: impl Into<String>, view: ViewRef) {
        if self.entries.iter().any(|e| e.view == view) {
            return;
        }
        self.entries.push(SwitcherEntry {
            label: label.into(),
            view,
        });
    }

    /// Remove a hosted view; adjusts the current index so it stays in range.
    pub fn remove_view(&mut self, view: &ViewRef) -> bool {
        if let Some(pos) = self.entries.iter().position(|e| &e.view == view) {
            self.entries.remove(pos);
            if self.current >= self.entries.len() {
                self.current = self.entries.len().saturating_sub(1);
            } else if self.current > pos {
                self.current -= 1;
            }
            true
        } else {
            false
        }
    }

    /// Build the click-opened sub-menu popup (an `ah-mux-ah` floating overlay)
    /// listing the views, with the active one marked. It is anchored to expand
    /// **upward** from the status bar at the bottom of `area`.
    pub fn build_submenu(&self, area: Rect) -> FloatingOverlay {
        let labels: Vec<String> = self
            .entries
            .iter()
            .enumerate()
            .map(|(i, e)| {
                let marker = if i == self.current { "● " } else { "  " };
                format!("{marker}{}", e.label)
            })
            .collect();

        let width = labels
            .iter()
            .map(|l| l.chars().count() as u16)
            .max()
            .unwrap_or(8)
            .saturating_add(4)
            .clamp(10, area.width.max(10));
        // +2 for the border rows; the menu expands upward from the status bar.
        let height = (labels.len() as u16 + 2).min(area.height.max(3));
        let x = area.x;
        // Anchor above the (1-row) status bar at the bottom of `area`.
        let bottom = area.y + area.height;
        let y = bottom.saturating_sub(1 + height);

        FloatingOverlay::menu(
            "__ah_view_switcher__",
            Rect {
                x,
                y,
                width,
                height,
            },
            " Views ",
            labels,
            self.current,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_compositor_gives_primary_full_area() {
        let comp = ViewCompositor::new();
        let area = Rect::new(0, 0, 80, 24);
        let layout = comp.compute_layout(area);
        assert_eq!(layout.primary, Some(area));
        assert!(layout.splits.is_empty());
        assert!(layout.full_screen_front.is_none());
        assert!(!comp.needs_layer());
    }

    #[test]
    fn full_screen_hides_primary() {
        let mut comp = ViewCompositor::new();
        comp.host_view(
            "file.rs",
            "file.rs",
            AhPane::new("file.rs".to_string(), 80, 24),
            SplitMode::None,
        );
        let layout = comp.compute_layout(Rect::new(0, 0, 80, 24));
        assert!(layout.primary.is_none());
        assert!(layout.full_screen_front.is_some());
    }
}
