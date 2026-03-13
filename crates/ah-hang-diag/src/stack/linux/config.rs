// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Configuration for Linux stack sampling.
//!
//! This module provides the [`LinuxStackConfig`] struct which controls
//! how stack samples are collected from the Linux `/proc` filesystem.
//!
//! # Configuration Options
//!
//! - **use_proc_stack**: Whether to read `/proc/<pid>/stack` for kernel stack traces
//! - **resolve_symbols**: Whether to attempt symbol resolution using `/proc/<pid>/maps`
//! - **max_frames**: Maximum number of frames to capture per thread
//!
//! # Default Behavior
//!
//! By default, the sampler:
//! - Reads kernel stacks from `/proc/<pid>/stack`
//! - Attempts to resolve symbols from `/proc/<pid>/maps`
//! - Captures up to 64 frames per thread
//!
//! # Example
//!
//! ```
//! use ah_hang_diag::stack::linux::LinuxStackConfig;
//!
//! // Default configuration
//! let config = LinuxStackConfig::default();
//!
//! // Quick sampling without symbol resolution
//! let quick = LinuxStackConfig::quick();
//!
//! // Custom configuration
//! let custom = LinuxStackConfig::builder()
//!     .use_proc_stack(true)
//!     .resolve_symbols(false)
//!     .max_frames(32)
//!     .build();
//! ```

/// Maximum number of frames to capture per thread by default.
///
/// This value balances completeness with performance. Most useful stack
/// information is in the top frames, and deep stacks are rare in practice.
pub const DEFAULT_MAX_FRAMES: usize = 64;

/// Configuration for the Linux stack sampler.
///
/// This struct controls how stack samples are collected from the Linux
/// `/proc` filesystem. It allows tuning the trade-off between completeness
/// and performance.
///
/// # Thread Safety
///
/// `LinuxStackConfig` is `Clone` and can be safely shared across threads.
///
/// # Example
///
/// ```
/// use ah_hang_diag::stack::linux::LinuxStackConfig;
///
/// let config = LinuxStackConfig::default();
/// assert!(config.use_proc_stack);
/// assert!(config.resolve_symbols);
/// assert_eq!(config.max_frames, 64);
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinuxStackConfig {
    /// Whether to read kernel stack traces from `/proc/<pid>/stack`.
    ///
    /// When enabled, the sampler reads the kernel stack trace which shows
    /// where the thread is blocked in the kernel. This is useful for detecting:
    /// - Futex waits (deadlocks, lock contention)
    /// - I/O waits (file, network)
    /// - System call entry points
    ///
    /// Default: `true`
    ///
    /// # Permissions
    ///
    /// Reading `/proc/<pid>/stack` requires `CAP_SYS_PTRACE` or the same UID
    /// as the target process. The kernel's `ptrace_scope` setting may also
    /// restrict access.
    pub use_proc_stack: bool,

    /// Whether to attempt symbol resolution using `/proc/<pid>/maps`.
    ///
    /// When enabled, the sampler reads `/proc/<pid>/maps` to map addresses
    /// to module names. This helps identify which library or executable
    /// contains each stack frame.
    ///
    /// Default: `true`
    ///
    /// # Performance Note
    ///
    /// Symbol resolution adds overhead by reading and parsing the maps file.
    /// For quick sampling, consider disabling this option.
    pub resolve_symbols: bool,

    /// Maximum number of frames to capture per thread.
    ///
    /// Stack traces deeper than this limit are truncated, keeping the top
    /// (most recent) frames. Most useful diagnostic information is in the
    /// top frames where the actual blocking occurs.
    ///
    /// Default: `64`
    ///
    /// # Recommendations
    ///
    /// - For quick diagnosis: 16-32 frames
    /// - For detailed analysis: 64-128 frames
    /// - For full stacks: 256+ frames (rarely needed)
    pub max_frames: usize,
}

impl LinuxStackConfig {
    /// Creates a new configuration with default values.
    ///
    /// This is equivalent to `LinuxStackConfig::default()`.
    ///
    /// # Example
    ///
    /// ```
    /// use ah_hang_diag::stack::linux::LinuxStackConfig;
    ///
    /// let config = LinuxStackConfig::new();
    /// assert!(config.use_proc_stack);
    /// ```
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a configuration optimized for quick sampling.
    ///
    /// This configuration:
    /// - Enables `/proc/<pid>/stack` reading
    /// - Disables symbol resolution for faster operation
    /// - Limits frames to 32 for reduced processing
    ///
    /// # Use Case
    ///
    /// Use this configuration when you need rapid stack sampling,
    /// such as during L0/L1 diagnosis where time budget is limited.
    ///
    /// # Example
    ///
    /// ```
    /// use ah_hang_diag::stack::linux::LinuxStackConfig;
    ///
    /// let config = LinuxStackConfig::quick();
    /// assert!(!config.resolve_symbols);
    /// assert_eq!(config.max_frames, 32);
    /// ```
    pub fn quick() -> Self {
        Self {
            use_proc_stack: true,
            resolve_symbols: false,
            max_frames: 32,
        }
    }

    /// Creates a configuration for comprehensive sampling.
    ///
    /// This configuration:
    /// - Enables all data collection options
    /// - Captures up to 128 frames for deep stack traces
    ///
    /// # Use Case
    ///
    /// Use this configuration when you need detailed stack information,
    /// such as during L2 diagnosis where more time is available.
    ///
    /// # Example
    ///
    /// ```
    /// use ah_hang_diag::stack::linux::LinuxStackConfig;
    ///
    /// let config = LinuxStackConfig::comprehensive();
    /// assert!(config.resolve_symbols);
    /// assert_eq!(config.max_frames, 128);
    /// ```
    pub fn comprehensive() -> Self {
        Self {
            use_proc_stack: true,
            resolve_symbols: true,
            max_frames: 128,
        }
    }

    /// Creates a builder for custom configuration.
    ///
    /// # Example
    ///
    /// ```
    /// use ah_hang_diag::stack::linux::LinuxStackConfig;
    ///
    /// let config = LinuxStackConfig::builder()
    ///     .use_proc_stack(true)
    ///     .resolve_symbols(false)
    ///     .max_frames(16)
    ///     .build();
    ///
    /// assert!(!config.resolve_symbols);
    /// assert_eq!(config.max_frames, 16);
    /// ```
    pub fn builder() -> LinuxStackConfigBuilder {
        LinuxStackConfigBuilder::new()
    }
}

impl Default for LinuxStackConfig {
    fn default() -> Self {
        Self {
            use_proc_stack: true,
            resolve_symbols: true,
            max_frames: DEFAULT_MAX_FRAMES,
        }
    }
}

/// Builder for [`LinuxStackConfig`].
///
/// Provides a fluent API for constructing configuration with custom values.
///
/// # Example
///
/// ```
/// use ah_hang_diag::stack::linux::LinuxStackConfig;
///
/// let config = LinuxStackConfig::builder()
///     .use_proc_stack(true)
///     .resolve_symbols(false)
///     .max_frames(48)
///     .build();
/// ```
#[derive(Debug, Clone)]
pub struct LinuxStackConfigBuilder {
    config: LinuxStackConfig,
}

impl LinuxStackConfigBuilder {
    /// Creates a new builder with default values.
    pub fn new() -> Self {
        Self {
            config: LinuxStackConfig::default(),
        }
    }

    /// Sets whether to use `/proc/<pid>/stack` for kernel stack traces.
    ///
    /// Default: `true`
    pub fn use_proc_stack(mut self, value: bool) -> Self {
        self.config.use_proc_stack = value;
        self
    }

    /// Sets whether to attempt symbol resolution.
    ///
    /// Default: `true`
    pub fn resolve_symbols(mut self, value: bool) -> Self {
        self.config.resolve_symbols = value;
        self
    }

    /// Sets the maximum number of frames to capture per thread.
    ///
    /// Default: `64`
    pub fn max_frames(mut self, value: usize) -> Self {
        self.config.max_frames = value;
        self
    }

    /// Builds the configuration.
    pub fn build(self) -> LinuxStackConfig {
        self.config
    }
}

impl Default for LinuxStackConfigBuilder {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_default_config() {
        let config = LinuxStackConfig::default();
        assert!(config.use_proc_stack);
        assert!(config.resolve_symbols);
        assert_eq!(config.max_frames, DEFAULT_MAX_FRAMES);
    }

    #[test]
    fn test_new_equals_default() {
        let config1 = LinuxStackConfig::new();
        let config2 = LinuxStackConfig::default();
        assert_eq!(config1, config2);
    }

    #[test]
    fn test_quick_config() {
        let config = LinuxStackConfig::quick();
        assert!(config.use_proc_stack);
        assert!(!config.resolve_symbols);
        assert_eq!(config.max_frames, 32);
    }

    #[test]
    fn test_comprehensive_config() {
        let config = LinuxStackConfig::comprehensive();
        assert!(config.use_proc_stack);
        assert!(config.resolve_symbols);
        assert_eq!(config.max_frames, 128);
    }

    #[test]
    fn test_builder() {
        let config = LinuxStackConfig::builder()
            .use_proc_stack(false)
            .resolve_symbols(true)
            .max_frames(100)
            .build();

        assert!(!config.use_proc_stack);
        assert!(config.resolve_symbols);
        assert_eq!(config.max_frames, 100);
    }

    #[test]
    fn test_builder_default() {
        let config = LinuxStackConfigBuilder::default().build();
        assert_eq!(config, LinuxStackConfig::default());
    }

    #[test]
    fn test_builder_chaining() {
        let config = LinuxStackConfig::builder()
            .use_proc_stack(true)
            .use_proc_stack(false) // Override previous
            .build();

        assert!(!config.use_proc_stack);
    }

    #[test]
    fn test_config_clone() {
        let config1 = LinuxStackConfig::quick();
        let config2 = config1.clone();
        assert_eq!(config1, config2);
    }

    #[test]
    fn test_config_debug() {
        let config = LinuxStackConfig::default();
        let debug_str = format!("{:?}", config);
        assert!(debug_str.contains("LinuxStackConfig"));
        assert!(debug_str.contains("use_proc_stack"));
    }
}
