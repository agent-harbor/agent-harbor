// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Recorded-changes management modal viewmodel
//! (`specs/Public/Agent-Activity-TUI-PRD.md` §Snapshot Management Modal).
//!
//! The modal lists a session's recorded changes (filesystem snapshots), lets the
//! user multi-select non-pinned rows, and reports the reclaimable vs total disk
//! bytes. Pinned rows (the active snapshot and branch points with live
//! descendants) are non-selectable to protect time-travel and branch flows.
//! Deleting the selection calls the REST reclaim endpoint; the recomputed
//! footprint is fed back in via [`ChangesModalViewModel::apply_reclaim_result`]
//! so the header and the footer/status-bar indicator update live.
//!
//! This is the lowest presentation layer: pure state derivation with no ratatui
//! dependency, unit-tested by `test_changes_modal_viewmodel_selection_and_pins`.

use ah_rest_api_contract::types::{
    ReclaimSessionFsSnapshotsRequest, ReclaimSessionFsSnapshotsResponse, SessionFsSnapshot,
    SessionSnapshotFootprint,
};

/// A single recorded-change row in the modal.
#[derive(Debug, Clone, PartialEq)]
pub struct ChangesModalRow {
    /// Stable snapshot ID.
    pub id: String,
    /// Timeline timestamp label (e.g. `14:02`).
    pub time_label: String,
    /// Human-readable label.
    pub label: String,
    /// Nominal (logical) bytes visible through this snapshot.
    pub nominal_bytes: u64,
    /// Bytes actually freed if reclaimed, when the provider can attribute them.
    pub reclaimable_bytes: Option<u64>,
    /// Reportability of the disk figures: `reclaimable`, `nominalOnly`, or
    /// `notReportable`.
    pub reportability: String,
    /// Whether this row is pinned (non-selectable / non-deletable).
    pub pinned: bool,
    /// Machine-readable pin reason (`activeSnapshot` or `liveBranchPoint`).
    pub pinned_reason: Option<String>,
    /// Whether the row is currently checked for reclamation.
    pub selected: bool,
}

impl ChangesModalRow {
    /// Whether the row can be selected/toggled. Pinned rows are non-selectable.
    pub fn selectable(&self) -> bool {
        !self.pinned
    }

    /// Bytes freed if this row is reclaimed: the attributed reclaimable bytes
    /// when known, otherwise the nominal bytes as an upper bound.
    pub fn effective_reclaimable(&self) -> u64 {
        self.reclaimable_bytes.unwrap_or(self.nominal_bytes)
    }
}

/// Viewmodel for the recorded-changes management modal.
#[derive(Debug, Clone, PartialEq)]
pub struct ChangesModalViewModel {
    /// Rows in timeline order.
    pub rows: Vec<ChangesModalRow>,
    /// Index of the focused row (may point at a pinned, non-selectable row).
    pub focus: usize,
    /// Aggregated session footprint (drives the header and live indicator).
    pub footprint: SessionSnapshotFootprint,
    /// Whether a destructive-delete confirmation prompt is showing.
    pub confirming: bool,
}

impl ChangesModalViewModel {
    /// Build the modal from a session's snapshots and aggregated footprint.
    pub fn from_snapshots(
        snapshots: &[SessionFsSnapshot],
        footprint: SessionSnapshotFootprint,
    ) -> Self {
        let rows = snapshots.iter().map(row_from_snapshot).collect();
        Self {
            rows,
            focus: 0,
            footprint,
            confirming: false,
        }
    }

    /// Number of rows.
    pub fn len(&self) -> usize {
        self.rows.len()
    }

    /// Whether the modal has no rows.
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// Move focus to the previous row (saturating).
    pub fn move_up(&mut self) {
        self.focus = self.focus.saturating_sub(1);
    }

    /// Move focus to the next row (saturating at the last row).
    pub fn move_down(&mut self) {
        if !self.rows.is_empty() {
            self.focus = (self.focus + 1).min(self.rows.len() - 1);
        }
    }

    /// Toggle the checkbox on the focused row. Pinned rows are ignored.
    pub fn toggle_focused(&mut self) -> bool {
        self.toggle(self.focus)
    }

    /// Toggle the checkbox on the row at `index`. Returns whether the toggle was
    /// applied (pinned rows cannot be selected, so they return `false`).
    pub fn toggle(&mut self, index: usize) -> bool {
        match self.rows.get_mut(index) {
            Some(row) if row.selectable() => {
                row.selected = !row.selected;
                true
            }
            _ => false,
        }
    }

    /// IDs of all selected (checked) rows.
    pub fn selected_ids(&self) -> Vec<String> {
        self.rows.iter().filter(|r| r.selected).map(|r| r.id.clone()).collect()
    }

    /// Number of selected rows.
    pub fn selected_count(&self) -> usize {
        self.rows.iter().filter(|r| r.selected).count()
    }

    /// Total nominal bytes across all rows.
    pub fn total_bytes(&self) -> u64 {
        self.rows.iter().map(|r| r.nominal_bytes).sum()
    }

    /// Total reclaimable bytes across all non-pinned rows.
    pub fn total_reclaimable_bytes(&self) -> u64 {
        self.rows
            .iter()
            .filter(|r| r.selectable())
            .map(|r| r.effective_reclaimable())
            .sum()
    }

    /// Bytes that would be freed by reclaiming the current selection.
    pub fn selected_reclaimable_bytes(&self) -> u64 {
        self.rows.iter().filter(|r| r.selected).map(|r| r.effective_reclaimable()).sum()
    }

    /// Build the REST reclaim request for the current selection.
    pub fn reclaim_request(&self) -> ReclaimSessionFsSnapshotsRequest {
        ReclaimSessionFsSnapshotsRequest {
            snapshot_ids: self.selected_ids(),
        }
    }

    /// Arm the destructive-delete confirmation prompt. No-op when nothing is
    /// selected.
    pub fn request_delete(&mut self) {
        if self.selected_count() > 0 {
            self.confirming = true;
        }
    }

    /// Cancel the confirmation prompt without deleting.
    pub fn cancel_delete(&mut self) {
        self.confirming = false;
    }

    /// Apply the result of a reclaim call: drop the deleted rows, clear the
    /// selection on any rejected rows, adopt the recomputed footprint, and
    /// dismiss the confirmation prompt. Focus is clamped to the new row count.
    pub fn apply_reclaim_result(&mut self, result: &ReclaimSessionFsSnapshotsResponse) {
        let deleted: std::collections::HashSet<&str> =
            result.deleted.iter().map(String::as_str).collect();
        self.rows.retain(|r| !deleted.contains(r.id.as_str()));
        // Clear selection on rows that survived (e.g. rejected pinned rows).
        for row in &mut self.rows {
            row.selected = false;
        }
        self.footprint = result.footprint.clone();
        self.confirming = false;
        if self.focus >= self.rows.len() {
            self.focus = self.rows.len().saturating_sub(1);
        }
    }
}

fn row_from_snapshot(snapshot: &SessionFsSnapshot) -> ChangesModalRow {
    // `reclaimable_bytes` is only meaningful when the provider reports it.
    let reclaimable_bytes = if snapshot.reportability == "reclaimable" {
        snapshot.reclaimable_bytes
    } else {
        None
    };
    ChangesModalRow {
        id: snapshot.id.clone(),
        time_label: format_ts(snapshot.ts),
        label: snapshot.label.clone(),
        nominal_bytes: snapshot.nominal_bytes,
        reclaimable_bytes,
        reportability: snapshot.reportability.clone(),
        pinned: snapshot.pinned,
        pinned_reason: snapshot.pinned_reason.clone(),
        selected: false,
    }
}

/// Format a relative timeline timestamp (seconds) as `MM:SS`.
fn format_ts(ts: f64) -> String {
    let total = ts.max(0.0) as u64;
    format!("{:02}:{:02}", total / 60, total % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snap(
        id: &str,
        nominal: u64,
        reclaimable: Option<u64>,
        reportability: &str,
        pinned: bool,
    ) -> SessionFsSnapshot {
        SessionFsSnapshot {
            id: id.to_string(),
            ts: 0.0,
            label: id.to_string(),
            provider: "zfs".to_string(),
            snapshot: ah_rest_api_contract::types::SessionFsSnapshotRef {
                id: id.to_string(),
                content_id: format!("ah1s:{id}"),
                mount: None,
                size_bytes: nominal,
                created_at: chrono::Utc::now(),
            },
            nominal_bytes: nominal,
            reclaimable_bytes: reclaimable,
            reportability: reportability.to_string(),
            pinned,
            pinned_reason: pinned.then(|| "activeSnapshot".to_string()),
            branchable: true,
            used_in_branches: vec![],
            description: None,
            kind: None,
            moment_id: None,
            event_index: None,
            event_timestamp: None,
        }
    }

    #[test]
    fn pinned_rows_are_not_selectable() {
        let snaps = vec![
            snap("a", 100, Some(40), "reclaimable", false),
            snap("b", 200, Some(200), "reclaimable", true),
        ];
        let mut vm =
            ChangesModalViewModel::from_snapshots(&snaps, SessionSnapshotFootprint::default());
        assert!(vm.toggle(0));
        assert!(!vm.toggle(1)); // pinned
        assert_eq!(vm.selected_ids(), vec!["a".to_string()]);
    }
}
