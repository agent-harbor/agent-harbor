// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Traits and configuration for network diagnosis.
//!
//! This module defines the [`NetworkClassifier`] trait that platform-specific
//! implementations must provide, and the [`NetworkDiagConfig`] configuration
//! structure.

use super::diagnostics::NetworkDiagnostics;
use super::error::NetworkDiagError;
use std::time::Duration;

/// Default maximum number of sockets to enumerate.
///
/// This limit prevents excessive memory usage and ensures diagnosis
/// completes in a reasonable time. Processes with more sockets than
/// this limit will have their socket list truncated.
pub const DEFAULT_MAX_ENTRIES: usize = 100;

/// Default time budget for network diagnosis.
///
/// This corresponds to the L3 diagnostic level (10 seconds) which is
/// appropriate for network diagnosis as it may require socket
/// enumeration, state inspection, and possibly waiting for state changes.
pub const DEFAULT_TIME_BUDGET_SECS: u64 = 5;

/// Configuration for network diagnosis operations.
///
/// This structure controls how network diagnosis is performed, including
/// resource limits and filtering options.
///
/// # Examples
///
/// ```
/// use ah_hang_diag::network::NetworkDiagConfig;
/// use std::time::Duration;
///
/// // Create default configuration
/// let config = NetworkDiagConfig::default();
///
/// // Create custom configuration
/// let custom_config = NetworkDiagConfig::new()
///     .with_max_entries(50)
///     .with_time_budget(Duration::from_secs(10))
///     .with_include_listen(false)
///     .with_include_time_wait(false);
/// ```
#[derive(Debug, Clone)]
pub struct NetworkDiagConfig {
    /// Maximum number of sockets to include in the result.
    ///
    /// When a process has more sockets than this limit, the result
    /// will be truncated. Priority is given to sockets that appear
    /// problematic (high retransmits, stuck states).
    ///
    /// Default: 100
    pub max_entries: usize,

    /// Maximum time to spend on network diagnosis.
    ///
    /// If the time budget is exceeded, partial results will be returned.
    ///
    /// Default: 5 seconds
    pub time_budget: Duration,

    /// Whether to include listening sockets in the result.
    ///
    /// Listening sockets are typically not indicative of hangs, so
    /// excluding them can reduce noise in the output.
    ///
    /// Default: true
    pub include_listen: bool,

    /// Whether to include TIME_WAIT sockets in the result.
    ///
    /// TIME_WAIT sockets are in a normal cleanup state and are
    /// typically not indicative of hangs. However, a large number
    /// of TIME_WAIT sockets may indicate connection churn.
    ///
    /// Default: true
    pub include_time_wait: bool,
}

impl NetworkDiagConfig {
    /// Creates a new configuration with default values.
    pub fn new() -> Self {
        Self::default()
    }

    /// Builder method to set the maximum entries.
    pub fn with_max_entries(mut self, max_entries: usize) -> Self {
        self.max_entries = max_entries;
        self
    }

    /// Builder method to set the time budget.
    pub fn with_time_budget(mut self, time_budget: Duration) -> Self {
        self.time_budget = time_budget;
        self
    }

    /// Builder method to set whether to include listening sockets.
    pub fn with_include_listen(mut self, include_listen: bool) -> Self {
        self.include_listen = include_listen;
        self
    }

    /// Builder method to set whether to include TIME_WAIT sockets.
    pub fn with_include_time_wait(mut self, include_time_wait: bool) -> Self {
        self.include_time_wait = include_time_wait;
        self
    }

    /// Creates a configuration optimized for quick diagnosis.
    ///
    /// This configuration uses a shorter time budget and excludes
    /// non-problematic socket states to minimize overhead.
    pub fn quick() -> Self {
        Self {
            max_entries: 50,
            time_budget: Duration::from_secs(2),
            include_listen: false,
            include_time_wait: false,
        }
    }

    /// Creates a configuration for comprehensive diagnosis.
    ///
    /// This configuration includes all sockets and uses a longer
    /// time budget for thorough analysis.
    pub fn comprehensive() -> Self {
        Self {
            max_entries: 500,
            time_budget: Duration::from_secs(10),
            include_listen: true,
            include_time_wait: true,
        }
    }
}

impl Default for NetworkDiagConfig {
    fn default() -> Self {
        Self {
            max_entries: DEFAULT_MAX_ENTRIES,
            time_budget: Duration::from_secs(DEFAULT_TIME_BUDGET_SECS),
            include_listen: true,
            include_time_wait: true,
        }
    }
}

/// Trait for platform-specific network diagnosis implementations.
///
/// Implementations of this trait provide the actual socket enumeration
/// and inspection logic for a specific platform (Linux, macOS, Windows).
///
/// # Thread Safety
///
/// Implementations must be `Send + Sync` because:
/// - Multiple diagnoses may run concurrently
/// - Diagnoses may be invoked from async contexts
/// - The classifier instance may be shared across threads
///
/// # Platform Implementations
///
/// - **Linux**: Uses `/proc/[pid]/fd` and `/proc/net/*` files (M18)
/// - **macOS**: Uses `lsof` or `libproc` APIs (M19)
/// - **Windows**: Uses Windows Socket API (M20)
///
/// # Examples
///
/// ```ignore
/// use ah_hang_diag::network::{NetworkClassifier, NetworkDiagConfig, NetworkDiagError};
///
/// fn check_sockets(classifier: &impl NetworkClassifier, pid: u32) {
///     match classifier.diagnose(pid) {
///         Ok(diagnostics) => {
///             println!("Found {} sockets", diagnostics.total_count);
///             for socket in diagnostics.stuck_sockets() {
///                 println!("Stuck socket: {}", socket.summary());
///             }
///         }
///         Err(NetworkDiagError::ProcessNotFound(_)) => {
///             println!("Process has exited");
///         }
///         Err(e) => {
///             println!("Error: {}", e);
///         }
///     }
/// }
/// ```
pub trait NetworkClassifier: Send + Sync {
    /// Diagnoses network sockets for the specified process.
    ///
    /// This method enumerates all sockets owned by the process and
    /// returns diagnostic information about their states.
    ///
    /// # Arguments
    ///
    /// * `pid` - The process ID to diagnose
    ///
    /// # Returns
    ///
    /// Returns a `NetworkDiagnostics` containing socket information.
    /// The result may be truncated if the process has more sockets
    /// than `max_entries()`.
    ///
    /// # Errors
    ///
    /// - `NetworkDiagError::ProcessNotFound` - The process does not exist
    /// - `NetworkDiagError::PermissionDenied` - Insufficient permissions
    /// - `NetworkDiagError::Timeout` - Time budget exceeded
    /// - `NetworkDiagError::IoError` - Error reading socket information
    /// - `NetworkDiagError::UnsupportedPlatform` - Platform not supported
    fn diagnose(&self, pid: u32) -> Result<NetworkDiagnostics, NetworkDiagError>;

    /// Returns the maximum number of sockets that will be enumerated.
    ///
    /// This corresponds to the `max_entries` configuration value.
    fn max_entries(&self) -> usize;

    /// Returns the time budget for diagnosis operations.
    ///
    /// This corresponds to the `time_budget` configuration value.
    fn time_budget(&self) -> Duration;

    /// Returns the current configuration.
    ///
    /// Default implementation constructs a config from `max_entries`
    /// and `time_budget`. Implementations may override this to provide
    /// the actual configuration object.
    fn config(&self) -> NetworkDiagConfig {
        NetworkDiagConfig {
            max_entries: self.max_entries(),
            time_budget: self.time_budget(),
            ..Default::default()
        }
    }
}

/// Extension trait providing additional network diagnosis utilities.
///
/// This trait is automatically implemented for all types that implement
/// `NetworkClassifier` and provides convenience methods.
pub trait NetworkClassifierExt: NetworkClassifier {
    /// Diagnoses sockets and returns only those that appear stuck.
    ///
    /// This is a convenience method that filters the full diagnostic
    /// result to only include problematic sockets.
    fn diagnose_stuck(&self, pid: u32) -> Result<Vec<super::SocketInfo>, NetworkDiagError> {
        let diagnostics = self.diagnose(pid)?;
        Ok(diagnostics.stuck_sockets().into_iter().cloned().collect())
    }

    /// Checks if a process has any stuck network sockets.
    ///
    /// Returns `Ok(true)` if stuck sockets are found, `Ok(false)` if not,
    /// or an error if diagnosis fails.
    fn has_stuck_sockets(&self, pid: u32) -> Result<bool, NetworkDiagError> {
        let diagnostics = self.diagnose(pid)?;
        Ok(diagnostics.has_network_hang())
    }
}

// Blanket implementation of NetworkClassifierExt for all NetworkClassifier types
impl<T: NetworkClassifier + ?Sized> NetworkClassifierExt for T {}
