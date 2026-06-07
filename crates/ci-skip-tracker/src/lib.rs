// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! # CI Skip Tracker
//!
//! A helper crate for tracking tests that are skipped in CI environments.
//! This provides a unified mechanism to:
//!
//! 1. Check if we're running in a CI environment
//! 2. Record skipped tests with reasons to a dedicated directory
//! 3. Enable CI workflows to collect and report all skipped tests
//!
//! ## Usage
//!
//! Use the [`skip_in_ci!`] macro at the beginning of tests that should be skipped in CI:
//!
//! ```ignore
//! use ci_skip_tracker::skip_in_ci;
//!
//! #[test]
//! fn test_that_requires_fuse() {
//!     skip_in_ci!("FUSE is not available in CI environment");
//!
//!     // Test code here...
//! }
//! ```
//!
//! For async tests, use [`skip_in_ci_async!`]:
//!
//! ```ignore
//! use ci_skip_tracker::skip_in_ci_async;
//!
//! #[tokio::test]
//! async fn test_async_fuse_operation() {
//!     skip_in_ci_async!("FUSE is not available in CI environment");
//!
//!     // Async test code here...
//! }
//! ```
//!
//! ## Output Format
//!
//! Skipped tests are recorded to files in the `.ci-skipped-tests/` directory at the
//! workspace root. Each test process writes to a file named after its PID. The format
//! is human-readable plain text:
//!
//! ```text
//! test_name | Skip reason here
//! another_test | Another reason
//! ```
//!
//! ## CI Integration
//!
//! The CI workflow should:
//! 1. Clean the `.ci-skipped-tests/` directory before running tests
//! 2. After tests complete, concatenate all files and post as a PR comment
//!
//! See `docs/contributors/how-to-skip-tests-in-CI.md` for detailed documentation.

use once_cell::sync::Lazy;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;

/// The directory name where skipped test records are stored, relative to the workspace root.
pub const SKIPPED_TESTS_DIR: &str = ".ci-skipped-tests";

/// Returns true if we're running in a CI environment.
///
/// This checks for the presence of the `CI` environment variable, which is set
/// by most CI systems including GitHub Actions, GitLab CI, CircleCI, etc.
///
/// **Claude Code carve-out.** Claude Code (Anthropic's CLI agent) exports
/// `CI=1` in the subprocess environment to suppress interactive prompts.
/// That signal is unrelated to the "this host genuinely lacks tmux/X11/network/
/// sudo so skip those tests" meaning that `skip_in_ci!` callers care about.
/// We detect Claude Code via its own `CLAUDECODE=1` marker and ignore the CI
/// var in that case. Real CI systems (GitHub Actions, GitLab CI, etc.) do not
/// set `CLAUDECODE`, so they continue to be detected.
#[inline]
pub fn is_ci() -> bool {
    if std::env::var("CLAUDECODE").is_ok() {
        return false;
    }
    std::env::var("CI").is_ok()
}

/// Returns the path to the skipped tests directory.
///
/// The directory is located at the workspace root. Detection priority:
/// 1. `CI_SKIP_TRACKER_WORKSPACE_ROOT` - explicitly set by Justfile for CI
/// 2. `CARGO_WORKSPACE_DIR` - set by cargo 1.62+ during builds
/// 3. Current working directory as fallback
pub fn skipped_tests_dir() -> PathBuf {
    // Try to find workspace root using environment variables or fallback to current dir.
    //
    // IMPORTANT: CI_SKIP_TRACKER_WORKSPACE_ROOT takes precedence because:
    // 1. It's explicitly set by the Justfile to the workspace root
    // 2. CARGO_WORKSPACE_DIR might not be passed to test binaries by nextest
    // 3. This ensures skip records are written to the expected location for CI artifact upload
    static WORKSPACE_ROOT: Lazy<PathBuf> = Lazy::new(|| {
        // First, check for our explicit environment variable (set by Justfile in CI)
        if let Ok(dir) = std::env::var("CI_SKIP_TRACKER_WORKSPACE_ROOT") {
            return PathBuf::from(dir);
        }

        // Fallback: try CARGO_WORKSPACE_DIR if available (cargo 1.62+)
        if let Ok(dir) = std::env::var("CARGO_WORKSPACE_DIR") {
            return PathBuf::from(dir);
        }

        // Last resort: use current directory (should work in most test scenarios)
        std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
    });

    WORKSPACE_ROOT.join(SKIPPED_TESTS_DIR)
}

/// Returns the path to the skip record file for the current process.
///
/// Each process gets its own file to avoid write contention between parallel tests.
pub fn skip_record_file() -> PathBuf {
    skipped_tests_dir().join(format!("{}.txt", std::process::id()))
}

/// Mutex to serialize writes within a single process (for multi-threaded test runners).
static WRITE_LOCK: Lazy<Mutex<()>> = Lazy::new(|| Mutex::new(()));

/// Records a skipped test to the skip record file.
///
/// This function is thread-safe and will create the necessary directories if they
/// don't exist. Multiple tests in the same process will append to the same file.
///
/// # Arguments
///
/// * `test_name` - The name of the test being skipped
/// * `reason` - The reason for skipping the test
///
/// # Errors
///
/// This function logs warnings via tracing if it fails to write the record,
/// but does not return an error to avoid disrupting test execution.
pub fn record_skipped_test(test_name: &str, reason: &str) {
    let _guard = WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let dir = skipped_tests_dir();

    if let Err(e) = fs::create_dir_all(&dir) {
        tracing::warn!(
            error = %e,
            dir = %dir.display(),
            "Failed to create skipped tests directory"
        );
        return;
    }

    let file_path = skip_record_file();
    let record = format!("{} | {}\n", test_name, reason);

    match OpenOptions::new().create(true).append(true).open(&file_path) {
        Ok(mut file) => {
            if let Err(e) = file.write_all(record.as_bytes()) {
                tracing::warn!(
                    error = %e,
                    file = %file_path.display(),
                    "Failed to write skip record"
                );
            }
        }
        Err(e) => {
            tracing::warn!(
                error = %e,
                file = %file_path.display(),
                "Failed to open skip record file"
            );
        }
    }
}

/// Cleans up the skipped tests directory.
///
/// This should be called before running tests to ensure a clean slate.
/// The Justfile test targets call this automatically.
///
/// # Errors
///
/// Returns an error if the directory exists but cannot be removed.
pub fn cleanup_skipped_tests_dir() -> std::io::Result<()> {
    let dir = skipped_tests_dir();
    if dir.exists() {
        fs::remove_dir_all(&dir)?;
    }
    Ok(())
}

/// Attempts to extract the current test name from the thread name.
///
/// Rust's test framework names threads after the test function, so we can
/// extract the test name from `std::thread::current().name()`.
///
/// Returns "unknown_test" if the thread name is not available.
pub fn current_test_name() -> String {
    std::thread::current()
        .name()
        .map(|s| s.to_string())
        .unwrap_or_else(|| "unknown_test".to_string())
}

/// Skips the current test if running in CI, recording the reason.
///
/// This macro should be placed at the beginning of a test function. If the `CI`
/// environment variable is set, it will:
///
/// 1. Log a warning message via tracing
/// 2. Record the skip to the `.ci-skipped-tests/` directory
/// 3. Return early from the test
///
/// # Example
///
/// ```ignore
/// use ci_skip_tracker::skip_in_ci;
///
/// #[test]
/// fn test_fuse_mount() {
///     skip_in_ci!("FUSE filesystem not available in CI");
///
///     // This code only runs when not in CI
///     mount_fuse_filesystem();
/// }
/// ```
///
/// # Note
///
/// For async tests, use [`skip_in_ci_async!`] instead.
#[macro_export]
macro_rules! skip_in_ci {
    ($reason:expr) => {
        if $crate::is_ci() {
            let test_name = $crate::current_test_name();
            tracing::warn!(
                test = %test_name,
                reason = $reason,
                "Skipping test in CI environment"
            );
            $crate::record_skipped_test(&test_name, $reason);
            return;
        }
    };
}

/// Skips the current async test if running in CI, recording the reason.
///
/// This is the async version of [`skip_in_ci!`]. It works the same way but
/// uses `return` without a value, which is appropriate for async test functions
/// that return `()`.
///
/// # Example
///
/// ```ignore
/// use ci_skip_tracker::skip_in_ci_async;
///
/// #[tokio::test]
/// async fn test_async_fuse_operation() {
///     skip_in_ci_async!("FUSE filesystem not available in CI");
///
///     // This code only runs when not in CI
///     async_mount_operation().await;
/// }
/// ```
#[macro_export]
macro_rules! skip_in_ci_async {
    ($reason:expr) => {
        if $crate::is_ci() {
            let test_name = $crate::current_test_name();
            tracing::warn!(
                test = %test_name,
                reason = $reason,
                "Skipping test in CI environment"
            );
            $crate::record_skipped_test(&test_name, $reason);
            return;
        }
    };
}

/// Skips the current test if running in CI, recording the reason.
/// Returns `Ok(())` for tests that return `Result`.
///
/// This variant is for tests with a `Result` return type.
///
/// # Example
///
/// ```ignore
/// use ci_skip_tracker::skip_in_ci_result;
///
/// #[test]
/// fn test_with_result() -> Result<(), Box<dyn std::error::Error>> {
///     skip_in_ci_result!("Feature not available in CI");
///
///     // Test code that returns Result
///     Ok(())
/// }
/// ```
#[macro_export]
macro_rules! skip_in_ci_result {
    ($reason:expr) => {
        if $crate::is_ci() {
            let test_name = $crate::current_test_name();
            tracing::warn!(
                test = %test_name,
                reason = $reason,
                "Skipping test in CI environment"
            );
            $crate::record_skipped_test(&test_name, $reason);
            return Ok(());
        }
    };
}

/// Unconditionally skips the current test, recording the reason.
///
/// Use this macro when you've already performed a check outside the macro
/// and determined the test should be skipped. This is the most flexible
/// skip mechanism.
///
/// # Example
///
/// ```ignore
/// use ci_skip_tracker::skip;
///
/// #[test]
/// fn test_with_custom_check() -> Result<(), Box<dyn std::error::Error>> {
///     if !some_complex_condition() {
///         skip!("Custom condition not met: feature X unavailable");
///     }
///
///     // Test code here
///     Ok(())
/// }
/// ```
///
/// # Note
///
/// This macro returns `Ok(())` for Result-returning tests. For tests that
/// return `()`, use the returned value or just let it return.
#[macro_export]
macro_rules! skip {
    ($reason:expr) => {{
        let test_name = $crate::current_test_name();
        tracing::warn!(
            test = %test_name,
            reason = $reason,
            "Skipping test"
        );
        $crate::record_skipped_test(&test_name, $reason);
        return Ok(());
    }};
}

/// Unconditionally skips the current test (for tests returning `()`).
///
/// Similar to [`skip!`] but for tests that don't return a Result.
#[macro_export]
macro_rules! skip_void {
    ($reason:expr) => {{
        let test_name = $crate::current_test_name();
        tracing::warn!(
            test = %test_name,
            reason = $reason,
            "Skipping test"
        );
        $crate::record_skipped_test(&test_name, $reason);
        return;
    }};
}

/// Skips the test if a required binary is not available in PATH.
///
/// This macro checks if the specified binary exists using `which::which()`.
/// If the binary is not found, it records the skip and returns early.
///
/// # Example
///
/// ```ignore
/// use ci_skip_tracker::skip_if_binary_unavailable;
///
/// #[tokio::test]
/// async fn e2e_opencode_test() -> Result<()> {
///     skip_if_binary_unavailable!("opencode-local", "OpenCode E2E tests require opencode-local");
///     skip_if_binary_unavailable!("llm-api-proxy", "E2E tests require llm-api-proxy");
///
///     // Test code that uses both binaries
///     Ok(())
/// }
/// ```
///
/// # Note
///
/// Requires the `which` crate as a dependency.
#[macro_export]
macro_rules! skip_if_binary_unavailable {
    ($binary:expr, $reason:expr) => {
        if which::which($binary).is_err() {
            let test_name = $crate::current_test_name();
            let full_reason = format!("{} (binary '{}' not in PATH)", $reason, $binary);
            tracing::warn!(
                test = %test_name,
                binary = $binary,
                reason = %full_reason,
                "Skipping test: required binary not available"
            );
            $crate::record_skipped_test(&test_name, &full_reason);
            return Ok(());
        }
    };
}

/// `()`-returning variant of [`skip_if_binary_unavailable!`].
///
/// Useful for `#[tokio::test]` / `#[test]` functions that return `()`
/// (the majority of integration tests in the workspace). Same shape as
/// [`skip_void_if_env_set!`] vs [`skip_if_env_set!`].
#[macro_export]
macro_rules! skip_void_if_binary_unavailable {
    ($binary:expr, $reason:expr) => {
        if which::which($binary).is_err() {
            let test_name = $crate::current_test_name();
            let full_reason = format!("{} (binary '{}' not in PATH)", $reason, $binary);
            tracing::warn!(
                test = %test_name,
                binary = $binary,
                reason = %full_reason,
                "Skipping test: required binary not available"
            );
            $crate::record_skipped_test(&test_name, &full_reason);
            return;
        }
    };
}

/// Skips the test if `env_var` is set to a non-empty value.
///
/// This is the companion to [`skip_if_binary_unavailable!`] for cases
/// where the test runner script (e.g. `scripts/run-test-suite.sh`)
/// detects an environmental incompatibility at suite startup and signals
/// it via an env variable, so individual tests can stay declarative
/// while still being properly tracked as skipped rather than silently
/// passing or failing.
///
/// The env-var value (if non-empty) is appended to the skip reason so
/// the tracker captures the precise diagnostic. The runner script
/// typically sets it to a short reason string (e.g. the exit code or
/// signal that proved the binary unusable).
///
/// # Example
///
/// ```ignore
/// use ci_skip_tracker::skip_if_env_set;
///
/// #[tokio::test]
/// async fn e2e_opencode_scenario() -> Result<()> {
///     skip_if_env_set!(
///         "AH_TEST_OPENCODE_INCOMPATIBLE",
///         "OpenCode binary is incompatible with host CPU"
///     );
///     // …
///     Ok(())
/// }
/// ```
#[macro_export]
macro_rules! skip_if_env_set {
    ($env_var:expr, $reason:expr) => {
        if let Some(detail) =
            std::env::var($env_var).ok().filter(|s| !s.is_empty())
        {
            let test_name = $crate::current_test_name();
            let full_reason =
                format!("{} ({}={})", $reason, $env_var, detail);
            tracing::warn!(
                test = %test_name,
                env = $env_var,
                reason = %full_reason,
                "Skipping test: gating env var set by test runner"
            );
            $crate::record_skipped_test(&test_name, &full_reason);
            return Ok(());
        }
    };
}

/// `()`-returning variant of [`skip_if_env_set!`].
#[macro_export]
macro_rules! skip_void_if_env_set {
    ($env_var:expr, $reason:expr) => {
        if let Some(detail) =
            std::env::var($env_var).ok().filter(|s| !s.is_empty())
        {
            let test_name = $crate::current_test_name();
            let full_reason =
                format!("{} ({}={})", $reason, $env_var, detail);
            tracing::warn!(
                test = %test_name,
                env = $env_var,
                reason = %full_reason,
                "Skipping test: gating env var set by test runner"
            );
            $crate::record_skipped_test(&test_name, &full_reason);
            return;
        }
    };
}

/// Skips the test if a required file or directory does not exist.
///
/// # Example
///
/// ```ignore
/// use ci_skip_tracker::skip_if_path_missing;
///
/// #[test]
/// fn test_with_scenario() -> Result<()> {
///     let scenario = PathBuf::from("scenarios/test.yaml");
///     skip_if_path_missing!(&scenario, "Test scenario file not found");
///
///     // Test code
///     Ok(())
/// }
/// ```
#[macro_export]
macro_rules! skip_if_path_missing {
    ($path:expr, $reason:expr) => {
        if !$path.exists() {
            let test_name = $crate::current_test_name();
            let full_reason = format!("{} (path '{}' does not exist)", $reason, $path.display());
            tracing::warn!(
                test = %test_name,
                path = %$path.display(),
                reason = %full_reason,
                "Skipping test: required path not found"
            );
            $crate::record_skipped_test(&test_name, &full_reason);
            return Ok(());
        }
    };
}

/// Returns true if Xvfb (X Virtual Framebuffer) is available and working.
///
/// This checks the `AH_XVFB_AVAILABLE` environment variable which is set by:
/// - `check-test-environment.sh` - performs an actual Xvfb smoke test
/// - `xvfb-run-test.sh` - sets it based on whether Xvfb can start
///
/// On non-Linux platforms, always returns false (Xvfb is Linux-only).
///
/// The smoke test verifies that Xvfb can actually start, not just that the binary
/// exists in PATH. This catches MicroVM and containerized environments where Xvfb
/// may be present but unable to function.
///
/// # Example
///
/// ```ignore
/// use ci_skip_tracker::{is_xvfb_available, skip_void};
///
/// #[test]
/// fn test_gui_rendering() {
///     if !is_xvfb_available() {
///         skip_void!("Xvfb not available - GUI tests require X11 display");
///     }
///
///     // Test code that requires Xvfb
/// }
/// ```
#[inline]
pub fn is_xvfb_available() -> bool {
    // Xvfb is Linux-only
    if cfg!(not(target_os = "linux")) {
        return false;
    }

    // Check environment variable (set by check-test-environment.sh or xvfb-run-test.sh)
    if let Ok(val) = std::env::var("AH_XVFB_AVAILABLE") {
        return val == "1";
    }

    // If env var is not set, assume Xvfb is not available
    // (tests should be run via xvfb-run-test.sh which sets the variable)
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::env;

    #[test]
    fn test_is_ci_when_not_set() {
        // Save and clear CI variable
        let original = env::var("CI").ok();
        env::remove_var("CI");

        assert!(!is_ci());

        // Restore
        if let Some(val) = original {
            env::set_var("CI", val);
        }
    }

    #[test]
    fn test_is_ci_when_set() {
        // Save original values
        let original_ci = env::var("CI").ok();
        let original_claudecode = env::var("CLAUDECODE").ok();
        // The carve-out must NOT be active for these assertions to mean what
        // they used to mean — make sure CLAUDECODE is clear regardless of how
        // the test runner was launched.
        env::remove_var("CLAUDECODE");

        env::set_var("CI", "true");
        assert!(is_ci());

        env::set_var("CI", "1");
        assert!(is_ci());

        env::set_var("CI", ""); // Empty but set
        assert!(is_ci());

        // Restore
        if let Some(val) = original_ci {
            env::set_var("CI", val);
        } else {
            env::remove_var("CI");
        }
        if let Some(val) = original_claudecode {
            env::set_var("CLAUDECODE", val);
        }
    }

    /// Regression: Claude Code (Anthropic's CLI agent) exports `CI=1` in its
    /// subprocess env, which previously triggered every `skip_in_ci!` gate
    /// silently and made local dev runs of CI-gated tests effectively no-ops.
    /// With the `CLAUDECODE=1` carve-out, `is_ci()` returns false in that
    /// environment so the tests actually run on the developer's machine.
    #[test]
    fn test_is_ci_ignores_ci_when_claudecode_is_set() {
        let original_ci = env::var("CI").ok();
        let original_claudecode = env::var("CLAUDECODE").ok();

        env::set_var("CLAUDECODE", "1");
        env::set_var("CI", "1");
        assert!(
            !is_ci(),
            "CLAUDECODE=1 must override CI=1 so dev-shell tests don't silently skip"
        );

        env::set_var("CI", "true");
        assert!(!is_ci(), "CLAUDECODE carve-out also covers CI=true");

        // Carve-out applies regardless of CLAUDECODE's exact value, matching
        // the upstream marker's semantics (presence, not value).
        env::set_var("CLAUDECODE", "");
        env::set_var("CI", "1");
        assert!(
            !is_ci(),
            "CLAUDECODE presence (even empty) wins the carve-out"
        );

        // Restore
        if let Some(val) = original_ci {
            env::set_var("CI", val);
        } else {
            env::remove_var("CI");
        }
        if let Some(val) = original_claudecode {
            env::set_var("CLAUDECODE", val);
        } else {
            env::remove_var("CLAUDECODE");
        }
    }

    /// Negative parity: a real CI env (GitHub Actions, etc.) does NOT set
    /// CLAUDECODE, so the carve-out leaves real CI detection alone.
    #[test]
    fn test_is_ci_still_detects_real_ci_environments() {
        let original_ci = env::var("CI").ok();
        let original_claudecode = env::var("CLAUDECODE").ok();
        env::remove_var("CLAUDECODE");

        env::set_var("CI", "true");
        assert!(is_ci(), "real CI without CLAUDECODE must still be detected");

        // Restore
        if let Some(val) = original_ci {
            env::set_var("CI", val);
        } else {
            env::remove_var("CI");
        }
        if let Some(val) = original_claudecode {
            env::set_var("CLAUDECODE", val);
        }
    }

    #[test]
    fn test_current_test_name() {
        let name = current_test_name();
        // In a test context, the thread name should contain the test name
        assert!(
            name.contains("test_current_test_name"),
            "Expected test name in thread name, got: {}",
            name
        );
    }

    #[test]
    fn test_skip_record_file_contains_pid() {
        let path = skip_record_file();
        let filename = path.file_name().unwrap().to_str().unwrap();
        let expected = format!("{}.txt", std::process::id());
        assert_eq!(filename, expected);
    }

    #[test]
    fn test_record_skipped_test() {
        // Use a test-specific directory to avoid conflicts
        env::set_var(
            "CI_SKIP_TRACKER_WORKSPACE_ROOT",
            env::temp_dir().join("ci-skip-tracker-test"),
        );

        let dir = skipped_tests_dir();
        let _ = fs::remove_dir_all(&dir); // Clean up from previous runs

        record_skipped_test("my_test", "test reason");

        let file_path = skip_record_file();
        assert!(file_path.exists(), "Skip record file should exist");

        let contents = fs::read_to_string(&file_path).unwrap();
        assert!(contents.contains("my_test | test reason"));

        // Clean up
        let _ = fs::remove_dir_all(&dir);
        env::remove_var("CI_SKIP_TRACKER_WORKSPACE_ROOT");
    }

    #[test]
    fn test_is_xvfb_available_env_var() {
        // Save original value
        let original = env::var("AH_XVFB_AVAILABLE").ok();

        // Test when env var is set to "1" (Linux only)
        env::set_var("AH_XVFB_AVAILABLE", "1");
        #[cfg(target_os = "linux")]
        assert!(
            is_xvfb_available(),
            "Should be available when env var is '1' on Linux"
        );
        #[cfg(not(target_os = "linux"))]
        assert!(
            !is_xvfb_available(),
            "Should never be available on non-Linux"
        );

        // Test when env var is set to "0"
        env::set_var("AH_XVFB_AVAILABLE", "0");
        assert!(
            !is_xvfb_available(),
            "Should not be available when env var is '0'"
        );

        // Test when env var is not set
        env::remove_var("AH_XVFB_AVAILABLE");
        assert!(
            !is_xvfb_available(),
            "Should not be available when env var is unset"
        );

        // Restore
        if let Some(val) = original {
            env::set_var("AH_XVFB_AVAILABLE", val);
        } else {
            env::remove_var("AH_XVFB_AVAILABLE");
        }
    }
}
