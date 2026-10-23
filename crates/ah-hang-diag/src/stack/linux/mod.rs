// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Linux-specific stack sampling implementation.
//!
//! This module provides the [`LinuxStackSampler`] which reads kernel stack traces
//! from the Linux `/proc` filesystem. It enables detection of blocking conditions
//! such as futex waits, I/O blocks, and other kernel-level waits.
//!
//! # Architecture
//!
//! The implementation uses `/proc` filesystem interfaces:
//!
//! - `/proc/<pid>/stack`: Kernel stack trace showing where the thread is blocked
//! - `/proc/<pid>/task/`: Enumerate all threads in the process
//! - `/proc/<pid>/maps`: Memory mappings for symbol resolution (optional)
//!
//! # Advantages
//!
//! - **Simple**: No external dependencies or special permissions beyond basic procfs access
//! - **Reliable**: Works on any Linux system with `CONFIG_STACKTRACE` enabled
//! - **Fast**: Single file read per thread for stack capture
//!
//! # Limitations
//!
//! - **Kernel stacks only**: Shows where the thread is blocked in the kernel, not userspace
//! - **Permission required**: Needs `CAP_SYS_PTRACE` or same UID as target process
//! - **No userspace frames**: For userspace stacks, use perf_event or ptrace
//!
//! # Use Cases
//!
//! The kernel stack is particularly useful for detecting:
//!
//! - **Futex waits**: `futex_wait` in stack indicates lock contention or deadlock
//! - **I/O waits**: `schedule` from read/write syscalls indicates I/O blocking
//! - **Busy loops**: Stack changes rapidly between samples (thread is running)
//!
//! # Example
//!
//! ```no_run
//! use ah_hang_diag::stack::linux::{LinuxStackSampler, LinuxStackConfig};
//!
//! let config = LinuxStackConfig::default();
//! let sampler = LinuxStackSampler::new(config);
//!
//! let pid = std::process::id();
//!
//! // Sample a single thread
//! match sampler.sample(pid) {
//!     Ok(sample) => {
//!         if sample.has_futex_wait() {
//!             // Thread is blocked on a futex (lock contention)
//!         }
//!     }
//!     Err(e) => {
//!         // Handle sampling error
//!     }
//! }
//!
//! // Sample all threads
//! match sampler.sample_all_threads(pid) {
//!     Ok(samples) => {
//!         for sample in samples {
//!             // Analyze each thread's stack
//!         }
//!     }
//!     Err(e) => {
//!         // Handle error
//!     }
//! }
//! ```
//!
//! # References
//!
//! - `/proc/<pid>/stack`: <https://man7.org/linux/man-pages/man5/proc.5.html>
//! - Kernel stack tracing: <https://www.kernel.org/doc/Documentation/trace/ftrace.txt>

#![deny(clippy::unwrap_used, clippy::expect_used)]

pub mod config;
pub mod error;
pub mod proc_maps;
pub mod proc_stack;

#[cfg(test)]
mod tests;

pub use config::{DEFAULT_MAX_FRAMES, LinuxStackConfig, LinuxStackConfigBuilder};
pub use error::StackSampleError;
pub use proc_maps::{MemoryMap, MemoryMapping, parse_proc_maps, read_proc_maps};
pub use proc_stack::{
    ProcStackFrame, can_read_stack, list_threads, parse_proc_stack, read_proc_stack,
    read_thread_stack,
};

use crate::stack::{StackFrame, StackSample};

/// Linux stack sampler using the `/proc` filesystem.
///
/// This sampler reads kernel stack traces from `/proc/<pid>/stack` to determine
/// where threads are blocked in the kernel. It's useful for detecting deadlocks,
/// lock contention, and I/O waits.
///
/// # Thread Safety
///
/// `LinuxStackSampler` is `Clone` and `Send + Sync`, making it safe to use
/// from multiple threads.
///
/// # Example
///
/// ```no_run
/// use ah_hang_diag::stack::linux::{LinuxStackSampler, LinuxStackConfig};
///
/// // Create with default configuration
/// let sampler = LinuxStackSampler::with_defaults();
///
/// // Or with custom configuration
/// let sampler = LinuxStackSampler::new(LinuxStackConfig::quick());
///
/// // Sample a process
/// let pid = std::process::id();
/// if let Ok(sample) = sampler.sample(pid) {
///     // Analyze the sample
/// }
/// ```
#[derive(Debug, Clone)]
pub struct LinuxStackSampler {
    /// Configuration for stack sampling.
    config: LinuxStackConfig,
}

impl LinuxStackSampler {
    /// Creates a new stack sampler with the given configuration.
    ///
    /// # Arguments
    ///
    /// * `config` - Configuration controlling sampling behavior
    ///
    /// # Example
    ///
    /// ```
    /// use ah_hang_diag::stack::linux::{LinuxStackSampler, LinuxStackConfig};
    ///
    /// let config = LinuxStackConfig::quick();
    /// let sampler = LinuxStackSampler::new(config);
    /// ```
    pub fn new(config: LinuxStackConfig) -> Self {
        Self { config }
    }

    /// Creates a sampler with default configuration.
    ///
    /// This is equivalent to `LinuxStackSampler::new(LinuxStackConfig::default())`.
    ///
    /// # Example
    ///
    /// ```
    /// use ah_hang_diag::stack::linux::LinuxStackSampler;
    ///
    /// let sampler = LinuxStackSampler::with_defaults();
    /// ```
    pub fn with_defaults() -> Self {
        Self::new(LinuxStackConfig::default())
    }

    /// Creates a sampler optimized for quick sampling.
    ///
    /// This disables symbol resolution for faster operation.
    ///
    /// # Example
    ///
    /// ```
    /// use ah_hang_diag::stack::linux::LinuxStackSampler;
    ///
    /// let sampler = LinuxStackSampler::quick();
    /// ```
    pub fn quick() -> Self {
        Self::new(LinuxStackConfig::quick())
    }

    /// Creates a sampler for comprehensive analysis.
    ///
    /// This enables all data collection options and increases the
    /// maximum frame limit.
    ///
    /// # Example
    ///
    /// ```
    /// use ah_hang_diag::stack::linux::LinuxStackSampler;
    ///
    /// let sampler = LinuxStackSampler::comprehensive();
    /// ```
    pub fn comprehensive() -> Self {
        Self::new(LinuxStackConfig::comprehensive())
    }

    /// Returns a reference to the current configuration.
    pub fn config(&self) -> &LinuxStackConfig {
        &self.config
    }

    /// Samples the kernel stack of a process or thread.
    ///
    /// This reads `/proc/<pid>/stack` to capture the kernel stack trace.
    /// If the thread is running in userspace (not blocked in kernel),
    /// the stack will be empty.
    ///
    /// # Arguments
    ///
    /// * `pid` - The process ID (or thread ID) to sample
    ///
    /// # Returns
    ///
    /// A `StackSample` containing the kernel stack frames.
    ///
    /// # Errors
    ///
    /// - `StackSampleError::ProcessNotFound` - Process does not exist
    /// - `StackSampleError::PermissionDenied` - Cannot read stack file
    /// - `StackSampleError::IoError` - Other I/O errors
    ///
    /// # Example
    ///
    /// ```no_run
    /// use ah_hang_diag::stack::linux::LinuxStackSampler;
    ///
    /// let sampler = LinuxStackSampler::with_defaults();
    /// let pid = std::process::id();
    ///
    /// match sampler.sample(pid) {
    ///     Ok(sample) => {
    ///         if sample.has_futex_wait() {
    ///             // Thread is blocked on a lock
    ///         }
    ///     }
    ///     Err(e) => {
    ///         // Handle error
    ///     }
    /// }
    /// ```
    pub fn sample(&self, pid: u32) -> Result<StackSample, StackSampleError> {
        if !self.config.use_proc_stack {
            // If proc_stack is disabled, return an empty sample
            return Ok(StackSample::new(pid, Vec::new()));
        }

        // Read the kernel stack
        let proc_frames = read_proc_stack(pid)?;

        // Convert to StackFrame, applying max_frames limit
        let frames: Vec<StackFrame> = proc_frames
            .into_iter()
            .take(self.config.max_frames)
            .map(|pf| pf.to_stack_frame())
            .collect();

        Ok(StackSample::new(pid, frames))
    }

    /// Samples the kernel stack of a specific thread.
    ///
    /// This reads `/proc/<pid>/task/<tid>/stack` for per-thread stacks.
    ///
    /// # Arguments
    ///
    /// * `pid` - The process ID
    /// * `tid` - The thread ID
    ///
    /// # Returns
    ///
    /// A `StackSample` containing the kernel stack frames for the thread.
    ///
    /// # Errors
    ///
    /// Same as `sample`.
    pub fn sample_thread(&self, pid: u32, tid: u32) -> Result<StackSample, StackSampleError> {
        if !self.config.use_proc_stack {
            return Ok(StackSample::new(tid, Vec::new()));
        }

        let proc_frames = read_thread_stack(pid, tid)?;

        let frames: Vec<StackFrame> = proc_frames
            .into_iter()
            .take(self.config.max_frames)
            .map(|pf| pf.to_stack_frame())
            .collect();

        Ok(StackSample::new(tid, frames))
    }

    /// Samples all threads in a process.
    ///
    /// This enumerates threads via `/proc/<pid>/task/` and samples
    /// each one's kernel stack.
    ///
    /// # Arguments
    ///
    /// * `pid` - The process ID
    ///
    /// # Returns
    ///
    /// A vector of `StackSample`s, one per thread. The order is
    /// sorted by thread ID.
    ///
    /// # Errors
    ///
    /// - `StackSampleError::ProcessNotFound` - Process does not exist
    /// - `StackSampleError::PermissionDenied` - Cannot read task directory
    /// - `StackSampleError::IoError` - Other I/O errors
    ///
    /// # Note
    ///
    /// Individual thread sampling errors are silently ignored. If a
    /// thread exits between enumeration and sampling, it's simply
    /// not included in the results.
    ///
    /// # Example
    ///
    /// ```no_run
    /// use ah_hang_diag::stack::linux::LinuxStackSampler;
    ///
    /// let sampler = LinuxStackSampler::with_defaults();
    /// let pid = std::process::id();
    ///
    /// match sampler.sample_all_threads(pid) {
    ///     Ok(samples) => {
    ///         for sample in samples {
    ///             // Analyze each thread
    ///             if sample.has_futex_wait() {
    ///                 // This thread is blocked on a lock
    ///             }
    ///         }
    ///     }
    ///     Err(e) => {
    ///         // Handle error
    ///     }
    /// }
    /// ```
    pub fn sample_all_threads(&self, pid: u32) -> Result<Vec<StackSample>, StackSampleError> {
        // List all threads
        let tids = list_threads(pid)?;

        let mut samples = Vec::with_capacity(tids.len());

        for tid in tids {
            // Try to sample each thread, ignoring errors for individual threads
            // (they may have exited between listing and sampling)
            match self.sample_thread(pid, tid) {
                Ok(sample) => samples.push(sample),
                Err(StackSampleError::ProcessNotFound) => {
                    // Thread exited, skip it
                    continue;
                }
                Err(StackSampleError::PermissionDenied) => {
                    // Can't read this thread, skip it
                    continue;
                }
                Err(_) => {
                    // Other errors, skip this thread
                    continue;
                }
            }
        }

        Ok(samples)
    }

    /// Checks if stack sampling is available for a process.
    ///
    /// This verifies that we can actually **read** the process's stack
    /// file, not merely that it exists: the kernel creates it for every
    /// process of this user and refuses the read without `CAP_SYS_ADMIN`.
    ///
    /// # Arguments
    ///
    /// * `pid` - The process ID to check
    ///
    /// # Returns
    ///
    /// `true` if the stack file can be read.
    ///
    /// # Note
    ///
    /// This only checks file existence, not actual read permissions.
    /// The actual `sample` call may still fail with `PermissionDenied`.
    pub fn can_sample(&self, pid: u32) -> bool {
        can_read_stack(pid)
    }

    /// Reads memory mappings for symbol resolution.
    ///
    /// This reads `/proc/<pid>/maps` and returns a `MemoryMap` that can
    /// be used to look up addresses to module names.
    ///
    /// # Arguments
    ///
    /// * `pid` - The process ID
    ///
    /// # Returns
    ///
    /// A `MemoryMap` for address-to-module lookups.
    ///
    /// # Errors
    ///
    /// - `StackSampleError::ProcessNotFound` - Process does not exist
    /// - `StackSampleError::PermissionDenied` - Cannot read maps file
    /// - `StackSampleError::IoError` - Other I/O errors
    ///
    /// # Note
    ///
    /// Kernel stack frames (from `/proc/pid/stack`) are already annotated
    /// with kernel symbols. This method is primarily useful for userspace
    /// stack resolution, which requires additional tooling beyond what
    /// this module provides.
    pub fn read_maps(&self, pid: u32) -> Result<MemoryMap, StackSampleError> {
        read_proc_maps(pid)
    }
}

impl Default for LinuxStackSampler {
    fn default() -> Self {
        Self::with_defaults()
    }
}
