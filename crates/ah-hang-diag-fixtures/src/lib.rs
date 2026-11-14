// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Test fixtures for hang diagnosis calibration.
//!
//! This crate provides a collection of binary fixtures that reproduce known hang states
//! for testing the anti-halting system's diagnosis capabilities. Each fixture is a small
//! binary that enters a specific blocked state (e.g., waiting for stdin, deadlock,
//! network I/O) and signals when it has reached that state.
//!
//! # Available Fixtures
//!
//! | Fixture | Description |
//! |---------|-------------|
//! | `hang_stdin_block` | Blocks on TTY/stdin read |
//! | `hang_deadlock` | Two-thread mutex deadlock |
//! | `hang_busyloop_cpu` | Tight CPU loop (no sleep) |
//! | `hang_busyloop_sleep` | Loop with small sleep (simulates polling) |
//! | `hang_network_connect` | TCP connect to non-routable IP |
//! | `hang_network_recv` | recv on stalled socket |
//! | `hang_pipe_read` | Read on empty pipe |
//! | `hang_futex_wait` | Futex wait that never wakes (Linux only) |
//! | `progress_compile` | Simulated compile: writes to file periodically |
//! | `progress_download` | Simulated download: network activity simulation |
//! | `progress_tmpfs_write` | Steady writes into one open file (`/dev/shm`), or with `--pipe` into a pipe |
//!
//! # Ready Signaling Protocol
//!
//! Each fixture signals when it has reached the stuck state by:
//! 1. Printing "READY\n" to stdout
//! 2. Optionally writing "READY\n" to a file specified by `READY_FILE` env var
//!
//! This allows the test harness to know when the fixture is ready for diagnosis.
//!
//! # Usage
//!
//! ```no_run
//! use ah_hang_diag_fixtures::{spawn_fixture, wait_for_ready, FixtureError};
//! use std::time::Duration;
//!
//! fn test_fixture() -> Result<(), FixtureError> {
//!     // Spawn a fixture binary
//!     let mut child = spawn_fixture("hang_stdin_block")?;
//!
//!     // Wait for the fixture to reach the stuck state
//!     wait_for_ready(&mut child, Duration::from_secs(5))?;
//!
//!     // Now the fixture is blocked and ready for diagnosis
//!     // ... perform diagnosis ...
//!
//!     // Clean up
//!     child.kill().ok();
//!     Ok(())
//! }
//! ```

// Deny unsafe unwrap/expect patterns for safety
#![deny(clippy::unwrap_used, clippy::expect_used)]

pub mod error;
pub mod harness;
pub mod ready;

pub use error::FixtureError;
pub use harness::{FixtureCommand, FixtureProcess, FixtureStdin};
pub use ready::{READY_FILE_ENV, READY_SIGNAL, signal_ready};

use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// List of all available fixture names.
///
/// These are the names that can be passed to [`spawn_fixture`].
pub const FIXTURE_NAMES: &[&str] = &[
    "hang_stdin_block",
    "hang_deadlock",
    "hang_busyloop_cpu",
    "hang_busyloop_sleep",
    "hang_network_connect",
    "hang_network_recv",
    "hang_pipe_read",
    "hang_futex_wait",
    "progress_compile",
    "progress_download",
    "progress_tmpfs_write",
];

/// Returns the path to a fixture binary.
///
/// The binary is expected to be built with `cargo build -p ah-hang-diag-fixtures`
/// (part of `just build-rust-test-binaries`). It is resolved the way every
/// workspace test resolves a sibling package's binary
/// ([`ah_test_paths::find_executable`]): `CARGO_BIN_EXE_<name>` when it names
/// an executable, else `<target-dir>/debug/<name>`, then
/// `<target-dir>/release/<name>`, where the target directory honors
/// `CARGO_TARGET_DIR`.
///
/// # Arguments
///
/// * `name` - The name of the fixture (e.g., "hang_stdin_block")
///
/// # Returns
///
/// The path to the fixture binary, or `None` if it doesn't exist.
pub fn fixture_binary_path(name: &str) -> Option<PathBuf> {
    ah_test_paths::find_executable(name)
}

/// Where [`fixture_binary_path`] looked for `name`, for a not-found error.
pub(crate) fn fixture_binary_locations(name: &str) -> String {
    let file = ah_test_paths::executable_file_name(name);
    format!(
        "{} or {} (run `just build-rust-test-binaries`)",
        ah_test_paths::profile_dir("debug").join(&file).display(),
        ah_test_paths::profile_dir("release").join(&file).display(),
    )
}

/// Spawns a fixture binary by name.
///
/// The fixture binary must have been built first with:
/// ```sh
/// cargo build -p ah-hang-diag-fixtures
/// ```
///
/// The spawned process has its stdout piped so that the ready signal can be read.
/// The stdin is inherited from the parent process to allow fixtures that read from
/// stdin to work correctly in test environments.
///
/// # Arguments
///
/// * `name` - The name of the fixture to spawn (e.g., "hang_stdin_block")
///
/// # Returns
///
/// A `Child` process handle for the spawned fixture.
///
/// # Errors
///
/// Returns a [`FixtureError`] if:
/// - The fixture binary is not found (`BinaryNotFound`)
/// - The process fails to spawn (`Io`)
pub fn spawn_fixture(name: &str) -> Result<Child, FixtureError> {
    spawn_fixture_with_env(name, std::iter::empty::<(&str, &str)>())
}

/// Spawns a fixture binary with additional environment variables.
///
/// This is like [`spawn_fixture`], but allows setting environment variables
/// that the fixture will inherit. This is useful for testing features like
/// the `READY_FILE` environment variable in a thread-safe manner.
///
/// # Arguments
///
/// * `name` - The name of the fixture to spawn (e.g., "hang_stdin_block")
/// * `env_vars` - An iterator of (key, value) pairs to add to the environment
///
/// # Returns
///
/// A `Child` process handle for the spawned fixture.
///
/// # Errors
///
/// Returns a [`FixtureError`] if:
/// - The fixture binary is not found (`BinaryNotFound`)
/// - The process fails to spawn (`Io`)
pub fn spawn_fixture_with_env<I, K, V>(name: &str, env_vars: I) -> Result<Child, FixtureError>
where
    I: IntoIterator<Item = (K, V)>,
    K: AsRef<std::ffi::OsStr>,
    V: AsRef<std::ffi::OsStr>,
{
    let path = fixture_binary_path(name).ok_or_else(|| FixtureError::BinaryNotFound {
        name: name.to_string(),
        path: fixture_binary_locations(name),
    })?;

    let child = Command::new(&path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .envs(env_vars)
        .spawn()?;

    Ok(child)
}

/// Waits for the ready signal from a fixture.
///
/// This function reads from the fixture's stdout until it receives the "READY\n"
/// signal or the timeout expires.
///
/// # Arguments
///
/// * `child` - A mutable reference to the spawned fixture process
/// * `timeout` - Maximum time to wait for the ready signal
///
/// # Returns
///
/// `Ok(())` if the ready signal was received, or a [`FixtureError`] otherwise.
///
/// # Errors
///
/// Returns a [`FixtureError`] if:
/// - The timeout expires before the ready signal is received (`ReadyTimeout`)
/// - The fixture exits before sending the ready signal (`UnexpectedExit`)
/// - An I/O error occurs while reading from the fixture (`Io`)
/// - The fixture sends an invalid signal (`InvalidReadySignal`)
pub fn wait_for_ready(child: &mut Child, timeout: Duration) -> Result<(), FixtureError> {
    let start = Instant::now();
    let fixture_name = "fixture"; // We don't have the name here, use generic

    // Take stdout from the child - this consumes it but we need to read from it
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| std::io::Error::other("stdout not available"))?;

    let mut reader = BufReader::new(stdout);
    let mut line = String::new();

    loop {
        // Check if timeout has expired
        let elapsed = start.elapsed();
        if elapsed >= timeout {
            return Err(FixtureError::ReadyTimeout {
                name: fixture_name.to_string(),
                timeout_ms: timeout.as_millis() as u64,
            });
        }

        // Check if the process has exited
        if let Some(status) = child.try_wait()? {
            // Read stderr for error message
            let stderr = child.stderr.take().and_then(|mut s| {
                let mut buf = String::new();
                std::io::Read::read_to_string(&mut s, &mut buf).ok()?;
                if buf.is_empty() { None } else { Some(buf) }
            });

            return Err(FixtureError::UnexpectedExit {
                name: fixture_name.to_string(),
                exit_code: status.code(),
                stderr,
            });
        }

        // Try to read a line
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => {
                // EOF - process closed stdout
                std::thread::sleep(Duration::from_millis(10));
                continue;
            }
            Ok(_) => {
                // Check if this is the ready signal
                if line.trim() == "READY" {
                    return Ok(());
                }
                // Not the ready signal, keep reading
            }
            Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                // No data available yet, sleep briefly and retry
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => return Err(FixtureError::Io(e)),
        }
    }
}

/// Spawns a fixture and waits for it to be ready.
///
/// This is a convenience function that combines [`spawn_fixture`] and [`wait_for_ready`].
///
/// # Arguments
///
/// * `name` - The name of the fixture to spawn
/// * `timeout` - Maximum time to wait for the ready signal
///
/// # Returns
///
/// A `Child` process handle for the spawned fixture that is now in its stuck state.
///
/// # Errors
///
/// Returns a [`FixtureError`] if spawning or waiting for ready fails.
pub fn spawn_and_wait_ready(name: &str, timeout: Duration) -> Result<Child, FixtureError> {
    let mut child = spawn_fixture(name)?;

    if let Err(e) = wait_for_ready(&mut child, timeout) {
        // Clean up the child process on error
        let _ = child.kill();
        let _ = child.wait();
        return Err(e);
    }

    Ok(child)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_fixture_names_list() {
        // Verify all expected fixtures are in the list
        assert!(FIXTURE_NAMES.contains(&"hang_stdin_block"));
        assert!(FIXTURE_NAMES.contains(&"hang_deadlock"));
        assert!(FIXTURE_NAMES.contains(&"hang_busyloop_cpu"));
        assert!(FIXTURE_NAMES.contains(&"hang_busyloop_sleep"));
        assert!(FIXTURE_NAMES.contains(&"hang_network_connect"));
        assert!(FIXTURE_NAMES.contains(&"hang_network_recv"));
        assert!(FIXTURE_NAMES.contains(&"hang_pipe_read"));
        assert!(FIXTURE_NAMES.contains(&"hang_futex_wait"));
        assert!(FIXTURE_NAMES.contains(&"progress_compile"));
        assert!(FIXTURE_NAMES.contains(&"progress_download"));
    }

    #[test]
    fn test_fixture_names_count() {
        // Verify we have exactly 10 fixtures
        assert!(FIXTURE_NAMES.contains(&"progress_tmpfs_write"));
        assert_eq!(FIXTURE_NAMES.len(), 11);
    }

    #[test]
    fn test_spawn_nonexistent_fixture() {
        let result = spawn_fixture("nonexistent_fixture");
        assert!(matches!(result, Err(FixtureError::BinaryNotFound { .. })));
    }
}
