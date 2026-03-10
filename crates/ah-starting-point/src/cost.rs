// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cost function for ranking and selecting starting points.
//!
//! The cost function combines three dimensions — **time**, **space**, and
//! **predictability** — into a single scalar score that can be used to
//! compare starting points. Lower cost = better starting point for the
//! given weight configuration.
//!
//! This module is intentionally pure: no async, no I/O, no database access.
//! All inputs are passed explicitly, making the cost function trivially
//! testable with synthetic data.
//!
//! # Cost Formula
//!
//! ```text
//! cost = w_time * time_score + w_space * space_score + w_pred * predictability_score
//! ```
//!
//! Where the weights are first normalized so they sum to 1.0 (only ratios
//! matter), and each dimension score is normalized to the `[0, 1]` range:
//!
//! - **time_score**: `min(creation_duration_secs / 600.0, 1.0)` — a starting
//!   point that took longer to create has a higher time score. When the time
//!   weight is high the function prefers SPs that are fast to create (i.e.,
//!   already exist and are ready).
//!
//! - **space_score**: `min(disk_usage_bytes / 10 GiB, 1.0)` — higher disk
//!   usage means higher space cost.
//!
//! - **predictability_score**: Based on [`StartingPointKind`]:
//!   - `CleanClone` = 0.0 (most predictable)
//!   - `CleanBuild` = 0.3 (build artifacts may vary)
//!   - `Dirty`      = 1.0 (least predictable)
//!
//! # Normalization Constants
//!
//! Time and space scores are normalized against reference maximums (600 s and
//! 10 GiB respectively) so that each dimension contributes comparably when
//! weights are equal. Values exceeding the reference maximum are clamped
//! to 1.0.

use ah_domain_types::starting_point::{StartingPoint, StartingPointKind};
use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------
// Reference constants for normalization
// ---------------------------------------------------------------------------

/// Reference maximum creation duration for time score normalization (600 seconds = 10 minutes).
///
/// Creation durations are divided by this value and clamped to `[0, 1]`.
/// 10 minutes is a generous upper bound: most clean-clone operations complete
/// in under a minute, and even a full build from scratch rarely exceeds this.
const MAX_DURATION_SECS: f64 = 600.0;

/// Reference maximum disk usage for space score normalization (10 GiB in bytes).
///
/// Disk usage values are divided by this constant and clamped to `[0, 1]`.
/// 10 GiB covers the vast majority of repository checkouts plus build artifacts.
const MAX_DISK_USAGE_BYTES: f64 = 10.0 * 1024.0 * 1024.0 * 1024.0;

// ---------------------------------------------------------------------------
// CostWeights
// ---------------------------------------------------------------------------

/// Configurable weights for the cost function.
///
/// Each weight controls how much the corresponding dimension contributes
/// to the overall cost. Weights are relative — only ratios matter.
/// For example, `CostWeights { time: 1.0, space: 0.0, predictability: 0.0 }`
/// optimizes purely for launch speed.
///
/// # Serialization
///
/// `CostWeights` derives `Serialize` and `Deserialize` so it can be
/// embedded in TOML/JSON configuration files.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CostWeights {
    /// Weight for the time dimension (higher = prefer fast-to-launch starting points).
    pub time: f64,
    /// Weight for the space dimension (higher = prefer smaller starting points).
    pub space: f64,
    /// Weight for the predictability dimension (higher = prefer clean starting points).
    pub predictability: f64,
}

impl Default for CostWeights {
    /// Returns balanced defaults: equal weight on all three dimensions.
    fn default() -> Self {
        Self {
            time: 1.0,
            space: 1.0,
            predictability: 1.0,
        }
    }
}

// ---------------------------------------------------------------------------
// CostInput
// ---------------------------------------------------------------------------

/// Input data for the cost function, extracted from a [`StartingPoint`].
///
/// This abstraction decouples the cost calculation from the full domain type,
/// making it easy to test with synthetic data and to adapt if the domain
/// type evolves.
#[derive(Debug, Clone)]
pub struct CostInput {
    /// The kind of starting point (affects predictability score).
    pub kind: StartingPointKind,
    /// Disk usage in bytes (affects space score).
    pub disk_usage_bytes: u64,
    /// Creation duration (affects time score — shorter duration = lower cost).
    pub creation_duration: std::time::Duration,
    /// How recently the starting point was used (affects time score — recent = warmer caches).
    pub last_used_at: Option<chrono::DateTime<chrono::Utc>>,
    /// How many times used (affects time confidence — well-used SPs are proven).
    pub use_count: u64,
}

impl From<&StartingPoint> for CostInput {
    /// Convert a [`StartingPoint`] reference into a [`CostInput`] by extracting
    /// only the fields relevant to cost calculation.
    fn from(sp: &StartingPoint) -> Self {
        Self {
            kind: sp.kind,
            disk_usage_bytes: sp.disk_usage_bytes,
            creation_duration: sp.creation_duration,
            last_used_at: sp.last_used_at,
            use_count: sp.use_count,
        }
    }
}

// ---------------------------------------------------------------------------
// compute_cost
// ---------------------------------------------------------------------------

/// Compute the cost of using a given starting point with the specified weights.
///
/// **Lower cost = better starting point** for the given weight configuration.
///
/// # Cost Formula
///
/// The cost is a weighted sum of three normalized dimensions:
///
/// ```text
/// cost = w_time * time_score + w_space * space_score + w_pred * predictability_score
/// ```
///
/// Where:
///
/// - **time_score**: `min(creation_duration_secs / 600.0, 1.0)`. Starting
///   points with shorter creation durations score lower (and are thus preferred
///   when the time weight is high). The 600-second reference keeps the score
///   in `[0, 1]`.
///
/// - **space_score**: `min(disk_usage_bytes / 10 GiB, 1.0)`. Higher disk
///   usage produces a higher (worse) space score.
///
/// - **predictability_score**: Determined by [`StartingPointKind`]:
///   - `CleanClone` = 0.0 (most predictable — pristine checkout)
///   - `CleanBuild` = 0.3 (build artifacts may introduce variation)
///   - `Dirty`      = 1.0 (least predictable — uncommitted state)
///
/// # Normalization
///
/// Weights are normalized so they sum to 1.0 before applying them. This means
/// proportional weight vectors produce identical costs (e.g. `{1, 1, 1}` and
/// `{100, 100, 100}` yield the same result). If all weights are zero (or
/// negative), the function returns 0.0 — all starting points are equally
/// good when no dimension matters.
///
/// # Output Range
///
/// The returned cost is always in `[0.0, 1.0]` when weights are non-negative,
/// because each dimension score is clamped to `[0, 1]` and the normalized
/// weights sum to 1.0.
pub fn compute_cost(input: &CostInput, weights: &CostWeights) -> f64 {
    let weight_sum = weights.time + weights.space + weights.predictability;
    if weight_sum <= 0.0 {
        // All-zero (or all-negative) weights: every starting point is
        // equally good, so return the lowest possible cost.
        return 0.0;
    }

    // Normalize weights so they sum to 1.0. This ensures the output is
    // in [0, 1] and that only weight *ratios* affect the ranking.
    let w_time = weights.time / weight_sum;
    let w_space = weights.space / weight_sum;
    let w_pred = weights.predictability / weight_sum;

    // --- Time score ---
    // Lower creation duration = lower cost (the SP is ready faster).
    // Normalized against MAX_DURATION_SECS and clamped to [0, 1].
    let time_score = (input.creation_duration.as_secs_f64() / MAX_DURATION_SECS).min(1.0);

    // --- Space score ---
    // Lower disk usage = lower cost.
    // Normalized against MAX_DISK_USAGE_BYTES (10 GiB) and clamped to [0, 1].
    let space_score = (input.disk_usage_bytes as f64 / MAX_DISK_USAGE_BYTES).min(1.0);

    // --- Predictability score ---
    // CleanClone is most predictable (0.0), Dirty is least (1.0).
    let predictability_score = match input.kind {
        StartingPointKind::CleanClone => 0.0,
        StartingPointKind::CleanBuild => 0.3,
        StartingPointKind::Dirty => 1.0,
    };

    w_time * time_score + w_space * space_score + w_pred * predictability_score
}

// ===========================================================================
// Tests
// ===========================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// Helper to build a `CostInput` with sensible defaults, reducing
    /// boilerplate in individual tests.
    fn default_input() -> CostInput {
        CostInput {
            kind: StartingPointKind::CleanClone,
            disk_usage_bytes: 1_000_000,
            creation_duration: Duration::from_secs(60),
            last_used_at: None,
            use_count: 0,
        }
    }

    /// When the time weight dominates, starting points with shorter creation
    /// durations should be preferred (lower cost).
    #[test]
    fn test_cost_function_time_sensitive() {
        let weights = CostWeights {
            time: 10.0,
            space: 0.0,
            predictability: 0.0,
        };

        // A starting point with short creation time should cost less.
        let fast_sp = CostInput {
            creation_duration: Duration::from_secs(5),
            ..default_input()
        };

        let slow_sp = CostInput {
            creation_duration: Duration::from_secs(300),
            ..default_input()
        };

        let fast_cost = compute_cost(&fast_sp, &weights);
        let slow_cost = compute_cost(&slow_sp, &weights);

        assert!(
            fast_cost < slow_cost,
            "fast SP should cost less with high time weight: fast={fast_cost}, slow={slow_cost}"
        );
    }

    /// When the space weight dominates, starting points with smaller disk
    /// usage should be preferred (lower cost).
    #[test]
    fn test_cost_function_space_sensitive() {
        let weights = CostWeights {
            time: 0.0,
            space: 10.0,
            predictability: 0.0,
        };

        let small_sp = CostInput {
            kind: StartingPointKind::CleanBuild,
            disk_usage_bytes: 1_000,
            creation_duration: Duration::from_secs(60),
            last_used_at: None,
            use_count: 0,
        };

        let large_sp = CostInput {
            kind: StartingPointKind::CleanBuild,
            disk_usage_bytes: 5_000_000_000, // 5 GB
            creation_duration: Duration::from_secs(60),
            last_used_at: None,
            use_count: 0,
        };

        let small_cost = compute_cost(&small_sp, &weights);
        let large_cost = compute_cost(&large_sp, &weights);

        assert!(
            small_cost < large_cost,
            "smaller SP should cost less with high space weight: small={small_cost}, large={large_cost}"
        );
    }

    /// When the predictability weight dominates, cleaner starting points
    /// should be preferred: CleanClone < CleanBuild < Dirty.
    #[test]
    fn test_cost_function_predictability_sensitive() {
        let weights = CostWeights {
            time: 0.0,
            space: 0.0,
            predictability: 10.0,
        };

        let clean_clone = CostInput {
            kind: StartingPointKind::CleanClone,
            disk_usage_bytes: 1_000_000,
            creation_duration: Duration::from_secs(60),
            last_used_at: None,
            use_count: 0,
        };

        let clean_build = CostInput {
            kind: StartingPointKind::CleanBuild,
            disk_usage_bytes: 1_000_000,
            creation_duration: Duration::from_secs(60),
            last_used_at: None,
            use_count: 0,
        };

        let dirty = CostInput {
            kind: StartingPointKind::Dirty,
            disk_usage_bytes: 1_000_000,
            creation_duration: Duration::from_secs(60),
            last_used_at: None,
            use_count: 0,
        };

        let clone_cost = compute_cost(&clean_clone, &weights);
        let build_cost = compute_cost(&clean_build, &weights);
        let dirty_cost = compute_cost(&dirty, &weights);

        assert!(
            clone_cost < build_cost,
            "clean clone should cost less than clean build: clone={clone_cost}, build={build_cost}"
        );
        assert!(
            build_cost < dirty_cost,
            "clean build should cost less than dirty: build={build_cost}, dirty={dirty_cost}"
        );
    }

    /// Verifies several important normalization properties:
    ///
    /// 1. Proportional weight vectors produce identical costs (only ratios matter).
    /// 2. All-zero weights return 0.0.
    /// 3. The cost is always in `[0, 1]` for non-negative weights.
    #[test]
    fn test_cost_function_weights_normalized() {
        let input = CostInput {
            kind: StartingPointKind::CleanBuild,
            disk_usage_bytes: 500_000_000,
            creation_duration: Duration::from_secs(30),
            last_used_at: None,
            use_count: 5,
        };

        // Same ratios should produce same costs regardless of scale.
        let weights_small = CostWeights {
            time: 1.0,
            space: 1.0,
            predictability: 1.0,
        };
        let weights_large = CostWeights {
            time: 100.0,
            space: 100.0,
            predictability: 100.0,
        };

        let cost_small = compute_cost(&input, &weights_small);
        let cost_large = compute_cost(&input, &weights_large);

        assert!(
            (cost_small - cost_large).abs() < 1e-10,
            "proportional weights should produce same cost: {cost_small} vs {cost_large}"
        );

        // All-zero weights should return 0.
        let zero_weights = CostWeights {
            time: 0.0,
            space: 0.0,
            predictability: 0.0,
        };
        assert_eq!(compute_cost(&input, &zero_weights), 0.0);

        // Cost should always be in [0, 1] range when weights are normalized.
        let cost = compute_cost(&input, &CostWeights::default());
        assert!(
            (0.0..=1.0).contains(&cost),
            "cost should be in [0, 1]: {cost}"
        );
    }
}
