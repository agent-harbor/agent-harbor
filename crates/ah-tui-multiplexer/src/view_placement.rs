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
use ah_mux_core::{CommandOptions, Multiplexer, MuxError, PaneId, SplitDirection};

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

/// The pane marker every pane the viewer's split routine opens under an outer
/// multiplexer carries; its value is the anchor's pane id
/// (`specs/Clickable-Identifiers.md` § Split routine, "Marking":
/// `ah_side_split=<anchor pane id>`).
pub const SIDE_SPLIT_MARKER: &str = "ah_side_split";

/// Which pane the next view beside the viewer splits
/// (`specs/Clickable-Identifiers.md` § Split routine, "Layout").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SideSplitTarget {
    /// No view is open beside the anchor yet: the anchor is split once, and
    /// the new view takes the other half as the side split.
    Anchor,
    /// The side split already holds views: the one at this index (in the
    /// order they were opened) is split in half.
    SidePane(usize),
}

/// The layout planner: pure arithmetic over the shares of the panes the
/// routine opened. The anchor keeps half the window and is never split a
/// second time; the first view takes the other half, and each later view
/// splits the largest of the routine's panes, the most recently opened among
/// equals, in half. `opened` is how many of the routine's panes are open,
/// in the order they were opened.
///
/// Every split halves its pane, so a pane's share is `1 / 2^depth`; the
/// planner replays the splits that produced `opened` panes and picks the
/// next one. It assumes the open panes are the ones it made, in order (a
/// pane the user closed in between makes the replay approximate: it then
/// splits a pane that is no smaller than the others, never the anchor).
pub fn plan_side_split(opened: usize) -> SideSplitTarget {
    if opened == 0 {
        return SideSplitTarget::Anchor;
    }
    // The first view takes half the window: depth 1.
    let mut depths: Vec<u32> = vec![1];
    let largest = |depths: &[u32]| {
        // The largest share is the smallest depth; among equals the most
        // recently opened (the last index).
        let min = depths.iter().copied().min().unwrap_or(1);
        depths.iter().rposition(|d| *d == min).unwrap_or(0)
    };
    while depths.len() < opened {
        let target = largest(&depths);
        depths[target] += 1;
        depths.push(depths[target]);
    }
    SideSplitTarget::SidePane(largest(&depths))
}

/// Whether the viewer's split routine may lay a view out in `mux`, the outer
/// multiplexer: the backend-selection point of the routine
/// (`specs/Clickable-Identifiers.md` § Split routine). The routine uses an
/// outer multiplexer's `split_pane` only "under an outer multiplexer that
/// can split", and composes the built-in multiplexer inside the viewer's own
/// surface otherwise; and its anchor "keeps half of the window and is never
/// split twice", which takes a split of a pane the routine chooses. So a
/// backend that cannot split a chosen pane
/// ([`Multiplexer::can_split_a_chosen_pane`]: GNU screen, and zellij older
/// than 0.44) counts as one that cannot split, and the view goes to the
/// viewer's built-in split.
pub fn outer_multiplexer_can_split(mux: &(impl Multiplexer + ?Sized)) -> bool {
    mux.can_split_a_chosen_pane()
}

/// The viewer's own pane in `mux`, the routine's anchor: `$TMUX_PANE` under
/// tmux (the id tmux keeps for the pane's lifetime), else what the backend
/// reports as this process's pane. `None` outside a pane.
pub fn viewer_anchor_pane(mux: &(impl Multiplexer + ?Sized)) -> Option<PaneId> {
    if mux.id() == "tmux" {
        return std::env::var("TMUX_PANE").ok().filter(|pane| !pane.is_empty());
    }
    mux.current_pane().ok().flatten()
}

/// Open a view beside the viewer under an outer multiplexer, running
/// `command` (a shell command line) in the new pane, which is returned: the
/// outer-multiplexer side of the viewer's one split routine
/// (`specs/Clickable-Identifiers.md` § Split routine, CLK-AREQ8). The editor
/// a click opens (`ah-tui`'s `dispatch_external_editor_open`) and a
/// workspace tool with `placement = split`
/// ([`crate::workspace_tool_placement`]) both come here, so neither splits
/// the multiplexer itself.
///
/// The anchor is the viewer's pane ([`viewer_anchor_pane`]). The panes the
/// routine opened beside it are found by their marker
/// ([`SIDE_SPLIT_MARKER`] `= <anchor>`), so a request finds them whichever
/// process opened them; [`plan_side_split`] picks the pane to split, which is
/// split in half in `direction` (`session-viewer.side-split-direction`), and
/// the new pane is marked. Without an anchor (not inside a pane of `mux`)
/// the current pane is split and nothing is marked.
///
/// A backend whose `split_pane` splits the focused pane whatever the target
/// ([`Multiplexer::split_pane_splits_the_focused_pane`]: zellij) has the
/// planned pane focused first, as the section's "zellij" paragraph
/// requires; otherwise the anchor, which has the focus while the user works
/// in the viewer, would be split again. A backend that can neither target
/// nor focus a pane (GNU screen) is not one the routine splits: callers
/// check [`outer_multiplexer_can_split`] first and lay the view out inside
/// the viewer.
///
/// The marker a pane gets here is one of possibly several: a caller may
/// mark the returned pane with its own key too (a workspace tool's
/// `ah_workspace_tool`), and every backend keeps both
/// ([`Multiplexer::tag_pane`]; zellij and GNU screen in one visible name,
/// [`ah_mux_core::merge_pane_marker_name`]).
pub fn split_beside_viewer(
    mux: &(impl Multiplexer + ?Sized),
    direction: SplitDirection,
    cwd: Option<&std::path::Path>,
    command: &str,
) -> Result<PaneId, MuxError> {
    let options = CommandOptions { cwd, env: None };
    let Some(anchor) = viewer_anchor_pane(mux) else {
        return mux.split_pane(None, None, direction, None, &options, Some(command));
    };
    let mut side = match mux.find_tagged_panes(SIDE_SPLIT_MARKER, &anchor) {
        Ok(panes) => panes,
        // A backend without pane markers cannot find its side split again:
        // each request then splits the anchor's other half anew.
        Err(MuxError::NotAvailable(_)) => Vec::new(),
        Err(err) => return Err(err),
    };
    // Opening order, which the pane ids tell ([`pane_creation_order`]).
    side.sort_by_key(|tagged| pane_creation_order(&tagged.pane));
    let target = match plan_side_split(side.len()) {
        SideSplitTarget::Anchor => anchor.clone(),
        SideSplitTarget::SidePane(index) => side[index].pane.clone(),
    };
    // The zellij applier: focus the planned pane, then split. Known limit
    // (operator decision 2026-12-03): on zellij 0.44.1 `focus-pane-id` does
    // not move the focus `zellij run` follows (a pane `run` opened from the
    // CLI keeps a focus of its own), so `run` splits the newest pane. The
    // first three views still land where the planner puts them (the newest
    // pane is the planned one) and the session's pane is split only once;
    // from the fourth view on zellij halves the newest side pane instead of
    // the planner's largest. Kept for zellij versions that honour the focus
    // (`issues/2026-12-03-zellij-0-44-run-ignores-focus-pane-id-so-the-split-routine-halves-the-newest-side-pane.org`).
    if mux.split_pane_splits_the_focused_pane() {
        match mux.focus_pane(&target) {
            Ok(()) => {}
            // The backend cannot focus this pane (an older zellij without
            // `focus-pane-id`): the split lands beside the focused pane,
            // the best it can do.
            Err(MuxError::NotAvailable(_)) => tracing::warn!(
                multiplexer = mux.id(),
                pane = %target,
                "cannot focus the planned pane before splitting it; the focused pane is split"
            ),
            Err(err) => return Err(err),
        }
    }
    let pane = mux.split_pane(
        None,
        Some(&target),
        direction,
        None,
        &options,
        Some(command),
    )?;
    match mux.tag_pane(&pane, SIDE_SPLIT_MARKER, &anchor) {
        Ok(()) | Err(MuxError::NotAvailable(_)) => {}
        Err(err) => tracing::warn!(
            multiplexer = mux.id(),
            pane = %pane,
            error = %err,
            "could not mark a side-split pane; the next view may split the anchor again"
        ),
    }
    Ok(pane)
}

/// The order a pane was created in, for backends whose pane ids say it:
/// tmux `%N` and zellij `<session>.terminal_N` (both only grow), GNU screen
/// window numbers `N` (the lowest free number is reused, so the order of a
/// side split from which a window was closed is approximate, as the
/// planner's replay is). Other ids keep the backend's listing order.
fn pane_creation_order(pane: &str) -> u64 {
    let number = pane
        .strip_prefix('%')
        .or_else(|| pane.rsplit_once("terminal_").map(|(_, n)| n))
        .unwrap_or(pane);
    number.parse().unwrap_or(u64::MAX)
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

    /// The anchor is split once; later views subdivide the side split,
    /// always the largest pane, the most recently opened among equals.
    #[test]
    fn the_planner_splits_the_anchor_once_then_the_largest_side_pane() {
        assert_eq!(plan_side_split(0), SideSplitTarget::Anchor);
        // Shares after each step: [1/2] -> [1/4,1/4] -> [1/4,1/8,1/8]
        // -> [1/8,1/8,1/8,1/8] -> ...
        assert_eq!(plan_side_split(1), SideSplitTarget::SidePane(0));
        assert_eq!(plan_side_split(2), SideSplitTarget::SidePane(1));
        assert_eq!(plan_side_split(3), SideSplitTarget::SidePane(0));
        assert_eq!(plan_side_split(4), SideSplitTarget::SidePane(3));
        for opened in 1..40 {
            assert_ne!(plan_side_split(opened), SideSplitTarget::Anchor, "{opened}");
        }
    }

    use crate::split_model::{Backend, Op, SplitModel};

    /// Three views opened beside the viewer, the user back in the viewer
    /// (the anchor focused) before each, as when pressing a tool's key.
    fn open_three_views(mux: &SplitModel) -> Vec<PaneId> {
        (0..3)
            .map(|_| {
                mux.user_focuses_the_anchor();
                split_beside_viewer(mux, SplitDirection::Vertical, None, "tool").expect("split")
            })
            .collect()
    }

    /// tmux honours the target: the planned panes are split as planned
    /// (the anchor once, then the side split), with no focus asked for, and
    /// each new pane is marked with the anchor.
    #[test]
    fn the_split_routine_targets_the_planned_pane_on_tmux() {
        let mux = SplitModel::new(Backend::Tmux);
        let views = open_three_views(&mux);
        assert_eq!(mux.divided(), ["%0", "%1", "%2"]);
        assert_eq!(mux.focus_calls(), 0, "tmux is targeted, not focused");
        let marked = mux.find_tagged_panes(SIDE_SPLIT_MARKER, "%0").expect("find");
        assert_eq!(
            marked.iter().map(|p| p.pane.clone()).collect::<Vec<_>>(),
            views
        );
    }

    /// zellij splits the focused pane whatever the target, so the routine
    /// focuses the planned pane first (`specs/Clickable-Identifiers.md`
    /// § Split routine, "zellij"): the anchor is split once although the user
    /// had it focused before every request; the side panes are found again by
    /// the marker in their names.
    #[test]
    fn the_split_routine_focuses_the_planned_pane_before_splitting_on_zellij() {
        let mux = SplitModel::new(Backend::Zellij);
        let views = open_three_views(&mux);
        let anchor = mux.anchor().clone();
        assert_eq!(
            mux.divided(),
            [anchor.as_str(), "zs.terminal_1", "zs.terminal_2"],
            "the anchor is never split twice"
        );
        let marker = format!("{SIDE_SPLIT_MARKER}={anchor}");
        let ops = mux.ops.borrow().clone();
        assert_eq!(
            ops,
            vec![
                Op::Focus(anchor.clone()),
                Op::Split {
                    divided: anchor.clone(),
                    new: "zs.terminal_1".into()
                },
                Op::Tag("zs.terminal_1".into(), marker.clone()),
                Op::Focus("zs.terminal_1".into()),
                Op::Split {
                    divided: "zs.terminal_1".into(),
                    new: "zs.terminal_2".into()
                },
                Op::Tag("zs.terminal_2".into(), marker.clone()),
                Op::Focus("zs.terminal_2".into()),
                Op::Split {
                    divided: "zs.terminal_2".into(),
                    new: "zs.terminal_3".into()
                },
                Op::Tag("zs.terminal_3".into(), marker.clone()),
            ]
        );
        assert_eq!(views, ["zs.terminal_1", "zs.terminal_2", "zs.terminal_3"]);
        for view in &views {
            assert_eq!(mux.name_of(view).as_deref(), Some(marker.as_str()));
        }
    }

    /// GNU screen can neither target nor focus a region, so for the routine
    /// it is a multiplexer that cannot split; tmux (targeted) and zellij
    /// (focused first) can (`specs/Clickable-Identifiers.md` § Split routine).
    #[test]
    fn only_backends_that_split_a_chosen_pane_can_split() {
        assert!(outer_multiplexer_can_split(&SplitModel::new(Backend::Tmux)));
        assert!(outer_multiplexer_can_split(&SplitModel::new(
            Backend::Zellij
        )));
        assert!(!outer_multiplexer_can_split(&SplitModel::new(
            Backend::Screen
        )));
    }

    #[test]
    fn tmux_pane_ids_order_by_creation() {
        let mut panes = vec!["%12", "%3", "%7"];
        panes.sort_by_key(|pane| pane_creation_order(pane));
        assert_eq!(panes, ["%3", "%7", "%12"]);
    }

    #[test]
    fn zellij_and_screen_pane_ids_order_by_creation() {
        let mut panes = vec!["ah-s.terminal_12", "ah-s.terminal_3", "terminal_7"];
        panes.sort_by_key(|pane| pane_creation_order(pane));
        assert_eq!(panes, ["ah-s.terminal_3", "terminal_7", "ah-s.terminal_12"]);
        let mut windows = vec!["10", "2", "9"];
        windows.sort_by_key(|pane| pane_creation_order(pane));
        assert_eq!(windows, ["2", "9", "10"]);
        assert_eq!(pane_creation_order("some-pane"), u64::MAX);
    }
}
