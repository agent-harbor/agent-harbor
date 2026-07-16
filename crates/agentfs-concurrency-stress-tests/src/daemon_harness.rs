// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Daemon lifecycle management for stress tests.
//!
//! This module provides automatic daemon/FUSE host launching and cleanup for
//! stress tests, similar to how the e2e tests work. Tests can either:
//! - Use an existing daemon (via environment variables)
//! - Auto-launch a temporary daemon (default)
//!
//! The harness handles:
//! - Starting the daemon/FUSE host process
//! - Waiting for the socket to be ready
//! - Providing socket path and working directory
//! - Automatic cleanup on drop

use anyhow::{Result, anyhow};
// `Context` is only used by the macOS Interpose / Linux FUSE launch paths.
#[cfg(any(target_os = "macos", target_os = "linux"))]
use anyhow::Context;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tempfile::TempDir;
use tracing::{debug, info, warn};

/// Configuration for the daemon harness.
#[derive(Debug, Clone)]
pub struct DaemonHarnessConfig {
    /// Mode to use (Interpose or Fuse)
    pub mode: DaemonMode,

    /// Optional socket path to use (if not provided, creates temp socket)
    pub socket_path: Option<PathBuf>,

    /// Optional working directory (if not provided, creates temp dir)
    pub working_dir: Option<PathBuf>,
}

impl Default for DaemonHarnessConfig {
    fn default() -> Self {
        Self {
            mode: DaemonMode::Auto,
            socket_path: None,
            working_dir: None,
        }
    }
}

/// Daemon operation mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DaemonMode {
    /// Auto-detect: Use Interpose on macOS, Fuse on Linux
    Auto,
    /// Force Interpose mode (macOS only)
    Interpose,
    /// Force Fuse mode (requires FUSE installed)
    Fuse,
}

/// Result of daemon setup.
#[derive(Debug, Clone)]
pub struct DaemonSetupResult {
    /// Path to the daemon socket
    pub socket_path: PathBuf,

    /// Working directory for tests
    pub working_dir: PathBuf,

    /// Resolved daemon mode (Auto is resolved to Interpose or Fuse)
    pub mode: DaemonMode,
}

impl DaemonSetupResult {
    /// Get the branch path for a given branch ID.
    ///
    /// For FUSE mode: Returns /mount/branches/<id> where branch_id is the raw string ID
    /// For Interpose mode: Returns the working_dir (path-based branching not used)
    pub fn get_branch_path(&self, branch_id: &str) -> PathBuf {
        match self.mode {
            DaemonMode::Fuse => {
                // FUSE mode: construct path as /mount/branches/<id>
                self.working_dir.join("branches").join(branch_id)
            }
            DaemonMode::Interpose | DaemonMode::Auto => {
                // Interpose mode: return working directory (branch_bind handles routing)
                self.working_dir.clone()
            }
        }
    }
}

/// Manages the lifecycle of an AgentFS daemon or FUSE host for testing.
///
/// This harness provides automatic daemon management similar to the e2e tests.
/// It can either connect to an existing daemon (via environment variables) or
/// spawn a new daemon process.
///
/// # Usage
///
/// ```ignore
/// let harness = DaemonHarness::new(DaemonHarnessConfig::default())?;
/// let setup = harness.start()?;
///
/// // Use setup.socket_path and setup.working_dir for tests
///
/// // Cleanup happens automatically on drop
/// ```
pub struct DaemonHarness {
    inner: Arc<Mutex<DaemonHarnessInner>>,
}

struct DaemonHarnessInner {
    /// Configuration
    config: DaemonHarnessConfig,

    /// Setup result (if started)
    setup: Option<DaemonSetupResult>,

    /// Temporary directory (kept alive for cleanup)
    _temp_dir: Option<TempDir>,

    /// Whether we spawned the daemon (vs using existing)
    owns_daemon: bool,

    /// Mode-specific state
    mode_state: Option<ModeState>,
}

/// Mode-specific daemon state.
#[allow(dead_code)]
enum ModeState {
    /// Interpose mode state (macOS)
    /// Stores the provider to keep the daemon alive
    #[cfg(target_os = "macos")]
    Interpose(ah_fs_snapshots::AgentFsProvider),

    /// Standalone agentfs-daemon spawned for the test.  Keeps the child
    /// process alive — killed in `Drop`.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    Standalone {
        child: std::sync::Mutex<Option<std::process::Child>>,
    },
}

impl DaemonHarness {
    /// Create a new daemon harness.
    pub fn new(config: DaemonHarnessConfig) -> Result<Self> {
        Ok(Self {
            inner: Arc::new(Mutex::new(DaemonHarnessInner {
                config,
                setup: None,
                _temp_dir: None,
                owns_daemon: false,
                mode_state: None,
            })),
        })
    }

    /// Start the daemon (or connect to existing).
    ///
    /// This method:
    /// 1. Checks for existing daemon via environment variables
    /// 2. If not found, spawns a new daemon
    /// 3. Waits for socket to be ready
    /// 4. Returns socket path and working directory
    pub fn start(&self) -> Result<DaemonSetupResult> {
        let mut inner = self.inner.lock().unwrap();

        // Check if already started
        if inner.setup.is_some() {
            return Err(anyhow!("Daemon harness already started"));
        }

        // Check for existing daemon via environment variables
        if let Some(setup) = Self::try_connect_existing(&inner.config)? {
            info!(
                socket = %setup.socket_path.display(),
                working_dir = %setup.working_dir.display(),
                "Connected to existing daemon"
            );
            inner.setup = Some(setup.clone());
            inner.owns_daemon = false;
            return Ok(setup);
        }

        // No existing daemon - need to launch one
        let mode = Self::resolve_mode(&inner.config.mode)?;
        info!(mode = ?mode, "Launching daemon for stress tests");

        match mode {
            #[cfg(target_os = "macos")]
            DaemonMode::Interpose => {
                let setup = Self::launch_interpose_daemon(&mut inner)?;
                inner.owns_daemon = true;
                Ok(setup)
            }
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            DaemonMode::Fuse => {
                let setup = Self::launch_fuse_daemon(&mut inner)?;
                inner.owns_daemon = true;
                Ok(setup)
            }
            _ => Err(anyhow!("Daemon mode not supported on this platform")),
        }
    }

    /// Try to connect to an existing daemon via environment variables.
    ///
    /// Checks for:
    /// - AGENTFS_SOCKET_PATH or AGENTFS_INTERPOSE_SOCKET
    /// - AGENTFS_REPO_ROOT or AGENTFS_INTERPOSE_REPO_ROOT
    fn try_connect_existing(config: &DaemonHarnessConfig) -> Result<Option<DaemonSetupResult>> {
        // Check for socket path
        let socket_path = config
            .socket_path
            .clone()
            .or_else(|| std::env::var("AGENTFS_SOCKET_PATH").ok().map(PathBuf::from))
            .or_else(|| std::env::var("AGENTFS_INTERPOSE_SOCKET").ok().map(PathBuf::from));

        // Check for working directory
        let working_dir = config
            .working_dir
            .clone()
            .or_else(|| std::env::var("AGENTFS_REPO_ROOT").ok().map(PathBuf::from))
            .or_else(|| std::env::var("AGENTFS_INTERPOSE_REPO_ROOT").ok().map(PathBuf::from));

        match (socket_path, working_dir) {
            (Some(socket), Some(dir)) if socket.exists() && dir.exists() => {
                debug!(
                    socket = %socket.display(),
                    dir = %dir.display(),
                    "Found existing daemon via environment"
                );
                // For existing daemon, use the configured mode
                let resolved_mode = Self::resolve_mode(&config.mode)?;
                Ok(Some(DaemonSetupResult {
                    socket_path: socket,
                    working_dir: dir,
                    mode: resolved_mode,
                }))
            }
            _ => Ok(None),
        }
    }

    /// Resolve the daemon mode to use.
    fn resolve_mode(mode: &DaemonMode) -> Result<DaemonMode> {
        match mode {
            DaemonMode::Auto => {
                #[cfg(target_os = "macos")]
                {
                    Ok(DaemonMode::Interpose)
                }
                #[cfg(target_os = "linux")]
                {
                    Ok(DaemonMode::Fuse)
                }
                #[cfg(not(any(target_os = "macos", target_os = "linux")))]
                {
                    // The stress-test daemon harness currently launches
                    // either an Interpose (macOS DYLD_INSERT_LIBRARIES) or
                    // FUSE (Linux) daemon. Neither backend exists on
                    // Windows — AgentFS on Windows is served via WinFsp,
                    // which is not yet wired into this harness. See
                    // crates/agentfs/src/modes/winfsp.rs for the existing
                    // Windows transport.
                    Err(anyhow!(
                        "AgentFS concurrency stress-test daemon harness is FUSE/Interpose only; \
                         WinFsp-backed harness not yet implemented"
                    ))
                }
            }
            other => Ok(*other),
        }
    }

    /// Launch an Interpose mode daemon (macOS only).
    #[cfg(target_os = "macos")]
    fn launch_interpose_daemon(inner: &mut DaemonHarnessInner) -> Result<DaemonSetupResult> {
        use ah_fs_snapshots::{AgentFsMode, AgentFsProvider, FsSnapshotProvider};
        use ah_fs_snapshots_traits::WorkingCopyMode;

        // Create temp directory for test repo if not provided
        let working_dir = if let Some(dir) = &inner.config.working_dir {
            dir.clone()
        } else {
            let temp_dir = tempfile::Builder::new()
                .prefix("agentfs-stress-test-")
                .tempdir()
                .context("failed to create temp directory")?;

            let working_dir = temp_dir.path().join("repo");
            std::fs::create_dir_all(&working_dir)?;

            let working_dir_clone = working_dir.clone();
            inner._temp_dir = Some(temp_dir);
            working_dir_clone
        };

        info!(
            working_dir = %working_dir.display(),
            "Launching Interpose daemon"
        );

        // Enable the experimental AgentFS provider

        // Create AgentFS provider and prepare workspace
        // This will automatically launch the daemon via ah-fs-snapshots-daemon
        let provider = AgentFsProvider::with_mode(AgentFsMode::Interpose);

        let _workspace = provider
            .prepare_writable_workspace(&working_dir, WorkingCopyMode::Isolated)
            .context("failed to prepare AgentFS workspace")?;

        // Get socket path from environment (set by prepare_writable_workspace)
        let socket_path = std::env::var("AGENTFS_INTERPOSE_SOCKET")
            .map(PathBuf::from)
            .context("AGENTFS_INTERPOSE_SOCKET not set after workspace preparation")?;

        debug!(
            socket = %socket_path.display(),
            working_dir = %working_dir.display(),
            "Interpose daemon started"
        );

        let setup = DaemonSetupResult {
            socket_path,
            working_dir,
            mode: DaemonMode::Interpose,
        };

        inner.setup = Some(setup.clone());
        inner.mode_state = Some(ModeState::Interpose(provider));

        Ok(setup)
    }

    /// Launch a standalone `agentfs-daemon` process listening on its own
    /// Unix socket.  `DaemonMode::Fuse` is a misnomer here for historical
    /// reasons — the stress harness doesn't need an actual FUSE mount.
    /// It needs the daemon's control protocol (which `AgentFsClient`
    /// speaks), and an `InMemory` backstore is sufficient for the
    /// concurrency tests.  The earlier implementation tried to reuse
    /// the daemon-managed FUSE mount and the `.agentfs/control` file
    /// inside it, but that file is a virtual file exposed via FUSE
    /// ioctls — `AgentFsClient` connects via `UnixStream`, which only
    /// works against a real Unix domain socket.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn launch_fuse_daemon(inner: &mut DaemonHarnessInner) -> Result<DaemonSetupResult> {
        use std::process::Command;

        // Locate the agentfs-daemon binary in target/<profile>/.
        let daemon_path = find_agentfs_daemon_binary()
            .ok_or_else(|| anyhow!("agentfs-daemon binary not found in workspace target/"))?;

        // Use the provided socket path or create one under a tempdir.
        let temp_dir = if inner.config.socket_path.is_none() {
            Some(
                tempfile::Builder::new()
                    .prefix("agentfs-stress-")
                    .tempdir()
                    .context("create tempdir for daemon socket")?,
            )
        } else {
            None
        };
        let socket_path = inner.config.socket_path.clone().unwrap_or_else(|| {
            temp_dir.as_ref().expect("tempdir created above").path().join("agentfs.sock")
        });

        // Use the provided working_dir or a child of the tempdir.
        let working_dir = inner.config.working_dir.clone().unwrap_or_else(|| {
            let dir = temp_dir.as_ref().expect("tempdir created above").path().join("repo");
            let _ = std::fs::create_dir_all(&dir);
            dir
        });
        inner._temp_dir = temp_dir;

        info!(
            daemon = %daemon_path.display(),
            socket = %socket_path.display(),
            working_dir = %working_dir.display(),
            "Spawning standalone agentfs-daemon (InMemory backstore)"
        );

        let mut cmd = Command::new(&daemon_path);
        cmd.arg("--backstore-mode").arg("InMemory").arg(&socket_path);

        let child = cmd
            .spawn()
            .with_context(|| format!("failed to spawn {}", daemon_path.display()))?;

        // Wait for the socket to appear (daemon ready).  Bounded poll
        // — the daemon listens almost immediately, so a few seconds is
        // generous.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            if socket_path.exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        if !socket_path.exists() {
            return Err(anyhow!(
                "agentfs-daemon socket did not appear at {} within 10s",
                socket_path.display()
            ));
        }

        debug!(
            socket = %socket_path.display(),
            working_dir = %working_dir.display(),
            pid = child.id(),
            "agentfs-daemon ready"
        );

        let setup = DaemonSetupResult {
            socket_path,
            working_dir,
            mode: DaemonMode::Fuse,
        };

        inner.setup = Some(setup.clone());
        inner.mode_state = Some(ModeState::Standalone {
            child: std::sync::Mutex::new(Some(child)),
        });

        Ok(setup)
    }

    /// Get the setup result (if started).
    pub fn setup(&self) -> Option<DaemonSetupResult> {
        self.inner.lock().unwrap().setup.clone()
    }

    /// Stop the daemon (if we own it).
    ///
    /// This is called automatically on drop, but can be called explicitly.
    pub fn stop(&self) -> Result<()> {
        let mut inner = self.inner.lock().unwrap();

        if !inner.owns_daemon {
            debug!("Not stopping daemon (using existing)");
            return Ok(());
        }

        if inner.mode_state.is_none() {
            debug!("No daemon state to clean up");
            return Ok(());
        }

        info!("Stopping managed daemon");

        // For standalone-spawned daemons, explicitly kill the child
        // process and reap it.  `Child::drop` only closes its fds; the
        // OS would otherwise leave the daemon running until the
        // tempdir cleanup races with it.
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        if let Some(ModeState::Standalone { child }) = inner.mode_state.as_ref() {
            if let Ok(mut guard) = child.lock() {
                if let Some(mut child) = guard.take() {
                    let _ = child.kill();
                    let _ = child.wait();
                }
            }
        }

        // Drop the mode state to trigger cleanup
        inner.mode_state = None;
        inner.setup = None;

        Ok(())
    }
}

/// Locate the `agentfs-daemon` binary built into the workspace's target
/// directory.  Checks the same `target/<profile>/` layout the harness
/// already uses for the FUSE host, preferring `release` over `debug`
/// (matches the build the stress tests typically run against).
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn find_agentfs_daemon_binary() -> Option<PathBuf> {
    let workspace_target =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("..").join("target");
    for profile in &["release", "debug"] {
        let candidate = workspace_target.join(profile).join("agentfs-daemon");
        if candidate.exists() {
            return Some(candidate);
        }
    }
    None
}

impl Drop for DaemonHarness {
    fn drop(&mut self) {
        if let Err(e) = self.stop() {
            warn!(error = %e, "Failed to stop daemon during drop");
        }
    }
}

/// Check if daemon binaries are available.
///
/// Returns `None` if binaries are available, or `Some(reason)` if not.
pub fn check_daemon_binaries_available() -> Option<String> {
    // Check for agentfs-daemon binary (Interpose mode)
    #[cfg(target_os = "macos")]
    {
        if agentfs::modes::find_daemon_path().is_err() {
            return Some(
                "agentfs-daemon not found. Build with: cargo build -p agentfs-daemon".to_string(),
            );
        }
    }

    // Check for agentfs-fuse-host binary (FUSE mode)
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        if agentfs::modes::find_fuse_host_path().is_err() {
            return Some(
                "agentfs-fuse-host not found. Build with: cargo build -p agentfs-fuse-host"
                    .to_string(),
            );
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verifies that DaemonHarness can be created with default configuration.
    #[test]
    fn test_daemon_harness_creation() {
        let config = DaemonHarnessConfig::default();
        let harness = DaemonHarness::new(config);
        assert!(harness.is_ok());
    }

    /// Verifies that Auto mode resolves correctly per platform (FUSE vs Interpose).
    #[test]
    fn test_resolve_mode() {
        #[cfg(target_os = "macos")]
        {
            let mode = DaemonHarness::resolve_mode(&DaemonMode::Auto).unwrap();
            assert_eq!(mode, DaemonMode::Interpose);
        }

        #[cfg(target_os = "linux")]
        {
            let mode = DaemonHarness::resolve_mode(&DaemonMode::Auto).unwrap();
            assert_eq!(mode, DaemonMode::Fuse);
        }
    }

    /// Verifies that try_connect_existing returns None without env vars set.
    #[test]
    fn test_try_connect_existing_none() {
        // With no environment variables set, should return None
        let config = DaemonHarnessConfig::default();
        let result = DaemonHarness::try_connect_existing(&config).unwrap();
        assert!(result.is_none());
    }
}
