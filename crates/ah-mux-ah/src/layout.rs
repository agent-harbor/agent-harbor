// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tree-based split layout for the AH multiplexer.
//!
//! This module provides a hierarchical layout structure for managing panes within tabs.
//! The layout is organized as a binary tree where each node is either:
//! - A leaf node containing a single pane
//! - A split node containing two children (horizontal or vertical split)
//!
//! The layout engine calculates pane rectangles from available screen area and
//! supports focus navigation between panes.

use ratatui::layout::Rect;
use serde::{Deserialize, Serialize};

/// Unique identifier for a pane within the layout
pub type PaneId = String;

/// Direction of a split in the layout tree
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SplitDirection {
    /// Split horizontally (panes side by side)
    Horizontal,
    /// Split vertically (panes top/bottom)
    Vertical,
}

impl From<ah_mux_core::SplitDirection> for SplitDirection {
    fn from(dir: ah_mux_core::SplitDirection) -> Self {
        match dir {
            ah_mux_core::SplitDirection::Horizontal => SplitDirection::Horizontal,
            ah_mux_core::SplitDirection::Vertical => SplitDirection::Vertical,
            ah_mux_core::SplitDirection::Auto => {
                // Auto defaults to horizontal for now
                SplitDirection::Horizontal
            }
        }
    }
}

/// A node in the layout tree
#[derive(Debug, Clone)]
pub enum LayoutNode {
    /// A leaf node containing a single pane
    Pane {
        /// Unique identifier for the pane
        id: PaneId,
        /// Calculated rectangle for rendering (updated during layout calculation)
        rect: Rect,
    },
    /// A split node containing two children
    Split {
        /// Direction of the split
        direction: SplitDirection,
        /// Ratio of space given to the first child (0.0 to 1.0)
        ratio: f32,
        /// First child (left or top depending on direction)
        first: Box<LayoutNode>,
        /// Second child (right or bottom depending on direction)
        second: Box<LayoutNode>,
    },
}

impl LayoutNode {
    /// Create a new pane leaf node
    pub fn new_pane(id: PaneId) -> Self {
        LayoutNode::Pane {
            id,
            rect: Rect::default(),
        }
    }

    /// Create a new split node
    pub fn new_split(direction: SplitDirection, first: LayoutNode, second: LayoutNode) -> Self {
        LayoutNode::Split {
            direction,
            ratio: 0.5, // Default to equal split
            first: Box::new(first),
            second: Box::new(second),
        }
    }

    /// Create a new split node with a custom ratio
    pub fn new_split_with_ratio(
        direction: SplitDirection,
        ratio: f32,
        first: LayoutNode,
        second: LayoutNode,
    ) -> Self {
        LayoutNode::Split {
            direction,
            ratio: ratio.clamp(0.1, 0.9), // Ensure reasonable bounds
            first: Box::new(first),
            second: Box::new(second),
        }
    }

    /// Calculate rectangles for all panes in the tree given the available area
    pub fn calculate_layout(&mut self, available: Rect) {
        match self {
            LayoutNode::Pane { rect, .. } => {
                *rect = available;
            }
            LayoutNode::Split {
                direction,
                ratio,
                first,
                second,
            } => {
                let (first_rect, second_rect) = split_rect(available, *direction, *ratio);
                first.calculate_layout(first_rect);
                second.calculate_layout(second_rect);
            }
        }
    }

    /// Get the pane ID at the given position, if any
    pub fn pane_at_position(&self, x: u16, y: u16) -> Option<&PaneId> {
        match self {
            LayoutNode::Pane { id, rect } => {
                if rect.contains((x, y).into()) {
                    Some(id)
                } else {
                    None
                }
            }
            LayoutNode::Split { first, second, .. } => {
                first.pane_at_position(x, y).or_else(|| second.pane_at_position(x, y))
            }
        }
    }

    /// Get the rectangle for a specific pane by ID
    pub fn get_pane_rect(&self, pane_id: &str) -> Option<Rect> {
        match self {
            LayoutNode::Pane { id, rect } => {
                if id == pane_id {
                    Some(*rect)
                } else {
                    None
                }
            }
            LayoutNode::Split { first, second, .. } => {
                first.get_pane_rect(pane_id).or_else(|| second.get_pane_rect(pane_id))
            }
        }
    }

    /// Get all pane IDs in the layout
    pub fn all_pane_ids(&self) -> Vec<&PaneId> {
        let mut ids = Vec::new();
        self.collect_pane_ids(&mut ids);
        ids
    }

    fn collect_pane_ids<'a>(&'a self, ids: &mut Vec<&'a PaneId>) {
        match self {
            LayoutNode::Pane { id, .. } => {
                ids.push(id);
            }
            LayoutNode::Split { first, second, .. } => {
                first.collect_pane_ids(ids);
                second.collect_pane_ids(ids);
            }
        }
    }

    /// Count the total number of panes in the layout
    pub fn pane_count(&self) -> usize {
        match self {
            LayoutNode::Pane { .. } => 1,
            LayoutNode::Split { first, second, .. } => first.pane_count() + second.pane_count(),
        }
    }

    /// Find the pane in a specific direction from the given pane
    ///
    /// Returns the ID of the adjacent pane in the specified direction, if any.
    pub fn find_adjacent_pane(
        &self,
        from_pane: &str,
        direction: FocusDirection,
    ) -> Option<&PaneId> {
        let rect = self.get_pane_rect(from_pane)?;

        // Calculate a reference point for searching
        let (search_x, search_y) = match direction {
            FocusDirection::Left => (rect.x.saturating_sub(1), rect.y + rect.height / 2),
            FocusDirection::Right => (rect.x + rect.width, rect.y + rect.height / 2),
            FocusDirection::Up => (rect.x + rect.width / 2, rect.y.saturating_sub(1)),
            FocusDirection::Down => (rect.x + rect.width / 2, rect.y + rect.height),
        };

        self.pane_at_position(search_x, search_y).filter(|id| *id != from_pane)
    }

    /// Split a pane in the specified direction, creating a new pane
    ///
    /// Returns the ID of the newly created pane, or None if the pane was not found.
    pub fn split_pane(
        &mut self,
        pane_id: &str,
        direction: SplitDirection,
        new_pane_id: PaneId,
    ) -> Option<PaneId> {
        self.split_pane_inner(pane_id, direction, new_pane_id, 0.5)
    }

    /// Split a pane with a specific size ratio
    pub fn split_pane_with_ratio(
        &mut self,
        pane_id: &str,
        direction: SplitDirection,
        new_pane_id: PaneId,
        ratio: f32,
    ) -> Option<PaneId> {
        self.split_pane_inner(pane_id, direction, new_pane_id, ratio)
    }

    fn split_pane_inner(
        &mut self,
        pane_id: &str,
        direction: SplitDirection,
        new_pane_id: PaneId,
        ratio: f32,
    ) -> Option<PaneId> {
        match self {
            LayoutNode::Pane { id, rect } => {
                if id == pane_id {
                    // Replace this pane with a split containing the original and new pane
                    let original_pane = LayoutNode::Pane {
                        id: id.clone(),
                        rect: *rect,
                    };
                    let new_pane = LayoutNode::new_pane(new_pane_id.clone());

                    *self =
                        LayoutNode::new_split_with_ratio(direction, ratio, original_pane, new_pane);
                    Some(new_pane_id)
                } else {
                    None
                }
            }
            LayoutNode::Split { first, second, .. } => first
                .split_pane_inner(pane_id, direction, new_pane_id.clone(), ratio)
                .or_else(|| second.split_pane_inner(pane_id, direction, new_pane_id, ratio)),
        }
    }

    /// Remove a pane from the layout
    ///
    /// Returns true if the pane was found and removed. If the layout becomes empty,
    /// returns None to indicate the entire layout should be removed.
    pub fn remove_pane(&mut self, pane_id: &str) -> RemoveResult {
        match self {
            LayoutNode::Pane { id, .. } => {
                if id == pane_id {
                    RemoveResult::RemovedSelf
                } else {
                    RemoveResult::NotFound
                }
            }
            LayoutNode::Split { first, second, .. } => {
                // Try to remove from first child
                match first.remove_pane(pane_id) {
                    RemoveResult::RemovedSelf => {
                        // First child was the target pane - replace self with second child
                        *self = *second.clone();
                        RemoveResult::Removed
                    }
                    RemoveResult::Removed => RemoveResult::Removed,
                    RemoveResult::NotFound => {
                        // Try second child
                        match second.remove_pane(pane_id) {
                            RemoveResult::RemovedSelf => {
                                // Second child was the target - replace self with first child
                                *self = *first.clone();
                                RemoveResult::Removed
                            }
                            result => result,
                        }
                    }
                }
            }
        }
    }
}

/// Result of a pane removal operation
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoveResult {
    /// The target pane was found and removed
    Removed,
    /// This node itself should be removed (it was the target pane)
    RemovedSelf,
    /// The target pane was not found in this subtree
    NotFound,
}

/// Direction for focus navigation between panes
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusDirection {
    Left,
    Right,
    Up,
    Down,
}

/// Split a rectangle into two parts based on direction and ratio
fn split_rect(rect: Rect, direction: SplitDirection, ratio: f32) -> (Rect, Rect) {
    match direction {
        SplitDirection::Horizontal => {
            let first_width = ((rect.width as f32) * ratio) as u16;
            let second_width = rect.width.saturating_sub(first_width);

            let first = Rect {
                x: rect.x,
                y: rect.y,
                width: first_width,
                height: rect.height,
            };
            let second = Rect {
                x: rect.x + first_width,
                y: rect.y,
                width: second_width,
                height: rect.height,
            };
            (first, second)
        }
        SplitDirection::Vertical => {
            let first_height = ((rect.height as f32) * ratio) as u16;
            let second_height = rect.height.saturating_sub(first_height);

            let first = Rect {
                x: rect.x,
                y: rect.y,
                width: rect.width,
                height: first_height,
            };
            let second = Rect {
                x: rect.x,
                y: rect.y + first_height,
                width: rect.width,
                height: second_height,
            };
            (first, second)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verifies basic pane creation and rect calculation
    #[test]
    fn test_single_pane_layout() {
        let mut layout = LayoutNode::new_pane("pane-1".to_string());
        let area = Rect::new(0, 0, 100, 50);

        layout.calculate_layout(area);

        assert_eq!(layout.get_pane_rect("pane-1"), Some(area));
        assert_eq!(layout.pane_count(), 1);
    }

    /// Verifies horizontal split creates side-by-side panes
    #[test]
    fn test_horizontal_split_layout() {
        let first = LayoutNode::new_pane("pane-1".to_string());
        let second = LayoutNode::new_pane("pane-2".to_string());
        let mut layout = LayoutNode::new_split(SplitDirection::Horizontal, first, second);

        let area = Rect::new(0, 0, 100, 50);
        layout.calculate_layout(area);

        let rect1 = layout.get_pane_rect("pane-1").unwrap();
        let rect2 = layout.get_pane_rect("pane-2").unwrap();

        // First pane should be on the left
        assert_eq!(rect1.x, 0);
        assert_eq!(rect1.width, 50);

        // Second pane should be on the right
        assert_eq!(rect2.x, 50);
        assert_eq!(rect2.width, 50);

        // Both should have full height
        assert_eq!(rect1.height, 50);
        assert_eq!(rect2.height, 50);
    }

    /// Verifies vertical split creates top/bottom panes
    #[test]
    fn test_vertical_split_layout() {
        let first = LayoutNode::new_pane("pane-1".to_string());
        let second = LayoutNode::new_pane("pane-2".to_string());
        let mut layout = LayoutNode::new_split(SplitDirection::Vertical, first, second);

        let area = Rect::new(0, 0, 100, 50);
        layout.calculate_layout(area);

        let rect1 = layout.get_pane_rect("pane-1").unwrap();
        let rect2 = layout.get_pane_rect("pane-2").unwrap();

        // First pane should be on top
        assert_eq!(rect1.y, 0);
        assert_eq!(rect1.height, 25);

        // Second pane should be on bottom
        assert_eq!(rect2.y, 25);
        assert_eq!(rect2.height, 25);

        // Both should have full width
        assert_eq!(rect1.width, 100);
        assert_eq!(rect2.width, 100);
    }

    /// Verifies splitting an existing pane
    #[test]
    fn test_split_existing_pane() {
        let mut layout = LayoutNode::new_pane("pane-1".to_string());

        let new_id = layout.split_pane("pane-1", SplitDirection::Horizontal, "pane-2".to_string());

        assert_eq!(new_id, Some("pane-2".to_string()));
        assert_eq!(layout.pane_count(), 2);

        let ids = layout.all_pane_ids();
        assert!(ids.contains(&&"pane-1".to_string()));
        assert!(ids.contains(&&"pane-2".to_string()));
    }

    /// Verifies pane removal collapses the split
    #[test]
    fn test_remove_pane() {
        let first = LayoutNode::new_pane("pane-1".to_string());
        let second = LayoutNode::new_pane("pane-2".to_string());
        let mut layout = LayoutNode::new_split(SplitDirection::Horizontal, first, second);

        let result = layout.remove_pane("pane-1");

        assert_eq!(result, RemoveResult::Removed);
        assert_eq!(layout.pane_count(), 1);

        // Layout should now be just pane-2
        let ids = layout.all_pane_ids();
        assert_eq!(ids.len(), 1);
        assert!(ids.contains(&&"pane-2".to_string()));
    }

    /// Verifies pane_at_position finds the correct pane
    #[test]
    fn test_pane_at_position() {
        let first = LayoutNode::new_pane("pane-1".to_string());
        let second = LayoutNode::new_pane("pane-2".to_string());
        let mut layout = LayoutNode::new_split(SplitDirection::Horizontal, first, second);

        let area = Rect::new(0, 0, 100, 50);
        layout.calculate_layout(area);

        // Point in first pane (left half)
        assert_eq!(layout.pane_at_position(25, 25), Some(&"pane-1".to_string()));

        // Point in second pane (right half)
        assert_eq!(layout.pane_at_position(75, 25), Some(&"pane-2".to_string()));

        // Point outside bounds
        assert_eq!(layout.pane_at_position(200, 200), None);
    }

    /// Verifies adjacent pane finding for focus navigation
    #[test]
    fn test_find_adjacent_pane() {
        let first = LayoutNode::new_pane("pane-1".to_string());
        let second = LayoutNode::new_pane("pane-2".to_string());
        let mut layout = LayoutNode::new_split(SplitDirection::Horizontal, first, second);

        let area = Rect::new(0, 0, 100, 50);
        layout.calculate_layout(area);

        // From pane-1, going right should find pane-2
        assert_eq!(
            layout.find_adjacent_pane("pane-1", FocusDirection::Right),
            Some(&"pane-2".to_string())
        );

        // From pane-2, going left should find pane-1
        assert_eq!(
            layout.find_adjacent_pane("pane-2", FocusDirection::Left),
            Some(&"pane-1".to_string())
        );

        // From pane-1, going left should find nothing
        assert_eq!(
            layout.find_adjacent_pane("pane-1", FocusDirection::Left),
            None
        );
    }
}
