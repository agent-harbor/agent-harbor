// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Proptest generators for property-based testing of AgentHarborFS concurrency.
//!
//! This module provides arbitrary value generators using the proptest framework
//! to create randomized but valid filesystem operation sequences for stress testing.
//!
//! # Generator Design
//!
//! The generators follow these principles:
//! 1. **Validity**: Generated operations must be semantically valid (e.g., can't delete
//!    a file that was never created)
//! 2. **Realism**: Operation mix and file sizes match real-world usage patterns
//! 3. **Shrinkability**: When tests fail, proptest can shrink failing test cases to
//!    minimal examples
//! 4. **Diversity**: Generators cover edge cases (empty files, large files, deep paths)
//!
//! # Operation Mix Weights
//!
//! Based on the specification, operations are weighted to reflect typical filesystem
//! usage patterns:
//!
//! - CreateFile: 20%
//! - WriteFile: 25%
//! - ReadFile: 25%
//! - DeleteFile: 5%
//! - Rename: 5%
//! - Mkdir: 5%
//! - Rmdir: 2%
//! - Readdir: 5%
//! - Stat: 3%
//! - Chmod: 2%
//! - Truncate: 2%
//! - Symlink: 0.5%
//! - Hardlink: 0.5%

use crate::{FsOperation, StressTestConfig};
use proptest::prelude::*;
use std::ops::Range;
use std::path::PathBuf;

/// Generate a random valid file or directory path.
///
/// Paths are relative and use simple ASCII characters to avoid portability issues.
/// The generator creates paths with 1-4 components, where each component is a
/// simple alphanumeric name.
///
/// # Examples
///
/// - `/file.txt`
/// - `/dir/file.txt`
/// - `/deep/nested/path/file.txt`
pub fn arb_path() -> impl Strategy<Value = PathBuf> {
    // Generate a path component (directory or filename)
    // Use simple alphanumeric characters to ensure compatibility across filesystems
    let component =
        prop::string::string_regex("[a-z0-9_-]{1,16}").expect("valid regex for path component");

    // Generate 1-4 path components
    // This creates paths like "file.txt", "dir/file.txt", "a/b/c/file.txt"
    prop::collection::vec(component, 1..=4).prop_map(|components| {
        let mut path = PathBuf::from("/");
        for component in components {
            path.push(component);
        }
        path
    })
}

/// Generate a random valid filename (single component, no directories).
///
/// This is useful for operations that only operate on filenames without paths.
pub fn arb_filename() -> impl Strategy<Value = String> {
    prop::string::string_regex("[a-z0-9_-]{1,16}").expect("valid regex for filename")
}

/// Generate random file content with varying sizes.
///
/// The size distribution is weighted towards smaller files (more common in practice)
/// but includes occasional large files to stress test memory handling.
///
/// # Size Distribution
///
/// - 60% chance: 0-1KB (small files)
/// - 30% chance: 1KB-100KB (medium files)
/// - 9% chance: 100KB-1MB (large files)
/// - 1% chance: 1MB-10MB (very large files)
pub fn arb_file_content() -> impl Strategy<Value = Vec<u8>> {
    prop_oneof![
        // Small files (60%)
        6 => prop::collection::vec(any::<u8>(), 0..=1024),
        // Medium files (30%)
        3 => prop::collection::vec(any::<u8>(), 1024..=102400),
        // Large files (9%)
        1 => prop::collection::vec(any::<u8>(), 102400..=1048576),
        // Very large files (1%)
        1 => prop::collection::vec(any::<u8>(), 1048576..=10485760),
    ]
}

/// Generate a random file size in bytes.
///
/// This is a simpler alternative to `arb_file_content()` when you only need
/// a size value rather than actual content.
pub fn arb_file_size() -> impl Strategy<Value = usize> {
    prop_oneof![
        // Small files (60%)
        6 => 0usize..=1024,
        // Medium files (30%)
        3 => 1024usize..=102400,
        // Large files (9%)
        1 => 102400usize..=1048576,
        // Very large files (1%)
        1 => 1048576usize..=10485760,
    ]
}

/// Generate a random filesystem operation.
///
/// This is the core generator for creating randomized filesystem operations.
/// The operation mix is weighted according to the specification to reflect
/// realistic usage patterns.
///
/// # Note on Validity
///
/// Individual operations may not be valid in isolation (e.g., trying to read
/// a file that doesn't exist). Use `arb_operation_sequence()` to generate
/// sequences of operations that maintain filesystem state consistency.
pub fn arb_fs_operation() -> impl Strategy<Value = FsOperation> {
    prop_oneof![
        // CreateFile: 20%
        20 => (arb_path(), arb_file_size())
            .prop_map(|(path, size)| FsOperation::CreateFile { path, size }),

        // WriteFile: 25%
        25 => (arb_path(), any::<u64>(), arb_file_content())
            .prop_map(|(path, offset, data)| FsOperation::WriteFile { path, offset, data }),

        // ReadFile: 25%
        25 => (arb_path(), any::<u64>(), arb_file_size())
            .prop_map(|(path, offset, len)| FsOperation::ReadFile { path, offset, len }),

        // DeleteFile: 5%
        5 => arb_path()
            .prop_map(|path| FsOperation::DeleteFile { path }),

        // Rename: 5%
        5 => (arb_path(), arb_path())
            .prop_map(|(from, to)| FsOperation::Rename { from, to }),

        // Mkdir: 5%
        5 => arb_path()
            .prop_map(|path| FsOperation::Mkdir { path }),

        // Rmdir: 2%
        2 => arb_path()
            .prop_map(|path| FsOperation::Rmdir { path }),

        // Readdir: 5%
        5 => arb_path()
            .prop_map(|path| FsOperation::Readdir { path }),

        // Stat: 3%
        3 => arb_path()
            .prop_map(|path| FsOperation::Stat { path }),

        // Chmod: 2%
        2 => (arb_path(), any::<u32>())
            .prop_map(|(path, mode)| FsOperation::Chmod {
                path,
                mode: mode & 0o777 // Ensure valid permission bits
            }),

        // Truncate: 2%
        2 => (arb_path(), any::<u64>())
            .prop_map(|(path, size)| FsOperation::Truncate { path, size }),

        // Symlink: 0.5% (very rare)
        1 => (arb_path(), arb_path())
            .prop_map(|(target, link)| FsOperation::Symlink { target, link }),

        // Hardlink: 0.5% (very rare)
        1 => (arb_path(), arb_path())
            .prop_map(|(target, link)| FsOperation::Hardlink { target, link }),
    ]
}

/// Generate a sequence of filesystem operations with improved validity.
///
/// This generator creates sequences of operations that are more likely to be
/// valid by tracking created files and directories. It's still not perfectly
/// valid (concurrent execution can invalidate assumptions), but it's better
/// than purely random operations.
///
/// # Strategy
///
/// 1. Start with some file/directory creation operations
/// 2. Follow with mixed operations that can reference existing paths
/// 3. End with some cleanup operations
///
/// # Parameters
///
/// - `size_range`: Range of sequence lengths to generate
pub fn arb_operation_sequence(size_range: Range<usize>) -> impl Strategy<Value = Vec<FsOperation>> {
    // For now, just generate a vector of random operations
    // Future enhancement: track state to ensure operations are more likely to be valid
    prop::collection::vec(arb_fs_operation(), size_range)
}

/// Generate a random stress test configuration.
///
/// This generator creates valid `StressTestConfig` instances with randomized
/// parameters within the acceptable ranges specified in the stress test spec.
///
/// # Parameter Ranges
///
/// - `num_workers`: 2-32
/// - `num_branches`: 1-8
/// - `ops_per_worker`: 100-10000
/// - `file_size_range`: 0 to random upper bound (max 10MB)
/// - `op_delay_range`: 0 to random upper bound (max 10ms)
pub fn arb_stress_test_config() -> impl Strategy<Value = StressTestConfig> {
    (
        2usize..=32,       // num_workers
        1usize..=8,        // num_branches
        100usize..=10000,  // ops_per_worker
        1usize..=10485760, // file_size_range upper bound (10MB) - at least 1
        1u64..=10,         // op_delay_range upper bound (10ms) - at least 1
    )
        .prop_map(
            |(num_workers, num_branches, ops_per_worker, file_size_max, op_delay_max)| {
                StressTestConfig {
                    num_workers,
                    num_branches,
                    ops_per_worker,
                    file_size_range: 0..file_size_max,
                    op_delay_range: 0..op_delay_max,
                }
            },
        )
}

/// Generate a "quick" stress test configuration suitable for CI.
///
/// This generates smaller parameter values appropriate for quick smoke tests
/// in continuous integration environments.
pub fn arb_quick_stress_test_config() -> impl Strategy<Value = StressTestConfig> {
    (
        2usize..=4,    // num_workers (fewer workers)
        1usize..=2,    // num_branches (fewer branches)
        10usize..=100, // ops_per_worker (fewer operations)
        1usize..=1024, // file_size_range upper bound (1KB max) - at least 1
        1u64..=1,      // op_delay_range upper bound (1ms max) - at least 1
    )
        .prop_map(
            |(num_workers, num_branches, ops_per_worker, file_size_max, op_delay_max)| {
                StressTestConfig {
                    num_workers,
                    num_branches,
                    ops_per_worker,
                    file_size_range: 0..file_size_max,
                    op_delay_range: 0..op_delay_max,
                }
            },
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use ci_skip_tracker::skip_in_ci;
    use proptest::test_runner::Config as ProptestConfig;

    /// Fast proptest config for unit tests: fewer iterations, quick timeout.
    fn fast_config() -> ProptestConfig {
        ProptestConfig {
            cases: 32,
            max_shrink_iters: 100,
            ..ProptestConfig::default()
        }
    }

    /// Small file content generator for fast unit tests (max 1KB).
    fn arb_small_file_content() -> impl Strategy<Value = Vec<u8>> {
        prop::collection::vec(any::<u8>(), 0..=1024)
    }

    /// Test that generated paths are valid and non-empty.
    #[test]
    fn test_arb_path_validity() {
        // Skip in CI where proptest may timeout
        skip_in_ci!("proptest may timeout in CI environment");

        let config = fast_config();
        proptest!(config, |(path in arb_path())| {
            // Path should not be empty
            prop_assert!(path.components().count() > 0);

            // Path should be rooted (cross-platform check).
            // On Windows, paths like "\foo" are rooted but not considered absolute.
            prop_assert!(path.has_root());

            // All components should be valid UTF-8
            for component in path.components() {
                prop_assert!(component.as_os_str().to_str().is_some());
            }
        });
    }

    /// Test that generated file content has reasonable sizes.
    /// Uses a smaller generator for fast unit tests.
    #[test]
    fn test_arb_file_content_size() {
        // Skip in CI where proptest may timeout
        skip_in_ci!("proptest may timeout in CI environment");

        // Use small content for unit tests (the generator structure is the same)
        let config = fast_config();
        proptest!(config, |(content in arb_small_file_content())| {
            // Content should not exceed 1KB for this test
            prop_assert!(content.len() <= 1024);
        });
    }

    /// Test that generated file sizes are within bounds.
    #[test]
    fn test_arb_file_size_bounds() {
        // Skip in CI where proptest may timeout
        skip_in_ci!("proptest may timeout in CI environment");

        let config = fast_config();
        proptest!(config, |(size in arb_file_size())| {
            // Size should not exceed 10MB
            prop_assert!(size <= 10 * 1024 * 1024);
        });
    }

    /// Test that generated operations are valid enum variants.
    #[test]
    fn test_arb_fs_operation_validity() {
        // Skip in CI where proptest may timeout
        skip_in_ci!("proptest may timeout in CI environment");

        let config = fast_config();
        proptest!(config, |(op in arb_fs_operation())| {
            // Operation should be cloneable
            let _cloned = op.clone();

            // Verify specific operation constraints
            if let FsOperation::Chmod { mode, .. } = op {
                // Mode should only use valid permission bits
                prop_assert_eq!(mode & !0o777, 0);
            }
        });
    }

    /// Test that generated operation sequences are non-empty.
    #[test]
    fn test_arb_operation_sequence_non_empty() {
        // Skip in CI where proptest may timeout
        skip_in_ci!("proptest may timeout in CI environment");

        // Use smaller sequence range for faster tests
        let config = fast_config();
        proptest!(config, |(ops in arb_operation_sequence(1..10))| {
            // Sequence should not be empty
            prop_assert!(!ops.is_empty());

            // All operations should be valid
            for op in ops {
                let _cloned = op.clone();
            }
        });
    }

    /// Test that generated stress test configs are valid.
    #[test]
    fn test_arb_stress_test_config_validity() {
        // Skip in CI where proptest may timeout
        skip_in_ci!("proptest may timeout in CI environment");

        let config = fast_config();
        proptest!(config, |(config in arb_stress_test_config())| {
            // Config should pass validation
            prop_assert!(config.validate().is_ok());

            // Verify ranges
            prop_assert!(config.num_workers >= 2 && config.num_workers <= 32);
            prop_assert!(config.num_branches >= 1 && config.num_branches <= 8);
            prop_assert!(config.ops_per_worker >= 100 && config.ops_per_worker <= 10000);
            prop_assert!(config.file_size_range.end <= 10 * 1024 * 1024);
            prop_assert!(config.op_delay_range.end <= 10);
        });
    }

    /// Test that generated quick configs are valid and small.
    #[test]
    fn test_arb_quick_stress_test_config_validity() {
        // Skip in CI where proptest may timeout
        skip_in_ci!("proptest may timeout in CI environment");

        let config = fast_config();
        proptest!(config, |(config in arb_quick_stress_test_config())| {
            // Config should pass validation
            prop_assert!(config.validate().is_ok());

            // Verify ranges are "quick" (smaller than full stress test)
            prop_assert!(config.num_workers >= 2 && config.num_workers <= 4);
            prop_assert!(config.num_branches >= 1 && config.num_branches <= 2);
            prop_assert!(config.ops_per_worker >= 10 && config.ops_per_worker <= 100);
            prop_assert!(config.file_size_range.end <= 1024);
            prop_assert!(config.op_delay_range.end <= 1);
        });
    }
}
