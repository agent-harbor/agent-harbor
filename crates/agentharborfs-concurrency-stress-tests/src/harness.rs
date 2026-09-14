// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Test harness for orchestrating concurrent stress tests.
//!
//! The harness manages the AgentHarborFS daemon, creates branches, spawns worker threads,
//! distributes operations, and collects results for verification.

use crate::{
    ExpectedState, FsOperation, StressTestConfig, StressTestResult,
    daemon_harness::{DaemonHarness, DaemonHarnessConfig, DaemonMode},
    worker::{Worker, WorkerConfig},
};
use agentharborfs_client::{AgentHarborFsClient, BranchRecord, ClientConfig};
use anyhow::{Context, Result, anyhow};
use rand::Rng;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::Instant;
use tracing::{debug, info};

/// Test harness for orchestrating concurrent stress tests.
///
/// The harness is responsible for:
/// - Setting up the test environment (daemon, branches)
/// - Spawning worker threads
/// - Distributing operations across workers
/// - Collecting and aggregating results
/// - Performing post-test verification
pub struct StressTestHarness {
    /// Path to the AgentHarborFS daemon socket
    socket_path: PathBuf,

    /// Working directory for the test (typically the repo root)
    working_directory: PathBuf,

    /// Test configuration
    config: StressTestConfig,

    /// Created branches (for cleanup)
    branches: Vec<BranchRecord>,

    /// Expected state model (for verification)
    expected_state: ExpectedState,

    /// Managed daemon harness (if using auto-launch)
    /// This is kept alive to ensure the daemon doesn't terminate
    _daemon_harness: Option<Arc<DaemonHarness>>,

    /// Daemon mode (Interpose or Fuse) - affects worker branch access
    daemon_mode: DaemonMode,
}

impl StressTestHarness {
    /// Create a new stress test harness.
    ///
    /// # Arguments
    /// * `socket_path` - Path to the AgentHarborFS daemon socket
    /// * `working_directory` - Working directory for the test (typically repo root)
    /// * `config` - Test configuration
    pub fn new(
        socket_path: PathBuf,
        working_directory: PathBuf,
        config: StressTestConfig,
    ) -> Result<Self> {
        // Validate configuration
        config.validate()?;

        Ok(Self {
            socket_path,
            working_directory,
            config,
            branches: Vec::new(),
            expected_state: ExpectedState::new(),
            _daemon_harness: None,
            daemon_mode: DaemonMode::Auto,
        })
    }

    /// Create a new stress test harness with automatic daemon management.
    ///
    /// This builder method automatically launches and manages the AgentHarborFS daemon,
    /// removing the need for manual daemon setup. The daemon will be stopped
    /// automatically when the harness is dropped.
    ///
    /// # Arguments
    /// * `config` - Test configuration
    /// * `mode` - Daemon mode (Auto, Interpose, or Fuse)
    ///
    /// # Example
    ///
    /// ```ignore
    /// let mut harness = StressTestHarness::with_managed_daemon(
    ///     StressTestConfig::default(),
    ///     DaemonMode::Auto,
    /// )?;
    /// harness.setup()?;
    /// let result = harness.run()?;
    /// ```
    pub fn with_managed_daemon(config: StressTestConfig, mode: DaemonMode) -> Result<Self> {
        // Validate configuration
        config.validate()?;

        // Create daemon harness configuration
        let daemon_config = DaemonHarnessConfig {
            mode,
            socket_path: None, // Auto-create temp socket
            working_dir: None, // Auto-create temp directory
        };

        // Create and start daemon harness
        let daemon_harness =
            DaemonHarness::new(daemon_config).context("failed to create daemon harness")?;

        let setup = daemon_harness.start().context("failed to start managed daemon")?;

        info!(
            socket = %setup.socket_path.display(),
            working_dir = %setup.working_dir.display(),
            "Using managed daemon"
        );

        Ok(Self {
            socket_path: setup.socket_path.clone(),
            working_directory: setup.working_dir.clone(),
            config,
            branches: Vec::new(),
            expected_state: ExpectedState::new(),
            _daemon_harness: Some(Arc::new(daemon_harness)),
            daemon_mode: setup.mode,
        })
    }

    /// Set up the test environment by creating branches.
    ///
    /// Creates the required number of branches from the initial snapshot.
    /// For intra-branch tests (num_branches=1), all workers will operate on the same branch.
    /// For inter-branch tests (num_branches>1), workers will be distributed across branches.
    pub fn setup(&mut self) -> Result<()> {
        info!(
            num_branches = self.config.num_branches,
            "Setting up test environment"
        );

        let client_config = ClientConfig::builder("stress-test-harness", env!("CARGO_PKG_VERSION"))
            .feature("stress-test")
            .build()
            .context("failed to build client config")?;

        let mut client = AgentHarborFsClient::connect(&self.socket_path, &client_config)
            .context("failed to connect to AgentHarborFS daemon")?;

        // First, create a snapshot to use as the base for branches
        // This ensures we start from a clean state
        let snapshot = client
            .snapshot_create(Some("stress-test-base".to_string()), None)
            .context("failed to create base snapshot")?;

        debug!(snapshot_id = %snapshot.id, "Created base snapshot");

        // Create the required number of branches
        for i in 0..self.config.num_branches {
            let branch_name = format!("stress-test-branch-{}", i);
            let branch = client
                .branch_create(&snapshot.id, Some(branch_name.clone()))
                .with_context(|| format!("failed to create branch {}", branch_name))?;

            debug!(
                branch_id = %branch.id,
                branch_name = %branch_name,
                "Created test branch"
            );

            // Initialize branch state in expected state model
            self.expected_state.get_or_create_branch(branch.id.clone());

            self.branches.push(branch);
        }

        info!(
            num_branches = self.branches.len(),
            "Test environment setup complete"
        );

        Ok(())
    }

    /// Generate a sequence of operations for stress testing.
    ///
    /// This generates a mix of different operation types to stress test the daemon.
    /// The operations are designed to be simple enough to execute reliably but
    /// complex enough to expose concurrency issues.
    ///
    /// # State Tracking
    ///
    /// The generator tracks which files have been created to ensure that read/write/stat
    /// operations only reference existing files. This prevents false failures from trying
    /// to access non-existent files.
    pub fn generate_operations(&self, count: usize, worker_id: usize) -> Vec<FsOperation> {
        let mut rng = rand::thread_rng();
        let mut operations = Vec::with_capacity(count);

        // Track created files to ensure read/write/stat operations reference existing files.
        // This vector stores the paths of files that have been created by CreateFile operations.
        let mut created_files: Vec<PathBuf> = Vec::new();

        // Track created directories for operations that need a directory
        let mut created_dirs: Vec<PathBuf> = Vec::new();

        // Counter for unique file names
        let mut file_counter = 0;

        // Generate a mix of operations
        // For M2 (intra-branch tests), we focus on basic CRUD operations
        for _ in 0..count {
            // Determine which operations are valid based on current state
            // If no files exist yet, we can only create files or directories
            let max_op = if created_files.is_empty() {
                // Only CreateFile (0) and Mkdir (3) are valid
                2
            } else {
                5
            };

            let op = match rng.gen_range(0..max_op) {
                0 => {
                    // CreateFile - unique per worker to avoid conflicts
                    let path =
                        PathBuf::from(format!("worker_{}_file_{}.txt", worker_id, file_counter));
                    file_counter += 1;
                    // Ensure minimum size of 100 bytes so read operations don't fail on empty files
                    let min_size = 100;
                    let size = rng.gen_range(self.config.file_size_range.clone()).max(min_size);
                    // Track this file as created
                    created_files.push(path.clone());
                    FsOperation::CreateFile { path, size }
                }
                1 if !created_files.is_empty() => {
                    // WriteFile - write to a file that exists
                    let target_idx = rng.gen_range(0..created_files.len());
                    let path = created_files[target_idx].clone();
                    let data_size = rng.gen_range(1..=100);
                    let data = vec![rng.gen::<u8>(); data_size];
                    FsOperation::WriteFile {
                        path,
                        offset: 0,
                        data,
                    }
                }
                2 if !created_files.is_empty() => {
                    // ReadFile - read from a file that exists
                    let target_idx = rng.gen_range(0..created_files.len());
                    let path = created_files[target_idx].clone();
                    // Read a small amount to avoid EOF errors
                    let len = rng.gen_range(1..=10);
                    FsOperation::ReadFile {
                        path,
                        offset: 0,
                        len,
                    }
                }
                3 | 1 => {
                    // Mkdir - create a directory (also used as fallback when no files exist)
                    let path =
                        PathBuf::from(format!("worker_{}_dir_{}", worker_id, created_dirs.len()));
                    created_dirs.push(path.clone());
                    FsOperation::Mkdir { path }
                }
                4 if !created_files.is_empty() => {
                    // Stat - get metadata of a file that exists
                    let target_idx = rng.gen_range(0..created_files.len());
                    let path = created_files[target_idx].clone();
                    FsOperation::Stat { path }
                }
                _ => {
                    // Fallback: create a new file
                    let path =
                        PathBuf::from(format!("worker_{}_file_{}.txt", worker_id, file_counter));
                    file_counter += 1;
                    // Ensure minimum size of 100 bytes so read operations don't fail on empty files
                    let min_size = 100;
                    let size = rng.gen_range(self.config.file_size_range.clone()).max(min_size);
                    created_files.push(path.clone());
                    FsOperation::CreateFile { path, size }
                }
            };

            operations.push(op);
        }

        operations
    }

    /// Distribute operations across workers and execute concurrently.
    ///
    /// This is the main execution method that spawns worker threads,
    /// distributes operations, and collects results.
    pub fn run(&mut self) -> Result<StressTestResult> {
        if self.branches.is_empty() {
            return Err(anyhow!("No branches available. Did you call setup()?"));
        }

        let start = Instant::now();
        let mut result = StressTestResult::new();

        info!(
            num_workers = self.config.num_workers,
            num_branches = self.branches.len(),
            ops_per_worker = self.config.ops_per_worker,
            "Starting concurrent stress test"
        );

        // Spawn worker threads
        let mut handles = Vec::new();

        for worker_id in 0..self.config.num_workers {
            // Assign worker to a branch (round-robin distribution)
            let branch_idx = worker_id % self.branches.len();
            let branch_id = self.branches[branch_idx].id.clone();

            // Generate operations for this worker
            let operations = self.generate_operations(self.config.ops_per_worker, worker_id);

            // Create worker config
            let op_delay = if !self.config.op_delay_range.is_empty() {
                let delay_ms = rand::thread_rng().gen_range(self.config.op_delay_range.clone());
                Some(std::time::Duration::from_millis(delay_ms))
            } else {
                None
            };

            // Construct resolved branch path for FUSE mode
            let resolved_branch_path = match self.daemon_mode {
                DaemonMode::Fuse => {
                    // FUSE mode: use /mount/branches/<id>
                    Some(self.working_directory.join("branches").join(&branch_id))
                }
                DaemonMode::Interpose | DaemonMode::Auto => {
                    // Interpose mode: no special path needed
                    None
                }
            };

            let mut worker_config = WorkerConfig::new(
                worker_id,
                branch_id,
                operations,
                self.working_directory.clone(),
                self.socket_path.clone(),
            )
            .with_mode(self.daemon_mode, resolved_branch_path);

            if let Some(delay) = op_delay {
                worker_config = worker_config.with_op_delay(delay);
            }

            // Spawn worker thread
            let handle = thread::spawn(move || {
                let worker = Worker::new(worker_config);
                worker.run()
            });

            handles.push(handle);
        }

        // Wait for all workers to complete and collect results
        for (idx, handle) in handles.into_iter().enumerate() {
            match handle.join() {
                Ok(Ok(worker_result)) => {
                    debug!(
                        worker_id = worker_result.worker_id,
                        successful = worker_result.successful_ops,
                        failed = worker_result.failed_ops,
                        "Worker completed"
                    );
                    result.add_worker_result(worker_result);
                }
                Ok(Err(err)) => {
                    // Worker returned an error
                    result.record_error(format!("Worker {} error: {}", idx, err));
                    result.failed_ops += 1;
                }
                Err(err) => {
                    // Thread panicked
                    result.record_error(format!("Worker {} panicked: {:?}", idx, err));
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
            "Stress test completed"
        );

        Ok(result)
    }

    /// Get reference to the expected state model
    pub fn expected_state(&self) -> &ExpectedState {
        &self.expected_state
    }

    /// Get mutable reference to the expected state model
    pub fn expected_state_mut(&mut self) -> &mut ExpectedState {
        &mut self.expected_state
    }

    /// Get the created branches
    pub fn branches(&self) -> &[BranchRecord] {
        &self.branches
    }

    /// Get the socket path
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    /// Get the working directory
    pub fn working_directory(&self) -> &Path {
        &self.working_directory
    }

    /// Get the test configuration
    pub fn config(&self) -> &StressTestConfig {
        &self.config
    }
}

/// Multi-branch test harness for orchestrating tests across multiple branches.
///
/// This is a specialized harness for testing branch isolation and multi-branch
/// concurrency scenarios. It extends the basic StressTestHarness with additional
/// functionality for managing workers across multiple branches.
pub struct MultiBranchHarness {
    /// Underlying stress test harness
    harness: StressTestHarness,

    /// Mapping of branch index to branch ID
    branch_mapping: Vec<(usize, String)>,
}

impl MultiBranchHarness {
    /// Create a new multi-branch harness from an existing stress test harness.
    ///
    /// The harness must already have branches created (via `setup()`).
    pub fn from_harness(harness: StressTestHarness) -> Result<Self> {
        let branches = harness.branches();
        if branches.is_empty() {
            return Err(anyhow!("Harness has no branches. Call setup() first."));
        }

        let branch_mapping = branches
            .iter()
            .enumerate()
            .map(|(idx, branch)| (idx, branch.id.clone()))
            .collect();

        Ok(Self {
            harness,
            branch_mapping,
        })
    }

    /// Get the branch ID for a given branch index.
    pub fn get_branch_id(&self, branch_idx: usize) -> Option<&str> {
        self.branch_mapping.get(branch_idx).map(|(_, id)| id.as_str())
    }

    /// Get the number of branches.
    pub fn num_branches(&self) -> usize {
        self.branch_mapping.len()
    }

    /// Assign workers to branches in a round-robin fashion.
    ///
    /// Returns a vector of (worker_id, branch_idx, branch_id) tuples.
    pub fn assign_workers_to_branches(&self, num_workers: usize) -> Vec<(usize, usize, String)> {
        let mut assignments = Vec::new();

        for worker_id in 0..num_workers {
            let branch_idx = worker_id % self.num_branches();
            let branch_id = self
                .get_branch_id(branch_idx)
                .expect("Branch index should be valid")
                .to_string();

            assignments.push((worker_id, branch_idx, branch_id));
        }

        assignments
    }

    /// Get reference to the underlying harness.
    pub fn harness(&self) -> &StressTestHarness {
        &self.harness
    }

    /// Get mutable reference to the underlying harness.
    pub fn harness_mut(&mut self) -> &mut StressTestHarness {
        &mut self.harness
    }
}

impl Drop for StressTestHarness {
    fn drop(&mut self) {
        // Note: We don't explicitly clean up branches here because:
        // 1. The daemon manages its own lifecycle
        // 2. Test branches will be cleaned up when the daemon terminates
        // 3. Attempting cleanup here could interfere with ongoing operations
        debug!("StressTestHarness dropped");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verifies that StressTestHarness can be created with valid configuration.
    #[test]
    fn test_harness_creation() {
        let config = StressTestConfig {
            num_workers: 4,
            num_branches: 1,
            ops_per_worker: 100,
            file_size_range: 0..1024,
            op_delay_range: 0..1,
        };

        let harness = StressTestHarness::new(
            PathBuf::from("/tmp/test.sock"),
            PathBuf::from("/test/workspace"),
            config,
        );

        assert!(harness.is_ok());
        let harness = harness.unwrap();
        assert_eq!(harness.branches.len(), 0); // Not set up yet
    }

    /// Verifies that generated operations use correct worker-specific paths.
    #[test]
    fn test_operation_generation() {
        let config = StressTestConfig {
            num_workers: 4,
            num_branches: 1,
            ops_per_worker: 100,
            file_size_range: 0..1024,
            op_delay_range: 0..1,
        };

        let harness = StressTestHarness::new(
            PathBuf::from("/tmp/test.sock"),
            PathBuf::from("/test/workspace"),
            config,
        )
        .unwrap();

        let ops = harness.generate_operations(50, 0);
        assert_eq!(ops.len(), 50);

        // Verify operations are unique per worker by checking paths
        for op in &ops {
            match op {
                FsOperation::CreateFile { path, .. } => {
                    assert!(path.to_str().unwrap().contains("worker_0"));
                }
                FsOperation::WriteFile { path, .. } => {
                    assert!(path.to_str().unwrap().contains("worker_0"));
                }
                FsOperation::ReadFile { path, .. } => {
                    assert!(path.to_str().unwrap().contains("worker_0"));
                }
                FsOperation::Mkdir { path } => {
                    assert!(path.to_str().unwrap().contains("worker_0"));
                }
                FsOperation::Stat { path } => {
                    assert!(path.to_str().unwrap().contains("worker_0"));
                }
                _ => {}
            }
        }
    }

    /// Verifies that harness creation fails with invalid configuration.
    #[test]
    fn test_invalid_config() {
        let config = StressTestConfig {
            num_workers: 1, // Invalid (must be >= 2)
            ..StressTestConfig::default()
        };

        let harness = StressTestHarness::new(
            PathBuf::from("/tmp/test.sock"),
            PathBuf::from("/test/workspace"),
            config,
        );

        assert!(harness.is_err());
    }
}
