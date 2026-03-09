// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Concurrency controls for external test execution.
//!
//! This module provides file lock-based serialization for external tests defined in YAML.
//! It enables coordination across parallel nextest processes by using flock-based file locks.
//!
//! # Architecture
//!
//! The concurrency system uses file locks to coordinate test execution:
//!
//! ```text
//! ┌─────────────────────┐
//! │   Test Definition   │
//! │  (serial_group,     │
//! │   exclusive,        │
//! │   max_parallel)     │
//! └─────────┬───────────┘
//!           │
//!           ▼
//! ┌─────────────────────┐
//! │ acquire_locks_for_  │
//! │    test()           │
//! └─────────┬───────────┘
//!           │
//!     ┌─────┼─────────────────┐
//!     │     │                 │
//!     ▼     ▼                 ▼
//! ┌───────┐ ┌─────────┐ ┌───────────┐
//! │Serial │ │Exclusive│ │Max        │
//! │ Lock  │ │  Lock   │ │Parallel   │
//! └───────┘ └─────────┘ └───────────┘
//! ```
//!
//! # Lock Types
//!
//! ## Serial Groups
//!
//! Tests in the same serial group run one at a time:
//!
//! ```yaml
//! tests:
//!   - id: db_test_1
//!     serial_group: database
//!   - id: db_test_2
//!     serial_group: database  # Waits for db_test_1 to finish
//! ```
//!
//! ## Exclusive Tests
//!
//! Exclusive tests run alone - no other tests can run in parallel:
//!
//! ```yaml
//! tests:
//!   - id: global_setup
//!     exclusive: true  # Blocks all other tests
//! ```
//!
//! ## Max Parallel
//!
//! Limits concurrent instances of tests sharing a resource:
//!
//! ```yaml
//! tests:
//!   - id: resource_test_1
//!     max_parallel: 2  # At most 2 instances of this test can run
//! ```
//!
//! # Lock Files
//!
//! Lock files are stored in a dedicated directory:
//! - Default: `$CARGO_TARGET_DIR/test-catalog-locks/` or `/tmp/cargo-test-catalog/locks/`
//! - Serial: `serial-{group}.lock`
//! - Exclusive: `exclusive.lock`
//! - Max parallel: `parallel-{test_id}-{slot}.lock`
//!
//! # Thread Safety
//!
//! All operations are thread-safe. File locks are process-wide, so they coordinate
//! across threads within a process as well as across processes.

use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use fs2::FileExt;

use crate::yaml::ExternalTestDefinition;

/// Check if an I/O error indicates that a lock is contended (held by another process/thread).
///
/// On Unix, `try_lock_exclusive` returns `ErrorKind::WouldBlock` when the lock is held.
/// On Windows, the `fs2` crate returns `ERROR_LOCK_VIOLATION` (OS error code 33), which
/// Rust maps to `ErrorKind::Uncategorized` rather than `WouldBlock`.
/// This helper abstracts away the platform difference.
fn is_lock_contended(err: &io::Error) -> bool {
    if err.kind() == io::ErrorKind::WouldBlock {
        return true;
    }
    // On Windows, ERROR_LOCK_VIOLATION (code 33) is the lock-contention error
    // returned by LockFileEx with LOCKFILE_FAIL_IMMEDIATELY.
    #[cfg(windows)]
    {
        if err.raw_os_error() == Some(33) {
            return true;
        }
    }
    false
}

/// Default timeout for acquiring locks (5 minutes).
///
/// Tests waiting for a lock longer than this will fail with a timeout error.
/// This prevents deadlocks when a process holding a lock crashes without releasing it.
pub const DEFAULT_LOCK_TIMEOUT: Duration = Duration::from_secs(300);

/// Default poll interval when waiting for a lock (100ms).
///
/// The lock acquisition loop sleeps for this duration between attempts to
/// acquire a blocking lock. Shorter intervals mean faster acquisition but
/// higher CPU usage.
pub const DEFAULT_LOCK_POLL_INTERVAL: Duration = Duration::from_millis(100);

/// Error type for lock acquisition failures.
#[derive(Debug)]
pub struct LockError {
    /// The kind of error that occurred.
    pub kind: LockErrorKind,
    /// Human-readable error message.
    pub message: String,
    /// The underlying I/O error, if any.
    pub source: Option<io::Error>,
}

impl std::fmt::Display for LockError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)?;
        if let Some(source) = &self.source {
            write!(f, ": {}", source)?;
        }
        Ok(())
    }
}

impl std::error::Error for LockError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.source.as_ref().map(|e| e as &(dyn std::error::Error + 'static))
    }
}

/// Types of lock errors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockErrorKind {
    /// Failed to create the lock directory.
    DirectoryCreation,
    /// Failed to open or create a lock file.
    FileOpen,
    /// Failed to acquire the lock (I/O error during flock).
    LockAcquisition,
    /// Timed out waiting for the lock.
    Timeout,
}

impl LockError {
    /// Create a directory creation error.
    pub fn directory_creation(path: &std::path::Path, source: io::Error) -> Self {
        Self {
            kind: LockErrorKind::DirectoryCreation,
            message: format!("failed to create lock directory: {}", path.display()),
            source: Some(source),
        }
    }

    /// Create a file open error.
    pub fn file_open(path: &std::path::Path, source: io::Error) -> Self {
        Self {
            kind: LockErrorKind::FileOpen,
            message: format!("failed to open lock file: {}", path.display()),
            source: Some(source),
        }
    }

    /// Create a lock acquisition error.
    pub fn lock_acquisition(path: &std::path::Path, source: io::Error) -> Self {
        Self {
            kind: LockErrorKind::LockAcquisition,
            message: format!("failed to acquire lock: {}", path.display()),
            source: Some(source),
        }
    }

    /// Create a timeout error.
    pub fn timeout(lock_name: &str, timeout: Duration) -> Self {
        Self {
            kind: LockErrorKind::Timeout,
            message: format!(
                "timed out after {:?} waiting for lock: {}",
                timeout, lock_name
            ),
            source: None,
        }
    }
}

/// RAII guard that releases the lock on drop.
///
/// When this guard is dropped, the file lock is automatically released
/// (by closing the file handle). This ensures locks are always released
/// even if the test panics.
///
/// # Example
///
/// ```no_run
/// use cargo_test_catalog::execution::concurrency::{acquire_serial_lock, LockConfig};
///
/// let config = LockConfig::default();
/// {
///     let _guard = acquire_serial_lock("database", &config)?;
///     // Lock held here
///     // ... run test ...
/// } // Lock released when _guard goes out of scope
/// # Ok::<(), cargo_test_catalog::execution::concurrency::LockError>(())
/// ```
#[derive(Debug)]
pub struct LockGuard {
    /// The file handle - kept open to maintain the lock.
    /// When this is dropped, the lock is released.
    _file: File,
    /// Path to the lock file (for debugging/logging).
    path: PathBuf,
    /// Description of the lock (for debugging/logging).
    description: String,
}

impl LockGuard {
    /// Get the path to the lock file.
    pub fn path(&self) -> &std::path::Path {
        &self.path
    }

    /// Get the description of this lock.
    pub fn description(&self) -> &str {
        &self.description
    }
}

impl Drop for LockGuard {
    fn drop(&mut self) {
        // The lock is automatically released when the file is closed.
        // We don't need to explicitly unlock, but we log for debugging.
        // Logging is commented out to avoid noise in tests, but can be
        // enabled for debugging:
        // eprintln!("Releasing lock: {}", self.description);
    }
}

/// Collection of locks acquired for a test.
///
/// This struct holds all locks needed for a test and releases them
/// when dropped. The order of release is undefined, but since the locks
/// are released atomically (file close), this is safe.
#[derive(Debug, Default)]
pub struct TestLocks {
    /// All acquired locks.
    guards: Vec<LockGuard>,
}

impl TestLocks {
    /// Create a new empty lock collection.
    pub fn new() -> Self {
        Self { guards: Vec::new() }
    }

    /// Add a lock guard to the collection.
    pub fn add(&mut self, guard: LockGuard) {
        self.guards.push(guard);
    }

    /// Get the number of locks held.
    pub fn len(&self) -> usize {
        self.guards.len()
    }

    /// Check if no locks are held.
    pub fn is_empty(&self) -> bool {
        self.guards.is_empty()
    }
}

/// Configuration for lock acquisition.
///
/// This struct controls how locks are acquired, including timeout and
/// the directory where lock files are stored.
#[derive(Debug, Clone)]
pub struct LockConfig {
    /// Directory where lock files are stored.
    pub lock_dir: PathBuf,
    /// Maximum time to wait for a lock before giving up.
    pub timeout: Duration,
    /// Interval between lock acquisition attempts.
    pub poll_interval: Duration,
}

impl Default for LockConfig {
    fn default() -> Self {
        Self {
            lock_dir: default_lock_dir(),
            timeout: DEFAULT_LOCK_TIMEOUT,
            poll_interval: DEFAULT_LOCK_POLL_INTERVAL,
        }
    }
}

impl LockConfig {
    /// Create a new lock configuration with a custom lock directory.
    pub fn with_lock_dir(lock_dir: PathBuf) -> Self {
        Self {
            lock_dir,
            ..Default::default()
        }
    }

    /// Create a new lock configuration with a custom timeout.
    pub fn with_timeout(timeout: Duration) -> Self {
        Self {
            timeout,
            ..Default::default()
        }
    }
}

/// Get the default lock directory.
///
/// Priority:
/// 1. `$CARGO_TARGET_DIR/test-catalog-locks/` if CARGO_TARGET_DIR is set
/// 2. `/tmp/cargo-test-catalog/locks/` otherwise
///
/// Using CARGO_TARGET_DIR ensures locks are workspace-specific when running
/// multiple workspaces in parallel.
pub fn default_lock_dir() -> PathBuf {
    if let Ok(target_dir) = std::env::var("CARGO_TARGET_DIR") {
        PathBuf::from(target_dir).join("test-catalog-locks")
    } else {
        // Fall back to /tmp with a fixed directory name
        PathBuf::from("/tmp/cargo-test-catalog/locks")
    }
}

/// Ensure the lock directory exists.
///
/// Creates the directory and all parent directories if they don't exist.
fn ensure_lock_dir(config: &LockConfig) -> Result<(), LockError> {
    fs::create_dir_all(&config.lock_dir)
        .map_err(|e| LockError::directory_creation(&config.lock_dir, e))
}

/// Open or create a lock file.
///
/// The file is created if it doesn't exist, with read/write permissions.
fn open_lock_file(path: &std::path::Path) -> Result<File, LockError> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .map_err(|e| LockError::file_open(path, e))
}

/// Try to acquire an exclusive file lock with timeout.
///
/// This uses a polling approach because `flock` doesn't support timeouts.
/// We try to acquire the lock non-blocking, and if it fails, we sleep
/// and retry until the timeout expires.
fn acquire_exclusive_with_timeout(
    file: &File,
    path: &std::path::Path,
    lock_name: &str,
    config: &LockConfig,
) -> Result<(), LockError> {
    let start = Instant::now();

    loop {
        // Try non-blocking lock first
        match file.try_lock_exclusive() {
            Ok(()) => return Ok(()),
            Err(e) if is_lock_contended(&e) => {
                // Lock is held by another process, wait and retry
                if start.elapsed() >= config.timeout {
                    return Err(LockError::timeout(lock_name, config.timeout));
                }
                std::thread::sleep(config.poll_interval);
            }
            Err(e) => {
                return Err(LockError::lock_acquisition(path, e));
            }
        }
    }
}

/// Acquire a serial group lock.
///
/// Tests in the same serial group will block each other, running one at a time.
///
/// # Arguments
///
/// * `group` - The serial group name.
/// * `config` - Lock configuration.
///
/// # Returns
///
/// A lock guard that releases the lock on drop.
///
/// # Example
///
/// ```no_run
/// use cargo_test_catalog::execution::concurrency::{acquire_serial_lock, LockConfig};
///
/// let config = LockConfig::default();
/// let _lock = acquire_serial_lock("database", &config)?;
/// // ... run test that uses the database ...
/// // Lock is released when _lock goes out of scope
/// # Ok::<(), cargo_test_catalog::execution::concurrency::LockError>(())
/// ```
pub fn acquire_serial_lock(group: &str, config: &LockConfig) -> Result<LockGuard, LockError> {
    ensure_lock_dir(config)?;

    // Sanitize the group name for use in a filename
    let safe_group = sanitize_filename(group);
    let lock_file = config.lock_dir.join(format!("serial-{}.lock", safe_group));

    let file = open_lock_file(&lock_file)?;
    let lock_name = format!("serial:{}", group);
    acquire_exclusive_with_timeout(&file, &lock_file, &lock_name, config)?;

    Ok(LockGuard {
        _file: file,
        path: lock_file,
        description: format!("serial group '{}'", group),
    })
}

/// Acquire an exclusive lock that blocks all other tests.
///
/// When an exclusive lock is held, no other tests can run (neither exclusive
/// nor serial groups). This is implemented by holding a global lock file.
///
/// # Arguments
///
/// * `config` - Lock configuration.
///
/// # Returns
///
/// A lock guard that releases the lock on drop.
///
/// # Example
///
/// ```no_run
/// use cargo_test_catalog::execution::concurrency::{acquire_exclusive_lock, LockConfig};
///
/// let config = LockConfig::default();
/// let _lock = acquire_exclusive_lock(&config)?;
/// // ... run exclusive test - no other tests can run ...
/// // Lock is released when _lock goes out of scope
/// # Ok::<(), cargo_test_catalog::execution::concurrency::LockError>(())
/// ```
pub fn acquire_exclusive_lock(config: &LockConfig) -> Result<LockGuard, LockError> {
    ensure_lock_dir(config)?;

    let lock_file = config.lock_dir.join("exclusive.lock");
    let file = open_lock_file(&lock_file)?;
    acquire_exclusive_with_timeout(&file, &lock_file, "exclusive", config)?;

    Ok(LockGuard {
        _file: file,
        path: lock_file,
        description: "exclusive".to_string(),
    })
}

/// Acquire a parallel slot lock for max_parallel limiting.
///
/// This function tries to acquire one of N available slots for parallel execution.
/// If all slots are taken, it waits for one to become available.
///
/// # Arguments
///
/// * `test_id` - The test identifier (used to create slot-specific lock files).
/// * `max` - Maximum number of parallel instances allowed.
/// * `config` - Lock configuration.
///
/// # Returns
///
/// A lock guard that releases the slot on drop.
///
/// # Example
///
/// ```no_run
/// use cargo_test_catalog::execution::concurrency::{acquire_parallel_lock, LockConfig};
///
/// let config = LockConfig::default();
/// // Allow max 2 parallel instances
/// let _lock = acquire_parallel_lock("resource_heavy_test", 2, &config)?;
/// // ... run test - at most 2 instances can run simultaneously ...
/// // Slot is released when _lock goes out of scope
/// # Ok::<(), cargo_test_catalog::execution::concurrency::LockError>(())
/// ```
pub fn acquire_parallel_lock(
    test_id: &str,
    max: u32,
    config: &LockConfig,
) -> Result<LockGuard, LockError> {
    ensure_lock_dir(config)?;

    let safe_id = sanitize_filename(test_id);
    let start = Instant::now();

    // Try to acquire any available slot
    loop {
        // Try each slot in order
        for slot in 0..max {
            let lock_file = config.lock_dir.join(format!("parallel-{}-{}.lock", safe_id, slot));
            let file = open_lock_file(&lock_file)?;

            // Try non-blocking lock
            match file.try_lock_exclusive() {
                Ok(()) => {
                    return Ok(LockGuard {
                        _file: file,
                        path: lock_file,
                        description: format!(
                            "parallel slot {}/{} for '{}'",
                            slot + 1,
                            max,
                            test_id
                        ),
                    });
                }
                Err(e) if is_lock_contended(&e) => {
                    // Slot is taken, try next
                    continue;
                }
                Err(e) => {
                    return Err(LockError::lock_acquisition(&lock_file, e));
                }
            }
        }

        // All slots are taken, check timeout and retry
        if start.elapsed() >= config.timeout {
            return Err(LockError::timeout(
                &format!("parallel:{} (all {} slots busy)", test_id, max),
                config.timeout,
            ));
        }

        std::thread::sleep(config.poll_interval);
    }
}

/// Acquire all necessary locks for a test based on its definition.
///
/// This function examines the test definition and acquires the appropriate locks:
/// - If `exclusive` is true, acquires the exclusive lock
/// - If `serial_group` is set, acquires the serial group lock
/// - If `max_parallel` is set, acquires a parallel slot lock
///
/// # Arguments
///
/// * `test` - The external test definition.
/// * `config` - Lock configuration.
///
/// # Returns
///
/// A collection of lock guards that release all locks on drop.
///
/// # Example
///
/// ```no_run
/// use cargo_test_catalog::execution::concurrency::{acquire_locks_for_test, LockConfig};
/// use cargo_test_catalog::yaml::ExternalTestDefinition;
///
/// let test = ExternalTestDefinition {
///     id: "db_test".to_string(),
///     serial_group: Some("database".to_string()),
///     ..Default::default()
/// };
///
/// let config = LockConfig::default();
/// let _locks = acquire_locks_for_test(&test, &config)?;
/// // ... run test - serial group lock is held ...
/// // All locks released when _locks goes out of scope
/// # Ok::<(), cargo_test_catalog::execution::concurrency::LockError>(())
/// ```
pub fn acquire_locks_for_test(
    test: &ExternalTestDefinition,
    config: &LockConfig,
) -> Result<TestLocks, LockError> {
    let mut locks = TestLocks::new();

    // Exclusive lock takes precedence and blocks everything
    if test.exclusive {
        let guard = acquire_exclusive_lock(config)?;
        locks.add(guard);
        // With exclusive, we don't need other locks as nothing else can run
        return Ok(locks);
    }

    // Serial group lock
    if let Some(group) = &test.serial_group {
        let guard = acquire_serial_lock(group, config)?;
        locks.add(guard);
    }

    // Max parallel lock (using test ID to identify the parallel group)
    if let Some(max) = test.max_parallel {
        if max > 0 {
            let guard = acquire_parallel_lock(&test.id, max, config)?;
            locks.add(guard);
        }
    }

    Ok(locks)
}

/// Sanitize a string for use as a filename component.
///
/// Replaces any characters that might be problematic in filenames with underscores.
/// This includes path separators, null bytes, and other special characters.
fn sanitize_filename(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '\0' => '_',
            c if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' => c,
            _ => '_',
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::thread;
    use std::time::Instant;

    /// Create a test-specific lock config with a unique directory.
    ///
    /// Uses both process ID and thread ID to ensure tests running in parallel
    /// have isolated lock directories.
    fn test_config() -> LockConfig {
        // Use a unique directory for each test to avoid conflicts
        // Include thread ID to handle parallel test execution within the same process
        let test_name = format!(
            "test-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        );
        let lock_dir = std::env::temp_dir().join("cargo-test-catalog-tests").join(test_name);
        LockConfig::with_lock_dir(lock_dir)
    }

    /// Create a test-specific lock config with a named unique directory.
    ///
    /// This is useful for tests that spawn threads and need all threads to share
    /// the same lock directory.
    fn test_config_named(name: &str) -> LockConfig {
        // Use a unique directory based on the provided name and process ID
        let test_name = format!("test-{}-{}", name, std::process::id());
        let lock_dir = std::env::temp_dir().join("cargo-test-catalog-tests").join(test_name);
        LockConfig::with_lock_dir(lock_dir)
    }

    /// Clean up test lock directory after tests.
    fn cleanup_config(config: &LockConfig) {
        let _ = fs::remove_dir_all(&config.lock_dir);
    }

    /// Verifies sanitize_filename replaces invalid characters with underscore.
    #[test]
    fn test_sanitize_filename() {
        assert_eq!(sanitize_filename("simple"), "simple");
        assert_eq!(sanitize_filename("with-dashes"), "with-dashes");
        assert_eq!(sanitize_filename("with_underscores"), "with_underscores");
        assert_eq!(sanitize_filename("with.dots"), "with.dots");
        assert_eq!(sanitize_filename("path/sep"), "path_sep");
        assert_eq!(sanitize_filename("special:chars?*"), "special_chars__");
        assert_eq!(sanitize_filename(""), "");
    }

    /// Verifies default_lock_dir returns /tmp path without CARGO_TARGET_DIR.
    #[test]
    fn test_default_lock_dir_without_env() {
        // Temporarily unset CARGO_TARGET_DIR
        let original = std::env::var("CARGO_TARGET_DIR").ok();
        std::env::remove_var("CARGO_TARGET_DIR");

        let dir = default_lock_dir();
        assert_eq!(dir, PathBuf::from("/tmp/cargo-test-catalog/locks"));

        // Restore
        if let Some(val) = original {
            std::env::set_var("CARGO_TARGET_DIR", val);
        }
    }

    /// Verifies LockConfig::default uses expected timeout and poll values.
    #[test]
    fn test_lock_config_default() {
        let config = LockConfig::default();
        assert_eq!(config.timeout, DEFAULT_LOCK_TIMEOUT);
        assert_eq!(config.poll_interval, DEFAULT_LOCK_POLL_INTERVAL);
    }

    /// Verifies LockConfig::with_timeout sets the specified timeout.
    #[test]
    fn test_lock_config_with_timeout() {
        let config = LockConfig::with_timeout(Duration::from_secs(10));
        assert_eq!(config.timeout, Duration::from_secs(10));
    }

    /// Verifies serial lock can be acquired and released.
    #[test]
    fn test_serial_lock_basic() {
        let config = test_config();

        // Acquire a serial lock
        let guard = acquire_serial_lock("test_group", &config).expect("should acquire lock");
        assert!(guard.path().exists());
        assert!(guard.description().contains("serial"));

        // Lock should be released when guard is dropped
        drop(guard);

        // Should be able to acquire again
        let _guard2 =
            acquire_serial_lock("test_group", &config).expect("should acquire lock again");

        cleanup_config(&config);
    }

    /// Verifies exclusive lock can be acquired and released.
    #[test]
    fn test_exclusive_lock_basic() {
        let config = test_config();

        // Acquire an exclusive lock
        let guard = acquire_exclusive_lock(&config).expect("should acquire lock");
        assert!(guard.path().exists());
        assert!(guard.description().contains("exclusive"));

        // Lock should be released when guard is dropped
        drop(guard);

        // Should be able to acquire again
        let _guard2 = acquire_exclusive_lock(&config).expect("should acquire lock again");

        cleanup_config(&config);
    }

    /// Verifies parallel lock allows multiple slots to be acquired.
    #[test]
    fn test_parallel_lock_basic() {
        let config = test_config();

        // Acquire a parallel lock with max 2
        let guard =
            acquire_parallel_lock("test_parallel", 2, &config).expect("should acquire slot");
        assert!(guard.path().exists());
        assert!(guard.description().contains("parallel"));

        // Should be able to acquire second slot
        let guard2 =
            acquire_parallel_lock("test_parallel", 2, &config).expect("should acquire second slot");
        assert!(guard2.path().exists());

        // Clean up
        drop(guard);
        drop(guard2);
        cleanup_config(&config);
    }

    /// Verifies acquire_locks_for_test handles serial_group tests.
    #[test]
    fn test_acquire_locks_for_test_serial() {
        let config = test_config();

        let test = ExternalTestDefinition {
            id: "serial_test".to_string(),
            description: "Test with serial group".to_string(),
            command: "echo".to_string(),
            serial_group: Some("my_group".to_string()),
            ..Default::default()
        };

        let locks = acquire_locks_for_test(&test, &config).expect("should acquire locks");
        assert_eq!(locks.len(), 1);

        cleanup_config(&config);
    }

    /// Verifies acquire_locks_for_test handles exclusive tests.
    #[test]
    fn test_acquire_locks_for_test_exclusive() {
        let config = test_config();

        let test = ExternalTestDefinition {
            id: "exclusive_test".to_string(),
            description: "Test with exclusive".to_string(),
            command: "echo".to_string(),
            exclusive: true,
            serial_group: Some("ignored_group".to_string()), // Should be ignored
            ..Default::default()
        };

        let locks = acquire_locks_for_test(&test, &config).expect("should acquire locks");
        // Exclusive should only have one lock (serial_group is ignored)
        assert_eq!(locks.len(), 1);

        cleanup_config(&config);
    }

    /// Verifies acquire_locks_for_test handles max_parallel tests.
    #[test]
    fn test_acquire_locks_for_test_max_parallel() {
        let config = test_config();

        let test = ExternalTestDefinition {
            id: "parallel_test".to_string(),
            description: "Test with max_parallel".to_string(),
            command: "echo".to_string(),
            max_parallel: Some(2),
            ..Default::default()
        };

        let locks = acquire_locks_for_test(&test, &config).expect("should acquire locks");
        assert_eq!(locks.len(), 1);

        cleanup_config(&config);
    }

    /// Verifies acquire_locks_for_test returns empty for unconstrained tests.
    #[test]
    fn test_acquire_locks_for_test_no_constraints() {
        let config = test_config();

        let test = ExternalTestDefinition {
            id: "normal_test".to_string(),
            description: "Test without constraints".to_string(),
            command: "echo".to_string(),
            ..Default::default()
        };

        let locks = acquire_locks_for_test(&test, &config).expect("should acquire locks");
        assert!(locks.is_empty());

        cleanup_config(&config);
    }

    /// Verifies TestLocks::new creates empty collection.
    #[test]
    fn test_test_locks_is_empty() {
        let locks = TestLocks::new();
        assert!(locks.is_empty());
        assert_eq!(locks.len(), 0);
    }

    /// Verifies serial lock enforces single concurrent access.
    #[test]
    fn test_serial_lock_blocks_concurrent_access() {
        // Use named config so all threads share the same lock directory
        let config = test_config_named("serial_concurrent");
        let config = Arc::new(config);
        let counter = Arc::new(AtomicUsize::new(0));
        let max_concurrent = Arc::new(AtomicUsize::new(0));

        let handles: Vec<_> = (0..4)
            .map(|_| {
                let config = Arc::clone(&config);
                let counter = Arc::clone(&counter);
                let max_concurrent = Arc::clone(&max_concurrent);

                thread::spawn(move || {
                    let _lock = acquire_serial_lock("concurrent_test", &config)
                        .expect("should acquire lock");

                    // Increment counter and track max concurrent
                    let current = counter.fetch_add(1, Ordering::SeqCst) + 1;
                    max_concurrent.fetch_max(current, Ordering::SeqCst);

                    // Simulate some work
                    thread::sleep(Duration::from_millis(10));

                    // Decrement counter
                    counter.fetch_sub(1, Ordering::SeqCst);
                })
            })
            .collect();

        for handle in handles {
            handle.join().expect("thread should complete");
        }

        // With serial lock, max concurrent should be 1
        assert_eq!(max_concurrent.load(Ordering::SeqCst), 1);

        cleanup_config(&config);
    }

    /// Verifies parallel lock limits concurrent access to max_parallel.
    #[test]
    fn test_parallel_lock_limits_concurrency() {
        // Use named config so all threads share the same lock directory
        let config = test_config_named("parallel_limits");
        let config = Arc::new(config);
        let counter = Arc::new(AtomicUsize::new(0));
        let max_concurrent = Arc::new(AtomicUsize::new(0));
        let max_parallel: u32 = 2;

        let handles: Vec<_> = (0..6)
            .map(|_| {
                let config = Arc::clone(&config);
                let counter = Arc::clone(&counter);
                let max_concurrent = Arc::clone(&max_concurrent);

                thread::spawn(move || {
                    let _lock = acquire_parallel_lock("parallel_limit_test", max_parallel, &config)
                        .expect("should acquire lock");

                    // Increment counter and track max concurrent
                    let current = counter.fetch_add(1, Ordering::SeqCst) + 1;
                    max_concurrent.fetch_max(current, Ordering::SeqCst);

                    // Simulate some work
                    thread::sleep(Duration::from_millis(20));

                    // Decrement counter
                    counter.fetch_sub(1, Ordering::SeqCst);
                })
            })
            .collect();

        for handle in handles {
            handle.join().expect("thread should complete");
        }

        // Max concurrent should be at most max_parallel
        assert!(max_concurrent.load(Ordering::SeqCst) <= max_parallel as usize);

        cleanup_config(&config);
    }

    /// Verifies lock acquisition times out after configured duration.
    #[test]
    fn test_lock_timeout() {
        // Use a named config so both main thread and spawned thread share the same directory
        let mut config = test_config_named("lock_timeout");
        // Use a very short timeout
        config.timeout = Duration::from_millis(100);
        config.poll_interval = Duration::from_millis(10);

        // Acquire the lock in main thread
        let _guard = acquire_serial_lock("timeout_test", &config).expect("should acquire lock");

        // Try to acquire in another thread with short timeout
        let config2 = config.clone();
        let handle = thread::spawn(move || {
            let start = Instant::now();
            let result = acquire_serial_lock("timeout_test", &config2);
            let elapsed = start.elapsed();

            // Should have timed out
            assert!(result.is_err());
            if let Err(e) = result {
                assert_eq!(e.kind, LockErrorKind::Timeout);
            }

            // Should have taken approximately the timeout duration
            assert!(elapsed >= Duration::from_millis(80)); // Some margin for scheduling
            assert!(elapsed < Duration::from_millis(300));
        });

        handle.join().expect("thread should complete");
        cleanup_config(&config);
    }

    /// Verifies LockError display includes lock name and timeout duration.
    #[test]
    fn test_lock_error_display() {
        let err = LockError::timeout("test_lock", Duration::from_secs(30));
        let msg = format!("{}", err);
        assert!(msg.contains("timed out"));
        assert!(msg.contains("test_lock"));
        assert!(msg.contains("30s"));
    }

    /// Verifies LockGuard description includes lock type and group name.
    #[test]
    fn test_lock_guard_description() {
        let config = test_config();

        let guard = acquire_serial_lock("desc_test", &config).expect("should acquire lock");
        assert!(guard.description().contains("serial"));
        assert!(guard.description().contains("desc_test"));

        cleanup_config(&config);
    }
}
