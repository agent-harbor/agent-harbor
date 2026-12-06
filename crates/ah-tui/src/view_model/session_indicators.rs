// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session-health status indicators shared by every view's status row
//! (`specs/Session-Viewer-Status-Bar.md` § Segments).
//!
//! Two health indicators replace the former raw snapshot count:
//! - **N halts prevented** — running count of prevented halts for the session
//!   (see `specs/Prevented-Halts-Metric.md`). Clicking it opens the halts
//!   popup (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ19,
//!   [`crate::view::halts_popup`]), whose `Open analytics` deep-links into
//!   the Analytics session view.
//! - **N changes recorded · S MB** — number of recorded changes (filesystem
//!   snapshots, one per top-level tool execution) and the disk they consume
//!   (see `specs/Session-Analytics.md`). Activating it opens the
//!   recorded-changes management modal. It is shown only while the session
//!   records changes at all: a session run with `--fs-snapshots disable` shows
//!   no changes segment, whatever its count (SVSB-AREQ1).
//!
//! The row shows no scroll position (SVSB-AREQ2).
//!
//! This module is the lowest presentation layer: it derives render-ready
//! indicator state purely from model inputs, with no ratatui dependency, so it
//! can be unit-tested directly (`test_status_bar_viewmodel_indicators`).

/// Whether a session takes filesystem snapshots, from the `--fs-snapshots`
/// selector its launch ran with
/// (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ1).
///
/// A session whose mode is unknown (a recording that predates the selector's
/// metadata, a viewer with no source for it) is treated as recording changes,
/// which is what every view showed before the mode was known.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FsSnapshotMode {
    /// The session takes snapshots: the changes segment and the
    /// recorded-changes command are offered.
    #[default]
    Enabled,
    /// The session runs with `--fs-snapshots disable` and takes none: its
    /// recorded-changes count can only be 0, so neither is offered.
    Disabled,
}

impl FsSnapshotMode {
    /// The selector value that disables snapshots (`--fs-snapshots disable`).
    pub const DISABLE_SELECTOR: &'static str = "disable";

    /// The mode a launch's `--fs-snapshots` selector gives: `disable` takes
    /// none; any other selector, or none, takes snapshots. Surrounding
    /// whitespace is ignored, as the recorder's session metadata ignores it.
    pub fn from_selector(selector: Option<&str>) -> Self {
        match selector.map(str::trim) {
            Some(Self::DISABLE_SELECTOR) => Self::Disabled,
            _ => Self::Enabled,
        }
    }

    /// The mode a session whose snapshots are known to be disabled
    /// (`snapshots_disabled` of `GET /api/v1/sessions/{id}/fs-snapshots`) has.
    pub fn from_disabled(disabled: bool) -> Self {
        if disabled {
            Self::Disabled
        } else {
            Self::Enabled
        }
    }

    /// Whether the session records changes: the changes segment and the
    /// recorded-changes command exist only then.
    pub fn records_changes(self) -> bool {
        self == Self::Enabled
    }
}

/// Derived, render-ready session-health indicators.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionIndicatorsViewModel {
    /// Prevented-halts count for the session.
    pub halts_prevented: usize,
    /// The non-zero leaves the count is made of, in the leaf table's order,
    /// as the session's host published them (`specs/Prevented-Halts-Metric.md`
    /// § "Publication of the leaves"): what the halts popup lists. Held as
    /// received; nothing here derives them.
    pub halts_leaves: Vec<ah_domain_types::PreventedHaltLeafCount>,
    /// Number of recorded changes (filesystem snapshots) the session holds.
    pub changes_recorded: usize,
    /// On-disk bytes the recorded changes consume.
    pub disk_bytes: u64,
    /// Whether the session takes snapshots; the changes segment is shown
    /// only when it does (SVSB-AREQ1).
    pub snapshots: FsSnapshotMode,
}

impl SessionIndicatorsViewModel {
    /// Derive the indicators from model state.
    pub fn derive(
        halts_prevented: usize,
        changes_recorded: usize,
        disk_bytes: u64,
        snapshots: FsSnapshotMode,
    ) -> Self {
        Self {
            halts_prevented,
            halts_leaves: Vec::new(),
            changes_recorded,
            disk_bytes,
            snapshots,
        }
    }

    /// The indicators with the published leaves of the halts count.
    pub fn with_halts_leaves(
        mut self,
        leaves: Vec<ah_domain_types::PreventedHaltLeafCount>,
    ) -> Self {
        self.halts_leaves = leaves;
        self
    }

    /// Whether the row shows the changes segment: whenever the session takes
    /// snapshots, even before the first one, and never otherwise
    /// (SVSB-AREQ1: it follows the snapshot mode, not the count).
    pub fn shows_changes(&self) -> bool {
        self.snapshots.records_changes()
    }

    /// Disk footprint expressed in whole megabytes (MiB).
    pub fn disk_mb(&self) -> u64 {
        self.disk_bytes / (1024 * 1024)
    }

    /// Rendered halts-prevented label, e.g. `3 halts prevented` (no symbol
    /// before the count, as the WebUI's instructions card).
    pub fn halts_label(&self) -> String {
        format!("{} halts prevented", self.halts_prevented)
    }

    /// Rendered changes-recorded label, e.g. `5 changes recorded · 412 MB`
    /// (no symbol before the count, as the WebUI's instructions card).
    pub fn changes_label(&self) -> String {
        format!(
            "{} changes recorded \u{00B7} {} MB",
            self.changes_recorded,
            self.disk_mb()
        )
    }

    /// Compact halts-prevented label for a narrow footer: the count and
    /// `halts`, e.g. `3 halts`.
    pub fn halts_label_compact(&self) -> String {
        format!("{} halts", self.halts_prevented)
    }

    /// Compact changes-recorded label for a narrow footer: the count,
    /// `changes` and, when `with_disk`, the disk size, e.g. `5 changes · 412 MB`
    /// or `5 changes`.
    pub fn changes_label_compact(&self, with_disk: bool) -> String {
        if with_disk {
            format!(
                "{} changes \u{00B7} {} MB",
                self.changes_recorded,
                self.disk_mb()
            )
        } else {
            format!("{} changes", self.changes_recorded)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_render_expected_text() {
        let vm =
            SessionIndicatorsViewModel::derive(3, 5, 412 * 1024 * 1024, FsSnapshotMode::Enabled);
        assert_eq!(vm.halts_label(), "3 halts prevented");
        assert_eq!(vm.changes_label(), "5 changes recorded \u{00B7} 412 MB");
        assert_eq!(vm.disk_mb(), 412);
    }

    #[test]
    fn compact_labels_keep_the_count() {
        let vm =
            SessionIndicatorsViewModel::derive(3, 5, 412 * 1024 * 1024, FsSnapshotMode::Enabled);
        assert_eq!(vm.halts_label_compact(), "3 halts");
        assert_eq!(vm.changes_label_compact(true), "5 changes \u{00B7} 412 MB");
        assert_eq!(vm.changes_label_compact(false), "5 changes");
    }

    /// SVSB-AREQ1: the changes segment follows the snapshot mode, not the
    /// count — shown at 0 with snapshots on, hidden at any count with them off.
    #[test]
    fn the_changes_segment_follows_the_snapshot_mode_not_the_count() {
        for count in [0, 7] {
            let on = SessionIndicatorsViewModel::derive(0, count, 0, FsSnapshotMode::Enabled);
            assert!(on.shows_changes(), "snapshots on, {count} changes");
            let off = SessionIndicatorsViewModel::derive(0, count, 0, FsSnapshotMode::Disabled);
            assert!(!off.shows_changes(), "snapshots off, {count} changes");
        }
    }

    #[test]
    fn the_snapshot_mode_comes_from_the_launch_selector() {
        assert_eq!(
            FsSnapshotMode::from_selector(Some("disable")),
            FsSnapshotMode::Disabled
        );
        assert_eq!(
            FsSnapshotMode::from_selector(Some("  disable ")),
            FsSnapshotMode::Disabled
        );
        for enabled in [None, Some("auto"), Some("git"), Some("zfs"), Some("")] {
            assert_eq!(
                FsSnapshotMode::from_selector(enabled),
                FsSnapshotMode::Enabled,
                "{enabled:?}"
            );
        }
        assert_eq!(
            FsSnapshotMode::from_disabled(true),
            FsSnapshotMode::Disabled
        );
        assert_eq!(
            FsSnapshotMode::from_disabled(false),
            FsSnapshotMode::Enabled
        );
    }
}
