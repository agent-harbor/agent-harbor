// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! ViewModel for the Agent Activity TUI mock mode.
//!
//! The goal of milestone 0.5 is to allow the session viewer to be driven by
//! mock-agent transcripts without requiring a live VT stream. This lightweight
//! ViewModel focuses on scrollable presentation of agent activity rows
//! (thoughts, tool calls, file edits, etc.) that come from scenario playback.

use crate::clock::{Clock, SystemClock};
use crate::settings::{KeyboardOperation, Settings};
use crate::view_model::TaskEntryViewModel;
use crate::view_model::input::{InputState, minor_modes};

use crate::view_model::task_execution::{AgentActivityRow, process_activity_event_with_clock};
use ah_core::SessionEvent;
use std::sync::Arc;

/// Information about a single file in the agent's context.
#[derive(Debug, Clone)]
pub struct ContextFileInfo {
    pub path: String,
    pub reason: String, // "requested", "agents_md", "referenced_guide"
}

/// Messages emitted by the Agent Activity view model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentSessionMsg {
    QuitRequested,
    RedrawRequested,
    ActivateControl {
        index: usize,
        action: ControlAction,
    },
    ForkAt(usize),
    TaskEntry(KeyboardOperation),
    /// A sudo-broker approval decision was made in the approval dialog. The
    /// agent-session loop posts `(id, outcome)` to the broker's
    /// `PendingRegistry::resolve`, unblocking the escalated invocation.
    SudoDecision {
        /// The escalated request's id.
        id: u64,
        /// The decision plus optional transient credential.
        outcome: ah_sudo_broker::ApprovalOutcome,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlAction {
    Copy,
    Expand,
    Stop,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlFocus {
    Copy,
    Expand,
    Stop,
}

impl ControlFocus {
    pub fn from_index(index: usize) -> Self {
        match index {
            0 => ControlFocus::Stop,
            1 => ControlFocus::Copy,
            2 => ControlFocus::Expand,
            _ => ControlFocus::Copy, // fallback
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusArea {
    Timeline,
    Control(ControlFocus),
    Instructions,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutputModalKind {
    Text,
    Stderr,
    Binary,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputModal {
    pub kind: OutputModalKind,
    pub title: String,
    pub body: String,
}

#[derive(Clone)]
pub struct AgentSessionViewModel {
    title: String,
    activity: Vec<AgentActivityRow>,
    scroll: usize,
    viewport_rows: usize,
    auto_follow: bool,
    fork_index: Option<usize>,
    show_fork_tooltip: bool,
    selected: Option<usize>,
    focus: FocusArea,
    input_state: InputState,
    settings: Settings,
    task_entry: TaskEntryViewModel,
    theme: crate::theme::Theme,
    context_percent: u8,
    search_query: Option<String>,
    search_matches: Vec<usize>,
    search_cursor: Option<usize>,
    /// Whether search mode is active (search overlay is visible).
    /// When active, the footer is replaced with the search input box.
    search_active: bool,
    /// Scroll position saved when entering search mode.
    /// Used to restore the original position when search is cancelled with Esc.
    pre_search_scroll: Option<usize>,
    /// Selection position saved when entering search mode.
    /// Used to restore the original selection when search is cancelled with Esc.
    pre_search_selected: Option<usize>,
    output_modal: Option<OutputModal>,
    /// Active sudo-broker approval dialog (M4), if the broker has escalated a
    /// privileged command and is blocked awaiting a human decision. Rendered as
    /// a centered overlay (like `output_modal`); takes priority over all other
    /// input while present.
    sudo_approval: Option<crate::view_model::sudo_approval_model::SudoApprovalViewModel>,
    /// Whether to show the task entry card. When false (non-interactive mode),
    /// the task entry is hidden and only agent activity rows are displayed.
    show_task_entry: bool,
    /// Whether the hero card is "docked" at the bottom of the viewport.
    ///
    /// When the user scrolls up and the hero card goes out of view, it becomes
    /// "docked" and is rendered in a fixed position immediately above the
    /// Instructions Card. The user can "undock" to return to normal view.
    is_hero_docked: bool,
    /// Whether the context files sidebar is visible
    context_sidebar_visible: bool,
    /// List of files currently in context
    context_files: Vec<ContextFileInfo>,
    /// Total tokens consumed (for tooltip)
    context_tokens_used: u64,
    /// Total tokens available
    context_tokens_total: u64,
    /// Prevented-halts count for this session (Session-Analytics M1), surfaced
    /// by the footer "N halts prevented" indicator.
    halts_prevented: usize,
    /// Aggregated snapshot disk footprint (Session-Analytics M2), surfaced by
    /// the footer "N changes recorded · S MB" indicator.
    snapshot_footprint: ah_rest_api_contract::types::SessionSnapshotFootprint,
    /// Optional override for "now" used when computing elapsed time during rendering.
    /// When `Some`, the render layer uses this instant instead of `clock.now()`,
    /// making snapshot tests deterministic (no timer flicker between 00:00 and 00:01).
    render_now: Option<std::time::Instant>,
    /// Time source used for every `Instant` captured by the view model:
    /// `start_time`/`end_time` on activity rows (via `process_activity_event_with_clock`)
    /// and the fallback for `render_now` when no explicit override is set.
    /// In production this is [`SystemClock`]; scenario tests install
    /// [`crate::clock::ManualClock`] so snapshots are deterministic.
    clock: Arc<dyn Clock>,
}

/// Mouse actions produced by hit testing in the Agent Activity view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentSessionMouseAction {
    /// Copy button on a specific card (by index in visible order, hero uses `usize::MAX`)
    Copy(usize),
    /// Expand button on a specific card (by index in visible order, hero uses `usize::MAX`)
    Expand(usize),
    /// Stop button on a running tool card
    Stop(usize),
    /// Fork tooltip click between cards (target index represents insert position)
    ForkHere(usize),
}

static ACTIVITY_NAV_MODE: crate::view_model::input::InputMinorMode =
    crate::view_model::input::InputMinorMode::new(&[
        KeyboardOperation::MoveToNextLine,
        KeyboardOperation::MoveToPreviousLine,
        KeyboardOperation::MoveToNextField,
        KeyboardOperation::MoveToPreviousField,
        KeyboardOperation::MoveToNextSnapshot,
        KeyboardOperation::MoveToPreviousSnapshot,
        KeyboardOperation::ScrollUpOneScreen,
        KeyboardOperation::ScrollDownOneScreen,
        KeyboardOperation::MoveToBeginningOfDocument,
        KeyboardOperation::MoveToEndOfDocument,
        KeyboardOperation::DismissOverlay,
        KeyboardOperation::ActivateCurrentItem,
        // F1 returns to the dashboard grid. In the AgentSessionView (rendered
        // inside the dashboard TUI), this produces QuitRequested which exits
        // the agent detail view. The footer already advertises "F1 Dashboard".
        KeyboardOperation::FocusDashboard,
        KeyboardOperation::ToggleContextSidebar,
    ]);

impl AgentSessionViewModel {
    pub fn new<S: Into<String>>(
        title: S,
        activity: Vec<AgentActivityRow>,
        viewport_rows: usize,
        settings: Settings,
        autocomplete: Option<
            std::sync::Arc<crate::view_model::autocomplete::AutocompleteDependencies>,
        >,
        theme: crate::theme::Theme,
    ) -> Self {
        let task_entry = build_task_entry(autocomplete, &theme);
        Self {
            title: title.into(),
            activity,
            scroll: 0,
            viewport_rows,
            auto_follow: true,
            fork_index: None,
            show_fork_tooltip: false,
            selected: None,
            // Default focus to the task entry (Instructions) so users can immediately type
            focus: FocusArea::Instructions,
            input_state: InputState::default(),
            settings,
            task_entry,
            theme,
            context_percent: 45,
            search_query: None,
            search_matches: Vec::new(),
            search_cursor: None,
            search_active: false,
            pre_search_scroll: None,
            pre_search_selected: None,
            output_modal: None,
            sudo_approval: None,
            show_task_entry: true, // Default to showing task entry
            is_hero_docked: false, // Hero card starts undocked
            context_sidebar_visible: false,
            context_files: Vec::new(),
            context_tokens_used: 0,
            context_tokens_total: 0,
            halts_prevented: 0,
            snapshot_footprint: ah_rest_api_contract::types::SessionSnapshotFootprint::default(),
            render_now: None,
            clock: Arc::new(SystemClock),
        }
    }

    /// Set the prevented-halts count surfaced by the footer indicator
    /// (Session-Analytics M1).
    pub fn set_halts_prevented(&mut self, count: usize) {
        self.halts_prevented = count;
    }

    /// Adopt the aggregated snapshot disk footprint (Session-Analytics M2) that
    /// drives the "N changes recorded · S MB" footer indicator.
    pub fn set_snapshot_footprint(
        &mut self,
        footprint: ah_rest_api_contract::types::SessionSnapshotFootprint,
    ) {
        self.snapshot_footprint = footprint;
    }

    /// Derive the render-ready footer session-health indicators from model
    /// state, mirroring the SessionViewer status bar. The scroll indicator is
    /// present only when the activity list is scrollable and is docked to the
    /// edge opposite the health group.
    pub fn footer_indicators(
        &self,
    ) -> crate::view_model::session_indicators::SessionIndicatorsViewModel {
        let total = self.activity.len();
        let last_visible = (self.scroll + self.viewport_rows).min(total).max(1);
        crate::view_model::session_indicators::SessionIndicatorsViewModel::derive(
            self.halts_prevented,
            self.snapshot_footprint.snapshot_count as usize,
            self.snapshot_footprint.total_nominal_bytes,
            last_visible,
            total,
            self.viewport_rows,
        )
    }

    /// Override the "now" instant used for elapsed-time display during rendering.
    /// Set to `Some(instant)` to freeze time (useful in snapshot tests).
    pub fn set_render_now(&mut self, now: Option<std::time::Instant>) {
        self.render_now = now;
    }

    /// Returns the render-time override, if set.
    pub fn render_now(&self) -> Option<std::time::Instant> {
        self.render_now
    }

    /// Install a custom time source.
    ///
    /// All subsequent `Instant` captures during event handling
    /// (`start_time`, `end_time`, optimistic-input `timestamp`) and the
    /// fallback for `render_now` will come from this clock. Used by
    /// scenario tests to make goldens deterministic.
    pub fn set_clock(&mut self, clock: Arc<dyn Clock>) {
        self.clock = clock;
    }

    /// Returns the current "now" used by the renderer when no explicit
    /// `render_now` override is set. This is the same source from which
    /// `start_time` on activity rows is captured, so elapsed-time math
    /// in tests is consistent.
    pub fn clock_now(&self) -> std::time::Instant {
        self.clock.now()
    }

    /// Set whether the task entry card should be shown.
    pub fn set_show_task_entry(&mut self, show: bool) {
        self.show_task_entry = show;
        // When hiding task entry, switch focus to timeline if currently on instructions
        if !show && self.focus == FocusArea::Instructions {
            self.focus = FocusArea::Timeline;
        }
    }

    /// Returns whether the task entry card should be shown.
    pub fn show_task_entry(&self) -> bool {
        self.show_task_entry
    }

    /// Returns whether the hero card is docked at the bottom of the viewport.
    ///
    /// When the hero card is docked, it appears in a fixed position above the
    /// Instructions Card, allowing the user to see other cards while the
    /// currently running command remains visible.
    pub fn is_hero_docked(&self) -> bool {
        self.is_hero_docked
    }

    /// Sets the hero card docking state.
    ///
    /// Call this when:
    /// - User scrolls up and hero would go out of view: set to true (dock)
    /// - User activates "undock" action or scrolls to end: set to false (undock)
    pub fn set_hero_docked(&mut self, docked: bool) {
        self.is_hero_docked = docked;
    }

    /// Append a new activity row, respecting auto-follow state.
    pub fn push_row(&mut self, row: AgentActivityRow) {
        self.activity.push(row);
        let last_idx = self.activity.len().saturating_sub(1);
        if self.auto_follow {
            self.scroll_to_end();
            if self.selected.is_some() {
                self.selected = Some(last_idx);
            }
        }
    }

    /// Process a raw SessionEvent (from ACP/SSE) and update the view model.
    pub fn handle_session_event(&mut self, event: &SessionEvent) -> bool {
        // Also handle ContextFiles events to populate the sidebar
        if let SessionEvent::ContextFiles {
            kind,
            files_json,
            total_count,
            ..
        } = event
        {
            self.apply_context_files_event(kind, files_json, *total_count);
        }
        if process_activity_event_with_clock(
            &mut self.activity,
            event,
            self.settings.activity_rows(),
            &*self.clock,
        ) {
            // Activity entries may have been trimmed from the front (eviction of
            // old rows when the max-rows limit is exceeded). Clamp the scroll
            // offset so it never points past the end of the list.
            self.clamp_scroll();
            if self.auto_follow {
                self.scroll_to_end();
                // If we are auto-following, keep the selection at the end if it was there
                if let Some(selected) = self.selected {
                    if selected == self.activity.len().saturating_sub(2) {
                        self.selected = Some(self.activity.len().saturating_sub(1));
                    }
                }
            }
            return true;
        }
        false
    }

    pub fn scroll_up(&mut self, delta: usize) {
        self.scroll = self.scroll.saturating_sub(delta);
        // Dock the hero card when scrolling up and it goes out of view.
        // The hero card is always the last activity row, so when scroll moves
        // such that it's no longer visible in the viewport, dock it.
        self.update_hero_dock_state();
    }

    pub fn scroll_down(&mut self, delta: usize) {
        self.clamp_scroll();
        let max_scroll = self.activity.len().saturating_sub(self.viewport_rows);
        self.scroll = (self.scroll + delta).min(max_scroll);
        if self.scroll == max_scroll {
            self.auto_follow = true;
        }
        // Update dock state when scrolling down
        self.update_hero_dock_state();
    }

    pub fn scroll_to_end(&mut self) {
        self.scroll = self.activity.len().saturating_sub(self.viewport_rows);
        self.auto_follow = true;
        // Undock hero when at end of document
        self.is_hero_docked = false;
    }

    /// Update the hero card docking state based on current scroll position.
    ///
    /// The hero card (last activity row) should be docked when:
    /// 1. There is at least one activity row
    /// 2. The hero card is not visible in the current viewport
    /// 3. Auto-follow is disabled (user has scrolled away)
    fn update_hero_dock_state(&mut self) {
        if self.activity.is_empty() {
            self.is_hero_docked = false;
            return;
        }

        let hero_idx = self.activity.len().saturating_sub(1);
        let viewport_end = self.scroll + self.viewport_rows;

        // Hero is out of view if its index is beyond the viewport
        let hero_out_of_view = hero_idx >= viewport_end;

        // Dock the hero when it's out of view and auto-follow is off
        self.is_hero_docked = hero_out_of_view && !self.auto_follow;
    }

    /// Clamp the scroll offset so it never exceeds the maximum valid position.
    ///
    /// Activity entries can shrink when old rows are evicted (see
    /// `process_activity_event` trimming) or when the viewport is resized.
    /// Without clamping the scroll offset becomes stale, `visible_indices()`
    /// returns an empty range, and the viewport goes blank (the "overscroll"
    /// bug observed in Codex sessions).
    fn clamp_scroll(&mut self) {
        let max_scroll = self.activity.len().saturating_sub(self.viewport_rows);
        if self.scroll > max_scroll {
            self.scroll = max_scroll;
        }
    }

    pub fn set_fork_index(&mut self, idx: Option<usize>) {
        if let Some(i) = idx {
            let max = self.activity.len().saturating_sub(1);
            self.fork_index = Some(i.min(max));
        } else {
            self.fork_index = None;
        }
    }

    pub fn set_fork_tooltip(&mut self, show: bool) {
        self.show_fork_tooltip = show;
    }

    /// Explicitly select a card, clamping into valid range.
    pub fn select_card(&mut self, idx: usize) {
        if self.activity.is_empty() {
            self.selected = None;
            return;
        }
        let max = self.activity.len().saturating_sub(1);
        self.selected = Some(idx.min(max));
    }

    /// Set focus area; used by tests to reach states without mutating fields directly.
    pub fn set_focus_area(&mut self, focus: FocusArea) {
        self.focus = focus;
    }

    /// Force auto-follow on and snap scroll to end (valid state).
    pub fn ensure_auto_follow(&mut self) {
        self.scroll_to_end();
    }

    pub fn visible_indices(&self) -> Vec<usize> {
        // Defensively clamp scroll to avoid empty ranges when activity shrank.
        let max_scroll = self.activity.len().saturating_sub(self.viewport_rows);
        let scroll = self.scroll.min(max_scroll);
        let end = (scroll + self.viewport_rows).min(self.activity.len());
        (scroll..end).collect()
    }

    pub fn visible_rows(&self) -> impl Iterator<Item = &AgentActivityRow> {
        self.visible_indices().into_iter().filter_map(|idx| self.activity.get(idx))
    }

    // --- Read-only accessors for view layer and tests ---
    pub fn title(&self) -> &str {
        &self.title
    }

    pub fn activity(&self) -> &[AgentActivityRow] {
        &self.activity
    }

    pub fn context_percent(&self) -> u8 {
        self.context_percent
    }

    pub fn set_context_percent(&mut self, pct: u8) {
        self.context_percent = pct;
    }

    pub fn toggle_context_sidebar(&mut self) {
        self.context_sidebar_visible = !self.context_sidebar_visible;
    }

    pub fn context_sidebar_visible(&self) -> bool {
        self.context_sidebar_visible
    }

    pub fn context_files(&self) -> &[ContextFileInfo] {
        &self.context_files
    }

    pub fn context_file_count(&self) -> usize {
        self.context_files.len()
    }

    pub fn context_tokens_used(&self) -> u64 {
        self.context_tokens_used
    }

    pub fn context_tokens_total(&self) -> u64 {
        self.context_tokens_total
    }

    /// Update context files from a ContextFiles SSE event.
    pub fn apply_context_files_event(&mut self, kind: &str, files_json: &str, total_count: u32) {
        #[derive(serde::Deserialize)]
        struct RawFile {
            path: String,
            #[serde(default)]
            reason: String,
        }
        let parsed: Vec<RawFile> = serde_json::from_str(files_json).unwrap_or_default();
        match kind {
            "snapshot" => {
                self.context_files = parsed
                    .into_iter()
                    .map(|f| ContextFileInfo {
                        path: f.path,
                        reason: f.reason,
                    })
                    .collect();
            }
            "added" => {
                for f in parsed {
                    if !self.context_files.iter().any(|c| c.path == f.path) {
                        self.context_files.push(ContextFileInfo {
                            path: f.path,
                            reason: f.reason,
                        });
                    }
                }
            }
            "removed" => {
                let paths: Vec<String> = parsed.into_iter().map(|f| f.path).collect();
                self.context_files.retain(|c| !paths.contains(&c.path));
            }
            _ => {}
        }
        let _ = total_count; // total_count is informational; we derive count from files vec
    }

    pub fn scroll(&self) -> usize {
        self.scroll
    }

    pub fn viewport_rows(&self) -> usize {
        self.viewport_rows
    }

    pub fn auto_follow(&self) -> bool {
        self.auto_follow
    }

    pub fn fork_index(&self) -> Option<usize> {
        self.fork_index
    }

    /// Returns the fork point index (alias for fork_index for API consistency).
    ///
    /// This is an alias for `fork_index()` that matches the spec naming convention.
    pub fn fork_point_index(&self) -> Option<usize> {
        self.fork_index
    }

    /// Set the fork point index (alias for set_fork_index for API consistency).
    ///
    /// This is an alias for `set_fork_index()` that matches the spec naming convention.
    pub fn set_fork_point(&mut self, index: Option<usize>) {
        self.set_fork_index(index);
    }

    /// Check if an event at the given index should be rendered dimmed.
    ///
    /// An event is dimmed in two scenarios:
    /// 1. **Fork-point dimming**: When a fork_index is set, events at index >= fork_index are dimmed
    /// 2. **Scroll-up dimming**: When auto_follow is false (user scrolled up), all timeline events are dimmed
    ///
    /// This method provides a single source of truth for dimming logic, used by both
    /// the view layer for rendering and tests for verification.
    ///
    /// # Arguments
    ///
    /// * `index` - The index of the event in the activity list
    ///
    /// # Returns
    ///
    /// `true` if the event should be rendered with dim colors (dim_text, dim_border)
    pub fn is_event_dimmed(&self, index: usize) -> bool {
        // Dimmed if user has scrolled up (not auto-following)
        if !self.auto_follow {
            return true;
        }
        // Dimmed if event is at or below the fork point
        if let Some(fork) = self.fork_index {
            return index >= fork;
        }
        false
    }

    pub fn show_fork_tooltip(&self) -> bool {
        self.show_fork_tooltip
    }

    pub fn selected(&self) -> Option<usize> {
        self.selected
    }

    pub fn focus(&self) -> FocusArea {
        self.focus
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    pub fn theme(&self) -> &crate::theme::Theme {
        &self.theme
    }

    pub fn set_search_query<S: Into<String>>(&mut self, query: S) {
        let query_str = query.into();
        self.search_query = if query_str.is_empty() {
            None
        } else {
            Some(query_str)
        };
        // Recompute matches when query changes
        self.search_matches = self.compute_matches();
        // Reset cursor to first match if there are any
        self.search_cursor = if self.search_matches.is_empty() {
            None
        } else {
            Some(0)
        };
        // Navigate to first match if found
        if let Some(cursor) = self.search_cursor {
            if let Some(&idx) = self.search_matches.get(cursor) {
                self.selected = Some(idx);
                self.scroll = idx.saturating_sub(self.viewport_rows / 2);
                self.clamp_scroll();
                self.auto_follow = false;
            }
        }
    }

    /// Returns the current search query, if any.
    pub fn search_query(&self) -> Option<&str> {
        self.search_query.as_deref()
    }

    pub fn search_matches(&self) -> &[usize] {
        &self.search_matches
    }

    /// Returns the current search cursor position (index into search_matches).
    pub fn search_cursor(&self) -> Option<usize> {
        self.search_cursor
    }

    /// Returns whether search mode is active.
    ///
    /// When search is active, the footer is replaced with a search input box
    /// showing the current query and match navigation hints.
    pub fn search_active(&self) -> bool {
        self.search_active
    }

    /// Activates search mode, saving the current scroll and selection position.
    ///
    /// Per the PRD (lines 317-324):
    /// - Temporarily replaces the status bar (footer) content with the search input box
    /// - When cancelled with Esc, restores the original viewport position
    pub fn enter_search_mode(&mut self) {
        if self.search_active {
            return; // Already in search mode
        }
        self.search_active = true;
        self.pre_search_scroll = Some(self.scroll);
        self.pre_search_selected = self.selected;
        // Initialize with empty query
        self.search_query = None;
        self.search_matches.clear();
        self.search_cursor = None;
    }

    /// Exits search mode and restores the original scroll/selection position.
    ///
    /// Called when the user presses Esc (dismiss-overlay) during search.
    /// Per the PRD: "exits incremental search mode and returns to viewport
    /// position before starting the search."
    pub fn cancel_search_mode(&mut self) {
        if !self.search_active {
            return;
        }
        self.search_active = false;
        // Restore scroll position
        if let Some(scroll) = self.pre_search_scroll.take() {
            self.scroll = scroll;
        }
        // Restore selection
        self.selected = self.pre_search_selected.take();
        // Clear search state
        self.search_query = None;
        self.search_matches.clear();
        self.search_cursor = None;
    }

    /// Exits search mode and keeps the current selection.
    ///
    /// Called when the user presses Enter (activate-current-item) during search.
    /// Per the PRD: "selects the current match and exits incremental search mode.
    /// The viewport stays at the selected match."
    pub fn confirm_search_mode(&mut self) {
        if !self.search_active {
            return;
        }
        self.search_active = false;
        // Don't restore position - keep the current selection and scroll
        self.pre_search_scroll = None;
        self.pre_search_selected = None;
        // Clear search state but keep selection
        self.search_query = None;
        self.search_matches.clear();
        self.search_cursor = None;
    }

    /// Appends a character to the search query.
    /// Used when typing in search mode.
    pub fn append_search_char(&mut self, ch: char) {
        let new_query = match &self.search_query {
            Some(q) => format!("{}{}", q, ch),
            None => ch.to_string(),
        };
        self.set_search_query(new_query);
    }

    /// Removes the last character from the search query (backspace).
    pub fn backspace_search(&mut self) {
        if let Some(ref q) = self.search_query {
            let mut chars: Vec<char> = q.chars().collect();
            chars.pop();
            if chars.is_empty() {
                self.search_query = None;
                self.search_matches.clear();
                self.search_cursor = None;
            } else {
                let new_query: String = chars.into_iter().collect();
                self.set_search_query(new_query);
            }
        }
    }

    /// Returns whether the given activity index is a search match.
    ///
    /// Used by the view layer to determine if a card should be highlighted.
    pub fn is_search_match(&self, index: usize) -> bool {
        self.search_active && self.search_matches.contains(&index)
    }

    /// Returns whether the given activity index is the current (focused) search match.
    ///
    /// The current match gets a brighter highlight to distinguish it from other matches.
    pub fn is_current_search_match(&self, index: usize) -> bool {
        if !self.search_active {
            return false;
        }
        if let Some(cursor) = self.search_cursor {
            if let Some(&match_idx) = self.search_matches.get(cursor) {
                return match_idx == index;
            }
        }
        false
    }

    pub fn output_modal(&self) -> Option<&OutputModal> {
        self.output_modal.as_ref()
    }

    pub fn open_output_modal<S1: Into<String>, S2: Into<String>>(
        &mut self,
        kind: OutputModalKind,
        title: S1,
        body: S2,
    ) {
        self.output_modal = Some(OutputModal {
            kind,
            title: title.into(),
            body: body.into(),
        });
    }

    pub fn close_modal(&mut self) {
        self.output_modal = None;
    }

    /// The active sudo approval dialog, if any.
    pub fn sudo_approval(
        &self,
    ) -> Option<&crate::view_model::sudo_approval_model::SudoApprovalViewModel> {
        self.sudo_approval.as_ref()
    }

    /// Raise the sudo approval dialog for an escalated [`SudoApprovalRequest`].
    ///
    /// The broker (running in-process via M3's `ArmedBroker`) blocks on its
    /// `PendingRegistry::decide` until a decision is posted back; the loop that
    /// surfaces the request calls this to render the dialog.
    pub fn open_sudo_approval(&mut self, request: ah_sudo_broker::SudoApprovalRequest) {
        self.sudo_approval =
            Some(crate::view_model::sudo_approval_model::SudoApprovalViewModel::new(request));
    }

    /// Feed a key into the active sudo approval dialog.
    ///
    /// Returns `Some((request_id, outcome))` once the user makes a final
    /// decision; the caller is responsible for posting it to the broker via
    /// `PendingRegistry::resolve(request_id, outcome)` and the dialog is then
    /// dismissed. Returns `None` while the dialog stays open (or when no dialog
    /// is active).
    pub fn handle_sudo_approval_key(
        &mut self,
        key: ratatui::crossterm::event::KeyEvent,
    ) -> Option<(u64, ah_sudo_broker::ApprovalOutcome)> {
        let dialog = self.sudo_approval.as_mut()?;
        let id = dialog.request().id;
        if let Some(outcome) = dialog.handle_key(key) {
            self.sudo_approval = None;
            Some((id, outcome))
        } else {
            None
        }
    }

    pub fn task_entry(&self) -> &TaskEntryViewModel {
        &self.task_entry
    }

    pub fn task_entry_mut(&mut self) -> &mut TaskEntryViewModel {
        &mut self.task_entry
    }

    pub fn handle_mouse_action(
        &mut self,
        action: AgentSessionMouseAction,
    ) -> Option<AgentSessionMsg> {
        use AgentSessionMouseAction::*;
        match action {
            Copy(idx) => {
                self.selected = Some(idx);
                self.focus = FocusArea::Control(ControlFocus::Copy);
                Some(AgentSessionMsg::ActivateControl {
                    index: idx,
                    action: ControlAction::Copy,
                })
            }
            Expand(idx) => {
                self.selected = Some(idx);
                self.focus = FocusArea::Control(ControlFocus::Expand);
                Some(AgentSessionMsg::ActivateControl {
                    index: idx,
                    action: ControlAction::Expand,
                })
            }
            Stop(idx) => {
                self.selected = Some(idx);
                self.focus = FocusArea::Control(ControlFocus::Stop);
                Some(AgentSessionMsg::ActivateControl {
                    index: idx,
                    action: ControlAction::Stop,
                })
            }
            ForkHere(idx) => {
                self.set_fork_index(Some(idx));
                self.show_fork_tooltip = true;
                Some(AgentSessionMsg::ForkAt(idx))
            }
        }
    }

    /// Move selection up by delta positions.
    ///
    /// Implements off-screen re-entry behavior per PRD:
    /// > "If the currently selected card is outside the visible viewport, pressing navigate-up
    /// > selects the bottommost visible card."
    ///
    /// When selection is below the visible viewport, pressing Up will jump the selection
    /// to the bottommost visible card instead of moving by delta from the off-screen position.
    fn move_selection_up(&mut self, delta: usize) {
        if self.activity.is_empty() {
            return;
        }

        let current = self.selected.unwrap_or_else(|| self.activity.len().saturating_sub(1));
        let viewport_bottom = (self.scroll + self.viewport_rows).min(self.activity.len());

        // Off-screen re-entry: if selection is below viewport, jump to bottommost visible
        let new = if current >= viewport_bottom {
            // Selection is below viewport - re-enter at bottom edge
            viewport_bottom.saturating_sub(1)
        } else {
            // Normal navigation: move up by delta
            current.saturating_sub(delta)
        };

        self.selected = Some(new);

        // Adjust scroll if needed to keep selection visible
        if new < self.scroll {
            self.scroll = new;
            self.clamp_scroll();
        }
        self.auto_follow = false;
        // Update docking state when selection changes scroll position
        self.update_hero_dock_state();
    }

    /// Move selection down by delta positions.
    ///
    /// Implements off-screen re-entry behavior per PRD:
    /// > "If the currently selected card is outside the visible viewport, pressing navigate-down
    /// > selects the topmost visible card."
    ///
    /// When selection is above the visible viewport, pressing Down will jump the selection
    /// to the topmost visible card instead of moving by delta from the off-screen position.
    fn move_selection_down(&mut self, delta: usize) {
        if self.activity.is_empty() {
            return;
        }

        let max_idx = self.activity.len().saturating_sub(1);
        let current = self.selected.unwrap_or(0);

        // Off-screen re-entry: if selection is above viewport, jump to topmost visible
        let new = if current < self.scroll {
            // Selection is above viewport - re-enter at top edge
            self.scroll
        } else {
            // Normal navigation: move down by delta
            (current + delta).min(max_idx)
        };

        self.selected = Some(new);

        // Adjust scroll if needed to keep selection visible
        let bottom = self.scroll + self.viewport_rows;
        if new >= bottom {
            self.scroll = new.saturating_sub(self.viewport_rows).saturating_add(1);
            self.clamp_scroll();
        }

        if new == max_idx {
            self.auto_follow = true;
        }
        // Update docking state when selection changes scroll position
        self.update_hero_dock_state();
    }

    /// Move fork index by delta positions.
    ///
    /// Implements off-screen re-entry behavior per PRD:
    /// > "If the Instructions Card is currently docked or positioned outside the visible viewport,
    /// > pressing move-to-next-snapshot moves it to the topmost visible insertion point,
    /// > and move-to-previous-snapshot moves it to the bottommost visible insertion point."
    fn move_fork_index(&mut self, delta: i32) {
        let len = self.activity.len();
        if len == 0 {
            return;
        }

        let current = self.fork_index.unwrap_or(0);
        let step = delta.unsigned_abs() as usize;
        let viewport_bottom = (self.scroll + self.viewport_rows).min(len);

        let new = if delta.is_negative() {
            // Moving up (previous snapshot)
            if current >= viewport_bottom {
                // Fork is below viewport - re-enter at bottom edge
                viewport_bottom.saturating_sub(1)
            } else {
                // Normal navigation
                current.saturating_sub(step.min(current))
            }
        } else {
            // Moving down (next snapshot)
            if current < self.scroll {
                // Fork is above viewport - re-enter at top edge
                self.scroll
            } else {
                // Normal navigation
                current.saturating_add(step).min(len.saturating_sub(1))
            }
        };

        self.fork_index = Some(new);
        self.show_fork_tooltip = true;
        self.auto_follow = false;
    }

    pub fn handle_key_with_minor_modes(
        &mut self,
        key: ratatui::crossterm::event::KeyEvent,
    ) -> Option<AgentSessionMsg> {
        use ratatui::crossterm::event::KeyCode;

        // The sudo approval dialog (M4) takes priority over all other input
        // while present: route every key into it. A final decision emits a
        // SudoDecision message for the loop to post back to the broker; until
        // then we just request a redraw.
        if self.sudo_approval.is_some() {
            return match self.handle_sudo_approval_key(key) {
                Some((id, outcome)) => Some(AgentSessionMsg::SudoDecision { id, outcome }),
                None => Some(AgentSessionMsg::RedrawRequested),
            };
        }

        // Handle search mode character input first
        // When search is active, typing adds characters to the search query
        // Exception: '/' and '?' are used for forward/backward navigation
        if self.search_active {
            match key.code {
                KeyCode::Char('/') | KeyCode::Char('?') => {
                    // Fall through to normal key handling for search navigation
                }
                KeyCode::Char(ch) => {
                    self.append_search_char(ch);
                    return Some(AgentSessionMsg::RedrawRequested);
                }
                KeyCode::Backspace => {
                    self.backspace_search();
                    return Some(AgentSessionMsg::RedrawRequested);
                }
                _ => {
                    // Fall through to normal key handling for special keys
                }
            }
        }

        // Resolve via minor modes
        if let Some(operation) = self.resolve_operation(key) {
            return self.handle_operation(operation, key);
        }

        // Handle character input for the task entry textarea when focused on Instructions.
        // This mirrors the dashboard's handle_char_input() pattern.
        if self.focus == FocusArea::Instructions {
            if let KeyCode::Char(_) = key.code {
                // Forward the key event to the task entry's textarea
                self.task_entry.description.input(key);
                self.task_entry.on_content_changed();
                return Some(AgentSessionMsg::RedrawRequested);
            }
        }

        None
    }

    fn resolve_operation(
        &mut self,
        key: ratatui::crossterm::event::KeyEvent,
    ) -> Option<KeyboardOperation> {
        self.input_state.update(&key);
        let processed = self.input_state.preprocess_key_event(key);
        let modes: Vec<&'static crate::view_model::input::InputMinorMode> = match self.focus {
            FocusArea::Instructions => vec![
                &minor_modes::TEXT_EDITING_PROMINENT_MODE,
                &minor_modes::TEXT_EDITING_MODE,
                &minor_modes::SEARCH_MODE,
                &ACTIVITY_NAV_MODE,
            ],
            FocusArea::Control(_) | FocusArea::Timeline => {
                vec![&minor_modes::SEARCH_MODE, &ACTIVITY_NAV_MODE]
            }
        };
        modes
            .into_iter()
            .find_map(|mode| mode.resolve_key_to_operation(&processed, &self.settings))
    }

    fn handle_operation(
        &mut self,
        op: KeyboardOperation,
        key: ratatui::crossterm::event::KeyEvent,
    ) -> Option<AgentSessionMsg> {
        match self.focus {
            FocusArea::Instructions => {
                let mut needs_redraw = false;
                let result = self.task_entry.handle_keyboard_operation(op, &key, &mut needs_redraw);
                match result {
                    crate::view_model::task_entry::KeyboardOperationResult::Handled => {
                        Some(AgentSessionMsg::RedrawRequested)
                    }
                    crate::view_model::task_entry::KeyboardOperationResult::NotHandled => {
                        // allow fallthrough for navigation ops
                        self.handle_operation_timeline(op)
                    }
                    crate::view_model::task_entry::KeyboardOperationResult::Bubble {
                        operation,
                    } => Some(AgentSessionMsg::TaskEntry(operation)),
                    crate::view_model::task_entry::KeyboardOperationResult::TaskLaunched {
                        ..
                    } => Some(AgentSessionMsg::TaskEntry(op)),
                }
            }
            _ => self.handle_operation_timeline(op),
        }
    }

    fn handle_operation_timeline(&mut self, op: KeyboardOperation) -> Option<AgentSessionMsg> {
        match op {
            KeyboardOperation::MoveToNextLine => {
                self.move_selection_down(1);
                Some(AgentSessionMsg::RedrawRequested)
            }
            KeyboardOperation::MoveToPreviousLine => {
                self.auto_follow = false;
                self.move_selection_up(1);
                Some(AgentSessionMsg::RedrawRequested)
            }
            KeyboardOperation::MoveToEndOfDocument => {
                self.scroll_to_end();
                if !self.activity.is_empty() {
                    self.selected = Some(self.activity.len() - 1);
                }
                Some(AgentSessionMsg::RedrawRequested)
            }
            KeyboardOperation::MoveToBeginningOfDocument => {
                self.scroll = 0;
                self.selected = Some(0);
                self.auto_follow = false;
                Some(AgentSessionMsg::RedrawRequested)
            }
            KeyboardOperation::ScrollDownOneScreen => {
                self.scroll_down(self.viewport_rows.max(1));
                self.move_selection_down(self.viewport_rows.max(1));
                Some(AgentSessionMsg::RedrawRequested)
            }
            KeyboardOperation::ScrollUpOneScreen => {
                self.auto_follow = false;
                self.scroll_up(self.viewport_rows.max(1));
                self.move_selection_up(self.viewport_rows.max(1));
                Some(AgentSessionMsg::RedrawRequested)
            }
            KeyboardOperation::MoveToNextField => {
                self.focus = match self.focus {
                    FocusArea::Timeline => FocusArea::Control(ControlFocus::Copy),
                    FocusArea::Control(ControlFocus::Copy) => {
                        FocusArea::Control(ControlFocus::Expand)
                    }
                    FocusArea::Control(ControlFocus::Expand) => FocusArea::Instructions,
                    FocusArea::Control(ControlFocus::Stop) => {
                        FocusArea::Control(ControlFocus::Copy)
                    }
                    FocusArea::Instructions => FocusArea::Timeline,
                };
                Some(AgentSessionMsg::RedrawRequested)
            }
            KeyboardOperation::MoveToPreviousField => {
                self.focus = match self.focus {
                    FocusArea::Timeline => FocusArea::Instructions,
                    FocusArea::Instructions => FocusArea::Control(ControlFocus::Expand),
                    FocusArea::Control(ControlFocus::Expand) => {
                        FocusArea::Control(ControlFocus::Copy)
                    }
                    FocusArea::Control(ControlFocus::Copy)
                    | FocusArea::Control(ControlFocus::Stop) => FocusArea::Timeline,
                };
                Some(AgentSessionMsg::RedrawRequested)
            }
            KeyboardOperation::MoveToNextSnapshot => {
                self.move_fork_index(1);
                Some(AgentSessionMsg::RedrawRequested)
            }
            KeyboardOperation::MoveToPreviousSnapshot => {
                self.move_fork_index(-1);
                Some(AgentSessionMsg::RedrawRequested)
            }
            KeyboardOperation::ActivateCurrentItem => {
                // When search is active, Enter confirms the search and keeps the selection
                if self.search_active {
                    self.confirm_search_mode();
                    return Some(AgentSessionMsg::RedrawRequested);
                }
                match self.focus {
                    FocusArea::Control(focus) => self.build_control_activation(focus),
                    FocusArea::Timeline => {
                        self.focus = FocusArea::Control(ControlFocus::Copy);
                        Some(AgentSessionMsg::RedrawRequested)
                    }
                    FocusArea::Instructions => Some(AgentSessionMsg::TaskEntry(
                        KeyboardOperation::ActivateCurrentItem,
                    )),
                }
            }
            KeyboardOperation::DismissOverlay => {
                if self.output_modal.is_some() {
                    self.close_modal();
                    return Some(AgentSessionMsg::RedrawRequested);
                }
                // When search is active, Esc cancels and restores original position
                if self.search_active {
                    self.cancel_search_mode();
                    return Some(AgentSessionMsg::RedrawRequested);
                }
                Some(AgentSessionMsg::QuitRequested)
            }
            KeyboardOperation::IncrementalSearchForward => {
                // If already in search mode, navigate to next match
                if self.search_active {
                    self.advance_search(SearchDirection::Forward);
                } else {
                    // Enter search mode
                    self.enter_search_mode();
                }
                Some(AgentSessionMsg::RedrawRequested)
            }
            KeyboardOperation::IncrementalSearchBackward => {
                // If already in search mode, navigate to previous match
                if self.search_active {
                    self.advance_search(SearchDirection::Backward);
                } else {
                    // Enter search mode
                    self.enter_search_mode();
                }
                Some(AgentSessionMsg::RedrawRequested)
            }
            KeyboardOperation::FindNext => {
                self.advance_search(SearchDirection::Forward);
                Some(AgentSessionMsg::RedrawRequested)
            }
            KeyboardOperation::FindPrevious => {
                self.advance_search(SearchDirection::Backward);
                Some(AgentSessionMsg::RedrawRequested)
            }
            KeyboardOperation::FocusDashboard => {
                // F1 — return to the dashboard grid view. Same effect as
                // DismissOverlay/Escape when no modal or search is active.
                Some(AgentSessionMsg::QuitRequested)
            }
            KeyboardOperation::ToggleContextSidebar => {
                self.toggle_context_sidebar();
                Some(AgentSessionMsg::RedrawRequested)
            }
            _ => None,
        }
    }

    fn build_control_activation(&self, focus: ControlFocus) -> Option<AgentSessionMsg> {
        self.selected.map(|idx| AgentSessionMsg::ActivateControl {
            index: idx,
            action: match focus {
                ControlFocus::Copy => ControlAction::Copy,
                ControlFocus::Expand => ControlAction::Expand,
                ControlFocus::Stop => ControlAction::Stop,
            },
        })
    }

    fn row_text(row: &AgentActivityRow) -> String {
        match row {
            AgentActivityRow::AgentThought { thought } => thought.clone(),
            AgentActivityRow::ToolUse {
                tool_name,
                last_line,
                ..
            } => format!("{tool_name} {}", last_line.as_deref().unwrap_or("")),
            AgentActivityRow::AgentEdit {
                file_path,
                description,
                ..
            } => format!("edit {file_path} {}", description.as_deref().unwrap_or("")),
            AgentActivityRow::AgentRead { file_path, range } => {
                format!("read {file_path} {}", range.as_deref().unwrap_or(""))
            }
            AgentActivityRow::AgentDeleted { file_path, .. } => format!("deleted {file_path}"),
            AgentActivityRow::UserInput {
                author, content, ..
            } => format!("{author}: {content}"),
            AgentActivityRow::Plan {
                entries, is_update, ..
            } => {
                let status_text = if *is_update { "Plan updated" } else { "Plan" };
                let entries_summary: String =
                    entries.iter().map(|e| e.content.as_str()).collect::<Vec<_>>().join(", ");
                format!("{status_text}: {entries_summary}")
            }
        }
    }

    fn compute_matches(&self) -> Vec<usize> {
        let query = match self.search_query.as_ref() {
            Some(q) if !q.is_empty() => q.to_lowercase(),
            _ => return Vec::new(),
        };
        self.activity
            .iter()
            .enumerate()
            .filter_map(|(idx, row)| {
                let hay = Self::row_text(row).to_lowercase();
                if hay.contains(&query) {
                    Some(idx)
                } else {
                    None
                }
            })
            .collect()
    }

    fn advance_search(&mut self, direction: SearchDirection) {
        if self.search_matches.is_empty() {
            self.search_matches = self.compute_matches();
        }
        if self.search_matches.is_empty() {
            self.search_cursor = None;
            return;
        }
        let len = self.search_matches.len();
        let current = self.search_cursor.unwrap_or(0);
        let next = match direction {
            SearchDirection::Forward => (current + 1) % len,
            SearchDirection::Backward => current.checked_sub(1).unwrap_or(len - 1),
        };
        self.search_cursor = Some(next);
        let idx = self.search_matches[next];
        self.selected = Some(idx);
        self.scroll = idx.saturating_sub(self.viewport_rows / 2);
        self.clamp_scroll();
        self.auto_follow = false;
    }
}

#[derive(Clone, Copy)]
enum SearchDirection {
    Forward,
    Backward,
}

fn build_task_entry(
    autocomplete: Option<std::sync::Arc<crate::view_model::autocomplete::AutocompleteDependencies>>,
    theme: &crate::theme::Theme,
) -> TaskEntryViewModel {
    use crate::view_model::session_viewer_model::SessionViewerViewModel;
    let deps = autocomplete.unwrap_or_else(crate::viewer::default_autocomplete_dependencies);
    SessionViewerViewModel::build_task_entry_view_model(&deps, "agent-activity", None, theme)
}
