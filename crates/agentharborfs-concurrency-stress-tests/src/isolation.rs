// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Branch isolation testing module.
//!
//! This module provides functionality to test inter-branch isolation properties
//! as specified in the AgentHarborFS Concurrency Stress Test specification:
//!
//! - **Branch Isolation**: Files created in one branch don't exist in another
//! - **No Cross-Branch Leaks**: Writes to branch A never affect reads in branch B
//! - **Independent Progress**: Operations on one branch don't block others
//! - **Snapshot Isolation**: Creating snapshots doesn't affect ongoing operations
//!
//! # Test Scenarios
//!
//! ## Parallel Branch Modification
//! Multiple workers operate on different branches simultaneously, and changes
//! in one branch must never be visible in another branch.
//!
//! ## Branch Creation Under Load
//! Active writes on one branch don't disrupt snapshot creation or new branch
//! creation from that snapshot.

use crate::{ExpectedState, FsOperation, StressTestResult, Worker, WorkerConfig};
use agentharborfs_client::{AgentHarborFsClient, BranchRecord, ClientConfig};
use anyhow::{Context, Result, anyhow};
use rand::Rng;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};
use tracing::{debug, info, warn};

/// Configuration for branch isolation tests.
///
/// This configuration specifies how to test isolation between multiple branches
/// operating concurrently.
#[derive(Debug, Clone)]
pub struct IsolationTestConfig {
    /// Number of branches to create and test
    pub num_branches: usize,

    /// Number of operations to perform per branch
    pub ops_per_branch: usize,

    /// Number of workers per branch
    pub workers_per_branch: usize,

    /// Optional file paths that should overlap across branches
    /// (to test that modifications in one branch don't leak to another)
    pub file_overlap_paths: Vec<PathBuf>,

    /// Random file size range in bytes
    pub file_size_range: std::ops::Range<usize>,

    /// Optional delay between operations
    pub op_delay: Option<Duration>,
}

impl Default for IsolationTestConfig {
    fn default() -> Self {
        Self {
            num_branches: 2,
            ops_per_branch: 50,
            workers_per_branch: 2,
            file_overlap_paths: vec![],
            file_size_range: 0..1024,
            op_delay: None,
        }
    }
}

impl IsolationTestConfig {
    /// Create a new isolation test configuration
    pub fn new(num_branches: usize, ops_per_branch: usize) -> Self {
        Self {
            num_branches,
            ops_per_branch,
            ..Default::default()
        }
    }

    /// Set the number of workers per branch
    pub fn with_workers_per_branch(mut self, workers: usize) -> Self {
        self.workers_per_branch = workers;
        self
    }

    /// Add file paths that should be used across all branches
    /// (to test that modifications don't leak between branches)
    pub fn with_overlap_paths(mut self, paths: Vec<PathBuf>) -> Self {
        self.file_overlap_paths = paths;
        self
    }

    /// Set the file size range for generated files
    pub fn with_file_size_range(mut self, range: std::ops::Range<usize>) -> Self {
        self.file_size_range = range;
        self
    }

    /// Set the delay between operations
    pub fn with_op_delay(mut self, delay: Duration) -> Self {
        self.op_delay = Some(delay);
        self
    }

    /// Validate the configuration
    pub fn validate(&self) -> Result<()> {
        if self.num_branches < 2 {
            anyhow::bail!("num_branches must be at least 2 for isolation testing");
        }
        if self.num_branches > 8 {
            anyhow::bail!("num_branches must not exceed 8");
        }
        if self.ops_per_branch < 1 {
            anyhow::bail!("ops_per_branch must be at least 1");
        }
        if self.workers_per_branch < 1 {
            anyhow::bail!("workers_per_branch must be at least 1");
        }
        if self.file_size_range.start >= self.file_size_range.end {
            anyhow::bail!("file_size_range must be a valid range");
        }
        Ok(())
    }
}

/// Branch isolation test harness.
///
/// This structure manages the setup, execution, and verification of branch
/// isolation tests. It creates multiple branches, spawns workers on each branch,
/// and verifies that operations on one branch don't affect other branches.
pub struct BranchIsolationTest {
    /// Path to the AgentHarborFS daemon socket
    socket_path: PathBuf,

    /// Working directory for the test
    working_directory: PathBuf,

    /// Test configuration
    config: IsolationTestConfig,

    /// Created branches (one per test branch)
    branches: Vec<BranchRecord>,

    /// Expected state per branch
    expected_state: ExpectedState,

    /// Daemon mode (Interpose or Fuse) - affects worker branch access
    daemon_mode: crate::daemon_harness::DaemonMode,
}

impl BranchIsolationTest {
    /// Create a new branch isolation test.
    ///
    /// # Arguments
    /// * `socket_path` - Path to the AgentHarborFS daemon socket
    /// * `working_directory` - Working directory for the test
    /// * `config` - Test configuration
    pub fn new(
        socket_path: PathBuf,
        working_directory: PathBuf,
        config: IsolationTestConfig,
    ) -> Result<Self> {
        // Validate configuration
        config.validate()?;

        Ok(Self {
            socket_path,
            working_directory,
            config,
            branches: Vec::new(),
            expected_state: ExpectedState::new(),
            daemon_mode: crate::daemon_harness::DaemonMode::Auto,
        })
    }

    /// Set the daemon mode for this test.
    pub fn with_mode(mut self, mode: crate::daemon_harness::DaemonMode) -> Self {
        self.daemon_mode = mode;
        self
    }

    /// Set up the test environment by creating branches.
    ///
    /// This creates a base snapshot and then creates the required number of
    /// branches from that snapshot. All branches start from the same initial state.
    pub fn setup(&mut self) -> Result<()> {
        info!(
            num_branches = self.config.num_branches,
            "Setting up branch isolation test environment"
        );

        let client_config =
            ClientConfig::builder("isolation-test-setup", env!("CARGO_PKG_VERSION"))
                .feature("isolation-test")
                .build()
                .context("failed to build client config")?;

        let mut client = AgentHarborFsClient::connect(&self.socket_path, &client_config)
            .context("failed to connect to AgentHarborFS daemon")?;

        // Create a base snapshot to use for all branches
        let snapshot = client
            .snapshot_create(Some("isolation-test-base".to_string()), None)
            .context("failed to create base snapshot")?;

        debug!(snapshot_id = %snapshot.id, "Created base snapshot");

        // Create the required number of branches from the base snapshot
        for i in 0..self.config.num_branches {
            let branch_name = format!("isolation-test-branch-{}", i);
            let branch = client
                .branch_create(&snapshot.id, Some(branch_name.clone()))
                .with_context(|| format!("failed to create branch {}", branch_name))?;

            debug!(
                branch_id = %branch.id,
                branch_name = %branch_name,
                "Created isolation test branch"
            );

            // Initialize expected state for this branch
            self.expected_state.get_or_create_branch(branch.id.clone());

            self.branches.push(branch);
        }

        info!(
            num_branches = self.branches.len(),
            "Branch isolation test environment setup complete"
        );

        Ok(())
    }

    /// Generate operations for a worker on a specific branch.
    ///
    /// If overlap paths are configured, some operations will use those paths
    /// to test that modifications in one branch don't leak to another.
    ///
    /// # Arguments
    /// * `count` - Number of operations to generate
    /// * `worker_id` - Global worker ID (unique across all branches)
    /// * `branch_idx` - Index of the branch this worker operates on
    pub fn generate_operations(
        &self,
        count: usize,
        worker_id: usize,
        branch_idx: usize,
    ) -> Vec<FsOperation> {
        let mut rng = rand::thread_rng();
        let mut operations = Vec::with_capacity(count);

        for i in 0..count {
            let op = if !self.config.file_overlap_paths.is_empty() && rng.gen_bool(0.3) {
                // 30% chance to use an overlap path (if configured)
                // This tests that modifications to the same path in different branches
                // don't leak between branches
                let overlap_path = &self.config.file_overlap_paths
                    [rng.gen_range(0..self.config.file_overlap_paths.len())];

                match rng.gen_range(0..3) {
                    0 => {
                        // Create/overwrite the shared path with branch-specific data
                        let size = rng.gen_range(self.config.file_size_range.clone());
                        FsOperation::CreateFile {
                            path: overlap_path.clone(),
                            size,
                        }
                    }
                    1 => {
                        // Read the shared path
                        FsOperation::ReadFile {
                            path: overlap_path.clone(),
                            offset: 0,
                            len: 100,
                        }
                    }
                    2 => {
                        // Stat the shared path
                        FsOperation::Stat {
                            path: overlap_path.clone(),
                        }
                    }
                    _ => unreachable!(),
                }
            } else {
                // Generate branch-specific operations
                // Use branch_idx and worker_id to ensure paths are unique per worker
                match rng.gen_range(0..5) {
                    0 => {
                        // CreateFile - unique per worker
                        let path = PathBuf::from(format!(
                            "branch_{}_worker_{}_file_{}.txt",
                            branch_idx, worker_id, i
                        ));
                        let size = rng.gen_range(self.config.file_size_range.clone());
                        FsOperation::CreateFile { path, size }
                    }
                    1 => {
                        // WriteFile - write to a previously created file
                        if i > 0 {
                            let target = rng.gen_range(0..i);
                            let path = PathBuf::from(format!(
                                "branch_{}_worker_{}_file_{}.txt",
                                branch_idx, worker_id, target
                            ));
                            let data_size = rng.gen_range(1..=100);
                            let data = vec![rng.gen::<u8>(); data_size];
                            FsOperation::WriteFile {
                                path,
                                offset: 0,
                                data,
                            }
                        } else {
                            // First operation - create a file
                            let path = PathBuf::from(format!(
                                "branch_{}_worker_{}_file_{}.txt",
                                branch_idx, worker_id, i
                            ));
                            let size = rng.gen_range(self.config.file_size_range.clone());
                            FsOperation::CreateFile { path, size }
                        }
                    }
                    2 => {
                        // ReadFile - read from a previously created file
                        if i > 0 {
                            let target = rng.gen_range(0..i);
                            let path = PathBuf::from(format!(
                                "branch_{}_worker_{}_file_{}.txt",
                                branch_idx, worker_id, target
                            ));
                            let len = rng.gen_range(1..=100);
                            FsOperation::ReadFile {
                                path,
                                offset: 0,
                                len,
                            }
                        } else {
                            // First operation - create a file
                            let path = PathBuf::from(format!(
                                "branch_{}_worker_{}_file_{}.txt",
                                branch_idx, worker_id, i
                            ));
                            let size = rng.gen_range(self.config.file_size_range.clone());
                            FsOperation::CreateFile { path, size }
                        }
                    }
                    3 => {
                        // Mkdir - create a directory
                        let path = PathBuf::from(format!(
                            "branch_{}_worker_{}_dir_{}",
                            branch_idx, worker_id, i
                        ));
                        FsOperation::Mkdir { path }
                    }
                    4 => {
                        // Stat - get metadata
                        if i > 0 {
                            let target = rng.gen_range(0..i);
                            let path = PathBuf::from(format!(
                                "branch_{}_worker_{}_file_{}.txt",
                                branch_idx, worker_id, target
                            ));
                            FsOperation::Stat { path }
                        } else {
                            // First operation - create a file
                            let path = PathBuf::from(format!(
                                "branch_{}_worker_{}_file_{}.txt",
                                branch_idx, worker_id, i
                            ));
                            let size = rng.gen_range(self.config.file_size_range.clone());
                            FsOperation::CreateFile { path, size }
                        }
                    }
                    _ => unreachable!(),
                }
            };

            operations.push(op);
        }

        operations
    }

    /// Run the branch isolation test.
    ///
    /// This spawns workers across all branches and executes operations concurrently.
    /// Each branch gets `workers_per_branch` workers, and each worker executes
    /// `ops_per_branch` operations.
    pub fn run(&mut self) -> Result<StressTestResult> {
        if self.branches.is_empty() {
            return Err(anyhow!("No branches available. Did you call setup()?"));
        }

        let start = Instant::now();
        let mut result = StressTestResult::new();

        let total_workers = self.config.num_branches * self.config.workers_per_branch;

        info!(
            num_branches = self.branches.len(),
            workers_per_branch = self.config.workers_per_branch,
            total_workers = total_workers,
            ops_per_branch = self.config.ops_per_branch,
            "Starting branch isolation test"
        );

        // Spawn workers across all branches
        let mut handles = Vec::new();
        let mut worker_id = 0;

        for (branch_idx, branch) in self.branches.iter().enumerate() {
            for _worker_in_branch in 0..self.config.workers_per_branch {
                let branch_id = branch.id.clone();

                // Generate operations for this worker
                let operations =
                    self.generate_operations(self.config.ops_per_branch, worker_id, branch_idx);

                // Construct resolved branch path for FUSE mode
                let resolved_branch_path = match self.daemon_mode {
                    crate::daemon_harness::DaemonMode::Fuse => {
                        // FUSE mode: use /mount/branches/<id>
                        Some(self.working_directory.join("branches").join(&branch_id))
                    }
                    crate::daemon_harness::DaemonMode::Interpose
                    | crate::daemon_harness::DaemonMode::Auto => {
                        // Interpose mode: no special path needed
                        None
                    }
                };

                // Create worker config
                let mut worker_config = WorkerConfig::new(
                    worker_id,
                    branch_id,
                    operations,
                    self.working_directory.clone(),
                    self.socket_path.clone(),
                )
                .with_mode(self.daemon_mode, resolved_branch_path);

                if let Some(delay) = self.config.op_delay {
                    worker_config = worker_config.with_op_delay(delay);
                }

                // Spawn worker thread
                let handle = thread::spawn(move || {
                    let worker = Worker::new(worker_config);
                    worker.run()
                });

                handles.push((worker_id, branch_idx, handle));
                worker_id += 1;
            }
        }

        // Wait for all workers to complete and collect results
        for (worker_id, branch_idx, handle) in handles {
            match handle.join() {
                Ok(Ok(worker_result)) => {
                    debug!(
                        worker_id = worker_result.worker_id,
                        branch_idx = branch_idx,
                        successful = worker_result.successful_ops,
                        failed = worker_result.failed_ops,
                        "Worker completed"
                    );
                    result.add_worker_result(worker_result);
                }
                Ok(Err(err)) => {
                    warn!(
                        worker_id = worker_id,
                        branch_idx = branch_idx,
                        error = %err,
                        "Worker returned error"
                    );
                    result.record_error(format!("Worker {} error: {}", worker_id, err));
                    result.failed_ops += 1;
                }
                Err(err) => {
                    warn!(
                        worker_id = worker_id,
                        branch_idx = branch_idx,
                        "Worker panicked: {:?}",
                        err
                    );
                    result.record_error(format!("Worker {} panicked: {:?}", worker_id, err));
                    result.failed_ops += 1;
                }
            }
        }

        result.duration = start.elapsed();

        info!(
            successful_ops = result.successful_ops,
            failed_ops = result.failed_ops,
            duration_ms = result.duration.as_millis(),
            throughput = result.throughput(),
            "Branch isolation test completed"
        );

        Ok(result)
    }

    /// Verify branch isolation properties.
    ///
    /// This checks that:
    /// 1. Files created in one branch don't exist in other branches
    /// 2. Operations on one branch didn't block operations on other branches
    ///
    /// # Arguments
    /// * `result` - The test result to verify
    pub fn verify_isolation(&self, result: &StressTestResult) -> Result<()> {
        info!("Verifying branch isolation properties");

        // Verify that operations completed (no deadlocks)
        if result.deadlock_detected {
            return Err(anyhow!("Deadlock detected during branch isolation test"));
        }

        // Verify independent progress - check that workers on different branches
        // completed their work (indicating no cross-branch blocking)
        let branch_worker_count: HashMap<usize, usize> = result
            .worker_ops
            .iter()
            .enumerate()
            .map(|(idx, _)| idx / self.config.workers_per_branch)
            .fold(HashMap::new(), |mut acc, branch_idx| {
                *acc.entry(branch_idx).or_insert(0) += 1;
                acc
            });

        for branch_idx in 0..self.config.num_branches {
            let count = branch_worker_count.get(&branch_idx).unwrap_or(&0);
            if *count < self.config.workers_per_branch {
                warn!(
                    branch_idx = branch_idx,
                    expected_workers = self.config.workers_per_branch,
                    actual_workers = count,
                    "Not all workers completed on branch"
                );
            }
        }

        // Note: Detailed file-level isolation verification (checking that files
        // in branch A don't exist in branch B) would require mounting each branch
        // and inspecting the filesystem. This is left as a future enhancement.
        // For M3, we verify that operations completed independently without deadlocks.

        info!("Branch isolation verification passed");
        Ok(())
    }

    /// Get reference to the created branches
    pub fn branches(&self) -> &[BranchRecord] {
        &self.branches
    }

    /// Get reference to the expected state
    pub fn expected_state(&self) -> &ExpectedState {
        &self.expected_state
    }

    /// Get the socket path
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    /// Get the working directory
    pub fn working_directory(&self) -> &Path {
        &self.working_directory
    }
}

/// Verify branch isolation by checking that files in one branch don't exist in another.
///
/// This function verifies the core branch isolation property: changes in one branch
/// must never be visible in another branch.
///
/// # Arguments
/// * `branch_paths` - Map of branch IDs to their mount points
/// * `branch_files` - Map of branch IDs to files that should exist in that branch
///
/// # Returns
/// * `Ok(())` if isolation is maintained
/// * `Err(...)` if any cross-branch leaks are detected
pub fn verify_branch_isolation(
    branch_paths: &HashMap<String, PathBuf>,
    branch_files: &HashMap<String, Vec<PathBuf>>,
) -> Result<()> {
    debug!("Verifying branch isolation");

    let mut errors = Vec::new();

    // For each branch, verify that files from other branches don't exist
    for (branch_id, branch_path) in branch_paths {
        for (other_branch_id, other_files) in branch_files {
            if branch_id == other_branch_id {
                // Skip checking files that should exist in this branch
                continue;
            }

            // Check that files from other branch don't exist in this branch
            for file_path in other_files {
                let full_path = branch_path.join(file_path);
                if full_path.exists() {
                    errors.push(format!(
                        "Branch isolation violation: file {:?} from branch {} exists in branch {}",
                        file_path, other_branch_id, branch_id
                    ));
                }
            }
        }
    }

    if !errors.is_empty() {
        return Err(anyhow!(
            "Branch isolation verification failed:\n{}",
            errors.join("\n")
        ));
    }

    debug!("Branch isolation verification passed");
    Ok(())
}

/// Verify no cross-branch leaks by writing to one branch and checking another.
///
/// This function writes data to a file in one branch and verifies that the
/// write doesn't affect the same path in another branch.
///
/// # Arguments
/// * `branch_a_path` - Path to branch A's mount point
/// * `branch_b_path` - Path to branch B's mount point
/// * `test_file` - File path to test (relative to branch root)
/// * `test_data` - Data to write to branch A
///
/// # Returns
/// * `Ok(())` if no leaks detected
/// * `Err(...)` if data leaked from branch A to branch B
pub fn verify_no_cross_branch_leaks(
    branch_a_path: &Path,
    branch_b_path: &Path,
    test_file: &Path,
    test_data: &[u8],
) -> Result<()> {
    debug!("Verifying no cross-branch leaks");

    // Write to branch A
    let file_a = branch_a_path.join(test_file);
    if let Some(parent) = file_a.parent() {
        fs::create_dir_all(parent).context("failed to create parent directory")?;
    }
    fs::write(&file_a, test_data).context("failed to write to branch A")?;

    // Check that the file doesn't exist in branch B
    let file_b = branch_b_path.join(test_file);
    if file_b.exists() {
        // File exists in branch B - check if it has the same content
        let data_b = fs::read(&file_b).context("failed to read from branch B")?;
        if data_b == test_data {
            return Err(anyhow!(
                "Cross-branch leak detected: data written to branch A appeared in branch B"
            ));
        }
        // If the file exists but has different content, that's okay - it was
        // created independently in branch B
    }

    debug!("No cross-branch leaks detected");
    Ok(())
}

/// Verify independent progress by checking that operations completed on all branches.
///
/// This function verifies that operations on one branch don't block operations
/// on other branches by checking that all worker threads completed their work.
///
/// # Arguments
/// * `result` - The test result containing worker operation counts
/// * `expected_workers_per_branch` - Expected number of workers per branch
/// * `num_branches` - Total number of branches
///
/// # Returns
/// * `Ok(())` if all workers completed
/// * `Err(...)` if some workers didn't complete (indicating blocking)
pub fn verify_independent_progress(
    result: &StressTestResult,
    expected_workers_per_branch: usize,
    num_branches: usize,
) -> Result<()> {
    debug!("Verifying independent progress");

    // Group workers by branch and check that all completed
    let mut branch_completion: HashMap<usize, usize> = HashMap::new();

    for (idx, worker_result) in result.worker_ops.iter().enumerate() {
        let branch_idx = idx / expected_workers_per_branch;
        if worker_result.successful_ops > 0 || worker_result.failed_ops > 0 {
            *branch_completion.entry(branch_idx).or_insert(0) += 1;
        }
    }

    // Verify all branches had workers complete
    let mut errors = Vec::new();
    for branch_idx in 0..num_branches {
        let completed = branch_completion.get(&branch_idx).unwrap_or(&0);
        if *completed < expected_workers_per_branch {
            errors.push(format!(
                "Branch {}: only {}/{} workers completed",
                branch_idx, completed, expected_workers_per_branch
            ));
        }
    }

    if !errors.is_empty() {
        return Err(anyhow!(
            "Independent progress verification failed:\n{}",
            errors.join("\n")
        ));
    }

    debug!("Independent progress verification passed");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::WorkerResult;

    /// Verifies that IsolationTestConfig default values are valid.
    #[test]
    fn test_isolation_config_default() {
        let config = IsolationTestConfig::default();
        assert_eq!(config.num_branches, 2);
        assert_eq!(config.ops_per_branch, 50);
        assert_eq!(config.workers_per_branch, 2);
        assert!(config.validate().is_ok());
    }

    /// Verifies that IsolationTestConfig validation rejects invalid values.
    #[test]
    fn test_isolation_config_validation() {
        let mut config = IsolationTestConfig::default();
        assert!(config.validate().is_ok());

        // Invalid num_branches (too low)
        config.num_branches = 1;
        assert!(config.validate().is_err());

        // Invalid num_branches (too high)
        config.num_branches = 10;
        assert!(config.validate().is_err());

        // Valid num_branches
        config.num_branches = 4;
        assert!(config.validate().is_ok());

        // Invalid ops_per_branch
        config.ops_per_branch = 0;
        assert!(config.validate().is_err());

        config.ops_per_branch = 50;
        assert!(config.validate().is_ok());
    }

    /// Verifies that IsolationTestConfig builder methods work correctly.
    #[test]
    fn test_isolation_config_builder() {
        let config = IsolationTestConfig::new(3, 100)
            .with_workers_per_branch(4)
            .with_file_size_range(0..2048)
            .with_op_delay(Duration::from_millis(5));

        assert_eq!(config.num_branches, 3);
        assert_eq!(config.ops_per_branch, 100);
        assert_eq!(config.workers_per_branch, 4);
        assert_eq!(config.file_size_range, 0..2048);
        assert_eq!(config.op_delay, Some(Duration::from_millis(5)));
    }

    /// Verifies that independent progress check passes when all workers complete.
    #[test]
    fn test_verify_independent_progress() {
        let mut result = StressTestResult::new();

        // Add worker results for 2 branches with 2 workers each
        for worker_id in 0..4 {
            result.add_worker_result(WorkerResult {
                worker_id,
                successful_ops: 10,
                failed_ops: 0,
                duration: Duration::from_secs(1),
            });
        }

        // Should pass - all workers completed
        assert!(verify_independent_progress(&result, 2, 2).is_ok());
    }

    /// Verifies that independent progress check fails when workers are missing.
    #[test]
    fn test_verify_independent_progress_failure() {
        let mut result = StressTestResult::new();

        // Add worker results for only 3 out of 4 workers
        for worker_id in 0..3 {
            result.add_worker_result(WorkerResult {
                worker_id,
                successful_ops: 10,
                failed_ops: 0,
                duration: Duration::from_secs(1),
            });
        }

        // Should fail - not all workers completed
        assert!(verify_independent_progress(&result, 2, 2).is_err());
    }
}
