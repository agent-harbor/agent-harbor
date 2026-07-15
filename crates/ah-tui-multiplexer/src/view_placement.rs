// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared `SplitMode` → view-placement mapping
//! (Session-Viewer-UI-Extensions M3).
//!
//! The TUI dashboard already maps a task's [`SplitMode`] onto a multiplexer
//! layout when it opens a new session window (see
//! [`crate::session_launcher::SessionLauncher::launch_via_task_manager`]):
//! `none` opens a full-screen window, anything else splits the current window in
//! the requested direction. The consolidated view-composition layer (M3) hosts
//! *additional* views inside the session viewer using the **same** rule, so this
//! module extracts that mapping into one pure function reused by both the
//! launcher and the in-viewer compositor — rather than a parallel scheme.

use ah_domain_types::SplitMode;
use ah_mux_core::SplitDirection;

/// How a view should be laid out for a given [`SplitMode`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewPlacement {
    /// `SplitMode::None` — the view takes the whole surface (a full-screen
    /// window / tab); the previous view continues underneath it.
    FullScreen,
    /// Any other mode — the view is a split of the current surface in the
    /// resolved direction (`Auto` lets the layout engine decide).
    Split(SplitDirection),
}

impl ViewPlacement {
    /// Whether this placement is full-screen (`SplitMode::None`).
    pub fn is_full_screen(&self) -> bool {
        matches!(self, ViewPlacement::FullScreen)
    }

    /// The split direction, if this placement is a split.
    pub fn split_direction(&self) -> Option<SplitDirection> {
        match self {
            ViewPlacement::FullScreen => None,
            ViewPlacement::Split(dir) => Some(*dir),
        }
    }
}

/// Map a [`SplitMode`] onto a [`ViewPlacement`] — the single algorithm shared by
/// the session launcher and the in-viewer view-composition layer.
///
/// - `None` = full-screen window,
/// - `Horizontal` / `Vertical` = split in that direction,
/// - `Auto` = split, direction chosen by the layout engine.
pub fn view_placement_for_split_mode(mode: SplitMode) -> ViewPlacement {
    match mode {
        SplitMode::None => ViewPlacement::FullScreen,
        SplitMode::Horizontal => ViewPlacement::Split(SplitDirection::Horizontal),
        SplitMode::Vertical => ViewPlacement::Split(SplitDirection::Vertical),
        SplitMode::Auto => ViewPlacement::Split(SplitDirection::Auto),
    }
}

/// The split direction used when laying out a session window for `mode`.
///
/// Reused by [`crate::session_launcher`] so its `SplitDirection` selection is the
/// same code path as the in-viewer compositor. `None` has no split direction of
/// its own (it opens a fresh window); it falls back to `Auto` for the rare call
/// sites that still ask for a direction.
pub fn split_direction_for_split_mode(mode: SplitMode) -> SplitDirection {
    view_placement_for_split_mode(mode)
        .split_direction()
        .unwrap_or(SplitDirection::Auto)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn none_is_full_screen() {
        assert_eq!(
            view_placement_for_split_mode(SplitMode::None),
            ViewPlacement::FullScreen
        );
        assert!(view_placement_for_split_mode(SplitMode::None).is_full_screen());
    }

    #[test]
    fn directions_map_to_splits() {
        assert_eq!(
            view_placement_for_split_mode(SplitMode::Horizontal),
            ViewPlacement::Split(SplitDirection::Horizontal)
        );
        assert_eq!(
            view_placement_for_split_mode(SplitMode::Vertical),
            ViewPlacement::Split(SplitDirection::Vertical)
        );
        assert_eq!(
            view_placement_for_split_mode(SplitMode::Auto),
            ViewPlacement::Split(SplitDirection::Auto)
        );
    }
}
