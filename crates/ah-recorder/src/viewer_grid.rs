// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The shared PTY's grid, chosen from its viewers' own grids the way tmux
//! sizes a window for its clients (`specs/WebUI-Terminal-Size.md`,
//! TSIZE-AREQ4 and TSIZE-AREQ5).
//!
//! Every viewer of a session — a browser panel, `ah session attach`, the
//! terminal the session runs in — reports the grid its window holds at its
//! fixed font, whether it may type, and whether it is active (visible and
//! recently used). The PTY takes the smallest columns and the smallest rows,
//! separately, over the active read-write viewers; over the active read-only
//! ones when no writer is active; and keeps its grid when nobody is active.
//! [`GridNegotiator`] applies a new grid only once it has stayed the same for
//! a settle period, so a focus flicker or a window being dragged resizes the
//! agent (and sends it `SIGWINCH`) once, not on every report.

use std::time::{Duration, Instant};

/// The smallest grid the PTY is ever given.
pub const MIN_GRID: (u16, u16) = (20, 5);

/// The largest grid a viewer may report; a larger report is not a terminal
/// window (a 4K display at a 6 px font holds about 640 × 360).
pub const MAX_GRID: (u16, u16) = (1000, 500);

/// How long a proposed grid must stay the same before it is applied.
pub const DEFAULT_SETTLE: Duration = Duration::from_millis(300);

/// What one viewer reports about itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ViewerReport {
    /// The grid (columns, rows) its window holds at its fixed font.
    pub grid: (u16, u16),
    /// Whether it may type into the session.
    pub writable: bool,
    /// Whether it counts: visible and used within the idle window.
    pub active: bool,
}

/// The grid the PTY should have for `viewers`, given the grid it has now.
pub fn effective_grid<'a>(
    viewers: impl IntoIterator<Item = &'a ViewerReport>,
    current: (u16, u16),
) -> (u16, u16) {
    let viewers: Vec<&ViewerReport> = viewers.into_iter().filter(|v| v.active).collect();
    // Writers decide; watchers only when no writer is active.
    let counted: Vec<&&ViewerReport> = if viewers.iter().any(|v| v.writable) {
        viewers.iter().filter(|v| v.writable).collect()
    } else {
        viewers.iter().collect()
    };
    let cols = counted.iter().map(|v| v.grid.0).min();
    let rows = counted.iter().map(|v| v.grid.1).min();
    match (cols, rows) {
        (Some(cols), Some(rows)) => (
            cols.clamp(MIN_GRID.0, MAX_GRID.0),
            rows.clamp(MIN_GRID.1, MAX_GRID.1),
        ),
        _ => current,
    }
}

/// Applies [`effective_grid`]'s answers to a PTY once they settle.
#[derive(Debug, Clone)]
pub struct GridNegotiator {
    applied: (u16, u16),
    pending: Option<((u16, u16), Instant)>,
    settle: Duration,
}

impl GridNegotiator {
    /// A negotiator for a PTY that has `applied` now.
    pub fn new(applied: (u16, u16), settle: Duration) -> Self {
        Self {
            applied,
            pending: None,
            settle,
        }
    }

    /// The grid the PTY has.
    pub fn applied(&self) -> (u16, u16) {
        self.applied
    }

    /// The viewers changed: `target` is the grid they now call for.
    pub fn propose(&mut self, target: (u16, u16), now: Instant) {
        if target == self.applied {
            // Back where the PTY is: nothing is pending.
            self.pending = None;
            return;
        }
        match self.pending {
            // The same target again does not restart its wait.
            Some((pending, _)) if pending == target => {}
            _ => self.pending = Some((target, now)),
        }
    }

    /// The grid to give the PTY now, if one has settled and differs from the
    /// applied one; it is then the applied grid.
    pub fn due(&mut self, now: Instant) -> Option<(u16, u16)> {
        let (target, since) = self.pending?;
        if now < since + self.settle {
            return None;
        }
        self.pending = None;
        self.applied = target;
        Some(target)
    }

    /// The PTY was resized by someone else (its own terminal, a resize this
    /// negotiator did not make): that is the grid it has now.
    pub fn observe(&mut self, grid: (u16, u16)) {
        self.applied = grid;
        if self.pending.is_some_and(|(target, _)| target == grid) {
            self.pending = None;
        }
    }

    /// When [`Self::due`] may next have something to apply.
    pub fn next_deadline(&self) -> Option<Instant> {
        self.pending.map(|(_, since)| since + self.settle)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rw(cols: u16, rows: u16) -> ViewerReport {
        ViewerReport {
            grid: (cols, rows),
            writable: true,
            active: true,
        }
    }

    fn ro(cols: u16, rows: u16) -> ViewerReport {
        ViewerReport {
            grid: (cols, rows),
            writable: false,
            active: true,
        }
    }

    fn idle(mut viewer: ViewerReport) -> ViewerReport {
        viewer.active = false;
        viewer
    }

    #[test]
    fn the_smallest_active_read_write_viewer_wins() {
        // Columns and rows are taken separately, as tmux's `smallest` does.
        let viewers = [rw(200, 50), rw(120, 60), rw(160, 40)];
        assert_eq!(effective_grid(&viewers, (80, 24)), (120, 40));
    }

    #[test]
    fn an_inactive_or_leaving_viewer_lets_the_grid_grow_back() {
        let small = rw(100, 30);
        let large = rw(200, 50);
        assert_eq!(effective_grid(&[small, large], (80, 24)), (100, 30));
        // The small viewer's tab is hidden: it no longer counts.
        assert_eq!(effective_grid(&[idle(small), large], (100, 30)), (200, 50));
        // It leaves.
        assert_eq!(effective_grid(&[large], (100, 30)), (200, 50));
    }

    #[test]
    fn read_only_viewers_count_only_without_an_active_writer() {
        let watcher = ro(90, 20);
        let writer = rw(150, 45);
        assert_eq!(effective_grid(&[watcher, writer], (80, 24)), (150, 45));
        assert_eq!(
            effective_grid(&[watcher, idle(writer)], (150, 45)),
            (90, 20)
        );
    }

    #[test]
    fn no_active_viewer_keeps_the_grid() {
        assert_eq!(effective_grid(&[idle(rw(50, 10))], (197, 43)), (197, 43));
        assert_eq!(effective_grid(&[], (197, 43)), (197, 43));
    }

    #[test]
    fn the_grid_is_never_below_the_floor() {
        assert_eq!(effective_grid(&[rw(3, 2)], (80, 24)), MIN_GRID);
    }

    #[test]
    fn the_grid_is_never_above_the_ceiling() {
        assert_eq!(
            effective_grid(&[rw(u16::MAX, u16::MAX)], (80, 24)),
            MAX_GRID
        );
    }

    #[test]
    fn a_burst_of_reports_resizes_once() {
        let start = Instant::now();
        let mut negotiator = GridNegotiator::new((80, 24), DEFAULT_SETTLE);
        // A window being dragged: a report every 50 ms.
        for (i, cols) in [100, 110, 120, 130].into_iter().enumerate() {
            let at = start + Duration::from_millis(50 * i as u64);
            negotiator.propose((cols, 40), at);
            assert_eq!(negotiator.due(at), None, "nothing is applied mid-drag");
        }
        let settled = start + Duration::from_millis(150) + DEFAULT_SETTLE;
        assert_eq!(negotiator.next_deadline(), Some(settled));
        assert_eq!(negotiator.due(settled - Duration::from_millis(1)), None);
        assert_eq!(negotiator.due(settled), Some((130, 40)));
        assert_eq!(negotiator.applied(), (130, 40));
        assert_eq!(negotiator.due(settled + DEFAULT_SETTLE), None, "once");
    }

    #[test]
    fn a_grid_the_pty_already_took_is_not_applied_again() {
        let start = Instant::now();
        let mut negotiator = GridNegotiator::new((80, 24), DEFAULT_SETTLE);
        negotiator.propose((120, 40), start);
        negotiator.observe((120, 40));
        assert_eq!(negotiator.due(start + Duration::from_secs(1)), None);
        assert_eq!(negotiator.applied(), (120, 40));
    }

    #[test]
    fn a_flicker_back_to_the_applied_grid_resizes_nothing() {
        let start = Instant::now();
        let mut negotiator = GridNegotiator::new((120, 40), DEFAULT_SETTLE);
        negotiator.propose((200, 50), start);
        negotiator.propose((120, 40), start + Duration::from_millis(100));
        assert_eq!(negotiator.due(start + Duration::from_secs(5)), None);
        assert_eq!(negotiator.next_deadline(), None);
    }
}
