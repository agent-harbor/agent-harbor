// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Native "ah" multiplexer implementation for Agent Harbor TUI.
//!
//! This crate provides a built-in terminal multiplexer for users who don't have
//! or aren't familiar with external multiplexers like tmux or zellij. It provides:
//!
//! - Multiple tabs (windows) with background/foreground support
//! - Split panes within each tab (horizontal/vertical)
//! - Full terminal emulation via vt100 parser
//! - Integration with the Agent Harbor TUI
//!
//! # Activation
//!
//! The AH multiplexer can be activated via:
//! - Environment variable: `AH_MULTIPLEXER=ah`
//! - Config option: `terminal-multiplexer = "ah"`
//! - CLI flag: `--multiplexer=ah`
//!
//! # Architecture
//!
//! ```text
//! AhMultiplexer
//! ├── Tab 1 (foreground)
//! │   └── Layout (split tree)
//! │       ├── Pane A [PTY + TerminalState]
//! │       └── Split (horizontal)
//! │           ├── Pane B [PTY + TerminalState]
//! │           └── Pane C [PTY + TerminalState]
//! ├── Tab 2 (background)
//! │   └── Layout
//! │       └── Pane D [PTY + TerminalState]
//! └── Tab 3 (background)
//!     └── Layout
//!         └── Pane E [PTY + TerminalState]
//! ```

pub mod cursor;
pub mod layout;
pub mod overlay;
pub mod pane;
pub mod render;
pub mod tab;
pub mod terminal_state;

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use ah_mux_core::{
    CommandOptions, Multiplexer, MuxError, PaneId, SplitDirection, WindowId, WindowOptions,
};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use tracing::{debug, info, instrument, warn};

use crate::layout::SplitDirection as AhSplitDirection;
use crate::pane::PaneError;
use crate::render::{BorderStyle, TabBarStyle, render_tab_bar, render_tab_panes};
use crate::tab::{AhTab, TabId};

/// Counter for generating unique IDs
static ID_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Generate a unique ID with the given prefix
fn generate_id(prefix: &str) -> String {
    let counter = ID_COUNTER.fetch_add(1, Ordering::SeqCst);
    format!("{}-{}", prefix, counter)
}

/// Error type for the AH multiplexer
#[derive(thiserror::Error, Debug)]
pub enum AhMuxError {
    #[error("Pane error: {0}")]
    Pane(#[from] PaneError),

    #[error("Tab not found: {0}")]
    TabNotFound(String),

    #[error("Pane not found: {0}")]
    PaneNotFound(String),

    #[error("No active tab")]
    NoActiveTab,

    #[error("Internal error: {0}")]
    Internal(String),
}

impl From<AhMuxError> for MuxError {
    fn from(err: AhMuxError) -> Self {
        MuxError::Other(err.to_string())
    }
}

/// Configuration for the AH multiplexer
#[derive(Debug, Clone)]
pub struct AhMuxConfig {
    /// Default terminal columns
    pub default_cols: u16,
    /// Default terminal rows
    pub default_rows: u16,
    /// Show pane borders
    pub show_borders: bool,
    /// Show tab bar when multiple tabs exist
    pub show_tab_bar: bool,
    /// Border style for panes
    pub border_style: BorderStyle,
    /// Style for the tab bar
    pub tab_bar_style: TabBarStyle,
}

impl Default for AhMuxConfig {
    fn default() -> Self {
        Self {
            default_cols: 80,
            default_rows: 24,
            show_borders: true,
            show_tab_bar: true,
            border_style: BorderStyle::default(),
            tab_bar_style: TabBarStyle::default(),
        }
    }
}

/// The native AH multiplexer implementation.
///
/// This multiplexer manages multiple tabs, each containing a layout of panes.
/// It implements the `Multiplexer` trait for integration with the Agent Harbor
/// multiplexer abstraction layer.
pub struct AhMultiplexer {
    /// Tabs managed by this multiplexer (tab ID -> tab)
    tabs: HashMap<TabId, AhTab>,

    /// Order of tabs for display
    tab_order: Vec<TabId>,

    /// Currently active (foreground) tab index
    active_tab_index: usize,

    /// Configuration
    config: AhMuxConfig,

    /// Current terminal dimensions
    cols: u16,
    rows: u16,
}

impl AhMultiplexer {
    /// Create a new AH multiplexer with default configuration
    pub fn new() -> Result<Self, MuxError> {
        Self::with_config(AhMuxConfig::default())
    }

    /// Create a new AH multiplexer with custom configuration
    pub fn with_config(config: AhMuxConfig) -> Result<Self, MuxError> {
        let cols = config.default_cols;
        let rows = config.default_rows;

        let mut mux = Self {
            tabs: HashMap::new(),
            tab_order: Vec::new(),
            active_tab_index: 0,
            config,
            cols,
            rows,
        };

        // Create an initial tab
        mux.create_tab(None)?;

        Ok(mux)
    }

    /// Get the multiplexer configuration
    pub fn config(&self) -> &AhMuxConfig {
        &self.config
    }

    /// Get a mutable reference to the configuration
    pub fn config_mut(&mut self) -> &mut AhMuxConfig {
        &mut self.config
    }

    /// Get the current terminal dimensions
    pub fn dimensions(&self) -> (u16, u16) {
        (self.cols, self.rows)
    }

    /// Resize the multiplexer and all tabs
    pub fn resize(&mut self, cols: u16, rows: u16) {
        self.cols = cols;
        self.rows = rows;

        // Calculate the content area (accounting for tab bar if shown)
        let content_area = self.content_area();

        // Resize all tabs
        for tab in self.tabs.values_mut() {
            tab.resize(content_area.width, content_area.height);
            tab.calculate_layout(content_area);
        }
    }

    /// Get the area available for tab content (excluding tab bar)
    fn content_area(&self) -> Rect {
        let tab_bar_height = if self.config.show_tab_bar && self.tabs.len() > 1 {
            1
        } else {
            0
        };

        Rect {
            x: 0,
            y: tab_bar_height,
            width: self.cols,
            height: self.rows.saturating_sub(tab_bar_height),
        }
    }

    /// Create a new tab
    pub fn create_tab(&mut self, title: Option<&str>) -> Result<TabId, MuxError> {
        let tab_id = generate_id("tab");
        let content_area = self.content_area();

        let tab = if let Some(title) = title {
            AhTab::new_with_title(
                tab_id.clone(),
                title.to_string(),
                content_area.width,
                content_area.height,
            )
        } else {
            AhTab::new(tab_id.clone(), content_area.width, content_area.height)
        };

        self.tabs.insert(tab_id.clone(), tab);
        self.tab_order.push(tab_id.clone());

        info!(tab_id = %tab_id, "Created new tab");
        Ok(tab_id)
    }

    /// Close a tab by ID
    pub fn close_tab(&mut self, tab_id: &str) -> Result<(), MuxError> {
        if self.tabs.len() <= 1 {
            return Err(MuxError::Other("Cannot close the last tab".to_string()));
        }

        if let Some(idx) = self.tab_order.iter().position(|id| id == tab_id) {
            self.tab_order.remove(idx);
            self.tabs.remove(tab_id);

            // Adjust active tab index if necessary
            if self.active_tab_index >= self.tab_order.len() {
                self.active_tab_index = self.tab_order.len().saturating_sub(1);
            }

            info!(tab_id = %tab_id, "Closed tab");
        }

        Ok(())
    }

    /// Get the number of tabs
    pub fn tab_count(&self) -> usize {
        self.tabs.len()
    }

    /// Get the active tab
    pub fn active_tab(&self) -> Option<&AhTab> {
        self.tab_order.get(self.active_tab_index).and_then(|id| self.tabs.get(id))
    }

    /// Get a mutable reference to the active tab
    pub fn active_tab_mut(&mut self) -> Option<&mut AhTab> {
        if let Some(id) = self.tab_order.get(self.active_tab_index).cloned() {
            self.tabs.get_mut(&id)
        } else {
            None
        }
    }

    /// Get a tab by ID
    pub fn get_tab(&self, tab_id: &str) -> Option<&AhTab> {
        self.tabs.get(tab_id)
    }

    /// Get a mutable reference to a tab by ID
    pub fn get_tab_mut(&mut self, tab_id: &str) -> Option<&mut AhTab> {
        self.tabs.get_mut(tab_id)
    }

    /// Get the active tab index
    pub fn active_tab_index(&self) -> usize {
        self.active_tab_index
    }

    /// Get the active tab ID
    pub fn active_tab_id(&self) -> Option<&TabId> {
        self.tab_order.get(self.active_tab_index)
    }

    /// Switch to a specific tab by index
    pub fn switch_to_tab(&mut self, index: usize) -> bool {
        if index < self.tab_order.len() {
            self.active_tab_index = index;
            debug!(index, "Switched to tab");
            true
        } else {
            false
        }
    }

    /// Switch to the next tab
    pub fn next_tab(&mut self) {
        if !self.tab_order.is_empty() {
            self.active_tab_index = (self.active_tab_index + 1) % self.tab_order.len();
        }
    }

    /// Switch to the previous tab
    pub fn prev_tab(&mut self) {
        if !self.tab_order.is_empty() {
            self.active_tab_index = if self.active_tab_index == 0 {
                self.tab_order.len() - 1
            } else {
                self.active_tab_index - 1
            };
        }
    }

    /// Split the focused pane in the active tab horizontally
    pub fn split_horizontal(&mut self) -> Result<PaneId, AhMuxError> {
        let content_area = self.content_area();
        let tab = self.active_tab_mut().ok_or(AhMuxError::NoActiveTab)?;
        let new_pane_id = tab.split_focused(
            AhSplitDirection::Horizontal,
            content_area.width,
            content_area.height,
        )?;
        tab.calculate_layout(content_area);
        Ok(new_pane_id)
    }

    /// Split the focused pane in the active tab vertically
    pub fn split_vertical(&mut self) -> Result<PaneId, AhMuxError> {
        let content_area = self.content_area();
        let tab = self.active_tab_mut().ok_or(AhMuxError::NoActiveTab)?;
        let new_pane_id = tab.split_focused(
            AhSplitDirection::Vertical,
            content_area.width,
            content_area.height,
        )?;
        tab.calculate_layout(content_area);
        Ok(new_pane_id)
    }

    /// Close the focused pane in the active tab
    ///
    /// Returns true if the tab still has panes, false if the tab should be closed.
    pub fn close_focused_pane(&mut self) -> bool {
        if let Some(tab) = self.active_tab_mut() {
            tab.close_focused_pane()
        } else {
            false
        }
    }

    /// Toggle zoom on the focused pane in the active tab
    pub fn toggle_zoom(&mut self) {
        if let Some(tab) = self.active_tab_mut() {
            tab.toggle_zoom();
        }
    }

    /// Move focus in the active tab
    pub fn move_focus(&mut self, direction: crate::layout::FocusDirection) -> bool {
        if let Some(tab) = self.active_tab_mut() {
            tab.move_focus(direction)
        } else {
            false
        }
    }

    /// Spawn a shell or command in the focused pane of the active tab
    pub fn spawn_in_focused(
        &mut self,
        command: Option<&str>,
        cwd: Option<&Path>,
        env: Option<&[(&str, &str)]>,
    ) -> Result<(), AhMuxError> {
        let tab = self.active_tab_mut().ok_or(AhMuxError::NoActiveTab)?;
        tab.spawn_in_focused(command, cwd, env)?;
        Ok(())
    }

    /// Replace the process of the pane `pane_id`, in whichever tab holds it,
    /// in place ([`AhPane::respawn`]): the native multiplexer's respawn,
    /// which the `Multiplexer` trait cannot offer through `&self`.
    pub fn respawn_pane(
        &mut self,
        pane_id: &str,
        command: Option<&str>,
        cwd: Option<&Path>,
        env: Option<&[(&str, &str)]>,
    ) -> Result<(), AhMuxError> {
        for tab in self.tabs.values_mut() {
            if tab.respawn_pane(pane_id, command, cwd, env)? {
                return Ok(());
            }
        }
        Err(AhMuxError::PaneNotFound(pane_id.to_string()))
    }

    /// Send a key event to the focused pane
    pub fn send_key(&mut self, key: &crossterm::event::KeyEvent) -> Result<(), AhMuxError> {
        let tab = self.active_tab_mut().ok_or(AhMuxError::NoActiveTab)?;
        tab.send_key_to_focused(key)?;
        Ok(())
    }

    /// Write data to the focused pane
    pub fn write_to_focused(&mut self, data: &[u8]) -> Result<usize, AhMuxError> {
        let tab = self.active_tab_mut().ok_or(AhMuxError::NoActiveTab)?;
        Ok(tab.write_to_focused(data)?)
    }

    /// Process output from all panes in all tabs
    ///
    /// Returns true if any pane had output to process.
    pub fn process_output(&mut self) -> bool {
        let mut had_output = false;

        for tab in self.tabs.values_mut() {
            if tab.process_pane_output() {
                had_output = true;
            }
            tab.check_pane_statuses();
        }

        had_output
    }

    /// Render the multiplexer to a ratatui buffer
    pub fn render(&self, buf: &mut Buffer) {
        let _area = Rect::new(0, 0, self.cols, self.rows);

        // Render tab bar if we have multiple tabs and it's enabled
        if self.config.show_tab_bar && self.tabs.len() > 1 {
            let tab_bar_area = Rect {
                x: 0,
                y: 0,
                width: self.cols,
                height: 1,
            };

            let tabs: Vec<&AhTab> =
                self.tab_order.iter().filter_map(|id| self.tabs.get(id)).collect();
            render_tab_bar(
                &tabs,
                self.active_tab_index,
                tab_bar_area,
                buf,
                &self.config.tab_bar_style,
            );
        }

        // Render the active tab's panes
        if let Some(tab) = self.active_tab() {
            let content_area = self.content_area();
            render_tab_panes(
                tab,
                content_area,
                buf,
                self.config.show_borders,
                &self.config.border_style,
            );
        }
    }

    /// Get all tab IDs in order
    pub fn tab_ids(&self) -> &[TabId] {
        &self.tab_order
    }

    /// Iterator over all tabs
    pub fn tabs(&self) -> impl Iterator<Item = (&TabId, &AhTab)> {
        self.tab_order.iter().filter_map(|id| self.tabs.get(id).map(|tab| (id, tab)))
    }
}

impl Default for AhMultiplexer {
    fn default() -> Self {
        Self::new().expect("Failed to create default AhMultiplexer")
    }
}

// Implement the ah-mux-core Multiplexer trait
impl Multiplexer for AhMultiplexer {
    fn id(&self) -> &'static str {
        "ah"
    }

    fn is_available(&self) -> bool {
        // The native multiplexer is always available
        true
    }

    fn version(&self) -> Option<String> {
        Some(env!("CARGO_PKG_VERSION").to_string())
    }

    #[instrument(skip(self, _opts), fields(multiplexer = "ah"))]
    fn open_window(&self, _opts: &WindowOptions) -> Result<WindowId, MuxError> {
        // For the AH multiplexer, "window" maps to "tab"
        // However, we can't mutate self here due to the trait signature
        // The caller should use create_tab() directly when possible
        //
        // For now, return an error indicating this should be called differently
        // In practice, the TUI integration layer will call create_tab() directly
        Err(MuxError::NotAvailable(
            "Use AhMultiplexer::create_tab() directly for mutable operations",
        ))
    }

    fn split_pane(
        &self,
        _window: Option<&WindowId>,
        _target: Option<&ah_mux_core::PaneId>,
        _dir: SplitDirection,
        _percent: Option<u8>,
        _opts: &CommandOptions,
        _initial_cmd: Option<&str>,
    ) -> Result<ah_mux_core::PaneId, MuxError> {
        // Similar to open_window, we can't mutate self here
        // The TUI integration layer should call split_horizontal() or split_vertical() directly
        Err(MuxError::NotAvailable(
            "Use AhMultiplexer::split_horizontal/vertical() directly for mutable operations",
        ))
    }

    fn run_command(
        &self,
        _pane: &ah_mux_core::PaneId,
        _cmd: &str,
        _opts: &CommandOptions,
    ) -> Result<(), MuxError> {
        // Can't mutate self here
        Err(MuxError::NotAvailable(
            "Use AhMultiplexer::write_to_focused() directly for mutable operations",
        ))
    }

    fn send_text(&self, _pane: &ah_mux_core::PaneId, _text: &str) -> Result<(), MuxError> {
        // Can't mutate self here
        Err(MuxError::NotAvailable(
            "Use AhMultiplexer::write_to_focused() directly for mutable operations",
        ))
    }

    fn respawn_pane(
        &self,
        _pane: &ah_mux_core::PaneId,
        _cmd: &str,
        _opts: &CommandOptions,
    ) -> Result<(), MuxError> {
        // Can't mutate self here. The native multiplexer can respawn in place;
        // a caller holding it as `dyn Multiplexer` must not take this for
        // "no respawn, reopen in a new window".
        Err(MuxError::NotAvailable(
            "Use AhMultiplexer::respawn_pane() directly for mutable operations",
        ))
    }

    fn focus_window(&self, _window: &WindowId) -> Result<(), MuxError> {
        // Can't mutate self here
        Err(MuxError::NotAvailable(
            "Use AhMultiplexer::switch_to_tab() directly for mutable operations",
        ))
    }

    fn focus_pane(&self, _pane: &ah_mux_core::PaneId) -> Result<(), MuxError> {
        // Can't mutate self here
        Err(MuxError::NotAvailable(
            "Use AhTab::focus_pane() directly for mutable operations",
        ))
    }

    fn list_windows(&self, title_substr: Option<&str>) -> Result<Vec<WindowId>, MuxError> {
        let windows: Vec<WindowId> = self
            .tab_order
            .iter()
            .filter(|id| {
                if let Some(substr) = title_substr {
                    self.tabs.get(*id).map(|t| t.title().contains(substr)).unwrap_or(false)
                } else {
                    true
                }
            })
            .cloned()
            .collect();

        Ok(windows)
    }

    fn list_panes(&self, window: &WindowId) -> Result<Vec<ah_mux_core::PaneId>, MuxError> {
        let tab = self.tabs.get(window).ok_or(MuxError::NotFound)?;
        let panes: Vec<ah_mux_core::PaneId> = tab.pane_ids().into_iter().cloned().collect();
        Ok(panes)
    }

    fn current_pane(&self) -> Result<Option<ah_mux_core::PaneId>, MuxError> {
        Ok(self.active_tab().map(|t| t.focused_pane_id().clone()))
    }

    fn current_window(&self) -> Result<Option<WindowId>, MuxError> {
        Ok(self.active_tab_id().cloned())
    }
}

/// Check if the AH multiplexer is requested via environment variable or configuration
pub fn is_ah_mux_requested() -> bool {
    // Check environment variable
    if let Ok(val) = std::env::var("AH_MULTIPLEXER") {
        if val.to_lowercase() == "ah" {
            return true;
        }
    }

    // Configuration file checking would be done by the caller
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verifies multiplexer creation with initial tab
    #[test]
    fn test_multiplexer_creation() {
        let mux = AhMultiplexer::new().unwrap();

        assert_eq!(mux.id(), "ah");
        assert!(mux.is_available());
        assert_eq!(mux.tab_count(), 1);
    }

    /// Verifies creating additional tabs
    #[test]
    fn test_create_tab() {
        let mut mux = AhMultiplexer::new().unwrap();

        let tab_id = mux.create_tab(Some("Test Tab")).unwrap();

        assert_eq!(mux.tab_count(), 2);
        assert!(mux.get_tab(&tab_id).is_some());
    }

    /// Verifies tab switching
    #[test]
    fn test_tab_switching() {
        let mut mux = AhMultiplexer::new().unwrap();
        mux.create_tab(Some("Tab 2")).unwrap();
        mux.create_tab(Some("Tab 3")).unwrap();

        assert_eq!(mux.active_tab_index(), 0);

        mux.next_tab();
        assert_eq!(mux.active_tab_index(), 1);

        mux.next_tab();
        assert_eq!(mux.active_tab_index(), 2);

        mux.next_tab();
        assert_eq!(mux.active_tab_index(), 0); // Wrap around

        mux.prev_tab();
        assert_eq!(mux.active_tab_index(), 2); // Wrap around
    }

    /// Verifies closing a tab
    #[test]
    fn test_close_tab() {
        let mut mux = AhMultiplexer::new().unwrap();
        let tab_id = mux.create_tab(Some("Tab 2")).unwrap();

        assert_eq!(mux.tab_count(), 2);

        mux.close_tab(&tab_id).unwrap();

        assert_eq!(mux.tab_count(), 1);
        assert!(mux.get_tab(&tab_id).is_none());
    }

    /// Verifies cannot close the last tab
    #[test]
    fn test_cannot_close_last_tab() {
        let mut mux = AhMultiplexer::new().unwrap();

        // Get the only tab's ID
        let tab_id = mux.active_tab_id().unwrap().clone();

        // Try to close it - should fail
        let result = mux.close_tab(&tab_id);

        assert!(result.is_err());
        assert_eq!(mux.tab_count(), 1);
    }

    /// Verifies list_windows returns tab IDs
    #[test]
    fn test_list_windows() {
        let mut mux = AhMultiplexer::new().unwrap();
        mux.create_tab(Some("Test Tab")).unwrap();

        let windows = mux.list_windows(None).unwrap();

        assert_eq!(windows.len(), 2);
    }

    /// Verifies list_windows filtering by title
    #[test]
    fn test_list_windows_filter() {
        let mut mux = AhMultiplexer::new().unwrap();
        mux.create_tab(Some("Test Tab")).unwrap();
        mux.create_tab(Some("Another Tab")).unwrap();

        let windows = mux.list_windows(Some("Test")).unwrap();

        assert_eq!(windows.len(), 1);
    }

    /// Verifies resize propagates to all tabs
    #[test]
    fn test_resize() {
        let mut mux = AhMultiplexer::new().unwrap();

        mux.resize(120, 40);

        assert_eq!(mux.dimensions(), (120, 40));
    }

    /// Verifies is_ah_mux_requested when env var is set
    #[test]
    fn test_is_ah_mux_requested() {
        // Save original value
        let original = std::env::var("AH_MULTIPLEXER").ok();

        // Test with env var set
        std::env::set_var("AH_MULTIPLEXER", "ah");
        assert!(is_ah_mux_requested());

        // Test with different value
        std::env::set_var("AH_MULTIPLEXER", "tmux");
        assert!(!is_ah_mux_requested());

        // Restore original
        match original {
            Some(val) => std::env::set_var("AH_MULTIPLEXER", val),
            None => std::env::remove_var("AH_MULTIPLEXER"),
        }
    }
}
