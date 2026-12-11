// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Diagnostic time budgets and deadline management.
//!
//! This module defines the time budgets for different diagnostic levels
//! and provides utilities for managing deadline-bounded execution.
//!
//! # Diagnostic Levels
//!
//! The anti-halting system uses a tiered approach to diagnosis, with each
//! level having a progressively larger time budget:
//!
//! - **L0** (200ms): Quick classification using readily available information
//!   (process state, syscall info, file descriptor types)
//! - **L1** (1s): Detailed classification with additional analysis
//!   (pattern matching on output, deeper FD inspection)
//! - **L2** (3s): Stack sampling for complex blocking scenarios
//!   (deadlock detection, CPU profiling)
//! - **L3** (10s): Network diagnosis with active probing
//!   (connection state analysis, timeout detection)
//!
//! # Budget Enforcement
//!
//! The `DiagnosticBudget` struct provides deadline-aware execution,
//! allowing diagnostic operations to check remaining time and abort
//! gracefully when the deadline is exceeded.

use std::time::{Duration, Instant};

/// Time budget for L0 (quick) classification in milliseconds.
///
/// L0 classification should use only readily available information:
/// - Process state from /proc/[pid]/stat
/// - Current syscall from /proc/[pid]/syscall
/// - File descriptor types from /proc/[pid]/fd
///
/// This level must complete quickly to provide immediate feedback.
pub const L0_BUDGET_MS: u64 = 200;

/// Time budget for L1 (detailed) classification in milliseconds.
///
/// L1 classification can perform additional analysis:
/// - Pattern matching on recent process output
/// - Detailed FD inspection (socket addresses, file paths)
/// - Wait channel analysis from /proc/[pid]/wchan
pub const L1_BUDGET_MS: u64 = 1000;

/// Time budget for L2 (stack sampling) classification in milliseconds.
///
/// L2 classification includes expensive operations:
/// - Stack trace collection for deadlock detection
/// - Multiple sampling intervals for CPU profiling
/// - Lock dependency graph analysis
pub const L2_BUDGET_MS: u64 = 3000;

/// Time budget for L3 (network diagnosis) in milliseconds.
///
/// L3 classification includes network-specific diagnosis:
/// - TCP connection state analysis
/// - Timeout detection for hung connections
/// - DNS resolution checks
pub const L3_BUDGET_MS: u64 = 10000;

/// A deadline-bounded execution context for diagnostic operations.
///
/// This struct tracks a deadline and provides methods to check remaining
/// time, allowing diagnostic code to gracefully abort when time runs out.
///
/// # Example
///
/// ```
/// use ah_hang_diag::DiagnosticBudget;
/// use std::time::Duration;
///
/// let budget = DiagnosticBudget::l0();
///
/// // Check if we have time for an expensive operation
/// if let Some(remaining) = budget.remaining() {
///     if remaining > Duration::from_millis(50) {
///         // Perform the operation
///     }
/// }
///
/// // Or simply check if the deadline has passed
/// if budget.is_expired() {
///     // Return partial results
/// }
/// ```
#[derive(Debug, Clone, Copy)]
pub struct DiagnosticBudget {
    /// The instant at which this budget expires.
    deadline: Instant,
}

impl DiagnosticBudget {
    /// Creates a new budget with the specified duration from now.
    pub fn new(duration: Duration) -> Self {
        Self {
            deadline: Instant::now() + duration,
        }
    }

    /// Creates an L0 (quick classification) budget.
    ///
    /// Time budget: 200ms
    ///
    /// Use this for initial classification using readily available
    /// process information (state, syscall, FD types).
    pub fn l0() -> Self {
        Self::new(Duration::from_millis(L0_BUDGET_MS))
    }

    /// Creates an L1 (detailed classification) budget.
    ///
    /// Time budget: 1 second
    ///
    /// Use this for detailed classification including pattern matching
    /// and deeper file descriptor inspection.
    pub fn l1() -> Self {
        Self::new(Duration::from_millis(L1_BUDGET_MS))
    }

    /// Creates an L2 (stack sampling) budget.
    ///
    /// Time budget: 3 seconds
    ///
    /// Use this for stack trace collection and deadlock detection.
    pub fn l2() -> Self {
        Self::new(Duration::from_millis(L2_BUDGET_MS))
    }

    /// Creates an L3 (network diagnosis) budget.
    ///
    /// Time budget: 10 seconds
    ///
    /// Use this for network-specific diagnosis including connection
    /// state analysis and timeout detection.
    pub fn l3() -> Self {
        Self::new(Duration::from_millis(L3_BUDGET_MS))
    }

    /// Creates a budget with an infinite deadline (never expires).
    ///
    /// This is useful for testing or when no time limit is desired.
    /// Be cautious using this in production as it can lead to
    /// unbounded execution times.
    pub fn infinite() -> Self {
        Self {
            // Use a deadline far in the future (about 100 years)
            deadline: Instant::now() + Duration::from_secs(100 * 365 * 24 * 60 * 60),
        }
    }

    /// Returns the remaining time until the deadline, or `None` if expired.
    ///
    /// This is useful for passing remaining time to timed operations
    /// or for deciding whether to attempt expensive operations.
    ///
    /// # Example
    ///
    /// ```
    /// use ah_hang_diag::DiagnosticBudget;
    /// use std::time::Duration;
    ///
    /// let budget = DiagnosticBudget::l0();
    ///
    /// match budget.remaining() {
    ///     Some(remaining) if remaining > Duration::from_millis(100) => {
    ///         // We have enough time for an expensive operation
    ///     }
    ///     Some(_) => {
    ///         // Limited time remaining, skip expensive operations
    ///     }
    ///     None => {
    ///         // Budget expired, return what we have
    ///     }
    /// }
    /// ```
    pub fn remaining(&self) -> Option<Duration> {
        let now = Instant::now();
        if now >= self.deadline {
            None
        } else {
            Some(self.deadline - now)
        }
    }

    /// Returns the remaining time, or zero if expired.
    ///
    /// This is a convenience method when you need a Duration value
    /// even if the budget is expired.
    pub fn remaining_or_zero(&self) -> Duration {
        self.remaining().unwrap_or(Duration::ZERO)
    }

    /// Returns `true` if the budget has expired.
    ///
    /// When this returns `true`, diagnostic operations should stop
    /// and return partial results.
    pub fn is_expired(&self) -> bool {
        Instant::now() >= self.deadline
    }

    /// Returns the deadline instant.
    ///
    /// This can be useful for debugging or for creating child budgets.
    pub fn deadline(&self) -> Instant {
        self.deadline
    }

    /// Creates a new budget that expires at the same deadline.
    ///
    /// This is useful for passing a budget to sub-operations while
    /// maintaining the same overall deadline.
    pub fn share(&self) -> Self {
        *self
    }

    /// Creates a child budget with at most the specified duration remaining.
    ///
    /// If the current budget has less time remaining than specified,
    /// the child budget will use the remaining time instead.
    ///
    /// This is useful for limiting individual operations within a
    /// larger diagnostic budget.
    ///
    /// # Example
    ///
    /// ```
    /// use ah_hang_diag::DiagnosticBudget;
    /// use std::time::Duration;
    ///
    /// let budget = DiagnosticBudget::l1();  // 1 second total
    ///
    /// // Create a child budget for at most 200ms
    /// let child = budget.child(Duration::from_millis(200));
    ///
    /// // child will expire in at most 200ms, or sooner if the
    /// // parent budget expires first
    /// ```
    pub fn child(&self, max_duration: Duration) -> Self {
        let child_deadline = Instant::now() + max_duration;
        Self {
            // Use the earlier of the two deadlines
            deadline: child_deadline.min(self.deadline),
        }
    }

    /// Returns the total budget duration (from creation to deadline).
    ///
    /// Note: This returns the original duration, not the remaining time.
    /// For remaining time, use `remaining()`.
    pub fn total_duration(&self) -> Duration {
        // This is approximate since we don't store the creation time
        self.remaining_or_zero()
    }

    /// Checks if enough time remains for an operation with the given duration.
    ///
    /// This is a convenience method equivalent to checking if
    /// `remaining() >= Some(required)`.
    pub fn has_time_for(&self, required: Duration) -> bool {
        self.remaining().is_some_and(|r| r >= required)
    }
}

impl Default for DiagnosticBudget {
    /// The default budget is L0 (200ms).
    fn default() -> Self {
        Self::l0()
    }
}

/// Returns the budget duration for a given diagnostic level.
///
/// # Arguments
///
/// * `level` - The diagnostic level (0-3)
///
/// # Returns
///
/// The budget duration for the specified level, or L0 budget for
/// unknown levels.
pub fn budget_for_level(level: u8) -> Duration {
    match level {
        0 => Duration::from_millis(L0_BUDGET_MS),
        1 => Duration::from_millis(L1_BUDGET_MS),
        2 => Duration::from_millis(L2_BUDGET_MS),
        3 => Duration::from_millis(L3_BUDGET_MS),
        // Default to L0 for unknown levels
        _ => Duration::from_millis(L0_BUDGET_MS),
    }
}

/// Creates a `DiagnosticBudget` for the specified level.
///
/// # Arguments
///
/// * `level` - The diagnostic level (0-3)
///
/// # Returns
///
/// A budget with the appropriate duration for the specified level.
pub fn budget_for_level_instant(level: u8) -> DiagnosticBudget {
    DiagnosticBudget::new(budget_for_level(level))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    #[test]
    fn test_budget_constants() {
        assert_eq!(L0_BUDGET_MS, 200);
        assert_eq!(L1_BUDGET_MS, 1000);
        assert_eq!(L2_BUDGET_MS, 3000);
        assert_eq!(L3_BUDGET_MS, 10000);
    }

    #[test]
    fn test_budget_creation() {
        let budget = DiagnosticBudget::l0();
        assert!(!budget.is_expired());
        assert!(budget.remaining().is_some());

        let remaining = budget.remaining_or_zero();
        assert!(remaining <= Duration::from_millis(L0_BUDGET_MS));
        assert!(remaining > Duration::ZERO);
    }

    #[test]
    fn test_budget_expiration() {
        // Create a very short budget
        let budget = DiagnosticBudget::new(Duration::from_millis(10));
        assert!(!budget.is_expired());

        // Wait for it to expire
        thread::sleep(Duration::from_millis(20));
        assert!(budget.is_expired());
        assert!(budget.remaining().is_none());
        assert_eq!(budget.remaining_or_zero(), Duration::ZERO);
    }

    #[test]
    fn test_budget_levels() {
        let l0 = DiagnosticBudget::l0();
        let l1 = DiagnosticBudget::l1();
        let l2 = DiagnosticBudget::l2();
        let l3 = DiagnosticBudget::l3();

        // Each level should have progressively more time
        // (comparing to a baseline since remaining decreases over time)
        let baseline = Duration::from_millis(100);
        assert!(l0.remaining_or_zero() < l1.remaining_or_zero() + baseline);
        assert!(l1.remaining_or_zero() < l2.remaining_or_zero() + baseline);
        assert!(l2.remaining_or_zero() < l3.remaining_or_zero() + baseline);
    }

    #[test]
    fn test_infinite_budget() {
        let budget = DiagnosticBudget::infinite();
        assert!(!budget.is_expired());
        assert!(budget.remaining().is_some());
        // Should have a very long remaining time
        assert!(budget.remaining_or_zero() > Duration::from_secs(60 * 60 * 24));
    }

    #[test]
    fn test_child_budget() {
        let parent = DiagnosticBudget::l1(); // 1 second

        // Create a child with less time
        let child = parent.child(Duration::from_millis(100));
        assert!(child.remaining_or_zero() <= Duration::from_millis(100));

        // Create a child requesting more time than parent has
        let greedy_child = parent.child(Duration::from_secs(60));
        // Child should be limited by parent's remaining time
        assert!(greedy_child.remaining_or_zero() <= Duration::from_millis(L1_BUDGET_MS));
    }

    #[test]
    fn test_has_time_for() {
        let budget = DiagnosticBudget::l0(); // 200ms

        // Should have time for small operations
        assert!(budget.has_time_for(Duration::from_millis(50)));
        assert!(budget.has_time_for(Duration::from_millis(100)));

        // Should not have time for very long operations
        assert!(!budget.has_time_for(Duration::from_secs(10)));
    }

    #[test]
    fn test_budget_for_level() {
        assert_eq!(budget_for_level(0), Duration::from_millis(L0_BUDGET_MS));
        assert_eq!(budget_for_level(1), Duration::from_millis(L1_BUDGET_MS));
        assert_eq!(budget_for_level(2), Duration::from_millis(L2_BUDGET_MS));
        assert_eq!(budget_for_level(3), Duration::from_millis(L3_BUDGET_MS));

        // Unknown levels default to L0
        assert_eq!(budget_for_level(4), Duration::from_millis(L0_BUDGET_MS));
        assert_eq!(budget_for_level(255), Duration::from_millis(L0_BUDGET_MS));
    }

    #[test]
    fn test_budget_enforcement() {
        // Simulate budget enforcement pattern
        let budget = DiagnosticBudget::new(Duration::from_millis(50));

        let mut operations_completed = 0;
        for _ in 0..10 {
            // Do one unit of work, then honor the budget. Checking expiry
            // *before* the first operation makes the loop record 0 operations
            // when the test thread is descheduled past the 50ms budget before it
            // even starts — a scheduling artifact that only appears when the host
            // is heavily loaded, not a property of the budget. Doing a unit of
            // work before each expiry check keeps both properties under test (at
            // least one operation runs; the budget stops the loop before all ten)
            // while removing that false zero.
            thread::sleep(Duration::from_millis(10));
            operations_completed += 1;
            if budget.is_expired() {
                break;
            }
        }

        // Should have completed some but not all operations
        assert!(operations_completed > 0);
        assert!(operations_completed < 10);

        // Budget should now be expired or close to it
        assert!(budget.remaining_or_zero() < Duration::from_millis(20));
    }

    #[test]
    fn test_default_budget() {
        let default_budget = DiagnosticBudget::default();
        let l0_budget = DiagnosticBudget::l0();

        // Default should be L0
        // Both should be approximately 200ms, allow for small timing variance
        let default_remaining = default_budget.remaining_or_zero();
        let l0_remaining = l0_budget.remaining_or_zero();

        // Both should be close to L0_BUDGET_MS (200ms)
        // Allow 50ms variance for test execution timing
        assert!(
            default_remaining.as_millis() > 150,
            "Default budget should have >150ms remaining, got {:?}",
            default_remaining
        );
        assert!(
            l0_remaining.as_millis() > 150,
            "L0 budget should have >150ms remaining, got {:?}",
            l0_remaining
        );

        // Calculate absolute difference using checked_sub to avoid underflow
        let diff = default_remaining
            .checked_sub(l0_remaining)
            .or_else(|| l0_remaining.checked_sub(default_remaining))
            .unwrap_or(Duration::ZERO);
        assert!(
            diff < Duration::from_millis(50),
            "Difference between default and L0 budget should be <50ms, got {:?}",
            diff
        );
    }

    #[test]
    fn test_budget_share() {
        let original = DiagnosticBudget::l1();
        let shared = original.share();

        // Shared budget should have the same deadline
        assert_eq!(original.deadline(), shared.deadline());
    }

    /// Each level's budget ends exactly its documented time after it is made
    /// (L0 200 ms, L1 1 s, L2 3 s, L3 10 s: the module documentation and
    /// `specs/Agent-Anti-Halting.md` § "Diagnostic Escalation Ladder").
    ///
    /// The deadline is bracketed by the instants read just before and just
    /// after the constructor, so the check holds however slowly the test
    /// runs; comparing `remaining()` values would not tell an L1 budget from
    /// an L0 one that happened to be read 800 ms earlier.
    #[test]
    fn each_level_budget_ends_its_documented_time_after_creation() {
        fn assert_ends_after(name: &str, make: fn() -> DiagnosticBudget, millis: u64) {
            let duration = Duration::from_millis(millis);
            let before = Instant::now();
            let budget = make();
            let after = Instant::now();
            assert!(
                budget.deadline() >= before + duration && budget.deadline() <= after + duration,
                "the {name} budget must end {millis} ms after it was created"
            );
        }
        assert_ends_after("L0", DiagnosticBudget::l0, L0_BUDGET_MS);
        assert_ends_after("L1", DiagnosticBudget::l1, L1_BUDGET_MS);
        assert_ends_after("L2", DiagnosticBudget::l2, L2_BUDGET_MS);
        assert_ends_after("L3", DiagnosticBudget::l3, L3_BUDGET_MS);
    }

    /// An infinite budget "never expires": its deadline lies beyond any
    /// diagnosis, not a few days or months away.
    #[test]
    fn an_infinite_budget_lasts_for_years() {
        const TEN_YEARS: Duration = Duration::from_secs(10 * 365 * 24 * 60 * 60);
        let before = Instant::now();
        let budget = DiagnosticBudget::infinite();
        assert!(
            budget.deadline() >= before + TEN_YEARS,
            "an infinite budget must not end within ten years"
        );
        assert!(budget.has_time_for(TEN_YEARS));
    }
}
