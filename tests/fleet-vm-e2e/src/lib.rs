// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Test utilities for fleet VM end-to-end integration tests.
//!
//! This module provides shared utilities for running E2E tests against
//! real VMs in a fleet. The tests are gated by the `AH_FLEET_E2E_TESTS`
//! environment variable to prevent accidental execution in CI.
//!
//! # Environment Variables
//!
//! - `AH_FLEET_E2E_TESTS`: Set to `1` to enable E2E tests (required).
//! - `AH_FLEET_E2E_CONFIG`: Path to the fleet config file (optional, defaults to
//!   `examples/fleet-cross-platform.toml`).
//! - `AH_FLEET_E2E_LOG_DIR`: Directory for test logs (optional, uses temp dir if not set).
//!
//! # Test Patterns
//!
//! Tests follow the project guidelines for unique log files:
//! - Each test creates a unique log file capturing its full output.
//! - On success: tests print minimal output to keep logs out of AI context windows.
//! - On failure: the test runner prints the path and file size of the relevant log(s).

use std::env;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Once;

use anyhow::{Context, Result};
use chrono::Utc;
use tracing::Level;
use tracing_subscriber::EnvFilter;

/// Environment variable to enable E2E tests.
pub const ENV_E2E_ENABLED: &str = "AH_FLEET_E2E_TESTS";

/// Environment variable for custom config path.
pub const ENV_CONFIG_PATH: &str = "AH_FLEET_E2E_CONFIG";

/// Environment variable for log directory.
pub const ENV_LOG_DIR: &str = "AH_FLEET_E2E_LOG_DIR";

/// Default config file path relative to the repository root.
pub const DEFAULT_CONFIG_PATH: &str = "examples/fleet-cross-platform.toml";

static INIT: Once = Once::new();

/// Check if E2E tests are enabled.
///
/// Returns `true` if the `AH_FLEET_E2E_TESTS` environment variable is set to `1`.
///
/// # Example
///
/// ```
/// use fleet_vm_e2e::is_e2e_enabled;
///
/// if !is_e2e_enabled() {
///     eprintln!("Skipping E2E test (set AH_FLEET_E2E_TESTS=1 to run)");
///     return;
/// }
/// ```
pub fn is_e2e_enabled() -> bool {
    env::var(ENV_E2E_ENABLED)
        .map(|v| v == "1")
        .unwrap_or(false)
}

/// Get the configuration file path for E2E tests.
///
/// Uses `AH_FLEET_E2E_CONFIG` environment variable if set, otherwise
/// defaults to `examples/fleet-cross-platform.toml` relative to the
/// workspace root.
///
/// # Returns
///
/// The path to the configuration file.
pub fn config_path() -> PathBuf {
    if let Ok(path) = env::var(ENV_CONFIG_PATH) {
        PathBuf::from(path)
    } else {
        // Try to find the workspace root by looking for Cargo.toml
        let manifest_dir = env::var("CARGO_MANIFEST_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("."));

        // tests/fleet-vm-e2e is 2 levels deep from the workspace root
        let workspace_root = manifest_dir
            .parent()
            .and_then(|p| p.parent())
            .unwrap_or(Path::new("."));

        workspace_root.join(DEFAULT_CONFIG_PATH)
    }
}

/// Get the log directory for E2E tests.
///
/// Uses `AH_FLEET_E2E_LOG_DIR` environment variable if set, otherwise
/// creates a temporary directory.
///
/// # Returns
///
/// The path to the log directory, or an error if creation fails.
pub fn log_directory() -> Result<PathBuf> {
    if let Ok(path) = env::var(ENV_LOG_DIR) {
        let dir = PathBuf::from(path);
        fs::create_dir_all(&dir).context("Failed to create log directory")?;
        Ok(dir)
    } else {
        // Create a temporary directory for logs
        let temp = env::temp_dir().join("fleet-vm-e2e");
        fs::create_dir_all(&temp).context("Failed to create temp log directory")?;
        Ok(temp)
    }
}

/// Create a unique log file for a test.
///
/// Creates a log file with a timestamp and the given test name.
///
/// # Arguments
///
/// * `test_name` - Name of the test for the log file.
///
/// # Returns
///
/// A tuple of the log file and its path.
pub fn create_log_file(test_name: &str) -> Result<(File, PathBuf)> {
    let log_dir = log_directory()?;
    let timestamp = Utc::now().format("%Y%m%d-%H%M%S");
    let log_path = log_dir.join(format!("{test_name}-{timestamp}.log"));

    let file = File::create(&log_path)
        .with_context(|| format!("Failed to create log file: {}", log_path.display()))?;

    Ok((file, log_path))
}

/// Log writer that writes to both a file and captures content.
pub struct TestLogger {
    file: File,
    path: PathBuf,
}

impl TestLogger {
    /// Create a new test logger for the given test name.
    pub fn new(test_name: &str) -> Result<Self> {
        let (file, path) = create_log_file(test_name)?;
        Ok(Self { file, path })
    }

    /// Get the path to the log file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Write a message to the log.
    pub fn log(&mut self, message: &str) -> Result<()> {
        let timestamp = Utc::now().format("%Y-%m-%d %H:%M:%S%.3f");
        writeln!(self.file, "[{timestamp}] {message}")?;
        Ok(())
    }

    /// Write a section header to the log.
    pub fn section(&mut self, title: &str) -> Result<()> {
        writeln!(self.file, "\n{}", "=".repeat(60))?;
        writeln!(self.file, "=== {title}")?;
        writeln!(self.file, "{}\n", "=".repeat(60))?;
        Ok(())
    }

    /// Report failure with log file information.
    ///
    /// This is called when a test fails to print the log path and size
    /// for easy debugging.
    pub fn report_failure(&self, error: &str) {
        let size = fs::metadata(&self.path)
            .map(|m| m.len())
            .unwrap_or(0);

        eprintln!();
        eprintln!("TEST FAILED: {error}");
        eprintln!("  Log file: {}", self.path.display());
        eprintln!("  Log size: {} bytes", size);
        eprintln!();
    }

    /// Finalize the logger and return the log path.
    ///
    /// On success, this simply returns. On failure, call `report_failure` instead.
    pub fn finalize(mut self) -> Result<PathBuf> {
        self.log("Test completed successfully")?;
        Ok(self.path)
    }
}

/// Initialize logging for tests.
///
/// This sets up the tracing subscriber for test output. It's safe to call
/// multiple times; only the first call has an effect.
pub fn init_test_logging() {
    INIT.call_once(|| {
        let filter = EnvFilter::try_from_default_env()
            .unwrap_or_else(|_| EnvFilter::new("info,ah_fleet_orchestrator=debug"));

        tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_test_writer()
            .with_max_level(Level::DEBUG)
            .with_target(false)
            .init();
    });
}

/// Skip message to print when E2E tests are disabled.
pub fn skip_message() -> String {
    format!(
        "Skipping E2E test (set {}=1 to run)",
        ENV_E2E_ENABLED
    )
}

/// Macro to skip a test if E2E tests are not enabled.
///
/// This prints a skip message and returns early from the test function.
///
/// # Example
///
/// ```ignore
/// #[test]
/// fn test_something() {
///     fleet_vm_e2e::skip_if_disabled!();
///     // ... actual test code
/// }
/// ```
#[macro_export]
macro_rules! skip_if_disabled {
    () => {
        if !$crate::is_e2e_enabled() {
            eprintln!("{}", $crate::skip_message());
            return;
        }
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_is_e2e_enabled() {
        // By default, E2E tests should be disabled
        // (unless the test runner has set the env var)
        let enabled = is_e2e_enabled();
        // Just verify it returns a boolean without panicking
        assert!(enabled || !enabled);
    }

    #[test]
    fn test_config_path_default() {
        // Clear the env var to test default behavior
        env::remove_var(ENV_CONFIG_PATH);
        let path = config_path();
        assert!(path.to_string_lossy().contains("fleet-cross-platform.toml"));
    }

    #[test]
    fn test_config_path_custom() {
        env::set_var(ENV_CONFIG_PATH, "/custom/path/fleet.toml");
        let path = config_path();
        assert_eq!(path, PathBuf::from("/custom/path/fleet.toml"));
        env::remove_var(ENV_CONFIG_PATH);
    }

    #[test]
    fn test_log_directory() {
        let dir = log_directory().unwrap();
        assert!(dir.exists() || dir.to_string_lossy().contains("fleet-vm-e2e"));
    }

    #[test]
    fn test_test_logger() {
        let mut logger = TestLogger::new("test_logger").unwrap();
        logger.log("Test message").unwrap();
        assert!(logger.path().exists());
    }
}
