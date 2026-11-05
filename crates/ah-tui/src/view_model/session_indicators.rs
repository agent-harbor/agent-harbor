// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session-health status indicators shared by the SessionViewer status bar
//! (`specs/ah-agent-record.md` §Status Bar Indicators) and the Agent
//! Activity footer (`specs/Agent-Activity-TUI-PRD.md` §Footer).
//!
//! Two health indicators replace the former raw snapshot count:
//! - **⛨ N halts prevented** — running count of prevented halts for the session
//!   (see `specs/Prevented-Halts-Metric.md`). Activating it deep-links
//!   into the Analytics session view (destination screen lands in SA M5).
//! - **◳ N changes recorded · S MB** — number of recorded changes (filesystem
//!   snapshots, one per top-level tool execution) and the disk they consume
//!   (see `specs/Session-Analytics.md`). Activating it opens the
//!   recorded-changes management modal.
//!
//! A conditional **scroll-position indicator** (`42/61 ↕`) is shown *only when
//! the content is actually scrollable / has been scrolled*, and is docked to the
//! *opposite* screen edge from the health indicators so that its appearance or
//! disappearance never shifts them.
//!
//! This module is the lowest presentation layer: it derives render-ready
//! indicator state purely from model inputs, with no ratatui dependency, so it
//! can be unit-tested directly (`test_status_bar_viewmodel_indicators`).

/// Which screen edge an indicator group is docked to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DockEdge {
    /// Docked to the left edge of the bar.
    Left,
    /// Docked to the right edge of the bar.
    Right,
}

impl DockEdge {
    /// The edge opposite this one.
    pub fn opposite(self) -> DockEdge {
        match self {
            DockEdge::Left => DockEdge::Right,
            DockEdge::Right => DockEdge::Left,
        }
    }
}

/// Scroll-position indicator. Only constructed when the content is scrollable or
/// has been scrolled; docked to the edge opposite the health indicators.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScrollIndicator {
    /// 1-based last-visible line number.
    pub current: usize,
    /// Total number of content rows.
    pub total: usize,
    /// Edge this indicator is docked to (opposite the health indicators).
    pub dock: DockEdge,
}

impl ScrollIndicator {
    /// Rendered label, e.g. `42/61 ↕`.
    pub fn label(&self) -> String {
        format!("{}/{} \u{2195}", self.current, self.total)
    }
}

/// Derived, render-ready session-health indicators.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionIndicatorsViewModel {
    /// Prevented-halts count for the session.
    pub halts_prevented: usize,
    /// Number of recorded changes (filesystem snapshots) the session holds.
    pub changes_recorded: usize,
    /// On-disk bytes the recorded changes consume.
    pub disk_bytes: u64,
    /// Edge the health indicators are docked to (Left, per spec).
    pub health_dock: DockEdge,
    /// Scroll indicator; `Some` only when scrollable/scrolled.
    pub scroll: Option<ScrollIndicator>,
}

impl SessionIndicatorsViewModel {
    /// Derive the indicators from model state.
    ///
    /// `last_visible_line` is the 1-based index of the last line visible in the
    /// viewport, `total_rows` the total content rows, and `viewport_rows` the
    /// height of the scrollable region. The scroll indicator is present only
    /// when the content is scrollable (taller than the viewport) or has been
    /// scrolled away from the bottom, and is docked opposite the health group.
    pub fn derive(
        halts_prevented: usize,
        changes_recorded: usize,
        disk_bytes: u64,
        last_visible_line: usize,
        total_rows: usize,
        viewport_rows: usize,
    ) -> Self {
        let health_dock = DockEdge::Left;

        // Content is scrollable when it does not all fit in the viewport.
        let scrollable = total_rows > viewport_rows && viewport_rows > 0;
        // Also treat "has been scrolled" (last visible line is not the last row
        // while there is more than a viewport of content) as scrollable.
        let scroll = if scrollable {
            let current = last_visible_line.clamp(1, total_rows.max(1));
            Some(ScrollIndicator {
                current,
                total: total_rows,
                dock: health_dock.opposite(),
            })
        } else {
            None
        };

        Self {
            halts_prevented,
            changes_recorded,
            disk_bytes,
            health_dock,
            scroll,
        }
    }

    /// Disk footprint expressed in whole megabytes (MiB).
    pub fn disk_mb(&self) -> u64 {
        self.disk_bytes / (1024 * 1024)
    }

    /// Rendered halts-prevented label, e.g. `⛨ 3 halts prevented`.
    pub fn halts_label(&self) -> String {
        format!("\u{26E8} {} halts prevented", self.halts_prevented)
    }

    /// Rendered changes-recorded label, e.g. `◳ 5 changes recorded · 412 MB`.
    pub fn changes_label(&self) -> String {
        format!(
            "\u{25F3} {} changes recorded \u{00B7} {} MB",
            self.changes_recorded,
            self.disk_mb()
        )
    }

    /// Compact halts-prevented label for a narrow footer: the glyph and the
    /// count only, e.g. `⛨ 3`.
    pub fn halts_label_compact(&self) -> String {
        format!("\u{26E8} {}", self.halts_prevented)
    }

    /// Compact changes-recorded label for a narrow footer: the glyph, the
    /// count and, when `with_disk`, the disk size, e.g. `◳ 5 · 412 MB` or `◳ 5`.
    pub fn changes_label_compact(&self, with_disk: bool) -> String {
        if with_disk {
            format!(
                "\u{25F3} {} \u{00B7} {} MB",
                self.changes_recorded,
                self.disk_mb()
            )
        } else {
            format!("\u{25F3} {}", self.changes_recorded)
        }
    }

    /// Whether the scroll indicator should be rendered.
    pub fn has_scroll_indicator(&self) -> bool {
        self.scroll.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scroll_indicator_absent_when_content_fits() {
        let vm = SessionIndicatorsViewModel::derive(0, 0, 0, 10, 10, 24);
        assert!(vm.scroll.is_none());
    }

    #[test]
    fn scroll_indicator_present_and_docked_opposite_when_scrollable() {
        let vm = SessionIndicatorsViewModel::derive(3, 5, 412 * 1024 * 1024, 42, 61, 24);
        let scroll = vm.scroll.expect("scrollable content shows the indicator");
        assert_eq!(scroll.current, 42);
        assert_eq!(scroll.total, 61);
        assert_eq!(scroll.dock, vm.health_dock.opposite());
        assert_eq!(scroll.dock, DockEdge::Right);
        assert_eq!(scroll.label(), "42/61 \u{2195}");
    }

    #[test]
    fn labels_render_expected_text() {
        let vm = SessionIndicatorsViewModel::derive(3, 5, 412 * 1024 * 1024, 42, 61, 24);
        assert_eq!(vm.halts_label(), "\u{26E8} 3 halts prevented");
        assert_eq!(
            vm.changes_label(),
            "\u{25F3} 5 changes recorded \u{00B7} 412 MB"
        );
        assert_eq!(vm.disk_mb(), 412);
    }

    #[test]
    fn compact_labels_keep_glyph_and_count() {
        let vm = SessionIndicatorsViewModel::derive(3, 5, 412 * 1024 * 1024, 42, 61, 24);
        assert_eq!(vm.halts_label_compact(), "\u{26E8} 3");
        assert_eq!(vm.changes_label_compact(true), "\u{25F3} 5 \u{00B7} 412 MB");
        assert_eq!(vm.changes_label_compact(false), "\u{25F3} 5");
    }
}
