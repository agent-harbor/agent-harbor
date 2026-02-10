// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! External test harness using libtest-mimic for YAML-defined tests.
//!
//! This harness allows nextest (and standard cargo test) to discover and run external tests
//! defined in YAML files. Each YAML test becomes a separate test case that can be filtered,
//! timed, and reported independently.
//!
//! # Purpose
//!
//! The external harness bridges the gap between YAML-based test definitions (which describe
//! commands to execute) and Rust's test infrastructure. This enables:
//!
//! - **Test filtering**: Run specific external tests with `cargo test ext::db_migration`
//! - **Nextest integration**: Full support for nextest's parallel execution and reporting
//! - **Unified test catalog**: External tests appear alongside Rust tests in test reports
//!
//! # Test Naming Convention
//!
//! External tests are prefixed with `ext::` to distinguish them from Rust tests:
//! - `ext::db_migration`
//! - `ext::api_smoke`
//!
//! This allows nextest filtering: `cargo nextest run -E 'test(ext::)'`
//!
//! # Discovery
//!
//! The harness discovers YAML test files from two locations:
//! 1. `{crate}/tests/catalog/` - Crate-specific tests (e.g., smoke tests for cargo-test-catalog)
//! 2. `{workspace}/tests/catalog/` - Workspace-wide tests (e.g., AgentFS sandbox integration tests)
//!
//! Each `.yml` or `.yaml` file in these directories (recursively) is parsed for test definitions.
//! Tests from both locations are merged, with duplicate IDs being skipped with a warning.
//!
//! # Usage
//!
//! ```bash
//! # List all external tests
//! cargo test --test external_harness -- --list
//!
//! # List in terse format (for nextest discovery)
//! cargo test --test external_harness -- --list --format terse
//!
//! # Run all external tests
//! cargo test --test external_harness
//!
//! # Run a specific external test
//! cargo test --test external_harness -- ext::db_migration
//!
//! # With nextest
//! cargo nextest run --test external_harness
//! cargo nextest run -E 'test(ext::)'
//! ```
//!
//! # Implementation Notes
//!
//! This file implements M21 (External Test Harness Scaffold) and M22 (External Test Execution)
//! of the Testing Reforms initiative. Test execution uses the `execution` module which provides:
//! - Process spawning with command and arguments
//! - Working directory and environment variable configuration
//! - Timeout enforcement with process termination
//! - Exit code mapping to pass/fail
//! - stdout/stderr capture for failure reporting
//!
//! See also:
//! - [libtest-mimic documentation](https://docs.rs/libtest-mimic)
//! - [nextest custom test harness guide](https://nexte.st/book/custom-test-harnesses.html)

use std::env;
use std::path::{Path, PathBuf};

use libtest_mimic::{Arguments, Failed, Trial};

use cargo_test_catalog::execution::concurrency::{LockConfig, acquire_locks_for_test};
use cargo_test_catalog::execution::{ExecutionConfig, execute_test};
use cargo_test_catalog::yaml::ExternalTestDefinition;
use cargo_test_catalog::yaml::discovery::{DiscoveryConfig, discover_yaml_tests};

/// Prefix for external test names in the test catalog.
///
/// External tests are named `ext::<id>` to distinguish them from Rust tests and to enable
/// easy filtering with nextest expressions like `test(ext::)`.
const EXTERNAL_TEST_PREFIX: &str = "ext::";

fn current_platform_tag() -> &'static str {
    if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(target_os = "linux") {
        "linux"
    } else if cfg!(target_os = "windows") {
        "windows"
    } else {
        "unknown"
    }
}

fn platform_matches_requirement(required_platform: &str) -> bool {
    required_platform.trim().eq_ignore_ascii_case(current_platform_tag())
}

fn command_exists(command: &str) -> bool {
    if command.contains(std::path::MAIN_SEPARATOR) {
        return Path::new(command).is_file();
    }

    let Some(path_var) = env::var_os("PATH") else {
        return false;
    };

    env::split_paths(&path_var).any(|dir| {
        #[cfg(windows)]
        {
            let mut candidates = vec![dir.join(command)];
            for ext in [".exe", ".cmd", ".bat"] {
                candidates.push(dir.join(format!("{command}{ext}")));
            }
            candidates.into_iter().any(|candidate| candidate.is_file())
        }

        #[cfg(not(windows))]
        {
            dir.join(command).is_file()
        }
    })
}

#[cfg(unix)]
fn derive_agentfs_socket_path() -> PathBuf {
    if let Ok(path) = env::var("AGENTFS_SOCKET") {
        return PathBuf::from(path);
    }
    if let Ok(path) = env::var("AGENTFS_FUSE_SOCKET_PATH") {
        return PathBuf::from(path);
    }
    if let Ok(path) = env::var("AGENTFS_INTERPOSE_SOCKET") {
        return PathBuf::from(path);
    }

    if cfg!(target_os = "macos") {
        let runtime_base = env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| {
            let home = env::var("HOME").unwrap_or_else(|_| ".".to_string());
            format!("{home}/Library/Caches/agent-harbor/run")
        });
        PathBuf::from(runtime_base).join("agentfs-interpose").join("agentfs.sock")
    } else {
        let runtime_base = env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| {
            let uid = env::var("UID").unwrap_or_else(|_| "0".to_string());
            format!("/run/user/{uid}")
        });
        PathBuf::from(runtime_base).join("agentfsd").join("ah-fs-snapshots-daemon")
    }
}

fn check_requirement(requirement: &str) -> Result<(), String> {
    match requirement {
        "agentfs-daemon" => {
            let enabled = env::var("AH_ENABLE_AGENTFS_PROVIDER").ok().as_deref() == Some("1");
            if !enabled {
                return Err("AH_ENABLE_AGENTFS_PROVIDER=1 is not set".to_string());
            }

            #[cfg(unix)]
            {
                let socket_path = derive_agentfs_socket_path();
                if !socket_path.exists() {
                    return Err(format!(
                        "AgentFS socket missing at {}",
                        socket_path.display()
                    ));
                }

                match std::os::unix::net::UnixStream::connect(&socket_path) {
                    Ok(stream) => {
                        drop(stream);
                        Ok(())
                    }
                    Err(err) => Err(format!(
                        "AgentFS socket not connectable at {} ({})",
                        socket_path.display(),
                        err
                    )),
                }
            }

            #[cfg(not(unix))]
            {
                Err("agentfs-daemon requirement is unsupported on non-Unix platforms".to_string())
            }
        }
        other => {
            if command_exists(other) {
                Ok(())
            } else {
                Err(format!("required command '{}' not found in PATH", other))
            }
        }
    }
}

/// Create a libtest-mimic Trial from an external test definition.
///
/// This function converts a YAML test definition into a Trial that can be run by
/// libtest-mimic. The test name follows the `ext::<id>` convention for easy filtering.
///
/// If the test has a `skip_in_ci` reason and the `CI` environment variable is set,
/// the test is skipped and recorded via `ci-skip-tracker` so it appears in the
/// PR skipped-tests report.
///
/// # Arguments
///
/// * `test` - The external test definition from a YAML file.
/// * `cwd_override` - Optional working directory override (e.g., workspace root for workspace tests).
///
/// # Returns
///
/// A Trial configured with the test name and a stub execution function.
fn create_trial(test: ExternalTestDefinition, cwd_override: Option<PathBuf>) -> Trial {
    fn current_platform_tag() -> &'static str {
        if cfg!(target_os = "linux") {
            "linux"
        } else if cfg!(target_os = "macos") {
            "macos"
        } else if cfg!(target_os = "windows") {
            "windows"
        } else {
            "unknown"
        }
    }

    fn agentfs_daemon_socket_exists() -> bool {
        use std::path::Path;

        // Keep this logic aligned with:
        // crates/ah-fs-snapshots-daemon/src/client.rs:get_default_socket_path
        if let Ok(socket_path) = std::env::var("AH_FS_SNAPSHOTS_DAEMON_SOCKET") {
            return Path::new(&socket_path).exists();
        }

        #[cfg(target_os = "macos")]
        {
            if let Ok(home) = std::env::var("HOME") {
                let candidate = PathBuf::from(home)
                    .join("Library")
                    .join("Caches")
                    .join("agent-harbor")
                    .join("run")
                    .join("agentfsd")
                    .join("ah-fs-snapshots-daemon");
                if candidate.exists() {
                    return true;
                }
            }
        }

        #[cfg(target_os = "linux")]
        {
            if let Ok(runtime_dir) = std::env::var("XDG_RUNTIME_DIR") {
                let candidate =
                    PathBuf::from(runtime_dir).join("agentfsd").join("ah-fs-snapshots-daemon");
                if candidate.exists() {
                    return true;
                }
            }
        }

        Path::new("/tmp/agent-harbor/ah-fs-snapshots-daemon").exists()
    }

    /// Check whether the current process has the ability to call chroot(2).
    ///
    /// The AgentFS sandbox relies on chroot for filesystem isolation. This
    /// requires either running as root (uid 0) or having the
    /// CAP_SYS_CHROOT Linux capability set on the process.
    ///
    /// We check the effective UID via /proc/self/status on Linux and
    /// the `id -u` command on other Unix systems.
    fn has_chroot_capability() -> bool {
        // On Linux, check both euid and CAP_SYS_CHROOT via /proc/self/status.
        #[cfg(target_os = "linux")]
        {
            if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
                for line in status.lines() {
                    // Check effective UID — root (0) always has chroot.
                    if let Some(uid_str) = line.strip_prefix("Uid:\t") {
                        // Format: real effective saved filesystem (tab-separated)
                        let fields: Vec<&str> = uid_str.split_whitespace().collect();
                        if let Some(euid) = fields.get(1) {
                            if *euid == "0" {
                                return true;
                            }
                        }
                    }
                    // Check capability bitmask — CAP_SYS_CHROOT is bit 18.
                    if let Some(hex) = line.strip_prefix("CapEff:\t") {
                        if let Ok(caps) = u64::from_str_radix(hex.trim(), 16) {
                            const CAP_SYS_CHROOT: u64 = 1 << 18;
                            if caps & CAP_SYS_CHROOT != 0 {
                                return true;
                            }
                        }
                    }
                }
            }
        }

        // Fallback for non-Linux Unix: check `id -u`.
        #[cfg(unix)]
        {
            if let Ok(output) = std::process::Command::new("id").arg("-u").output() {
                if let Ok(uid) = String::from_utf8_lossy(&output.stdout).trim().parse::<u32>() {
                    return uid == 0;
                }
            }
        }

        false
    }

    // Use ext:: prefix for consistent naming and filtering
    let test_name = format!("{}{}", EXTERNAL_TEST_PREFIX, test.id);

    // Clone the test for use in the closure
    let test_clone = test;
    let test_name_for_closure = test_name.clone();

    // Mark tests as ignored when the current platform does not match the
    // YAML-defined platform constraint.
    let mut ignore_reason: Option<String> = None;
    if let Some(ref platform) = test_clone.platform {
        let normalized = platform.trim().to_ascii_lowercase();
        if !normalized.is_empty() && normalized != current_platform_tag() {
            ignore_reason = Some(format!(
                "platform mismatch (required={}, current={})",
                normalized,
                current_platform_tag()
            ));
        }
    }

    // Mark tests as ignored when required runtime infrastructure is not present.
    if ignore_reason.is_none() {
        for req in &test_clone.requires {
            match req.trim().to_ascii_lowercase().as_str() {
                "agentfs-daemon" => {
                    if !agentfs_daemon_socket_exists() {
                        ignore_reason = Some("missing agentfs-daemon".to_string());
                        break;
                    }
                }
                "chroot" => {
                    if !has_chroot_capability() {
                        ignore_reason = Some(
                            "chroot not available (requires root or CAP_SYS_CHROOT)".to_string(),
                        );
                        break;
                    }
                }
                _ => {
                    // Unknown requirements are treated as satisfied for now.
                    // This keeps the harness backwards-compatible while we
                    // incrementally add checks for known requirements.
                }
            }
        }
    }

    let mut trial = Trial::test(test_name, move || {
        // Check if this test should be skipped in CI.
        //
        // When `skip_in_ci` is set and the CI environment variable is present,
        // we record the skip (so it appears in the PR skipped-tests report)
        // and return Ok(()) to mark it as passed. This matches the behavior
        // of the `skip_in_ci!` macro used by regular Rust tests.
        if let Some(ref reason) = test_clone.skip_in_ci {
            if ci_skip_tracker::is_ci() {
                ci_skip_tracker::record_skipped_test(&test_name_for_closure, reason);
                return Ok(());
            }
        }

        if let Some(ref required_platform) = test_clone.platform {
            if !platform_matches_requirement(required_platform) {
                eprintln!(
                    "Skipping {}: platform '{}' required, current platform is '{}'",
                    test_name_for_closure,
                    required_platform,
                    current_platform_tag()
                );
                return Ok(());
            }
        }

        for requirement in &test_clone.requires {
            if let Err(reason) = check_requirement(requirement) {
                eprintln!(
                    "Skipping {}: requirement '{}' not satisfied ({})",
                    test_name_for_closure, requirement, reason
                );
                return Ok(());
            }
        }

        // Execute the test command using the execution module (M22 implementation)
        //
        // This:
        // 1. Acquires concurrency locks based on test constraints (M23)
        // 2. Executes the command with the specified args, env, and cwd
        // 3. Compares the exit code with expected_exit_code
        // 4. Handles timeouts with process termination
        // 5. Returns Ok(()) for success or Err(Failed::from(...)) for failure
        // 6. Releases locks automatically when _locks goes out of scope

        // Acquire concurrency locks if the test has any constraints
        // (serial_group, exclusive, or max_parallel)
        let lock_config = LockConfig::default();
        let _locks = acquire_locks_for_test(&test_clone, &lock_config)
            .map_err(|e| Failed::from(format!("failed to acquire concurrency locks: {}", e)))?;

        let config = ExecutionConfig {
            test: test_clone,
            cwd_override: cwd_override.clone(),
        };

        match execute_test(&config) {
            Ok(result) => {
                if result.success {
                    // Test passed - return success
                    Ok(())
                } else {
                    // Test failed - format the failure for reporting
                    Err(Failed::from(result.format_failure()))
                }
            }
            Err(e) => {
                // Infrastructure error (command not found, invalid cwd, etc.)
                Err(Failed::from(e.to_string()))
            }
        }
        // _locks dropped here, releasing all concurrency locks
    })
    .with_ignored_flag(ignore_reason.is_some());

    if let Some(reason) = ignore_reason {
        trial = trial.with_kind(format!("ignored: {}", reason));
    }

    trial
}

/// Find the workspace root by walking up from a directory looking for Cargo.toml with [workspace].
///
/// Returns None if no workspace root is found.
fn find_workspace_root(start: &std::path::Path) -> Option<PathBuf> {
    let mut current = start.to_path_buf();
    loop {
        let cargo_toml = current.join("Cargo.toml");
        if cargo_toml.exists() {
            // Check if this Cargo.toml defines a workspace
            if let Ok(content) = std::fs::read_to_string(&cargo_toml) {
                if content.contains("[workspace]") {
                    return Some(current);
                }
            }
        }
        if !current.pop() {
            break;
        }
    }
    None
}

/// Discover YAML tests and convert them to libtest-mimic trials.
///
/// This function searches for YAML test files in two locations:
/// 1. `{crate}/tests/catalog/` - Crate-specific tests
/// 2. `{workspace}/tests/catalog/` - Workspace-wide tests (e.g., AgentFS sandbox tests)
///
/// Tests from both locations are merged into a single list. If duplicate test IDs
/// are found across locations, an error is reported.
///
/// # Returns
///
/// A vector of Trials, one for each discovered YAML test. If discovery fails,
/// an error is printed and an empty vector is returned (allowing the harness
/// to run without crashing).
fn discover_tests() -> Vec<Trial> {
    // Determine the crate directory for discovery
    // In tests, CARGO_MANIFEST_DIR points to the crate directory
    let manifest_dir =
        std::env::var("CARGO_MANIFEST_DIR").map(PathBuf::from).unwrap_or_else(|_| {
            // Fall back to current directory if CARGO_MANIFEST_DIR is not set
            // This can happen when running the binary directly
            std::env::current_dir().expect("failed to get current directory")
        });

    let mut all_tests = Vec::new();
    let mut total_files = 0;
    let mut all_warnings = Vec::new();
    let mut seen_ids = std::collections::HashSet::new();

    // Track which cwd_override to use for each test
    let mut test_cwd_overrides: std::collections::HashMap<String, Option<PathBuf>> =
        std::collections::HashMap::new();

    // 1. Discover crate-level tests from {manifest_dir}/tests/catalog/
    let crate_config = DiscoveryConfig::default_for_project(manifest_dir.clone());
    match discover_yaml_tests(&crate_config) {
        Ok(result) => {
            total_files += result.files_found;
            for warning in result.warnings {
                all_warnings.push(format!("[crate] {}", warning));
            }
            for test in result.tests {
                seen_ids.insert(test.id.clone());
                // Crate-level tests run from the crate directory
                test_cwd_overrides.insert(test.id.clone(), Some(manifest_dir.clone()));
                all_tests.push(test);
            }
        }
        Err(e) => {
            eprintln!("Warning: Failed to discover crate-level YAML tests: {}", e);
        }
    }

    // 2. Discover workspace-level tests from {workspace_root}/tests/catalog/
    let workspace_root = find_workspace_root(&manifest_dir);
    if let Some(ref ws_root) = workspace_root {
        // Only discover if workspace root is different from manifest dir
        if ws_root != &manifest_dir {
            let workspace_config = DiscoveryConfig::default_for_project(ws_root.clone());
            match discover_yaml_tests(&workspace_config) {
                Ok(result) => {
                    total_files += result.files_found;
                    for warning in result.warnings {
                        all_warnings.push(format!("[workspace] {}", warning));
                    }
                    for test in result.tests {
                        if seen_ids.contains(&test.id) {
                            eprintln!(
                                "Warning: Duplicate test ID '{}' found in workspace tests, skipping",
                                test.id
                            );
                        } else {
                            seen_ids.insert(test.id.clone());
                            // Workspace-level tests run from the workspace root
                            test_cwd_overrides.insert(test.id.clone(), Some(ws_root.clone()));
                            all_tests.push(test);
                        }
                    }
                }
                Err(e) => {
                    eprintln!(
                        "Warning: Failed to discover workspace-level YAML tests: {}",
                        e
                    );
                }
            }
        }
    }

    // Log discovery statistics (only visible with --nocapture or on failure)
    if !all_tests.is_empty() {
        eprintln!(
            "Discovered {} test{} from {} file{}",
            all_tests.len(),
            if all_tests.len() == 1 { "" } else { "s" },
            total_files,
            if total_files == 1 { "" } else { "s" }
        );
    }

    // Log any warnings from discovery
    for warning in &all_warnings {
        eprintln!("Warning: {}", warning);
    }

    // Sort tests by ID for deterministic ordering
    all_tests.sort_by(|a, b| a.id.cmp(&b.id));

    // Convert each test definition to a Trial with its cwd_override
    all_tests
        .into_iter()
        .map(|test| {
            let cwd_override = test_cwd_overrides.get(&test.id).cloned().flatten();
            create_trial(test, cwd_override)
        })
        .collect()
}

fn main() {
    // Parse command-line arguments (--list, --test-threads, filters, etc.)
    // libtest-mimic handles all the standard test harness flags
    let args = Arguments::from_args();

    // Discover YAML tests and convert to trials
    let tests = discover_tests();

    // Run the tests using libtest-mimic
    // This handles:
    // - --list: Print test names without running them
    // - --list --format terse: Print just the test names (for nextest)
    // - Test filtering based on positional arguments
    // - Parallel execution control with --test-threads
    // - Result reporting
    libtest_mimic::run(&args, tests).exit();
}

// Unit tests for the harness functions are placed in src/yaml/discovery.rs
// since they need access to the discovery logic which is tested there.
//
// This file is a custom test harness (harness = false) which means the #[cfg(test)]
// module below would run with standard harness, not with this custom harness.
// To avoid confusion, we keep the tests in the library module.
