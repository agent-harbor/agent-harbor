// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Workspace identification and path utilities.
//!
//! This module provides centralized logic for:
//! - Detecting the current git worktree root
//! - Generating workspace identifiers for path isolation
//! - Determining daemon socket and mount paths
//!
//! # Dev Mode vs Production
//!
//! In **production**, a single daemon instance handles all workspaces on the machine,
//! using well-known system paths. On Linux that is the machine-wide
//! `/run/agentharborfsd/ah-fs-snapshots-daemon` of an installed system service,
//! falling back to the per-user `/run/user/{uid}/agentharborfsd/ah-fs-snapshots-daemon`
//! of a daemon the user started when no service is installed.
//!
//! In **dev mode** (enabled via `AH_DEV_MODE=1` environment variable), a `dev`
//! build isolates paths per git worktree and uses the per-user daemon socket;
//! a `release` build ignores it ([`dev_mode_applies`]). This is
//! necessary because different worktrees may contain incompatible modifications
//! to the daemon, and we want to avoid cross-contamination between test runs.
//! The worktree identifier uses the format: `{dirname}-{hash}` (e.g.,
//! `release-management-583df8bb`).
//!
//! # Environment Variables
//!
//! - `AH_DEV_MODE`: Set to `1` to enable worktree isolation in a `dev` build.
//!   It selects the checkout's test snapshots daemon, so only the test entry
//!   points set it (the test runner, the nextest guard, `cargo test` through
//!   `dev-bin/cargo`); the dev shell does not, and an `ah` started there
//!   outside a test reaches the production daemon
//!   (`specs/FS-Snapshots/FS-Snapshots-Overview.md` § "Development Mode")
//! - `AH_FS_SNAPSHOTS_DAEMON_SOCKET`: Override the daemon socket path directly
//! - `AGENTHARBORFS_FUSE_MOUNT_POINT`: Override the FUSE mount point directly
//! - `AH_HOME`: Override the base directory for local state/databases

use ah_process_output::ReliableOutput;
use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use sha2::{Digest, Sha256};

/// Check if development mode is enabled.
///
/// Dev mode enables worktree isolation for paths, allowing multiple daemon
/// instances to run concurrently in different git worktrees.
///
/// Returns `true` if `AH_DEV_MODE` environment variable is set to `1`.
///
/// This is the raw variable, whatever the build channel. Path resolution
/// asks [`dev_mode_applies`] instead, which a `release` build answers `false`.
/// The one reader of the raw value is the `ah-fs-snapshots-daemon`
/// `--unrestricted` default, a separate meaning that stays in both channels
/// but never applies on a system-wide socket
/// ([`is_system_wide_snapshots_socket`]).
pub fn is_dev_mode() -> bool {
    std::env::var("AH_DEV_MODE")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false)
}

/// Whether dev mode governs this build's paths: the worktree suffix and the
/// per-user `ah-fs-snapshots-daemon` socket ([`dev_mode_for`] with
/// [`crate::BUILD_CHANNEL`]).
pub fn dev_mode_applies() -> bool {
    dev_mode_for(crate::BUILD_CHANNEL, is_dev_mode())
}

/// The decision behind [`dev_mode_applies`], with the build channel and
/// `AH_DEV_MODE` passed in so both channels can be tested.
///
/// A `release` build resolves every path as if `AH_DEV_MODE` were unset: an
/// installed `ah`, or a daemon it starts, run from a dev shell still uses the
/// machine's own services
/// ([Local-State-Channels.md § Build channels](../../../specs/Local-State-Channels.md#build-channels)).
pub fn dev_mode_for(channel: crate::BuildChannel, dev_mode: bool) -> bool {
    channel == crate::BuildChannel::Dev && dev_mode
}

/// Detect the current git worktree root, if any.
///
/// Returns the absolute path to the git worktree root directory,
/// or `None` if not in a git repository.
///
/// # Why this is memoized
///
/// The answer costs a `git rev-parse --show-toplevel` — a process spawn and
/// roughly 15 ms. In dev mode it is on the path of *every* state path Agent
/// Harbor resolves ([`ah_state_base_dir`] appends the worktree suffix), which
/// includes the crash-recovery sweep at the start of every `ah` invocation,
/// so an uncached call shows up as startup latency in a tool a user runs
/// hundreds of times a day.
///
/// The result is cached per working directory, because that is the only
/// input `git rev-parse` has: two directories can be in different worktrees,
/// but one directory's worktree root does not change inside a process's
/// lifetime in any way Agent Harbor supports (a `git init` under a path a
/// long-lived process has already resolved would need that process restarted
/// anyway). The cache is per process and is never persisted.
///
/// # A working directory that is gone
///
/// When the working directory has been removed under the process,
/// `current_dir()` fails and `git rev-parse` cannot answer either. The answer
/// is then the last one this process got, for the directory it was in: the
/// process has not moved, its directory was deleted. Answering "no worktree"
/// instead moved every path resolved afterwards out of the worktree
/// namespace and into the user's primary root, in the middle of a
/// process's life: a dev-mode daemon started in a test's fixture repository
/// opened its database in the repository's namespace, the test removed the
/// repository, and the daemon then indexed the user's own primary
/// `recordings/` into that database
/// (`issues/2026-11-20-a-test-daemon-in-a-dev-namespace-of-the-users-home-uses-the-users-config-and-sync-servers.org`).
/// A process that never resolved a directory before its own was removed
/// still asks git, as before.
///
/// # A settled root
///
/// Once [`settle_workspace_root`] has run, the answer is the settled one,
/// whatever the working directory has become, and no process is started.
pub fn detect_workspace_root() -> Option<PathBuf> {
    if let Some(settled) = SETTLED_WORKTREE_ROOT.get() {
        return settled.clone();
    }
    memoized_workspace_root()
}

/// Settle this process's worktree root for the rest of its life, and return
/// it.
///
/// Where dev mode governs this build's paths ([`dev_mode_applies`]), the root
/// is resolved now, as [`detect_workspace_root`] would resolve it (at most one
/// `git rev-parse`). Elsewhere no path names a worktree namespace
/// ([`worktree_suffix_for`] never asks), so nothing is resolved and the
/// settled answer is `None`. Every later [`detect_workspace_root`] in the
/// process answers with the settled root and starts no process; the first
/// call decides, and later calls return its answer.
///
/// A server calls this before it accepts its first client, so that its paths
/// derive from one root for its whole life and serving a request never starts
/// a process to find that root (SEC-720).
pub fn settle_workspace_root() -> Option<PathBuf> {
    SETTLED_WORKTREE_ROOT
        .get_or_init(|| {
            if dev_mode_applies() {
                memoized_workspace_root()
            } else {
                None
            }
        })
        .clone()
}

/// [`detect_workspace_root`] before a root is settled: the per-directory
/// memo, then git.
fn memoized_workspace_root() -> Option<PathBuf> {
    let last = LAST_WORKTREE_ROOT.get_or_init(|| Mutex::new(None));
    // Without a working directory there is no cache key: the directory was
    // removed (or is unreadable), so the last answer stands (see
    // `detect_workspace_root`).
    let Some(cwd) = std::env::current_dir().ok() else {
        if let Some(previous) = last.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone()
        {
            return previous;
        }
        return git_toplevel();
    };
    let cache = WORKTREE_ROOTS.get_or_init(|| Mutex::new(HashMap::new()));
    // A poisoned lock means another thread panicked mid-insert; the map is
    // still a valid memo, so it is recovered rather than giving up the cache.
    let cached = cache.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).get(&cwd).cloned();
    let root = match cached {
        Some(cached) => cached,
        None => {
            let root = git_toplevel();
            cache
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .insert(cwd, root.clone());
            root
        }
    };
    *last.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(root.clone());
    root
}

/// The memo [`detect_workspace_root`] keeps, keyed by the working directory
/// the answer was read for.
static WORKTREE_ROOTS: OnceLock<Mutex<HashMap<PathBuf, Option<PathBuf>>>> = OnceLock::new();

/// The answer [`detect_workspace_root`] last gave for a working directory it
/// could name: the answer once that directory is gone. `None` until the
/// first answer.
static LAST_WORKTREE_ROOT: OnceLock<Mutex<Option<Option<PathBuf>>>> = OnceLock::new();

/// The root [`settle_workspace_root`] fixed for the rest of the process.
/// Unset until it runs; once set, [`detect_workspace_root`] answers with it.
static SETTLED_WORKTREE_ROOT: OnceLock<Option<PathBuf>> = OnceLock::new();

/// Ask git for the current worktree root. The uncached half of
/// [`detect_workspace_root`].
fn git_toplevel() -> Option<PathBuf> {
    std::process::Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .reliable_output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| String::from_utf8(output.stdout).ok().map(|s| PathBuf::from(s.trim())))
}

/// Generate a short hash from a path for use in directory names.
///
/// Uses Rust's `DefaultHasher` to create a compact, filesystem-safe identifier.
/// The hash is truncated to 8 hex characters.
pub fn path_hash(path: &Path) -> String {
    let mut hasher = DefaultHasher::new();
    path.hash(&mut hasher);
    let hash = hasher.finish();
    // Use first 8 hex chars for a reasonably unique but compact identifier
    format!("{:08x}", hash as u32)
}

/// Build the stable directory component used for daemon-owned ZFS clone mounts.
///
/// The readable prefix is not an identity boundary: it is truncated and
/// sanitized. The full SHA-256 digest binds the component to the complete ZFS
/// dataset name and keeps independently built daemon and provider binaries in
/// agreement without changing the legacy [`path_hash`] format.
pub fn zfs_clone_mount_component(dataset: &str) -> String {
    let mut prefix = String::with_capacity(dataset.len());
    for character in dataset.chars() {
        if character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.') {
            prefix.push(character);
        } else {
            prefix.push('_');
        }
    }
    prefix.truncate(96);
    let digest = Sha256::digest(dataset.as_bytes());
    format!("{prefix}-{digest:x}")
}

/// Generate a workspace identifier from a path.
///
/// The format is `{innermost_directory}-{hash}`, for example:
/// - `/home/user/projects/release-management` → `release-management-583df8bb`
/// - `/home/user/agent-harbor` → `agent-harbor-a1b2c3d4`
///
/// This format is more readable than a hash alone while still being unique.
pub fn workspace_identifier(path: &Path) -> String {
    let dirname = path.file_name().and_then(|n| n.to_str()).unwrap_or("workspace");
    let hash = path_hash(path);
    format!("{}-{}", dirname, hash)
}

/// Whether `component` has the shape [`workspace_identifier`] gives a
/// worktree namespace (`{dirname}-{8 hex digits}`), the directory dev mode
/// appends below the per-user state and log locations. A path component, so it
/// contains no separator.
pub fn is_worktree_namespace_component(component: &str) -> bool {
    let Some((name, hash)) = component.rsplit_once('-') else {
        return false;
    };
    !name.is_empty()
        && !component.contains(['/', '\\'])
        && hash.len() == 8
        && hash.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// Get the workspace identifier for the current git worktree.
///
/// Returns `Some(identifier)` if in a git worktree, `None` otherwise.
pub fn current_workspace_identifier() -> Option<String> {
    detect_workspace_root().map(|root| workspace_identifier(&root))
}

/// Get the worktree-specific suffix for path isolation.
///
/// In dev mode, a `dev` build returns a `Some("release-management-583df8bb")` style
/// identifier. A `release` build, production mode, or a directory outside a git
/// worktree returns `None` ([`worktree_suffix_for`]).
pub fn get_worktree_suffix() -> Option<String> {
    worktree_suffix_for(
        crate::BUILD_CHANNEL,
        is_dev_mode(),
        current_workspace_identifier,
    )
}

/// The decision behind [`get_worktree_suffix`], with the build channel and
/// the environment passed in so both channels can be tested.
/// `workspace_identifier` is asked only when a suffix applies.
///
/// A `release` build never applies the suffix, whatever the environment: an
/// installed `ah` run from a shell that loaded a dev environment still uses
/// the user's primary daemon and state, which rollouts upgrade
/// ([Local-State-Channels.md § Build channels](../../../specs/Local-State-Channels.md#build-channels)).
pub fn worktree_suffix_for(
    channel: crate::BuildChannel,
    dev_mode: bool,
    workspace_identifier: impl FnOnce() -> Option<String>,
) -> Option<String> {
    if !dev_mode_for(channel, dev_mode) {
        return None;
    }
    workspace_identifier()
}

/// Directory holding the machine-wide `ah-fs-snapshots-daemon` socket on Linux.
///
/// A system service — the NixOS module or the packaged systemd units — listens
/// here so every user on the machine reaches the same privileged daemon. It is
/// the per-user `$XDG_RUNTIME_DIR/agentharborfsd` moved to `/run`, and it is
/// deliberately *not* `/run/agent-harbor`: that directory belongs to the
/// enrollment daemon (owned by `ah-enroll`, and removed with its
/// `RuntimeDirectory` when that service stops), and a socket whose directory
/// another account owns fails the client's trust check.
///
/// # Why this is defined on every platform
///
/// Only Linux ever *resolves* this path (see [`DaemonPaths::socket_path`] and
/// `select_linux_production_socket`, which stay `#[cfg(target_os = "linux")]`
/// because they implement Linux-only behaviour). Recognising the path is a
/// different question from resolving it: the test-harness guard
/// ([`is_system_wide_snapshots_socket`]) must answer
/// "is this socket the machine-wide daemon's?" the same way on every platform,
/// because a socket path can arrive from anywhere — an
/// `AH_FS_SNAPSHOTS_DAEMON_SOCKET` inherited from a Linux-shaped CI
/// environment, a recorded session being replayed, a developer copying a
/// command from a Linux host. Gating the *constant* on Linux therefore gates
/// the *refusal* on Linux, which is fail-open: the predicate would answer
/// `false` on macOS for the one socket it exists to reject. Naming a `/run`
/// path that does not exist on macOS or Windows costs nothing and fails
/// closed — the socket is refused, and a refusal of a path no local daemon
/// listens on can only reject a mistake.
pub const LINUX_SYSTEM_SOCKET_DIR: &str = "/run/agentharborfsd";

/// Directory holding the system-wide `ah-fs-snapshots-daemon` socket on macOS,
/// where the LaunchDaemon (root) listens for every user. Defined on every
/// platform for the reason given at [`LINUX_SYSTEM_SOCKET_DIR`].
pub const MACOS_SYSTEM_SOCKET_DIR: &str = "/var/run/agent-harbor";

/// Every spelling of a system-wide `ah-fs-snapshots-daemon` socket directory
/// that [`is_system_wide_snapshots_socket`] recognises.
///
/// `Path::starts_with` compares whole components and never resolves a
/// symlink, so each spelling a well-known symlink gives the same directory is
/// named here: on macOS `/var` is a symlink to `/private/var`, and on Linux
/// `/var/run` is (per the FHS) a compatibility symlink to `/run`. A spelling
/// that does not exist on the running platform names no socket, so listing
/// it can only refuse a mistake.
const SYSTEM_WIDE_SNAPSHOTS_SOCKET_DIRS: [&str; 4] = [
    LINUX_SYSTEM_SOCKET_DIR,
    "/var/run/agentharborfsd",
    MACOS_SYSTEM_SOCKET_DIR,
    "/private/var/run/agent-harbor",
];

/// Whether `socket` is a system-wide `ah-fs-snapshots-daemon` socket, Linux's
/// or macOS's, rather than the per-user socket of a daemon a user started.
///
/// The one predicate for that question: the `ah-fs-snapshots-daemon`
/// `AH_DEV_MODE` default-open (never on a system-wide socket) and the
/// test-harness refusal ([`crate::test_harness::isolated_snapshots_socket`],
/// [`crate::test_harness::check_zfs_mutation_under_test`]) both ask it.
///
/// It answers the same on every platform and is a pure check of the path's
/// components, with no filesystem access: a socket path can arrive from
/// another host's environment (see [`LINUX_SYSTEM_SOCKET_DIR`]), and a guard
/// that resolved paths would answer differently depending on what exists
/// locally. The cost is that a spelling reached only through some *other*
/// symlink (or a `..` component) is not recognised; the guard refuses the
/// names a system-wide socket is actually given, not every path that could
/// lead to one.
pub fn is_system_wide_snapshots_socket(socket: &Path) -> bool {
    SYSTEM_WIDE_SNAPSHOTS_SOCKET_DIRS.iter().any(|dir| socket.starts_with(dir))
}

/// Choose the production Linux socket from its two candidates.
///
/// A daemon running as root binds the machine-wide `system` socket: that is
/// what a system service is. A client uses `system` whenever *any* entry exists
/// there — including a stale or untrusted one, which socket validation then
/// rejects loudly — because an installed service is authoritative and must
/// never be silently bypassed. Only when nothing is installed does a client
/// fall back to the `per_user` socket of a daemon the user started themselves.
#[cfg(target_os = "linux")]
pub fn select_linux_production_socket(
    system: PathBuf,
    per_user: PathBuf,
    running_as_root: bool,
) -> PathBuf {
    let system_entry_exists = match std::fs::symlink_metadata(&system) {
        Ok(_) => true,
        // Anything other than a clean "not found" (e.g. EACCES on the
        // directory) means something is installed there.
        Err(error) => error.kind() != std::io::ErrorKind::NotFound,
    };
    if running_as_root || system_entry_exists {
        system
    } else {
        per_user
    }
}

/// Configuration for daemon path resolution.
#[derive(Debug, Clone)]
pub struct DaemonPaths {
    /// Base directory for daemon sockets (e.g., `/run/user/1000/agentharborfsd`)
    pub socket_base: PathBuf,
    /// Socket filename
    pub socket_name: String,
    /// Base directory for FUSE mounts (e.g., `/run/user/1000`)
    pub mount_base: PathBuf,
    /// Mount directory prefix
    pub mount_prefix: String,
}

impl Default for DaemonPaths {
    fn default() -> Self {
        Self::for_current_platform()
    }
}

impl DaemonPaths {
    /// Get platform-specific default paths.
    pub fn for_current_platform() -> Self {
        #[cfg(target_os = "linux")]
        {
            let uid = unsafe { libc::getuid() };
            let runtime_dir =
                std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| format!("/run/user/{}", uid));

            Self {
                socket_base: PathBuf::from(&runtime_dir).join("agentharborfsd"),
                socket_name: "ah-fs-snapshots-daemon".to_string(),
                mount_base: PathBuf::from(&runtime_dir),
                mount_prefix: "agentharborfs".to_string(),
            }
        }

        #[cfg(target_os = "macos")]
        {
            // Production: the daemon runs as a system-wide LaunchDaemon (root),
            // so the socket lives at a system-wide path accessible to all users.
            // Dev mode: use a per-user path to avoid permission issues and
            // collisions between users on the same machine.
            let socket_base = if dev_mode_applies() {
                PathBuf::from(std::env::var("HOME").expect("HOME must be set"))
                    .join("Library/Caches/agent-harbor/run")
            } else {
                PathBuf::from(MACOS_SYSTEM_SOCKET_DIR)
            };
            Self {
                socket_base,
                socket_name: "ah-fs-snapshots-daemon".to_string(),
                mount_base: PathBuf::from("/tmp"),
                mount_prefix: "agentharborfs-fuse".to_string(),
            }
        }

        #[cfg(target_os = "windows")]
        {
            let local_app_data = std::env::var("LOCALAPPDATA").unwrap_or_else(|_| {
                std::env::var("TEMP").unwrap_or_else(|_| "C:\\Temp".to_string())
            });
            Self {
                socket_base: PathBuf::from(&local_app_data).join("AgentHarbor\\run"),
                socket_name: "ah-fs-snapshots-daemon".to_string(),
                mount_base: PathBuf::from(&local_app_data).join("AgentHarbor"),
                mount_prefix: "agentharborfs".to_string(),
            }
        }

        #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
        {
            Self {
                socket_base: PathBuf::from("/tmp/agent-harbor"),
                socket_name: "ah-fs-snapshots-daemon".to_string(),
                mount_base: PathBuf::from("/tmp"),
                mount_prefix: "agentharborfs".to_string(),
            }
        }
    }

    /// Get the full socket path, applying worktree isolation if in dev mode.
    ///
    /// The path can be overridden via `AH_FS_SNAPSHOTS_DAEMON_SOCKET` env var.
    pub fn socket_path(&self) -> PathBuf {
        // Check for explicit override first (ignore empty values)
        if let Ok(socket_path) = std::env::var("AH_FS_SNAPSHOTS_DAEMON_SOCKET") {
            if !socket_path.is_empty() {
                return PathBuf::from(socket_path);
            }
        }

        self.socket_path_without_override()
    }

    /// The socket [`Self::socket_path`] resolves when
    /// `AH_FS_SNAPSHOTS_DAEMON_SOCKET` is not set: the one rule the client,
    /// the daemon and anything that pins the variable for a child (the macOS
    /// interpose sandbox) share, for this build's channel and `AH_DEV_MODE`.
    pub fn socket_path_without_override(&self) -> PathBuf {
        self.socket_path_for(
            crate::BUILD_CHANNEL,
            is_dev_mode(),
            Path::new(LINUX_SYSTEM_SOCKET_DIR),
        )
    }

    /// The default socket of [`Self::socket_path`] without the
    /// `AH_FS_SNAPSHOTS_DAEMON_SOCKET` override, with the build channel,
    /// `AH_DEV_MODE` and the Linux machine-wide socket directory passed in so
    /// both channels can be tested.
    ///
    /// Production Linux has one privileged daemon per machine, installed as a
    /// system service (specs/FS-Snapshots/FS-Snapshots-Overview.md, "Linux").
    /// A `dev` build in dev mode keeps its per-user (per-worktree) socket so a
    /// worktree carrying daemon changes never talks to the installed daemon.
    /// A `release` build ignores dev mode ([`dev_mode_for`]), so the client
    /// and every daemon it starts agree on the production socket.
    #[cfg_attr(not(target_os = "linux"), allow(unused_variables))]
    pub fn socket_path_for(
        &self,
        channel: crate::BuildChannel,
        dev_mode: bool,
        linux_system_socket_dir: &Path,
    ) -> PathBuf {
        let base = match worktree_suffix_for(channel, dev_mode, current_workspace_identifier) {
            Some(suffix) => self.socket_base.join(suffix),
            None => self.socket_base.clone(),
        };
        let per_user = base.join(&self.socket_name);

        #[cfg(target_os = "linux")]
        if !dev_mode_for(channel, dev_mode) {
            let system = linux_system_socket_dir.join(&self.socket_name);
            // SAFETY: geteuid has no preconditions and cannot fail.
            let running_as_root = unsafe { libc::geteuid() } == 0;
            return select_linux_production_socket(system, per_user, running_as_root);
        }

        per_user
    }

    /// Get the full mount point path, applying worktree isolation if in dev mode.
    ///
    /// The path can be overridden via `AGENTHARBORFS_FUSE_MOUNT_POINT` env var.
    pub fn mount_point(&self) -> PathBuf {
        // Check for explicit override first (ignore empty values)
        if let Ok(mount_point) = std::env::var("AGENTHARBORFS_FUSE_MOUNT_POINT") {
            if !mount_point.is_empty() {
                return PathBuf::from(mount_point);
            }
        }

        if let Some(suffix) = get_worktree_suffix() {
            self.mount_base.join(format!("{}-{}", self.mount_prefix, suffix))
        } else {
            self.mount_base.join(&self.mount_prefix)
        }
    }

    /// Get the FUSE runtime directory path, applying worktree isolation if in dev mode.
    ///
    /// The FUSE runtime directory stores daemon state files (config, logs, pid, status)
    /// and must be separate from the FUSE mount point to avoid being shadowed.
    ///
    /// The path can be overridden via `AGENTHARBORFS_FUSE_RUNTIME_DIR` env var.
    pub fn fuse_runtime_dir(&self) -> PathBuf {
        // Check for explicit override first (ignore empty values)
        if let Ok(runtime_dir) = std::env::var("AGENTHARBORFS_FUSE_RUNTIME_DIR") {
            if !runtime_dir.is_empty() {
                return PathBuf::from(runtime_dir);
            }
        }

        // Put the runtime directory inside the socket base directory, which is already
        // worktree-isolated. This keeps all daemon files together.
        let base = if let Some(suffix) = get_worktree_suffix() {
            self.socket_base.join(suffix)
        } else {
            self.socket_base.clone()
        };

        base.join("fuse-runtime")
    }

    /// Get the log directory path, applying worktree isolation if in dev mode.
    ///
    /// Log files for the daemon and its sub-processes (agentharborfs-fuse-host, agentharborfs-daemon)
    /// are stored here. Worktree isolation prevents concurrent worktree daemons from
    /// overwriting each other's logs.
    ///
    /// Platform defaults:
    /// - **Linux**: `$XDG_RUNTIME_DIR/agentharborfsd[/{worktree-suffix}]/logs`
    /// - **macOS**: `$HOME/Library/Logs/agent-harbor[/{worktree-suffix}]`
    ///
    /// The path can be overridden via `AH_FS_SNAPSHOTS_LOG_DIR` env var.
    pub fn log_dir(&self) -> PathBuf {
        // Check for explicit override first (ignore empty values)
        if let Ok(log_dir) = std::env::var("AH_FS_SNAPSHOTS_LOG_DIR") {
            if !log_dir.is_empty() {
                return PathBuf::from(log_dir);
            }
        }

        #[cfg(target_os = "macos")]
        {
            // macOS: ~/Library/Logs/agent-harbor[/{worktree-suffix}]
            let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_string());
            let base = PathBuf::from(home).join("Library").join("Logs").join("agent-harbor");
            if let Some(suffix) = get_worktree_suffix() {
                base.join(suffix)
            } else {
                base
            }
        }

        #[cfg(not(target_os = "macos"))]
        {
            // Linux and others: put logs inside the socket base directory (which is
            // already worktree-isolated), mirroring the fuse-runtime approach.
            let base = if let Some(suffix) = get_worktree_suffix() {
                self.socket_base.join(suffix)
            } else {
                self.socket_base.clone()
            };
            base.join("logs")
        }
    }
}

/// Get the default daemon socket path for the current platform and mode.
///
/// This is a convenience function that uses `DaemonPaths::default().socket_path()`.
pub fn get_default_socket_path() -> PathBuf {
    DaemonPaths::default().socket_path()
}

/// Get the default FUSE mount point for the current platform and mode.
///
/// This is a convenience function that uses `DaemonPaths::default().mount_point()`.
pub fn get_default_mount_point() -> PathBuf {
    DaemonPaths::default().mount_point()
}

/// Get the default FUSE runtime directory for the current platform and mode.
///
/// This is a convenience function that uses `DaemonPaths::default().fuse_runtime_dir()`.
pub fn get_default_fuse_runtime_dir() -> PathBuf {
    DaemonPaths::default().fuse_runtime_dir()
}

/// The per-user directory Agent Harbor keeps its own host state under, as
/// `specs/State-Persistence.md` resolves it:
///
/// 1. `AH_HOME`, when it is set to a non-empty path (an explicit override,
///    used as-is and never worktree-isolated: the caller said where);
/// 2. the platform default — `${XDG_STATE_HOME:-~/.local/state}/agent-harbor`
///    on Linux, `~/Library/Application Support/agent-harbor` on macOS,
///    `%LOCALAPPDATA%\agent-harbor` on Windows — with the dev-mode worktree
///    suffix ([`get_worktree_suffix`]) appended, so two worktrees never share
///    one state directory.
///
/// `None` when the platform's home (or `%LOCALAPPDATA%`) is not set: an empty
/// base would turn every `base.join(…)` into a path relative to the process's
/// working directory, which is never what a state path means. This is the one
/// resolver; `ah_local_db::DatabaseConnection::default_base_dir` is its
/// database-facing wrapper, and [`ah_run_dir`] its runtime-state one.
#[must_use]
pub fn ah_state_base_dir() -> Option<PathBuf> {
    if let Some(home) = std::env::var_os("AH_HOME").filter(|value| !value.is_empty()) {
        return Some(PathBuf::from(home));
    }
    let base = platform_state_base_dir()?;
    Some(match get_worktree_suffix() {
        Some(suffix) => base.join(suffix),
        None => base,
    })
}

/// The platform state base of [`ah_state_base_dir`], before worktree
/// isolation and without the `AH_HOME` override.
fn platform_state_base_dir() -> Option<PathBuf> {
    platform_state_base_dir_with(|key| std::env::var_os(key))
}

/// The platform state base of [`ah_state_base_dir`] (no `AH_HOME`, no
/// worktree suffix) resolved from an injected environment: the per-user
/// location the user's own daemon keeps its state in. The test-harness guard
/// on a daemon's state directory (`ah_server::primary_state_guard`) asks it
/// with the environment it treats as the user's.
pub fn platform_state_base_dir_with(
    env: impl Fn(&str) -> Option<std::ffi::OsString>,
) -> Option<PathBuf> {
    let non_empty = |key: &str| env(key).filter(|value| !value.is_empty()).map(PathBuf::from);
    #[cfg(target_os = "linux")]
    {
        let state = non_empty("XDG_STATE_HOME")
            .or_else(|| non_empty("HOME").map(|home| home.join(".local").join("state")))?;
        Some(state.join("agent-harbor"))
    }
    #[cfg(target_os = "macos")]
    {
        Some(
            non_empty("HOME")?
                .join("Library")
                .join("Application Support")
                .join("agent-harbor"),
        )
    }
    #[cfg(target_os = "windows")]
    {
        Some(non_empty("LOCALAPPDATA")?.join("agent-harbor"))
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        Some(non_empty("HOME")?.join(".agent-harbor"))
    }
}

/// The directory holding Agent Harbor's **runtime** state for this user: the
/// state that describes processes that are running right now and is
/// meaningless once they are gone — the crash-recovery process leases
/// (`run/leases/<session_id>.json`) and the recorders' background-process
/// control sockets (`run/background/<session_id>.sock`), both specified in
/// `specs/Agent-Anti-Halting.md` § "Cleanup Safety Guarantees".
///
/// It is `run/` under [`ah_state_base_dir`], so an `AH_HOME` that isolates a
/// test (or a second installation) isolates these too — without which a test
/// would reap another test's, or the developer's own, live session.
#[must_use]
pub fn ah_run_dir() -> Option<PathBuf> {
    Some(ah_state_base_dir()?.join("run"))
}

/// Get the default log directory for the current platform and mode.
///
/// This is a convenience function that uses `DaemonPaths::default().log_dir()`.
pub fn get_default_log_dir() -> PathBuf {
    DaemonPaths::default().log_dir()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `detect_workspace_root` asks git once per working directory and
    /// serves every later call for that directory from its memo.
    ///
    /// In dev mode this is on the path of every state path Agent Harbor
    /// resolves — including the crash-recovery sweep that runs at the start
    /// of every `ah` invocation — so an uncached call is ~15 ms of startup
    /// latency per resolution. The memo is proved by planting an answer
    /// `git rev-parse` could never give and seeing it come back.
    #[test]
    fn test_detect_workspace_root_is_memoized_per_directory() {
        let cwd = std::env::current_dir().expect("a working directory");
        let real = detect_workspace_root();
        let cache = WORKTREE_ROOTS.get().expect("the memo exists after the first call");
        assert_eq!(
            cache.lock().expect("memo").get(&cwd).cloned(),
            Some(real.clone()),
            "the answer is memoized under the directory it was read for"
        );

        let planted = PathBuf::from("/planted/by/the/test");
        cache.lock().expect("memo").insert(cwd.clone(), Some(planted.clone()));
        assert_eq!(
            detect_workspace_root(),
            Some(planted),
            "a second call for the same directory is served from the memo, not from a new \
             `git rev-parse`"
        );

        // Leave the real answer behind: other tests in this process read it.
        cache.lock().expect("memo").insert(cwd, real);
    }

    /// A process keeps its worktree namespace when its working directory is
    /// removed under it.
    ///
    /// The defect
    /// (`issues/2026-11-20-a-test-daemon-in-a-dev-namespace-of-the-users-home-uses-the-users-config-and-sync-servers.org`):
    /// a dev-mode daemon started in a test's fixture repository resolved its
    /// database in the repository's namespace, the test then removed the
    /// repository, and every path the daemon resolved after that (its
    /// recordings directory among them) had no namespace: `current_dir()`
    /// failed, `git rev-parse` ran in a directory that no longer exists, and
    /// the suffix fell back to none, the user's primary root. The daemon
    /// then indexed and summarized the 112 recordings of the user's own
    /// `recordings/` into its namespace's database.
    ///
    /// The process changes its working directory, so it relies on nextest's
    /// process per test (the runner of this workspace,
    /// `specs/Local-State-Channels.md` § "Test processes"). No mock: a real
    /// git repository in a temporary directory, really removed.
    #[test]
    fn test_the_worktree_namespace_survives_the_removal_of_the_working_directory() {
        let original = std::env::current_dir().expect("a working directory");
        let temp = tempfile::tempdir().expect("tempdir");
        let repo = temp.path().join("repo");
        std::fs::create_dir_all(&repo).expect("create the repository");
        let init = std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(&repo)
            .status()
            .expect("run git init");
        assert!(init.success(), "git init failed: {init}");
        std::env::set_current_dir(&repo).expect("enter the repository");

        let in_repo = detect_workspace_root();
        let in_repo_identifier = current_workspace_identifier();
        assert!(
            in_repo.as_deref().and_then(Path::file_name) == Some(std::ffi::OsStr::new("repo")),
            "inside the repository its root is the worktree root: {in_repo:?}"
        );

        std::fs::remove_dir_all(&repo).expect("remove the repository under the process");
        let after_removal = detect_workspace_root();
        let after_removal_identifier = current_workspace_identifier();
        std::env::set_current_dir(&original).expect("restore the working directory");

        assert_eq!(
            after_removal, in_repo,
            "a removed working directory must not move the process out of its worktree \
             namespace (to the user's primary state)"
        );
        assert_eq!(after_removal_identifier, in_repo_identifier);
    }

    /// A settled root answers every later lookup in the process, whatever the
    /// working directory has become, and no later lookup asks git (SEC-720).
    ///
    /// The root is settled in one repository and looked up again from
    /// another, for which git answers differently. The memo keeps an entry for
    /// every directory it asks git for, and none appears for the second, so
    /// no process was started for it. Changes the process's environment and
    /// working directory, so it relies on nextest's process per test, as the
    /// test above does.
    #[test]
    fn test_a_settled_root_answers_every_later_lookup_without_git() {
        if crate::BUILD_CHANNEL != crate::BuildChannel::Dev {
            // A `release` build settles no root (the next test).
            return;
        }
        let original = std::env::current_dir().expect("a working directory");
        let original_dev_mode = std::env::var_os("AH_DEV_MODE");
        let temp = tempfile::tempdir().expect("tempdir");
        let [settled_in, looked_up_in] = ["settled", "other"].map(|name| {
            let repository = temp.path().join(name);
            std::fs::create_dir_all(&repository).expect("create a repository");
            let init = std::process::Command::new("git")
                .args(["init", "-q"])
                .current_dir(&repository)
                .status()
                .expect("run git init");
            assert!(init.success(), "git init failed: {init}");
            repository.canonicalize().expect("a canonical repository path")
        });
        std::env::set_var("AH_DEV_MODE", "1");

        std::env::set_current_dir(&settled_in).expect("enter the first repository");
        let settled = settle_workspace_root();
        std::env::set_current_dir(&looked_up_in).expect("enter the second repository");
        let later = detect_workspace_root();
        let later_identifier = current_workspace_identifier();
        let settled_again = settle_workspace_root();
        let asked_git_later = WORKTREE_ROOTS
            .get()
            .is_some_and(|memo| memo.lock().expect("memo").contains_key(&looked_up_in));

        std::env::set_current_dir(&original).expect("restore the working directory");
        match original_dev_mode {
            Some(value) => std::env::set_var("AH_DEV_MODE", value),
            None => std::env::remove_var("AH_DEV_MODE"),
        }
        assert_eq!(
            settled.as_ref(),
            Some(&settled_in),
            "settling resolves the worktree root of the directory the process is in"
        );
        assert_eq!(
            later, settled,
            "a later lookup answers with the settled root"
        );
        assert_eq!(
            later_identifier,
            settled.as_deref().map(workspace_identifier)
        );
        assert_eq!(settled_again, settled, "the first settlement decides");
        assert!(
            !asked_git_later,
            "a lookup after settling started no process"
        );
    }

    /// Outside dev mode settling resolves nothing: the settled root is `None`
    /// and no lookup, then or later, starts a process, though this test runs
    /// inside the repository's worktree. Relies on nextest's process per test
    /// (a memo nothing has used yet).
    #[test]
    fn test_settling_outside_dev_mode_starts_no_process() {
        std::env::remove_var("AH_DEV_MODE");
        let settled = settle_workspace_root();
        let later = detect_workspace_root();

        assert_eq!(settled, None, "outside dev mode no root is settled");
        assert_eq!(
            later, None,
            "a later lookup answers with the settled `None`"
        );
        assert!(
            WORKTREE_ROOTS.get().is_none() && LAST_WORKTREE_ROOT.get().is_none(),
            "neither settling nor the later lookup asked git"
        );
    }

    #[test]
    fn test_path_hash_deterministic() {
        let path = Path::new("/home/user/projects/my-project");
        let hash1 = path_hash(path);
        let hash2 = path_hash(path);
        assert_eq!(hash1, hash2);
        assert_eq!(hash1.len(), 8);
    }

    #[test]
    fn test_path_hash_different_paths() {
        let path1 = Path::new("/home/user/project-a");
        let path2 = Path::new("/home/user/project-b");
        assert_ne!(path_hash(path1), path_hash(path2));
    }

    #[test]
    fn zfs_clone_mount_component_separates_a_legacy_hash_collision() {
        let prefix = format!("pool/{}", "x".repeat(140));
        let first = format!("{prefix}-50007");
        let second = format!("{prefix}-55626");

        assert_eq!(
            path_hash(Path::new(&first)),
            path_hash(Path::new(&second)),
            "fixtures must remain in the legacy 32-bit collision domain"
        );
        assert_ne!(
            zfs_clone_mount_component(&first),
            zfs_clone_mount_component(&second)
        );
        assert_eq!(zfs_clone_mount_component(&first).len(), 96 + 1 + 64);
    }

    /// Production Linux clients must reach an installed machine-wide daemon
    /// (issue `2026-10-07-linux-clients-never-find-a-machine-wide-snapshots-daemon`, closed in `35425c1f9e`)
    /// without ever bypassing one. Real sockets and real directory permissions,
    /// no mocks: the decision is a filesystem observation.
    #[cfg(target_os = "linux")]
    #[test]
    fn linux_production_socket_prefers_an_installed_system_socket() {
        use std::os::unix::fs::PermissionsExt;
        use std::os::unix::net::UnixListener;

        let temp = tempfile::tempdir().expect("tempdir");
        let system_dir = temp.path().join("run-agentharborfsd");
        let system = system_dir.join("ah-fs-snapshots-daemon");
        let per_user = temp.path().join("agentharborfsd/ah-fs-snapshots-daemon");

        // Nothing installed: a client uses the socket of a daemon it started.
        assert_eq!(
            select_linux_production_socket(system.clone(), per_user.clone(), false),
            per_user
        );
        // A daemon running as root is the system service and binds the
        // machine-wide socket even before it exists.
        assert_eq!(
            select_linux_production_socket(system.clone(), per_user.clone(), true),
            system
        );

        // An installed, listening service wins over the per-user socket.
        std::fs::create_dir_all(&system_dir).expect("create system dir");
        let listener = UnixListener::bind(&system).expect("bind system socket");
        assert_eq!(
            select_linux_production_socket(system.clone(), per_user.clone(), false),
            system
        );

        // A stale entry is still authoritative: socket validation must reject
        // it loudly instead of the client silently using another daemon.
        drop(listener);
        assert!(
            system.exists(),
            "dropping a listener leaves its socket node"
        );
        assert_eq!(
            select_linux_production_socket(system.clone(), per_user.clone(), false),
            system
        );

        // A user outside the service's access group cannot stat the socket
        // (the module makes the directory 0750 root:<group>). That EACCES means
        // a service is installed, so it must not read as "absent". Root
        // ignores directory permissions, so this leg only runs unprivileged.
        if unsafe { libc::geteuid() } != 0 {
            std::fs::set_permissions(&system_dir, std::fs::Permissions::from_mode(0o000))
                .expect("lock system dir");
            let selected = select_linux_production_socket(system.clone(), per_user.clone(), false);
            std::fs::set_permissions(&system_dir, std::fs::Permissions::from_mode(0o750))
                .expect("unlock system dir");
            assert_eq!(selected, system);
        }
    }

    #[test]
    fn test_workspace_identifier_format() {
        let path = Path::new("/home/user/projects/release-management");
        let id = workspace_identifier(path);
        assert!(id.starts_with("release-management-"));
        assert_eq!(id.len(), "release-management-".len() + 8);
    }

    #[test]
    fn test_workspace_identifier_root_path() {
        let path = Path::new("/");
        let id = workspace_identifier(path);
        // Root path has no file_name, falls back to "workspace"
        assert!(id.starts_with("workspace-"));
    }

    /// A `release` build never takes the `AH_DEV_MODE` worktree suffix, so an
    /// installed `ah` run from a dev shell uses the user's primary daemon and
    /// state (decision of 2026-11-04,
    /// `issues/2026-11-04-a-session-launched-inside-an-agent-harbor-dev-shell-is-recorded-by-a-stale-worktree-daemon.org`).
    #[test]
    fn worktree_suffix_is_never_applied_by_a_release_build() {
        let identifier = || Some("agent-harbor-db613607".to_string());
        assert_eq!(
            worktree_suffix_for(crate::BuildChannel::Release, true, identifier),
            None
        );
        assert_eq!(
            worktree_suffix_for(crate::BuildChannel::Release, false, identifier),
            None
        );
        assert_eq!(
            worktree_suffix_for(crate::BuildChannel::Release, true, || {
                panic!("a release build does not look up the worktree")
            }),
            None
        );
    }

    /// A `dev` build keeps the suffix in dev mode inside a worktree: that is
    /// the explicit opt-in for testing a dev build against its own daemon.
    #[test]
    fn worktree_suffix_is_applied_by_a_dev_build_in_dev_mode() {
        let identifier = || Some("agent-harbor-db613607".to_string());
        assert_eq!(
            worktree_suffix_for(crate::BuildChannel::Dev, true, identifier),
            Some("agent-harbor-db613607".to_string())
        );
        assert_eq!(
            worktree_suffix_for(crate::BuildChannel::Dev, true, || None),
            None
        );
        assert_eq!(
            worktree_suffix_for(crate::BuildChannel::Dev, false, || {
                panic!("outside dev mode the worktree is not looked up")
            }),
            None
        );
    }

    /// A `release` build resolves fs-snapshots paths as if `AH_DEV_MODE`
    /// were unset; a `dev` build follows the variable
    /// (`issues/2026-11-04-a-release-daemon-started-from-a-dev-shell-uses-the-per-user-fs-snapshots-socket-for-its-whole-life.org`).
    #[test]
    fn dev_mode_applies_only_to_a_dev_build() {
        assert!(!dev_mode_for(crate::BuildChannel::Release, true));
        assert!(!dev_mode_for(crate::BuildChannel::Release, false));
        assert!(dev_mode_for(crate::BuildChannel::Dev, true));
        assert!(!dev_mode_for(crate::BuildChannel::Dev, false));
    }

    /// With a machine-wide service installed, a `release` build in dev mode
    /// uses it, exactly as outside dev mode; a `dev` build in dev mode keeps
    /// the per-user socket of a daemon the developer started.
    #[cfg(target_os = "linux")]
    #[test]
    fn linux_socket_of_a_release_build_ignores_dev_mode() {
        use std::os::unix::net::UnixListener;

        let temp = tempfile::tempdir().expect("tempdir");
        let system_dir = temp.path().join("run-agentharborfsd");
        std::fs::create_dir_all(&system_dir).expect("create system dir");
        let paths = DaemonPaths {
            socket_base: temp.path().join("user/agentharborfsd"),
            socket_name: "ah-fs-snapshots-daemon".to_string(),
            mount_base: temp.path().join("user"),
            mount_prefix: "agentharborfs".to_string(),
        };
        let system = system_dir.join(&paths.socket_name);
        let _listener = UnixListener::bind(&system).expect("bind system socket");
        // SAFETY: geteuid has no preconditions and cannot fail.
        let running_as_root = unsafe { libc::geteuid() } == 0;

        for dev_mode in [true, false] {
            assert_eq!(
                paths.socket_path_for(crate::BuildChannel::Release, dev_mode, &system_dir),
                system,
                "release build, AH_DEV_MODE={dev_mode}"
            );
        }
        assert_eq!(
            paths.socket_path_for(crate::BuildChannel::Dev, false, &system_dir),
            system
        );
        // Root binds the machine-wide socket whatever the mode; the per-user
        // leg is meaningful only unprivileged.
        if !running_as_root {
            let dev = paths.socket_path_for(crate::BuildChannel::Dev, true, &system_dir);
            assert!(
                dev.starts_with(&paths.socket_base) && dev.ends_with(&paths.socket_name),
                "dev build in dev mode uses the per-user socket, got {dev:?}"
            );
        }
    }

    #[test]
    fn test_is_dev_mode_default() {
        // In tests, AH_DEV_MODE is typically not set
        // This test documents the default behavior
        let original = std::env::var("AH_DEV_MODE").ok();
        std::env::remove_var("AH_DEV_MODE");
        assert!(!is_dev_mode());
        if let Some(val) = original {
            std::env::set_var("AH_DEV_MODE", val);
        }
    }
}
