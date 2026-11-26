// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Test filesystem detection for E2E matrix tests.
//!
//! This module provides unified detection of available filesystems and sandbox
//! capabilities for matrix testing. It reuses existing infrastructure from:
//! - `fs-snapshots-test-harness`: ZFS and Btrfs detection and environment setup
//! - `ah-cli::test_config`: Test filesystem paths and configuration
//! - `ah-sandbox`: Sandbox provider availability
//!
//! # Design Philosophy
//!
//! Rather than duplicating detection code, this module provides thin wrappers
//! over existing utilities, ensuring consistency across the test suite.
//!
//! # Usage
//!
//! ```rust,ignore
//! use acp_client_runs_scenario::test_filesystem_detection::TestFilesystemCapabilities;
//!
//! let caps = TestFilesystemCapabilities::detect();
//!
//! if caps.zfs_ready {
//!     // Run ZFS snapshot tests
//! }
//!
//! if caps.sandbox_ready {
//!     // Run sandboxed tests
//! }
//! ```

use crate::agent_types::AgentType;
use ah_cli::test_config;
use ah_domain_types::WorkingCopyMode;
use ah_fs_snapshots::FsSnapshotProvider;
#[cfg(unix)]
use ah_fs_snapshots_daemon::client::DaemonClient;
use ah_process_output::ReliableOutput;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use tracing::{debug, info};

#[cfg(unix)]
use std::os::unix::fs::MetadataExt;

/// Filename of the marker dropped beside an auto-spawned `ah-fs-snapshots-daemon`
/// socket so other tests can recognize it as an unprivileged daemon (no sudo).
const TEST_AUTOSPAWN_MARKER_NAME: &str = ".auto-spawned-by-test-harness";

/// Unified detection results for E2E matrix tests.
///
/// This struct captures the availability of various filesystem and sandbox
/// capabilities, enabling tests to gracefully skip unavailable modes.
#[derive(Debug, Clone)]
pub struct TestFilesystemCapabilities {
    /// Whether ZFS is ready for snapshot testing.
    ///
    /// True when:
    /// - ZFS tools are installed (`zfs` and `zpool` binaries)
    /// - Test ZFS dataset exists and is mounted
    /// - Running with sufficient privileges (typically root)
    pub zfs_ready: bool,

    /// Whether Btrfs is ready for snapshot testing.
    ///
    /// True when:
    /// - Btrfs tools are installed (`btrfs`, `mkfs.btrfs`, `losetup`, `mount`)
    /// - Running with sufficient privileges (typically root)
    pub btrfs_ready: bool,

    /// Exact privileged daemon socket that authorized the configured ZFS test
    /// dataset during detection.
    ///
    /// Tests must propagate this path to nested workspace-provisioning
    /// processes. Rediscovering a worktree-default socket later can select a
    /// different, unprivileged daemon or one with a different allowlist.
    pub zfs_daemon_socket: Option<String>,

    /// Exact privileged daemon socket selected for Btrfs test operations.
    pub btrfs_daemon_socket: Option<String>,

    /// Whether git worktree mode is available.
    ///
    /// Always true since git is a required dependency for the project.
    pub git_ready: bool,

    /// Whether AgentHarborFS overlay mode is available.
    ///
    /// True when the AgentHarborFS daemon socket exists and is connectable.
    /// This indicates that AgentHarborFS has been started for the test session.
    pub agentharborfs_ready: bool,

    /// Whether FSKit overlay mode is available (macOS 15.4+).
    ///
    /// True when running on macOS 15.4+ with the FSKit extension installed
    /// and activated. Detected via `agentharborfs::modes::supports_fskit()`.
    /// FSKit provides native Apple user-space filesystem support without
    /// requiring FUSE or a daemon socket.
    pub fskit_ready: bool,

    /// Whether AgentHarborFS interpose mode is available (macOS only, daemon running).
    ///
    /// True when running on macOS with the AgentHarborFS daemon socket available.
    /// Interpose mode uses DYLD injection to intercept filesystem calls
    /// and communicate with the daemon via socket.
    pub interpose_ready: bool,

    /// Path to the AgentHarborFS FUSE mount point, if available and accessible.
    ///
    /// This is used as the temp directory base for overlay mode tests, because
    /// the AgentHarborFS provider requires the source path to reside inside the FUSE mount
    /// (it probes upward for `.agentharborfs/control` to discover the mount root).
    ///
    /// Detected via `ah_domain_types::get_default_mount_point()` and validated
    /// by checking for the `.agentharborfs/control` file.
    pub agentharborfs_mount: Option<PathBuf>,

    /// Whether AgentHarborFS FUSE overlay branch directories can be used as a process cwd.
    ///
    /// A visible mount is not enough for REST/ACP overlay execution: the agent
    /// subprocess is launched with the prepared `/branches/<id>/...` directory
    /// as its current directory, so detection must prove that path can actually
    /// be used for process launch.
    pub agentharborfs_overlay_cwd_ready: bool,

    /// Whether the sandbox provider is available.
    ///
    /// True when the sandbox runtime requirements are met:
    /// - Linux user namespaces support (unprivileged)
    /// - The sandbox-core crate can create namespace isolation
    pub sandbox_ready: bool,

    /// Path to the preferred test filesystem root, if available.
    ///
    /// This is determined by:
    /// 1. `AH_TEST_FILESYSTEM_ROOT` environment variable
    /// 2. ZFS test mount point from `just create-test-filesystems`
    pub test_root: Option<PathBuf>,

    /// Whether OpenCode agent binary is available.
    pub opencode_available: bool,

    /// Whether Codex agent binary is available.
    pub codex_available: bool,

    /// Whether Claude Code agent binary is available.
    pub claude_code_available: bool,

    /// Whether Goose agent binary is available.
    pub goose_available: bool,

    /// Whether Grok Build CLI binary is available.
    pub grok_available: bool,

    /// Whether AntiGravity CLI binary is available.
    pub antigravity_available: bool,

    /// Whether the LLM API Proxy binary is available.
    ///
    /// Required for running real agents with mocked LLM responses.
    pub llm_proxy_available: bool,

    /// Detailed status messages for debugging.
    pub status_messages: Vec<String>,
}

impl TestFilesystemCapabilities {
    /// Detect all available filesystem and sandbox capabilities.
    ///
    /// This performs runtime detection of available features, suitable for
    /// use in test setup to determine which matrix dimensions are available.
    ///
    /// This entry point only checks for an *existing* daemon socket; it never
    /// spawns one.  Tests that only need overlay support (and therefore can
    /// work against an unprivileged daemon) should call
    /// [`Self::detect_for_overlay`] which additionally tries to spawn a
    /// per-worktree daemon when none is running.
    pub fn detect() -> Self {
        Self::detect_inner(false)
    }

    /// Like [`Self::detect`] but additionally tries to spawn a per-worktree
    /// `ah-fs-snapshots-daemon` if one isn't already running.  The auto-spawned
    /// daemon runs as the current user (no `sudo`), which is sufficient for
    /// REST overlay-mode tests but **not** for ZFS/Btrfs daemon-privileged
    /// operations.  Use [`Self::detect`] for the latter.
    pub fn detect_for_overlay() -> Self {
        Self::detect_inner(true)
    }

    fn detect_inner(autospawn_daemon: bool) -> Self {
        let mut status_messages = Vec::new();

        // Check if the ah-fs-snapshots-daemon is available
        // This daemon handles privileged ZFS/Btrfs operations without requiring root
        // See specs/FS-Snapshots/FS-Snapshots-Overview.md
        let daemon_available = if autospawn_daemon {
            Self::check_agentharborfs_socket_with_autospawn()
        } else {
            Self::probe_existing_agentharborfs_socket()
        };
        // Detect ZFS availability
        // ZFS operations can be performed via daemon (no root needed) or directly (root needed)
        let zfs_tools_available = fs_snapshots_test_harness::zfs_available();
        let zfs_is_root = fs_snapshots_test_harness::zfs_is_root();
        let zfs_dataset_exists = test_config::get_zfs_test_mount_point().is_ok();
        let zfs_dataset = test_config::zfs::dataset_path();
        let zfs_daemon_socket = zfs_dataset_exists
            .then(|| Self::privileged_zfs_daemon_socket_path(&zfs_dataset))
            .flatten();

        // ZFS is ready if tools are available, dataset exists, and either:
        // - Running as root (direct operations)
        // - Daemon is available (privileged operations via socket)
        let zfs_has_privileges = zfs_is_root || zfs_daemon_socket.is_some();
        let zfs_ready = zfs_tools_available && zfs_has_privileges && zfs_dataset_exists;

        if !zfs_tools_available {
            status_messages.push("ZFS: tools not installed".to_string());
        } else if !zfs_dataset_exists {
            status_messages.push(
                "ZFS: test dataset not found (run `just create-test-filesystems`)".to_string(),
            );
        } else if !zfs_has_privileges {
            status_messages.push(
                "ZFS: requires daemon or root (run `just start-ah-fs-snapshots-daemon`)"
                    .to_string(),
            );
        } else {
            let method = if zfs_daemon_socket.is_some() {
                "via privileged daemon"
            } else {
                "as root"
            };
            status_messages.push(format!("ZFS: ready ({})", method));
        }

        // Detect Btrfs availability
        // Btrfs operations can also be performed via daemon
        let btrfs_tools_available = fs_snapshots_test_harness::btrfs_available();
        let btrfs_is_root = fs_snapshots_test_harness::btrfs_is_root();
        // Check for Btrfs test mount using standard cache location or environment override
        let btrfs_test_mount = Self::btrfs_test_mount();
        let btrfs_mount_exists = btrfs_test_mount.is_some();
        let btrfs_daemon_socket =
            btrfs_test_mount.as_deref().and_then(Self::privileged_btrfs_daemon_socket_path);
        let btrfs_has_privileges = btrfs_is_root || btrfs_daemon_socket.is_some();
        let btrfs_ready = btrfs_tools_available && btrfs_has_privileges && btrfs_mount_exists;

        if !btrfs_tools_available {
            status_messages.push("Btrfs: tools not installed".to_string());
        } else if !btrfs_mount_exists {
            status_messages.push(
                "Btrfs: test mount not found (run `just create-test-filesystems`)".to_string(),
            );
        } else if !btrfs_has_privileges {
            status_messages.push(
                "Btrfs: requires daemon or root (run `just start-ah-fs-snapshots-daemon`)"
                    .to_string(),
            );
        } else {
            let method = if btrfs_daemon_socket.is_some() {
                "via privileged daemon"
            } else {
                "as root"
            };
            status_messages.push(format!("Btrfs: ready ({})", method));
        }

        // Git is always ready (required dependency)
        let git_ready = true;
        status_messages.push("Git: ready".to_string());

        // Detect AgentHarborFS daemon socket availability
        if daemon_available {
            status_messages.push("AgentHarborFS: daemon socket available".to_string());
        } else {
            status_messages.push("AgentHarborFS: daemon not running".to_string());
        }

        // Detect AgentHarborFS mount point availability (needed for overlay mode).
        // On Unix, the daemon creates a FUSE mount. On Windows, the WinFsp host
        // provides the mount directly at a drive letter without a daemon socket.
        // Check the mount point unconditionally so cow-overlay works on both.
        let mount_point = ah_domain_types::get_default_mount_point();
        let control = mount_point.join(".agentharborfs").join("control");
        let agentharborfs_mount = if control.exists() {
            status_messages.push(format!(
                "AgentHarborFS mount: {} (available)",
                mount_point.display()
            ));
            Some(mount_point)
        } else {
            status_messages.push(format!(
                "AgentHarborFS mount: {} (not found)",
                mount_point.display()
            ));
            None
        };

        let agentharborfs_overlay_cwd_ready = agentharborfs_mount.as_deref().is_some_and(|mount| {
            match Self::probe_agentharborfs_overlay_process_cwd(mount) {
                Ok(()) => {
                    status_messages.push(format!(
                        "AgentHarborFS overlay cwd: {} (available)",
                        mount.display()
                    ));
                    true
                }
                Err(reason) => {
                    status_messages.push(format!(
                        "AgentHarborFS overlay cwd: {} (not available: {})",
                        mount.display(),
                        reason
                    ));
                    false
                }
            }
        });

        // Detect FSKit availability (macOS 15.4+ native overlay).
        //
        // The FSKit extension being *installed* (`supports_fskit()`) is necessary
        // but NOT sufficient for the `overlay_fskit` working-copy mode: delegated
        // REST provisioning needs a shared, live, handoff-able FSKit mount pinned
        // via `AGENTHARBORFS_FSKIT_MOUNT_POINT` (see `resolve_shared_fskit_mount` in the
        // REST executor). Without one — a missing/stale `fskit_mount.current`
        // pointer, or a phantom/wedged extension that fails the control-RPC
        // liveness probe — the delegated agent falls back to an *owned* mount it
        // cannot hand off, and `ah branch create` fails. Gate `fskit_ready` on an
        // actual usable shared mount so the mode is skipped (not failed) on such
        // hosts, mirroring the strict runtime probes that already gate the generic
        // `overlay` mode and the daemon-gated `overlay_interpose` mode.
        #[cfg(target_os = "macos")]
        let fskit_extension_installed = agentharborfs::modes::supports_fskit();
        #[cfg(not(target_os = "macos"))]
        let fskit_extension_installed = false;

        #[cfg(target_os = "macos")]
        let fskit_ready = fskit_extension_installed
            && ah_fs_snapshots::AgentHarborFsProvider::shared_fskit_mount_usable();
        #[cfg(not(target_os = "macos"))]
        let fskit_ready = false;

        if fskit_ready {
            status_messages.push(
                "FSKit: available (macOS 15.4+ native overlay, shared mount live)".to_string(),
            );
        } else if fskit_extension_installed {
            status_messages.push(
                "FSKit: extension installed but no usable shared mount (overlay_fskit skipped; \
                 provision via `just create-test-filesystems`)"
                    .to_string(),
            );
        } else {
            status_messages.push("FSKit: not available".to_string());
        }

        // Detect AgentHarborFS interpose mode availability (macOS only, requires daemon)
        #[cfg(target_os = "macos")]
        let interpose_ready = daemon_available;
        #[cfg(not(target_os = "macos"))]
        let interpose_ready = false;

        if interpose_ready {
            status_messages
                .push("Interpose: available (AgentHarborFS daemon + DYLD injection)".to_string());
        } else if cfg!(target_os = "macos") {
            status_messages.push("Interpose: not available (daemon not running)".to_string());
        } else {
            status_messages.push("Interpose: not available (macOS only)".to_string());
        }

        // AgentHarborFS is ready if the daemon socket exists OR the mount is directly accessible
        let agentharborfs_ready = daemon_available || agentharborfs_mount.is_some();

        // Detect sandbox availability
        let sandbox_ready = Self::check_user_namespace_support();
        if sandbox_ready {
            if cfg!(target_os = "windows") {
                status_messages.push("Sandbox: Windows Job Objects available".to_string());
            } else {
                status_messages.push("Sandbox: user namespaces available".to_string());
            }
        } else {
            status_messages
                .push("Sandbox: not available (check platform/kernel config)".to_string());
        }

        // Get preferred test root
        let test_root = test_config::get_preferred_test_filesystem_root();
        if let Some(ref root) = test_root {
            status_messages.push(format!("Test root: {}", root.display()));
        } else {
            status_messages.push("Test root: not configured".to_string());
        }

        // Detect agent availability
        let opencode_available = Self::check_binary_available(AgentType::OpenCode.binary_name());
        let codex_available = Self::check_binary_available(AgentType::Codex.binary_name());
        let claude_code_available =
            Self::check_binary_available(AgentType::ClaudeCode.binary_name());
        let goose_available = Self::check_binary_available(AgentType::Goose.binary_name());
        let grok_available = Self::check_binary_available(AgentType::Grok.binary_name());
        let antigravity_available =
            Self::check_binary_available(AgentType::AntiGravity.binary_name());
        let llm_proxy_available = Self::check_binary_available("llm-api-proxy");

        // Add agent status messages
        let agents_available: Vec<&str> = [
            ("OpenCode", opencode_available),
            ("Codex", codex_available),
            ("ClaudeCode", claude_code_available),
            ("Goose", goose_available),
            ("Grok", grok_available),
            ("AntiGravity", antigravity_available),
        ]
        .iter()
        .filter(|(_, available)| *available)
        .map(|(name, _)| *name)
        .collect();

        if agents_available.is_empty() {
            status_messages.push("Agents: none available".to_string());
        } else {
            status_messages.push(format!("Agents: {} available", agents_available.join(", ")));
        }

        if llm_proxy_available {
            status_messages.push("LLM API Proxy: available".to_string());
        } else {
            status_messages.push("LLM API Proxy: not found".to_string());
        }

        let caps = Self {
            zfs_ready,
            btrfs_ready,
            zfs_daemon_socket,
            btrfs_daemon_socket,
            git_ready,
            agentharborfs_ready,
            agentharborfs_mount,
            agentharborfs_overlay_cwd_ready,
            fskit_ready,
            interpose_ready,
            sandbox_ready,
            test_root,
            opencode_available,
            codex_available,
            claude_code_available,
            goose_available,
            grok_available,
            antigravity_available,
            llm_proxy_available,
            status_messages,
        };

        debug!("Detected filesystem capabilities: {:?}", caps);

        caps
    }

    fn probe_agentharborfs_overlay_process_cwd(mount_point: &Path) -> Result<(), String> {
        static PROBE: OnceLock<(PathBuf, Result<(), String>)> = OnceLock::new();

        if let Some((cached_mount, cached_result)) = PROBE.get() {
            if cached_mount == mount_point {
                return cached_result.clone();
            }
        }

        let result = Self::run_agentharborfs_overlay_process_cwd_probe(mount_point);
        let _ = PROBE.set((mount_point.to_path_buf(), result.clone()));
        result
    }

    fn run_agentharborfs_overlay_process_cwd_probe(mount_point: &Path) -> Result<(), String> {
        let repo = tempfile::Builder::new()
            .prefix(".agentharborfs-overlay-cwd-probe.")
            .tempdir_in(mount_point)
            .map_err(|err| format!("create probe workspace: {err}"))?;

        let provider = ah_fs_snapshots::AgentHarborFsProvider::with_mode(
            ah_fs_snapshots::AgentHarborFsMode::Fuse,
        );
        let workspace = provider
            .prepare_writable_workspace(repo.path(), WorkingCopyMode::CowOverlay)
            .map_err(|err| format!("prepare AgentHarborFS branch workspace: {err}"))?;

        let spawn_result = Self::spawn_success_in_current_dir(&workspace.exec_path);
        if let Err(err) = provider.cleanup(&workspace.cleanup_token) {
            debug!(
                cleanup_token = %workspace.cleanup_token,
                error = %err,
                "AgentHarborFS overlay cwd probe cleanup failed"
            );
        }

        spawn_result.map_err(|err| {
            format!(
                "spawn probe failed in prepared branch cwd {}: {}",
                workspace.exec_path.display(),
                err
            )
        })
    }

    fn spawn_success_in_current_dir(path: &Path) -> Result<(), String> {
        let mut command = Self::success_command();
        let status = command.current_dir(path).status().map_err(|err| err.to_string())?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("probe command exited with {status}"))
        }
    }

    #[cfg(target_os = "windows")]
    fn success_command() -> Command {
        let mut command = Command::new("cmd");
        command.args(["/C", "exit", "0"]);
        command
    }

    #[cfg(not(target_os = "windows"))]
    fn success_command() -> Command {
        Command::new("true")
    }

    /// Check if the AgentHarborFS daemon socket exists and is connectable, spawning
    /// a per-worktree daemon as the current user if one isn't already running.
    ///
    /// The auto-spawned daemon **does not** have privileged (`sudo`) access,
    /// so it can satisfy only socket-only callers (e.g. REST overlay-mode
    /// tests).  Callers needing privileged ZFS/Btrfs operations should use
    /// [`Self::probe_existing_agentharborfs_socket`] which only finds the official
    /// daemon (started by `just start-ah-fs-snapshots-daemon`, which runs
    /// the daemon as root).
    fn check_agentharborfs_socket_with_autospawn() -> bool {
        if Self::probe_existing_agentharborfs_socket() {
            return true;
        }

        // Try to start the daemon ourselves (Unix only).
        #[cfg(unix)]
        if Self::ensure_test_agentharborfs_daemon() {
            return Self::probe_existing_agentharborfs_socket();
        }

        // On Windows, check named pipe location for daemon
        #[cfg(target_os = "windows")]
        {
            if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
                let run_dir = format!("{}\\AgentHarbor\\run", local_app_data);
                if std::path::Path::new(&run_dir).exists() {
                    debug!("Found AgentHarborFS run dir on Windows: {}", run_dir);
                    // The daemon socket on Windows is a named pipe, which doesn't appear
                    // as a filesystem path. The presence of the run directory suggests
                    // the daemon may be configured. Full named-pipe connect check could
                    // be added here in the future.
                }
            }
        }

        false
    }

    /// Probe for an already-running daemon socket without attempting to start one.
    fn probe_existing_agentharborfs_socket() -> bool {
        for path in Self::current_worktree_agentharborfs_socket_candidates() {
            if Self::agentharborfs_socket_responds(&path) {
                debug!("Found AgentHarborFS socket at: {}", path);
                return true;
            }
        }
        false
    }

    fn current_worktree_agentharborfs_socket_candidates() -> Vec<String> {
        let mut socket_paths = Vec::new();

        // First, try using the daemonctl to get the worktree-specific socket path.
        if let Some(path) = Self::worktree_agentharborfs_socket_path() {
            push_socket_candidate(&mut socket_paths, path);
        }

        // Also check environment variables for explicit socket overrides.
        // SOCKET_ENV_VAR mirrors DaemonClient::SOCKET_ENV_VAR but is replicated
        // here so non-unix targets (where the `client` module is cfg-gated out)
        // still compile.
        for var in ["AH_FS_SNAPSHOTS_DAEMON_SOCKET", "AGENTHARBORFS_SOCKET"] {
            if let Ok(socket_path) = std::env::var(var) {
                push_socket_candidate(&mut socket_paths, socket_path);
            }
        }

        // Fall back to checking standard socket locations.
        push_socket_candidate(&mut socket_paths, "/run/agentharborfs/daemon.sock");
        push_socket_candidate(&mut socket_paths, "/tmp/agentharborfs/daemon.sock");
        if let Ok(uid) = std::env::var("UID").or_else(|_| {
            Command::new("id")
                .arg("-u")
                .reliable_output()
                .ok()
                .and_then(|o| String::from_utf8(o.stdout).ok())
                .map(|s| s.trim().to_string())
                .ok_or(std::env::VarError::NotPresent)
        }) {
            push_socket_candidate(
                &mut socket_paths,
                format!("/run/user/{}/agentharborfsd/ah-fs-snapshots-daemon", uid),
            );
        }
        if let Ok(runtime_dir) = std::env::var("XDG_RUNTIME_DIR") {
            push_socket_candidate(
                &mut socket_paths,
                format!("{}/agentharborfsd/ah-fs-snapshots-daemon", runtime_dir),
            );
        }
        socket_paths
    }

    fn privileged_agentharborfs_socket_candidates() -> Vec<String> {
        let mut socket_paths = Self::current_worktree_agentharborfs_socket_candidates();

        if let Ok(uid) = std::env::var("UID").or_else(|_| {
            Command::new("id")
                .arg("-u")
                .reliable_output()
                .ok()
                .and_then(|o| String::from_utf8(o.stdout).ok())
                .map(|s| s.trim().to_string())
                .ok_or(std::env::VarError::NotPresent)
        }) {
            push_agentharborfsd_directory_socket_candidates(
                &mut socket_paths,
                std::path::Path::new("/run/user").join(uid).join("agentharborfsd"),
            );
        }
        if let Ok(runtime_dir) = std::env::var("XDG_RUNTIME_DIR") {
            push_agentharborfsd_directory_socket_candidates(
                &mut socket_paths,
                std::path::Path::new(&runtime_dir).join("agentharborfsd"),
            );
        }

        socket_paths
    }

    #[cfg(unix)]
    fn agentharborfs_socket_responds(path: &str) -> bool {
        std::path::Path::new(path).exists() && DaemonClient::with_socket_path(path).ping().is_ok()
    }

    #[cfg(not(unix))]
    fn agentharborfs_socket_responds(_path: &str) -> bool {
        false
    }

    /// Resolve the worktree-specific AgentHarborFS socket path via the daemonctl
    /// helper (preferred) or the daemon binary's `print-socket-path` subcommand.
    fn worktree_agentharborfs_socket_path() -> Option<String> {
        let candidates = [
            "ah-fs-snapshots-daemonctl".to_string(),
            Self::workspace_target_binary("ah-fs-snapshots-daemonctl"),
        ];
        for cmd in &candidates {
            if let Ok(output) = Command::new(cmd).arg("print-socket-path").reliable_output() {
                if output.status.success() {
                    let path = String::from_utf8_lossy(&output.stdout).trim().to_string();
                    if !path.is_empty() {
                        return Some(path);
                    }
                }
            }
        }
        None
    }

    /// Resolve a binary inside the workspace `target/{debug,release}` dir,
    /// preferring whichever the running test binary itself was compiled with.
    fn workspace_target_binary(name: &str) -> String {
        // The test binary lives at <workspace>/target/<profile>/deps/<binary>.
        if let Ok(exe) = std::env::current_exe() {
            // <profile>/deps/test-bin → <profile>/<name>
            if let Some(profile_dir) = exe.parent().and_then(|p| p.parent()) {
                let candidate = profile_dir.join(name);
                if candidate.exists() {
                    return candidate.to_string_lossy().into_owned();
                }
            }
        }
        name.to_string()
    }

    /// Ensure the `ah-fs-snapshots-daemon` is running for this worktree.
    ///
    /// Returns `true` once a responsive socket exists (or already existed).
    /// File-locks the spawn attempt so multiple parallel test processes do not
    /// race to launch the same daemon.
    #[cfg(unix)]
    fn ensure_test_agentharborfs_daemon() -> bool {
        use fs2::FileExt;
        use std::fs::OpenOptions;
        use std::time::{Duration, Instant};

        let socket_path = match Self::worktree_agentharborfs_socket_path() {
            Some(p) => p,
            None => {
                debug!("ensure_test_agentharborfs_daemon: no worktree socket path resolvable");
                return false;
            }
        };
        if Self::agentharborfs_socket_responds(&socket_path) {
            return true;
        }

        let socket_dir = std::path::Path::new(&socket_path)
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| std::path::PathBuf::from("/tmp"));
        if let Err(e) = std::fs::create_dir_all(&socket_dir) {
            debug!("ensure_test_agentharborfs_daemon: failed to create socket dir: {e}");
            return false;
        }
        let lock_path = socket_dir.join("test-spawn.lock");
        let lock_file = match OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&lock_path)
        {
            Ok(f) => f,
            Err(e) => {
                debug!("ensure_test_agentharborfs_daemon: open lock {lock_path:?}: {e}");
                return false;
            }
        };
        if let Err(e) = lock_file.lock_exclusive() {
            debug!("ensure_test_agentharborfs_daemon: lock_exclusive: {e}");
            return false;
        }

        // Re-check after acquiring the lock — another process may have spawned
        // the daemon while we were waiting.
        if Self::agentharborfs_socket_responds(&socket_path) {
            let _ = fs2::FileExt::unlock(&lock_file);
            return true;
        }
        if std::path::Path::new(&socket_path).exists() {
            let _ = std::fs::remove_file(&socket_path);
        }

        let daemon_bin = Self::workspace_target_binary("ah-fs-snapshots-daemon");
        if !std::path::Path::new(&daemon_bin).exists()
            && which::which("ah-fs-snapshots-daemon").is_err()
        {
            debug!("ensure_test_agentharborfs_daemon: daemon binary not found");
            let _ = fs2::FileExt::unlock(&lock_file);
            return false;
        }
        let bin = if std::path::Path::new(&daemon_bin).exists() {
            daemon_bin
        } else {
            "ah-fs-snapshots-daemon".to_string()
        };

        info!(
            "ensure_test_agentharborfs_daemon: starting daemon at socket {} (binary {})",
            socket_path, bin
        );

        // Spawn the daemon detached so it survives the test process and is
        // shared across nextest workers.  We deliberately don't track the
        // child handle — re-launching is cheap and `--socket-path` is a stable
        // worktree-scoped key.
        let log_path = socket_dir.join("test-daemon.log");
        let log_file = match OpenOptions::new().create(true).append(true).open(&log_path) {
            Ok(f) => f,
            Err(e) => {
                debug!("ensure_test_agentharborfs_daemon: open log {log_path:?}: {e}");
                let _ = fs2::FileExt::unlock(&lock_file);
                return false;
            }
        };
        let log_dup = match log_file.try_clone() {
            Ok(f) => f,
            Err(e) => {
                debug!("ensure_test_agentharborfs_daemon: clone log fd: {e}");
                let _ = fs2::FileExt::unlock(&lock_file);
                return false;
            }
        };
        let spawn_result = {
            use std::os::unix::process::CommandExt;
            let mut cmd = Command::new(&bin);
            cmd.arg("--socket-path").arg(&socket_path).arg("--log-level").arg("warn");
            let zfs_dataset = test_config::zfs::dataset_path();
            if !zfs_dataset.is_empty() {
                cmd.arg("--allowed-zfs-dataset").arg(zfs_dataset);
            }
            if let Ok(btrfs_path) = test_config::get_btrfs_test_mount_point() {
                cmd.arg("--allowed-btrfs-path").arg(btrfs_path);
            }
            cmd.stdin(std::process::Stdio::null()).stdout(log_file).stderr(log_dup);
            unsafe {
                cmd.pre_exec(|| {
                    // Detach from the test process group so SIGINT in the
                    // test runner doesn't tear down the daemon.
                    libc::setsid();
                    Ok(())
                });
            }
            cmd.spawn()
        };
        if let Err(e) = spawn_result {
            debug!("ensure_test_agentharborfs_daemon: spawn failed: {e}");
            let _ = fs2::FileExt::unlock(&lock_file);
            return false;
        }

        // Wait for the socket to appear, then drop a marker file so other
        // tests can tell this is an unprivileged auto-spawn (the official
        // daemon is started via `sudo` by `just start-ah-fs-snapshots-daemon`
        // and runs as root, so the marker is absent).
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if std::path::Path::new(&socket_path).exists() {
                let marker_path = socket_dir.join(TEST_AUTOSPAWN_MARKER_NAME);
                let _ = std::fs::write(
                    &marker_path,
                    b"auto-spawned by acp-client-runs-scenario tests\n",
                );
                let _ = fs2::FileExt::unlock(&lock_file);
                return true;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        debug!(
            "ensure_test_agentharborfs_daemon: socket {} did not appear within deadline",
            socket_path
        );
        let _ = fs2::FileExt::unlock(&lock_file);
        false
    }

    /// Returns the socket path for an AgentHarborFS daemon that exists *and* can
    /// handle privileged/delegated filesystem operations for the configured test
    /// filesystems.
    ///
    /// Snapshot tests must not set `AH_FS_SNAPSHOTS_DAEMON_SOCKET` globally:
    /// that leaks into unrelated AgentHarborFS sandbox tests.  Instead, callers use
    /// the returned socket with `DaemonClient::with_socket_path`.
    pub fn privileged_agentharborfs_daemon_socket_path() -> Option<String> {
        Self::privileged_agentharborfs_socket_candidates().into_iter().find(|path| {
            Self::agentharborfs_socket_responds(path)
                && Self::socket_path_looks_privileged(std::path::Path::new(path))
        })
    }

    /// Returns `true` if a privileged AgentHarborFS daemon is discoverable.
    pub fn privileged_agentharborfs_daemon_available() -> bool {
        Self::privileged_agentharborfs_daemon_socket_path().is_some()
    }

    /// Find a privileged daemon that explicitly authorizes the configured ZFS
    /// dataset, returning the exact socket that passed both checks.
    ///
    /// A responsive root-owned socket is not enough: daemon allowlists are
    /// dataset-specific, and multiple worktrees can expose different sockets.
    pub fn privileged_zfs_daemon_socket_path(dataset: &str) -> Option<String> {
        #[cfg(unix)]
        {
            first_authorized_daemon_socket(
                Self::privileged_agentharborfs_socket_candidates(),
                |path| {
                    Self::agentharborfs_socket_responds(path)
                        && Self::socket_path_looks_privileged(std::path::Path::new(path))
                },
                |path| {
                    DaemonClient::with_socket_path(path)
                        .validate_zfs_owned_protocol(dataset)
                        .is_ok()
                },
            )
        }

        #[cfg(not(unix))]
        {
            let _ = dataset;
            None
        }
    }

    /// Find a privileged daemon that explicitly authorizes the configured
    /// Btrfs test path, returning the exact socket that passed both checks.
    pub fn privileged_btrfs_daemon_socket_path(path: &Path) -> Option<String> {
        #[cfg(unix)]
        {
            let path = path.to_string_lossy();
            first_authorized_daemon_socket(
                Self::privileged_agentharborfs_socket_candidates(),
                |socket| {
                    Self::agentharborfs_socket_responds(socket)
                        && Self::socket_path_looks_privileged(std::path::Path::new(socket))
                },
                |socket| DaemonClient::with_socket_path(socket).qgroup_show_btrfs(&path).is_ok(),
            )
        }

        #[cfg(not(unix))]
        {
            let _ = path;
            None
        }
    }

    /// Return the exact preflighted daemon socket for a native snapshot
    /// provider, if detection found one.
    pub fn daemon_socket_for_provider(&self, provider: &str) -> Option<&str> {
        match provider {
            "zfs" => self.zfs_daemon_socket.as_deref(),
            "btrfs" => self.btrfs_daemon_socket.as_deref(),
            _ => None,
        }
    }

    fn socket_path_looks_privileged(socket_path: &std::path::Path) -> bool {
        if !socket_path.exists() {
            return false;
        }
        let socket_dir = match socket_path.parent() {
            Some(p) => p,
            None => return false,
        };
        let marker_exists = socket_dir.join(TEST_AUTOSPAWN_MARKER_NAME).exists();
        let socket_uid = owner_uid(socket_path);
        let process_uid = daemon_process_uid(socket_path);

        privileged_daemon_available_from_parts(true, marker_exists, socket_uid, process_uid)
    }

    /// Check if the Btrfs test mount exists.
    ///
    /// Checks standard locations based on test_config and environment variables.
    fn btrfs_test_mount() -> Option<PathBuf> {
        // Check environment variable override first
        if let Ok(path) = std::env::var("AH_BTRFS_TEST_PATH") {
            if std::path::Path::new(&path).exists() {
                return Some(PathBuf::from(path));
            }
        }

        test_config::get_btrfs_test_mount_point().ok()
    }

    /// Check if sandbox isolation is available on this platform.
    ///
    /// - Linux: checks user namespace support (CLONE_NEWUSER)
    /// - Windows: Job Objects are always available
    /// - Other platforms: returns false
    fn check_user_namespace_support() -> bool {
        #[cfg(target_os = "linux")]
        {
            // Check if unprivileged user namespaces are enabled
            if let Ok(content) =
                std::fs::read_to_string("/proc/sys/kernel/unprivileged_userns_clone")
            {
                if content.trim() == "0" {
                    debug!("Unprivileged user namespaces disabled via sysctl");
                    return false;
                }
            }

            // Also check user.max_user_namespaces - if set to 0, namespaces are disabled
            if let Ok(content) = std::fs::read_to_string("/proc/sys/user/max_user_namespaces") {
                if let Ok(max) = content.trim().parse::<u64>() {
                    if max == 0 {
                        debug!("User namespaces disabled (max_user_namespaces=0)");
                        return false;
                    }
                }
            }

            true
        }

        #[cfg(target_os = "windows")]
        {
            // Windows Job Objects are always available for process containment
            debug!("Windows: Job Object sandbox always available");
            true
        }

        #[cfg(not(any(target_os = "linux", target_os = "windows")))]
        {
            false
        }
    }

    /// Check if a binary is available in PATH.
    fn check_binary_available(binary_name: &str) -> bool {
        Command::new("which")
            .arg(binary_name)
            .reliable_output()
            .is_ok_and(|o| o.status.success())
    }

    /// Get the test filesystem root, or create a temporary one.
    ///
    /// If a configured test root exists, returns it. Otherwise, returns None.
    /// Callers should fall back to `tempfile::TempDir` when None is returned.
    pub fn test_root(&self) -> Option<&PathBuf> {
        self.test_root.as_ref()
    }

    /// Get available working copy modes based on detected capabilities.
    ///
    /// Returns a list of working copy modes that can be used in matrix testing.
    /// The list always includes `in_place` and `git_worktree` as they have no
    /// special requirements beyond standard tools.
    ///
    /// # Note on Snapshot Mode
    ///
    /// The "snapshot" working copy mode (using ZFS/Btrfs as a worktree-like provider)
    /// is NOT included because the ZFS worktree provider is not yet implemented.
    /// ZFS returns "ZFS worktree mode not implemented - use CowOverlay".
    ///
    /// When ZFS/Btrfs working copy providers are implemented, add:
    /// ```ignore
    /// if self.zfs_ready || self.btrfs_ready {
    ///     modes.push("snapshot");
    /// }
    /// ```
    pub fn available_working_copy_modes(&self) -> Vec<&'static str> {
        let mut modes = vec!["in_place", "git_worktree"];

        // Transport-specific overlay modes. Each uses explicit --fs-snapshots
        // selection so the agent fails hard if that transport is unavailable.
        if self.fskit_ready {
            modes.push("overlay_fskit");
        }
        if self.interpose_ready {
            modes.push("overlay_interpose");
        }

        // NOTE: "snapshot" mode is NOT included because the ZFS worktree provider
        // is not yet implemented. See ZfsProvider::get_working_copy() which returns
        // "ZFS worktree mode not implemented - use CowOverlay".

        modes
    }

    /// Check if a specific working copy mode is available.
    ///
    /// Working copy modes (--working-copy flag):
    /// - `in_place` / `in-place`: No isolation, direct repository access
    /// - `worktree` / `git_worktree`: Git worktree-based isolation
    /// - `cow_overlay` / `cow-overlay` / `overlay`: Copy-on-write overlay (ZFS/Btrfs/AgentHarborFS)
    /// - `auto`: Auto-select based on available providers
    ///
    /// Note: Accepts both snake_case (internal) and kebab-case (CLI) formats.
    pub fn is_mode_available(&self, mode: &str) -> bool {
        match mode {
            "in_place" | "in-place" => true,
            "worktree" | "git_worktree" => self.git_ready,
            // Transport-specific overlay modes
            "overlay_fskit" | "overlay-fskit" => self.fskit_ready,
            "overlay_interpose" | "overlay-interpose" => self.interpose_ready,
            // Generic `overlay` maps to the AgentHarborFS FUSE mount path in the REST
            // harness. A daemon socket alone is not sufficient: the source path
            // must live under a mount with `.agentharborfs/control` for preparation to
            // work. ZFS/Btrfs coverage uses the explicit `cow-overlay` mode.
            "overlay" => self.agentharborfs_overlay_cwd_ready,
            "cow_overlay" | "cow-overlay" => {
                self.fskit_ready
                    || self.interpose_ready
                    || self.agentharborfs_overlay_cwd_ready
                    || self.zfs_ready
                    || self.btrfs_ready
            }
            "auto" => true, // Auto mode always available
            _ => false,
        }
    }

    /// Select the most specific REST working-copy mode that provides CoW
    /// isolation on this host.
    ///
    /// The REST executor distinguishes the legacy AgentHarborFS `overlay` alias
    /// from the explicit native `cow-overlay` path. Prefer an available
    /// AgentHarborFS transport first, then fall back to ZFS/Btrfs rather than
    /// reporting overlay support as unavailable on a native-CoW host.
    pub fn preferred_rest_overlay_mode(&self) -> Option<&'static str> {
        if self.is_mode_available("overlay") {
            Some("overlay")
        } else if self.fskit_ready {
            Some("overlay_fskit")
        } else if self.interpose_ready {
            Some("overlay_interpose")
        } else if self.zfs_ready || self.btrfs_ready {
            Some("cow-overlay")
        } else {
            None
        }
    }

    /// Check if a specific fs-snapshots provider is available.
    ///
    /// Provider types (--fs-snapshots flag):
    /// - `zfs`: ZFS snapshots and clones
    /// - `btrfs`: Btrfs subvolume snapshots
    /// - `agentharborfs`: AgentHarborFS user-space filesystem
    /// - `git`: Git-based snapshots using worktrees
    /// - `disable`: No snapshotting
    /// - `auto`: Auto-detect best available provider
    pub fn is_provider_available(&self, provider: &str) -> bool {
        match provider {
            "zfs" => self.zfs_ready,
            "btrfs" => self.btrfs_ready,
            "agentharborfs" => self.agentharborfs_ready,
            "git" => self.git_ready,
            "disable" => true,
            "auto" => true,
            _ => false,
        }
    }

    /// Log the detected capabilities at info level.
    pub fn log_capabilities(&self) {
        info!("=== Test Filesystem Capabilities ===");
        for msg in &self.status_messages {
            info!("  {}", msg);
        }
        info!(
            "Available working copy modes: {:?}",
            self.available_working_copy_modes()
        );
        info!("Available agents: {:?}", self.available_agents());
    }

    /// Get available agent types for matrix testing.
    ///
    /// Returns all available agents including:
    /// - MockAgent (always included)
    /// - Real agents (OpenCode, Codex, ClaudeCode, Goose) when their binaries
    ///   and the LLM API Proxy are available
    ///
    /// # Environment Variable
    ///
    /// - `E2E_SKIP_REAL_AGENTS=1`: Skip real agents (MockAgent only)
    ///
    /// Real agents are automatically included when available. Use the environment
    /// variable to disable them in specific CI environments if needed.
    ///
    /// # Agent Requirements
    ///
    /// Real agents are included if:
    /// 1. Their binary is available in PATH
    /// 2. The LLM API Proxy is available (required for mocking LLM responses)
    pub fn available_agents(&self) -> Vec<AgentType> {
        let mut agents = vec![AgentType::MockAgent];

        // Check if real agents should be skipped via environment variable
        let skip_real_agents = std::env::var("E2E_SKIP_REAL_AGENTS")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false);

        if skip_real_agents {
            tracing::debug!("Real agents disabled via E2E_SKIP_REAL_AGENTS=1");
            return agents;
        }

        // Include real agents when their binaries and LLM proxy are available
        if self.llm_proxy_available {
            if self.opencode_available {
                agents.push(AgentType::OpenCode);
            }
            if self.codex_available {
                agents.push(AgentType::Codex);
            }
            if self.claude_code_available {
                agents.push(AgentType::ClaudeCode);
            }
            if self.goose_available {
                agents.push(AgentType::Goose);
            }
            if self.grok_available {
                agents.push(AgentType::Grok);
            }
            if self.antigravity_available {
                agents.push(AgentType::AntiGravity);
            }
        }

        agents
    }

    /// Get available real agents (excluding MockAgent).
    pub fn available_real_agents(&self) -> Vec<AgentType> {
        self.available_agents()
            .into_iter()
            .filter(|a| *a != AgentType::MockAgent)
            .collect()
    }

    /// Check if any real agents are available for testing.
    pub fn has_real_agents(&self) -> bool {
        self.llm_proxy_available
            && (self.opencode_available
                || self.codex_available
                || self.claude_code_available
                || self.goose_available
                || self.grok_available
                || self.antigravity_available)
    }

    /// Check if a specific agent type is available.
    pub fn is_agent_available(&self, agent: AgentType) -> bool {
        match agent {
            AgentType::MockAgent => true,
            AgentType::OpenCode => self.llm_proxy_available && self.opencode_available,
            AgentType::Codex => self.llm_proxy_available && self.codex_available,
            AgentType::ClaudeCode => self.llm_proxy_available && self.claude_code_available,
            AgentType::Goose => self.llm_proxy_available && self.goose_available,
            AgentType::Grok => self.llm_proxy_available && self.grok_available,
            // No cached probe field for Gemini; check the binary directly.
            AgentType::Gemini => self.llm_proxy_available && which::which("gemini").is_ok(),
            // No cached probe field for Qwen; check the binary directly.
            AgentType::Qwen => self.llm_proxy_available && which::which("qwen").is_ok(),
            // No cached probe field for Copilot; check the binary directly.
            AgentType::Copilot => self.llm_proxy_available && which::which("copilot").is_ok(),
            // No cached probe field for Amp; check the binary directly.
            AgentType::Amp => self.llm_proxy_available && which::which("amp").is_ok(),
            // No cached probe field for Cursor; check the binary directly.
            AgentType::Cursor => self.llm_proxy_available && which::which("cursor-agent").is_ok(),
            AgentType::AntiGravity => self.llm_proxy_available && self.antigravity_available,
            // No cached probe field for MiniMax Code; check the binary directly.
            AgentType::MinimaxCode => self.llm_proxy_available && which::which("mcode").is_ok(),
            // No cached probe field for ZCode; check the binary directly.
            AgentType::Zcode => self.llm_proxy_available && which::which("zcode").is_ok(),
        }
    }

    /// Create a summary string suitable for test output.
    pub fn summary(&self) -> String {
        let mut parts = Vec::new();

        if self.zfs_ready {
            parts.push("ZFS");
        }
        if self.btrfs_ready {
            parts.push("Btrfs");
        }
        if self.agentharborfs_ready {
            parts.push("AgentHarborFS");
        }
        if self.fskit_ready {
            parts.push("FSKit");
        }
        if self.interpose_ready {
            parts.push("Interpose");
        }
        if self.sandbox_ready {
            parts.push("Sandbox");
        }

        if parts.is_empty() {
            "No advanced capabilities available".to_string()
        } else {
            format!("Available: {}", parts.join(", "))
        }
    }
}

fn push_socket_candidate(socket_paths: &mut Vec<String>, path: impl Into<String>) {
    let path = path.into();
    if path.is_empty() || socket_paths.iter().any(|candidate| candidate == &path) {
        return;
    }
    socket_paths.push(path);
}

fn push_agentharborfsd_directory_socket_candidates(
    socket_paths: &mut Vec<String>,
    agentharborfsd_dir: std::path::PathBuf,
) {
    let entries = match std::fs::read_dir(agentharborfsd_dir) {
        Ok(entries) => entries,
        Err(_) => return,
    };
    for entry in entries.flatten() {
        let socket_path = entry.path().join("ah-fs-snapshots-daemon");
        if socket_path.exists() {
            push_socket_candidate(socket_paths, socket_path.to_string_lossy().into_owned());
        }
    }
}

// Callers in the production paths above are `#[cfg(unix)]` (daemon sockets are
// unix-domain), but the selection logic itself is platform-agnostic and its unit
// tests must keep running everywhere — hence `any(unix, test)` rather than `unix`.
#[cfg(any(unix, test))]
fn first_authorized_daemon_socket(
    candidates: impl IntoIterator<Item = String>,
    is_privileged: impl Fn(&str) -> bool,
    is_authorized: impl Fn(&str) -> bool,
) -> Option<String> {
    candidates.into_iter().find(|path| is_privileged(path) && is_authorized(path))
}

fn privileged_daemon_available_from_parts(
    socket_exists: bool,
    autospawn_marker_exists: bool,
    socket_owner_uid: Option<u32>,
    process_owner_uid: Option<u32>,
) -> bool {
    if !socket_exists {
        return false;
    }

    if socket_owner_uid == Some(0) || process_owner_uid == Some(0) {
        return true;
    }

    !autospawn_marker_exists && socket_owner_uid.is_none() && process_owner_uid.is_none()
}

fn owner_uid(path: &std::path::Path) -> Option<u32> {
    #[cfg(unix)]
    {
        path.metadata().ok().map(|metadata| metadata.uid())
    }

    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
}

fn daemon_process_uid(socket_path: &std::path::Path) -> Option<u32> {
    #[cfg(target_os = "linux")]
    {
        let pid_file = socket_path.with_extension("pid");
        let pid = std::fs::read_to_string(pid_file).ok()?.trim().parse::<u32>().ok()?;
        std::fs::metadata(format!("/proc/{pid}")).ok().map(|metadata| metadata.uid())
    }

    #[cfg(not(target_os = "linux"))]
    {
        let _ = socket_path;
        None
    }
}

impl Default for TestFilesystemCapabilities {
    fn default() -> Self {
        Self::detect()
    }
}

/// Predefined sandbox profiles for matrix testing.
///
/// These profiles represent common sandbox configurations that can be
/// combined with working copy modes in matrix tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SandboxProfile {
    /// No sandbox - agent runs without isolation.
    Disabled,

    /// Network-isolated sandbox - loopback only networking.
    NetworkIsolated,

    /// Full sandbox with network access via slirp4netns.
    WithNetwork,

    /// Sandbox allowing rootless containers.
    WithContainers,
}

impl SandboxProfile {
    /// Get all sandbox profiles for matrix testing.
    pub fn all() -> Vec<Self> {
        vec![
            Self::Disabled,
            Self::NetworkIsolated,
            Self::WithNetwork,
            Self::WithContainers,
        ]
    }

    /// Get the human-readable name of this profile.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::NetworkIsolated => "network_isolated",
            Self::WithNetwork => "with_network",
            Self::WithContainers => "with_containers",
        }
    }

    /// Convert to a SandboxConfig.
    pub fn to_config(&self) -> Option<ah_config_types::sandbox::SandboxConfig> {
        use ah_config_types::sandbox::stable_test_sandbox_config;

        match self {
            Self::Disabled => None,
            Self::NetworkIsolated => {
                let mut config = stable_test_sandbox_config();
                config.allow_network = Some(false);
                Some(config)
            }
            Self::WithNetwork => {
                let mut config = stable_test_sandbox_config();
                config.allow_network = Some(true);
                Some(config)
            }
            Self::WithContainers => {
                let mut config = stable_test_sandbox_config();
                config.containers = Some(true);
                Some(config)
            }
        }
    }
}

impl std::fmt::Display for SandboxProfile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.name())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Test that detection runs without panicking.
    #[test]
    fn test_capabilities_detection() {
        let caps = TestFilesystemCapabilities::detect();

        // Git should always be ready
        assert!(caps.git_ready, "Git should always be available");

        // Should have at least in_place and git_worktree modes
        let modes = caps.available_working_copy_modes();
        assert!(
            modes.contains(&"in_place"),
            "in_place should always be available"
        );
        assert!(
            modes.contains(&"git_worktree"),
            "git_worktree should always be available"
        );
    }

    /// Test mode availability checks.
    #[test]
    fn test_mode_availability() {
        let caps = TestFilesystemCapabilities::detect();

        assert!(
            caps.is_mode_available("in_place"),
            "in_place should always be available"
        );
        assert!(
            caps.is_mode_available("git_worktree"),
            "git_worktree should always be available"
        );

        // Unknown modes should not be available
        assert!(!caps.is_mode_available("unknown_mode"));
    }

    /// Test sandbox profile conversion.
    #[test]
    fn test_sandbox_profiles() {
        assert!(SandboxProfile::Disabled.to_config().is_none());
        assert!(SandboxProfile::NetworkIsolated.to_config().is_some());
        assert!(SandboxProfile::WithNetwork.to_config().is_some());
        assert!(SandboxProfile::WithContainers.to_config().is_some());
    }

    #[test]
    fn privileged_daemon_detection_rejects_unprivileged_autospawn_marker() {
        assert!(!privileged_daemon_available_from_parts(
            true,
            true,
            Some(1000),
            Some(1000),
        ));
    }

    #[test]
    fn privileged_daemon_detection_rejects_user_owned_daemon_without_marker() {
        assert!(!privileged_daemon_available_from_parts(
            true,
            false,
            Some(1000),
            Some(1000),
        ));
    }

    #[test]
    fn privileged_daemon_detection_accepts_root_socket_with_stale_marker() {
        assert!(privileged_daemon_available_from_parts(
            true,
            true,
            Some(0),
            Some(1000),
        ));
    }

    #[test]
    fn privileged_daemon_detection_accepts_root_process_with_stale_marker() {
        assert!(privileged_daemon_available_from_parts(
            true,
            true,
            Some(1000),
            Some(0),
        ));
    }

    #[test]
    fn zfs_daemon_selection_requires_dataset_authorization() -> anyhow::Result<()> {
        let log_dir = PathBuf::from("target")
            .join("test-logs")
            .join("acp-client-runs-scenario")
            .join("filesystem-detection");
        std::fs::create_dir_all(&log_dir)?;
        let log_path = log_dir.join(format!(
            "zfs-daemon-selection-requires-dataset-authorization-{}.log",
            uuid::Uuid::new_v4()
        ));

        let selected = first_authorized_daemon_socket(
            vec![
                "/run/denied.sock".to_string(),
                "/run/allowed.sock".to_string(),
            ],
            |_| true,
            |path| path.ends_with("allowed.sock") && !path.ends_with("denied.sock"),
        );
        std::fs::write(
            &log_path,
            format!("privileged candidates: denied, allowed\nselected: {selected:?}\n"),
        )?;

        assert_eq!(
            selected.as_deref(),
            Some("/run/allowed.sock"),
            "a privileged-looking but unauthorized socket must not satisfy ZFS readiness; log: {}",
            log_path.display()
        );

        Ok(())
    }

    #[test]
    fn zfs_daemon_selection_requires_privileged_process() -> anyhow::Result<()> {
        let log_dir = PathBuf::from("target")
            .join("test-logs")
            .join("acp-client-runs-scenario")
            .join("filesystem-detection");
        std::fs::create_dir_all(&log_dir)?;
        let log_path = log_dir.join(format!(
            "zfs-daemon-selection-requires-privileged-process-{}.log",
            uuid::Uuid::new_v4()
        ));

        let selected = first_authorized_daemon_socket(
            vec![
                "/run/user-daemon.sock".to_string(),
                "/run/root-daemon.sock".to_string(),
            ],
            |path| path == "/run/root-daemon.sock",
            |_| true,
        );
        std::fs::write(
            &log_path,
            format!("authorized candidates: user, root\nselected: {selected:?}\n"),
        )?;

        assert_eq!(
            selected.as_deref(),
            Some("/run/root-daemon.sock"),
            "an authorized but unprivileged daemon must not satisfy ZFS readiness; log: {}",
            log_path.display()
        );

        Ok(())
    }

    #[test]
    fn zfs_daemon_selection_rejects_stale_root_daemon() -> anyhow::Result<()> {
        let log_dir = PathBuf::from("target")
            .join("test-logs")
            .join("acp-client-runs-scenario")
            .join("filesystem-detection");
        std::fs::create_dir_all(&log_dir)?;
        let log_path = log_dir.join(format!(
            "zfs-daemon-selection-rejects-stale-root-daemon-{}.log",
            uuid::Uuid::new_v4()
        ));

        let selected = first_authorized_daemon_socket(
            vec![
                "/run/stale-root.sock".to_string(),
                "/run/current-delegated.sock".to_string(),
            ],
            |_| true,
            |path| path.ends_with("current-delegated.sock"),
        );
        std::fs::write(
            &log_path,
            format!("candidates: stale-root, current-delegated\nselected: {selected:?}\n"),
        )?;

        assert_eq!(
            selected.as_deref(),
            Some("/run/current-delegated.sock"),
            "ZFS selection must require the current owned protocol instead of preferring a stale root daemon; log: {}",
            log_path.display()
        );

        Ok(())
    }

    /// Test transport-specific overlay detection (FSKit and Interpose).
    #[test]
    #[allow(clippy::disallowed_methods)] // Test diagnostics use eprintln per convention
    fn test_overlay_transport_detection() {
        let caps = TestFilesystemCapabilities::detect();
        let modes = caps.available_working_copy_modes();
        eprintln!("=== Overlay Transport Detection ===");
        eprintln!("fskit_ready: {}", caps.fskit_ready);
        eprintln!("interpose_ready: {}", caps.interpose_ready);
        eprintln!("agentharborfs_ready: {}", caps.agentharborfs_ready);
        eprintln!("agentharborfs_mount: {:?}", caps.agentharborfs_mount);
        eprintln!(
            "agentharborfs_overlay_cwd_ready: {}",
            caps.agentharborfs_overlay_cwd_ready
        );
        eprintln!("summary: {}", caps.summary());
        eprintln!("available modes: {:?}", modes);
        for msg in &caps.status_messages {
            eprintln!("  status: {}", msg);
        }

        // Transport-specific modes
        if caps.fskit_ready {
            assert!(
                caps.is_mode_available("overlay_fskit"),
                "overlay_fskit should be available when FSKit is ready"
            );
            assert!(
                modes.contains(&"overlay_fskit"),
                "overlay_fskit should be in available_working_copy_modes()"
            );
        }
        if caps.interpose_ready {
            assert!(
                caps.is_mode_available("overlay_interpose"),
                "overlay_interpose should be available when interpose is ready"
            );
            assert!(
                modes.contains(&"overlay_interpose"),
                "overlay_interpose should be in available_working_copy_modes()"
            );
        }

        // Generic overlay should work only when AgentHarborFS FUSE branch directories
        // can be used as process working directories.
        if caps.agentharborfs_overlay_cwd_ready {
            assert!(
                caps.is_mode_available("overlay"),
                "generic overlay should be available when AgentHarborFS branch cwd launch is ready"
            );
        } else {
            assert!(
                !caps.is_mode_available("overlay"),
                "generic overlay must not be available without AgentHarborFS branch cwd launch"
            );
        }
    }

    #[test]
    fn generic_overlay_requires_agentharborfs_mount_not_socket_or_native_snapshots() {
        let caps = TestFilesystemCapabilities {
            zfs_ready: true,
            btrfs_ready: true,
            zfs_daemon_socket: None,
            btrfs_daemon_socket: None,
            git_ready: true,
            agentharborfs_ready: true,
            fskit_ready: false,
            interpose_ready: false,
            agentharborfs_mount: None,
            agentharborfs_overlay_cwd_ready: false,
            sandbox_ready: true,
            test_root: None,
            opencode_available: false,
            codex_available: false,
            claude_code_available: false,
            goose_available: false,
            grok_available: false,
            antigravity_available: false,
            llm_proxy_available: false,
            status_messages: Vec::new(),
        };

        assert!(
            !caps.is_mode_available("overlay"),
            "generic overlay needs an AgentHarborFS mount, not just a daemon socket"
        );
        assert!(
            caps.is_mode_available("cow-overlay"),
            "native snapshot providers still make cow-overlay available"
        );
        assert_eq!(
            caps.preferred_rest_overlay_mode(),
            Some("cow-overlay"),
            "REST overlay tests should use a ready native CoW provider when AgentHarborFS is unavailable"
        );
        assert_eq!(
            caps.available_working_copy_modes(),
            vec!["in_place", "git_worktree"]
        );
    }

    #[test]
    fn generic_overlay_requires_agentharborfs_branch_cwd_launch_not_just_mount() {
        let mount = tempfile::tempdir().expect("temp mount placeholder");
        let caps = TestFilesystemCapabilities {
            zfs_ready: false,
            btrfs_ready: false,
            zfs_daemon_socket: None,
            btrfs_daemon_socket: None,
            git_ready: true,
            agentharborfs_ready: true,
            fskit_ready: false,
            interpose_ready: false,
            agentharborfs_mount: Some(mount.path().to_path_buf()),
            agentharborfs_overlay_cwd_ready: false,
            sandbox_ready: true,
            test_root: None,
            opencode_available: false,
            codex_available: false,
            claude_code_available: false,
            goose_available: false,
            grok_available: false,
            antigravity_available: false,
            llm_proxy_available: false,
            status_messages: Vec::new(),
        };

        assert!(
            !caps.is_mode_available("overlay"),
            "generic overlay needs a branch cwd launch probe, not just a mount"
        );
        assert!(
            !caps.is_mode_available("cow-overlay"),
            "AgentHarborFS must not make cow-overlay available when branch cwd launch fails"
        );
    }

    #[test]
    fn generic_overlay_available_when_agentharborfs_branch_cwd_launch_is_ready() {
        let mount = tempfile::tempdir().expect("temp mount placeholder");
        let caps = TestFilesystemCapabilities {
            zfs_ready: false,
            btrfs_ready: false,
            zfs_daemon_socket: None,
            btrfs_daemon_socket: None,
            git_ready: true,
            agentharborfs_ready: true,
            fskit_ready: false,
            interpose_ready: false,
            agentharborfs_mount: Some(mount.path().to_path_buf()),
            agentharborfs_overlay_cwd_ready: true,
            sandbox_ready: true,
            test_root: None,
            opencode_available: false,
            codex_available: false,
            claude_code_available: false,
            goose_available: false,
            grok_available: false,
            antigravity_available: false,
            llm_proxy_available: false,
            status_messages: Vec::new(),
        };

        assert!(
            caps.is_mode_available("overlay"),
            "generic overlay should be available once branch cwd launch is ready"
        );
        assert!(
            caps.is_mode_available("cow-overlay"),
            "AgentHarborFS should make cow-overlay available once branch cwd launch is ready"
        );
        assert_eq!(
            caps.preferred_rest_overlay_mode(),
            Some("overlay"),
            "the AgentHarborFS REST alias should take precedence when its branch cwd is usable"
        );
    }

    /// Test summary generation.
    #[test]
    fn test_summary() {
        let caps = TestFilesystemCapabilities::detect();
        let summary = caps.summary();

        // Summary should be non-empty
        assert!(!summary.is_empty());
    }
}
