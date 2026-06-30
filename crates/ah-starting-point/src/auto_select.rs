// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Auto-selection algorithm for choosing the best starting point.
//!
//! Given a list of candidate starting points (pre-filtered by the caller for
//! repo URL, commit compatibility, etc.) and a set of cost weights, this
//! module picks the candidate with the lowest cost — or recommends creating
//! a new clean clone when no candidates exist.
//!
//! The core algorithm ([`select_starting_point_auto`]) is intentionally pure:
//! no async, no I/O, no database access. The only dependency is the
//! [`compute_cost`] function from the sibling [`cost`](crate::cost) module
//! and the domain types from `ah-domain-types`.
//!
//! The [`resolve_auto_starting_point`] async function is the integration
//! entry point that combines provider I/O (listing candidates for a
//! repository) with the pure cost-based selection algorithm. It also logs
//! the decision and reasoning using structured `tracing` fields for
//! telemetry and diagnostics.

use ah_domain_types::starting_point::{StartingPoint, StartingPointKind};
use anyhow::Result;

use crate::cost::{CostInput, CostWeights, compute_cost};
use crate::provider::StartingPointProvider;

// ---------------------------------------------------------------------------
// SelectionResult
// ---------------------------------------------------------------------------

/// The outcome of the auto-selection algorithm.
///
/// Either an existing starting point is selected (with its computed cost and
/// a human-readable explanation), or the algorithm recommends creating a new
/// clean clone because no suitable candidates were available.
#[derive(Debug, Clone)]
pub enum SelectionResult {
    /// Use an existing starting point (identified by ID).
    ///
    /// The `StartingPoint` is boxed to avoid a large size difference between
    /// enum variants (`StartingPoint` is ~272 bytes vs ~24 bytes for
    /// `CreateNew`). See clippy `large_enum_variant` lint.
    UseExisting {
        /// The selected starting point.
        starting_point: Box<StartingPoint>,
        /// The computed cost that led to this selection.
        cost: f64,
        /// Human-readable explanation of why this was selected.
        reason: String,
    },
    /// No suitable existing starting point found; create a new clean clone.
    CreateNew {
        /// Human-readable explanation of why creation is recommended.
        reason: String,
    },
}

// ---------------------------------------------------------------------------
// select_starting_point_auto
// ---------------------------------------------------------------------------

/// Select the best starting point from a list of candidates using the cost function.
///
/// The algorithm:
/// 1. If the candidate list is empty, return [`SelectionResult::CreateNew`].
/// 2. Compute cost for each candidate using [`compute_cost`].
/// 3. Select the candidate with the lowest cost.
/// 4. Return [`SelectionResult::UseExisting`] with the selected candidate and its cost.
///
/// The caller is responsible for pre-filtering candidates (e.g. by repo URL,
/// by commit compatibility) before calling this function. This separation of
/// concerns keeps the selection algorithm focused on cost-based ranking.
///
/// ## Arguments
///
/// * `candidates` - Pre-filtered list of starting points to evaluate.
/// * `weights` - Cost function weights controlling the trade-off between
///   time, space, and predictability.
///
/// ## Returns
///
/// A [`SelectionResult`] indicating which starting point to use or whether
/// to create a new one.
pub fn select_starting_point_auto(
    candidates: &[StartingPoint],
    weights: &CostWeights,
) -> SelectionResult {
    if candidates.is_empty() {
        return SelectionResult::CreateNew {
            reason: "No existing starting points available; creating a new clean clone".to_string(),
        };
    }

    // Evaluate each candidate and keep track of the one with the lowest cost.
    // We iterate rather than using `min_by` so we can compute the cost exactly
    // once per candidate and preserve the winning cost value for the result.
    let mut best: Option<(&StartingPoint, f64)> = None;

    for sp in candidates {
        let input = CostInput::from(sp);
        let cost = compute_cost(&input, weights);

        let is_better = match best {
            None => true,
            Some((_, best_cost)) => cost < best_cost,
        };

        if is_better {
            best = Some((sp, cost));
        }
    }

    // Safety: `candidates` is non-empty (checked above), so `best` is always `Some`.
    let (selected, cost) = best.expect("candidates is non-empty; best must be Some");

    let kind_label = match selected.kind {
        StartingPointKind::CleanClone => "clean clone",
        StartingPointKind::CleanBuild => "clean build",
        StartingPointKind::Dirty => "dirty",
    };

    SelectionResult::UseExisting {
        starting_point: Box::new(selected.clone()),
        cost,
        reason: format!(
            "Selected {} starting point '{}' (cost: {:.4}, kind: {:?}, size: {} bytes)",
            kind_label, selected.id, cost, selected.kind, selected.disk_usage_bytes,
        ),
    }
}

// ---------------------------------------------------------------------------
// resolve_auto_starting_point (async integration entry point)
// ---------------------------------------------------------------------------

/// Resolve the starting point for "auto" mode by querying the provider
/// for candidates and running the cost-based selection algorithm.
///
/// This is the async integration entry point — it combines provider I/O
/// (listing candidates for a repository) with the pure cost-based
/// selection algorithm from [`select_starting_point_auto`].
///
/// The function logs the decision and reasoning using structured `tracing`
/// fields so that telemetry and diagnostics can capture:
/// - How many candidates were found for the repository.
/// - Which starting point was selected (or why a new clone is recommended).
/// - The computed cost that drove the decision.
///
/// ## Arguments
///
/// * `provider` - The starting point provider to query for candidates.
/// * `repo_url` - Repository URL to filter candidates by.
/// * `weights` - Cost function weights controlling the trade-off between
///   time, space, and predictability.
///
/// ## Returns
///
/// A [`SelectionResult`] indicating which starting point to use or whether
/// to create a new one.
///
/// ## Errors
///
/// Returns an error if the provider fails to list starting points (e.g.
/// network error, database unavailable).
pub async fn resolve_auto_starting_point(
    provider: &dyn StartingPointProvider,
    repo_url: &str,
    weights: &CostWeights,
) -> Result<SelectionResult> {
    let candidates = provider.list(repo_url).await?;

    tracing::info!(
        repo_url = %repo_url,
        candidate_count = candidates.len(),
        "Auto selection: queried starting point candidates"
    );

    let result = select_starting_point_auto(&candidates, weights);

    // Log the decision with structured fields for telemetry.
    match &result {
        SelectionResult::UseExisting {
            starting_point,
            cost,
            reason,
        } => {
            tracing::info!(
                selected_id = %starting_point.id,
                selected_kind = ?starting_point.kind,
                cost = cost,
                reason = %reason,
                "Auto selection decision: using existing starting point"
            );
        }
        SelectionResult::CreateNew { reason } => {
            tracing::info!(
                reason = %reason,
                "Auto selection decision: recommending new clean clone"
            );
        }
    }

    Ok(result)
}

// ===========================================================================
// Tests
// ===========================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use ah_domain_types::fs_snapshots::SnapshotProviderKind;
    use ah_domain_types::starting_point::{StartingPointId, StartingPointKind, StorageBackend};

    /// Helper to build a `StartingPoint` with the given parameters and
    /// sensible defaults for the remaining fields, reducing boilerplate
    /// in individual tests.
    fn make_sp(
        id: &str,
        kind: StartingPointKind,
        disk_bytes: u64,
        creation_secs: u64,
    ) -> StartingPoint {
        StartingPoint {
            id: StartingPointId::new(id),
            kind,
            repo_url: "https://github.com/test/repo.git".to_string(),
            base_commit: "abc123".to_string(),
            working_copy_patch: None,
            storage: StorageBackend::FsSnapshot {
                snapshot_id: format!("snap-{id}"),
                provider_kind: SnapshotProviderKind::Git,
                snapshot_meta: Default::default(),
            },
            artifact: None,
            created_at: chrono::Utc::now(),
            disk_usage_bytes: disk_bytes,
            creation_duration: std::time::Duration::from_secs(creation_secs),
            last_used_at: None,
            use_count: 0,
        }
    }

    /// With balanced (default) weights, a clean clone should be preferred over
    /// a dirty starting point of similar size, because clean clones have the
    /// best predictability score (0.0 vs 1.0 for dirty).
    #[test]
    fn test_auto_select_uses_existing_clean() {
        let candidates = vec![
            make_sp("sp-clean", StartingPointKind::CleanClone, 1_000_000, 30),
            make_sp("sp-dirty", StartingPointKind::Dirty, 2_000_000, 10),
        ];

        // Default balanced weights should prefer clean clone because the
        // predictability dimension penalises dirty starting points heavily.
        let weights = CostWeights::default();
        let result = select_starting_point_auto(&candidates, &weights);

        match result {
            SelectionResult::UseExisting {
                starting_point,
                cost,
                reason,
            } => {
                assert_eq!(
                    starting_point.id.as_str(),
                    "sp-clean",
                    "should select clean starting point with balanced weights"
                );
                assert!(cost >= 0.0, "cost must be non-negative");
                assert!(!reason.is_empty(), "reason must be non-empty");
            }
            SelectionResult::CreateNew { .. } => {
                panic!("should not create new when candidates exist")
            }
        }
    }

    /// When time and space weights dominate and predictability is zeroed out,
    /// a tiny, fast-to-create dirty starting point should beat a large, slow
    /// clean clone.
    #[test]
    fn test_auto_select_uses_dirty() {
        // Dirty SP: tiny (1 KB) and created in 1 second.
        // Clean SP: huge (5 GB) and created in 300 seconds.
        let candidates = vec![
            make_sp(
                "sp-clean",
                StartingPointKind::CleanClone,
                5_000_000_000,
                300,
            ),
            make_sp("sp-dirty", StartingPointKind::Dirty, 1_000, 1),
        ];

        // Very high time and space weights, zero predictability weight.
        // This should prefer the dirty SP because it is tiny and fast.
        let weights = CostWeights {
            time: 10.0,
            space: 10.0,
            predictability: 0.0,
        };
        let result = select_starting_point_auto(&candidates, &weights);

        match result {
            SelectionResult::UseExisting { starting_point, .. } => {
                assert_eq!(
                    starting_point.id.as_str(),
                    "sp-dirty",
                    "should select dirty SP when time+space matter and predictability doesn't"
                );
            }
            SelectionResult::CreateNew { .. } => {
                panic!("should not create new when candidates exist")
            }
        }
    }

    /// When the candidate list is empty, the algorithm should recommend
    /// creating a new clean clone.
    #[test]
    fn test_auto_select_creates_new() {
        let candidates: Vec<StartingPoint> = vec![];
        let weights = CostWeights::default();

        let result = select_starting_point_auto(&candidates, &weights);

        match result {
            SelectionResult::CreateNew { reason } => {
                assert!(
                    reason.contains("No existing"),
                    "reason should explain why creation is needed: {reason}"
                );
            }
            SelectionResult::UseExisting { .. } => {
                panic!("should not select existing when no candidates");
            }
        }
    }

    // -----------------------------------------------------------------------
    // Async integration tests (resolve_auto_starting_point)
    // -----------------------------------------------------------------------

    use crate::test_support::InMemoryStartingPointProvider;

    /// Integration test: `resolve_auto_starting_point` queries the provider,
    /// runs the cost-based selection, and returns the best candidate.
    ///
    /// Verifies the full async pipeline: provider I/O -> pure algorithm -> result.
    /// Also verifies that querying a non-existent repo correctly produces
    /// `CreateNew`.
    #[tokio::test]
    async fn test_task_auto_selection_integration() {
        let provider = InMemoryStartingPointProvider::new();
        let repo_url = "https://github.com/test/repo.git";

        // Seed the provider with a clean clone and a dirty SP for the same repo.
        provider
            .create_clean_clone(repo_url, "abc123")
            .await
            .expect("create_clean_clone should succeed");
        // Create a second dirty SP to give the algorithm a real choice.
        // Dirty capture requires a PreparedWorkspace whose exec_path is used
        // as the repo_url in InMemoryStartingPointProvider, so we use
        // create_clean_build as a proxy for a second candidate with a
        // different kind.
        provider
            .create_clean_build(
                repo_url,
                "abc123",
                &ah_domain_types::starting_point::BuildConfig {
                    build_command: "make".to_string(),
                    ..Default::default()
                },
            )
            .await
            .expect("create_clean_build should succeed");

        // --- Case 1: candidates exist -> should select one of them ---
        let weights = CostWeights::default();
        let result = resolve_auto_starting_point(&provider, repo_url, &weights)
            .await
            .expect("resolve_auto_starting_point should succeed");

        match result {
            SelectionResult::UseExisting {
                starting_point,
                cost,
                reason,
            } => {
                assert!(cost >= 0.0, "cost must be non-negative");
                assert!(!reason.is_empty(), "reason must be non-empty");
                // With default balanced weights, the CleanClone has the best
                // predictability score (0.0), so it should be preferred over
                // CleanBuild (0.3). Both have zero disk usage in InMemory
                // provider, so space and time scores are equal.
                assert_eq!(
                    starting_point.kind,
                    StartingPointKind::CleanClone,
                    "should prefer clean clone with balanced weights"
                );
            }
            SelectionResult::CreateNew { reason } => {
                panic!(
                    "should use existing starting point when candidates are available, \
                     but got CreateNew: {reason}"
                );
            }
        }

        // --- Case 2: no candidates for a different repo -> CreateNew ---
        let result_empty = resolve_auto_starting_point(
            &provider,
            "https://github.com/nonexistent/repo.git",
            &weights,
        )
        .await
        .expect("resolve_auto_starting_point should succeed for empty repo");

        match result_empty {
            SelectionResult::CreateNew { reason } => {
                assert!(
                    reason.contains("No existing"),
                    "reason should explain why creation is needed: {reason}"
                );
            }
            SelectionResult::UseExisting { .. } => {
                panic!("should create new when no candidates for this repo");
            }
        }
    }

    /// Integration test: `resolve_auto_starting_point` produces a result
    /// that contains meaningful, log-ready information about the decision.
    ///
    /// The function uses structured `tracing` fields internally. This test
    /// verifies that the returned `SelectionResult` carries enough context
    /// for downstream logging and telemetry:
    /// - The reason includes the starting point's ID for traceability.
    /// - The reason includes the computed cost for decision auditing.
    /// - The cost is within the normalized `[0, 1]` range.
    #[tokio::test]
    async fn test_task_auto_selection_logs_decision() {
        let provider = InMemoryStartingPointProvider::new();
        let repo_url = "https://github.com/test/repo.git";

        // Create a single clean clone candidate.
        provider
            .create_clean_clone(repo_url, "abc123")
            .await
            .expect("create_clean_clone should succeed");

        // Use weights that heavily favor time to exercise a specific
        // decision path.
        let weights = CostWeights {
            time: 10.0,
            space: 0.0,
            predictability: 0.0,
        };

        let result = resolve_auto_starting_point(&provider, repo_url, &weights)
            .await
            .expect("resolve_auto_starting_point should succeed");

        match &result {
            SelectionResult::UseExisting {
                reason,
                cost,
                starting_point,
            } => {
                // The reason should contain the starting point ID so that
                // log messages are traceable to a specific SP.
                assert!(
                    reason.contains(starting_point.id.as_str()),
                    "reason should contain the starting point ID for log tracing; \
                     got: '{reason}', expected ID: '{}'",
                    starting_point.id
                );
                // The reason should include the cost for decision auditing.
                assert!(
                    reason.contains("cost:"),
                    "reason should include 'cost:' for decision auditing; got: '{reason}'"
                );
                // The cost should be normalized (within [0, 1] given the
                // normalization constants in the cost module).
                assert!(
                    *cost >= 0.0 && *cost <= 1.0,
                    "cost should be in [0, 1] for consistent log output; got: {cost}"
                );
            }
            SelectionResult::CreateNew { reason } => {
                panic!(
                    "should select existing when candidates are available, \
                     but got CreateNew: {reason}"
                );
            }
        }

        // Also verify the CreateNew path produces a non-empty, meaningful reason.
        let result_empty = resolve_auto_starting_point(
            &provider,
            "https://github.com/nonexistent/repo.git",
            &weights,
        )
        .await
        .expect("resolve_auto_starting_point should succeed");

        match &result_empty {
            SelectionResult::CreateNew { reason } => {
                assert!(
                    !reason.is_empty(),
                    "creation reason should be non-empty for logging"
                );
                assert!(
                    reason.contains("No existing")
                        || reason.contains("no")
                        || reason.contains("create"),
                    "creation reason should explain why a new clone is needed: '{reason}'"
                );
            }
            SelectionResult::UseExisting { .. } => {
                panic!("should create new when no candidates for this repo");
            }
        }
    }
}
