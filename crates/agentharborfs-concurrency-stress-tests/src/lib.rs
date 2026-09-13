// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AgentHarborFS Concurrency Stress Test Suite
//!
//! This crate provides property-based stress tests to verify that the AgentHarborFS daemon
//! correctly handles concurrent access from multiple processes and threads, as required
//! by the core AgentHarborFS specification.
//!
//! # Test Categories
//!
//! 1. **Intra-Branch Concurrency**: Multiple processes operating on the same branch
//! 2. **Inter-Branch Isolation**: Changes in one branch never visible in another branch
//! 3. **Stress and Chaos Testing**: Random operations under high concurrency
//!
//! # Architecture
//!
//! The test harness spawns multiple worker processes that execute randomized file
//! system operations against the AgentHarborFS daemon. Results are collected and verified
//! against expected properties (write visibility, read-your-writes, atomic operations,
//! branch isolation, etc.).
//!
//! # Modules
//!
//! - [`worker`]: Worker thread/process module for executing filesystem operations
//! - [`harness`]: Test harness for orchestrating concurrent stress tests
//! - [`daemon_harness`]: Daemon lifecycle management for automatic daemon launching
//! - [`verification`]: Property verification functions for stress tests
//! - [`isolation`]: Branch isolation testing module for inter-branch tests
//! - [`generators`]: Proptest arbitrary generators for property-based testing
//! - [`proptest_tests`]: Property-based test implementations using proptest

pub mod daemon_harness;
pub mod generators;
pub mod harness;
pub mod isolation;
pub mod proptest_tests;
pub mod verification;
pub mod worker;

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::PathBuf;
use std::time::Duration;

// Re-export key types from submodules for convenience
pub use daemon_harness::{
    DaemonHarness, DaemonHarnessConfig, DaemonMode, DaemonSetupResult,
    check_daemon_binaries_available,
};
pub use generators::{
    arb_file_content, arb_file_size, arb_filename, arb_fs_operation, arb_operation_sequence,
    arb_path, arb_quick_stress_test_config, arb_stress_test_config,
};
pub use harness::{MultiBranchHarness, StressTestHarness};
pub use isolation::{
    BranchIsolationTest, IsolationTestConfig,
    verify_branch_isolation as verify_branch_isolation_fn, verify_independent_progress,
    verify_no_cross_branch_leaks,
};
pub use verification::{
    verify_all, verify_branch_isolation, verify_checksums, verify_cross_branch_independence,
    verify_directory_consistency, verify_no_lost_updates, verify_write_visibility,
};
pub use worker::{Worker, WorkerConfig};

/// File system operations that can be performed during stress testing.
///
/// These operations represent the core POSIX filesystem operations that AgentHarborFS
/// must support concurrently across multiple processes and threads.
#[derive(Debug, Clone)]
pub enum FsOperation {
    /// Create a new file with specified size
    CreateFile { path: PathBuf, size: usize },

    /// Write data to a file at a specific offset
    WriteFile {
        path: PathBuf,
        offset: u64,
        data: Vec<u8>,
    },

    /// Read data from a file at a specific offset
    ReadFile {
        path: PathBuf,
        offset: u64,
        len: usize,
    },

    /// Delete a file
    DeleteFile { path: PathBuf },

    /// Rename a file or directory
    Rename { from: PathBuf, to: PathBuf },

    /// Create a directory
    Mkdir { path: PathBuf },

    /// Remove a directory (must be empty)
    Rmdir { path: PathBuf },

    /// List directory contents
    Readdir { path: PathBuf },

    /// Get file metadata
    Stat { path: PathBuf },

    /// Change file permissions
    Chmod { path: PathBuf, mode: u32 },

    /// Truncate a file to a specific size
    Truncate { path: PathBuf, size: u64 },

    /// Create a symbolic link
    Symlink { target: PathBuf, link: PathBuf },

    /// Create a hard link
    Hardlink { target: PathBuf, link: PathBuf },
}

/// Configuration parameters for a stress test run.
///
/// These parameters control the intensity and nature of the stress test,
/// allowing for different test modes (quick smoke test, standard test,
/// extended stress test, chaos test).
#[derive(Debug, Clone)]
pub struct StressTestConfig {
    /// Number of concurrent worker processes
    ///
    /// Range: 2-32 workers
    /// - Quick smoke test: 4 workers
    /// - Standard test: 8 workers
    /// - Extended stress: 32 workers
    pub num_workers: usize,

    /// Number of active branches
    ///
    /// Range: 1-8 branches
    /// - Intra-branch tests: 1 branch (all workers on same branch)
    /// - Inter-branch tests: 2+ branches (test isolation)
    pub num_branches: usize,

    /// Number of operations per worker
    ///
    /// Range: 100-10000 operations
    /// - Quick smoke test: 100 ops
    /// - Standard test: 1000 ops
    /// - Extended stress: 10000 ops
    pub ops_per_worker: usize,

    /// Random file size range in bytes
    ///
    /// Range: 0 to 10MB
    /// Files will be created with random sizes within this range
    pub file_size_range: Range<usize>,

    /// Random delay range between operations in milliseconds
    ///
    /// Range: 0 to 10ms
    /// Adds realistic timing variations to stress test
    pub op_delay_range: Range<u64>,
}

impl Default for StressTestConfig {
    /// Default configuration for quick smoke tests
    fn default() -> Self {
        Self {
            num_workers: 4,
            num_branches: 1,
            ops_per_worker: 100,
            file_size_range: 0..1024, // 0-1KB
            op_delay_range: 0..1,     // 0-1ms
        }
    }
}

impl StressTestConfig {
    /// Configuration for standard testing
    pub fn standard() -> Self {
        Self {
            num_workers: 8,
            num_branches: 2,
            ops_per_worker: 1000,
            file_size_range: 0..10240, // 0-10KB
            op_delay_range: 0..5,      // 0-5ms
        }
    }

    /// Configuration for extended stress testing
    pub fn extended() -> Self {
        Self {
            num_workers: 32,
            num_branches: 4,
            ops_per_worker: 10000,
            file_size_range: 0..1048576, // 0-1MB
            op_delay_range: 0..10,       // 0-10ms
        }
    }

    /// Configuration for chaos testing with random parameters
    pub fn chaos() -> Self {
        use rand::Rng;
        let mut rng = rand::thread_rng();

        Self {
            num_workers: rng.gen_range(8..=32),
            num_branches: rng.gen_range(2..=8),
            ops_per_worker: rng.gen_range(1000..=10000),
            file_size_range: 0..rng.gen_range(1024..=10485760), // 1KB-10MB
            op_delay_range: 0..rng.gen_range(1..=10),
        }
    }

    /// Validate configuration parameters are within acceptable ranges
    pub fn validate(&self) -> anyhow::Result<()> {
        if self.num_workers < 2 || self.num_workers > 32 {
            anyhow::bail!("num_workers must be between 2 and 32");
        }
        if self.num_branches < 1 || self.num_branches > 8 {
            anyhow::bail!("num_branches must be between 1 and 8");
        }
        if self.ops_per_worker < 1 || self.ops_per_worker > 10000 {
            anyhow::bail!("ops_per_worker must be between 1 and 10000");
        }
        if self.file_size_range.start >= self.file_size_range.end {
            anyhow::bail!("file_size_range must be a valid range");
        }
        if self.file_size_range.end > 10 * 1024 * 1024 {
            anyhow::bail!("file_size_range.end must not exceed 10MB");
        }
        if self.op_delay_range.start >= self.op_delay_range.end {
            anyhow::bail!("op_delay_range must be a valid range");
        }
        if self.op_delay_range.end > 10 {
            anyhow::bail!("op_delay_range.end must not exceed 10ms");
        }
        Ok(())
    }
}

/// Results collected from a stress test run.
///
/// This structure aggregates results from all workers for verification
/// and analysis.
#[derive(Debug, Default)]
pub struct StressTestResult {
    /// Total number of operations executed successfully
    pub successful_ops: usize,

    /// Total number of operations that failed
    pub failed_ops: usize,

    /// Total duration of the test
    pub duration: Duration,

    /// Per-worker operation counts
    pub worker_ops: Vec<WorkerResult>,

    /// Detected errors and their counts
    pub errors: HashMap<String, usize>,

    /// Whether any deadlocks were detected
    pub deadlock_detected: bool,

    /// Whether any data corruption was detected
    pub corruption_detected: bool,
}

impl StressTestResult {
    /// Create a new empty result
    pub fn new() -> Self {
        Self::default()
    }

    /// Add a worker result to the aggregated results
    pub fn add_worker_result(&mut self, worker: WorkerResult) {
        self.successful_ops += worker.successful_ops;
        self.failed_ops += worker.failed_ops;
        self.worker_ops.push(worker);
    }

    /// Record an error occurrence
    pub fn record_error(&mut self, error: String) {
        *self.errors.entry(error).or_insert(0) += 1;
    }

    /// Calculate throughput in operations per second
    pub fn throughput(&self) -> f64 {
        let total_ops = (self.successful_ops + self.failed_ops) as f64;
        let secs = self.duration.as_secs_f64();
        if secs > 0.0 { total_ops / secs } else { 0.0 }
    }

    /// Check if test passed all verification criteria
    pub fn is_success(&self) -> bool {
        !self.deadlock_detected && !self.corruption_detected && self.failed_ops == 0
    }
}

/// Results from a single worker process
#[derive(Debug, Clone)]
pub struct WorkerResult {
    /// Worker ID
    pub worker_id: usize,

    /// Number of successful operations
    pub successful_ops: usize,

    /// Number of failed operations
    pub failed_ops: usize,

    /// Duration of worker execution
    pub duration: Duration,
}

/// Expected state model for verification.
///
/// This structure maintains a model of the expected filesystem state
/// based on the operations performed. Used for post-test verification
/// to detect data corruption, lost updates, and other consistency issues.
#[derive(Debug, Default)]
pub struct ExpectedState {
    /// Expected state for each branch
    pub branches: HashMap<String, BranchState>,
}

impl ExpectedState {
    /// Create a new empty expected state
    pub fn new() -> Self {
        Self::default()
    }

    /// Get or create a branch state
    pub fn get_or_create_branch(&mut self, branch_id: String) -> &mut BranchState {
        self.branches.entry(branch_id).or_default()
    }

    /// Verify that the actual daemon state matches expected state
    ///
    /// This is the main verification entry point that checks:
    /// - All expected files exist with correct content
    /// - No unexpected files exist
    /// - File metadata matches expectations
    /// - Branch isolation is maintained
    pub fn verify(&self) -> anyhow::Result<()> {
        // TODO: Implement verification logic in later milestones
        Ok(())
    }
}

/// State of a single branch in the expected state model
#[derive(Debug, Default)]
pub struct BranchState {
    /// Expected files and their state
    pub files: HashMap<PathBuf, FileState>,

    /// Expected directories
    pub directories: HashSet<PathBuf>,
}

impl BranchState {
    /// Create a new empty branch state
    pub fn new() -> Self {
        Self::default()
    }

    /// Record that a file was created/modified
    pub fn set_file(&mut self, path: PathBuf, state: FileState) {
        self.files.insert(path, state);
    }

    /// Record that a file was deleted
    pub fn delete_file(&mut self, path: &PathBuf) {
        self.files.remove(path);
    }

    /// Record that a directory was created
    pub fn create_directory(&mut self, path: PathBuf) {
        self.directories.insert(path);
    }

    /// Record that a directory was removed
    pub fn remove_directory(&mut self, path: &PathBuf) {
        self.directories.remove(path);
    }

    /// Check if a file exists in expected state
    pub fn has_file(&self, path: &PathBuf) -> bool {
        self.files.contains_key(path)
    }

    /// Check if a directory exists in expected state
    pub fn has_directory(&self, path: &PathBuf) -> bool {
        self.directories.contains(path)
    }
}

/// State of a single file in the expected state model
#[derive(Debug, Clone)]
pub struct FileState {
    /// Content hash (using BLAKE3)
    pub content_hash: [u8; 32],

    /// File size in bytes
    pub size: u64,

    /// File permissions mode
    pub mode: u32,
}

impl FileState {
    /// Create a new file state
    pub fn new(content_hash: [u8; 32], size: u64, mode: u32) -> Self {
        Self {
            content_hash,
            size,
            mode,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verifies that StressTestConfig default values are correct.
    #[test]
    fn test_config_default() {
        let config = StressTestConfig::default();
        assert_eq!(config.num_workers, 4);
        assert_eq!(config.num_branches, 1);
        assert_eq!(config.ops_per_worker, 100);
    }

    /// Verifies that StressTestConfig validation rejects invalid parameters.
    #[test]
    fn test_config_validation() {
        let mut config = StressTestConfig::default();
        assert!(config.validate().is_ok());

        // Test invalid num_workers
        config.num_workers = 1;
        assert!(config.validate().is_err());
        config.num_workers = 4;

        // Test invalid num_branches
        config.num_branches = 0;
        assert!(config.validate().is_err());
        config.num_branches = 1;

        // Test invalid ops_per_worker
        config.ops_per_worker = 0;
        assert!(config.validate().is_err());
        config.ops_per_worker = 100;

        // Should be valid again
        assert!(config.validate().is_ok());
    }

    /// Verifies that StressTestResult calculates throughput correctly.
    #[test]
    fn test_stress_test_result_throughput() {
        let mut result = StressTestResult::new();
        result.successful_ops = 100;
        result.failed_ops = 0;
        result.duration = Duration::from_secs(10);

        let throughput = result.throughput();
        assert!((throughput - 10.0).abs() < 0.001);
    }

    /// Verifies that ExpectedState tracks file and directory operations correctly.
    #[test]
    fn test_expected_state_operations() {
        let mut state = ExpectedState::new();
        let branch = state.get_or_create_branch("test_branch".to_string());

        // Test file operations
        let path = PathBuf::from("/test/file.txt");
        let file_state = FileState::new([0; 32], 1024, 0o644);
        branch.set_file(path.clone(), file_state);
        assert!(branch.has_file(&path));

        branch.delete_file(&path);
        assert!(!branch.has_file(&path));

        // Test directory operations
        let dir_path = PathBuf::from("/test/dir");
        branch.create_directory(dir_path.clone());
        assert!(branch.has_directory(&dir_path));

        branch.remove_directory(&dir_path);
        assert!(!branch.has_directory(&dir_path));
    }
}
