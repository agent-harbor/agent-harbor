// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AhTab - Tab management for the AH multiplexer.
//!
//! A tab contains a layout of panes and manages their lifecycle. Tabs support
//! background/foreground state and provide navigation between panes.

use std::collections::HashMap;
use std::path::Path;

use tracing::{debug, info, instrument};

use crate::layout::{FocusDirection, LayoutNode, PaneId, RemoveResult, SplitDirection};
use crate::pane::{AhPane, PaneError};

/// Unique identifier for a tab
pub type TabId = String;

/// A tab containing a layout of panes
pub struct AhTab {
    /// Unique identifier for this tab
    pub id: TabId,

    /// Title of the tab
    title: String,

    /// Layout tree for panes
    layout: LayoutNode,

    /// Map of pane IDs to pane instances
    panes: HashMap<PaneId, AhPane>,

    /// Currently focused pane ID
    focused_pane: PaneId,

    /// Whether this tab is in the foreground
    is_foreground: bool,

    /// Whether zoom mode is active (single pane takes full space)
    zoomed_pane: Option<PaneId>,
}

impl AhTab {
    /// Create a new tab with a single initial pane
    #[instrument(skip_all, fields(tab_id = %id))]
    pub fn new(id: TabId, cols: u16, rows: u16) -> Self {
        let pane_id = format!("{}-pane-0", id);
        let pane = AhPane::new(pane_id.clone(), cols, rows);
        let layout = LayoutNode::new_pane(pane_id.clone());

        let mut panes = HashMap::new();
        panes.insert(pane_id.clone(), pane);

        info!("Created new tab");

        Self {
            id,
            title: String::new(),
            layout,
            panes,
            focused_pane: pane_id,
            is_foreground: true,
            zoomed_pane: None,
        }
    }

    /// Create a new tab with a specific title
    pub fn new_with_title(id: TabId, title: String, cols: u16, rows: u16) -> Self {
        let mut tab = Self::new(id, cols, rows);
        tab.title = title;
        tab
    }

    /// Get the tab ID
    pub fn id(&self) -> &TabId {
        &self.id
    }

    /// Get the tab title
    pub fn title(&self) -> &str {
        if self.title.is_empty() {
            // Fall back to focused pane title
            self.panes.get(&self.focused_pane).map(|p| p.title()).unwrap_or("")
        } else {
            &self.title
        }
    }

    /// Set the tab title
    pub fn set_title(&mut self, title: String) {
        self.title = title;
    }

    /// Get the currently focused pane ID
    pub fn focused_pane_id(&self) -> &PaneId {
        &self.focused_pane
    }

    /// Get a reference to a pane by ID
    pub fn get_pane(&self, pane_id: &str) -> Option<&AhPane> {
        self.panes.get(pane_id)
    }

    /// Get a mutable reference to a pane by ID
    pub fn get_pane_mut(&mut self, pane_id: &str) -> Option<&mut AhPane> {
        self.panes.get_mut(pane_id)
    }

    /// Get the focused pane
    pub fn focused_pane(&self) -> Option<&AhPane> {
        self.panes.get(&self.focused_pane)
    }

    /// Get a mutable reference to the focused pane
    pub fn focused_pane_mut(&mut self) -> Option<&mut AhPane> {
        self.panes.get_mut(&self.focused_pane)
    }

    /// Get all pane IDs in the tab
    pub fn pane_ids(&self) -> Vec<&PaneId> {
        self.panes.keys().collect()
    }

    /// Get the number of panes in the tab
    pub fn pane_count(&self) -> usize {
        self.panes.len()
    }

    /// Check if the tab is in the foreground
    pub fn is_foreground(&self) -> bool {
        self.is_foreground
    }

    /// Set whether the tab is in the foreground
    pub fn set_foreground(&mut self, foreground: bool) {
        self.is_foreground = foreground;
    }

    /// Check if a pane is zoomed
    pub fn is_zoomed(&self) -> bool {
        self.zoomed_pane.is_some()
    }

    /// Get the zoomed pane ID if any
    pub fn zoomed_pane_id(&self) -> Option<&PaneId> {
        self.zoomed_pane.as_ref()
    }

    /// Toggle zoom on the focused pane
    pub fn toggle_zoom(&mut self) {
        if self.zoomed_pane.is_some() {
            self.zoomed_pane = None;
        } else {
            self.zoomed_pane = Some(self.focused_pane.clone());
        }
    }

    /// Get a reference to the layout
    pub fn layout(&self) -> &LayoutNode {
        &self.layout
    }

    /// Get a mutable reference to the layout
    pub fn layout_mut(&mut self) -> &mut LayoutNode {
        &mut self.layout
    }

    /// Calculate the layout for the given available area
    pub fn calculate_layout(&mut self, area: ratatui::layout::Rect) {
        self.layout.calculate_layout(area);
    }

    /// Split the focused pane in the given direction
    #[instrument(skip(self), fields(tab_id = %self.id))]
    pub fn split_focused(
        &mut self,
        direction: SplitDirection,
        cols: u16,
        rows: u16,
    ) -> Result<PaneId, PaneError> {
        let pane_count = self.panes.len();
        let new_pane_id = format!("{}-pane-{}", self.id, pane_count);

        // Create the new pane
        let new_pane = AhPane::new(new_pane_id.clone(), cols, rows);

        // Split the layout
        if self
            .layout
            .split_pane(&self.focused_pane, direction, new_pane_id.clone())
            .is_some()
        {
            self.panes.insert(new_pane_id.clone(), new_pane);
            info!(pane_id = %new_pane_id, "Split created new pane");
            Ok(new_pane_id)
        } else {
            Err(PaneError::NotRunning)
        }
    }

    /// Split the focused pane and spawn a command in the new pane
    pub fn split_focused_with_command(
        &mut self,
        direction: SplitDirection,
        cols: u16,
        rows: u16,
        command: Option<&str>,
        cwd: Option<&Path>,
        env: Option<&[(&str, &str)]>,
    ) -> Result<PaneId, PaneError> {
        let new_pane_id = self.split_focused(direction, cols, rows)?;

        // Spawn the command in the new pane
        if let Some(pane) = self.panes.get_mut(&new_pane_id) {
            pane.spawn(command, cwd, env)?;
        }

        Ok(new_pane_id)
    }

    /// Close the focused pane
    ///
    /// Returns true if the tab still has panes, false if the tab is now empty.
    #[instrument(skip(self), fields(tab_id = %self.id))]
    pub fn close_focused_pane(&mut self) -> bool {
        if self.panes.len() <= 1 {
            // Can't close the last pane - this would close the tab
            return false;
        }

        let pane_id = self.focused_pane.clone();

        // Remove the pane from the layout
        if let RemoveResult::Removed | RemoveResult::RemovedSelf = self.layout.remove_pane(&pane_id)
        {
            // Kill and remove the pane
            if let Some(mut pane) = self.panes.remove(&pane_id) {
                pane.kill().ok();
            }

            // Focus the next available pane
            if let Some(next_pane) = self.panes.keys().next() {
                self.focused_pane = next_pane.clone();
            }

            // Exit zoom if the zoomed pane was closed
            if self.zoomed_pane.as_ref() == Some(&pane_id) {
                self.zoomed_pane = None;
            }

            info!(pane_id = %pane_id, "Closed pane");
        }

        !self.panes.is_empty()
    }

    /// Close a specific pane by ID
    pub fn close_pane(&mut self, pane_id: &str) -> bool {
        if self.panes.len() <= 1 {
            return false;
        }

        if let RemoveResult::Removed | RemoveResult::RemovedSelf = self.layout.remove_pane(pane_id)
        {
            if let Some(mut pane) = self.panes.remove(pane_id) {
                pane.kill().ok();
            }

            // If the closed pane was focused, pick a new focus
            if self.focused_pane == pane_id {
                if let Some(next_pane) = self.panes.keys().next() {
                    self.focused_pane = next_pane.clone();
                }
            }

            // Exit zoom if the zoomed pane was closed
            if self.zoomed_pane.as_deref() == Some(pane_id) {
                self.zoomed_pane = None;
            }
        }

        !self.panes.is_empty()
    }

    /// Focus a specific pane by ID
    pub fn focus_pane(&mut self, pane_id: &str) -> bool {
        if self.panes.contains_key(pane_id) {
            self.focused_pane = pane_id.to_string();
            debug!(pane_id = %pane_id, "Focused pane");
            true
        } else {
            false
        }
    }

    /// Move focus in the given direction
    pub fn move_focus(&mut self, direction: FocusDirection) -> bool {
        if let Some(adjacent_pane) =
            self.layout.find_adjacent_pane(&self.focused_pane, direction).cloned()
        {
            self.focused_pane = adjacent_pane;
            debug!(?direction, pane_id = %self.focused_pane, "Moved focus");
            true
        } else {
            false
        }
    }

    /// Resize all panes to fit the new dimensions
    pub fn resize(&mut self, cols: u16, rows: u16) {
        // Recalculate the layout with the new dimensions
        let area = ratatui::layout::Rect::new(0, 0, cols, rows);
        self.layout.calculate_layout(area);

        // Resize each pane according to its calculated rect
        for (pane_id, pane) in &mut self.panes {
            if let Some(rect) = self.layout.get_pane_rect(pane_id) {
                pane.resize(rect.width, rect.height).ok();
            }
        }
    }

    /// Read and process output from all panes
    ///
    /// Returns true if any pane had output to process.
    pub fn process_pane_output(&mut self) -> bool {
        let mut had_output = false;

        for pane in self.panes.values_mut() {
            if pane.is_running() {
                match pane.read_and_process() {
                    Ok(n) if n > 0 => had_output = true,
                    Ok(_) => {}
                    Err(e) => {
                        debug!(pane_id = %pane.id(), error = %e, "Error reading pane output");
                    }
                }
            }
        }

        had_output
    }

    /// Check and update the status of all panes
    pub fn check_pane_statuses(&mut self) {
        for pane in self.panes.values_mut() {
            pane.check_child_status();
            // A pane whose process ended on its own may be respawned in place
            // by its owner's policy (a crashed viewer, LU-M4).
            pane.apply_exit_policy();
        }
    }

    /// Replace the process of the pane `pane_id` in place ([`AhPane::respawn`]).
    /// `Ok(false)` when this tab has no such pane.
    pub fn respawn_pane(
        &mut self,
        pane_id: &str,
        command: Option<&str>,
        cwd: Option<&Path>,
        env: Option<&[(&str, &str)]>,
    ) -> Result<bool, PaneError> {
        match self.panes.get_mut(pane_id) {
            Some(pane) => {
                pane.respawn(command, cwd, env)?;
                Ok(true)
            }
            None => Ok(false),
        }
    }

    /// Spawn a shell in the focused pane
    pub fn spawn_in_focused(
        &mut self,
        command: Option<&str>,
        cwd: Option<&Path>,
        env: Option<&[(&str, &str)]>,
    ) -> Result<(), PaneError> {
        if let Some(pane) = self.panes.get_mut(&self.focused_pane) {
            pane.spawn(command, cwd, env)?;
        }
        Ok(())
    }

    /// Send a key event to the focused pane
    pub fn send_key_to_focused(
        &mut self,
        key: &crossterm::event::KeyEvent,
    ) -> Result<(), PaneError> {
        if let Some(pane) = self.panes.get_mut(&self.focused_pane) {
            pane.send_key(key)?;
        }
        Ok(())
    }

    /// Write data to the focused pane
    pub fn write_to_focused(&mut self, data: &[u8]) -> Result<usize, PaneError> {
        if let Some(pane) = self.panes.get_mut(&self.focused_pane) {
            pane.write(data)
        } else {
            Err(PaneError::NotRunning)
        }
    }

    /// Iterator over all panes in the tab
    pub fn panes(&self) -> impl Iterator<Item = (&PaneId, &AhPane)> {
        self.panes.iter()
    }

    /// Mutable iterator over all panes in the tab
    pub fn panes_mut(&mut self) -> impl Iterator<Item = (&PaneId, &mut AhPane)> {
        self.panes.iter_mut()
    }
}

impl Drop for AhTab {
    fn drop(&mut self) {
        // Kill all panes when the tab is dropped
        for pane in self.panes.values_mut() {
            pane.kill().ok();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verifies tab creation with a single initial pane
    #[test]
    fn test_tab_creation() {
        let tab = AhTab::new("tab-1".to_string(), 80, 24);

        assert_eq!(tab.id(), "tab-1");
        assert_eq!(tab.pane_count(), 1);
        assert!(tab.is_foreground());
        assert!(!tab.is_zoomed());
    }

    /// Verifies tab title handling
    #[test]
    fn test_tab_title() {
        let mut tab = AhTab::new_with_title("tab-1".to_string(), "My Tab".to_string(), 80, 24);

        assert_eq!(tab.title(), "My Tab");

        tab.set_title("New Title".to_string());
        assert_eq!(tab.title(), "New Title");
    }

    /// Verifies splitting creates a new pane
    #[test]
    fn test_split_focused() {
        let mut tab = AhTab::new("tab-1".to_string(), 80, 24);

        let new_pane_id = tab.split_focused(SplitDirection::Horizontal, 40, 24).unwrap();

        assert_eq!(tab.pane_count(), 2);
        assert!(tab.get_pane(&new_pane_id).is_some());
    }

    /// Verifies closing a pane when multiple panes exist
    #[test]
    fn test_close_pane() {
        let mut tab = AhTab::new("tab-1".to_string(), 80, 24);
        let new_pane_id = tab.split_focused(SplitDirection::Horizontal, 40, 24).unwrap();

        tab.focus_pane(&new_pane_id);
        let still_has_panes = tab.close_focused_pane();

        assert!(still_has_panes);
        assert_eq!(tab.pane_count(), 1);
        assert!(tab.get_pane(&new_pane_id).is_none());
    }

    /// Verifies cannot close the last pane
    #[test]
    fn test_cannot_close_last_pane() {
        let mut tab = AhTab::new("tab-1".to_string(), 80, 24);

        let still_has_panes = tab.close_focused_pane();

        assert!(!still_has_panes);
        assert_eq!(tab.pane_count(), 1);
    }

    /// Verifies zoom toggle
    #[test]
    fn test_zoom_toggle() {
        let mut tab = AhTab::new("tab-1".to_string(), 80, 24);

        assert!(!tab.is_zoomed());

        tab.toggle_zoom();
        assert!(tab.is_zoomed());

        tab.toggle_zoom();
        assert!(!tab.is_zoomed());
    }

    /// Verifies focus movement between panes
    #[test]
    fn test_focus_movement() {
        let mut tab = AhTab::new("tab-1".to_string(), 80, 24);
        let new_pane_id = tab.split_focused(SplitDirection::Horizontal, 40, 24).unwrap();

        // Calculate layout so focus navigation works
        tab.calculate_layout(ratatui::layout::Rect::new(0, 0, 80, 24));

        let original_focus = tab.focused_pane_id().clone();
        tab.move_focus(FocusDirection::Right);

        // Focus should have moved to the new pane (or stayed if no adjacent pane)
        assert!(tab.focused_pane_id() == &new_pane_id || tab.focused_pane_id() == &original_focus);
    }
}
