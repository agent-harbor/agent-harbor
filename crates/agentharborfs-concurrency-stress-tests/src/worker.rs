// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Worker thread/process module for executing filesystem operations.
//!
//! Workers execute a sequence of filesystem operations against an AgentHarborFS branch,
//! recording the results for later verification. Each worker has its own ID and
//! operates independently, allowing concurrent stress testing.

use crate::{FsOperation, WorkerResult};
use agentharborfs_client::{AgentHarborFsClient, ClientConfig};
use anyhow::{Context, Result};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tracing::{debug, warn};

/// Configuration for a worker thread/process.
///
/// Each worker is assigned a unique ID and a sequence of operations to execute
/// against a specific branch in the AgentHarborFS daemon.
#[derive(Debug, Clone)]
pub struct WorkerConfig {
    /// Unique identifier for this worker
    pub worker_id: usize,

    /// Branch ID to operate on
    pub branch_id: String,

    /// Operations to execute
    pub operations: Vec<FsOperation>,

    /// Working directory for the worker (within the AgentHarborFS mount)
    pub working_directory: PathBuf,

    /// Path to the AgentHarborFS daemon socket
    pub socket_path: PathBuf,

    /// Optional delay between operations (for stress testing)
    pub op_delay: Option<Duration>,

    /// Daemon mode (Interpose or Fuse) - determines branch access pattern
    pub daemon_mode: crate::daemon_harness::DaemonMode,

    /// Resolved branch path for FUSE mode (e.g., /mount/branches/<id>)
    /// None for Interpose mode
    pub resolved_branch_path: Option<PathBuf>,
}

impl WorkerConfig {
    /// Create a new worker configuration
    pub fn new(
        worker_id: usize,
        branch_id: String,
        operations: Vec<FsOperation>,
        working_directory: PathBuf,
        socket_path: PathBuf,
    ) -> Self {
        Self {
            worker_id,
            branch_id,
            operations,
            working_directory,
            socket_path,
            op_delay: None,
            daemon_mode: crate::daemon_harness::DaemonMode::Auto,
            resolved_branch_path: None,
        }
    }

    /// Set the delay between operations
    pub fn with_op_delay(mut self, delay: Duration) -> Self {
        self.op_delay = Some(delay);
        self
    }

    /// Set the daemon mode and resolved branch path
    pub fn with_mode(
        mut self,
        mode: crate::daemon_harness::DaemonMode,
        resolved_branch_path: Option<PathBuf>,
    ) -> Self {
        self.daemon_mode = mode;
        self.resolved_branch_path = resolved_branch_path;
        self
    }
}

/// Worker that executes filesystem operations against an AgentHarborFS branch.
///
/// Workers use the standard filesystem operations through the AgentHarborFS mount point,
/// not direct client protocol calls. This tests the full POSIX interface.
pub struct Worker {
    config: WorkerConfig,
    successful_ops: usize,
    failed_ops: usize,
}

impl Worker {
    /// Create a new worker from configuration
    pub fn new(config: WorkerConfig) -> Self {
        Self {
            config,
            successful_ops: 0,
            failed_ops: 0,
        }
    }

    /// Execute all assigned operations and return the result.
    ///
    /// This is the main entry point for worker execution. It binds to the
    /// specified branch (for Interpose mode) or prepares the FUSE path,
    /// executes all operations, and returns aggregated results.
    pub fn run(mut self) -> Result<WorkerResult> {
        let start = Instant::now();

        debug!(
            worker_id = self.config.worker_id,
            branch_id = %self.config.branch_id,
            num_ops = self.config.operations.len(),
            mode = ?self.config.daemon_mode,
            "Worker starting execution"
        );

        // For Interpose mode, bind to the branch using the client protocol.
        // For FUSE mode, we use path-based branching (/branches/<id>/path).
        use crate::daemon_harness::DaemonMode;
        match self.config.daemon_mode {
            DaemonMode::Interpose | DaemonMode::Auto => {
                // Interpose mode requires branch_bind() to associate PID with branch
                self.bind_to_branch()?;
            }
            DaemonMode::Fuse => {
                // FUSE mode uses path-based branching, no bind needed
                debug!(
                    worker_id = self.config.worker_id,
                    "FUSE mode: using path-based branching"
                );
            }
        }

        // Execute all operations
        for (idx, op) in self.config.operations.iter().enumerate() {
            debug!(
                worker_id = self.config.worker_id,
                op_index = idx,
                "Executing operation: {:?}",
                op
            );

            match self.execute_operation(op) {
                Ok(()) => {
                    self.successful_ops += 1;
                }
                Err(err) => {
                    // Log the error but continue with remaining operations
                    // This allows us to test resilience and error handling
                    warn!(
                        worker_id = self.config.worker_id,
                        op_index = idx,
                        error = %err,
                        "Operation failed"
                    );
                    self.failed_ops += 1;
                }
            }

            // Optional delay between operations
            if let Some(delay) = self.config.op_delay {
                std::thread::sleep(delay);
            }
        }

        let duration = start.elapsed();

        debug!(
            worker_id = self.config.worker_id,
            successful = self.successful_ops,
            failed = self.failed_ops,
            duration_ms = duration.as_millis(),
            "Worker completed execution"
        );

        Ok(WorkerResult {
            worker_id: self.config.worker_id,
            successful_ops: self.successful_ops,
            failed_ops: self.failed_ops,
            duration,
        })
    }

    /// Bind the current process to the specified branch.
    ///
    /// This establishes a connection to the AgentHarborFS daemon and sends a branch_bind
    /// request for the current process ID, causing all subsequent filesystem operations
    /// to operate on the specified branch.
    fn bind_to_branch(&self) -> Result<()> {
        let client_config = ClientConfig::builder("stress-test-worker", env!("CARGO_PKG_VERSION"))
            .feature("stress-test")
            .build()
            .context("failed to build client config")?;

        let mut client = AgentHarborFsClient::connect(&self.config.socket_path, &client_config)
            .context("failed to connect to AgentHarborFS daemon")?;

        // Bind current process to the branch
        // The daemon will associate our PID with the branch ID
        client.branch_bind(&self.config.branch_id, None).with_context(|| {
            format!(
                "failed to bind worker {} to branch {}",
                self.config.worker_id, self.config.branch_id
            )
        })?;

        debug!(
            worker_id = self.config.worker_id,
            branch_id = %self.config.branch_id,
            "Worker bound to branch"
        );

        Ok(())
    }

    /// Execute a single filesystem operation.
    ///
    /// All operations use standard POSIX filesystem calls through the AgentHarborFS mount.
    /// This tests the full interpose/FUSE layer, not just the client protocol.
    fn execute_operation(&self, op: &FsOperation) -> Result<()> {
        match op {
            FsOperation::CreateFile { path, size } => {
                let full_path = self.resolve_path(path);
                self.ensure_parent_dir(&full_path)?;
                let mut file = fs::File::create(&full_path)
                    .with_context(|| format!("failed to create file {:?}", full_path))?;

                // Write size bytes of data (zeros for simplicity)
                let data = vec![0u8; *size];
                file.write_all(&data).with_context(|| {
                    format!("failed to write {} bytes to {:?}", size, full_path)
                })?;
                file.sync_all()
                    .with_context(|| format!("failed to sync file {:?}", full_path))?;
            }

            FsOperation::WriteFile { path, offset, data } => {
                let full_path = self.resolve_path(path);
                let mut file = fs::OpenOptions::new()
                    .write(true)
                    .open(&full_path)
                    .with_context(|| format!("failed to open file for writing {:?}", full_path))?;

                // Seek to offset
                use std::io::Seek;
                file.seek(std::io::SeekFrom::Start(*offset)).with_context(|| {
                    format!("failed to seek to offset {} in {:?}", offset, full_path)
                })?;

                file.write_all(data)
                    .with_context(|| format!("failed to write data to {:?}", full_path))?;
                file.sync_all()
                    .with_context(|| format!("failed to sync file {:?}", full_path))?;
            }

            FsOperation::ReadFile { path, offset, len } => {
                let full_path = self.resolve_path(path);
                let mut file = fs::File::open(&full_path)
                    .with_context(|| format!("failed to open file for reading {:?}", full_path))?;

                // Seek to offset
                use std::io::Seek;
                file.seek(std::io::SeekFrom::Start(*offset)).with_context(|| {
                    format!("failed to seek to offset {} in {:?}", offset, full_path)
                })?;

                let mut buffer = vec![0u8; *len];
                file.read_exact(&mut buffer).with_context(|| {
                    format!("failed to read {} bytes from {:?}", len, full_path)
                })?;
            }

            FsOperation::DeleteFile { path } => {
                let full_path = self.resolve_path(path);
                fs::remove_file(&full_path)
                    .with_context(|| format!("failed to delete file {:?}", full_path))?;
            }

            FsOperation::Rename { from, to } => {
                let from_path = self.resolve_path(from);
                let to_path = self.resolve_path(to);
                self.ensure_parent_dir(&to_path)?;
                fs::rename(&from_path, &to_path).with_context(|| {
                    format!("failed to rename {:?} to {:?}", from_path, to_path)
                })?;
            }

            FsOperation::Mkdir { path } => {
                let full_path = self.resolve_path(path);
                fs::create_dir_all(&full_path)
                    .with_context(|| format!("failed to create directory {:?}", full_path))?;
            }

            FsOperation::Rmdir { path } => {
                let full_path = self.resolve_path(path);
                fs::remove_dir(&full_path)
                    .with_context(|| format!("failed to remove directory {:?}", full_path))?;
            }

            FsOperation::Readdir { path } => {
                let full_path = self.resolve_path(path);
                let _entries: Vec<_> = fs::read_dir(&full_path)
                    .with_context(|| format!("failed to read directory {:?}", full_path))?
                    .collect();
            }

            FsOperation::Stat { path } => {
                let full_path = self.resolve_path(path);
                let _metadata = fs::metadata(&full_path)
                    .with_context(|| format!("failed to stat {:?}", full_path))?;
            }

            FsOperation::Chmod { path, mode } => {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let full_path = self.resolve_path(path);
                    let permissions = fs::Permissions::from_mode(*mode);
                    fs::set_permissions(&full_path, permissions).with_context(|| {
                        format!("failed to chmod {:?} to {:o}", full_path, mode)
                    })?;
                }
                #[cfg(not(unix))]
                {
                    let _ = (path, mode);
                    anyhow::bail!("chmod not supported on non-Unix platforms");
                }
            }

            FsOperation::Truncate { path, size } => {
                let full_path = self.resolve_path(path);
                let file = fs::OpenOptions::new()
                    .write(true)
                    .open(&full_path)
                    .with_context(|| format!("failed to open file for truncate {:?}", full_path))?;
                file.set_len(*size).with_context(|| {
                    format!("failed to truncate {:?} to {} bytes", full_path, size)
                })?;
            }

            FsOperation::Symlink { target, link } => {
                #[cfg(unix)]
                {
                    let target_path = self.resolve_path(target);
                    let link_path = self.resolve_path(link);
                    self.ensure_parent_dir(&link_path)?;
                    std::os::unix::fs::symlink(&target_path, &link_path).with_context(|| {
                        format!(
                            "failed to create symlink {:?} -> {:?}",
                            link_path, target_path
                        )
                    })?;
                }
                #[cfg(not(unix))]
                {
                    let _ = (target, link);
                    anyhow::bail!("symlink not supported on non-Unix platforms");
                }
            }

            FsOperation::Hardlink { target, link } => {
                let target_path = self.resolve_path(target);
                let link_path = self.resolve_path(link);
                self.ensure_parent_dir(&link_path)?;
                fs::hard_link(&target_path, &link_path).with_context(|| {
                    format!(
                        "failed to create hardlink {:?} -> {:?}",
                        link_path, target_path
                    )
                })?;
            }
        }

        Ok(())
    }

    /// Resolve a relative path to an absolute path within the working directory.
    ///
    /// For Interpose mode: paths are resolved relative to working_directory.
    /// For FUSE mode: paths are resolved relative to resolved_branch_path
    /// (e.g., /mount/branches/<id>/).
    ///
    /// If the path is already absolute, it is returned as-is.
    fn resolve_path(&self, path: &Path) -> PathBuf {
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            // Use resolved_branch_path for FUSE mode if available
            if let Some(ref branch_path) = self.config.resolved_branch_path {
                branch_path.join(path)
            } else {
                self.config.working_directory.join(path)
            }
        }
    }

    /// Ensure the parent directory of a path exists.
    ///
    /// This is a helper to avoid ENOENT errors when creating files in directories
    /// that don't yet exist.
    fn ensure_parent_dir(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            if !parent.exists() {
                fs::create_dir_all(parent)
                    .with_context(|| format!("failed to create parent directory {:?}", parent))?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verifies that WorkerConfig can be created and modified with delay.
    #[test]
    fn test_worker_config_creation() {
        let config = WorkerConfig::new(
            0,
            "branch-123".to_string(),
            vec![],
            PathBuf::from("/test/workspace"),
            PathBuf::from("/tmp/agentharborfs.sock"),
        );

        assert_eq!(config.worker_id, 0);
        assert_eq!(config.branch_id, "branch-123");
        assert_eq!(config.operations.len(), 0);
        assert!(config.op_delay.is_none());

        let config_with_delay = config.with_op_delay(Duration::from_millis(10));
        assert_eq!(config_with_delay.op_delay, Some(Duration::from_millis(10)));
    }

    /// Verifies that Worker resolves relative/absolute paths correctly.
    #[test]
    fn test_worker_path_resolution() {
        let config = WorkerConfig::new(
            0,
            "branch-123".to_string(),
            vec![],
            PathBuf::from("/test/workspace"),
            PathBuf::from("/tmp/agentharborfs.sock"),
        );

        let worker = Worker::new(config);

        // Relative path should be joined with working directory
        let relative = PathBuf::from("file.txt");
        let resolved = worker.resolve_path(&relative);
        assert_eq!(resolved, PathBuf::from("/test/workspace/file.txt"));

        // Absolute path should be returned as-is
        let absolute = PathBuf::from("/absolute/path/file.txt");
        let resolved = worker.resolve_path(&absolute);
        assert_eq!(resolved, PathBuf::from("/absolute/path/file.txt"));
    }
}
