// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Post-delta build command execution.
//!
//! After applying a workspace delta to a starting point, the workspace
//! contains the correct source state but build caches may be cold. This
//! module runs the user-configured build command to warm those caches.
//!
//! # Design Principles
//!
//! - **No build-system detection**: The user provides the exact command
//!   to run (e.g. `"just build"`, `"cargo build"`, `"npm ci && npm run
//!   build"`). We do not attempt to detect which build system is in use or
//!   compute minimal rebuilds — there are too many build systems, and each
//!   one already handles incrementality when its caches are warm.
//!
//! - **Opaque execution**: The build command is passed verbatim to `sh -c`
//!   (on Unix) or `cmd /C` (on Windows). The user has full control over
//!   shell features, pipes, and chaining.
//!
//! - **Preserve workspace on failure**: If the build fails, the
//!   delta-applied workspace is NOT rolled back. The user may still want
//!   to inspect the workspace for debugging, or the build failure might be
//!   a transient issue.
//!
//! # Usage
//!
//! ```ignore
//! use ah_workspace_delta::build::{BuildConfig, run_post_delta_build};
//!
//! let config = BuildConfig {
//!     build_command: Some("cargo build".to_string()),
//!     working_dir: Some(repo.root().to_path_buf()),
//!     log_file: Some(PathBuf::from("/tmp/build.log")),
//!     timeout: Some(Duration::from_secs(600)),
//! };
//!
//! let result = run_post_delta_build(&config)?;
//! if result.skipped {
//!     println!("No build command configured, delta-only mode");
//! } else if result.success {
//!     println!("Build completed in {:?}", result.duration);
//! } else {
//!     eprintln!("Build failed with exit code {:?}", result.exit_code);
//! }
//! ```

use ah_process_output::ReliableWaitWithOutput;
use std::io::Write;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use tracing::{debug, info, trace, warn};

use crate::apply::{DeltaApplyError, apply_delta};
use crate::compute::WorkspaceDelta;

// ---------------------------------------------------------------------------
// Configuration
// ---------------------------------------------------------------------------

/// Configuration for post-delta build execution.
///
/// The `build_command` field is intentionally the only required piece of
/// build configuration. The user knows their project's build system best,
/// so we let them provide the exact shell command. When `build_command` is
/// `None`, no build step is performed (delta-only mode).
#[derive(Debug, Clone)]
pub struct BuildConfig {
    /// The shell command to run (e.g. `"cargo build"`, `"npm ci && npm run build"`).
    ///
    /// If `None`, no build step is performed and [`run_post_delta_build`]
    /// returns immediately with [`BuildResult::skipped`] set to `true`.
    pub build_command: Option<String>,

    /// Working directory for the build command.
    ///
    /// This is typically the root of the repository after delta application.
    /// If `None`, the build command inherits the current process's working
    /// directory, which is almost certainly wrong — callers should always
    /// set this.
    pub working_dir: Option<PathBuf>,

    /// Path to write the combined stdout+stderr build output log.
    ///
    /// If `None`, build output is still streamed to tracing at `trace`
    /// level but no persistent log file is written.
    pub log_file: Option<PathBuf>,

    /// Maximum time the build command is allowed to run.
    ///
    /// If the build exceeds this duration, it is killed and a
    /// [`BuildError::Timeout`] is returned. If `None`, no timeout is
    /// enforced (the build runs until completion or external signal).
    pub timeout: Option<Duration>,
}

impl Default for BuildConfig {
    /// Create a `BuildConfig` with no build command (delta-only mode).
    fn default() -> Self {
        Self {
            build_command: None,
            working_dir: None,
            log_file: None,
            timeout: None,
        }
    }
}

// ---------------------------------------------------------------------------
// Result
// ---------------------------------------------------------------------------

/// Result of running a build command after delta application.
///
/// On success (`success == true`), the build completed with exit code 0 and
/// build caches are now warm. On failure (`success == false`), the
/// delta-applied workspace is preserved — it is NOT rolled back.
///
/// If no build command was configured, `skipped` is `true` and all other
/// fields reflect a no-op.
#[derive(Debug)]
pub struct BuildResult {
    /// Whether the build succeeded (exit code 0).
    pub success: bool,

    /// Exit code of the build process, if one was obtained.
    ///
    /// `None` when the build was skipped or when the process was killed
    /// by a signal (on Unix) without producing an exit code.
    pub exit_code: Option<i32>,

    /// Path to the build log file, if one was written.
    ///
    /// `None` when no `log_file` was configured in [`BuildConfig`] or
    /// when the build was skipped.
    pub log_path: Option<PathBuf>,

    /// Wall-clock duration of the build command execution.
    ///
    /// Zero when the build was skipped.
    pub duration: Duration,

    /// Whether the build step was skipped because no command was configured.
    ///
    /// When `true`, the delta was applied but no build command ran. This is
    /// the normal "delta-only" mode.
    pub skipped: bool,
}

// ---------------------------------------------------------------------------
// Error
// ---------------------------------------------------------------------------

/// Errors that can occur during post-delta build execution.
///
/// Note that a build command returning a non-zero exit code is NOT an error
/// in this type — it is represented as `BuildResult { success: false, .. }`.
/// This error type is reserved for infrastructure failures that prevent the
/// build from running at all.
#[derive(thiserror::Error, Debug)]
pub enum BuildError {
    /// The build command exceeded the configured timeout and was killed.
    #[error("build timed out after {0:?}")]
    Timeout(Duration),

    /// An I/O error occurred while spawning the build process or writing
    /// the log file.
    #[error("I/O error during build: {0}")]
    Io(#[from] std::io::Error),
}

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// Run a build command after delta application to warm build caches.
///
/// If `config.build_command` is `None`, returns immediately with a
/// [`BuildResult`] where `skipped == true`. This is the normal delta-only
/// mode when no build step is configured.
///
/// The build command is executed via `sh -c <command>` on Unix (or
/// `cmd /C <command>` on Windows) so shell features like pipes, `&&`
/// chaining, and variable expansion work as expected.
///
/// Build stdout and stderr are merged and:
/// 1. Streamed line-by-line to `tracing` at `trace` level for real-time
///    monitoring.
/// 2. Written to `config.log_file` (if configured) for post-mortem
///    analysis.
///
/// # Timeout
///
/// If `config.timeout` is set and the build exceeds that duration, the
/// child process is killed and `Err(BuildError::Timeout)` is returned.
///
/// # Error vs Failure
///
/// - A non-zero exit code from the build command is reported as
///   `Ok(BuildResult { success: false, .. })` — the workspace is
///   preserved for inspection.
/// - Infrastructure failures (spawn error, I/O error, timeout) are
///   reported as `Err(BuildError)`.
///
/// # Arguments
///
/// * `config` - Build configuration including the command, working
///   directory, log file path, and timeout.
///
/// # Returns
///
/// `Ok(BuildResult)` with the build outcome, or `Err(BuildError)` for
/// infrastructure failures.
pub fn run_post_delta_build(config: &BuildConfig) -> Result<BuildResult, BuildError> {
    // If no build command is configured, return immediately (delta-only mode).
    let command = match &config.build_command {
        Some(cmd) if !cmd.is_empty() => cmd,
        _ => {
            debug!("no build command configured, skipping build step (delta-only mode)");
            return Ok(BuildResult {
                success: true,
                exit_code: None,
                log_path: None,
                duration: Duration::ZERO,
                skipped: true,
            });
        }
    };

    info!(
        command = command.as_str(),
        working_dir = ?config.working_dir,
        timeout = ?config.timeout,
        "running post-delta build command"
    );

    let start = Instant::now();

    // Build the shell command. The interpreter defaults to `sh -c` on Unix and
    // `%ComSpec% /C` on Windows, so that shell features (pipes, `&&`, variable
    // expansion) work as the user expects, and is overridable through the
    // `command-execution-shell*` configuration keys.
    //
    // Reference: POSIX sh -c semantics
    // https://pubs.opengroup.org/onlinepubs/9699919799/utilities/sh.html
    let mut child_cmd = build_shell_command(command);

    // Set the working directory if configured.
    if let Some(ref dir) = config.working_dir {
        child_cmd.current_dir(dir);
    }

    // Merge stdout and stderr into a single stream so the log file
    // contains interleaved output in execution order.
    child_cmd.stdout(std::process::Stdio::piped());
    child_cmd.stderr(std::process::Stdio::piped());

    let child = child_cmd.spawn()?;

    // Wait for the child process, enforcing the timeout if configured.
    let output = wait_with_timeout(child, config.timeout, &start)?;

    let duration = start.elapsed();
    let exit_code = output.status.code();
    let success = output.status.success();

    // Combine stdout and stderr for logging and the log file.
    let combined_output = combine_output(&output.stdout, &output.stderr);

    // Stream the build output to tracing at trace level.
    for line in combined_output.lines() {
        trace!(target: "build_output", "{}", line);
    }

    // Write the log file if configured.
    let log_path = if let Some(ref path) = config.log_file {
        write_log_file(path, &combined_output, command, duration, exit_code)?;
        Some(path.clone())
    } else {
        None
    };

    if success {
        info!(
            duration_ms = duration.as_millis() as u64,
            "build command completed successfully"
        );
    } else {
        warn!(
            exit_code = ?exit_code,
            duration_ms = duration.as_millis() as u64,
            "build command failed (workspace preserved)"
        );
    }

    Ok(BuildResult {
        success,
        exit_code,
        log_path,
        duration,
        skipped: false,
    })
}

/// Convenience function: apply a delta and then run a build.
///
/// Combines [`apply_delta()`] with [`run_post_delta_build()`]. If delta
/// application fails, the build is NOT run. If the build fails, the
/// delta-applied workspace is preserved.
///
/// # Arguments
///
/// * `repo` - The target VCS repository, checked out at the ancestor commit.
/// * `delta` - The workspace delta to apply.
/// * `build_config` - Build configuration (may have `build_command = None`
///   for delta-only mode).
///
/// # Returns
///
/// A tuple of `(DeltaApplicationResult, BuildResult)` on success. If delta
/// application fails, returns `Err(ApplyAndBuildError::DeltaFailed)`. If
/// the build encounters an infrastructure error, returns
/// `Err(ApplyAndBuildError::BuildFailed)`.
pub fn apply_delta_and_build(
    repo: &ah_repo::VcsRepo,
    delta: &WorkspaceDelta,
    build_config: &BuildConfig,
) -> Result<(crate::apply::DeltaApplicationResult, BuildResult), ApplyAndBuildError> {
    // Step 1: Apply the delta.
    let delta_result = apply_delta(repo, delta)?;

    if !delta_result.success {
        warn!("delta application reported partial failure, skipping build step");
        return Ok((
            delta_result,
            BuildResult {
                success: false,
                exit_code: None,
                log_path: None,
                duration: Duration::ZERO,
                skipped: true,
            },
        ));
    }

    // Step 2: Run the build command.
    //
    // Default the working directory to the repo root if not explicitly set
    // in the build config. This is the expected behavior: the build runs
    // in the repository that just had the delta applied.
    let effective_config = if build_config.working_dir.is_none() {
        let mut cfg = build_config.clone();
        cfg.working_dir = Some(repo.root().to_path_buf());
        cfg
    } else {
        build_config.clone()
    };

    let build_result = run_post_delta_build(&effective_config)?;

    Ok((delta_result, build_result))
}

/// Error type for the combined apply-and-build operation.
///
/// Wraps both delta application errors and build infrastructure errors
/// into a single type for ergonomic error handling.
#[derive(thiserror::Error, Debug)]
pub enum ApplyAndBuildError {
    /// The delta application step failed.
    #[error("delta application failed: {0}")]
    DeltaFailed(#[from] DeltaApplyError),

    /// The build step encountered an infrastructure error.
    ///
    /// Note: a non-zero exit code from the build command is NOT this
    /// variant — it is represented as `BuildResult { success: false }`.
    /// This variant is for spawn failures, I/O errors, and timeouts.
    #[error("build execution failed: {0}")]
    BuildFailed(#[from] BuildError),
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Construct the command that runs a user-supplied command string under the
/// configured interpreter.
///
/// The choice is **not** made here: it belongs to the single
/// `command-execution-shell*` contract owned by
/// [`ah_starting_point::build_shell`], which defaults to `sh -c` on Unix and
/// `%ComSpec% /C` on Windows and is overridable per operating system. Keeping a
/// second copy of the rule here is how the two runners drifted apart before:
/// this one spawned a bare `cmd` (rather than `%ComSpec%`) and applied
/// `CommandLineToArgvW` escaping that `cmd.exe` does not understand.
fn build_shell_command(command: &str) -> std::process::Command {
    ah_starting_point::BuildShell::resolve().command(command)
}

/// Wait for a child process to complete, enforcing an optional timeout.
///
/// If the timeout expires, the child is killed (SIGKILL on Unix) and
/// `Err(BuildError::Timeout)` is returned.
fn wait_with_timeout(
    mut child: std::process::Child,
    timeout: Option<Duration>,
    start: &Instant,
) -> Result<std::process::Output, BuildError> {
    match timeout {
        Some(limit) => {
            // Poll the child process at a reasonable interval to check
            // for timeout expiry. We use a 100ms polling interval as a
            // balance between responsiveness and CPU overhead.
            //
            // A more sophisticated implementation could use platform-specific
            // APIs (e.g. `waitid` with `WNOHANG` on Linux, or
            // `WaitForSingleObject` with a timeout on Windows), but polling
            // is simple and sufficient for build commands that typically run
            // for seconds to minutes.
            loop {
                match child.try_wait()? {
                    Some(status) => {
                        // Process exited. Collect its output.
                        let stdout = read_pipe(child.stdout.take());
                        let stderr = read_pipe(child.stderr.take());
                        return Ok(std::process::Output {
                            status,
                            stdout,
                            stderr,
                        });
                    }
                    None => {
                        if start.elapsed() > limit {
                            warn!(
                                timeout_secs = limit.as_secs(),
                                "build command exceeded timeout, killing process"
                            );
                            // Best-effort kill. The process may have already
                            // exited between try_wait and kill.
                            let _ = child.kill();
                            // Wait for the process to actually exit after kill.
                            let _ = child.wait();
                            return Err(BuildError::Timeout(limit));
                        }
                        std::thread::sleep(Duration::from_millis(100));
                    }
                }
            }
        }
        None => {
            // No timeout — just wait for the child to finish.
            let output = child.reliable_wait_with_output()?;
            Ok(output)
        }
    }
}

/// Read all bytes from an optional pipe handle.
///
/// Returns an empty `Vec` if the pipe is `None`.
fn read_pipe<R: std::io::Read>(pipe: Option<R>) -> Vec<u8> {
    match pipe {
        Some(mut reader) => {
            let mut buf = Vec::new();
            // Best-effort read. If the pipe is broken or the child process
            // was killed, we return whatever we managed to read.
            let _ = std::io::Read::read_to_end(&mut reader, &mut buf);
            buf
        }
        None => Vec::new(),
    }
}

/// Combine stdout and stderr byte buffers into a single UTF-8 string.
///
/// Non-UTF-8 bytes are replaced with the Unicode replacement character
/// (U+FFFD) via `String::from_utf8_lossy`.
fn combine_output(stdout: &[u8], stderr: &[u8]) -> String {
    let mut combined = String::new();
    if !stdout.is_empty() {
        combined.push_str(&String::from_utf8_lossy(stdout));
    }
    if !stderr.is_empty() {
        if !combined.is_empty() && !combined.ends_with('\n') {
            combined.push('\n');
        }
        combined.push_str(&String::from_utf8_lossy(stderr));
    }
    combined
}

/// Write the build output to a log file with a header containing metadata.
///
/// The log file format includes the build command, exit code, and duration
/// as a header, followed by the full combined output. This makes the log
/// self-contained and useful for post-mortem analysis.
fn write_log_file(
    path: &PathBuf,
    output: &str,
    command: &str,
    duration: Duration,
    exit_code: Option<i32>,
) -> Result<(), BuildError> {
    // Ensure the parent directory exists.
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let mut file = std::fs::File::create(path)?;

    // Write a header with build metadata.
    writeln!(file, "=== Post-Delta Build Log ===")?;
    writeln!(file, "Command: {command}")?;
    writeln!(
        file,
        "Exit code: {}",
        exit_code.map(|c| c.to_string()).unwrap_or_else(|| "signal".to_string())
    )?;
    writeln!(file, "Duration: {duration:?}")?;
    writeln!(file, "=== Output ===")?;
    write!(file, "{output}")?;

    trace!(path = ?path, "build log written");

    Ok(())
}

// =========================================================================
// Tests
// =========================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compute::{DeltaConfig, compute_workspace_delta};
    use ah_process_output::ReliableOutput;

    use std::path::Path;
    use std::process::Stdio;

    use ah_repo::VcsRepo;
    use ah_repo::test_helpers::{create_git_repo, git_available};

    /// Helper: create a commit in a git repo by writing a file and committing it.
    ///
    /// Returns the full commit hash of the newly created commit.
    async fn make_commit(repo_path: &Path, filename: &str, content: &str, message: &str) -> String {
        ah_repo::test_helpers::create_commit(repo_path, filename, content, message)
            .await
            .expect("failed to create commit")
    }

    /// Helper: run a git command in a directory and return stdout.
    fn git_cmd(repo_path: &Path, args: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .args(args)
            .current_dir(repo_path)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .reliable_output()
            .expect("failed to execute git command");

        assert!(
            output.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&output.stderr)
        );

        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    /// Helper: clone a git repository into a new temporary directory.
    ///
    /// Uses `git clone --no-hardlinks` to create a fully independent copy.
    /// Returns the path to the clone and the TempDir guard.
    fn clone_repo(source_path: &Path) -> (tempfile::TempDir, std::path::PathBuf) {
        let temp = tempfile::TempDir::new().expect("failed to create temp dir");
        let clone_path = temp.path().join("clone");

        let output = std::process::Command::new("git")
            .args([
                "clone",
                "--no-hardlinks",
                &source_path.to_string_lossy(),
                &clone_path.to_string_lossy(),
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .reliable_output()
            .expect("failed to clone repo");

        assert!(
            output.status.success(),
            "git clone failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );

        // Configure the clone for commits (needed for some operations).
        git_cmd(&clone_path, &["config", "user.email", "test@example.com"]);
        git_cmd(&clone_path, &["config", "user.name", "Test User"]);
        git_cmd(&clone_path, &["config", "commit.gpgsign", "false"]);

        (temp, clone_path)
    }

    /// Helper: read the content of a file in the working copy.
    fn read_file(repo_path: &Path, filename: &str) -> String {
        std::fs::read_to_string(repo_path.join(filename)).expect("failed to read file")
    }

    // =====================================================================
    // Verification Test 1: test_delta_then_build_command_runs
    // =====================================================================

    /// Configured build command runs after delta application.
    ///
    /// Creates a repo with committed changes, computes and applies the
    /// delta to a clone at the ancestor, then runs a build command that
    /// creates a flag file. Verifies the flag file exists and the
    /// `BuildResult` reports success.
    #[tokio::test]
    async fn test_delta_then_build_command_runs() {
        if !git_available() {
            tracing::warn!("skipping test: git command not available");
            return;
        }

        // Create a test log file path for this test.
        let log_dir = tempfile::TempDir::new().expect("failed to create log temp dir");
        let log_file = log_dir.path().join("test_delta_then_build_command_runs.log");

        // Create source repo with an ancestor commit and a new commit.
        let test_repo = create_git_repo(None).await.unwrap();
        let src_path = &test_repo.path;

        let ancestor_commit = git_cmd(src_path, &["rev-parse", "HEAD"]);
        let _commit_b = make_commit(
            src_path,
            "feature.txt",
            "feature content here",
            "Add feature",
        )
        .await;

        // Compute delta from ancestor to current state.
        let src_vcs = VcsRepo::new(src_path).expect("failed to open source VcsRepo");
        let config = DeltaConfig::default();
        let delta = compute_workspace_delta(&src_vcs, &ancestor_commit, &config)
            .expect("delta computation failed");

        // Clone the repo and checkout the ancestor commit.
        let (_clone_guard, clone_path) = clone_repo(src_path);
        git_cmd(&clone_path, &["checkout", &ancestor_commit]);

        // Apply the delta to the clone.
        let target_vcs = VcsRepo::new(&clone_path).expect("failed to open target VcsRepo");
        let delta_result =
            crate::apply::apply_delta(&target_vcs, &delta).expect("delta application failed");
        assert!(delta_result.success, "delta application should succeed");

        // Run the build command: "echo built > flag"
        // This writes the word "built" into a file called "flag" in the
        // working directory, which we can later check to verify the command
        // actually ran.
        let build_config = BuildConfig {
            build_command: Some("echo built > flag".to_string()),
            working_dir: Some(clone_path.clone()),
            log_file: Some(log_file.clone()),
            timeout: Some(Duration::from_secs(30)),
        };

        let build_result = run_post_delta_build(&build_config).expect("build should not error");

        // Verify the build succeeded.
        assert!(build_result.success, "build should succeed");
        assert!(!build_result.skipped, "build should not be skipped");
        assert_eq!(
            build_result.exit_code,
            Some(0),
            "build should exit with code 0"
        );
        assert!(
            build_result.duration > Duration::ZERO,
            "build duration should be non-zero"
        );

        // Verify the flag file was created by the build command.
        let flag_path = clone_path.join("flag");
        assert!(
            flag_path.exists(),
            "flag file should exist after build command"
        );
        let flag_content = read_file(&clone_path, "flag").trim().to_string();
        assert_eq!(flag_content, "built", "flag file should contain 'built'");

        // Verify the log file was written.
        assert!(log_file.exists(), "build log file should exist");
        let log_content = std::fs::read_to_string(&log_file).expect("failed to read log file");
        assert!(
            log_content.contains("Post-Delta Build Log"),
            "log file should contain the header"
        );
        assert!(
            log_content.contains("echo built > flag"),
            "log file should contain the command"
        );
        assert!(
            log_content.contains("Exit code: 0"),
            "log file should record exit code 0"
        );

        // Verify the log path is reported in the result.
        assert_eq!(
            build_result.log_path.as_ref(),
            Some(&log_file),
            "log_path should match the configured log file"
        );

        // Verify the delta-applied file is still present alongside the
        // build artifact.
        let feature_content = read_file(&clone_path, "feature.txt");
        assert_eq!(
            feature_content, "feature content here",
            "delta-applied file should still be present after build"
        );
    }

    // =====================================================================
    // Verification Test 2: test_delta_no_build_command_skips
    // =====================================================================

    /// No build command configured means delta-only, no error.
    ///
    /// Creates a repo, computes and applies a delta, then calls
    /// `run_post_delta_build` with `build_command = None`. Verifies the
    /// result is `skipped = true` and the workspace is intact.
    #[tokio::test]
    async fn test_delta_no_build_command_skips() {
        if !git_available() {
            tracing::warn!("skipping test: git command not available");
            return;
        }

        // Create source repo with an ancestor commit and a new commit.
        let test_repo = create_git_repo(None).await.unwrap();
        let src_path = &test_repo.path;

        let ancestor_commit = git_cmd(src_path, &["rev-parse", "HEAD"]);
        let _commit_b =
            make_commit(src_path, "app.txt", "application code", "Add application").await;

        // Compute delta.
        let src_vcs = VcsRepo::new(src_path).expect("failed to open source VcsRepo");
        let config = DeltaConfig::default();
        let delta = compute_workspace_delta(&src_vcs, &ancestor_commit, &config)
            .expect("delta computation failed");

        // Clone, checkout ancestor, apply delta.
        let (_clone_guard, clone_path) = clone_repo(src_path);
        git_cmd(&clone_path, &["checkout", &ancestor_commit]);

        let target_vcs = VcsRepo::new(&clone_path).expect("failed to open target VcsRepo");
        let delta_result =
            crate::apply::apply_delta(&target_vcs, &delta).expect("delta application failed");
        assert!(delta_result.success, "delta application should succeed");

        // Run with no build command configured (delta-only mode).
        let build_config = BuildConfig {
            build_command: None,
            working_dir: Some(clone_path.clone()),
            log_file: None,
            timeout: None,
        };

        let build_result = run_post_delta_build(&build_config).expect("build should not error");

        // Verify the build was skipped.
        assert!(build_result.skipped, "build should be skipped");
        assert!(
            build_result.success,
            "skipped build should report success (no error)"
        );
        assert_eq!(
            build_result.exit_code, None,
            "skipped build should have no exit code"
        );
        assert_eq!(
            build_result.duration,
            Duration::ZERO,
            "skipped build should have zero duration"
        );
        assert!(
            build_result.log_path.is_none(),
            "skipped build should have no log path"
        );

        // Verify the workspace is intact after delta-only mode.
        let app_content = read_file(&clone_path, "app.txt");
        assert_eq!(
            app_content, "application code",
            "delta-applied file should be intact after skipped build"
        );

        // Also test with an empty string command (should also skip).
        let empty_config = BuildConfig {
            build_command: Some(String::new()),
            working_dir: Some(clone_path.clone()),
            log_file: None,
            timeout: None,
        };

        let empty_result = run_post_delta_build(&empty_config).expect("build should not error");
        assert!(
            empty_result.skipped,
            "empty command string should also skip"
        );
    }

    // =====================================================================
    // Verification Test 3: test_delta_build_failure_keeps_workspace
    // =====================================================================

    /// Build failure does not discard the delta-applied workspace.
    ///
    /// Creates a repo, computes and applies a delta, then runs a build
    /// command that intentionally fails (`exit 1`). Verifies that:
    /// - `BuildResult.success` is `false`
    /// - The delta-applied workspace files are still present
    /// - The exit code is captured
    #[tokio::test]
    async fn test_delta_build_failure_keeps_workspace() {
        if !git_available() {
            tracing::warn!("skipping test: git command not available");
            return;
        }

        // Create a test log file path for this test.
        let log_dir = tempfile::TempDir::new().expect("failed to create log temp dir");
        let log_file = log_dir.path().join("test_delta_build_failure_keeps_workspace.log");

        // Create source repo with some changes.
        let test_repo = create_git_repo(None).await.unwrap();
        let src_path = &test_repo.path;

        let ancestor_commit = git_cmd(src_path, &["rev-parse", "HEAD"]);
        let _commit_b = make_commit(src_path, "data.txt", "important data", "Add data").await;
        let _commit_c =
            make_commit(src_path, "config.txt", "configuration values", "Add config").await;

        // Compute delta.
        let src_vcs = VcsRepo::new(src_path).expect("failed to open source VcsRepo");
        let config = DeltaConfig::default();
        let delta = compute_workspace_delta(&src_vcs, &ancestor_commit, &config)
            .expect("delta computation failed");

        // Clone, checkout ancestor, apply delta.
        let (_clone_guard, clone_path) = clone_repo(src_path);
        git_cmd(&clone_path, &["checkout", &ancestor_commit]);

        let target_vcs = VcsRepo::new(&clone_path).expect("failed to open target VcsRepo");
        let delta_result =
            crate::apply::apply_delta(&target_vcs, &delta).expect("delta application failed");
        assert!(delta_result.success, "delta application should succeed");

        // Verify files exist before the build attempt.
        assert!(
            clone_path.join("data.txt").exists(),
            "data.txt should exist before build"
        );
        assert!(
            clone_path.join("config.txt").exists(),
            "config.txt should exist before build"
        );

        // Run a build command that fails.
        let build_config = BuildConfig {
            build_command: Some("exit 1".to_string()),
            working_dir: Some(clone_path.clone()),
            log_file: Some(log_file.clone()),
            timeout: Some(Duration::from_secs(30)),
        };

        let build_result = run_post_delta_build(&build_config).expect("build should not error");

        // Verify the build failed.
        assert!(!build_result.success, "build should report failure");
        assert!(!build_result.skipped, "build should not be skipped");
        assert_eq!(
            build_result.exit_code,
            Some(1),
            "build should exit with code 1"
        );

        // Critically: verify the delta-applied workspace is NOT rolled back.
        // All files from the delta should still be present.
        assert!(
            clone_path.join("data.txt").exists(),
            "data.txt should still exist after failed build"
        );
        assert!(
            clone_path.join("config.txt").exists(),
            "config.txt should still exist after failed build"
        );

        let data_content = read_file(&clone_path, "data.txt");
        assert_eq!(
            data_content, "important data",
            "data.txt content should be preserved after failed build"
        );

        let config_content = read_file(&clone_path, "config.txt");
        assert_eq!(
            config_content, "configuration values",
            "config.txt content should be preserved after failed build"
        );

        // Verify the log file records the failure.
        assert!(log_file.exists(), "build log file should exist");
        let log_content = std::fs::read_to_string(&log_file).expect("failed to read log file");
        assert!(
            log_content.contains("Exit code: 1"),
            "log file should record exit code 1"
        );
    }

    // =====================================================================
    // Unit tests for internal helpers
    // =====================================================================

    /// Verify that `combine_output` merges stdout and stderr correctly.
    #[test]
    fn test_combine_output_merging() {
        // Both empty.
        assert_eq!(combine_output(b"", b""), "");

        // Only stdout.
        assert_eq!(combine_output(b"hello\n", b""), "hello\n");

        // Only stderr.
        assert_eq!(combine_output(b"", b"error\n"), "error\n");

        // Both present, stdout has trailing newline.
        assert_eq!(combine_output(b"out\n", b"err\n"), "out\nerr\n");

        // Both present, stdout lacks trailing newline.
        assert_eq!(combine_output(b"out", b"err"), "out\nerr");
    }

    /// Verify that `BuildConfig::default()` produces delta-only mode.
    #[test]
    fn test_build_config_default_is_delta_only() {
        let config = BuildConfig::default();
        assert!(config.build_command.is_none());
        assert!(config.working_dir.is_none());
        assert!(config.log_file.is_none());
        assert!(config.timeout.is_none());
    }

    /// Verify that `apply_delta_and_build` with `build_command = None`
    /// still applies the delta and returns a skipped build result.
    #[tokio::test]
    async fn test_apply_delta_and_build_delta_only() {
        if !git_available() {
            tracing::warn!("skipping test: git command not available");
            return;
        }

        // Create source repo with committed changes.
        let test_repo = create_git_repo(None).await.unwrap();
        let src_path = &test_repo.path;

        let ancestor_commit = git_cmd(src_path, &["rev-parse", "HEAD"]);
        let _commit_b = make_commit(src_path, "lib.txt", "library code", "Add lib").await;

        // Compute delta.
        let src_vcs = VcsRepo::new(src_path).expect("failed to open source VcsRepo");
        let delta_config = DeltaConfig::default();
        let delta = compute_workspace_delta(&src_vcs, &ancestor_commit, &delta_config)
            .expect("delta computation failed");

        // Clone, checkout ancestor.
        let (_clone_guard, clone_path) = clone_repo(src_path);
        git_cmd(&clone_path, &["checkout", &ancestor_commit]);

        let target_vcs = VcsRepo::new(&clone_path).expect("failed to open target VcsRepo");

        // Use the combined apply_delta_and_build with no build command.
        let build_config = BuildConfig::default();
        let (delta_result, build_result) =
            apply_delta_and_build(&target_vcs, &delta, &build_config)
                .expect("apply_delta_and_build should succeed");

        assert!(delta_result.success, "delta should succeed");
        assert!(build_result.skipped, "build should be skipped");

        // Verify file was applied.
        let lib_content = read_file(&clone_path, "lib.txt");
        assert_eq!(lib_content, "library code");
    }

    /// Verify that `apply_delta_and_build` runs the build command after
    /// a successful delta application.
    #[tokio::test]
    async fn test_apply_delta_and_build_with_command() {
        if !git_available() {
            tracing::warn!("skipping test: git command not available");
            return;
        }

        // Create source repo with committed changes.
        let test_repo = create_git_repo(None).await.unwrap();
        let src_path = &test_repo.path;

        let ancestor_commit = git_cmd(src_path, &["rev-parse", "HEAD"]);
        let _commit_b = make_commit(src_path, "src.txt", "source code", "Add source").await;

        // Compute delta.
        let src_vcs = VcsRepo::new(src_path).expect("failed to open source VcsRepo");
        let delta_config = DeltaConfig::default();
        let delta = compute_workspace_delta(&src_vcs, &ancestor_commit, &delta_config)
            .expect("delta computation failed");

        // Clone, checkout ancestor.
        let (_clone_guard, clone_path) = clone_repo(src_path);
        git_cmd(&clone_path, &["checkout", &ancestor_commit]);

        let target_vcs = VcsRepo::new(&clone_path).expect("failed to open target VcsRepo");

        // Use the combined function with a build command.
        let build_config = BuildConfig {
            build_command: Some("echo combined > marker".to_string()),
            working_dir: None, // Should default to repo root
            log_file: None,
            timeout: Some(Duration::from_secs(30)),
        };

        let (delta_result, build_result) =
            apply_delta_and_build(&target_vcs, &delta, &build_config)
                .expect("apply_delta_and_build should succeed");

        assert!(delta_result.success, "delta should succeed");
        assert!(build_result.success, "build should succeed");
        assert!(!build_result.skipped, "build should not be skipped");

        // Verify the build command ran in the repo root.
        let marker_content = read_file(&clone_path, "marker").trim().to_string();
        assert_eq!(marker_content, "combined");
    }
}
