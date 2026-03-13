// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Timeout and deadline utilities for process containment operations.
//!
//! This module provides the [`Deadline`] type for tracking wall-clock time
//! limits on containment operations. It is designed to support timeout-bounded
//! operations that need to be completed within a specified duration.
//!
//! # Design Rationale
//!
//! Using deadlines rather than durations for timeout tracking ensures that:
//!
//! 1. **Composable timeouts**: When an operation consists of multiple steps,
//!    each step can check the same deadline without recalculating remaining time.
//!
//! 2. **No time drift**: Wall-clock deadlines prevent accumulated timing errors
//!    that can occur when subtracting elapsed time from a duration.
//!
//! 3. **Simple API**: The `remaining()` and `is_expired()` methods provide
//!    all necessary functionality for timeout-bounded loops.
//!
//! # Examples
//!
//! ```
//! use std::time::Duration;
//! use ah_proc_contain::Deadline;
//!
//! // Create a deadline 5 seconds from now
//! let deadline = Deadline::from_duration(Duration::from_secs(5));
//!
//! // Check if we still have time
//! if let Some(remaining) = deadline.remaining() {
//!     println!("We have {remaining:?} remaining");
//! } else {
//!     println!("Deadline has expired");
//! }
//!
//! // Alternative: use the boolean check
//! if deadline.is_expired() {
//!     println!("Time's up!");
//! }
//! ```

use std::time::{Duration, Instant};

/// A deadline tracker for timeout-bounded operations.
///
/// `Deadline` wraps an [`Instant`] representing the wall-clock time at which
/// an operation should be considered timed out. This provides a simple and
/// efficient way to implement timeout logic without repeatedly calculating
/// remaining time.
///
/// # Thread Safety
///
/// `Deadline` is `Send` and `Sync` because it only contains an [`Instant`],
/// which is itself thread-safe. Multiple threads can safely check the same
/// deadline simultaneously.
///
/// # Examples
///
/// ## Basic usage
///
/// ```
/// use std::time::Duration;
/// use std::thread;
/// use ah_proc_contain::Deadline;
///
/// let deadline = Deadline::from_duration(Duration::from_millis(100));
///
/// // Do some work while checking the deadline
/// while !deadline.is_expired() {
///     // Do a small unit of work
///     thread::sleep(Duration::from_millis(10));
/// }
/// ```
///
/// ## Using remaining time
///
/// ```
/// use std::time::Duration;
/// use ah_proc_contain::Deadline;
///
/// let deadline = Deadline::from_duration(Duration::from_secs(1));
///
/// // Pass remaining time to a blocking operation
/// if let Some(timeout) = deadline.remaining() {
///     // Use timeout for a blocking operation
///     println!("Blocking for up to {timeout:?}");
/// }
/// ```
#[derive(Debug, Clone, Copy)]
pub struct Deadline {
    /// The instant at which this deadline expires.
    end: Instant,
}

impl Deadline {
    /// Creates a new deadline that expires after the given duration.
    ///
    /// The deadline is calculated relative to the current instant, so calling
    /// this function at different times produces different deadlines.
    ///
    /// # Arguments
    ///
    /// * `timeout` - The duration until the deadline expires.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::Duration;
    /// use ah_proc_contain::Deadline;
    ///
    /// // Create a 5-second deadline
    /// let deadline = Deadline::from_duration(Duration::from_secs(5));
    /// assert!(!deadline.is_expired());
    /// ```
    ///
    /// # Panics
    ///
    /// This function may panic if the resulting instant would overflow
    /// (i.e., if `timeout` is extremely large). In practice, this is unlikely
    /// for reasonable timeout values.
    #[must_use]
    pub fn from_duration(timeout: Duration) -> Self {
        Self {
            end: Instant::now() + timeout,
        }
    }

    /// Creates a new deadline that expires at the given instant.
    ///
    /// This is useful when you want to create a deadline from an absolute
    /// point in time rather than a duration.
    ///
    /// # Arguments
    ///
    /// * `end` - The instant at which the deadline expires.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::{Duration, Instant};
    /// use ah_proc_contain::Deadline;
    ///
    /// let end_time = Instant::now() + Duration::from_secs(10);
    /// let deadline = Deadline::from_instant(end_time);
    /// ```
    #[must_use]
    pub const fn from_instant(end: Instant) -> Self {
        Self { end }
    }

    /// Returns the remaining time until the deadline, or `None` if expired.
    ///
    /// This method returns `Some(duration)` if the deadline has not yet
    /// passed, where `duration` is the time remaining. If the deadline
    /// has already passed, it returns `None`.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::Duration;
    /// use std::thread;
    /// use ah_proc_contain::Deadline;
    ///
    /// let deadline = Deadline::from_duration(Duration::from_millis(50));
    ///
    /// // Should have time remaining
    /// assert!(deadline.remaining().is_some());
    ///
    /// // After sleeping past the deadline
    /// thread::sleep(Duration::from_millis(100));
    /// assert!(deadline.remaining().is_none());
    /// ```
    #[must_use]
    pub fn remaining(&self) -> Option<Duration> {
        self.end.checked_duration_since(Instant::now())
    }

    /// Returns `true` if the deadline has expired.
    ///
    /// This is equivalent to `deadline.remaining().is_none()` but may be
    /// slightly more efficient as it avoids computing the exact remaining
    /// duration.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::Duration;
    /// use std::thread;
    /// use ah_proc_contain::Deadline;
    ///
    /// let deadline = Deadline::from_duration(Duration::from_millis(50));
    /// assert!(!deadline.is_expired());
    ///
    /// thread::sleep(Duration::from_millis(100));
    /// assert!(deadline.is_expired());
    /// ```
    #[must_use]
    pub fn is_expired(&self) -> bool {
        Instant::now() >= self.end
    }

    /// Returns the instant at which this deadline expires.
    ///
    /// This can be useful for debugging or for creating derived deadlines.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::{Duration, Instant};
    /// use ah_proc_contain::Deadline;
    ///
    /// let before = Instant::now();
    /// let deadline = Deadline::from_duration(Duration::from_secs(5));
    /// let after = Instant::now();
    ///
    /// // The deadline's end instant should be approximately 5 seconds after creation
    /// assert!(deadline.end_instant() >= before + Duration::from_secs(5));
    /// assert!(deadline.end_instant() <= after + Duration::from_secs(5));
    /// ```
    #[must_use]
    pub const fn end_instant(&self) -> Instant {
        self.end
    }

    /// Creates a new deadline that is the minimum of this deadline and another.
    ///
    /// This is useful when you have multiple time constraints and need to
    /// respect the most restrictive one.
    ///
    /// # Arguments
    ///
    /// * `other` - Another deadline to compare with.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::Duration;
    /// use ah_proc_contain::Deadline;
    ///
    /// let short = Deadline::from_duration(Duration::from_secs(1));
    /// let long = Deadline::from_duration(Duration::from_secs(10));
    ///
    /// let combined = short.min(long);
    /// // combined will expire at the same time as `short`
    /// ```
    #[must_use]
    pub fn min(self, other: Deadline) -> Deadline {
        if self.end <= other.end { self } else { other }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    /// Test basic deadline creation and expiration.
    #[test]
    fn test_deadline_basic() {
        // A deadline in the future should not be expired
        let deadline = Deadline::from_duration(Duration::from_secs(60));
        assert!(!deadline.is_expired());
        assert!(deadline.remaining().is_some());

        // A deadline with zero duration should be immediately expired or about to
        // (depending on timing, it might not be expired yet)
        let zero_deadline = Deadline::from_duration(Duration::ZERO);
        // Sleep briefly to ensure it expires
        thread::sleep(Duration::from_millis(1));
        assert!(zero_deadline.is_expired());
        assert!(zero_deadline.remaining().is_none());
    }

    /// Test deadline expiration tracking.
    #[test]
    fn test_deadline_tracking() {
        let deadline = Deadline::from_duration(Duration::from_millis(50));

        // Initially should have remaining time
        let initial_remaining = deadline.remaining();
        assert!(initial_remaining.is_some());

        // After sleeping past the deadline, should be expired
        thread::sleep(Duration::from_millis(100));

        assert!(deadline.is_expired());
        assert!(deadline.remaining().is_none());
    }

    /// Test from_instant constructor.
    #[test]
    fn test_from_instant() {
        let future = Instant::now() + Duration::from_secs(60);
        let deadline = Deadline::from_instant(future);

        assert!(!deadline.is_expired());
        assert_eq!(deadline.end_instant(), future);
    }

    /// Test the min method.
    #[test]
    fn test_deadline_min() {
        let short = Deadline::from_duration(Duration::from_millis(10));
        let long = Deadline::from_duration(Duration::from_millis(100));

        let min1 = short.min(long);
        let min2 = long.min(short);

        // Both should give us the shorter deadline
        assert_eq!(min1.end_instant(), short.end_instant());
        assert_eq!(min2.end_instant(), short.end_instant());
    }

    /// Test that remaining time decreases over time.
    #[test]
    fn test_remaining_decreases() {
        let deadline = Deadline::from_duration(Duration::from_millis(200));

        let first = deadline.remaining();
        thread::sleep(Duration::from_millis(50));
        let second = deadline.remaining();

        assert!(first.is_some());
        assert!(second.is_some());

        // Note: We can't assert exact values due to timing jitter,
        // but second should be less than first
        if let (Some(f), Some(s)) = (first, second) {
            // Allow for some timing variance, but second should definitely be smaller
            assert!(s < f, "Expected {s:?} < {f:?}");
        }
    }

    /// Test deadline Clone and Copy.
    #[test]
    fn test_deadline_clone_copy() {
        let original = Deadline::from_duration(Duration::from_secs(1));

        // Test Copy
        let copied = original;
        assert_eq!(copied.end_instant(), original.end_instant());

        // Test Clone - use explicit Clone trait to verify it's implemented
        let cloned = Clone::clone(&original);
        assert_eq!(cloned.end_instant(), original.end_instant());
    }

    /// Test deadline Debug formatting.
    #[test]
    fn test_deadline_debug() {
        let deadline = Deadline::from_duration(Duration::from_secs(1));
        let debug_str = format!("{deadline:?}");

        // Should contain "Deadline" and "end"
        assert!(debug_str.contains("Deadline"));
        assert!(debug_str.contains("end"));
    }

    /// Test that deadline with same instant compares correctly in min.
    #[test]
    fn test_deadline_min_same() {
        let instant = Instant::now() + Duration::from_secs(1);
        let d1 = Deadline::from_instant(instant);
        let d2 = Deadline::from_instant(instant);

        let min = d1.min(d2);
        assert_eq!(min.end_instant(), instant);
    }
}
