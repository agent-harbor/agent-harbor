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
//! - **I/O bytes** (`io.rs`): Read/write bytes from `/proc/[pid]/io`, plus
//!   writes to tmpfs files, which that file does not charge, from the
//!   positions of the process's writable tmpfs descriptors (`tmpfs_writes.rs`,
//!   which also lists the tmpfs files themselves for callers that count each
//!   file once across processes)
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
pub mod tmpfs_writes;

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
pub use tmpfs_writes::{OpenTmpfsFile, TmpfsFileScan, TmpfsWriteTracker};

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
    /// Writes to tmpfs files, which `io_sampler`'s `write_bytes` misses.
    tmpfs_writes: TmpfsWriteTracker,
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
            tmpfs_writes: TmpfsWriteTracker::new(),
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
                    // `write_bytes` is never charged for a tmpfs file, so
                    // those writes are measured from the descriptors and
                    // added; only file writes are, never pipes, terminals or
                    // sockets (see `tmpfs_writes.rs`).
                    let tmpfs = self.tmpfs_writes.sample(pid).unwrap_or(0);
                    builder = builder.io_bytes(io_sample.total_bytes.saturating_add(tmpfs));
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

        // Sample network activity.
        //
        // `ProgressSample::network_bytes` is a **transferred**-bytes counter:
        // the scorer accumulates the rise between two samples and reads it as
        // work the process did (`ScoringConfig::network_bytes_weight`, 0.20 —
        // the third heaviest signal there is). What
        // `NetworkBytesSample::total_queue_bytes` reports is not that. It is a
        // *level*: how many bytes are sitting in this process's socket queues
        // right now, which `network.rs` itself warns goes down as well as up.
        // Worse, for a receive queue it is the inverse of progress — bytes
        // queued are bytes the process has **not** read.
        //
        // Feeding the level in as if it were a counter made a completely idle
        // process read as progressing: a few bytes landing in any socket of
        // the tree scored ~0.09, past the `stuck_threshold`
        // (`progress_threshold * 0.5` = 0.05) at which a diagnosis extends the
        // deadline instead of concluding. `hang_stdin_block` — which does
        // nothing but block on a tty read — was concluded "making progress"
        // in 6 runs of 6 on `gpu-server-001` before Agent Notification
        // Channel M13's ladder fixes and 2 in 3 after them (nothing in this
        // reading is a ladder level), with an evidence line reading "forward
        // progress … 0 ms CPU, 0 system calls, 0 bytes of file I/O, 0 bytes
        // of output", because none of the four metrics
        // `ProgressTracker::describe` prints was what scored.
        //
        // Linux exposes no per-process counter of bytes transferred (the
        // per-socket ones are not attributable to a pid without `sock_diag`
        // accounting the kernel does not keep), which is the same answer macOS
        // gives — `progress::macos` documents `network_bytes` as "not
        // available; always 0". So this reports none either, and the sample is
        // taken only for what it can honestly answer: whether the process is
        // still there.
        if self.config.sample_network {
            match self.network_sampler.sample(pid) {
                Ok(_) => {}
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

    /// A socket queue that is **filling up** is not forward progress, and
    /// must never reach the progress score as if it were.
    ///
    /// `ProgressSample::network_bytes` is a transferred-bytes counter the
    /// scorer accumulates the rise of; `total_queue_bytes` is a level, and
    /// for a receive queue it is the inverse of progress — those are bytes
    /// the process has not read. Wiring the one into the other made an
    /// entirely idle process score past the threshold at which a diagnosis
    /// extends the deadline instead of concluding, which is how
    /// `hang_stdin_block` was intermittently concluded "progressing".
    ///
    /// The test holds a connection with unread bytes in it so the queue is
    /// provably not empty — asserted through the network sampler itself, so
    /// this cannot pass by there being nothing to see.
    #[test]
    fn a_filling_socket_queue_is_not_reported_as_progress() {
        use std::io::Write as _;

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind a loopback port");
        let address = listener.local_addr().expect("the bound address");
        let mut client = std::net::TcpStream::connect(address).expect("connect to it");
        // Accepted and then deliberately never read from, so what we write
        // stays queued.
        let _accepted = listener.accept().expect("accept").0;
        client.write_all(&[0u8; 4096]).expect("write into the queue");
        client.flush().expect("flush");

        let pid = std::process::id();
        let queued = network::NetworkSampler::new().sample(pid).expect("sample our own sockets");
        assert!(
            queued.total_queue_bytes > 0,
            "this test needs bytes actually sitting in a socket queue to mean anything: \
             {queued:?}"
        );

        let sampler = LinuxProgressSampler::new();
        let sample = sampler.sample(pid).expect("sample our own progress");
        assert_eq!(
            sample.network_bytes, 0,
            "{} bytes queued in our sockets must not be reported as network progress: \
             {sample:?}",
            queued.total_queue_bytes
        );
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

    /// `LinuxSamplerConfig::without_cpu` "Disables CPU sampling", and only
    /// that: chained after other builder calls it keeps the directory they
    /// added and the source they turned off, and a sampler built with it
    /// reports no CPU time for a process that has used some.
    #[test]
    fn without_cpu_disables_cpu_sampling_and_keeps_the_rest_of_the_configuration() {
        let config = LinuxSamplerConfig::new().watch_path("/tmp").without_network().without_cpu();
        assert!(
            !config.sample_cpu,
            "without_cpu disables CPU sampling: {config:?}"
        );
        assert_eq!(
            config.watch_paths,
            vec![PathBuf::from("/tmp")],
            "the directory added before without_cpu is still watched"
        );
        assert!(
            config.sample_io && config.sample_syscalls && !config.sample_network,
            "without_cpu leaves the other sources as they were: {config:?}"
        );

        // Burn CPU until the kernel has charged this process for some, so a
        // sampler that read CPU time could not report zero. One clock tick of
        // CPU (10 ms at the usual 100 Hz) is enough; if none is charged within
        // 10 s, CPU accounting is broken and the test fails rather than spin
        // forever.
        let pid = std::process::id();
        let cpu = CpuSampler::new();
        let give_up = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let mut spin = 0_u64;
        while cpu.sample(pid).expect("read our own CPU time").total_us == 0 {
            assert!(
                std::time::Instant::now() < give_up,
                "no CPU time was charged to this process after 10 s of spinning"
            );
            for i in 0..100_000_u64 {
                spin = std::hint::black_box(spin.wrapping_add(i));
            }
        }
        // `cpu_only` turned every other source off, so with CPU off as well the
        // sampler reads nothing, whatever this host offers.
        let sampler =
            LinuxProgressSampler::with_config(LinuxSamplerConfig::cpu_only().without_cpu());
        let sample = sampler.sample(pid).expect("a sampler with nothing to read still samples");
        assert_eq!(
            sample.cpu_time_us, 0,
            "CPU time was not sampled: {sample:?}"
        );
    }
}
