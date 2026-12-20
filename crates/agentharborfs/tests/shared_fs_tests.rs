// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Test code may use eprintln! for skip messages per Logging Guidelines
// (see specs/Logging-Guidelines.md "Test Code" section)
#![allow(clippy::disallowed_methods)]

//! Shared filesystem integration tests that run against Interpose, FUSE, and FSKit backends.
//!
//! These tests execute the filesystem-agnostic test commands from the `agentharborfs-e2e-test-helper`
//! binary against both transport modes, ensuring consistent behavior across backends.
//!
//! # Running the Tests
//!
//! These tests are part of the regular test suite and run with `cargo test` or `just test-rust`.
//! They gracefully skip when the required infrastructure is not available:
//!
//! - For FUSE mode: macFUSE installed and the `agentharborfs-fuse-host` binary built
//! - For Interpose mode: macOS with `agentharborfs-daemon` and `libagentharborfs_interpose_shim.dylib` built
//! - For FSKit mode: macOS 15.4+ with the AgentHarborFS FSKit extension activated
//! - For all modes: The `agentharborfs-e2e-test-helper` binary must be built
//!
//! When prerequisites are not met, tests emit a skip message and return successfully,
//! allowing the test suite to pass even on systems without FUSE or interpose support.

use agentharborfs::config::{BackstoreSpec, ModeConfig};
use agentharborfs::modes::{FSKitMode, FuseMode, InterposeMode, WinFspMode};
use agentharborfs::{AgentHarborFsError, AgentHarborFsMode, SetupResult};
use ah_process_output::ReliableOutput;
use ci_skip_tracker::skip_void;
use rstest::rstest;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

mod open_pairing;
use open_pairing::{CLOSE_DEADLINE, PairingCheck};

/// Transport type for test parametrization. Variants are declared
/// unconditionally so the supporting `transport_available` /
/// `create_mode` match arms remain exhaustive on every platform, but
/// rstest only constructs the variants that map to a real transport on
/// the current host (see the platform-gated `#[cfg_attr(..., case::...)]`
/// blocks below).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
enum Transport {
    Interpose,
    Fuse,
    FSKit,
    WinFsp,
}

impl std::fmt::Display for Transport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Transport::Interpose => write!(f, "interpose"),
            Transport::Fuse => write!(f, "fuse"),
            Transport::FSKit => write!(f, "fskit"),
            Transport::WinFsp => write!(f, "winfsp"),
        }
    }
}

/// Backstore configuration for FSKit-specific tests.
#[derive(Debug, Clone, Copy)]
enum BackstoreConfig {
    InMemory,
    // Only constructed by the macOS-gated `case::fskit_bump` row in
    // `emit_full_transport_cases!`; clippy's dead-code pass on Linux/Windows
    // sees the variant as unused otherwise.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    BumpAllocator,
}

/// Find the agentharborfs-e2e-test-helper binary path.
fn find_test_helper_path() -> Result<PathBuf, String> {
    // Honors CARGO_TARGET_DIR, which the devshell relocates out of the worktree.
    if let Some(helper_path) = ah_test_paths::find_executable("agentharborfs-e2e-test-helper") {
        return Ok(helper_path);
    }
    Err(format!(
        "agentharborfs-e2e-test-helper binary not found under {}. Build with: cargo build -p agentharborfs-e2e-tests",
        ah_test_paths::target_dir().display()
    ))
}

/// Check that the test helper binary exists, skip if not.
/// Must be called before expensive setup (mount creation).
macro_rules! require_test_helper {
    ($transport:expr) => {
        if find_test_helper_path().is_err() {
            let msg = "agentharborfs-e2e-test-helper not built (run: cargo build -p agentharborfs-e2e-tests)";
            assert!(
                !transport_is_mandatory($transport),
                "{msg} — required for the mandatory WinFSP transport on Windows"
            );
            skip_void!(msg);
        }
    };
}

/// Counter for generating unique test subdirectory names within a pre-existing mount.
static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Well-known path for the pre-existing FSKit InMemory test filesystem.
/// Created by `just create-test-filesystems` and persisted across test runs.
const PREEXISTING_FSKIT_MOUNT: &str = ".cache/agent-harbor/fskit_mount";

/// Per-test BumpAllocator capacity for fresh FSKit mounts.
///
/// The large-file conformance case seeks past 2 GiB and writes a byte. Keep
/// this comfortably above that workload while staying far below the old 20 GiB
/// default that caused unnecessary disk pressure during full-suite runs.
const BUMP_ALLOCATOR_TEST_DEVICE_SIZE_MB: u32 = 4096;

const REUSABLE_MOUNT_HEALTH_PROBE_BYTES: u64 = 2;

/// InMemory grows a file's backing `Vec` to its logical length. The large-file
/// test seeks to 2 GiB + 1 and writes one byte, so it needs 2 GiB + 2 bytes even
/// though the operation is sparse at the VFS layer. Include the health probe's
/// retained allocation so an exact-boundary admission remains sufficient.
const LARGE_FILE_2GB_REQUIRED_CAPACITY_BYTES: u64 =
    2 * 1024 * 1024 * 1024 + 2 + REUSABLE_MOUNT_HEALTH_PROBE_BYTES;

#[derive(Debug, PartialEq, Eq)]
enum ReusableMountCapacity {
    Sufficient { available_bytes: u64 },
    Insufficient { available_bytes: u64 },
    ProbeFailed,
}

/// Assess whether a capacity probe can safely admit a workload to a reusable mount.
///
/// `statvfs(2)` reports capacity as a block count and fragment size. Treat an
/// unavailable probe, a nonsensical zero fragment size, or multiplication
/// overflow as indeterminate so callers use an isolated mount instead.
fn assess_reusable_mount_capacity(
    probe: Option<(u64, u64)>,
    required_bytes: u64,
) -> ReusableMountCapacity {
    let Some((available_blocks, fragment_size)) = probe else {
        return ReusableMountCapacity::ProbeFailed;
    };
    if fragment_size == 0 {
        return ReusableMountCapacity::ProbeFailed;
    }
    let Some(available_bytes) = available_blocks.checked_mul(fragment_size) else {
        return ReusableMountCapacity::ProbeFailed;
    };

    if available_bytes >= required_bytes {
        ReusableMountCapacity::Sufficient { available_bytes }
    } else {
        ReusableMountCapacity::Insufficient { available_bytes }
    }
}

#[cfg(unix)]
fn statvfs_value_to_u64<T: TryInto<u64>>(value: T) -> Option<u64> {
    value.try_into().ok()
}

fn probe_reusable_mount_capacity(mount_point: &Path) -> Option<(u64, u64)> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;

        let path = std::ffi::CString::new(mount_point.as_os_str().as_bytes()).ok()?;
        // SAFETY: `statvfs` initializes every field before returning success.
        let mut stats: libc::statvfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::statvfs(path.as_ptr(), &mut stats) } != 0 {
            return None;
        }
        Some((
            statvfs_value_to_u64(stats.f_bavail)?,
            statvfs_value_to_u64(stats.f_frsize)?,
        ))
    }

    #[cfg(not(unix))]
    {
        let _ = mount_point;
        None
    }
}

/// Check if a pre-existing mount is available at the given absolute mount point.
///
/// Returns the mount point path if `mount_point` exists, is an actual
/// mount (verified via the `mount` command output), and is functionally healthy
/// (can create, read back, and remove a probe file). When
/// `required_capacity_bytes` is `Some`, capacity must also be determinable and
/// sufficient; this is used only for reusable FUSE mounts, which can fall back
/// to a fresh standalone mount.
fn try_preexisting_mount_at(
    mount_point: &Path,
    required_capacity_bytes: Option<u64>,
) -> Option<PathBuf> {
    if !mount_point.exists() {
        return None;
    }

    // Verify it's actually mounted (not just an empty directory). Match the
    // parsed mount target exactly so a stale mount whose path merely shares a
    // prefix with this worktree's mount point cannot satisfy the check.
    let output = std::process::Command::new("mount").reliable_output().ok()?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    if !mount_output_contains_mount_point(&stdout, mount_point) {
        return None;
    }

    // Check capacity before the functional probe so a known-insufficient
    // log-structured mount is not mutated merely to decide against reusing it.
    if let Some(required_bytes) = required_capacity_bytes {
        match assess_reusable_mount_capacity(
            probe_reusable_mount_capacity(mount_point),
            required_bytes,
        ) {
            ReusableMountCapacity::Sufficient { .. } => {}
            ReusableMountCapacity::Insufficient { available_bytes } => {
                eprintln!(
                    "Reusable FUSE mount {} has {} available bytes, but this test requires at \
                     least {}; using a fresh standalone FUSE mount",
                    mount_point.display(),
                    available_bytes,
                    required_bytes
                );
                return None;
            }
            ReusableMountCapacity::ProbeFailed => {
                eprintln!(
                    "Could not determine available capacity for reusable FUSE mount {}; using a \
                     fresh standalone FUSE mount",
                    mount_point.display()
                );
                return None;
            }
        }
    }

    // Verify the mount is functionally healthy by doing a write/read/delete probe.
    // A mount can appear in `mount` output but be broken (e.g., BumpAllocator full
    // or FSKit extension unresponsive), causing tests to hang on I/O.
    let probe_dir = mount_point.join(format!(".health_probe_{}", std::process::id()));
    if std::fs::create_dir(&probe_dir).is_err() {
        return None;
    }
    let probe_file = probe_dir.join("probe");
    let healthy = (|| -> Option<()> {
        std::fs::write(&probe_file, b"ok").ok()?;
        let content = std::fs::read(&probe_file).ok()?;
        if content != b"ok" {
            return None;
        }
        std::fs::remove_file(&probe_file).ok()?;
        std::fs::remove_dir(&probe_dir).ok()?;
        Some(())
    })();
    if healthy.is_none() {
        // Best-effort cleanup
        let _ = std::fs::remove_file(&probe_file);
        let _ = std::fs::remove_dir(&probe_dir);
        return None;
    }

    Some(mount_point.to_path_buf())
}

fn mount_output_contains_mount_point(output: &str, mount_point: &Path) -> bool {
    let Some(mount_str) = mount_point.to_str() else {
        return false;
    };
    output.lines().filter_map(mount_line_target).any(|target| target == mount_str)
}

fn mount_line_target(line: &str) -> Option<&str> {
    let (_, after_on) = line.split_once(" on ")?;
    if let Some((target, _)) = after_on.split_once(" type ") {
        return Some(target);
    }
    if let Some((target, _)) = after_on.split_once(" (") {
        return Some(target);
    }
    None
}

#[cfg(test)]
mod mount_output_tests {
    use super::*;

    #[test]
    fn linux_mount_output_matches_exact_target() {
        let output = "\
agentharborfs on /run/user/1000/agentharborfs-agent-harbor-abc123 type fuse.agentharborfs (rw,nosuid,nodev)\n\
agentharborfs on /run/user/1000/agentharborfs-agent-harbor-abc123-stale type fuse.agentharborfs (rw,nosuid,nodev)\n";

        assert!(mount_output_contains_mount_point(
            output,
            Path::new("/run/user/1000/agentharborfs-agent-harbor-abc123")
        ));
        assert!(!mount_output_contains_mount_point(
            output,
            Path::new("/run/user/1000/agentharborfs-agent-harbor")
        ));
    }

    #[test]
    fn macos_mount_output_matches_exact_target() {
        let output = "\
agentharborfs@local on /tmp/agentharborfs-fuse-agent-harbor-abc123 (macfuse, local, nodev, nosuid)\n\
agentharborfs@local on /tmp/agentharborfs-fuse-agent-harbor-abc123-old (macfuse, local, nodev, nosuid)\n";

        assert!(mount_output_contains_mount_point(
            output,
            Path::new("/tmp/agentharborfs-fuse-agent-harbor-abc123")
        ));
        assert!(!mount_output_contains_mount_point(
            output,
            Path::new("/tmp/agentharborfs-fuse-agent-harbor")
        ));
    }

    #[test]
    fn reusable_mount_capacity_accepts_exact_requirement() {
        assert_eq!(
            assess_reusable_mount_capacity(Some((512, 4096)), 512 * 4096),
            ReusableMountCapacity::Sufficient {
                available_bytes: 512 * 4096
            }
        );
    }

    #[test]
    fn reusable_mount_capacity_rejects_one_byte_short() {
        assert_eq!(
            assess_reusable_mount_capacity(Some((511, 4096)), 511 * 4096 + 1),
            ReusableMountCapacity::Insufficient {
                available_bytes: 511 * 4096
            }
        );
    }

    #[test]
    fn reusable_mount_capacity_rejects_overflow() {
        assert_eq!(
            assess_reusable_mount_capacity(Some((u64::MAX, 2)), 1),
            ReusableMountCapacity::ProbeFailed
        );
    }

    #[test]
    fn reusable_mount_capacity_rejects_failed_probe() {
        assert_eq!(
            assess_reusable_mount_capacity(None, 0),
            ReusableMountCapacity::ProbeFailed
        );
    }

    #[test]
    fn reusable_mount_capacity_rejects_zero_fragment_size() {
        assert_eq!(
            assess_reusable_mount_capacity(Some((u64::MAX, 0)), 0),
            ReusableMountCapacity::ProbeFailed
        );
    }
}

fn preexisting_fuse_mount_point() -> PathBuf {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        PathBuf::from(ah_fs_snapshots_daemon::client::get_default_mount_point())
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        dirs::home_dir()
            .unwrap_or_else(|| PathBuf::from("/"))
            .join(".cache/agent-harbor/fuse_mount")
    }
}

/// Resolve the reusable FSKit InMemory test mount.
///
/// Since M6, `create-test-filesystems.sh` mounts at a UNIQUE per-run path and
/// records it in `~/.cache/agent-harbor/fskit_mount.current` (so a leaked phantom
/// livefsd registration at a prior path can never collide with a fresh mount —
/// FsKit-Resource-Management.md §3.2). Resolve through that pointer first, then
/// fall back to the legacy fixed path for backward compatibility.
fn preexisting_fskit_mount_point() -> Option<PathBuf> {
    let home = dirs::home_dir()?;
    let cache = home.join(".cache/agent-harbor");
    let pointer = cache.join("fskit_mount.current");
    if let Ok(contents) = std::fs::read_to_string(&pointer) {
        if let Some(line) = contents.lines().next() {
            let line = line.trim();
            if !line.is_empty() {
                let p = PathBuf::from(line);
                if p.is_dir() {
                    return Some(p);
                }
            }
        }
    }
    Some(home.join(PREEXISTING_FSKIT_MOUNT))
}

/// Create an isolated subdirectory within the pre-existing mount for a test.
///
/// Each test gets its own subdirectory (e.g., `test_42/`) to avoid interference
/// when tests run in parallel or leave artifacts.
///
/// After `mkdir`, probe the subdir with `metadata()` until it stat's as a
/// directory or the deadline expires.  Under heavy parallel FUSE load,
/// `mkdir` can return success before the kernel dentry/inode cache exposes
/// the new entry to *child processes* spawned via `.current_dir(subdir)`;
/// without this probe, the helper's first syscall (open, getcwd, …) inside
/// the subdir occasionally fails with ENOENT/EIO even though the mkdir
/// succeeded.
fn create_test_subdir(mount_point: &std::path::Path) -> Result<PathBuf, AgentHarborFsError> {
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let pid = std::process::id();
    let subdir = mount_point.join(format!("test_{}_{}", pid, id));
    std::fs::create_dir_all(&subdir).map_err(AgentHarborFsError::Io)?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let probe = subdir.join(".agentharborfs_subdir_ready_probe");
    loop {
        // The probe writes and removes a sentinel file inside the subdir,
        // forcing the FUSE host to fully populate the dentry/inode cache
        // before we return. Just `metadata(&subdir)` isn't enough because
        // mkdir can return success before the *create-inside-subdir* path
        // resolves cleanly for a freshly-spawned child process.
        let mkfile = std::fs::OpenOptions::new().write(true).create_new(true).open(&probe);
        if mkfile.is_ok() {
            let _ = std::fs::remove_file(&probe);
            return Ok(subdir);
        }
        if std::time::Instant::now() >= deadline {
            return Err(AgentHarborFsError::CommandFailed(format!(
                "subdir {} created but not writable within 5s — FUSE dentry race",
                subdir.display()
            )));
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// Unified test setup that handles all transports, with pre-existing mount optimization for FUSE and FSKit InMemory.
///
/// Encapsulates the working directory and optional mode, providing a uniform interface
/// for running test commands and tearing down regardless of whether we're using a
/// fresh mount or a pre-existing one.
struct TestSetup {
    working_dir: PathBuf,
    /// None when reusing a pre-existing mount (FUSE or FSKit InMemory).
    mode: Option<Box<dyn AgentHarborFsMode>>,
    /// The environment the transport runs commands with (empty for a
    /// pre-existing mount).
    env_vars: std::collections::HashMap<String, String>,
    /// True if working_dir is a subdirectory we created inside a pre-existing mount.
    is_subdir: bool,
    /// The case's pairing check (`open_pairing`), on the transports that
    /// run it; an error when it should run and cannot be set up.
    pairing: Option<Result<PairingCheck, String>>,
}

impl TestSetup {
    /// Set up a test environment for the given transport.
    ///
    /// FUSE prefers the worktree-specific pre-existing mount when one is
    /// available, then falls back to a fresh mount from the current test binary.
    /// FSKit InMemory still requires the pre-existing mount from
    /// `just create-test-filesystems`; FSKit BumpAllocator tests intentionally
    /// use a fresh mount because bump allocations are not reclaimed when
    /// per-test subdirectories are deleted.
    async fn new(
        transport: Transport,
        backstore: BackstoreConfig,
        minimum_reusable_fuse_capacity_bytes: Option<u64>,
    ) -> Result<Self, AgentHarborFsError> {
        // Use the same worktree-isolated FUSE path as the daemon code. Falling
        // back to a fresh FUSE mount prevents a stale global mount from another
        // worktree from satisfying the test.
        let preexisting_path = match (&transport, &backstore) {
            (Transport::Fuse, BackstoreConfig::InMemory) => Some(preexisting_fuse_mount_point()),
            (Transport::FSKit, BackstoreConfig::InMemory) => preexisting_fskit_mount_point(),
            _ => None,
        };
        if let Some(mount_path) = preexisting_path {
            let required_capacity =
                minimum_reusable_fuse_capacity_bytes.filter(|_| transport == Transport::Fuse);
            if let Some(mount_point) = try_preexisting_mount_at(&mount_path, required_capacity) {
                let subdir = create_test_subdir(&mount_point)?;
                let pairing = (transport == Transport::FSKit)
                    .then(|| PairingCheck::fskit(&mount_point, &subdir));
                return Ok(Self {
                    working_dir: subdir,
                    mode: None,
                    env_vars: Default::default(),
                    is_subdir: true,
                    pairing,
                });
            }
            if transport != Transport::Fuse {
                return Err(AgentHarborFsError::CommandFailed(format!(
                    "pre-existing {} mount not found at {}. \
                     Run `just create-test-filesystems` to set up test mounts",
                    transport,
                    mount_path.display()
                )));
            }
        }

        let mode = create_mode(transport);
        let setup = setup_mode_with_backstore(mode.as_ref(), backstore).await?;
        Ok(Self {
            pairing: pairing_check_for_fresh_mount(transport, &setup),
            working_dir: setup.working_dir,
            env_vars: setup.env_vars,
            mode: Some(mode),
            is_subdir: false,
        })
    }

    /// The case's pairing check, after its command passed and before the
    /// teardown: no open of a file under the case's directory is left once
    /// its processes are gone (`open_pairing`). `Ok` on the transports that
    /// do not run it.
    async fn check_pairing(&self) -> Result<(), AgentHarborFsError> {
        run_pairing_check(self.pairing.as_ref()).await
    }

    /// Run a test command against this setup.
    async fn run_command(
        &self,
        test_name: &str,
        args: &[&str],
    ) -> Result<HelperOutcome, AgentHarborFsError> {
        if let Some(ref mode) = self.mode {
            run_test_command(mode.as_ref(), &self.working_dir, test_name, args).await
        } else {
            // Pre-existing mount: run the helper binary directly
            Self::run_command_direct(&self.working_dir, test_name, args).await
        }
    }

    /// Run a test command directly without going through a mode.
    async fn run_command_direct(
        working_dir: &std::path::Path,
        test_name: &str,
        args: &[&str],
    ) -> Result<HelperOutcome, AgentHarborFsError> {
        let helper_path = find_test_helper_path().map_err(AgentHarborFsError::CommandFailed)?;

        let mut full_args = vec![test_name];
        full_args.extend_from_slice(args);

        let output = tokio::process::Command::new(helper_path.to_str().unwrap())
            .args(&full_args)
            .current_dir(working_dir)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .output()
            .await
            .map_err(|e| {
                AgentHarborFsError::CommandFailed(format!("Failed to execute test helper: {}", e))
            })?;

        let stdout = String::from_utf8_lossy(&output.stdout);
        let exit_code = output.status.code().unwrap_or(-1);
        if let Some(outcome) = HelperOutcome::unavailable(exit_code, &stdout) {
            return Ok(outcome);
        }
        if !output.status.success() {
            return Err(AgentHarborFsError::CommandFailed(format!(
                "Test command '{}' failed with exit code {}\nstdout: {}\nstderr: {}",
                test_name,
                exit_code,
                stdout,
                String::from_utf8_lossy(&output.stderr),
            )));
        }

        Ok(HelperOutcome::Passed)
    }

    /// Start the helper as a long-lived process in this setup's transport
    /// (its environment and working directory), with piped stdin and
    /// stdout, for a test that drives it step by step.
    #[cfg_attr(not(unix), allow(dead_code))]
    fn spawn_helper(
        &self,
        args: &[&str],
        extra_env: &[(&str, &str)],
    ) -> Result<std::process::Child, String> {
        let helper_path = find_test_helper_path()?;
        std::process::Command::new(helper_path)
            .args(args)
            .envs(&self.env_vars)
            .envs(extra_env.iter().copied())
            .current_dir(&self.working_dir)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::inherit())
            .spawn()
            .map_err(|e| format!("starting the test helper: {e}"))
    }

    /// Clean up the test environment.
    async fn teardown(self) {
        if self.is_subdir {
            let _ = std::fs::remove_dir_all(&self.working_dir);
        }
        if let Some(mode) = self.mode {
            let _ = mode.teardown().await;
        }
    }
}

/// Create an AgentHarborFsMode instance for the given transport.
fn create_mode(transport: Transport) -> Box<dyn AgentHarborFsMode> {
    match transport {
        Transport::Interpose => Box::new(InterposeMode::new()),
        Transport::Fuse => Box::new(FuseMode::new()),
        Transport::FSKit => Box::new(FSKitMode::new()),
        Transport::WinFsp => Box::new(WinFspMode::new()),
    }
}

/// Check if the given transport is available on this platform.
fn transport_available(transport: Transport) -> bool {
    match transport {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        Transport::Interpose => {
            // Check if daemon and shim library exist
            agentharborfs::modes::find_daemon_path().is_ok()
                && agentharborfs::modes::find_shim_path().is_ok()
        }
        #[cfg(target_os = "windows")]
        Transport::Interpose => {
            // Check if daemon.exe and interpose DLL exist
            agentharborfs::modes::find_daemon_path().is_ok()
                && agentharborfs::modes::find_dll_path().is_ok()
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
        Transport::Interpose => false,

        #[cfg(any(target_os = "linux", target_os = "macos"))]
        Transport::Fuse => {
            // Honour the suite-level FUSE runtime pre-flight: when the
            // runner script (scripts/run-test-suite.sh) couldn't find a
            // macFUSE bundle on macOS, it sets `AH_TEST_FUSE_UNAVAILABLE`
            // so per-transport tests record a tracked skip via the
            // common `transport_available() → skip_void!` path here.
            if std::env::var("AH_TEST_FUSE_UNAVAILABLE")
                .ok()
                .filter(|s| !s.is_empty())
                .is_some()
            {
                return false;
            }
            // Direct check: on macOS, also bail when macFUSE isn't
            // installed so callers that go through cargo nextest
            // directly (not scripts/run-test-suite.sh) still see the
            // FUSE transport as unavailable instead of panicking
            // mid-mount. macFUSE drops its bundle's Info.plist at
            // /Library/Filesystems/macfuse.fs/Contents/Info.plist;
            // absence is a reliable proxy for "the user hasn't run the
            // .pkg installer and approved the system extension."
            #[cfg(target_os = "macos")]
            if !std::path::Path::new("/Library/Filesystems/macfuse.fs/Contents/Info.plist").exists()
            {
                return false;
            }
            // Check if FUSE host binary exists
            agentharborfs::modes::find_fuse_host_path().is_ok()
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        Transport::Fuse => false,

        #[cfg(target_os = "macos")]
        Transport::FSKit => {
            // Check if FSKit extension is activated via pluginkit
            agentharborfs::modes::is_fskit_extension_active()
        }
        #[cfg(not(target_os = "macos"))]
        Transport::FSKit => false,

        #[cfg(target_os = "windows")]
        Transport::WinFsp => {
            // Check if WinFSP host binary exists
            agentharborfs::modes::find_winfsp_host_path().is_ok()
        }
        #[cfg(not(target_os = "windows"))]
        Transport::WinFsp => false,
    }
}

/// Whether a transport's infrastructure is *mandatory* on the current host —
/// a missing host binary or a failed mount is then a hard test failure, not a
/// silent skip.
///
/// WinFSP on Windows is mandatory: `build-rust-test-binaries` builds
/// `agentharborfs-winfsp-host` and the dev environment installs WinFSP, so the
/// AgentHarborFS filesystem suite must genuinely exercise the WinFSP transport.
/// Letting it skip would hide real regressions. The other transports
/// (Interpose, FUSE, FSKit) stay best-effort: they depend on optional
/// daemons/kexts that are not present in every environment.
fn transport_is_mandatory(transport: Transport) -> bool {
    cfg!(target_os = "windows") && transport == Transport::WinFsp
}

/// Run a test command against the given mode and verify it succeeds.
async fn run_test_command(
    mode: &dyn AgentHarborFsMode,
    working_dir: &std::path::Path,
    test_name: &str,
    args: &[&str],
) -> Result<HelperOutcome, AgentHarborFsError> {
    let helper_path = find_test_helper_path().map_err(AgentHarborFsError::CommandFailed)?;

    let mut full_args = vec![test_name];
    full_args.extend_from_slice(args);

    let output = mode
        .execute_command(helper_path.to_str().unwrap(), &full_args, working_dir)
        .await?;

    if let Some(outcome) = HelperOutcome::unavailable(output.exit_code, &output.stdout_utf8()) {
        return Ok(outcome);
    }
    if !output.success() {
        return Err(AgentHarborFsError::CommandFailed(format!(
            "Test command '{}' failed with exit code {}\nstdout: {}\nstderr: {}",
            test_name,
            output.exit_code,
            output.stdout_utf8(),
            output.stderr_utf8()
        )));
    }

    Ok(HelperOutcome::Passed)
}

/// How a helper command that did not fail ended.
#[derive(Debug, PartialEq, Eq)]
enum HelperOutcome {
    /// The command ran and its checks passed.
    Passed,
    /// The command could not run on this transport, for the reason it gave
    /// (`agentharborfs_test_helper::report_unavailable`). The case is recorded
    /// as skipped, never as passed.
    Unavailable(String),
}

impl HelperOutcome {
    /// The helper's exit status for an unavailable command
    /// (`agentharborfs_test_helper::EXIT_UNAVAILABLE`).
    const EXIT_UNAVAILABLE: i32 = 77;
    /// The prefix of the helper's line that gives the reason
    /// (`agentharborfs_test_helper::UNAVAILABLE_PREFIX`).
    const UNAVAILABLE_PREFIX: &str = "UNAVAILABLE: ";

    /// `Some(Unavailable(reason))` when the helper exited with
    /// [`Self::EXIT_UNAVAILABLE`] and printed a line starting with
    /// [`Self::UNAVAILABLE_PREFIX`]; the reason is the text after it.
    ///
    /// Both are required: a command reports itself unavailable only through
    /// `report_unavailable`, which prints the line and then exits. An exit
    /// status of 77 without the line came from something else, and the caller
    /// treats it as the failure it is.
    fn unavailable(exit_code: i32, stdout: &str) -> Option<Self> {
        if exit_code != Self::EXIT_UNAVAILABLE {
            return None;
        }
        stdout
            .lines()
            .find_map(|line| line.strip_prefix(Self::UNAVAILABLE_PREFIX))
            .map(|reason| Self::Unavailable(reason.to_string()))
    }

    /// For the callers whose commands never report themselves unavailable:
    /// such a report is a failure there.
    fn require_passed(self) -> Result<(), AgentHarborFsError> {
        match self {
            Self::Passed => Ok(()),
            Self::Unavailable(reason) => Err(AgentHarborFsError::CommandFailed(format!(
                "the command reported itself unavailable: {reason}"
            ))),
        }
    }
}

#[cfg(test)]
mod helper_outcome_tests {
    use super::HelperOutcome;

    #[test]
    fn other_exit_codes_are_not_unavailable() {
        assert_eq!(HelperOutcome::unavailable(0, "UNAVAILABLE: x: y\n"), None);
        assert_eq!(HelperOutcome::unavailable(1, "UNAVAILABLE: x: y\n"), None);
    }

    #[test]
    fn unavailable_reason_is_the_prefixed_line() {
        assert_eq!(
            HelperOutcome::unavailable(77, "noise\nUNAVAILABLE: cmd: no views\nmore\n"),
            Some(HelperOutcome::Unavailable("cmd: no views".to_string()))
        );
    }

    #[test]
    fn exit_77_without_a_prefixed_line_is_not_unavailable() {
        assert_eq!(HelperOutcome::unavailable(77, "  something else\n"), None);
        assert_eq!(HelperOutcome::unavailable(77, ""), None);
    }
}

/// Setup a mode with a specific backstore configuration and return the working directory.
async fn setup_mode_with_backstore(
    mode: &dyn AgentHarborFsMode,
    backstore: BackstoreConfig,
) -> Result<SetupResult, AgentHarborFsError> {
    // Create a temporary directory to use as the lower layer (base_dir).
    // This provides the initial filesystem state that the test commands see.
    let temp_dir = tempfile::Builder::new()
        .prefix("agentharborfs-shared-test-")
        .tempdir()
        .map_err(AgentHarborFsError::Io)?;

    let base_dir = temp_dir.path().to_path_buf();

    let config = match backstore {
        BackstoreConfig::InMemory => ModeConfig {
            // Upper layer: InMemory backstore for test writes
            backstore: BackstoreSpec::InMemory,
            // Lower layer: the temp directory (overlay base)
            base_dir: Some(base_dir),
            // Use 30s timeout to ensure graceful skip before nextest's 60s timeout
            timeout: Duration::from_secs(30),
            label: Some("shared-fs-test".to_string()),
            fuse_standalone: true,
            ..Default::default()
        },
        BackstoreConfig::BumpAllocator => ModeConfig {
            backstore: BackstoreSpec::InMemory,
            base_dir: Some(base_dir),
            timeout: Duration::from_secs(30),
            label: Some("shared-fs-test-bump".to_string()),
            fuse_standalone: true,
            use_bump_allocator: true,
            sparse_device_size_mb: BUMP_ALLOCATOR_TEST_DEVICE_SIZE_MB,
            ..Default::default()
        },
    };

    let result = mode.setup(&config).await?;

    // Leak the temp_dir so it stays alive for the duration of the test
    // (it will be cleaned up when the test process exits)
    std::mem::forget(temp_dir);

    Ok(result)
}

/// The pairing check of a case on a fresh mount (`open_pairing`): on the
/// interpose transport of a POSIX host, through the case's own daemon; on
/// FSKit, through the extension, for the whole mount (the case has it to
/// itself). `None` on the transports that do not run it.
fn pairing_check_for_fresh_mount(
    transport: Transport,
    setup: &SetupResult,
) -> Option<Result<PairingCheck, String>> {
    match transport {
        Transport::Interpose if cfg!(unix) => Some(PairingCheck::interpose(&setup.env_vars)),
        Transport::FSKit => Some(PairingCheck::fskit(&setup.working_dir, &setup.working_dir)),
        _ => None,
    }
}

/// Run a case's pairing check, if it has one.
async fn run_pairing_check(
    pairing: Option<&Result<PairingCheck, String>>,
) -> Result<(), AgentHarborFsError> {
    match pairing {
        None => Ok(()),
        Some(Err(e)) => Err(AgentHarborFsError::CommandFailed(format!(
            "the pairing check could not be set up: {e}"
        ))),
        Some(Ok(check)) => check
            .await_all_closed(CLOSE_DEADLINE)
            .await
            .map_err(|e| AgentHarborFsError::CommandFailed(format!("pairing check: {e}"))),
    }
}

// =============================================================================
// Shared filesystem tests
// =============================================================================
//
// Each test is parametrized over Transport::{Interpose, Fuse, FSKit, WinFsp} using rstest.
//
// FUSE tests reuse a worktree-specific pre-existing mount when available, then
// fall back to a fresh current-worktree mount. FSKit InMemory tests reuse the
// pre-existing mount from `just create-test-filesystems`, with each test
// getting its own subdirectory.
// FSKit BumpAllocator tests use fresh mounts because the allocator does not
// reclaim deleted test data. These run in parallel via nextest.
//
// Interpose tests are serialized via nextest test-groups because they create fresh
// mounts through the daemon and could contend on daemon resources.

/// Internal: emit the full transport/backstore matrix as `#[case::...]`
/// attributes on the user-supplied test item.
///
/// Single source of truth for the platform-gated case list — every test
/// macro below funnels through this so we don't repeat the `#[cfg_attr]`
/// stanzas in each macro body. `macro_rules!` cannot synthesise free-
/// standing attribute lists, so the macro wraps the whole item; callers
/// write the `#[tokio::test]` fn inside the invocation and we prepend
/// the `#[rstest]` + per-transport `#[case]` attributes.
macro_rules! emit_full_transport_cases {
    ($($body:tt)*) => {
        #[rstest]
        #[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
        #[cfg_attr(
            any(target_os = "linux", target_os = "macos"),
            case::fuse(Transport::Fuse, BackstoreConfig::InMemory)
        )]
        #[cfg_attr(
            target_os = "macos",
            case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)
        )]
        #[cfg_attr(
            target_os = "macos",
            case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)
        )]
        #[cfg_attr(
            target_os = "windows",
            case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)
        )]
        $($body)*
    };
}

/// Internal: emit the cases for transports that can stand up a fresh mount with
/// a POPULATED LOWER LAYER, which is what an overlay test needs.
///
/// This was Interpose-only, on the rationale that "today only Interpose can
/// create the fresh mount". That is no longer true, and for `FuseMode` it never
/// was: every mode honours `ModeConfig::base_dir` as the overlay lower layer —
/// `modes/fuse.rs` and `modes/winfsp.rs` build an `OverlayConfig` from it, and
/// `modes/fskit.rs` now sets the `user.afs.overlay` xattr (it previously ignored
/// `base_dir` entirely, which is exactly why overlay-specific FSKit defects such
/// as identity for lower-only paths shipped unnoticed).
///
/// Overlay is the highest-semantic-density part of the filesystem — identity
/// allocation, whiteout policy, lower fallback — so leaving it on one transport
/// meant the adapters with the weakest identity models were never exercised
/// where it mattered.
#[allow(unused_macros)]
macro_rules! emit_interpose_only_cases {
    ($($body:tt)*) => {
        #[rstest]
        #[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
        $($body)*
    };
}

#[allow(unused_macros)]
macro_rules! emit_overlay_transport_cases {
    ($($body:tt)*) => {
        #[rstest]
        #[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
        #[cfg_attr(
            any(target_os = "linux", target_os = "macos"),
            case::fuse(Transport::Fuse, BackstoreConfig::InMemory)
        )]
        #[cfg_attr(
            target_os = "macos",
            case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)
        )]
        #[cfg_attr(
            target_os = "windows",
            case::winfsp(Transport::WinFsp, BackstoreConfig::InMemory)
        )]
        $($body)*
    };
}

/// Run a single transport/backstore test through the standard
/// `TestSetup` lifecycle. Factored out so the `fs_test!` macro arms
/// stay tiny and the only thing that differs between them is whether a
/// documented transport limitation forces a runtime skip of the affected
/// cases.
async fn run_fs_test(
    transport: Transport,
    backstore: BackstoreConfig,
    test_fn_name: &str,
    cmd: &str,
    skip_for_fskit: Option<&str>,
    skip_for_fuse: Option<&str>,
    minimum_reusable_fuse_capacity_bytes: Option<u64>,
) {
    if !transport_available(transport) {
        let msg = format!(
            "{} for {} transport ({:?} backstore): infrastructure not available",
            test_fn_name, transport, backstore
        );
        assert!(
            !transport_is_mandatory(transport),
            "{msg}\nWinFSP is mandatory on Windows — agentharborfs-winfsp-host must be \
             built and WinFSP installed; this must fail, not skip."
        );
        skip_void!(&msg);
    }
    if let Some(reason) = skip_for_fskit {
        if transport == Transport::FSKit {
            skip_void!(&format!(
                "{} for {} transport ({:?} backstore): known FSKit bug — {}",
                test_fn_name, transport, backstore, reason
            ));
        }
    }
    if let Some(reason) = skip_for_fuse {
        if transport == Transport::Fuse {
            skip_void!(&format!(
                "{} for {} transport ({:?} backstore): known FUSE limitation — {}",
                test_fn_name, transport, backstore, reason
            ));
        }
    }
    if find_test_helper_path().is_err() {
        let msg =
            "agentharborfs-e2e-test-helper not built (run: cargo build -p agentharborfs-e2e-tests)";
        assert!(
            !transport_is_mandatory(transport),
            "{msg} — required for the mandatory WinFSP transport on Windows"
        );
        skip_void!(msg);
    }
    let setup =
        match TestSetup::new(transport, backstore, minimum_reusable_fuse_capacity_bytes).await {
            Ok(s) => s,
            Err(e) => {
                let msg = format!(
                    "{} for {} transport ({:?} backstore): setup failed: {}",
                    test_fn_name, transport, backstore, e
                );
                assert!(
                    !transport_is_mandatory(transport),
                    "{msg}\nA WinFSP mount/setup failure on Windows is a real bug, \
                 not a skip."
                );
                skip_void!(&msg);
            }
        };
    let mut result = setup.run_command(cmd, &[setup.working_dir.to_str().unwrap()]).await;
    // Every open of a file the command made must be closed once its
    // processes are gone (`open_pairing`); checked before the teardown,
    // while the mount and its server still exist.
    if let Ok(HelperOutcome::Passed) = result {
        if let Err(e) = setup.check_pairing().await {
            result = Err(e);
        }
    }
    setup.teardown().await;
    match result {
        Ok(HelperOutcome::Passed) => {}
        // The interpose transport on POSIX hosts gives the helper everything
        // a command can ask for (POSIX descriptors, per-process branches), so
        // an unavailable report there means the transport's setup is broken,
        // and the case fails instead of being recorded as skipped.
        Ok(HelperOutcome::Unavailable(reason))
            if cfg!(unix) && transport == Transport::Interpose =>
        {
            panic!(
                "{} failed for {} transport ({:?} backstore): the command reported itself \
                 unavailable, which this transport must never do: {}",
                cmd, transport, backstore, reason
            )
        }
        Ok(HelperOutcome::Unavailable(reason)) => {
            skip_void!(&format!(
                "{} for {} transport ({:?} backstore): unavailable: {}",
                test_fn_name, transport, backstore, reason
            ));
        }
        Err(e) => panic!(
            "{} failed for {} transport ({:?} backstore): {}",
            cmd, transport, backstore, e
        ),
    }
}

/// Generate a standard filesystem test that runs a named test-helper
/// command against every transport/backstore combination supported on
/// the host. The command name is derived from the function name by
/// stripping the `test_` prefix and replacing `_` with `-`.
///
/// Optional `skip_fskit = "<reason>"` records a documented FSKit
/// dispatch bug and skips the two FSKit cases at runtime with that
/// reason; the matching `case_3_fskit_*` rows still appear in
/// `.ci-skipped-tests/report.txt` so the skip is visible.
///
/// Optional `skip_fuse = "<reason>"` records a documented Linux/macFUSE
/// limitation and skips the FUSE case at runtime with that reason.
///
/// Long-term goal: remove every `skip_fskit = …` invocation as Apple
/// fixes the underlying VFS-dispatch bugs (Apple Feedback FB17207156 —
/// `removeItem`, `renameItem` with overwrite, `mkfifo`/`mknod` FIFOs).
macro_rules! fs_test {
    ($test_fn:ident, $cmd:expr) => {
        emit_full_transport_cases! {
            #[tokio::test]
            async fn $test_fn(
                #[case] transport: Transport,
                #[case] backstore: BackstoreConfig,
            ) {
                run_fs_test(
                    transport,
                    backstore,
                    stringify!($test_fn),
                    $cmd,
                    None,
                    None,
                    None,
                )
                .await;
            }
        }
    };
    ($test_fn:ident, $cmd:expr, skip_fskit = $reason:expr) => {
        emit_full_transport_cases! {
            #[tokio::test]
            async fn $test_fn(
                #[case] transport: Transport,
                #[case] backstore: BackstoreConfig,
            ) {
                run_fs_test(
                    transport,
                    backstore,
                    stringify!($test_fn),
                    $cmd,
                    Some($reason),
                    None,
                    None,
                )
                .await;
            }
        }
    };
    ($test_fn:ident, $cmd:expr, skip_fuse = $reason:expr) => {
        emit_full_transport_cases! {
            #[tokio::test]
            async fn $test_fn(
                #[case] transport: Transport,
                #[case] backstore: BackstoreConfig,
            ) {
                run_fs_test(
                    transport,
                    backstore,
                    stringify!($test_fn),
                    $cmd,
                    None,
                    Some($reason),
                    None,
                )
                .await;
            }
        }
    };
    ($test_fn:ident, $cmd:expr, minimum_reusable_fuse_capacity_bytes = $required:expr) => {
        emit_full_transport_cases! {
            #[tokio::test]
            async fn $test_fn(
                #[case] transport: Transport,
                #[case] backstore: BackstoreConfig,
            ) {
                run_fs_test(
                    transport,
                    backstore,
                    stringify!($test_fn),
                    $cmd,
                    None,
                    None,
                    Some($required),
                )
                .await;
            }
        }
    };
}

// Test basic file open/read/write operations. Doesn't use `fs_test!`
// because it passes a file path (not the working directory) to the
// helper, but it does reuse the same transport matrix via
// `emit_full_transport_cases!`.
emit_full_transport_cases! {
    #[tokio::test]
    async fn test_basic_open(
        #[case] transport: Transport,
        #[case] backstore: BackstoreConfig,
    ) {
        if !transport_available(transport) {
            let msg = format!(
                "test_basic_open for {} transport ({:?} backstore): infrastructure not available",
                transport, backstore
            );
            assert!(
                !transport_is_mandatory(transport),
                "{msg}\nWinFSP is mandatory on Windows — this must fail, not skip."
            );
            skip_void!(&msg);
        }

        require_test_helper!(transport);

        let setup = match TestSetup::new(transport, backstore, None).await {
            Ok(s) => s,
            Err(e) => {
                let msg = format!(
                    "test_basic_open for {} transport ({:?} backstore): setup failed: {}",
                    transport, backstore, e
                );
                assert!(
                    !transport_is_mandatory(transport),
                    "{msg}\nA WinFSP mount/setup failure on Windows is a real bug, \
                     not a skip."
                );
                skip_void!(&msg);
            }
        };

        let test_file = setup.working_dir.join("basic_open_test.txt");
        let mut result = setup
            .run_command("basic-open", &[test_file.to_str().unwrap()])
            .await
            .and_then(HelperOutcome::require_passed);
        if result.is_ok() {
            result = setup.check_pairing().await;
        }
        setup.teardown().await;

        result.unwrap_or_else(|e| {
            panic!(
                "basic-open test failed for {} transport ({:?} backstore): {}",
                transport, backstore, e
            )
        });
    }
}

// The pairing check sees an open while it is open, and stops seeing it
// once it is closed, by an explicit close or by the exit of the process
// that held it (`open_pairing`). Without this, a check that never saw any
// handle (a wrong prefix, a server that lists nothing) would pass every
// case. It runs on the transports that run the check.
//
// A helper process (`shared-open-peer script`, driven over its stdin and
// stdout) creates `held-open` in the case's directory and holds it open
// read-write. On interpose it runs in the shim's FD-less mode, in which the
// daemon holds a core handle for each open the process holds: a
// descriptor-passing open hands the process a host descriptor and closes
// its core handle at once, so it has nothing for the check to see.
#[cfg(unix)]
#[rstest]
#[case::interpose(Transport::Interpose, BackstoreConfig::InMemory)]
#[cfg_attr(
    target_os = "macos",
    case::fskit_inmemory(Transport::FSKit, BackstoreConfig::InMemory)
)]
#[cfg_attr(
    target_os = "macos",
    case::fskit_bump(Transport::FSKit, BackstoreConfig::BumpAllocator)
)]
#[tokio::test]
async fn test_pairing_check_sees_held_open(
    #[case] transport: Transport,
    #[case] backstore: BackstoreConfig,
) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "test_pairing_check_sees_held_open for {transport} transport ({backstore:?} \
             backstore): infrastructure not available"
        ));
    }
    require_test_helper!(transport);
    let setup = match TestSetup::new(transport, backstore, None).await {
        Ok(s) => s,
        Err(e) => skip_void!(&format!(
            "test_pairing_check_sees_held_open for {transport} transport ({backstore:?} \
             backstore): setup failed: {e}"
        )),
    };
    let result = pairing_check_sees_held_open(&setup, transport).await;
    setup.teardown().await;
    result.unwrap_or_else(|e| {
        panic!(
            "test_pairing_check_sees_held_open failed for {transport} transport \
             ({backstore:?} backstore): {e}"
        )
    });
}

#[cfg(unix)]
async fn pairing_check_sees_held_open(
    setup: &TestSetup,
    transport: Transport,
) -> Result<(), String> {
    use std::io::{BufRead, BufReader, Write};

    const FILE_NAME: &str = "held-open";
    let check = match &setup.pairing {
        Some(Ok(check)) => check,
        Some(Err(e)) => return Err(format!("the pairing check could not be set up: {e}")),
        None => return Err(format!("the {transport} transport has no pairing check")),
    };
    let file = setup.working_dir.join(FILE_NAME);
    let file = file.to_str().ok_or("the case directory is not UTF-8")?;

    // The interpose shim's FD-less mode (`specs/SSH-Remote-Sessions.md`
    // § 4.4), so the daemon holds a core handle for each open.
    let extra_env: &[(&str, &str)] = if transport == Transport::Interpose {
        &[("AGENTHARBORFS_INTERPOSE_REMOTE", "1")]
    } else {
        &[]
    };
    // One scripted peer: each command line is answered with `ok`.
    let spawn = |setup: &TestSetup| -> Result<_, String> {
        let mut child =
            setup.spawn_helper(&["shared-open-peer", "script", file, "holder"], extra_env)?;
        let stdin = child.stdin.take().ok_or("the helper has no stdin")?;
        let stdout = BufReader::new(child.stdout.take().ok_or("the helper has no stdout")?);
        Ok((child, stdin, stdout))
    };
    let step = |stdin: &mut std::process::ChildStdin,
                stdout: &mut BufReader<std::process::ChildStdout>,
                command: &str|
     -> Result<(), String> {
        writeln!(stdin, "{command}")
            .and_then(|()| stdin.flush())
            .map_err(|e| format!("sending {command:?} to the helper: {e}"))?;
        let mut line = String::new();
        stdout
            .read_line(&mut line)
            .map_err(|e| format!("reading the helper's answer to {command:?}: {e}"))?;
        match line.trim_end() {
            "ok" => Ok(()),
            "" => Err(format!(
                "the helper exited before answering {command:?} (its stderr is above)"
            )),
            other => Err(format!("the helper answered {command:?} with {other:?}")),
        }
    };
    // The interpose daemon gives the check the detail, so the held file
    // must be listed by name; the FSKit extension gives counts, so it must
    // count one open for writing.
    let held_here = |reply: &open_pairing::Reply| match reply {
        open_pairing::Reply::Detail(reply) => reply
            .handles
            .iter()
            .any(|h| h.write && Path::new(&*String::from_utf8_lossy(&h.path)).ends_with(FILE_NAME)),
        open_pairing::Reply::Count(reply) => reply.total == 1 && reply.write == 1,
    };

    // Held open: the check's query sees it, and the check fails naming it
    // (on FSKit, naming the case's directory and the count).
    let (mut child, mut stdin, mut stdout) = spawn(setup)?;
    step(&mut stdin, &mut stdout, "create initial")?;
    step(&mut stdin, &mut stdout, "open-rw")?;
    let reply = check.reply(CLOSE_DEADLINE).await?;
    if !held_here(&reply) {
        return Err(format!(
            "with {FILE_NAME} held open read-write, handles.list {} answered {reply:?}",
            check.prefix()
        ));
    }
    let named: Vec<String> = match reply {
        open_pairing::Reply::Detail(_) => vec![FILE_NAME.to_string()],
        open_pairing::Reply::Count(_) => vec![
            check.label().to_string(),
            "1 open file handle(s)".to_string(),
        ],
    };
    match check.await_all_closed(Duration::from_millis(500)).await {
        Ok(()) => {
            return Err(format!(
                "the pairing check passed while {FILE_NAME} was held open"
            ));
        }
        Err(e) if named.iter().all(|n| e.contains(n.as_str())) => {}
        Err(e) => {
            return Err(format!(
                "the pairing check failed without naming {named:?}: {e}"
            ));
        }
    }

    // Closed explicitly, half a second after the check starts waiting: the
    // check keeps asking until the close arrives, then passes. A check that
    // judged on its first answer, or gave up before its deadline, fails
    // here. The delay only orders the close after the check's first query;
    // the check itself never sleeps a fixed time.
    let closer = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(500));
        let closed = step(&mut stdin, &mut stdout, "close");
        (stdin, stdout, closed)
    });
    let waited = check.await_all_closed(CLOSE_DEADLINE).await;
    let closed;
    (stdin, stdout, closed) = closer.join().map_err(|_| "the closing thread panicked")?;
    closed?;
    waited.map_err(|e| format!("after an explicit close: {e}"))?;

    // Held open again, then the process is killed, so it never closes the
    // descriptor itself (an orderly exit would: the helper closes what it
    // holds when its input ends). The filesystem closes it (FSKit: the
    // kernel's close of the dead process's descriptors reaches closeItem;
    // interpose: the daemon when the process's connection ends), and the
    // check passes once it has.
    step(&mut stdin, &mut stdout, "open-ro")?;
    let reply = check.reply(CLOSE_DEADLINE).await?;
    if reply.total() == 0 {
        return Err(format!(
            "with {FILE_NAME} held open read-only, handles.list {} listed nothing",
            check.prefix()
        ));
    }
    child.kill().map_err(|e| format!("killing the helper: {e}"))?;
    child.wait().map_err(|e| format!("waiting for the killed helper: {e}"))?;
    drop(stdin);
    check
        .await_all_closed(CLOSE_DEADLINE)
        .await
        .map_err(|e| format!("after the holder was killed holding it open: {e}"))
}

// Note: test_large_file and test_multiple_files are excluded because they require
// pre-existing files in the working directory, which isn't compatible with the
// interpose mode where files must be created through the interposed syscalls.

fs_test!(test_directory_ops, "directory-ops");
fs_test!(test_metadata_ops, "metadata-ops");
fs_test!(test_namespace_ops, "namespace-ops");
fs_test!(test_symlink_ops, "symlink-ops");
fs_test!(test_rename_ops, "rename-ops");
fs_test!(test_unlink_ops, "unlink-ops");
fs_test!(test_truncate_ops, "truncate-ops");
fs_test!(test_chmod_ops, "chmod-ops");
fs_test!(test_time_ops, "time-ops");
fs_test!(test_statfs_ops, "statfs-ops");
fs_test!(test_chown_ops, "chown-ops");
fs_test!(test_open_modes_ops, "open-modes-ops");
fs_test!(test_ftruncate_ops, "ftruncate-ops");
fs_test!(test_rmdir_ops, "rmdir-ops");
fs_test!(test_mkdir_ops, "mkdir-ops");
fs_test!(test_link_ops, "link-ops");
fs_test!(test_write_read_ops, "write-read-ops");
fs_test!(test_rename_cross_dir_ops, "rename-cross-dir-ops");
fs_test!(test_deep_tree_ops, "deep-tree-ops");
fs_test!(test_fd_ops, "fd-ops");
fs_test!(test_append_ops, "append-ops");
fs_test!(test_readlink_ops, "readlink-ops");
fs_test!(test_unlink_open_fd_ops, "unlink-open-fd-ops");
fs_test!(test_error_path_ops, "error-path-ops");
fs_test!(test_fd_lifecycle_ops, "fd-lifecycle-ops");
fs_test!(test_sparse_file_ops, "sparse-file-ops");
fs_test!(test_chmod_perm_ops, "chmod-perm-ops");
fs_test!(test_large_dir_ops, "large-dir-ops");
fs_test!(test_atomic_rename_ops, "atomic-rename-ops");
fs_test!(test_symlink_edge_ops, "symlink-edge-ops");
fs_test!(test_open_flags_ops, "open-flags-ops");
fs_test!(test_timestamp_ops, "timestamp-ops");
fs_test!(test_nlink_count_ops, "nlink-count-ops");
fs_test!(test_access_check_ops, "access-check-ops");
fs_test!(test_scatter_gather_ops, "scatter-gather-ops");
fs_test!(test_rename_edge_ops, "rename-edge-ops");
fs_test!(test_eloop_ops, "eloop-ops");
fs_test!(test_enametoolong_ops, "enametoolong-ops");
fs_test!(test_path_resolution_ops, "path-resolution-ops");
fs_test!(test_posix_fallocate_ops, "posix-fallocate-ops");
fs_test!(
    test_mmap_consistency_ops,
    "mmap-consistency-ops",
    skip_fuse = "writable MAP_SHARED mmap currently returns ENODEV on AgentHarborFS FUSE mounts"
);
fs_test!(test_eisdir_ops, "eisdir-ops");
fs_test!(test_sticky_bit_ops, "sticky-bit-ops");
fs_test!(test_lseek_ops, "lseek-ops");
fs_test!(test_fcntl_lock_ops, "fcntl-lock-ops");
fs_test!(test_readdir_ops, "readdir-ops");
fs_test!(test_multi_open_ops, "multi-open-ops");
fs_test!(test_concurrent_fd_ops, "concurrent-fd-ops");
fs_test!(test_file_type_ops, "file-type-ops");
fs_test!(test_utimensat_ops, "utimensat-ops");
fs_test!(test_dup_ops, "dup-ops");
fs_test!(test_suid_sgid_clear_ops, "suid-sgid-clear-ops");
fs_test!(test_umask_ops, "umask-ops");
fs_test!(test_rename_self_ops, "rename-self-ops");
fs_test!(test_write_after_unlink_ops, "write-after-unlink-ops");
fs_test!(test_readdir_complete_ops, "readdir-complete-ops");
fs_test!(test_dir_nlink_ops, "dir-nlink-ops");
fs_test!(test_nofollow_ops, "nofollow-ops");
fs_test!(test_truncate_error_ops, "truncate-error-ops");
fs_test!(test_unlink_error_ops, "unlink-error-ops");
fs_test!(test_link_error_ops, "link-error-ops");
fs_test!(test_large_file_ops2, "large-file-ops2");
fs_test!(test_enotempty_ops, "enotempty-ops");
fs_test!(test_open_creat_ops, "open-creat-ops");
fs_test!(test_rename_overwrite_ops, "rename-overwrite-ops");
fs_test!(test_ftruncate_error_ops, "ftruncate-error-ops");
fs_test!(test_chown_suid_clear_ops, "chown-suid-clear-ops");
fs_test!(test_mkdir_error_ops, "mkdir-error-ops");
fs_test!(test_symlink_error_ops, "symlink-error-ops");
fs_test!(test_stat_symlink_ops, "stat-symlink-ops");
fs_test!(test_open_dir_error_ops, "open-dir-error-ops");
fs_test!(test_rename_notempty_ops, "rename-notempty-ops");
fs_test!(test_fchmod_fd_ops, "fchmod-fd-ops");
fs_test!(test_dup2_replace_ops, "dup2-replace-ops");
fs_test!(test_pread_error_ops, "pread-error-ops");
fs_test!(test_o_directory_ops, "o-directory-ops");
fs_test!(test_close_reuse_ops, "close-reuse-ops");
fs_test!(test_hardlink_unlink_ops, "hardlink-unlink-ops");
fs_test!(test_link_nofollow_ops, "link-nofollow-ops");
fs_test!(test_unlink_eisdir_ops, "unlink-eisdir-ops");
fs_test!(test_write_boundary_ops, "write-boundary-ops");
fs_test!(test_truncate_follow_ops, "truncate-follow-ops");
fs_test!(test_fstat_types_ops, "fstat-types-ops");
fs_test!(test_cross_dev_ops, "cross-dev-ops");
fs_test!(test_truncate_perm_ops, "truncate-perm-ops");
fs_test!(test_open_many_ops, "open-many-ops");
fs_test!(test_mtime_update_ops, "mtime-update-ops");
fs_test!(test_chmod_error_ops, "chmod-error-ops");
fs_test!(test_creat_semantics_ops, "creat-semantics-ops");
fs_test!(test_lchown_ops, "lchown-ops");
fs_test!(test_file_hole_ops, "file-hole-ops");
fs_test!(
    test_mkfifo_ops,
    "mkfifo-ops",
    skip_fskit = "FSKit kernel does not route mkfifo to createItem"
);
fs_test!(test_flock_ops, "flock-ops");
fs_test!(test_fsync_ops, "fsync-ops");
fs_test!(test_open_path_edge_ops, "open-path-edge-ops");
fs_test!(test_dir_perm_enforce_ops, "dir-perm-enforce-ops");
fs_test!(test_pwrite_pread_ops, "pwrite-pread-ops");
fs_test!(test_open_excl_ops, "open-excl-ops");
// One file held open several times with different access modes: closing one
// descriptor never changes what another descriptor may do, in the same
// process or in another one. The two-process commands start a second helper
// process (see `agentharborfs_test_helper::shared_open_ops`).
fs_test!(
    test_reader_close_keeps_other_process_writer_ops,
    "reader-close-keeps-other-process-writer-ops"
);
fs_test!(
    test_reader_close_keeps_same_process_writer_ops,
    "reader-close-keeps-same-process-writer-ops"
);
fs_test!(
    test_close_during_other_process_dirty_mapping_ops,
    "close-during-other-process-dirty-mapping-ops"
);
// Two caller identities never share an open: a process bound to a branch made
// from a snapshot, and one served from the default branch, open the same path,
// and each one's reads and writes go through its own open. A transport that
// binds branches by path reports the case unavailable, and it is recorded as
// skipped (`agentharborfs_test_helper::shared_open_ops::ProcessBranches`).
fs_test!(
    test_cross_identity_open_not_shared_ops,
    "cross-identity-open-not-shared-ops"
);
fs_test!(test_ctime_update_ops, "ctime-update-ops");
fs_test!(test_rename_open_fd_ops, "rename-open-fd-ops");
fs_test!(test_nlink_rename_ops, "nlink-rename-ops");
fs_test!(test_writev_readv_ops, "writev-readv-ops");
fs_test!(test_rename_dir_ops, "rename-dir-ops");
fs_test!(test_chmod_symlink_ops, "chmod-symlink-ops");
fs_test!(test_stat_nlink_file_ops, "stat-nlink-file-ops");
fs_test!(test_open_trunc_append_ops, "open-trunc-append-ops");
fs_test!(test_rename_file_over_file_ops, "rename-file-over-file-ops");
fs_test!(test_unlink_nlink_zero_ops, "unlink-nlink-zero-ops");
fs_test!(test_mkdir_nlink_ops, "mkdir-nlink-ops");
fs_test!(test_open_rdonly_write_ops, "open-rdonly-write-ops");
fs_test!(test_stat_dev_ino_ops, "stat-dev-ino-ops");
fs_test!(test_openat_ops, "openat-ops");
fs_test!(test_unlinkat_ops, "unlinkat-ops");
fs_test!(test_at_family_ops, "at-family-ops");
fs_test!(test_fcntl_flags_ops, "fcntl-flags-ops");
fs_test!(test_fcntl_dupfd_ops, "fcntl-dupfd-ops");
fs_test!(test_fstatat_ops, "fstatat-ops");
fs_test!(test_fchown_fd_ops, "fchown-fd-ops");
fs_test!(test_rename_file_over_dir_ops, "rename-file-over-dir-ops");
fs_test!(test_multi_fd_seek_ops, "multi-fd-seek-ops");
fs_test!(test_truncate_extend_ops, "truncate-extend-ops");
fs_test!(test_rmdir_error_ops, "rmdir-error-ops");
fs_test!(test_mmap_rw_ops, "mmap-rw-ops");
fs_test!(test_link_perm_error_ops, "link-perm-error-ops");
fs_test!(test_symlink_target_ops, "symlink-target-ops");
fs_test!(
    test_symlink_parent_traversal_ops,
    "symlink-parent-traversal-ops"
);
fs_test!(test_chdir_getcwd_ops, "chdir-getcwd-ops");
fs_test!(test_enotdir_matrix_ops, "enotdir-matrix-ops");
fs_test!(test_enametoolong_matrix_ops, "enametoolong-matrix-ops");
fs_test!(test_eloop_matrix_ops, "eloop-matrix-ops");
fs_test!(test_eacces_search_prefix_ops, "eacces-search-prefix-ops");
fs_test!(test_eacces_write_parent_ops, "eacces-write-parent-ops");
fs_test!(
    test_eperm_non_owner_matrix_ops,
    "eperm-non-owner-matrix-ops"
);
fs_test!(test_sticky_bit_matrix_ops, "sticky-bit-matrix-ops");
fs_test!(test_rename_einval_parent_ops, "rename-einval-parent-ops");
fs_test!(test_rename_dotdot_update_ops, "rename-dotdot-update-ops");
fs_test!(test_rename_hardlink_dest_ops, "rename-hardlink-dest-ops");
fs_test!(test_rename_ctime_ops, "rename-ctime-ops");
fs_test!(test_rename_eisdir_ops, "rename-eisdir-ops");
fs_test!(test_open_trunc_eacces_ops, "open-trunc-eacces-ops");
fs_test!(
    test_open_creat_eacces_parent_ops,
    "open-creat-eacces-parent-ops"
);
fs_test!(test_open_fifo_nonblock_ops, "open-fifo-nonblock-ops");
fs_test!(
    test_large_file_2gb_ops,
    "large-file-2gb-ops",
    minimum_reusable_fuse_capacity_bytes = LARGE_FILE_2GB_REQUIRED_CAPACITY_BYTES
);
fs_test!(
    test_utimensat_symlink_follow_ops,
    "utimensat-symlink-follow-ops"
);
fs_test!(test_timestamp_ordering_ops, "timestamp-ordering-ops");
fs_test!(test_timestamp_subsecond_ops, "timestamp-subsecond-ops");
fs_test!(test_timestamp_y2038_ops, "timestamp-y2038-ops");
fs_test!(
    test_ctime_no_update_on_failure_ops,
    "ctime-no-update-on-failure-ops"
);
fs_test!(test_link_to_dir_eperm_ops, "link-to-dir-eperm-ops");
fs_test!(test_link_exdev_ops, "link-exdev-ops");
fs_test!(test_link_emlink_ops, "link-emlink-ops");
fs_test!(test_mkfifo_error_matrix_ops, "mkfifo-error-matrix-ops");
fs_test!(test_rmdir_dot_dotdot_ops, "rmdir-dot-dotdot-ops");
fs_test!(
    test_rmdir_ebusy_mountpoint_ops,
    "rmdir-ebusy-mountpoint-ops"
);
fs_test!(test_unlink_dir_eperm_ops, "unlink-dir-eperm-ops");
fs_test!(test_unlink_eacces_parent_ops, "unlink-eacces-parent-ops");
fs_test!(test_suid_sgid_write_clear_ops, "suid-sgid-write-clear-ops");
fs_test!(
    test_suid_sgid_truncate_clear_ops,
    "suid-sgid-truncate-clear-ops"
);
fs_test!(test_suid_sgid_chown_clear_ops, "suid-sgid-chown-clear-ops");
fs_test!(test_parent_dir_timestamp_ops, "parent-dir-timestamp-ops");
fs_test!(test_ctime_comprehensive_ops, "ctime-comprehensive-ops");
fs_test!(test_chown_enoent_ops, "chown-enoent-ops");
fs_test!(test_open_perm_eacces_ops, "open-perm-eacces-ops");
fs_test!(
    test_truncate_timestamp_perm_ops,
    "truncate-timestamp-perm-ops"
);
fs_test!(test_symlink_as_target_ops, "symlink-as-target-ops");
fs_test!(test_eisdir_write_ops, "eisdir-write-ops");
fs_test!(test_fifo_link_attr_ops, "fifo-link-attr-ops");
fs_test!(test_mkfifo_umask_ops, "mkfifo-umask-ops");
fs_test!(test_chown_noop_ctime_ops, "chown-noop-ctime-ops");
fs_test!(test_ftruncate_rdonly_ops, "ftruncate-rdonly-ops");
fs_test!(test_sticky_bit_nondir_ops, "sticky-bit-nondir-ops");

// =============================================================================
// Overlay filesystem tests
// =============================================================================
//
// These tests exercise copy-on-write overlay semantics: reading from the lower
// layer, copy-up on write, whiteouts on delete, readdir merging, and re-creation.
//
// Overlay tests require a populated lower layer (base_dir), which is only possible
// with fresh mounts. Pre-existing FUSE/FSKit mounts have no overlay configured,
// so these tests are limited to transports that create fresh mounts (interpose).

/// Set up a fresh mount with a populated lower layer for overlay testing.
///
/// Creates known files in the base_dir before mounting, so the overlay layer
/// can see them as lower-layer content.
/// Root under which an overlay test's LOWER layer must be created.
///
/// Normally the system temp dir. On macOS the FSKit transport needs more care:
/// the extension is sandboxed (`com.apple.security.app-sandbox` is REQUIRED for
/// FSKit modules), and its provisioning profile authorizes only
/// `com.apple.developer.fskit.fsmodule` and
/// `com.apple.security.application-groups`. The broad
/// `com.apple.security.temporary-exception.files.absolute-path.read-write`
/// entitlement present in AgentHarborFSKitExtension.entitlements is NOT in the
/// profile, and an entitlement absent from the profile is silently dropped at
/// runtime — so the extension cannot read a lower layer sitting in an arbitrary
/// location such as $TMPDIR.
///
/// The failure is silent and nasty rather than an error: applying the overlay
/// root succeeds (it only records a path), but every subsequent lower-layer
/// `stat`/`read` is denied, so lookups report NotFound, items get no identity,
/// and the kernel — which already cached the size from the read-through
/// getattr — zero-fills the range. `ls -l` shows the right size while `cat`
/// returns NUL bytes.
///
/// The app-group container IS profile-authorized, so it is a location both the
/// test process and the sandboxed extension can read.
#[cfg(target_os = "macos")]
fn overlay_lower_root_base(transport: Transport) -> Option<PathBuf> {
    if !matches!(transport, Transport::FSKit) {
        return None;
    }
    let base = dirs::home_dir()?
        .join("Library/Group Containers/group.com.agentharbor.AgentHarbor")
        .join("agentharborfs-overlay-tests");
    std::fs::create_dir_all(&base).ok()?;
    Some(base)
}

#[cfg(not(target_os = "macos"))]
fn overlay_lower_root_base(_transport: Transport) -> Option<PathBuf> {
    None
}

async fn setup_overlay_test(
    mode: &dyn AgentHarborFsMode,
    backstore: BackstoreConfig,
    transport: Transport,
) -> Result<SetupResult, AgentHarborFsError> {
    let mut builder = tempfile::Builder::new();
    builder.prefix("agentharborfs-overlay-test-");
    let temp_dir = match overlay_lower_root_base(transport) {
        Some(base) => builder.tempdir_in(base),
        None => builder.tempdir(),
    }
    .map_err(AgentHarborFsError::Io)?;

    let base_dir = temp_dir.path().to_path_buf();

    // Populate the lower layer with known files matching overlay_ops expectations
    std::fs::write(base_dir.join("lower_file.txt"), b"LOWER_CONTENT")
        .map_err(AgentHarborFsError::Io)?;
    std::fs::write(base_dir.join("lower_only.txt"), b"DELETE_ME")
        .map_err(AgentHarborFsError::Io)?;
    std::fs::create_dir(base_dir.join("lower_dir")).map_err(AgentHarborFsError::Io)?;
    std::fs::write(base_dir.join("lower_dir/nested.txt"), b"NESTED_LOWER")
        .map_err(AgentHarborFsError::Io)?;
    std::fs::create_dir(base_dir.join("lower_dir_only")).map_err(AgentHarborFsError::Io)?;

    let config = match backstore {
        BackstoreConfig::InMemory => ModeConfig {
            backstore: BackstoreSpec::InMemory,
            base_dir: Some(base_dir),
            timeout: Duration::from_secs(30),
            label: Some("overlay-test".to_string()),
            fuse_standalone: true,
            ..Default::default()
        },
        BackstoreConfig::BumpAllocator => ModeConfig {
            backstore: BackstoreSpec::InMemory,
            base_dir: Some(base_dir),
            timeout: Duration::from_secs(30),
            label: Some("overlay-test-bump".to_string()),
            fuse_standalone: true,
            use_bump_allocator: true,
            sparse_device_size_mb: BUMP_ALLOCATOR_TEST_DEVICE_SIZE_MB,
            ..Default::default()
        },
    };

    let result = mode.setup(&config).await?;
    std::mem::forget(temp_dir);
    Ok(result)
}

/// Run a single overlay-flavoured test through the overlay-specific
/// setup path. Factored out so `overlay_fs_test!` stays a thin wrapper.
async fn run_overlay_fs_test(
    transport: Transport,
    backstore: BackstoreConfig,
    test_fn_name: &str,
    cmd: &str,
) {
    if !transport_available(transport) {
        skip_void!(&format!(
            "{} for {} transport ({:?} backstore): infrastructure not available",
            test_fn_name, transport, backstore
        ));
    }
    if find_test_helper_path().is_err() {
        skip_void!(
            "agentharborfs-e2e-test-helper not built (run: cargo build -p agentharborfs-e2e-tests)"
        );
    }
    let mode = create_mode(transport);
    let setup = match setup_overlay_test(mode.as_ref(), backstore, transport).await {
        Ok(setup) => setup,
        Err(e) => {
            skip_void!(&format!(
                "{} for {} transport ({:?} backstore): overlay setup failed: {}",
                test_fn_name, transport, backstore, e
            ));
        }
    };
    let working_dir = &setup.working_dir;
    let mut result = run_test_command(
        mode.as_ref(),
        working_dir,
        cmd,
        &[working_dir.to_str().unwrap()],
    )
    .await
    .and_then(HelperOutcome::require_passed);
    if result.is_ok() {
        result = run_pairing_check(pairing_check_for_fresh_mount(transport, &setup).as_ref()).await;
    }
    let _ = mode.teardown().await;
    result.unwrap_or_else(|e| {
        panic!(
            "{} failed for {} transport ({:?} backstore): {}",
            cmd, transport, backstore, e
        )
    });
}

/// Generate an overlay filesystem test across every transport that can mount
/// with a populated lower layer (see `emit_overlay_transport_cases!`).
///
/// Overlay is the highest-semantic-density part of the filesystem — identity
/// allocation, whiteout policy, lower fallback — and it ran on Interpose ALONE
/// until 2026-07-31. That is why a run of FSKit-specific overlay defects
/// shipped unnoticed; every one of them was found within hours of this matrix
/// being widened, and none was reachable from the Interpose case.
///
/// The four defects it caught, all now fixed (M5 in
/// milestones/AgentHarborFS/Adapter-Thinning.milestones.org):
///   * FSKit mounts never wrote the InMemory backstore marker, so copy-up set
///     a stream size for blocks that were never written — a lower-only file
///     read back at the right size and ALL ZEROS.
///   * `af_resolve_id` had the lower-layer fallback in only one of its two
///     arms, and the FSKit mount root takes the other one.
///   * A pass-through file's identity CHANGED when it was copied up, which
///     makes the FSKit kernel silently stop dispatching `removeItem`:
///     `unlink()` returned 0 without deleting anything.
///   * `FsCore::readdir_plus_raw` — the entry point adapters use — had its own
///     traversal that read only the upper layer, so pass-through files were
///     missing from `ls` entirely.
///
/// Keep every transport in this matrix. Each of the above was invisible from
/// the transport that was already covered.
macro_rules! overlay_fs_test {
    ($test_fn:ident, $cmd:expr) => {
        emit_overlay_transport_cases! {
            #[tokio::test]
            async fn $test_fn(
                #[case] transport: Transport,
                #[case] backstore: BackstoreConfig,
            ) {
                run_overlay_fs_test(
                    transport,
                    backstore,
                    stringify!($test_fn),
                    $cmd,
                )
                .await;
            }
        }
    };
}

overlay_fs_test!(test_overlay_read_lower, "overlay-read-lower");
overlay_fs_test!(test_overlay_copy_up, "overlay-copy-up");
overlay_fs_test!(test_overlay_whiteout, "overlay-whiteout");
overlay_fs_test!(test_overlay_readdir_merge, "overlay-readdir-merge");
overlay_fs_test!(test_overlay_recreate, "overlay-recreate");
overlay_fs_test!(test_overlay_comprehensive, "overlay-comprehensive");
overlay_fs_test!(test_overlay_metadata_mutation, "overlay-metadata-mutation");
