// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Stack fingerprinting for fast comparison.
//!
//! This module provides the `StackFingerprint` struct which computes a compact
//! hash-based fingerprint of a stack trace. Fingerprints enable O(1) equality
//! checks between stack samples, which is critical for efficiently detecting
//! when a process is stuck in the same code path.
//!
//! # Algorithm
//!
//! The fingerprint is computed by hashing all frame addresses in sequence.
//! This approach:
//! - Ignores symbol names (which may not be available)
//! - Captures the exact sequence of function calls
//! - Produces a fixed-size 64-bit value suitable for comparison and storage
//!
//! # Usage
//!
//! ```
//! use ah_hang_diag::stack::{StackFrame, StackFingerprint};
//!
//! let frames = vec![
//!     StackFrame::from_address(0x1000),
//!     StackFrame::from_address(0x2000),
//!     StackFrame::from_address(0x3000),
//! ];
//!
//! let fingerprint = StackFingerprint::from_frames(&frames);
//!
//! // Fingerprints of identical stacks match
//! let same_fingerprint = StackFingerprint::from_frames(&frames);
//! assert!(fingerprint.matches(&same_fingerprint));
//! ```

#![deny(clippy::unwrap_used, clippy::expect_used)]

use super::frame::StackFrame;
use serde::{Deserialize, Serialize};
use std::hash::{Hash, Hasher};

/// A compact fingerprint of a stack trace for fast comparison.
///
/// The fingerprint is a 64-bit hash of all frame addresses in a stack sample.
/// Two fingerprints are considered equal if and only if their underlying
/// stacks have identical frame addresses in the same order.
///
/// # Collision Resistance
///
/// The fingerprint uses the default Rust hasher (SipHash-1-3), which provides
/// reasonable collision resistance for our use case. False positives (different
/// stacks with the same fingerprint) are theoretically possible but extremely
/// rare in practice.
///
/// # Thread Safety
///
/// `StackFingerprint` is `Copy` and can be safely shared across threads.
///
/// # Example
///
/// ```
/// use ah_hang_diag::stack::{StackFrame, StackFingerprint};
///
/// let frames = vec![
///     StackFrame::from_address(0x401000),
///     StackFrame::from_address(0x402000),
/// ];
///
/// let fp = StackFingerprint::from_frames(&frames);
///
/// // Compare with another fingerprint
/// let other_fp = StackFingerprint::from_frames(&frames);
/// assert!(fp.matches(&other_fp));
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct StackFingerprint(u64);

impl StackFingerprint {
    /// Creates a fingerprint from a slice of stack frames.
    ///
    /// The fingerprint is computed by hashing all frame addresses in sequence.
    /// An empty frame slice produces a deterministic zero hash (all zeros is
    /// also a valid hash, just very unlikely for non-empty inputs).
    ///
    /// # Arguments
    ///
    /// * `frames` - The stack frames to fingerprint, in order from top of stack
    ///   (current instruction) to bottom (entry point).
    ///
    /// # Returns
    ///
    /// A `StackFingerprint` uniquely identifying this stack configuration.
    ///
    /// # Example
    ///
    /// ```
    /// use ah_hang_diag::stack::{StackFrame, StackFingerprint};
    ///
    /// let frames = vec![
    ///     StackFrame::with_symbol(0x1000, "main"),
    ///     StackFrame::with_symbol(0x2000, "foo"),
    /// ];
    ///
    /// let fp = StackFingerprint::from_frames(&frames);
    /// ```
    pub fn from_frames(frames: &[StackFrame]) -> Self {
        use std::collections::hash_map::DefaultHasher;

        let mut hasher = DefaultHasher::new();

        // Hash the number of frames first to distinguish stacks of different lengths
        // that might have overlapping address sequences
        frames.len().hash(&mut hasher);

        // Hash each frame's address in sequence
        // We only use addresses, not symbols, because:
        // 1. Symbols may not be available
        // 2. The same code can have different symbols (e.g., after relinking)
        // 3. Addresses uniquely identify the code being executed
        for frame in frames {
            frame.address.hash(&mut hasher);
        }

        Self(hasher.finish())
    }

    /// Creates a fingerprint from a raw hash value.
    ///
    /// This is primarily useful for deserialization or when transferring
    /// fingerprints between systems.
    ///
    /// # Arguments
    ///
    /// * `hash` - The raw 64-bit hash value.
    ///
    /// # Example
    ///
    /// ```
    /// use ah_hang_diag::stack::StackFingerprint;
    ///
    /// let fp = StackFingerprint::from_raw(0xDEADBEEFCAFEBABE);
    /// assert_eq!(fp.as_u64(), 0xDEADBEEFCAFEBABE);
    /// ```
    pub fn from_raw(hash: u64) -> Self {
        Self(hash)
    }

    /// Checks if this fingerprint matches another.
    ///
    /// Two fingerprints match if they have the same underlying hash value,
    /// indicating that they (very likely) represent identical stack traces.
    ///
    /// # Arguments
    ///
    /// * `other` - The fingerprint to compare against.
    ///
    /// # Returns
    ///
    /// `true` if the fingerprints match, `false` otherwise.
    ///
    /// # Example
    ///
    /// ```
    /// use ah_hang_diag::stack::{StackFrame, StackFingerprint};
    ///
    /// let frames = vec![StackFrame::from_address(0x1000)];
    /// let fp1 = StackFingerprint::from_frames(&frames);
    /// let fp2 = StackFingerprint::from_frames(&frames);
    ///
    /// assert!(fp1.matches(&fp2));
    /// ```
    pub fn matches(&self, other: &StackFingerprint) -> bool {
        self.0 == other.0
    }

    /// Returns the raw 64-bit hash value.
    ///
    /// This can be useful for:
    /// - Logging and debugging
    /// - Storing fingerprints in databases
    /// - Transmitting fingerprints over the network
    ///
    /// # Example
    ///
    /// ```
    /// use ah_hang_diag::stack::{StackFrame, StackFingerprint};
    ///
    /// let frames = vec![StackFrame::from_address(0x1000)];
    /// let fp = StackFingerprint::from_frames(&frames);
    ///
    /// // Store the raw value
    /// let stored: u64 = fp.as_u64();
    ///
    /// // Later, reconstruct the fingerprint
    /// let restored = StackFingerprint::from_raw(stored);
    /// assert!(fp.matches(&restored));
    /// ```
    pub fn as_u64(&self) -> u64 {
        self.0
    }

    /// Creates a zero fingerprint, representing an empty or unknown stack.
    ///
    /// This is useful as a sentinel value when no stack information is available.
    ///
    /// # Note
    ///
    /// The zero fingerprint should not be confused with the fingerprint of an
    /// empty frame slice, which is computed differently using the hasher.
    pub fn zero() -> Self {
        Self(0)
    }

    /// Returns `true` if this is a zero fingerprint.
    pub fn is_zero(&self) -> bool {
        self.0 == 0
    }
}

impl Default for StackFingerprint {
    fn default() -> Self {
        Self::zero()
    }
}

impl std::fmt::Display for StackFingerprint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "fp:{:016x}", self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_fingerprint_identical() {
        // Same frames should produce the same fingerprint
        let frames = vec![
            StackFrame::from_address(0x1000),
            StackFrame::from_address(0x2000),
            StackFrame::from_address(0x3000),
        ];

        let fp1 = StackFingerprint::from_frames(&frames);
        let fp2 = StackFingerprint::from_frames(&frames);

        assert!(fp1.matches(&fp2));
        assert_eq!(fp1, fp2);
        assert_eq!(fp1.as_u64(), fp2.as_u64());
    }

    #[test]
    fn test_fingerprint_different() {
        // Different frames should produce different fingerprints
        let frames1 = vec![
            StackFrame::from_address(0x1000),
            StackFrame::from_address(0x2000),
        ];

        let frames2 = vec![
            StackFrame::from_address(0x1000),
            StackFrame::from_address(0x3000), // Different address
        ];

        let fp1 = StackFingerprint::from_frames(&frames1);
        let fp2 = StackFingerprint::from_frames(&frames2);

        assert!(!fp1.matches(&fp2));
        assert_ne!(fp1, fp2);
    }

    #[test]
    fn test_fingerprint_order_matters() {
        // Same addresses in different order should produce different fingerprints
        let frames1 = vec![
            StackFrame::from_address(0x1000),
            StackFrame::from_address(0x2000),
        ];

        let frames2 = vec![
            StackFrame::from_address(0x2000),
            StackFrame::from_address(0x1000),
        ];

        let fp1 = StackFingerprint::from_frames(&frames1);
        let fp2 = StackFingerprint::from_frames(&frames2);

        assert!(!fp1.matches(&fp2));
    }

    #[test]
    fn test_fingerprint_length_matters() {
        // Different length stacks with overlapping prefix should differ
        let frames1 = vec![StackFrame::from_address(0x1000)];

        let frames2 = vec![
            StackFrame::from_address(0x1000),
            StackFrame::from_address(0x2000),
        ];

        let fp1 = StackFingerprint::from_frames(&frames1);
        let fp2 = StackFingerprint::from_frames(&frames2);

        assert!(!fp1.matches(&fp2));
    }

    #[test]
    fn test_fingerprint_ignores_symbols() {
        // Same addresses with different symbols should produce the same fingerprint
        let frames1 = vec![StackFrame::with_symbol(0x1000, "foo")];
        let frames2 = vec![StackFrame::with_symbol(0x1000, "bar")];

        let fp1 = StackFingerprint::from_frames(&frames1);
        let fp2 = StackFingerprint::from_frames(&frames2);

        assert!(fp1.matches(&fp2));
    }

    #[test]
    fn test_empty_frames() {
        let empty: Vec<StackFrame> = vec![];
        let fp = StackFingerprint::from_frames(&empty);

        // Empty frames should produce a consistent fingerprint
        let fp2 = StackFingerprint::from_frames(&empty);
        assert!(fp.matches(&fp2));
    }

    #[test]
    fn test_from_raw() {
        let raw_value = 0xDEADBEEFCAFEBABE;
        let fp = StackFingerprint::from_raw(raw_value);

        assert_eq!(fp.as_u64(), raw_value);
    }

    #[test]
    fn test_zero_fingerprint() {
        let zero = StackFingerprint::zero();
        assert!(zero.is_zero());
        assert_eq!(zero.as_u64(), 0);

        let non_zero = StackFingerprint::from_frames(&[StackFrame::from_address(0x1000)]);
        assert!(!non_zero.is_zero());
    }

    #[test]
    fn test_display() {
        let fp = StackFingerprint::from_raw(0x123456789ABCDEF0);
        let display = format!("{}", fp);
        assert_eq!(display, "fp:123456789abcdef0");
    }

    #[test]
    fn test_default() {
        let default_fp = StackFingerprint::default();
        assert!(default_fp.is_zero());
    }

    #[test]
    fn test_hash_trait() {
        use std::collections::HashSet;

        let fp1 = StackFingerprint::from_raw(0x1234);
        let fp2 = StackFingerprint::from_raw(0x1234);
        let fp3 = StackFingerprint::from_raw(0x5678);

        let mut set = HashSet::new();
        set.insert(fp1);
        set.insert(fp2); // Should not add duplicate
        set.insert(fp3);

        assert_eq!(set.len(), 2);
    }

    #[test]
    fn test_serialization() {
        let fp = StackFingerprint::from_raw(0xCAFEBABE);

        let json = serde_json::to_string(&fp);
        assert!(json.is_ok());

        if let Ok(json_str) = json {
            let restored: Result<StackFingerprint, _> = serde_json::from_str(&json_str);
            assert!(restored.is_ok());
            if let Ok(restored_fp) = restored {
                assert!(fp.matches(&restored_fp));
            }
        }
    }
}
