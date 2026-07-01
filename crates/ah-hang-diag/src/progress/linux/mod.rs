// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Linux-specific progress signal collection for hang diagnosis.
//!
//! This module provides sophisticated progress sampling using Linux-specific
//! APIs to collect various activity metrics from a running process. These
//! metrics help determine whether a process is making forward progress or
//! is stuck/hung.
//!
//! # Signal Sources
//!
//! The module collects signals from multiple sources:
//!
//! - **CPU time** (`cpu.rs`): User and system CPU time from `/proc/[pid]/stat`
//! - **I/O bytes** (`io.rs`): Read/write bytes from `/proc/[pid]/io`
//! - **File changes** (`files.rs`): File create/modify/delete via inotify
//! - **Syscall rate** (`syscall.rs`): Syscall changes from `/proc/[pid]/syscall`
//! - **Network bytes** (`network.rs`): Socket queue sizes from `/proc/[pid]/net/tcp*`
//!
//! # Graceful Degradation
//!
//! The `LinuxProgressSampler` is designed to work even when some signal sources
//! are unavailable. For example:
//!
//! - I/O stats may require elevated privileges
//! - Network namespace may restrict access to socket info
//! - inotify watches may hit system limits
//!
//! When a source is unavailable, the sampler continues with the metrics it can
//! collect, returning partial samples rather than failing completely.
//!
//! # Example
//!
//! ```ignore
//! use ah_hang_diag::progress::linux::LinuxProgressSampler;
//! use ah_hang_diag::progress::ProgressSampler;
//!
//! let sampler = LinuxProgressSampler::new();
//! let sample = sampler.sample(std::process::id())?;
//!
//! println!("CPU time: {} us", sample.cpu_time_us);
//! println!("I/O bytes: {}", sample.io_bytes);
//! println!("Syscalls: {:?}", sample.syscall_count);
//! ```

#![deny(clippy::unwrap_used, clippy::expect_used)]

pub mod cpu;
pub mod files;
pub mod io;
pub mod iowait;
pub mod network;
pub mod syscall;

use crate::progress::{ProgressSample, ProgressSampler, SamplerError};
use files::{FileWatchError, FileWatcher};
use std::path::PathBuf;
use std::sync::Mutex;

pub use cpu::{CpuSampleError, CpuSampler, CpuTimeSample};
pub use files::FileChangeStats;
pub use io::{IoBytesSample, IoSampleError, IoSampler};
pub use iowait::IoWaitSampler;
pub use network::{NetworkBytesSample, NetworkSampleError, NetworkSampler};
pub use syscall::{SyscallSample, SyscallSampleError, SyscallSampler, SyscallState};

/// Configuration for the Linux progress sampler.
#[derive(Debug, Clone)]
pub struct LinuxSamplerConfig {
    /// Directories to watch for file changes.
    /// If empty, file change detection is disabled.
    pub watch_paths: Vec<PathBuf>,
    /// Whether to sample CPU time.
    pub sample_cpu: bool,
    /// Whether to sample I/O bytes.
    pub sample_io: bool,
    /// Whether to sample syscall activity.
    pub sample_syscalls: bool,
    /// Whether to sample network activity.
    pub sample_network: bool,
}

impl Default for LinuxSamplerConfig {
    fn default() -> Self {
        Self {
            watch_paths: Vec::new(),
            sample_cpu: true,
            sample_io: true,
            sample_syscalls: true,
            sample_network: true,
        }
    }
}

impl LinuxSamplerConfig {
    /// Creates a new configuration with all sampling enabled but no file watches.
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a directory to watch for file changes.
    pub fn watch_path<P: Into<PathBuf>>(mut self, path: P) -> Self {
        self.watch_paths.push(path.into());
        self
    }

    /// Adds multiple directories to watch for file changes.
    pub fn watch_paths<I, P>(mut self, paths: I) -> Self
    where
        I: IntoIterator<Item = P>,
        P: Into<PathBuf>,
    {
        for path in paths {
            self.watch_paths.push(path.into());
        }
        self
    }

    /// Disables CPU sampling.
    pub fn without_cpu(mut self) -> Self {
        self.sample_cpu = false;
        self
    }

    /// Disables I/O sampling.
    pub fn without_io(mut self) -> Self {
        self.sample_io = false;
        self
    }

    /// Disables syscall sampling.
    pub fn without_syscalls(mut self) -> Self {
        self.sample_syscalls = false;
        self
    }

    /// Disables network sampling.
    pub fn without_network(mut self) -> Self {
        self.sample_network = false;
        self
    }

    /// Creates a minimal configuration with only CPU sampling.
    pub fn cpu_only() -> Self {
        Self {
            watch_paths: Vec::new(),
            sample_cpu: true,
            sample_io: false,
            sample_syscalls: false,
            sample_network: false,
        }
    }
}

/// A comprehensive Linux progress sampler that combines multiple signal sources.
///
/// This sampler implements the `ProgressSampler` trait and collects metrics from:
/// - CPU time (via `/proc/[pid]/stat`)
/// - I/O bytes (via `/proc/[pid]/io`)
/// - File changes (via inotify)
/// - Syscall activity (via `/proc/[pid]/syscall`)
/// - Network activity (via `/proc/[pid]/net/tcp*`)
///
/// The sampler gracefully degrades when some sources are unavailable, returning
/// partial samples rather than failing completely.
pub struct LinuxProgressSampler {
    /// CPU time sampler.
    cpu_sampler: CpuSampler,
    /// I/O bytes sampler.
    io_sampler: IoSampler,
    /// Block-I/O wait-time sampler (`delayacct_blkio_ticks`).
    io_wait_sampler: IoWaitSampler,
    /// Syscall activity sampler.
    syscall_sampler: SyscallSampler,
    /// Network bytes sampler.
    network_sampler: NetworkSampler,
    /// File watcher (optional, requires setup).
    file_watcher: Mutex<Option<FileWatcher>>,
    /// Configuration.
    config: LinuxSamplerConfig,
}

impl std::fmt::Debug for LinuxProgressSampler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LinuxProgressSampler").field("config", &self.config).finish()
    }
}

impl Default for LinuxProgressSampler {
    fn default() -> Self {
        Self::new()
    }
}

impl LinuxProgressSampler {
    /// Creates a new Linux progress sampler with default configuration.
    ///
    /// All sampling sources are enabled, but no file watches are configured.
    /// Use `with_config` to customize the sampler.
    pub fn new() -> Self {
        Self::with_config(LinuxSamplerConfig::default())
    }

    /// Creates a new Linux progress sampler with the given configuration.
    pub fn with_config(config: LinuxSamplerConfig) -> Self {
        let file_watcher = if config.watch_paths.is_empty() {
            None
        } else {
            // Try to create the file watcher with configured paths
            // Graceful degradation: if creation fails, continue without file watching
            Self::create_file_watcher(&config.watch_paths).ok()
        };

        Self {
            cpu_sampler: CpuSampler::new(),
            io_sampler: IoSampler::new(),
            io_wait_sampler: IoWaitSampler::new(),
            syscall_sampler: SyscallSampler::new(),
            network_sampler: NetworkSampler::new(),
            file_watcher: Mutex::new(file_watcher),
            config,
        }
    }

    /// Creates a file watcher with the specified paths.
    fn create_file_watcher(paths: &[PathBuf]) -> Result<FileWatcher, FileWatchError> {
        let mut watcher = FileWatcher::new()?;
        for path in paths {
            watcher.add_watch(path)?;
        }
        Ok(watcher)
    }

    /// Adds a directory to watch for file changes.
    ///
    /// This can be called after creation to dynamically add watch paths.
    ///
    /// # Errors
    ///
    /// Returns an error if the watch cannot be added (e.g., path doesn't exist,
    /// permission denied, or too many watches).
    pub fn add_watch<P: AsRef<std::path::Path>>(&self, path: P) -> Result<(), FileWatchError> {
        let mut guard = match self.file_watcher.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };

        if let Some(ref mut watcher) = *guard {
            watcher.add_watch(path)?;
        } else {
            // Create a new watcher if we don't have one
            let mut watcher = FileWatcher::new()?;
            watcher.add_watch(path)?;
            *guard = Some(watcher);
        }

        Ok(())
    }

    /// Polls the file watcher for events and updates internal state.
    ///
    /// This should be called periodically to process inotify events.
    /// Returns the number of events processed.
    pub fn poll_file_events(&self) -> u64 {
        let mut guard = match self.file_watcher.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };

        if let Some(ref mut watcher) = *guard {
            watcher.poll().unwrap_or(0)
        } else {
            0
        }
    }

    /// Returns the current file change statistics.
    pub fn file_change_stats(&self) -> Option<FileChangeStats> {
        let guard = match self.file_watcher.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };

        guard.as_ref().map(|w| w.stats())
    }

    /// Resets the file change statistics.
    pub fn reset_file_stats(&self) {
        let mut guard = match self.file_watcher.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };

        if let Some(ref mut watcher) = *guard {
            watcher.reset_stats();
        }
    }
}

impl ProgressSampler for LinuxProgressSampler {
    fn sample(&self, pid: u32) -> Result<ProgressSample, SamplerError> {
        // Start with a default sample
        let mut builder = ProgressSample::builder();

        // Sample CPU time
        if self.config.sample_cpu {
            match self.cpu_sampler.sample(pid) {
                Ok(cpu_sample) => {
                    builder = builder.cpu_time_us(cpu_sample.total_us);
                }
                Err(cpu::CpuSampleError::ProcessNotFound(pid)) => {
                    return Err(SamplerError::ProcessNotFound(pid));
                }
                Err(cpu::CpuSampleError::PermissionDenied(msg)) => {
                    return Err(SamplerError::PermissionDenied(msg));
                }
                Err(_) => {
                    // Graceful degradation for other errors
                }
            }
        }

        // Sample I/O bytes (graceful degradation on permission denied)
        if self.config.sample_io {
            match self.io_sampler.sample_or_zero(pid) {
                Ok(io_sample) => {
                    builder = builder.io_bytes(io_sample.total_bytes);
                }
                Err(io::IoSampleError::ProcessNotFound(pid)) => {
                    return Err(SamplerError::ProcessNotFound(pid));
                }
                Err(_) => {
                    // Graceful degradation
                }
            }
            // Block-I/O wait time from delayacct (advisory: None when the
            // counter is unavailable, so analytics fall back to the I/O-bytes
            // ratio — see iowait.rs).
            builder = builder.io_wait_us(self.io_wait_sampler.sample_us(pid));
        }

        // Sample syscall activity
        if self.config.sample_syscalls {
            match self.syscall_sampler.sample(pid) {
                Ok(syscall_sample) => {
                    builder = builder.syscall_count(Some(syscall_sample.change_count));
                }
                Err(syscall::SyscallSampleError::ProcessNotFound(pid)) => {
                    return Err(SamplerError::ProcessNotFound(pid));
                }
                Err(_) => {
                    // Graceful degradation
                }
            }
        }

        // Sample network activity
        if self.config.sample_network {
            match self.network_sampler.sample(pid) {
                Ok(network_sample) => {
                    builder = builder.network_bytes(network_sample.total_queue_bytes);
                }
                Err(network::NetworkSampleError::ProcessNotFound(pid)) => {
                    return Err(SamplerError::ProcessNotFound(pid));
                }
                Err(_) => {
                    // Graceful degradation
                }
            }
        }

        // Poll file events and get stats
        let _ = self.poll_file_events();
        if let Some(file_stats) = self.file_change_stats() {
            builder = builder.file_changes_count(file_stats.total);
        }

        Ok(builder.build())
    }

    fn name(&self) -> &'static str {
        "LinuxProgressSampler"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_linux_sampler_config_default() {
        let config = LinuxSamplerConfig::default();
        assert!(config.watch_paths.is_empty());
        assert!(config.sample_cpu);
        assert!(config.sample_io);
        assert!(config.sample_syscalls);
        assert!(config.sample_network);
    }

    #[test]
    fn test_linux_sampler_config_builder() {
        let config = LinuxSamplerConfig::new().watch_path("/tmp").without_network();

        assert_eq!(config.watch_paths.len(), 1);
        assert!(config.sample_cpu);
        assert!(config.sample_io);
        assert!(config.sample_syscalls);
        assert!(!config.sample_network);
    }

    #[test]
    fn test_linux_sampler_config_cpu_only() {
        let config = LinuxSamplerConfig::cpu_only();
        assert!(config.watch_paths.is_empty());
        assert!(config.sample_cpu);
        assert!(!config.sample_io);
        assert!(!config.sample_syscalls);
        assert!(!config.sample_network);
    }

    #[test]
    fn test_linux_sampler_creation() {
        let sampler = LinuxProgressSampler::new();
        assert_eq!(sampler.name(), "LinuxProgressSampler");
    }

    #[test]
    fn test_linux_sampler_with_config() {
        let config = LinuxSamplerConfig::new().without_network();
        let sampler = LinuxProgressSampler::with_config(config);
        assert_eq!(sampler.name(), "LinuxProgressSampler");
    }

    /// Test sampling the current process.
    #[test]
    fn test_linux_sampler_self() {
        let sampler = LinuxProgressSampler::new();
        let pid = std::process::id();

        // Do some CPU work
        let mut sum: u64 = 0;
        for i in 0..100_000 {
            sum = sum.wrapping_add(i);
        }
        std::hint::black_box(sum);

        // Should be able to sample our own process
        let result = sampler.sample(pid);
        assert!(
            result.is_ok(),
            "Failed to sample own process: {:?}",
            result.err()
        );

        if let Ok(sample) = result {
            // CPU time might be 0 in very fast tests, but sample should have valid fields
            // (u64 is always non-negative, so just verify the sample was created)
            let _cpu_time = sample.cpu_time_us; // Just verify it exists
        }
    }

    #[test]
    fn test_linux_sampler_nonexistent_process() {
        let sampler = LinuxProgressSampler::new();
        let result = sampler.sample(u32::MAX - 1);
        assert!(
            matches!(result, Err(SamplerError::ProcessNotFound(_))),
            "Expected ProcessNotFound, got {:?}",
            result
        );
    }

    #[test]
    fn test_linux_sampler_with_file_watch() {
        let temp_dir = tempfile::tempdir();
        let temp_dir = match temp_dir {
            Ok(d) => d,
            Err(_) => return,
        };

        let config = LinuxSamplerConfig::new().watch_path(temp_dir.path());
        let sampler = LinuxProgressSampler::with_config(config);

        // Create a file in the watched directory
        let test_file = temp_dir.path().join("test.txt");
        let _ = std::fs::write(&test_file, "hello");

        // Give inotify a moment
        std::thread::sleep(std::time::Duration::from_millis(50));

        // Poll events
        let events = sampler.poll_file_events();

        // We should have at least one event
        let stats = sampler.file_change_stats();
        assert!(stats.is_some());

        // Sample should include file changes
        let pid = std::process::id();
        let result = sampler.sample(pid);
        assert!(result.is_ok());

        // The sample should have file changes count
        if let Ok(sample) = result {
            // We can't guarantee the exact count due to timing, but should have some
            assert!(sample.file_changes_count >= events);
        }
    }

    #[test]
    fn test_linux_sampler_add_watch() {
        let sampler = LinuxProgressSampler::new();

        let temp_dir = tempfile::tempdir();
        let temp_dir = match temp_dir {
            Ok(d) => d,
            Err(_) => return,
        };

        // Add a watch dynamically
        let result = sampler.add_watch(temp_dir.path());
        assert!(result.is_ok(), "Failed to add watch: {:?}", result.err());

        // Should have file stats now
        let stats = sampler.file_change_stats();
        assert!(stats.is_some());
    }

    #[test]
    fn test_linux_sampler_reset_file_stats() {
        let temp_dir = tempfile::tempdir();
        let temp_dir = match temp_dir {
            Ok(d) => d,
            Err(_) => return,
        };

        let config = LinuxSamplerConfig::new().watch_path(temp_dir.path());
        let sampler = LinuxProgressSampler::with_config(config);

        // Create a file
        let test_file = temp_dir.path().join("test.txt");
        let _ = std::fs::write(&test_file, "hello");

        std::thread::sleep(std::time::Duration::from_millis(50));
        let _ = sampler.poll_file_events();

        // Stats should be non-zero
        if let Some(stats) = sampler.file_change_stats() {
            assert!(stats.total > 0);
        }

        // Reset
        sampler.reset_file_stats();

        // Stats should be zero
        if let Some(stats) = sampler.file_change_stats() {
            assert!(stats.is_zero());
        }
    }

    #[test]
    fn test_linux_sampler_cpu_only_config() {
        let config = LinuxSamplerConfig::cpu_only();
        let sampler = LinuxProgressSampler::with_config(config);
        let pid = std::process::id();

        let result = sampler.sample(pid);
        assert!(result.is_ok());

        // Should have CPU time but possibly zeros for other metrics
        // (since they're not sampled but default to 0)
        if let Ok(sample) = result {
            // CPU time should be present (sampled)
            // Other metrics should be 0 (not sampled)
            assert_eq!(sample.io_bytes, 0);
            assert_eq!(sample.network_bytes, 0);
            assert_eq!(sample.syscall_count, None);
        }
    }
}
