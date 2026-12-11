// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tie-breaking of `ah_starting_point::auto_select::select_starting_point_auto`.
//!
//! The function documents itself as a single pass that keeps the lowest-cost
//! candidate, written out by hand only so each cost is computed once instead
//! of using `Iterator::min_by` — which returns the *first* of several equally
//! minimal elements. Callers hand it provider order (`list` is newest first),
//! so on a tie the earliest candidate, i.e. the newest starting point, must
//! win; a later equal-cost candidate must not displace it.

use std::time::Duration;

use ah_domain_types::fs_snapshots::SnapshotProviderKind;
use ah_domain_types::starting_point::{
    StartingPoint, StartingPointId, StartingPointKind, StorageBackend,
};
use ah_starting_point::auto_select::{SelectionResult, select_starting_point_auto};
use ah_starting_point::cost::CostWeights;

/// A Git-backed starting point whose cost is determined by `kind`,
/// `disk_usage_bytes` and `creation_secs` alone.
fn starting_point(
    id: &str,
    kind: StartingPointKind,
    disk_usage_bytes: u64,
    creation_secs: u64,
) -> StartingPoint {
    StartingPoint {
        id: StartingPointId::new(id),
        kind,
        repo_url: "https://example.invalid/repo.git".to_string(),
        base_commit: "0123456789abcdef".to_string(),
        working_copy_patch: None,
        storage: StorageBackend::FsSnapshot {
            snapshot_id: format!("snap-{id}"),
            provider_kind: SnapshotProviderKind::Git,
            snapshot_meta: Default::default(),
        },
        artifact: None,
        created_at: chrono::Utc::now(),
        disk_usage_bytes,
        creation_duration: Duration::from_secs(creation_secs),
        last_used_at: None,
        use_count: 0,
    }
}

fn selected_id(result: SelectionResult) -> String {
    match result {
        SelectionResult::UseExisting { starting_point, .. } => starting_point.id.0.clone(),
        SelectionResult::CreateNew { reason } => {
            panic!("expected an existing starting point to be selected, got CreateNew: {reason}")
        }
    }
}

/// Equal-cost candidates: the first one in the caller's order is kept.
///
/// Kills: `src/auto_select.rs:106:42: replace < with <= in select_starting_point_auto`
#[test]
fn equal_cost_candidates_keep_the_first_in_caller_order() {
    let candidates = [
        starting_point("sp-newest", StartingPointKind::CleanBuild, 4_096, 42),
        starting_point("sp-older", StartingPointKind::CleanBuild, 4_096, 42),
        starting_point("sp-oldest", StartingPointKind::CleanBuild, 4_096, 42),
    ];

    assert_eq!(
        selected_id(select_starting_point_auto(
            &candidates,
            &CostWeights::default()
        )),
        "sp-newest"
    );
}

/// The cheapest candidate wins wherever it sits in the list, and the
/// reported cost is that candidate's own cost.
///
/// Kills: `src/auto_select.rs:106:42: replace < with > in select_starting_point_auto` (also caught by the unit tests)
/// Kills: `src/auto_select.rs:106:42: replace < with == in select_starting_point_auto` (also caught by the unit tests)
#[test]
fn cheapest_candidate_wins_from_any_position() {
    let time_only = CostWeights {
        time: 1.0,
        space: 0.0,
        predictability: 0.0,
    };
    let candidates = [
        starting_point("sp-slow", StartingPointKind::CleanClone, 0, 600),
        starting_point("sp-fast", StartingPointKind::CleanClone, 0, 60),
        starting_point("sp-medium", StartingPointKind::CleanClone, 0, 300),
    ];

    match select_starting_point_auto(&candidates, &time_only) {
        SelectionResult::UseExisting {
            starting_point,
            cost,
            reason,
        } => {
            assert_eq!(starting_point.id.0, "sp-fast");
            assert!(
                (cost - 0.1).abs() < 1e-9,
                "cost of the 60 s candidate: {cost}"
            );
            assert!(
                reason.contains("sp-fast"),
                "reason names the selection: {reason}"
            );
        }
        SelectionResult::CreateNew { reason } => panic!("unexpected CreateNew: {reason}"),
    }
}
