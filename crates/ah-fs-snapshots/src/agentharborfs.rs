// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AgentHarborFS snapshot provider implementation.
//!
//! The provider bootstraps a lightweight AgentHarborFS daemon (or attaches to an
//! existing one — see Auto-Daemonization below), issues control-plane
//! requests over the SSZ protocol to create snapshots and branches, and
//! tracks per-workspace cleanup tokens so the orchestrator can tear down
//! resources even after crashes.
//!
//! # Cross-platform model
//!
//! All three supported OSes implement the same conceptual model — a
//! copy-on-write overlay covering the filesystem + a per-process
//! worldview-swap that points the launched workload at a specific branch.
//! Only the mechanisms differ:
//!
//! - **Linux**: FUSE overlay + user/mount namespaces
//! - **macOS**: FSKit (or FUSE-T fallback) overlay + `chroot(2)`
//! - **Windows**: WinFsp overlay + `subst` / `DefineDosDevice`
//!
//! See `specs/AgentHarborFS/AgentHarborFS.md` § "Conceptual Model" for the
//! canonical cross-platform table and
//! `specs/AgentHarborFS/AgentHarborFS-Per-process-FS-mounts.md` for the
//! worldview-swap details. The Windows branch of
//! `prepare_writable_workspace` below contains a short reprise of the
//! Windows mechanism specifically — that comment is illustrative; the
//! cross-platform model is the authoritative one.
//!
//! # Auto-spawn of the user-mode filesystem host
//!
//! On Windows, if `AGENTHARBORFS_CONTROL_PATH` is unset and no WinFsp host is
//! detected at the default mount, `ensure_process_winfsp_host()` lazily
//! spawns `agentharborfs-winfsp-host.exe` and holds it in a process-singleton
//! `OnceLock<WinFspHost>` (its Drop kills the child on process exit).
//! This is the Phase-1 plumbing for the unified daemon model described
//! in `specs/Auto-Daemonization.md`; Phase 2 moves ownership
//! into `ah daemon serve`'s Windows path so the host outlives a single
//! CLI invocation. The bench harness exercises this auto-spawn path
//! when it asks for `--fs agentharborfs` on Windows — no pre-mounted drive
//! is required.

use ah_fs_snapshots_traits::{
    Error, FsSnapshotProvider, PreparedWorkspace, ProviderCapabilities, Result, SnapshotInfo,
    SnapshotPresence, SnapshotProviderKind, SnapshotRef, WorkingCopyMode,
};

#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
use ah_fs_snapshots_traits::generate_unique_id;
#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

// Import the AgentHarborFsMode trait from the agentharborfs crate under a different name
// to avoid collision with the local AgentHarborFsMode enum. This is needed for
// calling setup()/teardown() on FSKitMode instances.
#[cfg(target_os = "macos")]
use agentharborfs::AgentHarborFsMode as AgentHarborFsModeTrait;

#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PlatformSupport {
    Supported,
    Unsupported(&'static str),
}

impl PlatformSupport {
    #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
    fn detect() -> Self {
        PlatformSupport::Supported
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    fn detect() -> Self {
        PlatformSupport::Unsupported("AgentHarborFS provider is not supported on this platform")
    }
}

#[allow(dead_code)] // Reserved for future use
const META_SESSION_TOKEN: &str = "agentharborfs.session.token";
#[allow(dead_code)] // Reserved for future use
const META_BRANCH_ID: &str = "agentharborfs.branch.id";
#[allow(dead_code)] // Reserved for future use
const META_SOCKET_PATH: &str = "agentharborfs.socket.path";
#[allow(dead_code)] // Reserved for future use
const META_SNAPSHOT_ID: &str = "agentharborfs.snapshot.id";

/// Whether `snapshot` was taken of an interpose branch: branched from, it
/// gives another interpose branch, whatever provider is asked for.
pub fn is_interpose_snapshot(snapshot: &SnapshotRef) -> bool {
    snapshot.provider == SnapshotProviderKind::AgentHarborFs
        && snapshot.meta.contains_key(META_SOCKET_PATH)
}

/// Why AgentHarborFS cannot use FSKit on this macOS host, or `None` when it
/// can; `None` on every other platform, which has no FSKit to miss.
pub fn fskit_unavailable_reason() -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        macos_fskit::unavailable_reason()
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

/// Metadata key for scoped export path. When set, mount_readonly will only
/// export the subtree at this path instead of the entire snapshot.
#[allow(dead_code)] // Reserved for future use
const META_EXPORT_SCOPE: &str = "agentharborfs.export.scope";
/// Metadata key for the FUSE mount root path.  Allows `branch_from_snapshot`
/// to reconstruct a [`ControlClient`](fuse::ControlClient) without needing
/// the original in-memory session (which is removed by `cleanup`).
#[allow(dead_code)] // Reserved for future use
const META_MOUNT_ROOT: &str = "agentharborfs.mount.root";
/// Metadata key for the workspace path inside the FUSE mount.
#[allow(dead_code)] // Reserved for future use
const META_WORKSPACE_PATH: &str = "agentharborfs.workspace.path";
/// The daemon branch a snapshot of a plain directory was captured through
/// (`AgentHarborFsProvider::capture_plain_directory`): it holds the
/// snapshot as an explicit snapshot of a live branch, and is deleted with it.
const META_CAPTURE_BRANCH: &str = "agentharborfs.capture.branch";
#[cfg(any(target_os = "macos", target_os = "linux"))]
const ENV_INTERPOSE_PRELOADED: &str = "AGENTHARBORFS_INTERPOSE_PRELOADED";
#[cfg(any(target_os = "macos", target_os = "linux"))]
const AGENTHARBORFS_INTERPOSE_CLEANUP_PREFIX: &str = "agentharborfs:interpose:";
#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
const AGENTHARBORFS_FUSE_CLEANUP_PREFIX: &str = "agentharborfs:fuse:";
/// Cleanup-token prefix for a Windows interpose session that has **no**
/// KBP mount and therefore no branch to delete (see
/// `AgentHarborFsProvider::prepare_windows_interpose_workspace`).
///
/// Deliberately distinct from [`AGENTHARBORFS_FUSE_CLEANUP_PREFIX`]: a
/// `fuse:`-shaped token would send `cleanup()` off to open a control
/// endpoint under a mount root that was never created.
#[cfg(target_os = "windows")]
const AGENTHARBORFS_INTERPOSE_DIRECT_CLEANUP_PREFIX: &str = "agentharborfs:interpose-direct:";

/// Environment variable that turns the Windows interpose **safety net**
/// — the § 5.8 whole-drive device-map redirect, and with it the WinFsp
/// mount that redirect targets — off.
///
/// Recognised values for "off" are handled by
/// [`windows_interpose_safety_net_enabled`].
#[cfg(target_os = "windows")]
pub const ENV_INTERPOSE_SAFETY_NET: &str = "AGENTHARBORFS_INTERPOSE_SAFETY_NET";

/// Whether a Windows interpose session should install the § 5.8 safety
/// net: the per-process device map that points the workspace's drive
/// letter at the AgentHarborFS branch root.
///
/// **This is the single source of truth for that decision**, consulted by
/// both sides that must agree on it:
///
/// - the provider, which only mounts a WinFsp volume when the redirect
///   will actually target it
///   (`AgentHarborFsProvider::prepare_windows_interpose_workspace`), and
/// - the launcher, whose `use_winfsp_overlay_redirect` installs the map
///   (`ah-cli`'s `sandbox.rs`).
///
/// Before this was shared, the two could not disagree only because the
/// provider unconditionally mounted — i.e. the invariant held by accident.
/// A launcher that installed no redirect still paid for a host process, a
/// second `FsCore` with a disjoint upper layer, and a branch nothing
/// resolved through.
///
/// Default **on**. See
/// `AgentHarborFsProvider::prepare_windows_interpose_workspace` for the
/// isolation consequence of turning it off, stated plainly.
#[cfg(target_os = "windows")]
pub fn windows_interpose_safety_net_enabled() -> bool {
    match std::env::var(ENV_INTERPOSE_SAFETY_NET) {
        // Same "switched off" spellings `ah-cli`'s `env_value_is_disabled`
        // accepts, so the two cannot drift apart on, say, whether
        // `disabled` counts.
        Ok(value) => {
            let v = value.trim().to_ascii_lowercase();
            !matches!(v.as_str(), "0" | "false" | "off" | "no" | "disabled")
        }
        Err(_) => true,
    }
}

/// Convert a failed operation into [`Error::provider`] while PRESERVING the
/// error's full cause chain, and while naming the operation that failed.
///
/// Two separate defects motivate this helper, and both have cost real
/// debugging time:
///
///  1. **The chain was flattened.** `ah_fs_snapshots_traits::Error::Provider`
///     carries a `String`, so a cause has to be rendered eagerly. `{error:#}` is
///     `anyhow`'s *alternate* `Display`, which joins every `.context()` layer as
///     `outermost: … : root cause`. Plain `{error}` / `error.to_string()`
///     renders ONLY the outermost layer and silently discards the one line that
///     explains the failure — that is how a WinFsp host-spawn failure surfaced
///     as an undiagnosable `spawning <path>\agentharborfs-winfsp-host.exe` with
///     no OS error attached at all (fixed in place at the
///     `starting agentharborfs-winfsp-host` site below). Every call in this
///     module that crosses a *chain-bearing* error (everything reached through
///     `mod runtime` and `agentharborfs_client`, which are `anyhow`-based) into
///     `Error::Provider` goes through here. See
///     <https://docs.rs/anyhow/latest/anyhow/struct.Error.html#display-representations>.
///  2. **The operation was dropped.** The historical shape was
///     `.map_err(|e| Error::provider(e.to_string()))`, which said nothing about
///     *what* was attempted; several distinct control-plane round trips produced
///     byte-identical messages. `operation` is mandatory for that reason.
///
/// Leaf error types whose `Display` is already complete — `std::io::Error`,
/// `serde_json::Error`, `crate::mount_probe::MountProbeTimeout` and
/// `ah_fs_snapshots_traits::Error` itself — have no cause to lose, so a site
/// that only ever sees one of those AND already names its operation was left
/// alone. The three that did NOT name their operation (the two bounded
/// `mount_probe` calls and the bounded endpoint inspection) were routed through
/// here for defect (2), and that is safe: the `#` flag is inert for a `Display`
/// impl that ignores it, so their rendering is unchanged today while a type that
/// LATER grows a `#[source]` cannot start losing its cause behind our back.
fn provider_error(operation: &str, error: impl std::fmt::Display) -> Error {
    Error::provider(format!("{operation}: {error:#}"))
}

/// The actionable error for a macOS launch that found no running AgentHarborFS
/// daemon.
///
/// On macOS the fs-snapshots daemon is an installed, privileged launchd service
/// serving the system socket under
/// [`ah_domain_types::workspace::MACOS_SYSTEM_SOCKET_DIR`]
/// (`specs/FS-Snapshots/FS-Snapshots-Overview.md` § "Daemon Architecture and
/// Runtime Paths": the daemon is **required on macOS** (:440), and macOS lists
/// **only** the privileged `/var/run/agent-harbor/` socket (:501-503) — there is
/// no user-started socket path as there is on Linux (:485-497)). So Agent
/// Harbor must not spawn it on demand (a non-root user cannot bind that
/// root-owned path); it points the operator at the service instead of failing
/// with an opaque supervisor-spawn error.
#[cfg(any(target_os = "macos", all(test, target_os = "linux")))]
fn macos_daemon_not_running_error(system_socket: &std::path::Path) -> Error {
    Error::provider(format!(
        "the AgentHarborFS daemon is not running: no socket at {}. On macOS the \
         fs-snapshots daemon runs as an installed, privileged launchd service and is \
         not spawned on demand. Install/enable it — `ah-fs-snapshots-daemon install`, \
         or the nix-darwin `launchd.daemons.ah-fs-snapshots-daemon` on a fleet-managed \
         host — then retry, or use `--fs-snapshots git` for a worktree. See \
         specs/FS-Snapshots/FS-Snapshots-Overview.md § \"Daemon Architecture and \
         Runtime Paths\".",
        system_socket.display()
    ))
}

#[cfg(test)]
mod provider_error_tests {
    use super::provider_error;

    /// Pins BOTH directions of the chain-flattening defect: the historical
    /// `Error::provider(e.to_string())` shape must still be missing the root
    /// cause (otherwise this test would pass for the wrong reason), and
    /// [`provider_error`] must carry every layer plus the operation name.
    ///
    /// Ablation: change `provider_error`'s `{error:#}` back to `{error}` and the
    /// `converted.contains("Access is denied")` assertion fails.
    #[test]
    fn provider_error_preserves_the_whole_anyhow_cause_chain() {
        // Unique per process AND per invocation, per the repo's test-log rule.
        // `uuid` is not a direct dependency of this crate, so use the clock.
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or_default();
        let log = std::env::temp_dir().join(format!(
            "ah-fs-snapshots-provider-error-{}-{nanos}.log",
            std::process::id(),
        ));

        // The real shape of these failures: an OS error under two `.context()`
        // layers added inside `mod runtime` / `agentharborfs_client`.
        let root = std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "Access is denied (os error 5)",
        );
        let chained = anyhow::Error::new(root)
            .context("open the AgentHarborFS control socket")
            .context("AgentHarborFsClient::connect");

        let historical = format!("{chained}");
        let converted = provider_error(
            "connect to the AgentHarborFS daemon control socket",
            &chained,
        )
        .to_string();
        std::fs::write(
            &log,
            format!("historical={historical}\nconverted={converted}\n"),
        )
        .expect("create provider_error test log");

        assert!(
            !historical.contains("Access is denied"),
            "`e.to_string()` must still drop the root cause, or this test is \
             not exercising the defect; got {historical:?}; log={}",
            log.display()
        );
        for expected in [
            "connect to the AgentHarborFS daemon control socket",
            "AgentHarborFsClient::connect",
            "open the AgentHarborFS control socket",
            "Access is denied (os error 5)",
        ] {
            assert!(
                converted.contains(expected),
                "provider_error must render `{expected}`; got {converted:?}; log={}",
                log.display()
            );
        }

        // A leaf error must render identically, so routing the bounded
        // `mount_probe` sites through here cannot change their output.
        let leaf = std::io::Error::new(std::io::ErrorKind::NotFound, "nothing here");
        assert_eq!(
            provider_error("probe", &leaf).to_string(),
            format!("Provider error: probe: {leaf}"),
            "wrapping a leaf error must only add the operation name; log={}",
            log.display()
        );
    }
}

/// Resolve a persisted AgentHarborFS endpoint without following its final component.
///
/// Parent aliases are supported because macOS exposes standard locations such
/// as `/tmp` and `/var` through stable system symlinks. The final endpoint must
/// remain a real directory, socket, or control file rather than a redirect.
/// Missing or dangling paths are operational uncertainty: endpoint absence
/// does not prove that the durable snapshot itself is absent.
fn inspect_exact_persisted_path(path: &Path, label: &str) -> Result<std::fs::Metadata> {
    if !path.is_absolute() {
        return Err(Error::provider(format!(
            "AgentHarborFS {label} path must be absolute: {}",
            path.display()
        )));
    }
    if path.components().any(|component| {
        matches!(
            component,
            std::path::Component::CurDir | std::path::Component::ParentDir
        )
    }) {
        return Err(Error::provider(format!(
            "AgentHarborFS {label} path contains a relative traversal component: {}",
            path.display()
        )));
    }

    let parent = path.parent().ok_or_else(|| {
        Error::provider(format!(
            "AgentHarborFS {label} path has no parent directory: {}",
            path.display()
        ))
    })?;
    let canonical_parent = parent.canonicalize().map_err(|error| {
        Error::provider(format!(
            "Cannot resolve AgentHarborFS {label} parent '{}': {error}",
            parent.display()
        ))
    })?;
    let metadata = std::fs::symlink_metadata(path).map_err(|error| {
        Error::provider(format!(
            "AgentHarborFS {label} path '{}' is unavailable; durable snapshot absence cannot be established: {error}",
            path.display()
        ))
    })?;
    if metadata.file_type().is_symlink() {
        return Err(Error::provider(format!(
            "AgentHarborFS {label} path '{}' is a symlink",
            path.display()
        )));
    }
    let canonical_path = path.canonicalize().map_err(|error| {
        Error::provider(format!(
            "Cannot resolve AgentHarborFS {label} path '{}': {error}",
            path.display()
        ))
    })?;
    if canonical_path.parent() != Some(canonical_parent.as_path()) {
        return Err(Error::provider(format!(
            "AgentHarborFS {label} path '{}' does not resolve to its exact final component",
            path.display()
        )));
    }
    Ok(metadata)
}

/// Bound all path operations that may enter a wedged user-mode mount.
fn inspect_exact_persisted_path_bounded(
    path: &Path,
    label: &'static str,
) -> Result<std::fs::Metadata> {
    let owned_path = path.to_path_buf();
    crate::mount_probe::run_bounded(
        "inspect persisted AgentHarborFS endpoint",
        path,
        crate::mount_probe::path_probe_timeout(),
        move || inspect_exact_persisted_path(&owned_path, label),
    )
    .map_err(|error| {
        provider_error(
            "bounded inspection of a persisted AgentHarborFS endpoint",
            error,
        )
    })?
}

/// The roots the interpose shim maps paths with: the workspace, the
/// directory bound over it (`exec_path`), and, for a store-backed session,
/// that directory as the branch view the shim opens declined opens and runs
/// `exec` through (`AgentHarborFS-Persistence.md` § The interpose
/// transport).
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn set_interpose_roots_env(
    harness: &runtime::AgentHarborFsHarness,
    workspace_path: &Path,
    exec_path: &Path,
) {
    std::env::set_var("AGENTHARBORFS_INTERPOSE_WORKSPACE_ROOT", workspace_path);
    std::env::set_var("AGENTHARBORFS_INTERPOSE_BACKSTORE_ROOT", exec_path);
    if harness.branch_view_root().is_some() {
        std::env::set_var("AGENTHARBORFS_INTERPOSE_BRANCH_VIEW", exec_path);
    } else {
        std::env::remove_var("AGENTHARBORFS_INTERPOSE_BRANCH_VIEW");
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn interpose_cleanup_token_for_daemon_token(daemon_token: &str) -> String {
    format!("{AGENTHARBORFS_INTERPOSE_CLEANUP_PREFIX}{daemon_token}")
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn daemon_token_from_interpose_cleanup_token(token: &str) -> Option<&str> {
    token.strip_prefix(AGENTHARBORFS_INTERPOSE_CLEANUP_PREFIX)
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn daemon_cleanup_token_for_interpose_session(token: &str) -> &str {
    daemon_token_from_interpose_cleanup_token(token).unwrap_or(token)
}

#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
fn fuse_cleanup_token(branch_id: &str, mount_root: &Path) -> String {
    format!(
        "{AGENTHARBORFS_FUSE_CLEANUP_PREFIX}{branch_id}:{}",
        mount_root.display()
    )
}

#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
fn fuse_branch_from_cleanup_token(token: &str) -> Option<(&str, &Path)> {
    let payload = token.strip_prefix(AGENTHARBORFS_FUSE_CLEANUP_PREFIX)?;
    let (branch_id, mount_root) = payload.split_once(':')?;
    if branch_id.is_empty() || mount_root.is_empty() {
        return None;
    }
    Some((branch_id, Path::new(mount_root)))
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn cleanup_interpose_branch_from_env(daemon_token: &str) -> Result<()> {
    let socket = std::env::var_os("AGENTHARBORFS_INTERPOSE_SOCKET")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| {
            Error::provider(
                "AGENTHARBORFS_INTERPOSE_SOCKET is required to clean an AgentHarborFS interpose branch \
                 from a fresh process",
            )
        })?;

    runtime::close_interpose_session_at_socket(&socket, daemon_token)
        .map_err(|err| provider_error("AgentHarborFS interpose cleanup via daemon", err))
}

#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
mod interpose_cleanup_token_tests {
    use super::*;

    #[test]
    fn interpose_cleanup_token_round_trips_daemon_token() {
        let daemon_token = "agentharborfs-session:01234567-89ab-cdef-0123-456789abcdef";
        let token = interpose_cleanup_token_for_daemon_token(daemon_token);

        assert_eq!(
            token,
            "agentharborfs:interpose:agentharborfs-session:01234567-89ab-cdef-0123-456789abcdef"
        );
        assert_eq!(
            daemon_token_from_interpose_cleanup_token(&token),
            Some(daemon_token)
        );
    }

    #[test]
    fn interpose_cleanup_rejects_raw_daemon_branch_id() {
        let branch_id = "fedcba9876543210";

        assert_eq!(daemon_token_from_interpose_cleanup_token(branch_id), None);
    }

    #[test]
    fn interpose_cleanup_rejects_process_local_legacy_tokens() {
        assert_eq!(
            daemon_token_from_interpose_cleanup_token("ah_1234_5678_1"),
            None
        );
    }

    #[test]
    fn daemon_cleanup_token_unwraps_interpose_token() {
        assert_eq!(
            daemon_cleanup_token_for_interpose_session(
                "agentharborfs:interpose:agentharborfs-session:abc"
            ),
            "agentharborfs-session:abc"
        );
        assert_eq!(
            daemon_cleanup_token_for_interpose_session("agentharborfs-session:legacy"),
            "agentharborfs-session:legacy"
        );
    }

    #[test]
    fn fuse_cleanup_token_carries_branch_and_mount_for_cross_process_cleanup() {
        let mount_root = Path::new("/run/user/1000/agentharborfs:development");
        let token = fuse_cleanup_token("53b996fc00000002", mount_root);

        assert_eq!(
            token,
            "agentharborfs:fuse:53b996fc00000002:/run/user/1000/agentharborfs:development"
        );
        assert_eq!(
            fuse_branch_from_cleanup_token(&token),
            Some(("53b996fc00000002", mount_root))
        );
        assert_eq!(
            fuse_branch_from_cleanup_token("agentharborfs:fuse::/mount"),
            None
        );
        assert_eq!(fuse_branch_from_cleanup_token("ah_1234_5678_1"), None);
    }

    /// With no FUSE mount containing the path and no ah-fs-snapshots daemon to
    /// bring a host up, AgentHarborFS is unusable and scores 0, so
    /// `--fs-snapshots auto` never selects it. It scored 5 before, which won
    /// whenever every other provider scored 0 (a directory that is not a Git
    /// repository), and the launch then failed instead of falling back.
    #[cfg(target_os = "linux")]
    #[serial_test::serial(agentharborfs_mount_env)]
    #[test]
    fn an_unstartable_host_scores_zero_so_auto_never_selects_it() {
        struct RestoreEnv(&'static str, Option<std::ffi::OsString>);
        impl Drop for RestoreEnv {
            fn drop(&mut self) {
                match &self.1 {
                    Some(v) => std::env::set_var(self.0, v),
                    None => std::env::remove_var(self.0),
                }
            }
        }
        let socket_var = ah_fs_snapshots_daemon::client::DaemonClient::SOCKET_ENV_VAR;
        let _restore = RestoreEnv(socket_var, std::env::var_os(socket_var));
        let dir = tempfile::tempdir().expect("tempdir");
        // A daemon socket path that does not exist: nothing can bring a host up.
        std::env::set_var(socket_var, dir.path().join("no-daemon.sock"));
        let workspace = dir.path().join("workspace");
        std::fs::create_dir(&workspace).expect("workspace");

        let caps = AgentHarborFsProvider::new().detect_capabilities(&workspace);
        assert_eq!(caps.score, 0, "notes: {:?}", caps.notes);
        assert!(
            caps.notes.iter().any(|n| n.contains("daemon is not running")),
            "the reason is reported: {:?}",
            caps.notes
        );
    }

    /// The on-demand mount point is keyed per workspace (so distinct workspaces
    /// never collide on one mount) and stable for a given workspace (so repeated
    /// branch-creates reuse its host); it lies directly beneath the daemon's
    /// per-user root when the daemon names one, and beside the default mount
    /// for an older daemon; an explicit override is honoured verbatim.
    #[cfg(target_os = "linux")]
    #[serial_test::serial(agentharborfs_mount_env)]
    #[test]
    fn on_demand_mount_point_keys_by_workspace_and_honors_override() {
        struct RestoreEnv(Option<std::ffi::OsString>);
        impl Drop for RestoreEnv {
            fn drop(&mut self) {
                match &self.0 {
                    Some(v) => std::env::set_var("AGENTHARBORFS_FUSE_MOUNT_POINT", v),
                    None => std::env::remove_var("AGENTHARBORFS_FUSE_MOUNT_POINT"),
                }
            }
        }
        let _restore = RestoreEnv(std::env::var_os("AGENTHARBORFS_FUSE_MOUNT_POINT"));
        std::env::remove_var("AGENTHARBORFS_FUSE_MOUNT_POINT");

        let base = ah_domain_types::get_default_mount_point();
        let user_root = Path::new("/run/agentharborfsd-users/1000");
        let w1 = Path::new("/home/u/project-one");
        let w2 = Path::new("/home/u/project-two");

        for root in [Some(user_root), None] {
            assert_ne!(
                on_demand_mount_point_in(root, w1),
                on_demand_mount_point_in(root, w2),
                "distinct workspaces must get distinct mount points"
            );
            assert_eq!(
                on_demand_mount_point_in(root, w1),
                on_demand_mount_point_in(root, w1),
                "a workspace's mount point must be stable"
            );
            assert_ne!(
                on_demand_mount_point_in(root, w1),
                base,
                "a per-workspace mount must differ from the bare default"
            );
            let name = on_demand_mount_point_in(root, w1)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            assert!(
                name.starts_with("agentharborfs-"),
                "the daemon's orphan reaper recognises the name: {name}"
            );
        }
        assert_eq!(
            on_demand_mount_point_in(Some(user_root), w1).parent(),
            Some(user_root),
            "a mount point lies directly beneath the per-user root"
        );
        assert_eq!(
            on_demand_mount_point_in(None, w1).parent(),
            base.parent(),
            "an older daemon keeps the pre-containment mount point"
        );

        let explicit = Path::new("/run/user/1000/custom-mount");
        std::env::set_var("AGENTHARBORFS_FUSE_MOUNT_POINT", explicit);
        for root in [Some(user_root), None] {
            assert_eq!(
                on_demand_mount_point_in(root, w1),
                explicit,
                "an explicit override is honoured verbatim"
            );
        }
    }
}

/// Best-effort in-sandbox interpose snapshot path.
///
/// The inner `ah agent fs snapshot` invocation runs in a process whose
/// AgentHarborFsProvider state is empty (the outer sandbox launcher's session table
/// lives in a different process). The sandbox exports `AGENTHARBORFS_INTERPOSE_SOCKET`
/// and `AGENTHARBORFS_BRANCH_ID` so the inner process can connect to the same daemon
/// and snapshot the right branch without needing the launcher's session record.
///
/// Returns `Ok(Some(snapshot))` on success, `Ok(None)` if no interpose env is
/// configured (caller should fall through to the original "unknown token"
/// error), or `Err(...)` on a real connection / snapshot failure.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn try_snapshot_via_interpose_env(
    exec_path: &std::path::Path,
    label: Option<&str>,
) -> Result<Option<SnapshotRef>> {
    let socket = std::env::var_os("AGENTHARBORFS_INTERPOSE_SOCKET").map(std::path::PathBuf::from);
    let Some(socket_path) = socket else {
        return Ok(None);
    };
    if !socket_path.exists() {
        return Ok(None);
    }
    let branch_id = std::env::var("AGENTHARBORFS_BRANCH_ID").ok();

    let runtime_dir = std::env::var_os("AGENTHARBORFS_INTERPOSE_RUNTIME_DIR")
        .map(std::path::PathBuf::from)
        .or_else(|| socket_path.parent().map(std::path::PathBuf::from));

    let harness = runtime::AgentHarborFsHarness::connect_to_active_socket(
        &socket_path,
        exec_path,
        runtime_dir.as_deref(),
    )
    .map_err(|e| provider_error("connect to the active AgentHarborFS interpose daemon", e))?;
    let mut client = harness
        .connect()
        .map_err(|e| provider_error("connect to the AgentHarborFS daemon control socket", e))?;
    // A process bound to the branch snapshots its own branch (no id: the
    // daemon takes its binding). A host process taking a snapshot of a
    // recorded interpose branch (`ah snapshot create --branch B`) is not
    // bound, and with no id would capture the daemon's default branch, the
    // baseline: it names the branch.
    let named = (!inside_interpose_branch()).then(|| branch_id.clone()).flatten();
    let snapshot = client
        .snapshot_create(label.map(|s| s.to_string()), named)
        .map_err(|e| provider_error("AgentHarborFS snapshot_create via the interpose daemon", e))?;

    let mut meta = HashMap::new();
    if let Some(b) = branch_id.as_deref() {
        meta.insert(META_BRANCH_ID.into(), b.into());
    }
    meta.insert(META_SOCKET_PATH.into(), socket_path.display().to_string());
    meta.insert(META_SNAPSHOT_ID.into(), snapshot.id.clone());
    meta.insert(META_WORKSPACE_PATH.into(), exec_path.display().to_string());
    if let Some(vfs_path) = compute_vfs_relative_path(exec_path) {
        meta.insert(META_EXPORT_SCOPE.into(), vfs_path);
    }

    Ok(Some(SnapshotRef {
        id: snapshot.id,
        label: snapshot.name,
        provider: SnapshotProviderKind::AgentHarborFs,
        meta,
    }))
}

/// In-sandbox FUSE-mode fallback for `ah agent fs snapshot`.
///
/// Mirrors `try_snapshot_via_interpose_env` for the FUSE backend.  The
/// inner `ah agent fs snapshot` runs in a fresh process whose
/// `AgentHarborFsProvider` state is empty — looking up `ws.cleanup_token` in
/// the session table misses and the call would fail with
/// "Unknown AgentHarborFS workspace cleanup token".
///
/// Discovery walks up from `exec_path` looking for an `.agentharborfs/control`
/// file (the FUSE control endpoint).  When found, connect via
/// `fuse::ControlClient` and take the snapshot directly through that
/// channel — no session bookkeeping required, the inner process is
/// short-lived.
///
/// Returns `Ok(Some(snapshot))` when discovery + snapshot creation
/// succeed, `Ok(None)` when no FUSE mount is reachable from
/// `exec_path` (caller falls through to the original "unknown token"
/// error path), or `Err(...)` on a real connection / snapshot failure.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn try_snapshot_via_fuse_env(
    exec_path: &std::path::Path,
    label: Option<&str>,
) -> Result<Option<SnapshotRef>> {
    // Walk up from exec_path looking for .agentharborfs/control. Stop at the
    // filesystem root.
    let mut cursor: Option<&std::path::Path> = Some(exec_path);
    let mut mount_root: Option<std::path::PathBuf> = None;
    let mut control_path: Option<std::path::PathBuf> = None;
    while let Some(dir) = cursor {
        let candidate = dir.join(".agentharborfs").join("control");
        if candidate.exists() {
            mount_root = Some(dir.to_path_buf());
            control_path = Some(candidate);
            break;
        }
        cursor = dir.parent();
    }
    let (Some(mount_root), Some(control_path)) = (mount_root, control_path) else {
        return Ok(None);
    };

    let control = match fuse::ControlClient::new(control_path) {
        Ok(c) => c,
        Err(_) => return Ok(None),
    };

    // Branch id is set by the outer sandbox launcher when it bound the
    // session to a specific branch. When absent, snapshot the branch whose
    // directory holds the workspace (`<mount>/branches/<id>/…`, the path a
    // snapshot of a recorded branch names), else the default branch — same
    // fallback the launcher uses.
    let branch_id = std::env::var("AGENTHARBORFS_BRANCH_ID")
        .ok()
        .or_else(|| enclosing_branch_of_workspace(&mount_root, exec_path));

    let snapshot = control
        .snapshot_create(label, branch_id.as_deref())
        .map_err(|e| Error::provider(format!("FUSE snapshot_create failed: {}", e)))?;

    let mut meta = HashMap::new();
    if let Some(b) = branch_id.as_deref() {
        meta.insert(META_BRANCH_ID.into(), b.into());
    }
    meta.insert(META_MOUNT_ROOT.into(), mount_root.display().to_string());
    meta.insert(META_WORKSPACE_PATH.into(), exec_path.display().to_string());
    meta.insert(META_SNAPSHOT_ID.into(), snapshot.id.clone());

    Ok(Some(SnapshotRef {
        id: snapshot.id,
        label: snapshot.label,
        provider: SnapshotProviderKind::AgentHarborFs,
        meta,
    }))
}

/// Compute the VFS-relative path for a workspace directory.
///
/// In interpose mode, the daemon's lower_root is set to AGENTHARBORFS_INTERPOSE_REPO_ROOT
/// (or AGENTHARBORFS_REPO_ROOT). The workspace directory is typically a subdirectory
/// within this root. This function computes the VFS path by stripping the
/// repo root prefix.
///
/// Returns None if:
/// - No repo root env var is set
/// - The workspace path is not inside the repo root
///
/// Callers all live behind `#[cfg(any(target_os = "macos", target_os = "linux"))]`
/// (interpose is a POSIX-only path today), so gate the helper the same way to
/// avoid `dead_code` on the Windows build.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn compute_vfs_relative_path(workspace_path: &std::path::Path) -> Option<String> {
    // Try AGENTHARBORFS_INTERPOSE_REPO_ROOT first (set by test harness), then AGENTHARBORFS_REPO_ROOT
    let repo_root = std::env::var("AGENTHARBORFS_INTERPOSE_REPO_ROOT")
        .or_else(|_| std::env::var("AGENTHARBORFS_REPO_ROOT"))
        .ok()?;

    let repo_root_path = std::path::Path::new(&repo_root);

    // Strip the repo root prefix to get the VFS-relative path
    let relative = workspace_path.strip_prefix(repo_root_path).ok()?;

    // Convert to VFS absolute path (starts with /)
    let vfs_path = std::path::Path::new("/").join(relative);
    Some(vfs_path.to_string_lossy().into_owned())
}

#[cfg(target_os = "macos")]
fn interpose_preload_configured() -> bool {
    std::env::var_os(ENV_INTERPOSE_PRELOADED).is_some()
        || std::env::var_os("DYLD_INSERT_LIBRARIES").is_some()
}

#[cfg(target_os = "linux")]
fn interpose_preload_configured() -> bool {
    std::env::var_os(ENV_INTERPOSE_PRELOADED).is_some() || std::env::var_os("LD_PRELOAD").is_some()
}

/// Whether this process runs bound to an AgentHarborFS interpose branch: the
/// interpose shim is preloaded into it (named in `LD_PRELOAD` /
/// `DYLD_INSERT_LIBRARIES`, as `ah branch exec` and `ah sandbox` start a bound
/// process) and the branch it binds to is named
/// (`AGENTHARBORFS_BRANCH_ID`). Its daemon connections are then bound to that
/// branch's scope (`specs/AgentHarborFS/AgentHarborFS-Control-Messages.md`
/// § Bound control channels).
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn inside_interpose_branch() -> bool {
    let preload = if cfg!(target_os = "macos") {
        "DYLD_INSERT_LIBRARIES"
    } else {
        "LD_PRELOAD"
    };
    let shim_preloaded =
        std::env::var(preload).is_ok_and(|value| value.contains("agentharborfs_interpose_shim"));
    shim_preloaded
        && std::env::var_os("AGENTHARBORFS_BRANCH_ID").is_some_and(|value| !value.is_empty())
}

// Phase 1 of Auto-Daemonization.md (Windows): make the per-user AgentHarborFS
// WinFsp mount available to this process, spawning its host if nobody has
// yet.  Phase 2 lifts ownership into `ah daemon serve`'s Windows path so the
// host persists across `ah` invocations under the unified daemon's
// idle-timeout.
//
// ## Ownership
//
// The mount at `%LOCALAPPDATA%\AgentHarbor\agentharborfs` is SHARED: any concurrent
// `ah` process may reuse it the moment its control file appears.  This used to
// be modelled as a process-singleton `OnceLock<WinFspHost>` whose `Drop` killed
// the host — which meant the first `ah.exe` to touch AgentHarborFS owned a resource
// everyone else depended on, and tore it down on exit even while other
// processes were mid-operation on it.  Observed directly: a second sandbox
// reusing the first's host lost the mount when the first exited and leaked its
// branch with `failed to open AgentHarborFS control file …: The system cannot find
// the path specified. (os error 3)`; when the teardown lands *during* the
// host's death the call blocks in the WinFsp driver instead, which is where
// `sandbox_workspace_agentharborfs_windows`'s 720-second nextest timeouts came from.
//
// Ownership is therefore a SHARED, named kill-on-close job
// (`crate::winfsp_mount_lease::SharedMountJob`): every user of the mount holds
// a handle to it, and the kernel terminates the host only when the LAST such
// handle closes — not when whichever process arrived first happens to exit.
//
// Note the job handle, not a `Drop` impl, is what carries the lifetime. `ah`
// parks its mount state in a `static`, and Rust never drops statics; the
// previous "the `Drop` impl on `WinFspHost` terminates the host on process
// exit" comment was untrue — the kernel's handle cleanup was doing that work.
// Handle closure happens on every exit path, so the reap is robust in a way a
// `Drop` could not be.
#[cfg(target_os = "windows")]
fn ensure_process_winfsp_host(workspace_root: &Path) -> anyhow::Result<()> {
    use crate::winfsp_mount_lease::SharedMountJob;
    use std::sync::OnceLock;

    static MOUNT_JOB: OnceLock<std::sync::Mutex<Option<SharedMountJob>>> = OnceLock::new();
    let slot = MOUNT_JOB.get_or_init(|| std::sync::Mutex::new(None));
    let mut guard = slot.lock().expect("WinFsp shared mount job slot poisoned");
    if guard.is_some() {
        return Ok(());
    }

    let mount_point = ah_domain_types::get_default_mount_point();
    let control_path = mount_point.join(".agentharborfs").join("control");

    // Join the shared job BEFORE looking at the mount, so the host cannot be
    // reaped in the window between our check and our use of it.
    let mount_job = SharedMountJob::open(&mount_point)?;

    // The probe is bounded: `Path::exists` on a mount whose host stopped
    // answering never returns (see `crate::mount_probe`).
    if crate::winfsp_host::probe_control_file(&control_path)? {
        *guard = Some(mount_job);
        return Ok(());
    }

    // Cross-process serialization of the *spawn*: when `just test-rust` runs
    // many AgentHarborFS-touching tests concurrently, each test's `ah.exe` reaches
    // this point at nearly the same moment.  The existence check above is
    // racy on its own — two processes can both observe "no host" and try to
    // mount the same per-user path, with one losing to
    // STATUS_OBJECT_NAME_COLLISION (NTSTATUS 0xD0000035) and tearing down the
    // directory the winning process is already mid-mount on.  Hold an
    // exclusive, mount-keyed, time-bounded lock across the re-check and the
    // spawn so only one process is inside the critical section; the first to
    // acquire creates the mount and everyone else sees the control file.
    let spawn_lock = crate::winfsp_mount_lease::acquire_spawn_lock(
        &mount_point,
        crate::winfsp_host::SPAWN_LOCK_TIMEOUT,
    )?;
    if crate::winfsp_host::probe_control_file(&control_path)? {
        *guard = Some(mount_job);
        return Ok(());
    }

    // Pin the host's overlay lower-root to the exact repository the
    // sandbox will overlay.  Deriving it from the host's CWD via
    // `detect_workspace_root` returns the wrong directory when `repo` is a
    // sub-repository nested inside a larger multi-repo workspace (the
    // bench-nim regression: workspace on `D:\...\bench-repos\nim-bootstrap`
    // whose ancestor `D:\ah\dev` holds several sibling VCS roots, so the
    // detector picks `D:\ah\dev` and every in-branch `/koch.nim` read
    // misses).  See `WinFspHost::start_shared_at_default_for_workspace`.
    match crate::winfsp_host::WinFspHost::start_shared_at_default_for_workspace(
        workspace_root,
        &mount_job,
    ) {
        Ok(()) => {}
        // A host that did not take the spawn lock mounted the shared path
        // between the re-check above and our host's mount. The shared mount
        // is reused by design — the probes above would have reused that host
        // had it been one moment earlier — so reuse it rather than fail. (A
        // *dedicated* mount never does this: there another host's mount is
        // never acceptable; see `winfsp_host::MountPointInUse`.)
        Err(error)
            if crate::winfsp_host::is_mount_point_in_use(&error)
                && crate::winfsp_host::probe_control_file(&control_path)? =>
        {
            tracing::warn!(
                mount = %mount_point.display(),
                error = %format!("{error:#}"),
                "another AgentHarborFS WinFsp host claimed the shared mount while this \
                 process was starting one; reusing it"
            );
        }
        Err(error) => return Err(error),
    }
    drop(spawn_lock);
    *guard = Some(mount_job);
    Ok(())
}

/// The on-demand FUSE mount point for `workspace_root`, placed beneath
/// `user_root` (the daemon's per-user root, from `ResolveUserRoot`) or, for a
/// daemon that predates path containment (`None`), beside the default mount
/// [`ah_domain_types::get_default_mount_point`] returns.
///
/// Derived per-workspace so the daemon can serve several on-demand overlays at
/// once — one host per workspace — instead of colliding on a single mount.
/// Repeated branch-creates on the same workspace resolve to the same mount
/// point (and reuse its host); different workspaces get different ones. The
/// name keeps the default mount's `agentharborfs[-<worktree>]` stem, so the
/// daemon's startup reaper still recognises an orphaned one.
///
/// An explicit `AGENTHARBORFS_FUSE_MOUNT_POINT` override names one mount point
/// for the caller's one workspace and is honored verbatim; a current daemon
/// refuses it unless it lies strictly beneath the caller's per-user root.
#[cfg(target_os = "linux")]
fn on_demand_mount_point_in(user_root: Option<&Path>, workspace_root: &Path) -> PathBuf {
    if let Ok(explicit) = std::env::var("AGENTHARBORFS_FUSE_MOUNT_POINT") {
        if !explicit.is_empty() {
            return PathBuf::from(explicit);
        }
    }
    let base = ah_domain_types::get_default_mount_point();
    // Canonicalize so a symlinked or trailing-slash spelling of the same
    // workspace resolves to the same mount point (and reuses its host),
    // matching how `fuse_backstore_matches_workspace` compares roots.
    let canonical =
        std::fs::canonicalize(workspace_root).unwrap_or_else(|_| workspace_root.to_path_buf());
    let suffix = ah_domain_types::path_hash(&canonical);
    let leaf = base
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "agentharborfs".to_string());
    let name = format!("{leaf}-{suffix}");
    match (user_root, base.parent()) {
        // The daemon makes this directory and gives it to the caller; every
        // directory above it is the daemon's (`containment`).
        (Some(root), _) => root.join(name),
        (None, Some(parent)) => parent.join(name),
        (None, None) => PathBuf::from(name),
    }
}

/// The mount point an on-demand FUSE mount of `workspace_root` asks the
/// daemon at `client` for, as `uid:gid` (the identity the mount request
/// names): `<per-user root>/agentharborfs[-<worktree>]-<workspace hash>`.
///
/// The root daemon serves a mount point only strictly beneath the caller's
/// per-user root `<base>/<uid>/` (`specs/Sandboxing/Privileged-Daemon.md`
/// § "Request paths are contained"), so the root is asked for first
/// (`ResolveUserRoot`). A daemon that predates that request also predates
/// containment, and gets the pre-containment mount point beside
/// [`ah_domain_types::get_default_mount_point`]. An explicit
/// `AGENTHARBORFS_FUSE_MOUNT_POINT` is returned verbatim without asking.
#[cfg(target_os = "linux")]
pub fn on_demand_fuse_mount_point(
    client: &ah_fs_snapshots_daemon::client::DaemonClient,
    workspace_root: &Path,
    uid: u32,
    gid: u32,
) -> std::result::Result<PathBuf, ah_fs_snapshots_daemon::client::DaemonError> {
    if std::env::var_os("AGENTHARBORFS_FUSE_MOUNT_POINT").is_some_and(|v| !v.is_empty()) {
        return Ok(on_demand_mount_point_in(None, workspace_root));
    }
    let user_root = client.user_root_if_supported(uid, gid)?;
    Ok(on_demand_mount_point_in(
        user_root.as_deref(),
        workspace_root,
    ))
}

/// Ensure a user-mode AgentHarborFS FUSE host is serving the default mount
/// point on demand, overlaying `workspace_root` as its lower layer, and
/// return the mount root.
///
/// This is the Linux/FUSE analogue of [`ensure_process_winfsp_host`]: on
/// Linux the source repository does **not** need to live inside a
/// pre-existing AgentHarborFS mount
/// (`specs/AgentHarborFS/AgentHarborFS.md` §"Conceptual Model", line 23).
/// When no mount already contains the workspace, the host is launched on
/// demand per `specs/Auto-Daemonization.md` with the requested path as the
/// overlay lower layer; the branch is then presented via the mount's
/// `/branches/<id>/` subtree and the worldview-swap.
///
/// Ownership follows the daemon model, mirroring the Windows shared
/// kill-on-close job: the `ah-fs-snapshots-daemon` supervises the
/// `agentharborfs-fuse-host` process, so the mount outlives this provider
/// call and is shared by concurrent `ah` invocations. The daemon itself is
/// the user/service process the CLI brings up — a worktree-isolated per-user
/// socket in dev mode, the installed service in production
/// (`specs/FS-Snapshots/FS-Snapshots-Overview.md` §"Daemon model"). This
/// provider only *attaches* to it; it never spawns a privileged service of
/// its own, matching the macOS production contract
/// (`macos_daemon_not_running_error`).
///
/// Each workspace gets its own mount point ([`on_demand_fuse_mount_point`]), so the
/// daemon runs one host per workspace concurrently: the fast path reuses the
/// host already overlaying *this* workspace, and a branch-create on a different
/// workspace mounts its own host instead of colliding on a single default
/// mount.
#[cfg(target_os = "linux")]
fn ensure_fuse_host_for_workspace(workspace_root: &Path) -> Result<PathBuf> {
    use ah_fs_snapshots_daemon::client::{
        AgentHarborFsFuseBackstore, AgentHarborFsFuseMountRequest, AgentHarborFsFuseState,
        AgentHarborFsHostFsBackstore, DaemonClient,
    };
    use ah_fs_snapshots_daemon::types::AgentHarborFsMaterializationMode;

    let client = DaemonClient::new();
    if !client.socket_exists() {
        // The daemon is brought up by the CLI (or the installed service), not
        // by this provider — surface an honest, actionable error instead of
        // the misleading "path not inside a mount" message the probe used to
        // emit for every workspace.
        return Err(Error::provider(format!(
            "AgentHarborFS FUSE host unavailable: the ah-fs-snapshots daemon is not \
             running (socket {}). Start it with `just start-ah-fs-snapshots-daemon`, \
             or use --fs-snapshots=zfs or --fs-snapshots=auto.",
            client.socket_path()
        )));
    }

    // Own the overlay files as the caller (or, for a root caller, as the
    // workspace owner), never as the daemon's euid: the daemon may run as root
    // and refuses an identity the caller does not hold. The mount point lies
    // under that identity's per-user root, which the daemon names.
    let (uid, gid) = daemon_mount_identity(workspace_root);
    let mount_point = on_demand_fuse_mount_point(&client, workspace_root, uid, gid)
        .map_err(|e| provider_error("resolve the daemon's per-user root", e))?;
    let control_path = mount_point.join(".agentharborfs").join("control");

    // Reuse an existing host when it already overlays this workspace: repeated
    // branch-creates on the same repo must not remount and disturb live
    // sessions on the shared default mount.
    if control_path.exists() {
        if let Ok(status) =
            client.status_agentharborfs_fuse(mount_point.to_string_lossy().as_bytes())
        {
            if AgentHarborFsFuseState::from_code(status.state) == AgentHarborFsFuseState::Running
                && fuse_backstore_matches_workspace(&status.backstore, workspace_root)
            {
                return Ok(mount_point);
            }
        }
    }

    let request = AgentHarborFsFuseMountRequest {
        mount_point: mount_point.to_string_lossy().into_owned().into_bytes(),
        uid,
        gid,
        allow_other: false,
        allow_root: false,
        // The daemon supervises the host; it must outlive this process, so do
        // not arm the kernel auto-unmount that fires on the last close.
        auto_unmount: false,
        writeback_cache: false,
        mount_timeout_ms: 15_000,
        // Overlay the workspace as the read-through lower layer, NOT as the
        // backstore: the daemon owns a separate per-workspace copy-up
        // backstore (`FsConfig::for_workspace`), so the branch reads the
        // workspace's existing files through the lower layer and copies up on
        // write, instead of writing branch state into the workspace itself.
        backstore: AgentHarborFsFuseBackstore::Overlay(AgentHarborFsHostFsBackstore {
            root: workspace_root.to_string_lossy().into_owned().into_bytes(),
            prefer_native_snapshots: false,
        }),
        materialization_mode: AgentHarborFsMaterializationMode::lazy(),
    };

    client
        .mount_agentharborfs_fuse(request)
        .map_err(|e| provider_error("launch the AgentHarborFS FUSE host on demand", e))?;

    // `mount_agentharborfs_fuse` returns once the supervisor has started the
    // host; wait (bounded) for the control file so the ControlClient open does
    // not race the mount coming up.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    while !control_path.exists() {
        if std::time::Instant::now() >= deadline {
            return Err(Error::provider(format!(
                "AgentHarborFS FUSE host did not expose its control file at {} within 15s",
                control_path.display()
            )));
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }

    Ok(mount_point)
}

/// Whether a daemon-reported FUSE backstore is an on-demand `Overlay` layer
/// rooted at `workspace_root` (compared by canonical path when available).
///
/// The on-demand path mounts with an `Overlay` backstore whose `root` is the
/// workspace (the lower layer); the daemon echoes that request backstore back
/// in the mount status (`fuse_manager`'s `spec.backstore`). A reused host must
/// already overlay *this* workspace, so match on the `Overlay` variant's root.
#[cfg(target_os = "linux")]
fn fuse_backstore_matches_workspace(
    backstore: &ah_fs_snapshots_daemon::client::AgentHarborFsFuseBackstore,
    workspace_root: &Path,
) -> bool {
    use ah_fs_snapshots_daemon::client::AgentHarborFsFuseBackstore;
    let AgentHarborFsFuseBackstore::Overlay(opts) = backstore else {
        return false;
    };
    let Ok(root) = std::str::from_utf8(&opts.root) else {
        return false;
    };
    let root = Path::new(root);
    match (root.canonicalize(), workspace_root.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => root == workspace_root,
    }
}

/// AgentHarborFS operation mode.
///
/// On macOS, AgentHarborFS supports three modes:
/// - **Fuse**: Uses macFUSE kernel extension for true filesystem mounting
/// - **Interpose**: Uses DYLD_INSERT_LIBRARIES to intercept syscalls (no kernel extension needed)
/// - **FSKit**: Uses Apple's native FSKit framework (macOS 15.4+, no kernel extension needed)
///
/// On Linux, only FUSE mode is supported (using libfuse).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AgentHarborFsMode {
    /// Auto-detect the best mode for the platform:
    /// - Linux: FUSE (only option)
    /// - macOS 15.4+ with FSKit extension: FSKit (preferred)
    /// - macOS (other): Interpose (default, no kernel extension needed)
    #[default]
    Auto,
    /// Use FUSE mode (requires libfuse on Linux or macFUSE on macOS)
    Fuse,
    /// Use interpose mode (macOS uses DYLD injection, Windows uses Detours DLL injection)
    Interpose,
    /// Use FSKit mode (macOS 15.4+ only, uses Apple's native filesystem framework).
    ///
    /// FSKit mounts are created in-process without daemon IPC. The mount uses
    /// `mount -F` directly, similar to FUSE standalone mode. Requires the
    /// AgentHarborFS FSKit extension to be installed and activated.
    FSKit,
}

pub struct AgentHarborFsProvider {
    platform: PlatformSupport,
    mode: AgentHarborFsMode,
    _state: Arc<Mutex<AgentHarborFsState>>,
    /// Whether to use kernel-assisted I/O (BumpAllocator backend) in FSKit mode.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    use_bump_allocator: bool,
    /// Size of the sparse backing disk image in megabytes (FSKit mode).
    /// Default: 50 MB. Set from `BackingStorageConfig.sparse_device_size`.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    sparse_device_size_mb: u32,
    /// Per-session `PathPolicyConfig` to attach to every branch this
    /// provider creates.  When `None`, the host's policy applies
    /// (legacy behaviour).  Set by the sandbox at session prep via
    /// [`AgentHarborFsProvider::with_path_policy`].
    path_policy: Option<agentharborfs_core::PathPolicyConfig>,
}

impl AgentHarborFsProvider {
    /// Capture the plain directory `dir` under the interpose or FUSE
    /// transport (`specs/CLI/snapshot.md` § `ah snapshot create`:
    /// `--workspace-path` names a directory; WA3b, a session subset's
    /// baseline).
    ///
    /// An AgentHarborFS snapshot lives in a session, so one is started over
    /// `dir` (a branch of it, holding exactly its content), the branch is
    /// snapshotted, and the session is handed off as `ah branch create`
    /// hands off a branch (it outlives this process). The capture
    /// branch stays, recorded with the snapshot, and is deleted with it
    /// (`delete_snapshot`): deleting it at once would make the snapshot an
    /// orphan, which the daemon releases with its last dependent branch
    /// (WA3b D1), while a baseline must outlive its instances. A later
    /// process branches it through the socket the snapshot records.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn capture_plain_directory(&self, dir: &Path, label: Option<&str>) -> Result<SnapshotRef> {
        let ws = self.prepare_writable_workspace(dir, WorkingCopyMode::CowOverlay)?;
        let snapshot = match self.snapshot_now(&ws, label) {
            Ok(snapshot) => snapshot,
            Err(error) => {
                let _ = self.cleanup(&ws.cleanup_token);
                return Err(error);
            }
        };
        let branch_id = {
            let state = self._state.lock().expect("AgentHarborFS provider state poisoned");
            match state.sessions.get(&ws.cleanup_token) {
                Some(MacOsSession::Interpose(session)) => session.branch_id.clone(),
                Some(MacOsSession::Fuse(session)) => session.branch_id.clone(),
                _ => {
                    return Err(Error::provider(
                        "the directory's capture session is neither an interpose nor a FUSE \
                         session",
                    ));
                }
            }
        };
        self.release_cleanup_ownership(&ws.cleanup_token)?;
        let mut snapshot = snapshot;
        snapshot.meta.insert(META_CAPTURE_BRANCH.into(), branch_id);
        Ok(snapshot)
    }
}

impl AgentHarborFsProvider {
    /// Create a new AgentHarborFsProvider with auto-detected mode.
    pub fn new() -> Self {
        Self::with_mode(AgentHarborFsMode::Auto)
    }

    /// Create a new AgentHarborFsProvider with a specific mode.
    pub fn with_mode(mode: AgentHarborFsMode) -> Self {
        Self {
            platform: PlatformSupport::detect(),
            mode,
            _state: Arc::new(Mutex::new(AgentHarborFsState::default())),
            use_bump_allocator: false,
            sparse_device_size_mb: 50,
            path_policy: None,
        }
    }

    /// Attach a per-session `PathPolicyConfig` to this provider — every
    /// branch it creates will record this policy and consult it on
    /// VFS accesses.  See
    /// `specs/Sandboxing/Local-Sandboxing-on-Windows.md` §5.2.
    pub fn with_path_policy(mut self, policy: agentharborfs_core::PathPolicyConfig) -> Self {
        self.path_policy = Some(policy);
        self
    }

    /// Create a new AgentHarborFsProvider with backing storage configuration.
    ///
    /// # Parameters
    /// - `mode`: The transport mode (Auto, Fuse, FSKit, etc.)
    /// - `use_bump_allocator`: Whether to use BumpAllocator backend for kernel-assisted I/O
    /// - `sparse_device_size_mb`: Size of the sparse backing image in megabytes
    pub fn with_backing_config(
        mode: AgentHarborFsMode,
        use_bump_allocator: bool,
        sparse_device_size_mb: u32,
    ) -> Self {
        Self {
            platform: PlatformSupport::detect(),
            mode,
            _state: Arc::new(Mutex::new(AgentHarborFsState::default())),
            use_bump_allocator,
            sparse_device_size_mb: if sparse_device_size_mb > 0 {
                sparse_device_size_mb
            } else {
                50
            },
            path_policy: None,
        }
    }

    /// Get the configured mode.
    pub fn mode(&self) -> AgentHarborFsMode {
        self.mode
    }

    /// Resolve the effective mode for the current platform.
    ///
    /// - On Linux with Auto: Returns Interpose (default)
    /// - On macOS 15.4+ with FSKit: Returns FSKit (preferred)
    /// - On macOS (other) with Auto: Returns Interpose (default)
    /// - On macOS/Linux with explicit mode: Returns that mode
    #[allow(dead_code)]
    fn effective_mode(&self) -> AgentHarborFsMode {
        match self.mode {
            AgentHarborFsMode::Auto => {
                #[cfg(any(target_os = "linux", target_os = "windows"))]
                {
                    AgentHarborFsMode::Fuse
                }
                #[cfg(target_os = "macos")]
                {
                    if macos_fskit::auto_mode(macos_fskit::unavailable_reason().as_deref())
                        == AgentHarborFsMode::FSKit
                    {
                        tracing::info!("FSKit available: auto-selecting FSKit mode");
                        AgentHarborFsMode::FSKit
                    } else {
                        // FSKit was not auto-selected on a macOS host. The
                        // fallback to interpose is otherwise silent and
                        // indistinguishable from "interpose is the intended
                        // default here" (issue 2026-11-17: silent FSKit
                        // downgrade). Emit a warn that names which condition
                        // failed (version gate vs extension-not-registered) and
                        // its remedy.
                        let reason = macos_fskit::unavailable_reason()
                            .unwrap_or_else(|| "FSKit is unavailable on this host".to_string());
                        tracing::warn!(
                            requested_mode = "Auto",
                            chosen_mode = "Interpose",
                            reason = %reason,
                            "AgentHarborFS Auto downgraded from FSKit to interpose on macOS"
                        );
                        AgentHarborFsMode::Interpose
                    }
                }
                #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
                {
                    AgentHarborFsMode::Fuse // Default fallback
                }
            }
            other => other,
        }
    }

    fn experimental_flag_enabled() -> bool {
        true
    }

    #[allow(dead_code)] // Reserved for future use
    fn unsupported_mode(mode: WorkingCopyMode) -> Result<PreparedWorkspace> {
        Err(Error::provider(format!(
            "AgentHarborFS provider does not support {:?} working-copy mode yet",
            mode
        )))
    }

    // FUSE workspace preparation is available on both Linux and macOS
    // (Windows uses the WinFsp path, not FUSE). Callers of this method all
    // live behind `#[cfg(any(target_os = "macos", target_os = "linux"))]`,
    // so gate the definition the same way to avoid `dead_code`.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn prepare_fuse_workspace(
        &self,
        repo: &Path,
        mode: WorkingCopyMode,
    ) -> Result<PreparedWorkspace> {
        self.prepare_fuse_workspace_impl(repo, mode, None)
    }

    /// Prepare a FUSE workspace, optionally reusing an existing branch.
    ///
    /// If `branch_id` is provided, binds to that branch instead of creating a new one.
    /// This allows files to persist across sandbox invocations.
    ///
    /// On macOS, this requires macFUSE to be installed and a FUSE mount to be active.
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    fn prepare_fuse_workspace_impl(
        &self,
        repo: &Path,
        mode: WorkingCopyMode,
        branch_id: Option<&str>,
    ) -> Result<PreparedWorkspace> {
        let requested_mode = match mode {
            WorkingCopyMode::Isolated | WorkingCopyMode::CowOverlay => WorkingCopyMode::CowOverlay,
            other => return Self::unsupported_mode(other),
        };

        // When the workspace already lives inside an AgentHarborFS mount,
        // attach to it. Otherwise, on Linux, launch the user-mode FUSE host on
        // demand with the workspace overlaid as the read-through lower layer
        // and attach from outside the mount — the source repo does not need to
        // live inside a pre-existing mount (`AgentHarborFS.md:23`).
        // `on_demand` records which path was taken: it changes where the branch
        // content sits (see the `branch_exec_path` computation below).
        let (workspace, on_demand) = match fuse::FuseWorkspace::discover(repo) {
            Ok(ws) => (ws, false),
            Err(discover_err) => {
                #[cfg(target_os = "linux")]
                {
                    tracing::info!(
                        repo = %repo.display(),
                        reason = %discover_err,
                        "no pre-existing AgentHarborFS mount contains the workspace; \
                         launching the FUSE host on demand"
                    );
                    let mount_root = ensure_fuse_host_for_workspace(repo)?;
                    let control_path = mount_root.join(".agentharborfs").join("control");
                    (fuse::FuseWorkspace::from_socket(&control_path, repo)?, true)
                }
                #[cfg(not(target_os = "linux"))]
                {
                    return Err(discover_err);
                }
            }
        };
        let control = workspace.control.clone();

        let (branch_id, current_snapshot) = if let Some(existing_branch_id) = branch_id {
            // Reuse existing branch — access via /branches/<id>/... paths.
            tracing::info!(
                branch_id = %existing_branch_id,
                "Reusing existing AgentHarborFS branch"
            );
            (existing_branch_id.to_string(), None)
        } else {
            // Create a new snapshot of the current state of the branch the
            // workspace is in (the default branch for a workspace outside
            // every branch directory, the enclosing branch for one inside
            // `branches/<id>/`), then create a CoW branch from it. This gives
            // the workspace write isolation: reads fall through to the lower
            // layer while writes go to the branch overlay.
            let enclosing = (!on_demand)
                .then(|| {
                    enclosing_branch_of_workspace(&workspace.mount_root, &workspace.workspace_path)
                })
                .flatten();
            let snapshot = control.snapshot_create(None, enclosing.as_deref())?;
            let branch_name = format!("branch-{}", generate_unique_id());
            let branch = control.branch_create(&snapshot.id, Some(&branch_name))?;
            (branch.id, Some(snapshot.id))
        };

        // In FUSE mode, branches are exposed as directory subtrees under the
        // mount root at `/branches/<branch-id>/`. Path-based resolution in the
        // FUSE adapter routes operations to the correct branch overlay.
        //
        // Where the overlaid content sits inside the branch depends on the
        // lower layer's root, which differs between the two paths:
        //
        // - On-demand: the host is launched with `overlay.lower_root` set to
        //   the workspace itself (`FsConfig::for_workspace`), so the lower
        //   layer's root *is* the workspace and its files read through directly
        //   at the branch root `/branches/<id>/` (verified against a live mount:
        //   `/branches/<id>/README.md`, not a nested workspace-prefix path).
        // - Discovered: the workspace is a sub-path inside a larger pre-existing
        //   mount whose lower layer is rooted higher up, so the content keeps
        //   its drive-shaped `workspace_prefix` sub-path, which
        //   `compute_branch_exec_path` reconstructs under the new branch.
        let branch_exec_path = if on_demand {
            compute_branch_root_exec_path(&workspace.mount_root, &branch_id)
        } else {
            compute_branch_exec_path(&workspace.mount_root, &workspace.workspace_path, &branch_id)
        };

        let cleanup_token = fuse_cleanup_token(&branch_id, &workspace.mount_root);
        let session = FuseSession {
            control,
            cleanup_token: cleanup_token.clone(),
            workspace_path: workspace.workspace_path.clone(),
            mount_root: workspace.mount_root.clone(),
            branch_id: branch_id.clone(),
            current_snapshot: Mutex::new(current_snapshot),
            mode: requested_mode,
            readonly_exports: Vec::new(),
        };

        // Insert session into state - on macOS/Linux, wrap in MacOsSession::Fuse
        #[cfg(target_os = "windows")]
        {
            self._state
                .lock()
                .expect("AgentHarborFS provider state poisoned")
                .sessions
                .insert(cleanup_token.clone(), session);
        }
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            self._state
                .lock()
                .expect("AgentHarborFS provider state poisoned")
                .sessions
                .insert(cleanup_token.clone(), MacOsSession::Fuse(session));
        }

        Ok(PreparedWorkspace {
            exec_path: branch_exec_path,
            working_copy: requested_mode,
            provider: SnapshotProviderKind::AgentHarborFs,
            cleanup_token,
        })
    }

    /// Prepare a writable workspace using an existing branch.
    ///
    /// This allows files to persist across sandbox invocations by reusing
    /// the same branch instead of creating a new one each time.
    pub fn prepare_writable_workspace_with_branch(
        &self,
        repo: &Path,
        mode: WorkingCopyMode,
        branch_id: &str,
    ) -> Result<PreparedWorkspace> {
        tracing::debug!(
            repo = %repo.display(),
            mode = ?mode,
            branch_id = %branch_id,
            "AgentHarborFS prepare_writable_workspace_with_branch invoked"
        );

        if !Self::experimental_flag_enabled() {
            return Err(Error::provider(
                "AgentHarborFS provider is not available on this platform",
            ));
        }

        if !repo.exists() {
            return Err(Error::provider(format!(
                "AgentHarborFS repository path does not exist: {}",
                repo.display()
            )));
        }
        if !repo.is_dir() {
            return Err(Error::provider(format!(
                "AgentHarborFS repository path is not a directory: {}",
                repo.display()
            )));
        }

        match self.platform {
            PlatformSupport::Supported => {}
            PlatformSupport::Unsupported(reason) => {
                return Err(Error::provider(reason));
            }
        }

        #[cfg(any(target_os = "linux", target_os = "windows"))]
        {
            self.prepare_fuse_workspace_impl(repo, mode, Some(branch_id))
        }

        #[cfg(not(any(target_os = "linux", target_os = "windows")))]
        {
            let _ = branch_id;
            Err(Error::provider(
                "Branch reuse is only supported on Linux with FUSE",
            ))
        }
    }
}

impl Default for AgentHarborFsProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for AgentHarborFsProvider {
    fn drop(&mut self) {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            let sessions = match self._state.lock() {
                Ok(mut guard) => {
                    guard.sessions.drain().map(|(_, session)| session).collect::<Vec<_>>()
                }
                Err(err) => {
                    tracing::warn!(
                        error = %err,
                        "AgentHarborFS provider state poisoned during drop; unable to clean remaining sessions"
                    );
                    return;
                }
            };

            for session in sessions {
                if let Err(err) = self.cleanup_macos_session(session) {
                    tracing::warn!(
                        error = %err,
                        "Failed to clean AgentHarborFS session during provider drop"
                    );
                }
            }
        }
    }
}

impl FsSnapshotProvider for AgentHarborFsProvider {
    fn kind(&self) -> SnapshotProviderKind {
        SnapshotProviderKind::AgentHarborFs
    }

    fn detect_capabilities(&self, repo: &Path) -> ProviderCapabilities {
        match self.platform {
            PlatformSupport::Supported => {
                let mut notes = vec![
                    "AgentHarborFS control-plane integration available on this platform".into(),
                ];

                #[cfg(not(any(target_os = "linux", target_os = "windows")))]
                if !Self::experimental_flag_enabled() {
                    // On macOS with FSKit, don't suggest the experimental env var
                    #[cfg(target_os = "macos")]
                    if !macos_fskit::supported() {
                        notes.push(
                            "AgentHarborFS provider is not available on this platform.".into(),
                        );
                    }
                    #[cfg(not(target_os = "macos"))]
                    notes.push("AgentHarborFS provider is not available on this platform.".into());
                }

                let mut score = 0;
                if Self::experimental_flag_enabled() {
                    #[cfg(target_os = "linux")]
                    {
                        match fuse::FuseWorkspace::discover(repo) {
                            Ok(workspace) => {
                                notes.push(format!(
                                    "Detected AgentHarborFS FUSE mount at {}",
                                    workspace.mount_root.display()
                                ));
                                score = 80;
                            }
                            Err(err) => {
                                // No pre-existing mount contains the workspace.
                                // On Linux the host is launched on demand with
                                // the workspace as the overlay lower layer
                                // (`AgentHarborFS.md:23`), so — as on Windows —
                                // a discoverable host infrastructure means
                                // AgentHarborFS is usable, not merely present.
                                // Score it the preferred 80 when the
                                // ah-fs-snapshots daemon is reachable (it owns
                                // the on-demand host), and keep the baseline 5
                                // (below Git's 10) only when nothing can bring a
                                // host up.
                                if ah_fs_snapshots_daemon::client::DaemonClient::new()
                                    .socket_exists()
                                {
                                    notes.push(format!(
                                        "AgentHarborFS FUSE host launchable on demand for {} \
                                         (no pre-existing mount; ah-fs-snapshots daemon reachable)",
                                        repo.display()
                                    ));
                                    score = 80;
                                } else {
                                    notes.push(format!(
                                        "AgentHarborFS FUSE mount unavailable for {} and the \
                                         ah-fs-snapshots daemon is not running ({}); start it with \
                                         `just start-ah-fs-snapshots-daemon` to enable on-demand \
                                         mounts",
                                        repo.display(),
                                        err
                                    ));
                                    // Unusable: nothing can bring a host up, so
                                    // score 0, which `auto` never selects and an
                                    // explicit request refuses with these notes
                                    // (`provider_for_kind`). A non-zero "baseline"
                                    // was selectable whenever every other provider
                                    // scored 0 (a directory that is not a Git
                                    // repository), and the launch then failed
                                    // instead of falling back (FS-Snapshots-
                                    // Overview.md § Provider Selection (Auto):
                                    // "preferred when its host can be brought up
                                    // for the path, and below Git otherwise").
                                    score = 0;
                                }
                            }
                        }
                    }

                    #[cfg(target_os = "windows")]
                    {
                        // On Windows, AgentHarborFS uses WinFsp.  The
                        // `agentharborfs-winfsp-host.exe` is lazy-spawned by
                        // `ensure_process_winfsp_host` on first use,
                        // so we don't need a pre-existing mount to
                        // score AgentHarborFS as the preferred provider —
                        // unlike the Linux path which currently
                        // requires the FUSE mount to already be
                        // discoverable.  Score 80 unconditionally
                        // (matching the FSKit-on-macOS pattern below)
                        // so `--fs-snapshots auto` picks AgentHarborFS by
                        // default on Windows.  The bench-nim run
                        // recorded `sandbox-agentharborfs-fuse` (which on
                        // Windows is the WinFsp path) at ~1.0× of
                        // vanilla — the same overlay-and-isolation
                        // experience as Git/worktree at materially
                        // lower disk usage.  Spec:
                        // `specs/CLI.md` § "Global options"
                        // (`--fs-snapshots`).
                        //
                        // But the lazy spawn only succeeds if the
                        // `agentharborfs-winfsp-host.exe` helper is actually
                        // discoverable for THIS `ah` (beside the installed
                        // `ah.exe`, or in a dev build-output root).  For an
                        // installed `ah` whose bundle did not ship the helper,
                        // branch-create fails at first use — so probe
                        // discoverability here rather than advertise an
                        // unconditional "available", which was a false positive
                        // that contradicted the branch-create failure (issue
                        // 2026-11-08).  Keep it a non-fatal / degraded signal:
                        // AgentHarborFS stays an option, just not the preferred
                        // one, when the host is missing.
                        let _ = repo;
                        match crate::winfsp_host::locate_host_binary() {
                            Ok(host) => {
                                notes.push(format!(
                                    "WinFsp-backed AgentHarborFS available on Windows \
                                     (host binary {}, lazy-spawned on first use)",
                                    host.display()
                                ));
                                score = 80;
                            }
                            Err(err) => {
                                notes.push(format!(
                                    "WinFsp-backed AgentHarborFS degraded: the host helper \
                                     agentharborfs-winfsp-host.exe is not discoverable for this \
                                     ah, so branch-create would fail ({err}). Install an ah \
                                     bundle that ships the host binary beside ah.exe, or build \
                                     it with: cargo build --release -p agentharborfs-winfsp-host"
                                ));
                                // Unusable without its host helper: score 0,
                                // which `auto` never selects (see the Linux
                                // branch above for why not a non-zero baseline).
                                score = 0;
                            }
                        }
                    }

                    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
                    {
                        let _ = repo;
                        score = 70;
                        // Surface which AgentHarborFS transport this macOS host
                        // resolves to, so `ah health` can distinguish a working
                        // FSKit host from one silently downgraded to interpose
                        // (issue 2026-11-17: silent FSKit downgrade). The spec
                        // (CLI-FS-Snapshot-Provider-Selection.md) requires
                        // reporting the notes of every probed provider, and a
                        // detected-but-unusable FSKit is otherwise invisible.
                        #[cfg(target_os = "macos")]
                        match macos_fskit::unavailable_reason() {
                            None => notes.push(
                                "FSKit available on macOS 15.4+ (native Apple framework); \
                                 AgentHarborFS Auto selects FSKit"
                                    .into(),
                            ),
                            Some(reason) => notes.push(format!(
                                "FSKit unavailable: {reason}. AgentHarborFS Auto resolves \
                                 to interpose on this host"
                            )),
                        }
                    }
                } else {
                    // Even without the experimental flag, score FSKit on macOS —
                    // it's production-ready and doesn't need the env var.
                    #[cfg(target_os = "macos")]
                    {
                        if macos_fskit::supported() {
                            notes.push(
                                "FSKit available on macOS 15.4+ (native Apple framework)".into(),
                            );
                            let _ = repo;
                            score = 80;
                        }
                    }
                    #[cfg(not(target_os = "macos"))]
                    {
                        let _ = repo;
                    }
                }

                ProviderCapabilities {
                    kind: self.kind(),
                    score,
                    supports_cow_overlay: true,
                    notes,
                    metadata: HashMap::new(),
                }
            }
            PlatformSupport::Unsupported(reason) => ProviderCapabilities {
                kind: self.kind(),
                score: 0,
                supports_cow_overlay: false,
                notes: vec![reason.to_string()],
                metadata: HashMap::new(),
            },
        }
    }

    #[allow(clippy::needless_return)]
    fn prepare_writable_workspace(
        &self,
        repo: &Path,
        mode: WorkingCopyMode,
    ) -> Result<PreparedWorkspace> {
        tracing::debug!(
            repo = %repo.display(),
            mode = ?mode,
            "AgentHarborFS prepare_writable_workspace invoked"
        );
        if !Self::experimental_flag_enabled() {
            // On macOS with FSKit available, bypass the experimental gate —
            // FSKit is production-ready and doesn't need the env var.
            #[cfg(target_os = "macos")]
            {
                if macos_fskit::supported() {
                    tracing::info!("FSKit available on macOS 15.4+, bypassing experimental gate");
                } else {
                    return Err(Error::provider(
                        "AgentHarborFS provider is not available on this platform",
                    ));
                }
            }
            #[cfg(not(target_os = "macos"))]
            {
                return Err(Error::provider(
                    "AgentHarborFS provider is not available on this platform",
                ));
            }
        }

        if !repo.exists() {
            tracing::debug!(
                repo = %repo.display(),
                "AgentHarborFS prepare_writable_workspace: repository path missing"
            );
            return Err(Error::provider(format!(
                "AgentHarborFS repository path does not exist: {}",
                repo.display()
            )));
        }
        if !repo.is_dir() {
            tracing::debug!(
                repo = %repo.display(),
                "AgentHarborFS prepare_writable_workspace: repository path not a directory"
            );
            return Err(Error::provider(format!(
                "AgentHarborFS repository path is not a directory: {}",
                repo.display()
            )));
        }

        match self.platform {
            PlatformSupport::Supported => {}
            PlatformSupport::Unsupported(reason) => {
                return Err(Error::provider(reason));
            }
        }

        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            // On macOS/Linux, AgentHarborFS can use either FUSE or interpose mode.
            // The mode is determined by the configured AgentHarborFsMode.
            let effective_mode = self.effective_mode();
            tracing::info!(
                mode = ?effective_mode,
                platform = std::env::consts::OS,
                "AgentHarborFS mode selected"
            );

            match effective_mode {
                AgentHarborFsMode::Fuse => {
                    // FUSE mode requested - this requires a FUSE mount
                    // (libfuse on Linux, macFUSE on macOS).
                    tracing::info!("Using AgentHarborFS FUSE mode");
                    match self.prepare_fuse_workspace(repo, mode) {
                        Ok(workspace) => {
                            tracing::info!(
                                workspace = %workspace.exec_path.display(),
                                "Successfully prepared AgentHarborFS FUSE workspace"
                            );
                            return Ok(workspace);
                        }
                        Err(e) => {
                            // FUSE was explicitly requested but failed - don't fall back
                            return Err(Error::provider(format!(
                                "AgentHarborFS FUSE mode failed (explicitly requested): {}",
                                e
                            )));
                        }
                    }
                }
                #[cfg(target_os = "macos")]
                AgentHarborFsMode::FSKit => {
                    // FSKit mode - uses Apple's native FSKit framework (macOS 15.4+).
                    // Unlike FUSE and Interpose, FSKit mounts are created in-process
                    // without daemon IPC or socket discovery.
                    let was_auto_selected = matches!(self.mode, AgentHarborFsMode::Auto);
                    tracing::info!(auto_selected = was_auto_selected, "Using macOS FSKit mode");
                    match self.prepare_fskit_workspace(repo, mode) {
                        Ok(workspace) => {
                            tracing::info!(
                                workspace = %workspace.exec_path.display(),
                                "Successfully prepared macOS FSKit workspace"
                            );
                            return Ok(workspace);
                        }
                        Err(e) => {
                            if was_auto_selected {
                                // FSKit was auto-selected based on platform detection but
                                // failed (e.g., extension registered but not fully functional,
                                // or tokio runtime conflict). Fall back to Interpose mode.
                                tracing::warn!(
                                    error = %e,
                                    "FSKit auto-selected but failed, falling back to Interpose mode"
                                );
                                // Fall through to Interpose mode below
                            } else {
                                return Err(Error::provider(format!(
                                    "AgentHarborFS FSKit mode failed (explicitly requested): {}",
                                    e
                                )));
                            }
                        }
                    }
                }
                #[cfg(not(target_os = "macos"))]
                AgentHarborFsMode::FSKit => {
                    return Err(Error::provider(
                        "AgentHarborFS FSKit mode is only supported on macOS 15.4+",
                    ));
                }
                AgentHarborFsMode::Auto | AgentHarborFsMode::Interpose => {
                    // Use interpose mode (the default on macOS; also available
                    // on Linux via library injection).
                    tracing::info!("Using AgentHarborFS interpose mode");
                }
            }

            // Use interpose mode
            let requested_mode = match mode {
                WorkingCopyMode::Isolated | WorkingCopyMode::CowOverlay => {
                    WorkingCopyMode::CowOverlay
                }
                other => return Self::unsupported_mode(other),
            };

            // Try to connect to an existing AgentHarborFS daemon instead of spawning a new one.
            // The daemon is expected to be running via `just start-ah-fs-snapshots-daemon`.
            // Check these locations in order:
            // 1. AGENTHARBORFS_INTERPOSE_SOCKET env var (set by the daemon or test harness)
            // 2. Default location: ~/Library/Caches/agent-harbor/run/agentharborfs-interpose/agentharborfs.sock
            // 3. Fall back to spawning a new daemon only as a last resort
            let harness = {
                // First, check if AGENTHARBORFS_INTERPOSE_SOCKET is already set
                if let Ok(socket_path) = std::env::var("AGENTHARBORFS_INTERPOSE_SOCKET") {
                    let socket = PathBuf::from(&socket_path);
                    if socket.exists() {
                        tracing::info!(
                            socket = %socket.display(),
                            "Connecting to existing AgentHarborFS daemon via AGENTHARBORFS_INTERPOSE_SOCKET"
                        );
                        let harness_result = if interpose_preload_configured() {
                            runtime::AgentHarborFsHarness::connect_to_active_socket(
                                &socket, repo, None,
                            )
                        } else {
                            runtime::AgentHarborFsHarness::connect_to_socket(&socket, repo, None)
                        };
                        match harness_result {
                            Ok(h) => Some(h),
                            Err(e) => {
                                tracing::warn!(
                                    socket = %socket.display(),
                                    error = %e,
                                    "Failed to connect to daemon at AGENTHARBORFS_INTERPOSE_SOCKET"
                                );
                                None
                            }
                        }
                    } else {
                        tracing::debug!(
                            socket = %socket.display(),
                            "AGENTHARBORFS_INTERPOSE_SOCKET set but socket does not exist"
                        );
                        None
                    }
                } else {
                    None
                }
            };

            // In a devcontainer the entrypoint's daemon is the branch provider
            // (Devcontainer-Design.md § Requirements on a devcontainer
            // definition, item 5). When it does not answer, report why
            // instead of starting a daemon of our own: the entrypoint
            // restarts it, and after giving up it records the reason.
            if harness.is_none() && crate::devcontainer_daemon::marked_devcontainer() {
                if let Some(state) = crate::devcontainer_daemon::DevcontainerDaemonState::from_env()
                {
                    return Err(Error::provider(state.unavailable_message()));
                }
            }

            // If no harness yet, try to query the ah-fs-snapshots-daemon for the interpose socket
            let harness = harness.or_else(|| {
                // First, determine the daemon socket path
                let daemon_socket = std::env::var("AH_FS_SNAPSHOTS_DAEMON_SOCKET")
                    .ok()
                    .map(PathBuf::from)
                    .or_else(|| {
                        Some(ah_domain_types::get_default_socket_path())
                    });

                if let Some(daemon_socket) = daemon_socket {
                    if daemon_socket.exists() {
                        tracing::info!(
                            daemon_socket = %daemon_socket.display(),
                            "Querying ah-fs-snapshots-daemon for interpose status"
                        );
                        // Query the daemon for the interpose status to get the agentharborfs socket.
                        // Only reuse a running session when the supervised daemon is already
                        // mounted on this repo. Otherwise ask the supervisor to mount `repo`
                        // below; connecting to a socket for a different lower dir makes the
                        // sandbox see the previous consumer's workspace.
                        {
                            let client = ah_fs_snapshots_daemon::client::DaemonClient::with_socket_path(&daemon_socket);
                            if let Ok(status) = client.status_agentharborfs_interpose() {
                                let status_repo =
                                    PathBuf::from(String::from_utf8_lossy(&status.repo_root).into_owned());
                                let same_repo = status_repo.canonicalize().ok()
                                    == repo.canonicalize().ok();
                                if same_repo {
                                    let socket_path = String::from_utf8_lossy(&status.socket_path);
                                    let socket = PathBuf::from(socket_path.as_ref());
                                    if socket.exists() {
                                    tracing::info!(
                                        socket = %socket.display(),
                                        "Connecting to existing AgentHarborFS daemon via daemon interpose status"
                                    );
                                    match runtime::AgentHarborFsHarness::connect_to_socket(&socket, repo, None) {
                                        Ok(h) => {
                                            h.set_backstore_root_from_bytes(&status.backstore_root);
                                            h.set_branch_view_root_from_bytes(&status.branch_view_root);
                                            return Some(h);
                                        }
                                        Err(e) => {
                                            tracing::warn!(
                                                socket = %socket.display(),
                                                error = %e,
                                                "Failed to connect to daemon from interpose status"
                                            );
                                        }
                                    }
                                    } else {
                                    tracing::debug!(
                                        socket = %socket.display(),
                                        "Interpose socket from daemon status does not exist"
                                    );
                                    }
                                } else if !status.repo_root.is_empty() {
                                    tracing::info!(
                                        daemon_repo = %status_repo.display(),
                                        requested_repo = %repo.display(),
                                        "Supervised AgentHarborFS interpose daemon is mounted for a different repo; requesting replacement"
                                    );
                                }
                            } else {
                                tracing::debug!("Daemon returned no interpose status (not mounted?)");
                            }
                        }
                    }
                }
                None
            });

            // If still no harness, fall back to spawning a new daemon
            let harness = match harness {
                Some(h) => h,
                None => {
                    // On macOS in PRODUCTION the privileged daemon is an
                    // installed launchd service (see `macos_daemon_not_running_error`
                    // and the spec it cites); Agent Harbor must not try to spawn it
                    // on demand — a non-root user cannot bind the root-owned
                    // `/var/run/agent-harbor/` socket, which is the opaque
                    // supervisor-spawn failure this replaces. In dev mode the
                    // daemon serves a per-user socket (`~/Library/Caches/agent-harbor/run/…`)
                    // that `AgentHarborFsHarness::start` can bring up, so guard only
                    // in production: `DaemonPaths` resolves the socket by
                    // `dev_mode_applies()` and honours the socket override, so use the
                    // resolved path and do not fire in dev mode.
                    #[cfg(target_os = "macos")]
                    {
                        if !ah_domain_types::workspace::dev_mode_applies() {
                            let system_socket =
                                ah_domain_types::workspace::DaemonPaths::default().socket_path();
                            if !system_socket.exists() {
                                return Err(macos_daemon_not_running_error(&system_socket));
                            }
                        }
                    }
                    tracing::info!("No existing AgentHarborFS daemon found, spawning new daemon");
                    runtime::AgentHarborFsHarness::start(repo)
                        .map_err(|e| provider_error("start a new AgentHarborFS daemon", e))?
                }
            };

            self.prepare_agentharborfs_workspace(harness, repo, requested_mode)
        }

        #[cfg(target_os = "windows")]
        {
            // Windows has two AgentHarborFS transports, and until now this
            // block ran for **both** without ever reading `self.mode`: the
            // mode-dispatch above is gated to
            // `#[cfg(any(target_os = "macos", target_os = "linux"))]`, so
            // `--fs-snapshots agentharborfs-interpose` produced a
            // `PreparedWorkspace` identical in shape to `--fs-snapshots
            // agentharborfs`. That is the root defect behind "interpose mode
            // is not a clean instrument" in
            // `docs/AgentHarborFS-Overhead-Research-Log.md` (2026-09-16): an
            // interpose session unconditionally mounted a WinFsp volume and
            // pointed the workspace's whole drive letter at it, so 76 % of
            // adapter time in an interpose session went to
            // `BranchPassthrough` — host objects the sandbox had already
            // decided not to mediate.
            //
            // Windows now dispatches on the effective mode exactly as
            // macOS/Linux do. `Auto` resolves to `Fuse` on Windows (see
            // `effective_mode`), which is the WinFsp transport — the one
            // that ships to end users, per
            // `specs/Sandboxing/Local-Sandboxing-on-Windows.md`
            // § 1.1 and `crates/ah-cli/src/tui.rs:126-128`.
            let effective_mode = self.effective_mode();
            tracing::info!(
                requested_mode = ?self.mode,
                mode = ?effective_mode,
                platform = "windows",
                "AgentHarborFS mode selected"
            );

            return match effective_mode {
                // The shipping transport. `Auto` lands here too.
                AgentHarborFsMode::Auto | AgentHarborFsMode::Fuse => {
                    self.prepare_windows_winfsp_workspace(repo, mode)
                }
                AgentHarborFsMode::Interpose => {
                    self.prepare_windows_interpose_workspace(repo, mode)
                }
                AgentHarborFsMode::FSKit => Err(Error::provider(
                    "AgentHarborFS FSKit mode is only supported on macOS 15.4+",
                )),
            };
        }

        #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
        {
            let _ = repo;
            let _ = mode;
            Err(Error::provider(
                "AgentHarborFS provider is not compiled for this platform",
            ))
        }
    }

    #[allow(clippy::needless_return)]
    fn snapshot_now(&self, ws: &PreparedWorkspace, label: Option<&str>) -> Result<SnapshotRef> {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            let state_guard = self._state.lock().expect("AgentHarborFS provider state poisoned");
            let session = match state_guard.sessions.get(&ws.cleanup_token) {
                Some(s) => s,
                None => {
                    // In-sandbox fallback for interpose mode: the inner
                    // `ah agent fs snapshot` runs in a fresh process whose
                    // AgentHarborFsProvider state is empty. The outer sandbox
                    // launcher exports AGENTHARBORFS_INTERPOSE_SOCKET +
                    // AGENTHARBORFS_BRANCH_ID, which is enough to talk to the
                    // existing daemon. Connect on-the-fly and emit the
                    // snapshot through that direct channel — no session
                    // bookkeeping required, since the inner process won't
                    // outlive the snapshot call.
                    drop(state_guard);
                    if let Some(snap) = try_snapshot_via_interpose_env(&ws.exec_path, label)? {
                        return Ok(snap);
                    }
                    if let Some(snap) = try_snapshot_via_fuse_env(&ws.exec_path, label)? {
                        return Ok(snap);
                    }
                    // A plain directory (`ah snapshot create --workspace-path
                    // <dir>` with no session of this process behind it):
                    // capture it through a session of its own.
                    if ws.cleanup_token.is_empty()
                        && matches!(
                            self.effective_mode(),
                            AgentHarborFsMode::Interpose | AgentHarborFsMode::Fuse
                        )
                    {
                        return self.capture_plain_directory(&ws.exec_path, label);
                    }
                    return Err(Error::provider(format!(
                        "Unknown AgentHarborFS workspace cleanup token: {}",
                        ws.cleanup_token
                    )));
                }
            };

            match session {
                MacOsSession::Interpose(interpose_session) => {
                    let harness = interpose_session.harness.clone();
                    let cleanup_token = interpose_session.cleanup_token.clone();
                    let branch_id = interpose_session.branch_id.clone();
                    drop(state_guard);

                    let mut client = harness.connect().map_err(|e| {
                        provider_error("connect to the AgentHarborFS daemon control socket", e)
                    })?;
                    // Snapshot the session's branch by id, as the FUSE arm
                    // below does: with no id the daemon snapshots the
                    // caller's own branch, and this launcher is not
                    // necessarily bound to the session's.
                    let snapshot = client
                        .snapshot_create(label.map(|s| s.to_string()), Some(branch_id.clone()))
                        .map_err(|e| provider_error("AgentHarborFS snapshot_create", e))?;

                    // Update session's latest snapshot.
                    if let Some(MacOsSession::Interpose(state_session)) = self
                        ._state
                        .lock()
                        .expect("AgentHarborFS provider state poisoned")
                        .sessions
                        .get(&ws.cleanup_token)
                    {
                        *state_session
                            .current_snapshot
                            .lock()
                            .expect("AgentHarborFS session snapshot state poisoned") =
                            Some(snapshot.id.clone());
                    }

                    let mut meta = HashMap::new();
                    meta.insert(META_SESSION_TOKEN.into(), cleanup_token.clone());
                    meta.insert(META_BRANCH_ID.into(), branch_id);
                    meta.insert(
                        META_SOCKET_PATH.into(),
                        harness.socket_path().display().to_string(),
                    );
                    // The workspace the snapshot is of, which a later process
                    // branches it at (`branch_from_snapshot` through the
                    // recorded socket), as the env-bound path records it.
                    meta.insert(
                        META_WORKSPACE_PATH.into(),
                        ws.exec_path.display().to_string(),
                    );
                    meta.insert(META_SNAPSHOT_ID.into(), snapshot.id.clone());

                    // Compute export scope: the VFS-relative path to the workspace.
                    // This allows mount_readonly to export only the workspace subtree
                    // instead of the entire repo, which is much faster.
                    if let Some(vfs_path) = compute_vfs_relative_path(&ws.exec_path) {
                        meta.insert(META_EXPORT_SCOPE.into(), vfs_path);
                    }

                    Ok(SnapshotRef {
                        id: snapshot.id,
                        label: snapshot.name,
                        provider: SnapshotProviderKind::AgentHarborFs,
                        meta,
                    })
                }
                MacOsSession::Fuse(fuse_session) => {
                    let control = fuse_session.control.clone();
                    let branch_id = fuse_session.branch_id.clone();
                    let mount_root = fuse_session.mount_root.clone();
                    let workspace_path = fuse_session.workspace_path.clone();
                    drop(state_guard);

                    // Snapshot the specific branch where the workspace lives,
                    // not the default branch.
                    let snapshot = control.snapshot_create(label, Some(&branch_id))?;

                    if let Some(MacOsSession::Fuse(session)) = self
                        ._state
                        .lock()
                        .expect("AgentHarborFS provider state poisoned")
                        .sessions
                        .get(&ws.cleanup_token)
                    {
                        *session
                            .current_snapshot
                            .lock()
                            .expect("AgentHarborFS session snapshot state poisoned") =
                            Some(snapshot.id.clone());
                    }

                    let mut meta = HashMap::new();
                    meta.insert(META_SESSION_TOKEN.into(), ws.cleanup_token.clone());
                    meta.insert(META_BRANCH_ID.into(), branch_id);
                    meta.insert(META_SNAPSHOT_ID.into(), snapshot.id.clone());
                    meta.insert(META_MOUNT_ROOT.into(), mount_root.display().to_string());
                    meta.insert(
                        META_WORKSPACE_PATH.into(),
                        workspace_path.display().to_string(),
                    );

                    return Ok(SnapshotRef {
                        id: snapshot.id,
                        label: snapshot.label,
                        provider: SnapshotProviderKind::AgentHarborFs,
                        meta,
                    });
                }
                #[cfg(target_os = "macos")]
                MacOsSession::FSKit(fskit_session) => {
                    let control = fskit_session.control.clone();
                    let cleanup_token = fskit_session.cleanup_token.clone();
                    let branch_id = fskit_session.branch_id.clone();
                    drop(state_guard);

                    let snapshot = control.snapshot_create(label, Some(&branch_id))?;

                    if let Some(MacOsSession::FSKit(session)) = self
                        ._state
                        .lock()
                        .expect("AgentHarborFS provider state poisoned")
                        .sessions
                        .get(&cleanup_token)
                    {
                        *session
                            .current_snapshot
                            .lock()
                            .expect("FSKit session snapshot state poisoned") =
                            Some(snapshot.id.clone());
                    }

                    let mut meta = HashMap::new();
                    meta.insert(META_SESSION_TOKEN.into(), cleanup_token);
                    meta.insert(META_BRANCH_ID.into(), branch_id);
                    meta.insert(META_SNAPSHOT_ID.into(), snapshot.id.clone());

                    return Ok(SnapshotRef {
                        id: snapshot.id,
                        label: snapshot.label,
                        provider: SnapshotProviderKind::AgentHarborFs,
                        meta,
                    });
                }
            }
        }

        #[cfg(target_os = "windows")]
        {
            let (control, branch_id, mount_root, workspace_path) = {
                let state_guard =
                    self._state.lock().expect("AgentHarborFS provider state poisoned");
                let session = state_guard.sessions.get(&ws.cleanup_token).ok_or_else(|| {
                    Error::provider(format!(
                        "Unknown AgentHarborFS workspace cleanup token: {}",
                        ws.cleanup_token
                    ))
                })?;
                (
                    session.control.clone(),
                    session.branch_id.clone(),
                    session.mount_root.clone(),
                    session.workspace_path.clone(),
                )
            };

            // Snapshot the specific branch where the workspace lives,
            // not the default branch.
            let snapshot = control.snapshot_create(label, Some(&branch_id))?;

            if let Some(session) = self
                ._state
                .lock()
                .expect("AgentHarborFS provider state poisoned")
                .sessions
                .get(&ws.cleanup_token)
            {
                *session
                    .current_snapshot
                    .lock()
                    .expect("AgentHarborFS session snapshot state poisoned") =
                    Some(snapshot.id.clone());
            }

            let mut meta = HashMap::new();
            meta.insert(META_SESSION_TOKEN.into(), ws.cleanup_token.clone());
            meta.insert(META_BRANCH_ID.into(), branch_id);
            meta.insert(META_SNAPSHOT_ID.into(), snapshot.id.clone());
            // Persist connection info so branch_from_snapshot can work after
            // the in-memory session is cleaned up.
            meta.insert(META_MOUNT_ROOT.into(), mount_root.display().to_string());
            meta.insert(
                META_WORKSPACE_PATH.into(),
                workspace_path.display().to_string(),
            );

            return Ok(SnapshotRef {
                id: snapshot.id,
                label: snapshot.label,
                provider: SnapshotProviderKind::AgentHarborFs,
                meta,
            });
        }

        #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
        {
            let _ = ws;
            let _ = label;
            Err(Error::provider(
                "AgentHarborFS provider is not compiled for this platform",
            ))
        }
    }

    fn snapshot_presence(&self, snap: &SnapshotRef) -> Result<SnapshotPresence> {
        if snap.provider != SnapshotProviderKind::AgentHarborFs {
            return Err(Error::provider(format!(
                "AgentHarborFS presence check received a {:?} snapshot",
                snap.provider
            )));
        }
        if snap.id.is_empty() || snap.id.trim() != snap.id {
            return Err(Error::provider(
                "AgentHarborFS snapshot has an invalid snapshot id",
            ));
        }
        let persisted_snapshot_id = snap.meta.get(META_SNAPSHOT_ID).ok_or_else(|| {
            Error::provider(format!(
                "AgentHarborFS snapshot {} lacks exact snapshot metadata",
                snap.id
            ))
        })?;
        if persisted_snapshot_id != &snap.id {
            return Err(Error::provider(format!(
                "AgentHarborFS snapshot id {} conflicts with persisted snapshot id {}",
                snap.id, persisted_snapshot_id
            )));
        }
        for key in [META_SESSION_TOKEN, META_BRANCH_ID] {
            if snap
                .meta
                .get(key)
                .is_some_and(|value| value.is_empty() || value.trim() != value)
            {
                return Err(Error::provider(format!(
                    "AgentHarborFS snapshot {} has malformed {key} metadata",
                    snap.id
                )));
            }
        }

        #[cfg(any(target_os = "macos", target_os = "linux"))]
        if let Some(socket_path) = snap.meta.get(META_SOCKET_PATH) {
            use std::os::unix::fs::FileTypeExt;

            if snap.meta.contains_key(META_MOUNT_ROOT) {
                return Err(Error::provider(format!(
                    "AgentHarborFS snapshot {} has conflicting interpose and mount control metadata",
                    snap.id
                )));
            }
            if socket_path.is_empty() || socket_path.trim() != socket_path {
                return Err(Error::provider(format!(
                    "AgentHarborFS snapshot {} has a malformed control socket path",
                    snap.id
                )));
            }
            let socket_path = PathBuf::from(socket_path);
            let metadata = inspect_exact_persisted_path_bounded(&socket_path, "control socket")?;
            if !metadata.file_type().is_socket() {
                return Err(Error::provider(format!(
                    "AgentHarborFS control socket '{}' is not the exact persisted socket",
                    socket_path.display()
                )));
            }
            let snapshot_ids = runtime::snapshot_ids_at_socket(&socket_path).map_err(|error| {
                provider_error(
                    &format!(
                        "AgentHarborFS snapshot_list via persisted socket '{}'",
                        socket_path.display()
                    ),
                    error,
                )
            })?;
            return Ok(if snapshot_ids.iter().any(|id| id == &snap.id) {
                SnapshotPresence::Present
            } else {
                SnapshotPresence::Missing
            });
        }

        #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
        if let Some(mount_root) = snap.meta.get(META_MOUNT_ROOT) {
            if mount_root.is_empty() || mount_root.trim() != mount_root {
                return Err(Error::provider(format!(
                    "AgentHarborFS snapshot {} has a malformed mount root",
                    snap.id
                )));
            }
            let mount_root = PathBuf::from(mount_root);
            let metadata = inspect_exact_persisted_path_bounded(&mount_root, "mount root")?;
            if !metadata.is_dir() {
                return Err(Error::provider(format!(
                    "AgentHarborFS mount root '{}' is not the exact persisted directory",
                    mount_root.display()
                )));
            }
            let control_path = mount_root.join(".agentharborfs").join("control");
            inspect_exact_persisted_path_bounded(&control_path, "control")?;
            let control = fuse::ControlClient::new(control_path)?;
            let snapshots = control.snapshot_list()?;
            return Ok(if snapshots.iter().any(|record| record.id == snap.id) {
                SnapshotPresence::Present
            } else {
                SnapshotPresence::Missing
            });
        }

        // FSKit snapshots currently persist session and snapshot identity but
        // not a durable control endpoint. A fresh GC process therefore cannot
        // distinguish a missing snapshot from an unavailable former session.
        Err(Error::provider(format!(
            "AgentHarborFS snapshot {} has no recoverable durable control endpoint; refusing to infer absence",
            snap.id
        )))
    }

    /// Delete one snapshot through the control endpoint it recorded
    /// (`snapshot.delete`): the interpose daemon's socket, or the mount's
    /// control file. A snapshot a live branch was made from is refused
    /// (`EBUSY`) and stays; one the server no longer holds is already gone.
    /// A snapshot with no durable endpoint (an FSKit session's) is refused
    /// rather than guessed at.
    fn delete_snapshot(&self, snap: &SnapshotRef) -> Result<()> {
        if snap.provider != SnapshotProviderKind::AgentHarborFs {
            return Err(Error::provider(format!(
                "AgentHarborFS delete received a {:?} snapshot",
                snap.provider
            )));
        }
        let snapshot_id =
            snap.meta.get(META_SNAPSHOT_ID).cloned().unwrap_or_else(|| snap.id.clone());
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        if let Some(socket_path) = snap.meta.get(META_SOCKET_PATH) {
            runtime::snapshot_delete_at_socket(Path::new(socket_path), &snapshot_id).map_err(
                |error| {
                    provider_error(
                        &format!("delete AgentHarborFS snapshot {snapshot_id} at {socket_path}"),
                        error,
                    )
                },
            )?;
            // A plain directory's capture branch goes with its snapshot.
            if let Some(branch) = snap.meta.get(META_CAPTURE_BRANCH) {
                runtime::delete_interpose_branch(Path::new(socket_path), branch).map_err(
                    |error| {
                        provider_error(
                            &format!("delete the capture branch {branch} at {socket_path}"),
                            error,
                        )
                    },
                )?;
            }
            // The last object of an interpose session ends it.
            runtime::release_interpose_session_if_empty(Path::new(socket_path)).map_err(
                |error| {
                    provider_error(
                        &format!("release the AgentHarborFS session at {socket_path}"),
                        error,
                    )
                },
            )?;
            return Ok(());
        }
        #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
        if let Some(mount_root) = snap.meta.get(META_MOUNT_ROOT) {
            let control = fuse::ControlClient::new(
                Path::new(mount_root).join(".agentharborfs").join("control"),
            )?;
            control.snapshot_delete(&snapshot_id)?;
            // A plain directory's capture branch goes with its snapshot.
            if let Some(branch) = snap.meta.get(META_CAPTURE_BRANCH) {
                control.branch_delete(branch)?;
            }
            return Ok(());
        }
        Err(Error::provider(format!(
            "AgentHarborFS snapshot {} has no recoverable control endpoint to delete it through",
            snap.id
        )))
    }

    #[allow(clippy::needless_return)]
    fn mount_readonly(&self, snap: &SnapshotRef) -> Result<PathBuf> {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            let session_token = snap.meta.get(META_SESSION_TOKEN).cloned().ok_or_else(|| {
                Error::provider("AgentHarborFS snapshot missing session metadata")
            })?;
            let snapshot_id =
                snap.meta.get(META_SNAPSHOT_ID).cloned().unwrap_or_else(|| snap.id.clone());

            let state_guard = self._state.lock().expect("AgentHarborFS provider state poisoned");
            let session = state_guard.sessions.get(&session_token).ok_or_else(|| {
                Error::provider(format!(
                    "AgentHarborFS session referenced by snapshot not found: {}",
                    session_token
                ))
            })?;

            match session {
                MacOsSession::Interpose(interpose_session) => {
                    let harness = interpose_session.harness.clone();
                    drop(state_guard);

                    // Extract optional export scope from snapshot metadata.
                    // If META_EXPORT_SCOPE is set, export only that subtree for efficiency.
                    let export_scope = snap.meta.get(META_EXPORT_SCOPE).map(|s| s.as_str());

                    let export = {
                        let mut client = harness.connect().map_err(|e| {
                            provider_error("connect to the AgentHarborFS daemon control socket", e)
                        })?;
                        client
                            .snapshot_export(&snapshot_id, export_scope)
                            .map_err(|e| provider_error("AgentHarborFS snapshot_export", e))?
                    };

                    let readonly_path = export.path.clone();
                    let cleanup_token = export.cleanup_token.clone();
                    let mut missing_session = false;

                    {
                        let mut state_guard =
                            self._state.lock().expect("AgentHarborFS provider state poisoned");
                        if let Some(MacOsSession::Interpose(session)) =
                            state_guard.sessions.get_mut(&session_token)
                        {
                            session.readonly_exports.push(ReadonlyExport {
                                cleanup_token: cleanup_token.clone(),
                            });
                        } else {
                            missing_session = true;
                        }
                    }

                    if missing_session {
                        let mut client = harness.connect().map_err(|e| {
                            provider_error("connect to the AgentHarborFS daemon control socket", e)
                        })?;
                        client.snapshot_export_release(&cleanup_token).map_err(|e| {
                            provider_error("AgentHarborFS snapshot_export_release", e)
                        })?;
                        return Err(Error::provider(format!(
                            "AgentHarborFS session referenced by snapshot not found: {}",
                            session_token
                        )));
                    }

                    // Snapshot exports are currently control-plane only; populate the mount by mirroring
                    // the prepared workspace contents so read-only consumers observe the same tree.
                    Ok(readonly_path)
                }
                MacOsSession::Fuse(_) => {
                    drop(state_guard);
                    Err(Error::provider(
                        "AgentHarborFS FUSE snapshot exports are not yet supported on macOS",
                    ))
                }
                #[cfg(target_os = "macos")]
                MacOsSession::FSKit(_) => {
                    drop(state_guard);
                    // FSKit snapshot exports are not yet supported (requires
                    // SnapshotExport/SnapshotExportRelease in the FSKit control plane).
                    Err(Error::provider(
                        "Read-only snapshot mounts are not yet supported in FSKit mode",
                    ))
                }
            }
        }

        #[cfg(target_os = "windows")]
        {
            let session_token = snap.meta.get(META_SESSION_TOKEN).cloned().ok_or_else(|| {
                Error::provider("AgentHarborFS snapshot missing session metadata")
            })?;
            let snapshot_id =
                snap.meta.get(META_SNAPSHOT_ID).cloned().unwrap_or_else(|| snap.id.clone());
            let export_scope = snap.meta.get(META_EXPORT_SCOPE).map(|s| s.as_str());

            let control = {
                let state_guard =
                    self._state.lock().expect("AgentHarborFS provider state poisoned");
                let session = state_guard.sessions.get(&session_token).ok_or_else(|| {
                    Error::provider(format!(
                        "AgentHarborFS session referenced by snapshot not found: {}",
                        session_token
                    ))
                })?;
                session.control.clone()
            };

            let export = control.snapshot_export(&snapshot_id, export_scope)?;
            let readonly_path = export.path;
            let cleanup_token = export.cleanup_token;
            let mut missing_session = false;

            {
                let mut state_guard =
                    self._state.lock().expect("AgentHarborFS provider state poisoned");
                if let Some(session) = state_guard.sessions.get_mut(&session_token) {
                    session.readonly_exports.push(ReadonlyExport {
                        cleanup_token: cleanup_token.clone(),
                    });
                } else {
                    missing_session = true;
                }
            }

            if missing_session {
                let _ = control.snapshot_export_release(&cleanup_token);
                return Err(Error::provider(format!(
                    "AgentHarborFS session referenced by snapshot not found: {}",
                    session_token
                )));
            }

            return Ok(readonly_path);
        }

        #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
        {
            let _ = snap;
            Err(Error::provider(
                "AgentHarborFS provider is not compiled for this platform",
            ))
        }
    }

    #[allow(clippy::needless_return)]
    fn branch_from_snapshot(
        &self,
        snap: &SnapshotRef,
        mode: WorkingCopyMode,
    ) -> Result<PreparedWorkspace> {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            // A snapshot taken through a FUSE mount's control file by another
            // process (`ah snapshot create`, an in-sandbox `ah agent fs
            // snapshot`) names the mount, not a session of this process:
            // branch it through that mount's control file.
            if !snap.meta.contains_key(META_SESSION_TOKEN) {
                if let Some(mount_root) = snap.meta.get(META_MOUNT_ROOT).map(PathBuf::from) {
                    let requested_mode = match mode {
                        WorkingCopyMode::Isolated | WorkingCopyMode::CowOverlay => {
                            WorkingCopyMode::CowOverlay
                        }
                        other => return Self::unsupported_mode(other),
                    };
                    let snapshot_id =
                        snap.meta.get(META_SNAPSHOT_ID).cloned().unwrap_or_else(|| snap.id.clone());
                    let workspace_path = snap
                        .meta
                        .get(META_WORKSPACE_PATH)
                        .map(PathBuf::from)
                        .unwrap_or_else(|| mount_root.clone());
                    let control = fuse::ControlClient::new(
                        mount_root.join(".agentharborfs").join("control"),
                    )?;
                    return self.create_fuse_branch(
                        &snapshot_id,
                        requested_mode,
                        control,
                        workspace_path,
                        mount_root,
                    );
                }
            }
            // An interpose snapshot names the daemon's socket. When no session
            // of this process holds it (the process that captured it is gone:
            // `ah snapshot create --branch B`, then `ah branch create
            // --from-snapshot` in another process), branch it through that
            // socket (`specs/CLI/snapshot.md` § `ah branch create`).
            if let Some(socket) = snap.meta.get(META_SOCKET_PATH).map(PathBuf::from) {
                let held_here = snap.meta.get(META_SESSION_TOKEN).is_some_and(|token| {
                    self._state
                        .lock()
                        .map(|state| state.sessions.contains_key(token))
                        .unwrap_or(false)
                });
                if !held_here {
                    let requested_mode = match mode {
                        WorkingCopyMode::Isolated | WorkingCopyMode::CowOverlay => {
                            WorkingCopyMode::CowOverlay
                        }
                        other => return Self::unsupported_mode(other),
                    };
                    let snapshot_id =
                        snap.meta.get(META_SNAPSHOT_ID).cloned().unwrap_or_else(|| snap.id.clone());
                    let workspace_path =
                        snap.meta.get(META_WORKSPACE_PATH).map(PathBuf::from).ok_or_else(|| {
                            Error::provider(format!(
                                "AgentHarborFS interpose snapshot {} does not record the \
                                 workspace it was taken of",
                                snap.id
                            ))
                        })?;
                    return self.branch_interpose_snapshot_at_socket(
                        &socket,
                        &snapshot_id,
                        workspace_path,
                        requested_mode,
                    );
                }
            }
            let session_token = snap.meta.get(META_SESSION_TOKEN).ok_or_else(|| {
                Error::provider("AgentHarborFS snapshot missing session metadata")
            })?;
            let snapshot_id =
                snap.meta.get(META_SNAPSHOT_ID).cloned().unwrap_or_else(|| snap.id.clone());

            let requested_mode = match mode {
                WorkingCopyMode::Isolated | WorkingCopyMode::CowOverlay => {
                    WorkingCopyMode::CowOverlay
                }
                other => return Self::unsupported_mode(other),
            };

            let state_guard = self._state.lock().expect("AgentHarborFS provider state poisoned");

            if let Some(session) = state_guard.sessions.get(session_token) {
                match session {
                    MacOsSession::Interpose(interpose_session) => {
                        let harness = interpose_session.harness.clone();
                        let workspace_path =
                            interpose_session.harness.workspace_path().map_err(|e| {
                                provider_error(
                                    "resolve the AgentHarborFS interpose workspace path",
                                    e,
                                )
                            })?;
                        let source_repo = interpose_session.source_repo.clone();
                        let session_mode = interpose_session.mode;
                        drop(state_guard);

                        if requested_mode != session_mode {
                            return Err(Error::provider(format!(
                                "AgentHarborFS workspace was prepared with {:?} but {:?} was requested",
                                session_mode, requested_mode
                            )));
                        }

                        let mut client = harness.connect().map_err(|e| {
                            provider_error("connect to the AgentHarborFS daemon control socket", e)
                        })?;
                        let branch_name = format!("branch-{}", generate_unique_id());
                        let branch = client
                            .branch_create(&snapshot_id, Some(branch_name))
                            .map_err(|e| provider_error("AgentHarborFS branch_create", e))?;
                        client
                            .branch_bind(&branch.id, Some(std::process::id()))
                            .map_err(|e| provider_error("AgentHarborFS branch_bind", e))?;

                        // Mirror `prepare_agentharborfs_workspace`: expose the HostFs
                        // backstore upper-layer root as `exec_path` so the sandbox's
                        // `workspace_path != exec_dir` check fires and bind-mounts the
                        // backstore over the application's workspace path. Returning the
                        // plain workspace path here would make branch writes land in the
                        // source tree (CoW isolation broken). Falls back to the workspace
                        // path only when the harness can't surface a distinct backstore.
                        // See AgentHarborFS.md §"Interpose Mode Critical Requirements".
                        let exec_path = harness
                            .exec_root_for_branch(&branch.id)
                            .unwrap_or_else(|| workspace_path.clone());

                        let cleanup_token = generate_unique_id();
                        let supervisor_session =
                            harness.claim_supervisor_session_ownership().map_err(|e| {
                                provider_error(
                                    "claim AgentHarborFS supervisor session ownership",
                                    e,
                                )
                            })?;
                        let session = AgentHarborFsSession {
                            harness: harness.clone(),
                            supervisor_session,
                            cleanup_token: cleanup_token.clone(),
                            workspace_path: workspace_path.clone(),
                            source_repo,
                            branch_id: branch.id.clone(),
                            current_snapshot: Mutex::new(Some(snapshot_id.clone())),
                            mode: requested_mode,
                            readonly_exports: Vec::new(),
                        };

                        // Bind subsequent interposed processes to this branch and
                        // forward the workspace/backstore roots, exactly as the initial
                        // workspace preparation does, so a launched branch session is
                        // isolated the same way.
                        harness.set_branch_id_env(&branch.id);
                        set_interpose_roots_env(&harness, &workspace_path, &exec_path);

                        self._state
                            .lock()
                            .expect("AgentHarborFS provider state poisoned")
                            .sessions
                            .insert(cleanup_token.clone(), MacOsSession::Interpose(session));

                        return Ok(PreparedWorkspace {
                            exec_path,
                            working_copy: requested_mode,
                            provider: SnapshotProviderKind::AgentHarborFs,
                            cleanup_token,
                        });
                    }
                    MacOsSession::Fuse(fuse_session) => {
                        let control = fuse_session.control.clone();
                        let workspace_path = fuse_session.workspace_path.clone();
                        let mount_root = fuse_session.mount_root.clone();
                        drop(state_guard);

                        return self.create_fuse_branch(
                            &snapshot_id,
                            requested_mode,
                            control,
                            workspace_path,
                            mount_root,
                        );
                    }
                    #[cfg(target_os = "macos")]
                    MacOsSession::FSKit(fskit_session) => {
                        let control = fskit_session.control.clone();
                        let mount_point = fskit_session.mount_point.clone();
                        drop(state_guard);

                        let branch_name = format!("branch-{}", generate_unique_id());
                        let branch = control.branch_create(&snapshot_id, Some(&branch_name))?;

                        let cleanup_token = generate_unique_id();
                        let branch_exec_path =
                            compute_branch_root_exec_path(&mount_point, &branch.id);

                        let new_session = FSKitSession {
                            fskit_mode: None,
                            control: control.clone(),
                            cleanup_token: cleanup_token.clone(),
                            mount_point: mount_point.clone(),
                            source_repo: mount_point.clone(),
                            branch_id: branch.id.clone(),
                            current_snapshot: Mutex::new(Some(snapshot_id)),
                            owns_mount: false,
                            pool_entry_id: None,
                        };

                        self._state
                            .lock()
                            .expect("AgentHarborFS provider state poisoned")
                            .sessions
                            .insert(cleanup_token.clone(), MacOsSession::FSKit(new_session));

                        return Ok(PreparedWorkspace {
                            exec_path: branch_exec_path,
                            working_copy: requested_mode,
                            provider: SnapshotProviderKind::AgentHarborFs,
                            cleanup_token,
                        });
                    }
                }
            }

            // Session was already cleaned up (e.g. by create_clean_clone's
            // cleanup step). Reconstruct from snapshot metadata — same
            // approach used by the Windows code path.
            drop(state_guard);

            if let (Some(mount_root_str), Some(workspace_path_str)) = (
                snap.meta.get(META_MOUNT_ROOT),
                snap.meta.get(META_WORKSPACE_PATH),
            ) {
                let mount_root = PathBuf::from(mount_root_str);
                let workspace_path = PathBuf::from(workspace_path_str);
                let control_path = mount_root.join(".agentharborfs").join("control");
                let control = fuse::ControlClient::new(control_path)?;

                return self.create_fuse_branch(
                    &snapshot_id,
                    requested_mode,
                    control,
                    workspace_path,
                    mount_root,
                );
            }

            return Err(Error::provider(format!(
                "AgentHarborFS session referenced by snapshot not found: {}",
                session_token
            )));
        }

        #[cfg(target_os = "windows")]
        {
            let session_token = snap.meta.get(META_SESSION_TOKEN).ok_or_else(|| {
                Error::provider("AgentHarborFS snapshot missing session metadata")
            })?;
            let snapshot_id =
                snap.meta.get(META_SNAPSHOT_ID).cloned().unwrap_or_else(|| snap.id.clone());

            let requested_mode = match mode {
                WorkingCopyMode::Isolated | WorkingCopyMode::CowOverlay => {
                    WorkingCopyMode::CowOverlay
                }
                other => return Self::unsupported_mode(other),
            };

            // Try to look up the live session first; if it was already cleaned
            // up (e.g. by `create_clean_clone`'s `cleanup()` step), fall back to
            // reconstructing the connection info from the snapshot metadata.
            let (control, workspace_path, mount_root) = {
                let state_guard =
                    self._state.lock().expect("AgentHarborFS provider state poisoned");
                if let Some(session) = state_guard.sessions.get(session_token) {
                    let session_mode = session.mode;
                    let info = (
                        session.control.clone(),
                        session.workspace_path.clone(),
                        session.mount_root.clone(),
                    );
                    drop(state_guard);

                    // Verify mode compatibility when using a live session.
                    if requested_mode != session_mode {
                        return Err(Error::provider(format!(
                            "AgentHarborFS workspace was prepared with {:?} but {:?} was requested",
                            session_mode, requested_mode
                        )));
                    }

                    info
                } else {
                    drop(state_guard);

                    // Session already cleaned up — reconstruct from metadata.
                    let mount_root_str = snap.meta.get(META_MOUNT_ROOT).ok_or_else(|| {
                        Error::provider(format!(
                            "AgentHarborFS session {} not found and snapshot lacks {} metadata. \
                             The session may have been cleaned up before this snapshot was persisted.",
                            session_token, META_MOUNT_ROOT,
                        ))
                    })?;
                    let mount_root = PathBuf::from(mount_root_str);
                    let control_path = mount_root.join(".agentharborfs").join("control");
                    let control = fuse::ControlClient::new(control_path)?;

                    let workspace_path = snap
                        .meta
                        .get(META_WORKSPACE_PATH)
                        .map(PathBuf::from)
                        .unwrap_or_else(|| mount_root.clone());

                    (control, workspace_path, mount_root)
                }
            };

            // Note: In FUSE mode, branch_bind is not needed - access happens via /branches/<id>/... paths
            let branch_name = format!("branch-{}", generate_unique_id());
            let branch = control.branch_create(&snapshot_id, Some(&branch_name))?;

            let branch_exec_path =
                compute_branch_exec_path(&mount_root, &workspace_path, &branch.id);

            let cleanup_token = fuse_cleanup_token(&branch.id, &mount_root);
            let session = FuseSession {
                control,
                cleanup_token: cleanup_token.clone(),
                workspace_path: workspace_path.clone(),
                mount_root,
                branch_id: branch.id.clone(),
                current_snapshot: Mutex::new(Some(snapshot_id.clone())),
                mode: requested_mode,
                readonly_exports: Vec::new(),
            };

            self._state
                .lock()
                .expect("AgentHarborFS provider state poisoned")
                .sessions
                .insert(cleanup_token.clone(), session);

            return Ok(PreparedWorkspace {
                exec_path: branch_exec_path,
                working_copy: requested_mode,
                provider: SnapshotProviderKind::AgentHarborFs,
                cleanup_token,
            });
        }

        #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
        {
            let _ = (snap, mode);
            Err(Error::provider(
                "AgentHarborFS provider is not compiled for this platform",
            ))
        }
    }

    #[allow(clippy::needless_return)]
    fn list_snapshots(&self, directory: &Path) -> Result<Vec<SnapshotInfo>> {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            let state_guard = self._state.lock().expect("AgentHarborFS provider state poisoned");

            // Find session matching the directory - could be interpose, FUSE, or FSKit
            let session = state_guard.sessions.values().find(|session| match session {
                MacOsSession::Interpose(s) => s.workspace_path == directory,
                MacOsSession::Fuse(s) => s.workspace_path == directory,
                #[cfg(target_os = "macos")]
                MacOsSession::FSKit(s) => s.mount_point == directory || s.source_repo == directory,
            });

            let session = match session {
                Some(s) => s,
                None => {
                    return Err(Error::provider(format!(
                        "No active AgentHarborFS session for repository {}",
                        directory.display()
                    )));
                }
            };

            match session {
                MacOsSession::Interpose(interpose_session) => {
                    let harness = interpose_session.harness.clone();
                    let cleanup_token = interpose_session.cleanup_token.clone();
                    let branch_id = interpose_session.branch_id.clone();
                    drop(state_guard);

                    let mut client = harness.connect().map_err(|e| {
                        provider_error("connect to the AgentHarborFS daemon control socket", e)
                    })?;
                    let snapshots = client
                        .snapshot_list()
                        .map_err(|e| provider_error("AgentHarborFS snapshot_list", e))?;

                    let results = snapshots
                        .into_iter()
                        .map(|record| SnapshotInfo {
                            snapshot: SnapshotRef {
                                id: record.id.clone(),
                                label: record.name.clone(),
                                provider: SnapshotProviderKind::AgentHarborFs,
                                meta: {
                                    let mut meta = HashMap::new();
                                    meta.insert(META_SESSION_TOKEN.into(), cleanup_token.clone());
                                    meta.insert(META_BRANCH_ID.into(), branch_id.clone());
                                    meta.insert(META_SNAPSHOT_ID.into(), record.id.clone());
                                    meta
                                },
                            },
                            created_at: 0,
                            session_id: None,
                        })
                        .collect();

                    Ok(results)
                }
                MacOsSession::Fuse(fuse_session) => {
                    let control = fuse_session.control.clone();
                    let cleanup_token = fuse_session.cleanup_token.clone();
                    let branch_id = fuse_session.branch_id.clone();
                    drop(state_guard);

                    let snapshots = control.snapshot_list()?;
                    let results = snapshots
                        .into_iter()
                        .map(|record| SnapshotInfo {
                            snapshot: SnapshotRef {
                                id: record.id.clone(),
                                label: record.label.clone(),
                                provider: SnapshotProviderKind::AgentHarborFs,
                                meta: {
                                    let mut meta = HashMap::new();
                                    meta.insert(META_SESSION_TOKEN.into(), cleanup_token.clone());
                                    meta.insert(META_BRANCH_ID.into(), branch_id.clone());
                                    meta.insert(META_SNAPSHOT_ID.into(), record.id);
                                    meta
                                },
                            },
                            created_at: 0,
                            session_id: None,
                        })
                        .collect();
                    return Ok(results);
                }
                #[cfg(target_os = "macos")]
                MacOsSession::FSKit(fskit_session) => {
                    let control = fskit_session.control.clone();
                    let cleanup_token = fskit_session.cleanup_token.clone();
                    let branch_id = fskit_session.branch_id.clone();
                    drop(state_guard);

                    let snapshots = control.snapshot_list()?;
                    let results = snapshots
                        .into_iter()
                        .map(|record| SnapshotInfo {
                            snapshot: SnapshotRef {
                                id: record.id.clone(),
                                label: record.label.clone(),
                                provider: SnapshotProviderKind::AgentHarborFs,
                                meta: {
                                    let mut meta = HashMap::new();
                                    meta.insert(META_SESSION_TOKEN.into(), cleanup_token.clone());
                                    meta.insert(META_BRANCH_ID.into(), branch_id.clone());
                                    meta.insert(META_SNAPSHOT_ID.into(), record.id);
                                    meta
                                },
                            },
                            created_at: 0,
                            session_id: None,
                        })
                        .collect();
                    return Ok(results);
                }
            }
        }

        #[cfg(target_os = "windows")]
        {
            let (control, cleanup_token, branch_id) = {
                let state_guard =
                    self._state.lock().expect("AgentHarborFS provider state poisoned");
                let session = state_guard
                    .sessions
                    .values()
                    .find(|session| session.workspace_path == directory)
                    .ok_or_else(|| {
                        Error::provider(format!(
                            "No active AgentHarborFS session for repository {}",
                            directory.display()
                        ))
                    })?;
                (
                    session.control.clone(),
                    session.cleanup_token.clone(),
                    session.branch_id.clone(),
                )
            };

            let snapshots = control.snapshot_list()?;
            let results = snapshots
                .into_iter()
                .map(|record| SnapshotInfo {
                    snapshot: SnapshotRef {
                        id: record.id.clone(),
                        label: record.label.clone(),
                        provider: SnapshotProviderKind::AgentHarborFs,
                        meta: {
                            let mut meta = HashMap::new();
                            meta.insert(META_SESSION_TOKEN.into(), cleanup_token.clone());
                            meta.insert(META_BRANCH_ID.into(), branch_id.clone());
                            meta.insert(META_SNAPSHOT_ID.into(), record.id);
                            meta
                        },
                    },
                    created_at: 0,
                    session_id: None,
                })
                .collect();
            return Ok(results);
        }

        #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
        {
            let _ = directory;
            Err(Error::provider(
                "AgentHarborFS provider is not compiled for this platform",
            ))
        }
    }

    fn snapshot_usage(&self, snap: &SnapshotRef) -> Result<ah_fs_snapshots_traits::SnapshotUsage> {
        // Interpose-mode AgentHarborFS (HostFs backstore) is metadata-only:
        // workspace-passthrough writes land on the host fs outside the
        // daemon's view, so the snapshot doesn't carry content.
        // Detected via the interpose-mode socket-path marker.
        let is_interpose = is_interpose_snapshot(snap);
        if is_interpose {
            return Ok(ah_fs_snapshots_traits::SnapshotUsage {
                used_bytes: None,
                referenced_bytes: None,
                captures_content: false,
                notes: Some(
                    "AgentHarborFS interpose snapshots are metadata-only — file content lives on \
                     the workspace lower_dir, not in the daemon's content store"
                        .to_string(),
                ),
            });
        }

        // FUSE-backed AgentHarborFS captures content in the daemon's content
        // store.  Milestone 3 (2026-06-01) wires the per-snapshot byte
        // counters through `Request::SnapshotInfo`: the daemon walks
        // the snapshot's node tree and returns
        // (used_bytes, referenced_bytes) — same shape as
        // `btrfs qgroup show -e`'s (excl, referenced) columns.
        //
        // Reconstruct the control file path from the snapshot's
        // META_MOUNT_ROOT.  This is the same lookup
        // `branch_from_snapshot` uses when the live session has
        // already been cleaned up — works after the session ends and
        // is safe to call multiple times.
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            let snapshot_id =
                snap.meta.get(META_SNAPSHOT_ID).cloned().unwrap_or_else(|| snap.id.clone());
            let mount_root_str = match snap.meta.get(META_MOUNT_ROOT) {
                Some(s) => s,
                None => {
                    return Ok(ah_fs_snapshots_traits::SnapshotUsage {
                        used_bytes: None,
                        referenced_bytes: None,
                        captures_content: true,
                        notes: Some(
                            "AgentHarborFS FUSE snapshot lacks mount_root metadata; cannot query \
                             per-snapshot byte counters"
                                .to_string(),
                        ),
                    });
                }
            };
            let mount_root = PathBuf::from(mount_root_str);
            let control_path = mount_root.join(".agentharborfs").join("control");
            match fuse::ControlClient::new(control_path) {
                Ok(control) => match control.snapshot_info(&snapshot_id) {
                    Ok((used, referenced)) => Ok(ah_fs_snapshots_traits::SnapshotUsage {
                        used_bytes: Some(used),
                        referenced_bytes: Some(referenced),
                        captures_content: true,
                        notes: None,
                    }),
                    Err(err) => Ok(ah_fs_snapshots_traits::SnapshotUsage {
                        used_bytes: None,
                        referenced_bytes: None,
                        captures_content: true,
                        notes: Some(format!("AgentHarborFS snapshot_info RPC failed: {}", err)),
                    }),
                },
                Err(err) => Ok(ah_fs_snapshots_traits::SnapshotUsage {
                    used_bytes: None,
                    referenced_bytes: None,
                    captures_content: true,
                    notes: Some(format!("AgentHarborFS control client unavailable: {}", err)),
                }),
            }
        }

        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            let _ = snap;
            Ok(ah_fs_snapshots_traits::SnapshotUsage {
                used_bytes: None,
                referenced_bytes: None,
                captures_content: true,
                notes: Some(
                    "AgentHarborFS snapshot_info is only wired for unix targets".to_string(),
                ),
            })
        }
    }

    fn cleanup(&self, token: &str) -> Result<()> {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            let session = {
                let mut guard = self._state.lock().expect("AgentHarborFS provider state poisoned");
                guard.sessions.remove(token)
            };

            if let Some(session) = session {
                match session {
                    MacOsSession::Interpose(mut interpose_session) => {
                        // Milestone 1 — Stage-A close-session,
                        // 2026-06-01: tell the daemon to drop the
                        // session's branch and any per-session
                        // resources BEFORE we let the workspace
                        // unmount run.  This is the lifecycle hook
                        // future cached-fd work (Milestone 2) plugs
                        // its eviction logic into so workspace
                        // teardown doesn't EBUSY on cached fds.
                        //
                        // The cleanup_token sent to the daemon is
                        // the opaque token returned by branch
                        // creation, not the listable branch id.
                        //
                        // The call is idempotent — daemon-side
                        // failure or branch-already-gone returns
                        // success — so we treat any
                        // connection-level error here as a soft
                        // failure (log + continue with the existing
                        // export-release path).
                        match interpose_session.harness.connect() {
                            Ok(mut control) => {
                                let daemon_token = daemon_cleanup_token_for_interpose_session(
                                    &interpose_session.cleanup_token,
                                );
                                if let Err(err) = control.close_session(daemon_token) {
                                    tracing::debug!(
                                        branch_id = %interpose_session.branch_id,
                                        error = %err,
                                        "AgentHarborFS close_session call failed during interpose cleanup (non-fatal)"
                                    );
                                } else {
                                    tracing::debug!(
                                        branch_id = %interpose_session.branch_id,
                                        "AgentHarborFS close_session call succeeded during interpose cleanup"
                                    );
                                }
                            }
                            Err(err) => {
                                tracing::debug!(
                                    error = %err,
                                    "Failed to connect to AgentHarborFS daemon for close_session (non-fatal)"
                                );
                            }
                        }
                        interpose_session.finish_cleanup()?;
                    }
                    MacOsSession::Fuse(fuse_session) => {
                        // FUSE cleanup: attempt to delete the branch to reclaim storage
                        if let Err(err) =
                            fuse_session.control.branch_delete(&fuse_session.branch_id)
                        {
                            tracing::debug!(
                                branch_id = %fuse_session.branch_id,
                                error = %err,
                                "Failed to delete AgentHarborFS FUSE branch during cleanup (non-fatal)"
                            );
                        } else {
                            tracing::debug!(
                                branch_id = %fuse_session.branch_id,
                                "Successfully deleted AgentHarborFS FUSE branch during cleanup"
                            );
                        }
                    }
                    #[cfg(target_os = "macos")]
                    MacOsSession::FSKit(fskit_session) => {
                        self.cleanup_fskit_session(fskit_session)?
                    }
                }
            } else if let Some(daemon_token) = daemon_token_from_interpose_cleanup_token(token) {
                cleanup_interpose_branch_from_env(daemon_token)?;
            } else if let Some((branch_id, mount_root)) = fuse_branch_from_cleanup_token(token) {
                let control =
                    fuse::ControlClient::new(mount_root.join(".agentharborfs").join("control"))?;
                control.branch_delete(branch_id)?;
            }

            Ok(())
        }

        #[cfg(target_os = "windows")]
        {
            // F18: Enhanced cleanup with branch deletion for storage reclamation.
            // When a sandbox session ends, we:
            // 1. Remove the session from our internal state
            // 2. Attempt to delete the branch to reclaim storage
            //
            // The bind mount in the sandbox's mount namespace is automatically
            // cleaned up when the namespace is destroyed. This cleanup handles
            // the AgentHarborFS-side resources.
            let session = self
                ._state
                .lock()
                .expect("AgentHarborFS provider state poisoned")
                .sessions
                .remove(token);

            if let Some(session) = session {
                for export in &session.readonly_exports {
                    if let Err(err) = session.control.snapshot_export_release(&export.cleanup_token)
                    {
                        tracing::debug!(
                            cleanup_token = %export.cleanup_token,
                            error = %err,
                            "Failed to release AgentHarborFS readonly export during cleanup (non-fatal)"
                        );
                    }
                }

                // Attempt to delete the branch. This may fail if the branch doesn't exist
                // (e.g., daemon restarted) or if there are still bound processes.
                // We log but don't fail on error since the mount namespace cleanup is
                // the primary isolation mechanism.
                if let Err(err) = session.control.branch_delete(&session.branch_id) {
                    tracing::debug!(
                        branch_id = %session.branch_id,
                        error = %err,
                        "Failed to delete AgentHarborFS branch during cleanup (non-fatal)"
                    );
                } else {
                    tracing::debug!(
                        branch_id = %session.branch_id,
                        "Successfully deleted AgentHarborFS branch during cleanup"
                    );
                }
            } else if let Some((branch_id, mount_root)) = fuse_branch_from_cleanup_token(token) {
                let control =
                    fuse::ControlClient::new(mount_root.join(".agentharborfs").join("control"))?;
                control.branch_delete(branch_id)?;
            }

            Ok(())
        }

        #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
        {
            let _ = token;
            Ok(())
        }
    }

    fn interpose_binding(&self, token: &str) -> Option<ah_fs_snapshots_traits::InterposeBinding> {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            let state = self._state.lock().ok()?;
            match state.sessions.get(token)? {
                MacOsSession::Interpose(session) => {
                    Some(ah_fs_snapshots_traits::InterposeBinding {
                        endpoint: session.harness.socket_path().to_path_buf(),
                        branch_id: session.branch_id.clone(),
                    })
                }
                _ => None,
            }
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            let _ = token;
            None
        }
    }

    fn release_cleanup_ownership(&self, token: &str) -> Result<()> {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            let session = self
                ._state
                .lock()
                .expect("AgentHarborFS provider state poisoned")
                .sessions
                .remove(token);

            match session {
                Some(MacOsSession::Fuse(_)) => Ok(()),
                // Interpose branches are daemon-backed and cross-process
                // handoff-able: the returned cleanup token encodes the daemon
                // token (`interpose_cleanup_token_for_daemon_token`), and a later
                // process's `cleanup(token)` tears the branch down via the daemon
                // (`cleanup_interpose_branch_from_env`) even with no in-memory
                // session. Removing the session from the map above already
                // disarms provider-drop teardown, so returning Ok leaves the
                // daemon branch alive for the token-based owner — exactly the
                // FUSE handoff contract. Without this, `ah branch create
                // --fs-snapshots agentharborfs-interpose` fails to hand off.
                // The branch then belongs to its ledger obligation, not to this
                // process (`specs/CLI/snapshot.md` § `ah branch exec`, "The
                // binding belongs to the branch"): the supervisor session and
                // the runtime directory holding the daemon's socket stay when
                // this process exits, so a later `ah branch exec` binds to it
                // and `ah branch delete` closes it.
                Some(MacOsSession::Interpose(session)) => {
                    session.harness.release_supervisor_session_ownership();
                    session.harness.keep_runtime_dir();
                    Ok(())
                }
                #[cfg(target_os = "macos")]
                Some(MacOsSession::FSKit(session)) if !session.owns_mount => Ok(()),
                #[cfg(target_os = "macos")]
                Some(session @ MacOsSession::FSKit(_)) => {
                    self._state
                        .lock()
                        .expect("AgentHarborFS provider state poisoned")
                        .sessions
                        .insert(token.to_string(), session);
                    Err(Error::provider(
                        "this AgentHarborFS session owns process-local resources and cannot be handed off",
                    ))
                }
                None => Err(Error::provider(format!(
                    "Unknown AgentHarborFS workspace cleanup token: {token}"
                ))),
            }
        }

        #[cfg(target_os = "windows")]
        {
            let removed = self
                ._state
                .lock()
                .expect("AgentHarborFS provider state poisoned")
                .sessions
                .remove(token);
            if removed.is_some() {
                Ok(())
            } else {
                Err(Error::provider(format!(
                    "Unknown AgentHarborFS workspace cleanup token: {token}"
                )))
            }
        }

        #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
        {
            let _ = token;
            Ok(())
        }
    }
}

impl AgentHarborFsProvider {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn cleanup_macos_session(&self, session: MacOsSession) -> Result<()> {
        match session {
            MacOsSession::Interpose(mut interpose_session) => {
                // Milestone 1 — Stage-A close-session, 2026-06-01:
                // mirror the explicit-cleanup path so dropped
                // provider state still drops the daemon's branch
                // (otherwise the upper-VFS nodes leak when the
                // provider is dropped without an explicit
                // `cleanup()` call).
                if let Ok(mut control) = interpose_session.harness.connect() {
                    let daemon_token = daemon_cleanup_token_for_interpose_session(
                        &interpose_session.cleanup_token,
                    );
                    if let Err(err) = control.close_session(daemon_token) {
                        tracing::debug!(
                            branch_id = %interpose_session.branch_id,
                            error = %err,
                            "AgentHarborFS close_session call failed during provider drop (non-fatal)"
                        );
                    }
                }
                interpose_session.finish_cleanup()
            }
            MacOsSession::Fuse(fuse_session) => {
                if let Err(err) = fuse_session.control.branch_delete(&fuse_session.branch_id) {
                    tracing::debug!(
                        branch_id = %fuse_session.branch_id,
                        error = %err,
                        "Failed to delete AgentHarborFS FUSE branch during cleanup (non-fatal)"
                    );
                } else {
                    tracing::debug!(
                        branch_id = %fuse_session.branch_id,
                        "Successfully deleted AgentHarborFS FUSE branch during cleanup"
                    );
                }
                Ok(())
            }
            #[cfg(target_os = "macos")]
            MacOsSession::FSKit(fskit_session) => self.cleanup_fskit_session(fskit_session),
        }
    }

    #[cfg(target_os = "macos")]
    fn cleanup_fskit_session(&self, fskit_session: FSKitSession) -> Result<()> {
        if fskit_session.owns_mount {
            // FSKit cleanup (owned mount): tear down unless the mounted-resource
            // pool has an active acquire path.
            let saved_to_pool = Self::preserve_owned_fskit_mounts_in_pool()
                && self.try_save_fskit_to_pool(&fskit_session);

            if saved_to_pool {
                // The backing device's ownership has been handed to the resource
                // pool for reuse, so the mount is intentionally left attached.
                // Disarm the FSKitMode `Drop` safety net; otherwise dropping
                // `fskit_session` below would detach the device out from under
                // the pooled entry.
                if let Some(ref fskit_mode) = fskit_session.fskit_mode {
                    fskit_mode.release_device_ownership();
                }
            }

            if !saved_to_pool {
                tracing::debug!(
                    mount_point = %fskit_session.mount_point.display(),
                    "Tearing down FSKit mount during cleanup"
                );
                let Some(fskit_mode) = fskit_session.fskit_mode else {
                    return Err(Error::provider(
                        "owned FSKit session missing FSKitMode for teardown",
                    ));
                };

                Self::teardown_owned_fskit_mode(fskit_mode)?;

                tracing::debug!(
                    mount_point = %fskit_session.mount_point.display(),
                    "Successfully tore down FSKit mount during cleanup"
                );
            }
        } else {
            // Reused mount: branches in the persistent FSKit mount must
            // outlive the provider that created them, because the typical
            // consumer is a *different* process — e.g. `ah agent workspace
            // prepare` constructs a branch and exits, returning the branch
            // path so the parent (REST executor, sandbox runner, etc.) can
            // chdir into it. Deleting the branch here would race with that
            // hand-off and surface as ENOENT when the parent's agent
            // subprocess tries to use the path.
            //
            // Branch cleanup for reused mounts is the consumer's
            // responsibility via the `cleanup_token` returned in
            // `PreparedWorkspace`, or the test-suite scripts that run
            // `just cleanup-test-filesystems`.
            tracing::debug!(
                branch_id = %fskit_session.branch_id,
                mount_point = %fskit_session.mount_point.display(),
                "Skipping FSKit branch deletion during provider drop (reused mount; consumer-owned)"
            );
        }

        Ok(())
    }

    #[cfg(target_os = "macos")]
    fn teardown_owned_fskit_mode(mut fskit_mode: agentharborfs::FSKitMode) -> Result<()> {
        let mut last_error = None;

        for attempt in 1..=3 {
            let (mode, teardown_result) =
                Self::block_on_owned_future("FSKit teardown", async move {
                    let result = fskit_mode.teardown().await;
                    (fskit_mode, result)
                })?;
            fskit_mode = mode;

            match teardown_result {
                Ok(()) => return Ok(()),
                Err(err) => {
                    tracing::warn!(
                        attempt,
                        error = %err,
                        "FSKit teardown attempt failed"
                    );
                    last_error = Some(err);
                    std::thread::sleep(std::time::Duration::from_millis(250));
                }
            }
        }

        Err(Error::provider(format!(
            "FSKit teardown failed during cleanup after retries: {}",
            last_error
                .map(|err| err.to_string())
                .unwrap_or_else(|| "unknown error".to_string())
        )))
    }

    /// Create a new FUSE branch from a snapshot, register the session, and
    /// return the prepared workspace.  Shared by the live-session and
    /// reconstructed-from-metadata code paths in `branch_from_snapshot`.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn create_fuse_branch(
        &self,
        snapshot_id: &str,
        requested_mode: WorkingCopyMode,
        control: fuse::ControlClient,
        workspace_path: PathBuf,
        mount_root: PathBuf,
    ) -> Result<PreparedWorkspace> {
        let branch_name = format!("branch-{}", generate_unique_id());
        let branch = control.branch_create(snapshot_id, Some(&branch_name))?;

        let cleanup_token = fuse_cleanup_token(&branch.id, &mount_root);
        let session = FuseSession {
            control,
            cleanup_token: cleanup_token.clone(),
            workspace_path: workspace_path.clone(),
            mount_root: mount_root.clone(),
            branch_id: branch.id.clone(),
            current_snapshot: Mutex::new(Some(snapshot_id.to_string())),
            mode: requested_mode,
            readonly_exports: Vec::new(),
        };

        self._state
            .lock()
            .expect("AgentHarborFS provider state poisoned")
            .sessions
            .insert(cleanup_token.clone(), MacOsSession::Fuse(session));

        let branch_exec_path = compute_branch_exec_path(&mount_root, &workspace_path, &branch.id);

        Ok(PreparedWorkspace {
            exec_path: branch_exec_path,
            working_copy: requested_mode,
            provider: SnapshotProviderKind::AgentHarborFs,
            cleanup_token,
        })
    }

    /// Branch interpose snapshot `snapshot_id` through the daemon at `socket`,
    /// for a process that holds no session of it. The new branch is held as
    /// a session of this process until `ah branch create` hands it to its
    /// ledger obligation, as [`Self::prepare_agentharborfs_workspace`] does;
    /// its working copy is the source path (no process uses another).
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn branch_interpose_snapshot_at_socket(
        &self,
        socket: &Path,
        snapshot_id: &str,
        workspace_path: PathBuf,
        requested_mode: WorkingCopyMode,
    ) -> Result<PreparedWorkspace> {
        let harness =
            runtime::AgentHarborFsHarness::connect_to_socket(socket, &workspace_path, None)
                .map_err(|e| provider_error("connect to the AgentHarborFS interpose daemon", e))?;
        let mut client = harness
            .connect()
            .map_err(|e| provider_error("connect to the AgentHarborFS daemon control socket", e))?;
        let branch = client
            .branch_create(snapshot_id, Some(generate_unique_id()))
            .map_err(|e| provider_error("AgentHarborFS branch_create", e))?;
        let daemon_cleanup_token = branch.cleanup_token.ok_or_else(|| {
            Error::provider("AgentHarborFS daemon did not return an interpose cleanup token")
        })?;
        let cleanup_token = interpose_cleanup_token_for_daemon_token(&daemon_cleanup_token);
        let session = AgentHarborFsSession {
            harness: harness.clone(),
            supervisor_session: None,
            cleanup_token: cleanup_token.clone(),
            workspace_path: workspace_path.clone(),
            source_repo: workspace_path.clone(),
            branch_id: branch.id.clone(),
            current_snapshot: Mutex::new(Some(snapshot_id.to_string())),
            mode: requested_mode,
            readonly_exports: Vec::new(),
        };
        self._state
            .lock()
            .expect("AgentHarborFS provider state poisoned")
            .sessions
            .insert(cleanup_token.clone(), MacOsSession::Interpose(session));
        Ok(PreparedWorkspace {
            exec_path: workspace_path,
            working_copy: requested_mode,
            provider: SnapshotProviderKind::AgentHarborFs,
            cleanup_token,
        })
    }

    /// Common AgentHarborFS workspace preparation logic
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn prepare_agentharborfs_workspace(
        &self,
        harness: runtime::AgentHarborFsHarness,
        repo: &Path,
        requested_mode: WorkingCopyMode,
    ) -> Result<PreparedWorkspace> {
        let workspace_path = harness
            .workspace_path()
            .map_err(|e| provider_error("resolve the AgentHarborFS interpose workspace path", e))?;
        // A scratch session's path-mirrored upper is named in the branch's
        // path policy; a store-backed session's branch view is not a path
        // its processes name (it is bound over the workspace).
        let backstore_exec_path = match harness.branch_view_root() {
            Some(_) => None,
            None => harness.scratch_upper(),
        };
        let mut client = harness
            .connect()
            .map_err(|e| provider_error("connect to the AgentHarborFS daemon control socket", e))?;

        // Create a blank branch (empty upper-VFS root, reads fall through
        // to lower_root). This is the right primitive for interpose-mode
        // session prep: snapshotting the default branch and cloning from
        // that would import any ghost entries that prior sessions wrote
        // into the default (e.g. when their child processes weren't
        // branch-bound and writes leaked to BranchId::DEFAULT). The
        // canonical bench-nim symptom: `cd csources_v3` failing with
        // ENOENT after a fresh `git clean -ffdx`, because the new
        // branch saw a stale upper-VFS entry for csources_v3/.git from
        // a prior run even though the host workspace was empty.
        let branch_name = generate_unique_id();
        let branch = if inside_interpose_branch() {
            // A process bound to an interpose branch (`ah branch exec B --
            // ah branch create`, or a hosted interpose session) makes a child
            // of its own branch, holding that branch's current state: it
            // snapshots its own branch and branches the snapshot. The daemon
            // confines its connection to that branch's scope, where a blank
            // branch (which reads the baseline) and a path policy of its own
            // are refused; the child inherits its parent's policy
            // (`specs/AgentHarborFS/AgentHarborFS-Control-Messages.md`
            // § Bound control channels; `specs/CLI/snapshot.md`
            // § `ah branch create`, "Parent").
            let snapshot = client
                .snapshot_create(None, None)
                .map_err(|e| provider_error("snapshot the enclosing AgentHarborFS branch", e))?;
            client
                .branch_create(&snapshot.id, Some(branch_name.clone()))
                .map_err(|e| provider_error("AgentHarborFS branch_create", e))?
        } else {
            let mut branch_path_policy = self.path_policy.clone().unwrap_or_default();
            if !branch_path_policy.workspace_roots.iter().any(|root| root == &workspace_path) {
                branch_path_policy.workspace_roots.push(workspace_path.clone());
            }
            if let Some(exec_path) = &backstore_exec_path {
                if !branch_path_policy.workspace_roots.iter().any(|root| root == exec_path) {
                    branch_path_policy.workspace_roots.push(exec_path.clone());
                }
            }
            let branch_path_policy_json =
                Some(serde_json::to_vec(&branch_path_policy).map_err(|e| {
                    Error::provider(format!("serialising AgentHarborFS path policy: {e}"))
                })?);
            client
                .branch_create_blank_with_policy_json(
                    Some(branch_name.clone()),
                    branch_path_policy_json,
                )
                .map_err(|e| {
                    provider_error("AgentHarborFS branch_create_blank_with_policy_json", e)
                })?
        };

        // Note: Process binding should happen when the actual process is spawned,
        // not during workspace preparation. The interposition mechanism will
        // handle binding based on environment variables and daemon state.

        let daemon_cleanup_token = branch.cleanup_token.ok_or_else(|| {
            Error::provider("AgentHarborFS daemon did not return an interpose cleanup token")
        })?;
        let cleanup_token = interpose_cleanup_token_for_daemon_token(&daemon_cleanup_token);
        let supervisor_session = harness
            .claim_supervisor_session_ownership()
            .map_err(|e| provider_error("claim AgentHarborFS supervisor session ownership", e))?;
        let session = AgentHarborFsSession {
            harness: harness.clone(),
            supervisor_session,
            cleanup_token: cleanup_token.clone(),
            workspace_path: workspace_path.clone(),
            source_repo: repo.to_path_buf(),
            branch_id: branch.id.clone(),
            current_snapshot: Mutex::new(None),
            mode: requested_mode,
            readonly_exports: Vec::new(),
        };

        let exec_path = harness
            .exec_root_for_branch(&branch.id)
            .unwrap_or_else(|| workspace_path.clone());

        // Set the branch ID environment variable so interposition binds processes to this branch
        harness.set_branch_id_env(&branch.id);
        set_interpose_roots_env(&harness, &workspace_path, &exec_path);

        self._state
            .lock()
            .expect("AgentHarborFS provider state poisoned")
            .sessions
            .insert(cleanup_token.clone(), MacOsSession::Interpose(session));

        tracing::info!(
            target: "ah::sandbox::agentharborfs",
            socket_env = ?std::env::var("AGENTHARBORFS_INTERPOSE_SOCKET"),
            runtime_env = ?std::env::var("AGENTHARBORFS_INTERPOSE_RUNTIME_DIR"),
            branch_env = ?std::env::var("AGENTHARBORFS_BRANCH_ID"),
            "AgentHarborFS workspace env after preparation"
        );

        // Note: We no longer create a symlink from a workspace-local path to the actual socket.
        // macOS has a 104-character limit on Unix domain socket paths, and workspace-local
        // paths like `.agentharborfs-runtime/agentharborfs.sock` often exceed this limit. The actual
        // daemon socket path (e.g., in /var/folders/...) is preserved directly.

        // Return the HostFs backstore upper-layer root as `exec_path`
        // so the Linux sandbox's `workspace_path != exec_dir` check
        // fires and `mount_agentharborfs_overlay` bind-mounts the backstore
        // over the application's workspace path inside the sandbox's
        // private mount namespace.  The shim sees the original
        // workspace path; the daemon writes to
        // `backstore_root/<vfs_path>` on the host fs; the bind-mount
        // makes those writes kernel-visible inside the sandbox at
        // `workspace/<vfs_path>` while the host's real workspace
        // stays untouched.  See AgentHarborFS.md §"Interpose Mode Critical
        // Requirements" (the backstore path is never visible to
        // applications — only the workspace path, via bind-mount) and
        // the linux_sandbox_agentharborfs_interpose_does_not_leak_writes
        // regression test.
        //
        // If the harness can't surface a backstore_root (e.g. it
        // connected to an existing daemon that predates this field),
        // fall back to returning the workspace path so we don't
        // regress callers — the isolation guarantee is degraded for
        // that path but writes still succeed.
        tracing::info!(
            provider = "AgentHarborFS",
            mode = ?requested_mode,
            branch_id = %branch.id,
            exec_path = %exec_path.display(),
            workspace_path = %workspace_path.display(),
            "Successfully prepared AgentHarborFS workspace"
        );

        Ok(PreparedWorkspace {
            exec_path,
            working_copy: requested_mode,
            provider: SnapshotProviderKind::AgentHarborFs,
            cleanup_token,
        })
    }

    /// Whether a shared, *live*, handoff-able FSKit mount is available for
    /// delegated `overlay_fskit` REST provisioning.
    ///
    /// The REST executor pins a shared FSKit mount via `AGENTHARBORFS_FSKIT_MOUNT_POINT`
    /// so the delegated agent REUSES it (`owns_mount == false`, which hands off
    /// cleanly) instead of creating a throwaway *owned* mount it cannot hand off
    /// across the launcher/agent process boundary (see `release_cleanup_ownership`
    /// and the executor's `resolve_shared_fskit_mount`). When no such shared mount
    /// exists — a missing/stale `fskit_mount.current` pointer, or a phantom/wedged
    /// extension that fails the control-RPC liveness probe (the `resp_hex=01 31`
    /// decode failure) — `overlay_fskit` provisioning fails hard.
    ///
    /// Capability detection uses this to gate `overlay_fskit` availability so that,
    /// on a host lacking a usable shared mount, the mode is reported *unavailable*
    /// (and the matrix cell is skipped) rather than attempted and failed. This
    /// mirrors how `overlay` is gated on an actual branch-cwd launch probe and how
    /// `overlay_interpose` is gated on a running daemon.
    ///
    /// This performs only read-only discovery + a `snapshot_list` liveness probe;
    /// it never creates a mount or branch.
    #[cfg(target_os = "macos")]
    pub fn shared_fskit_mount_usable() -> bool {
        Self::discover_existing_fskit_mount().is_some()
    }

    /// Discover an existing FSKit mount that can be reused.
    ///
    /// Checks (in order):
    /// 1. `AGENTHARBORFS_FSKIT_MOUNT_POINT` environment variable
    /// 2. The current-mount pointer written by `create-test-filesystems.sh`
    ///    (`~/.cache/agent-harbor/fskit_mount.current`), which records the unique
    ///    per-mount path of the most recent provisioning (M6, §3.2). This lets
    ///    the reusable test/dev mount live at a dynamic, collision-free path.
    /// 3. Legacy well-known fixed path: `~/.cache/agent-harbor/fskit_mount`
    ///    (backward compatibility for pre-M6 provisionings).
    ///
    /// Returns `Some(path)` if a functional mount is found (verified via a
    /// `snapshot_list` liveness probe), `None` otherwise.
    #[cfg(target_os = "macos")]
    fn discover_existing_fskit_mount() -> Option<PathBuf> {
        use crate::fskit_mount_paths;

        let candidates: Vec<PathBuf> = {
            let mut v = Vec::new();
            if let Ok(env_path) = std::env::var("AGENTHARBORFS_FSKIT_MOUNT_POINT") {
                let p = PathBuf::from(env_path);
                if !p.as_os_str().is_empty() {
                    v.push(p);
                }
            }
            if let Some(home) = dirs::home_dir() {
                let cache = home.join(".cache/agent-harbor");
                let pointer = cache.join("fskit_mount.current");
                let legacy = cache.join("fskit_mount");
                // Resolve the dynamic current-mount pointer first, then the legacy
                // fixed path. The liveness probe below is the final arbiter, so
                // this predicate only needs to filter obvious non-directories.
                if let Some(current) =
                    fskit_mount_paths::resolve_current_mount_point(&pointer, Some(&legacy), |p| {
                        // Bounded stat: an unbounded `is_dir()` here hangs the
                        // caller UNKILLABLY when the extension is wedged, which is
                        // what produced the 480s `test_report_matrix_capabilities`
                        // termination and orphaned the whole suite.
                        match fskit_mount_paths::is_mount_dir_bounded(p) {
                            Ok(is_dir) => is_dir,
                            Err(reason) => {
                                tracing::warn!(
                                    path = %p.display(),
                                    %reason,
                                    "FSKit mount pointer target failed a bounded stat"
                                );
                                false
                            }
                        }
                    })
                {
                    v.push(current);
                }
                // Always keep the legacy fixed path as an explicit fallback in
                // case the pointer resolved to a since-vanished directory.
                if !v.iter().any(|p| p == &legacy) {
                    v.push(legacy);
                }
            }
            v
        };

        for candidate in candidates {
            // Bounded stat, same rationale as the pointer predicate above: a wedge
            // must degrade to "skip this candidate" with a reason, never hang.
            match fskit_mount_paths::is_mount_dir_bounded(&candidate) {
                Ok(true) => {}
                Ok(false) => {
                    tracing::debug!(
                        path = %candidate.display(),
                        "FSKit mount candidate is not a directory, skipping"
                    );
                    continue;
                }
                Err(reason) => {
                    tracing::warn!(
                        path = %candidate.display(),
                        %reason,
                        "FSKit mount candidate failed a bounded stat, skipping"
                    );
                    continue;
                }
            }
            // Verify mount is live by creating a control client and probing it.
            match fskit_control::FSKitControlClient::new(&candidate) {
                Ok(control) => match control.snapshot_list() {
                    Ok(_) => {
                        tracing::info!(
                            path = %candidate.display(),
                            "Discovered existing FSKit mount"
                        );
                        return Some(candidate);
                    }
                    Err(e) => {
                        tracing::debug!(
                            path = %candidate.display(),
                            error = %e,
                            "FSKit mount candidate failed liveness probe, skipping"
                        );
                    }
                },
                Err(e) => {
                    tracing::debug!(
                        path = %candidate.display(),
                        error = %e,
                        "Failed to create FSKit control client for candidate, skipping"
                    );
                }
            }
        }

        None
    }

    /// Try to save a FSKit session's device info to the resource pool.
    ///
    /// When an owned FSKit mount is being cleaned up, this method attempts to
    /// save the backing device and image path to the resource pool instead of
    /// tearing them down. This allows subsequent workspace creations to reuse
    /// the pre-provisioned device, skipping the slow mkfile + hdiutil attach step.
    ///
    /// Returns `true` if the device was successfully saved to the pool,
    /// `false` if saving was not possible (no pool, no device info, save error).
    #[cfg(target_os = "macos")]
    fn try_save_fskit_to_pool(&self, fskit_session: &FSKitSession) -> bool {
        use agentharborfs::pool::{PoolEntry, PoolEntryState, PoolResourceType};

        // Extract device info from the FSKitMode if available
        let device_info = fskit_session.fskit_mode.as_ref().and_then(|mode| mode.device_info());

        let (device_path, image_path) = match device_info {
            Some(info) => info,
            None => {
                tracing::debug!("No device info available from FSKitMode, cannot save to pool");
                return false;
            }
        };

        // Access the resource pool from the provider state
        let guard = self._state.lock().expect("AgentHarborFS provider state poisoned");
        let pool = match guard.resource_pool.as_ref() {
            Some(pool) => pool,
            None => {
                tracing::debug!("Resource pool not available, skipping pool save");
                return false;
            }
        };

        // Create a pool entry for the device
        let entry = PoolEntry {
            id: generate_unique_id(),
            resource_type: PoolResourceType::SparseDevice,
            device_path: Some(device_path.clone()),
            mount_point: Some(fskit_session.mount_point.clone()),
            image_path: Some(image_path),
            created_at: std::time::SystemTime::now(),
            state: PoolEntryState::Ready,
            // We don't know the exact size here; use 0 as a sentinel.
            // The pool entry is primarily used for device reuse, not size tracking.
            size_bytes: 0,
        };

        match pool.save_entry(&entry) {
            Ok(()) => {
                tracing::info!(
                    pool_entry_id = %entry.id,
                    device_path = %device_path,
                    mount_point = %fskit_session.mount_point.display(),
                    "Saved FSKit device to resource pool for reuse"
                );
                true
            }
            Err(e) => {
                tracing::warn!(
                    error = %e,
                    device_path = %device_path,
                    "Failed to save FSKit device to resource pool (will tear down instead)"
                );
                false
            }
        }
    }

    /// Run an owned async operation from synchronous AgentHarborFS provider code.
    ///
    /// `prepare_writable_workspace` and `cleanup` are synchronous trait methods,
    /// while the AgentHarborFS transport setup/teardown APIs are async. Calling
    /// `Runtime::block_on` from a thread that is already inside Tokio can panic,
    /// so active-runtime callers are bridged through a short-lived thread with
    /// its own runtime.
    #[cfg(target_os = "macos")]
    fn block_on_owned_future<F, T>(operation: &'static str, future: F) -> Result<T>
    where
        F: std::future::Future<Output = T> + Send + 'static,
        T: Send + 'static,
    {
        fn new_runtime(operation: &'static str) -> Result<tokio::runtime::Runtime> {
            tokio::runtime::Runtime::new().map_err(|err| {
                Error::provider(format!(
                    "Failed to create tokio runtime for {operation}: {err}"
                ))
            })
        }

        if tokio::runtime::Handle::try_current().is_ok() {
            let thread = std::thread::Builder::new()
                .name(format!("agentharborfs-{operation}"))
                .spawn(move || {
                    let rt = new_runtime(operation)?;
                    Ok(rt.block_on(future))
                })
                .map_err(|err| {
                    Error::provider(format!(
                        "Failed to spawn tokio bridge thread for {operation}: {err}"
                    ))
                })?;

            thread.join().map_err(|panic| {
                let message = panic
                    .downcast_ref::<&str>()
                    .copied()
                    .or_else(|| panic.downcast_ref::<String>().map(String::as_str))
                    .unwrap_or("unknown panic payload");
                Error::provider(format!(
                    "Tokio bridge thread panicked during {operation}: {message}"
                ))
            })?
        } else {
            let rt = new_runtime(operation)?;
            Ok(rt.block_on(future))
        }
    }

    /// Whether owned FSKit mounts may be retained in the resource pool.
    ///
    /// The pool currently has metadata primitives for mounted FSKit resources,
    /// but `prepare_fskit_workspace` does not acquire those entries. Keeping a
    /// live owned mount during cleanup therefore leaks mounted filesystems
    /// without providing reuse. Keep this disabled until acquisition and stale
    /// cleanup are implemented end to end.
    #[cfg(target_os = "macos")]
    fn preserve_owned_fskit_mounts_in_pool() -> bool {
        false
    }

    /// Execute a closure with access to the resource pool.
    ///
    /// This is the safe way to access the resource pool since it lives inside
    /// a Mutex-guarded state. Returns `None` if the pool is not available.
    #[cfg(target_os = "macos")]
    pub fn resource_pool_with<F, R>(&self, f: F) -> Option<R>
    where
        F: FnOnce(&agentharborfs::pool::ResourcePool) -> R,
    {
        let guard = self._state.lock().expect("AgentHarborFS provider state poisoned");
        guard.resource_pool.as_ref().map(f)
    }

    /// Prepare a writable workspace using FSKit (macOS 15.4+).
    ///
    /// FSKit mode is fundamentally different from FUSE and Interpose because:
    /// - **No daemon IPC**: The mount is created in-process via `FSKitMode::setup()`
    /// - **No daemon socket**: No need for socket discovery or daemon connection
    /// - **In-process mounting**: Uses `mount -F` directly with a backing disk image
    ///
    /// The workspace provides a mounted filesystem where the agent can read/write
    /// files. Snapshot and branch operations are not yet supported through FSKit
    /// and will return errors if attempted.
    ///
    /// **Mount reuse**: Before creating a new mount, this function checks for an
    /// existing FSKit mount via `discover_existing_fskit_mount()`. If found, it
    /// reuses the mount (creating only a new branch), avoiding the overhead of
    /// `hdiutil attach` + `mount -F` on every workspace preparation.
    #[cfg(target_os = "macos")]
    fn prepare_fskit_workspace(
        &self,
        repo: &Path,
        mode: WorkingCopyMode,
    ) -> Result<PreparedWorkspace> {
        let requested_mode = match mode {
            WorkingCopyMode::Isolated | WorkingCopyMode::CowOverlay => WorkingCopyMode::CowOverlay,
            other => return Self::unsupported_mode(other),
        };

        // Step 1: Check that the FSKit extension is registered and active.
        if !agentharborfs::modes::is_fskit_extension_active() {
            return Err(Error::provider(
                "AgentHarborFS FSKit extension is not active. \
                 Ensure the AgentHarbor app is installed and the extension is \
                 enabled in System Settings > General > Login Items & Extensions > \
                 File System Extensions. For development, also run: \
                 sudo systemextensionsctl developer on",
            ));
        }

        // Step 2: Try to discover and reuse an existing FSKit mount.
        // If found, we skip the expensive hdiutil + mount -F setup.
        let (mount_point, mut fskit_mode, owns_mount) =
            if let Some(existing_mount) = Self::discover_existing_fskit_mount() {
                tracing::info!(
                    mount_point = %existing_mount.display(),
                    "Reusing existing FSKit mount"
                );
                (existing_mount, None, false)
            } else {
                // No existing mount found — create a new one. FSKitMode::setup()
                // is async, so we drive it from a helper that is safe both in
                // synchronous callers and when cleanup is invoked inside Tokio.
                let fskit_mode = agentharborfs::FSKitMode::new();
                let config = agentharborfs::ModeConfig::default()
                    .with_base_dir(repo.to_path_buf())
                    .with_sparse_device_size_mb(self.sparse_device_size_mb)
                    .with_bump_allocator(self.use_bump_allocator);

                let (fskit_mode, setup_result) =
                    Self::block_on_owned_future("FSKit setup", async move {
                        let setup_result = fskit_mode.setup(&config).await;
                        (fskit_mode, setup_result)
                    })?;
                let setup_result = setup_result.map_err(|e| provider_error("FSKit setup", e))?;

                (setup_result.working_dir, Some(fskit_mode), true)
            };

        let setup_control_result = (|| -> Result<_> {
            // Step 3: Connect the control client to the FSKit extension's control file.
            let control = fskit_control::FSKitControlClient::new(&mount_point)?;

            // Step 3b: Configure the overlay root so the FsCore serves files
            // from the source repo as the lower (read-only) layer.
            control.set_overlay_root(repo)?;

            // Step 3c: If BumpAllocator mode is requested, configure the FsCore backstore
            // to use the backing device for data storage with kernel-assisted I/O.
            if self.use_bump_allocator {
                if let Some(ref fskit) = fskit_mode {
                    if let Some((device_path, _backing_image)) = fskit.device_info() {
                        control.configure_backstore(
                            std::path::Path::new(&device_path),
                            4096, // block_size - standard 4K alignment
                        )?;
                    } else {
                        tracing::warn!(
                            "BumpAllocator requested but device info not available from FSKitMode"
                        );
                    }
                } else {
                    tracing::warn!(
                        "BumpAllocator requested but FSKitMode not owned (reused mount)"
                    );
                }
            }

            // Step 4: Create the initial snapshot and branch for workspace isolation.
            let snapshot = control.snapshot_create(Some("initial"), None)?;
            let branch = control.branch_create(&snapshot.id, Some("workspace"))?;

            Ok((control, snapshot, branch))
        })();

        let (control, snapshot, branch) = match setup_control_result {
            Ok(result) => result,
            Err(err) => {
                if owns_mount {
                    if let Some(mode) = fskit_mode.take() {
                        if let Err(teardown_err) = Self::teardown_owned_fskit_mode(mode) {
                            return Err(Error::provider(format!(
                                "{err}; additionally failed to tear down FSKit mount {} after setup error: {teardown_err}",
                                mount_point.display()
                            )));
                        }
                    }
                }
                return Err(err);
            }
        };

        // Step 5: Register the session for cleanup tracking.
        let cleanup_token = generate_unique_id();
        let session = FSKitSession {
            fskit_mode,
            control: control.clone(),
            cleanup_token: cleanup_token.clone(),
            mount_point: mount_point.clone(),
            source_repo: repo.to_path_buf(),
            branch_id: branch.id.clone(),
            current_snapshot: Mutex::new(Some(snapshot.id.clone())),
            owns_mount,
            pool_entry_id: None,
        };

        self._state
            .lock()
            .expect("AgentHarborFS provider state poisoned")
            .sessions
            .insert(cleanup_token.clone(), MacOsSession::FSKit(session));

        let branch_exec_path = compute_branch_root_exec_path(&mount_point, &branch.id);

        tracing::info!(
            provider = "AgentHarborFS",
            mode = "FSKit",
            mount_point = %mount_point.display(),
            branch_exec_path = %branch_exec_path.display(),
            source_repo = %repo.display(),
            "Successfully prepared FSKit workspace"
        );

        Ok(PreparedWorkspace {
            exec_path: branch_exec_path,
            working_copy: requested_mode,
            provider: SnapshotProviderKind::AgentHarborFs,
            cleanup_token,
        })
    }

    /// Prepare a writable workspace using an existing AgentHarborFS daemon socket
    /// Prepare a Windows **WinFsp (KBP) transport** workspace — the
    /// transport that ships to end users on this platform
    /// (`specs/Sandboxing/Local-Sandboxing-on-Windows.md` § 1.1).
    ///
    /// Joins (or lazily spawns) the shared per-user
    /// `agentharborfs-winfsp-host`, creates a branch carrying the
    /// workspace's drive-relative prefix, and returns an `exec_path`
    /// inside that branch. The sandbox launcher then installs a
    /// per-process device map redirecting the workspace's drive letter at
    /// the branch root, so the child sees its workspace at the path it
    /// had outside the sandbox.
    ///
    /// The body is the pre-existing Windows behaviour, moved verbatim out
    /// of `prepare_writable_workspace`'s unconditional Windows block. It
    /// is now reached only when the effective mode is the WinFsp
    /// transport, instead of for every mode.
    #[cfg(target_os = "windows")]
    fn prepare_windows_winfsp_workspace(
        &self,
        repo: &Path,
        mode: WorkingCopyMode,
    ) -> Result<PreparedWorkspace> {
        // Windows instance of the cross-platform overlay +
        // worldview-swap model documented in
        // `specs/AgentHarborFS/AgentHarborFS.md` § "Conceptual Model"
        // and `specs/Sandboxing/Local-Sandboxing-on-Windows.md`
        // §1 + §5.1. On Windows the worldview-swap is `subst` /
        // `DefineDosDevice`: the user's source stays at its usual
        // drive letter (e.g. D:\code\repo) and the launcher
        // substs at launch time so the process sees its drive
        // backed by the AgentHarborFS branch overlay
        // (Z:\branches\<id>\...).
        //
        // Concretely: the source repo is NOT inside the AgentHarborFS
        // mount on Windows — that is a Linux/macOS-specific
        // launch pattern. The control-plane probe should resolve
        // the WinFsp control endpoint explicitly rather than
        // walking up the source repo's parents looking for an
        // `.agentharborfs/control` sentinel.
        //
        // Resolve the WinFsp control endpoint explicitly:
        //   1. AGENTHARBORFS_CONTROL_PATH env var (used by tests + manual
        //      benchmark runs to point at a specific mount's
        //      `.agentharborfs\control`),
        //   2. fall back to the canonical mount point from
        //      `get_default_mount_point()` (which itself honors
        //      `AGENTHARBORFS_FUSE_MOUNT_POINT`), joined with the
        //      `.agentharborfs\control` suffix the WinFsp host always
        //      exposes (see agentharborfs-winfsp-host/src/main.rs).
        //
        // Then delegate to `prepare_writable_workspace_with_socket`,
        // which on Windows opens the control file via the explicit
        // socket path rather than parent-walking the repo.
        let control_path = std::env::var("AGENTHARBORFS_CONTROL_PATH")
            .map(PathBuf::from)
            .unwrap_or_else(|_| {
                ah_domain_types::get_default_mount_point()
                    .join(".agentharborfs")
                    .join("control")
            });
        tracing::info!(
            control_path = %control_path.display(),
            "AgentHarborFS Windows: using control endpoint (override via AGENTHARBORFS_CONTROL_PATH)"
        );
        // Join the shared per-user mount, lazily spawning an
        // `agentharborfs-winfsp-host.exe` for the canonical default mount point
        // if nobody has yet.  This is the Phase 1 plumbing per
        // Auto-Daemonization.md; Phase 2 moves ownership into
        // `ah daemon serve`'s Windows path so the host outlives a single
        // CLI invocation.
        //
        // This call is UNCONDITIONAL — `ensure_process_winfsp_host` does
        // its own (bounded) control-file probe and returns early when a
        // host is already serving the mount.  It used to be guarded here
        // by `!control_path.exists()`, which meant a process that *reused*
        // an existing host never registered as a user of it: it skipped
        // the whole function, never joined the shared kill-on-close job,
        // and so the spawner's exit tore the mount down underneath it.
        // That is the defect behind the `sandbox_workspace_agentharborfs_windows`
        // timeouts; see `crate::winfsp_mount_lease`.
        //
        // When AGENTHARBORFS_CONTROL_PATH is set the override is honored as-is —
        // tests and manual bench runs that point at a foreign mount must
        // continue to work without spawning or joining anything.
        if std::env::var_os("AGENTHARBORFS_CONTROL_PATH").is_none() {
            ensure_process_winfsp_host(repo).map_err(|e| {
                // `{e:#}` — NOT `{e}`.  `ensure_process_winfsp_host` returns
                // an `anyhow::Error` whose interesting part is always the
                // *source* chain: the outermost layer is a bland
                // "spawning <exe>" / "preparing mount point <path>" context
                // added by `winfsp_host::spawn_host_and_wait`, and the
                // actual cause (`CreateFileW(...) failed: <os error>`,
                // `CreateProcessW failed: <os error>`) sits underneath it.
                // Crossing the provider boundary flattens the error into a
                // String, so using the default `Display` here discards
                // every cause permanently — which is how a bench-matrix
                // failure reported only
                //   "starting agentharborfs-winfsp-host: spawning D:\...\host.exe"
                // with the OS error that explained it nowhere to be found.
                Error::provider(format!("starting agentharborfs-winfsp-host: {e:#}"))
            })?;
        }
        self.prepare_writable_workspace_with_socket(repo, mode, &control_path)
    }

    /// Prepare a Windows **interpose transport** workspace.
    ///
    /// Interpose mode is a measurement instrument and a parity vehicle,
    /// not the shipping Windows transport — see
    /// `specs/Sandboxing/Local-Sandboxing-on-Windows.md` § 1.1.
    /// Its data path is FD forwarding: `fd_open` materializes an upper
    /// entry and `DuplicateHandle`s a real NTFS handle into the shim,
    /// after which **the kernel** serves open/write/read/mmap with the
    /// adapter never involved (`AgentHarborFS-Core.md:41-56`; asserted by
    /// `AgentHarborFS-Core-Testing.md` T4, implemented as
    /// `e2e_windows_sandbox_interpose_t4_zero_overhead_no_adapter_data_callbacks`).
    ///
    /// ## The one decision this function makes
    ///
    /// Whether the session also needs a **KBP (WinFsp) mount**. It needs
    /// one for exactly two purposes, and both are predicated on the same
    /// thing:
    ///
    ///  1. The § 5.8 safety-net device map needs a *resolvable* target
    ///     for the workspace's drive letter. Pointing it at the mount's
    ///     branch root is what makes an **unhooked** syscall aimed at the
    ///     workspace land in the session's own overlay instead of on the
    ///     host workspace — defence-in-depth behind the shim's hooks.
    ///  2. The T8 per-file fallback: when `fd_open` declines forwarding
    ///     with `FORWARDING_UNAVAILABLE`, the shim must still be able to
    ///     open *that file* through the mounted volume
    ///     (`AgentHarborFS-Core.md:54`). On Windows it reaches the mount
    ///     *through the same device map* — see
    ///     `agentharborfs-interpose-shim`'s `windows::kbp_fallback`.
    ///
    /// So the mount is installed **iff** the device map will be, which is
    /// what [`windows_interpose_safety_net_enabled`] answers — and that
    /// same function is what `ah-cli`'s `use_winfsp_overlay_redirect`
    /// consults, so the provider and the launcher cannot disagree about
    /// whether a mount exists. They previously could not disagree only by
    /// accident: the provider always mounted.
    ///
    /// ## What changes when the safety net is off
    ///
    /// Stated plainly, because it is a **reduction in defence-in-depth**
    /// and has to be a documented mode property rather than an accident:
    /// with `AGENTHARBORFS_INTERPOSE_SAFETY_NET=0` the workspace's drive
    /// letter is **not** redirected, so a syscall that escapes the shim's
    /// hook coverage reaches the **host workspace** directly instead of
    /// landing in the session's overlay. Isolation then rests entirely on
    /// the shim's hook coverage — which
    /// `Local-Sandboxing-on-Windows.md:303` names as the primary
    /// mechanism in this mode ("subst is NOT the primary isolation
    /// mechanism in `agentharborfs-interpose` mode — the shim's hook
    /// coverage is"), and which
    /// `e2e_windows_sandbox_interpose_no_safety_net_still_isolates` pins
    /// — but with no second line of defence. That is why this is **not**
    /// the default: the shim has a known, still-open coverage hole
    /// (Cygwin `fork()` overwrites Detours' entry-point stub, so forked
    /// children can run unhooked — `windows/resume_hook.rs:15-43`, whose
    /// fix is still dead code).
    ///
    /// What *is* new is that this configuration no longer pays for a
    /// mount it cannot use. Previously an interpose session spawned an
    /// `agentharborfs-winfsp-host`, created a branch, and returned an
    /// `exec_path` inside that branch **even with the device map off** —
    /// a host process, a second `FsCore` with a disjoint upper layer, and
    /// a branch that nothing ever resolved through. Now the session runs
    /// with no mount at all, which is both cheaper and the clean
    /// instrument the `FsCore`-versus-transport split needs: with no
    /// mount there is no adapter, so adapter operations are not merely
    /// idle, they are absent.
    #[cfg(target_os = "windows")]
    fn prepare_windows_interpose_workspace(
        &self,
        repo: &Path,
        mode: WorkingCopyMode,
    ) -> Result<PreparedWorkspace> {
        let requested_mode = match mode {
            WorkingCopyMode::Isolated | WorkingCopyMode::CowOverlay => WorkingCopyMode::CowOverlay,
            other => return Self::unsupported_mode(other),
        };

        if windows_interpose_safety_net_enabled() {
            tracing::info!(
                workspace = %repo.display(),
                safety_net = true,
                "AgentHarborFS Windows interpose: mounting a KBP volume as the \
                 §5.8 device-map target and the T8 per-file fallback target"
            );
            return self.prepare_windows_winfsp_workspace(repo, mode);
        }

        tracing::warn!(
            workspace = %repo.display(),
            safety_net = false,
            "AgentHarborFS Windows interpose: safety net DISABLED — no WinFsp \
             mount and no drive-letter redirect will be installed. Isolation \
             rests entirely on the interpose shim's hook coverage; an unhooked \
             syscall naming a workspace path reaches the HOST workspace. This \
             also disables the T8 per-file KBP fallback, so a declined \
             fd_open fails closed instead of opening via the mount."
        );

        // No branch, no mount, nothing to tear down. The cleanup token is
        // deliberately a distinct, self-describing shape: it must NOT
        // parse as a `fuse_cleanup_token`, or `cleanup()` would try to
        // open a control endpoint for a mount that was never created.
        // Token shapes `cleanup()` does not recognise are a no-op there,
        // which is the correct behaviour for a session with no
        // provider-side resources.
        let cleanup_token = format!(
            "{AGENTHARBORFS_INTERPOSE_DIRECT_CLEANUP_PREFIX}{}",
            repo.display()
        );

        Ok(PreparedWorkspace {
            // The child runs at its real workspace path. Every write it
            // makes through a hooked call is routed to the interpose
            // daemon's backstore; see `ah-cli`'s
            // `spawn_windows_interpose_daemon`.
            exec_path: repo.to_path_buf(),
            working_copy: requested_mode,
            provider: SnapshotProviderKind::AgentHarborFs,
            cleanup_token,
        })
    }

    pub fn prepare_writable_workspace_with_socket(
        &self,
        repo: &Path,
        mode: WorkingCopyMode,
        socket_path: &Path,
    ) -> Result<PreparedWorkspace> {
        self.prepare_writable_workspace_with_policy(
            repo,
            mode,
            socket_path,
            self.path_policy.as_ref(),
        )
    }

    /// Like [`prepare_writable_workspace_with_socket`] but additionally
    /// records a per-branch
    /// [`agentharborfs_core::config::PathPolicyConfig`] on the new branch so
    /// the spec §5.2 path classes (workspace / overlay-backed cache /
    /// read-only passthrough / persistent carve-out / blacklisted /
    /// default-deny) are enforced per-session.  The sandbox always
    /// calls this variant; the legacy entry point keeps the old
    /// "no per-branch policy override" behaviour for callers that
    /// don't need it.
    pub fn prepare_writable_workspace_with_policy(
        &self,
        repo: &Path,
        mode: WorkingCopyMode,
        socket_path: &Path,
        // Used on Windows for branch_create_with_policy; consumed by
        // AgentHarborFS host on macOS/Linux via the legacy daemon-side policy.
        #[cfg_attr(any(target_os = "macos", target_os = "linux"), allow(unused_variables))]
        path_policy: Option<&agentharborfs_core::PathPolicyConfig>,
    ) -> Result<PreparedWorkspace> {
        if !Self::experimental_flag_enabled() {
            return Err(Error::provider(
                "AgentHarborFS provider is not available on this platform",
            ));
        }

        if !repo.exists() {
            tracing::debug!(
                repo = %repo.display(),
                "AgentHarborFS prepare_writable_workspace_with_socket: repository path missing"
            );
            return Err(Error::provider(format!(
                "AgentHarborFS repository path does not exist: {}",
                repo.display()
            )));
        }
        if !repo.is_dir() {
            tracing::debug!(
                repo = %repo.display(),
                "AgentHarborFS prepare_writable_workspace_with_socket: repository path not a directory"
            );
            return Err(Error::provider(format!(
                "AgentHarborFS repository path is not a directory: {}",
                repo.display()
            )));
        }

        match self.platform {
            PlatformSupport::Supported => {}
            PlatformSupport::Unsupported(reason) => {
                return Err(Error::provider(reason));
            }
        }

        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            let requested_mode = match mode {
                WorkingCopyMode::Isolated | WorkingCopyMode::CowOverlay => {
                    WorkingCopyMode::CowOverlay
                }
                other => return Self::unsupported_mode(other),
            };

            let harness = runtime::AgentHarborFsHarness::connect_to_socket(socket_path, repo, None)
                .map_err(|e| {
                    provider_error(
                        "connect to the AgentHarborFS daemon at the requested socket",
                        e,
                    )
                })?;

            let workspace = self.prepare_agentharborfs_workspace(harness, repo, requested_mode)?;

            tracing::info!(
                agentharborfs_socket = %socket_path.display(),
                "Successfully prepared AgentHarborFS workspace with existing daemon"
            );

            Ok(workspace)
        }

        #[cfg(target_os = "windows")]
        {
            let requested_mode = match mode {
                WorkingCopyMode::Isolated | WorkingCopyMode::CowOverlay => {
                    WorkingCopyMode::CowOverlay
                }
                other => return Self::unsupported_mode(other),
            };

            // Create workspace from explicit socket path (for external workspaces outside FUSE mount)
            let workspace = fuse::FuseWorkspace::from_socket(socket_path, repo)?;
            let control = workspace.control.clone();

            // Create new snapshot and branch from default branch state.
            // Note: In FUSE mode, branch_bind is not needed - access happens via /branches/<id>/... paths
            //
            // Pass the workspace's drive-relative POSIX prefix on
            // branch_create so the AgentHarborFS WinFsp host lays out this
            // branch with the workspace files at the prefix path inside
            // the branch (e.g. `branches/<id>/ah/dev/agent-harbor/...`).
            // The Windows sandbox then installs a per-process device map
            // that redirects the workspace's drive letter to the branch
            // root, so the child sees its CWD at the original host path.
            // See `specs/AgentHarborFS/AgentHarborFS-Per-process-FS-mounts.md`.
            let snapshot = control.snapshot_create(None, None)?;
            let branch_name = format!("branch-{}", generate_unique_id());
            let workspace_prefix = Some(agentharborfs_core::config::workspace_prefix_for_path(
                &workspace.workspace_path,
            ));
            let branch = control.branch_create_with_policy(
                &snapshot.id,
                Some(&branch_name),
                workspace_prefix,
                path_policy,
            )?;

            let cleanup_token = fuse_cleanup_token(&branch.id, &workspace.mount_root);
            let session = FuseSession {
                control,
                cleanup_token: cleanup_token.clone(),
                workspace_path: workspace.workspace_path.clone(),
                mount_root: workspace.mount_root.clone(),
                branch_id: branch.id.clone(),
                current_snapshot: Mutex::new(Some(snapshot.id)),
                mode: requested_mode,
                readonly_exports: Vec::new(),
            };

            self._state
                .lock()
                .expect("AgentHarborFS provider state poisoned")
                .sessions
                .insert(cleanup_token.clone(), session);

            tracing::info!(
                agentharborfs_socket = %socket_path.display(),
                workspace_path = %workspace.workspace_path.display(),
                mount_root = %workspace.mount_root.display(),
                branch_id = %branch.id,
                "Successfully prepared AgentHarborFS workspace with existing daemon (Windows)"
            );

            // Return the per-branch exec path under the WinFSP mount, NOT the
            // bare mount root.  Without this, the sandbox child's CWD ends up
            // at the mount root (or, worse, at the external workspace_path on
            // plain NTFS) and every write lands outside the branch overlay —
            // the exact regression captured by `agentharborfs_prepare_snapshot_and_
            // cleanup_cycle_winfsp` and `agentharborfs_provider_matrix_winfsp`.  On
            // Linux/macOS the AH CLI bind-mounts the branch view onto
            // `workspace_path` inside the sandbox's private mount namespace
            // so cwd = workspace_path resolves to the branch view; Windows
            // has no equivalent kernel primitive, so the sandbox child must
            // be launched with cwd = the explicit branch exec_path instead.
            let branch_exec_path = compute_branch_exec_path(
                &workspace.mount_root,
                &workspace.workspace_path,
                &branch.id,
            );
            Ok(PreparedWorkspace {
                exec_path: branch_exec_path,
                working_copy: requested_mode,
                provider: SnapshotProviderKind::AgentHarborFs,
                cleanup_token,
            })
        }

        #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
        {
            let _ = repo;
            let _ = mode;
            let _ = socket_path;
            Err(Error::provider(
                "AgentHarborFS provider not available on this platform",
            ))
        }
    }
}

// On macOS/Linux, sessions can be interpose-based, FUSE-based, or FSKit-based
#[cfg(any(target_os = "macos", target_os = "linux"))]
enum MacOsSession {
    Interpose(AgentHarborFsSession),
    Fuse(FuseSession),
    #[cfg(target_os = "macos")]
    FSKit(FSKitSession),
}

/// Session state for an active FSKit mount.
///
/// FSKit mounts are in-process (no daemon IPC). The session holds the
/// `FSKitMode` instance whose async `teardown()` method must be called
/// during cleanup to unmount the filesystem and detach the backing device.
///
/// When reusing an existing mount (`owns_mount == false`), the session does
/// not own the `FSKitMode` lifecycle — cleanup only deletes the branch.
#[cfg(target_os = "macos")]
struct FSKitSession {
    /// The FSKitMode instance managing the mount lifecycle.
    /// `None` when reusing an existing mount (we don't own the mount).
    fskit_mode: Option<agentharborfs::FSKitMode>,
    /// Control client for SSZ control plane operations (snapshots, branches).
    control: fskit_control::FSKitControlClient,
    /// Cleanup token for this session (used as the HashMap key;
    /// retained here for consistency with other session types).
    #[allow(dead_code)]
    cleanup_token: String,
    /// Path where the FSKit filesystem is mounted (inside a temp dir).
    mount_point: PathBuf,
    /// The original repository path passed to prepare_fskit_workspace.
    source_repo: PathBuf,
    /// Branch ID for this workspace.
    branch_id: String,
    /// Current snapshot tracked for this session.
    current_snapshot: Mutex<Option<String>>,
    /// Whether this session created (and owns) the mount.
    /// If `true`, teardown will unmount the filesystem.
    /// If `false`, cleanup only deletes the branch.
    owns_mount: bool,
    /// If this session was acquired from the resource pool, the pool entry ID.
    /// Used during cleanup to release the device back to the pool.
    #[allow(dead_code)]
    pool_entry_id: Option<String>,
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
struct AgentHarborFsState {
    sessions: HashMap<String, MacOsSession>,
    /// Resource pool for pre-provisioned block devices (FSKit).
    /// When present, owned FSKit sessions may return their device to the pool
    /// on cleanup instead of tearing it down, enabling faster subsequent workspace creation.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    resource_pool: Option<agentharborfs::pool::ResourcePool>,
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
impl Default for AgentHarborFsState {
    fn default() -> Self {
        let pool = match agentharborfs::pool::ResourcePool::try_default() {
            Ok(pool) => {
                tracing::debug!(
                    pool_dir = %agentharborfs::pool::ResourcePool::default_pool_dir().display(),
                    "Initialized FSKit resource pool"
                );
                Some(pool)
            }
            Err(e) => {
                tracing::debug!(
                    error = %e,
                    "Failed to initialize FSKit resource pool (non-fatal, pool disabled)"
                );
                None
            }
        };
        Self {
            sessions: HashMap::new(),
            resource_pool: pool,
        }
    }
}

#[cfg(target_os = "windows")]
#[derive(Default)]
struct AgentHarborFsState {
    sessions: HashMap<String, FuseSession>,
}

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
#[derive(Default)]
struct AgentHarborFsState {}

#[cfg(any(target_os = "macos", target_os = "linux"))]
struct AgentHarborFsSession {
    harness: runtime::AgentHarborFsHarness,
    supervisor_session: Option<runtime::SupervisorSessionOwnership>,
    cleanup_token: String,
    workspace_path: PathBuf,
    source_repo: PathBuf,
    branch_id: String,
    current_snapshot: Mutex<Option<String>>,
    mode: WorkingCopyMode,
    readonly_exports: Vec<ReadonlyExport>,
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
impl AgentHarborFsSession {
    fn release_exports(&self) -> Result<()> {
        if self.readonly_exports.is_empty() {
            return Ok(());
        }

        let mut client = self.harness.connect().map_err(|e| {
            provider_error(
                "connect to the AgentHarborFS daemon control socket to release readonly exports",
                e,
            )
        })?;
        let mut errors = Vec::new();

        for export in &self.readonly_exports {
            if let Err(err) = client.snapshot_export_release(&export.cleanup_token) {
                // `{err:#}` — the client is `anyhow`-based, so plain `{err}`
                // would report only the outermost context and drop the reason
                // the release actually failed. See [`provider_error`].
                errors.push(format!("{}: {err:#}", export.cleanup_token));
            }
        }

        if errors.is_empty() {
            Ok(())
        } else {
            Err(Error::provider(format!(
                "failed to release AgentHarborFS readonly exports: {}",
                errors.join("; ")
            )))
        }
    }

    fn finish_cleanup(&mut self) -> Result<()> {
        let export_cleanup = self.release_exports();
        let supervisor_cleanup = self
            .supervisor_session
            .as_mut()
            .map(runtime::SupervisorSessionOwnership::finish_cleanup)
            .unwrap_or(Ok(()))
            .map_err(|err| {
                provider_error("release AgentHarborFS supervisor session ownership", err)
            });

        match (export_cleanup, supervisor_cleanup) {
            (Ok(()), Ok(())) => Ok(()),
            (Err(err), Ok(())) | (Ok(()), Err(err)) => Err(err),
            (Err(export_err), Err(supervisor_err)) => Err(Error::provider(format!(
                "AgentHarborFS export cleanup failed: {export_err}; supervisor cleanup also failed: {supervisor_err}"
            ))),
        }
    }
}

// FUSE module is available on both Linux and macOS.
/// Compute the branch-specific exec_path for a workspace within a FUSE mount.
///
/// Given a workspace path (which may be at the mount root or inside a branch
/// directory), this function computes the path through the specified branch
/// that provides access to the same VFS content with branch-level isolation.
///
/// For example:
/// - workspace at `<mount>/project` → `<mount>/branches/<branch>/project`
/// - workspace at `<mount>/branches/000.../project` → `<mount>/branches/<branch>/project`
///
/// # Windows
///
/// On Windows the WinFsp host lays out branches with the workspace's full
/// drive-relative POSIX prefix — `agentharborfs_core::config::workspace_prefix_for_path`
/// is passed to `branch_create_with_policy` in this same file — so the branch
/// content lives at `<mount>/branches/<id>/<drive-relative-workspace>` REGARDLESS
/// of whether the workspace is inside or outside the mount root. Even when the
/// caller placed the workspace under the mount (e.g. tests that stage source
/// files inside the AgentHarborFS overlay), stripping just the mount-root prefix
/// would land at a "ghost" `<mount>/branches/<id>/<basename>` directory that
/// WinFsp does not expose — CreateProcess with that as `lpCurrentDirectory`
/// then fails with `ERROR_DIRECTORY` (Windows os error 267), which surfaces as
/// "Failed to spawn agent process … The directory name is invalid."
/// The Linux/macOS FUSE and FSKit hosts use mount-relative layouts, so the
/// legacy strip-prefix behaviour is preserved on those targets.
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
fn compute_branch_exec_path(mount_root: &Path, workspace_path: &Path, branch_id: &str) -> PathBuf {
    let branches_prefix = mount_root.join("branches");

    #[cfg(target_os = "windows")]
    let relative_path = {
        // If the workspace is nested under an *existing* branch dir
        // (`<mount>/branches/<old_branch>/<subpath>`), preserve the
        // existing behaviour of re-parenting under the new branch:
        // the subpath is already stored using the branch's internal
        // (drive-relative) layout, and re-encoding it here would double
        // the workspace_prefix inside the new branch.
        workspace_path
            .strip_prefix(&branches_prefix)
            .ok()
            .and_then(|p| {
                let mut comps = p.components();
                comps.next(); // skip the old branch ID
                let remainder = comps.as_path();
                if remainder.as_os_str().is_empty() {
                    None
                } else {
                    Some(remainder.to_path_buf())
                }
            })
            .unwrap_or_else(|| {
                // Otherwise start with the workspace's drive-relative
                // components — matches the branch layout produced by
                // `workspace_prefix_for_path` in the Windows branch-create
                // path above.
                let base = drive_relative_components(workspace_path);
                // When the workspace lives INSIDE the mount root (e.g.
                // tests that stage source dirs at `<mount>/.tmpXXX`),
                // the branch's workspace_prefix remaps the mount's
                // workspace (which itself is exposed via the mount's own
                // workspace_prefix — e.g. `/ah/dev/agent-harbor`) to a
                // new location, so files that already lived inside the
                // mount workspace at `<mount>/<rel>/*` show up in the
                // branch at `<branch>/<drive_relative(workspace)>/<rel>/*`
                // — one extra level of nesting.  Add that suffix so the
                // exec_path lands on the SAME level as the workspace's
                // pre-branch files (e.g. read-through of `.seed_file`
                // seeded into the source dir), matching what
                // Windows CreateProcess sees when it opens the CWD.
                // See `specs/AgentHarborFS/AgentHarborFS-Per-process-FS-mounts.md`.
                match workspace_path.strip_prefix(mount_root) {
                    Ok(rel) if !rel.as_os_str().is_empty() => base.join(rel),
                    _ => base,
                }
            })
    };

    #[cfg(not(target_os = "windows"))]
    let relative_path = workspace_path
        .strip_prefix(&branches_prefix)
        .ok()
        .map(|p| {
            // p is `<old_branch_id>/subpath/...`, skip the branch ID component.
            // An empty remainder is the old branch's root, which re-parents
            // to the new branch's root.
            let mut comps = p.components();
            comps.next(); // skip the old branch ID
            comps.as_path().to_path_buf()
        })
        .or_else(|| {
            // Path is at the mount root level: relative to mount root
            workspace_path
                .strip_prefix(mount_root)
                .ok()
                .filter(|p| !p.as_os_str().is_empty())
                .map(|p| p.to_path_buf())
        })
        .unwrap_or_else(|| {
            // Workspace is OUTSIDE the mount root — typical on Windows where
            // the workspace lives on D:\ and the mount on C:\.  In this
            // case the WinFsp host exposes the workspace at its drive-
            // shaped path inside the branch (see `FsConfig::workspace_prefix`
            // and `specs/AgentHarborFS/AgentHarborFS-Per-process-FS-mounts.md`),
            // so the branch exec_path must include the workspace's drive-
            // relative components — otherwise cwd-into-exec_path lands at
            // the branch root which is now a ghost directory.
            drive_relative_components(workspace_path)
        });

    mount_root.join("branches").join(branch_id).join(&relative_path)
}

/// The branch whose directory holds `workspace_path` in the mount at
/// `mount_root` (`<mount>/branches/<id>/…`), or `None` for a workspace at the
/// mount's root level or outside it.
///
/// A workspace inside a branch directory is that branch's working copy, so a
/// new branch of it must be made from a snapshot of that branch, not of the
/// mount's default branch (`specs/CLI/snapshot.md` § `ah branch create`,
/// "Parent"; `specs/AgentHarborFS/Branch-Directory-Architecture.md`).
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
fn enclosing_branch_of_workspace(mount_root: &Path, workspace_path: &Path) -> Option<String> {
    let inside = workspace_path.strip_prefix(mount_root.join("branches")).ok()?;
    match inside.components().next()? {
        std::path::Component::Normal(id) => Some(id.to_string_lossy().into_owned()),
        _ => None,
    }
}

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
#[allow(dead_code)]
fn compute_branch_root_exec_path(mount_root: &Path, branch_id: &str) -> PathBuf {
    mount_root.join("branches").join(branch_id)
}

/// Drive-relative components of an absolute path: drops the drive-letter
/// `Prefix` and the root separator, keeps everything else.
///
/// `D:\ah\dev\agent-harbor`     → `ah\dev\agent-harbor`
/// `\\?\C:\Users\u\code`        → `Users\u\code`
/// `/home/u/proj`               → `home/u/proj`
fn drive_relative_components(path: &Path) -> PathBuf {
    // Normalize manually rather than via `Path::components()`: on a POSIX host
    // the standard parser treats a Windows-shaped path such as
    // `D:\ah\dev\agent-harbor` as a single opaque `Normal` component (it does
    // not recognise `\` as a separator nor `D:` as a drive `Prefix`), so it
    // cannot strip the drive. Since this path math runs on Linux/macOS to lay
    // out branch exec paths for Windows workspaces (and vice versa), split on
    // BOTH separators and drop a verbatim (`\\?\`) prefix, a leading
    // drive-letter (`X:`) component, and root / `.` / `..` segments — host
    // independently. Re-pushing the kept segments yields the platform's own
    // separator (forward slash on POSIX, backslash on Windows).
    let raw = path.to_string_lossy();
    let raw = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
    let mut out = PathBuf::new();
    for seg in raw.split(['/', '\\']) {
        if seg.is_empty() || seg == "." || seg == ".." {
            continue;
        }
        // Drop a leading drive-letter component (`C:`, `D:`, …); it can only
        // appear as the first segment, so only strip it while `out` is empty.
        if out.as_os_str().is_empty()
            && seg.len() == 2
            && seg.as_bytes()[1] == b':'
            && seg.as_bytes()[0].is_ascii_alphabetic()
        {
            continue;
        }
        out.push(seg);
    }
    out
}

#[cfg(test)]
mod compute_branch_exec_path_tests {
    use super::{
        compute_branch_exec_path, compute_branch_root_exec_path, drive_relative_components,
        enclosing_branch_of_workspace,
    };
    use std::path::{Path, PathBuf};

    // Linux/macOS FUSE/FSKit branches use mount-relative layouts, so the
    // exec_path here just re-parents the workspace under the branch.
    // Windows has a different (drive-relative) branch layout — see
    // `workspace_inside_mount_root_windows_uses_drive_relative`.
    #[test]
    #[cfg(not(target_os = "windows"))]
    fn workspace_at_mount_root() {
        let mount = Path::new("/tmp/agentharborfs-fuse/mount");
        let ws = Path::new("/tmp/agentharborfs-fuse/mount/project");
        let out = compute_branch_exec_path(mount, ws, "br1");
        assert_eq!(
            out,
            PathBuf::from("/tmp/agentharborfs-fuse/mount/branches/br1/project")
        );
    }

    #[test]
    fn branch_root_exec_path_does_not_append_mount_root() {
        let mount = Path::new("/tmp/agentharborfs-fskit/mount");
        let out = compute_branch_root_exec_path(mount, "br1");
        assert_eq!(
            out,
            PathBuf::from("/tmp/agentharborfs-fskit/mount/branches/br1")
        );
    }

    #[test]
    fn workspace_under_existing_branch_dir() {
        let mount = Path::new("/tmp/agentharborfs-fuse/mount");
        let ws = Path::new("/tmp/agentharborfs-fuse/mount/branches/old/project");
        let out = compute_branch_exec_path(mount, ws, "newbr");
        assert_eq!(
            out,
            PathBuf::from("/tmp/agentharborfs-fuse/mount/branches/newbr/project")
        );
    }

    /// A workspace that is an existing branch's root (the provider path of
    /// the enclosing branch a nested `ah branch create` snapshots) re-parents
    /// to the new branch's root, not to `branches/<new>/branches/<old>`.
    #[test]
    #[cfg(not(target_os = "windows"))]
    fn workspace_at_an_existing_branch_root() {
        let mount = Path::new("/tmp/agentharborfs-fuse/mount");
        let ws = Path::new("/tmp/agentharborfs-fuse/mount/branches/old");
        let out = compute_branch_exec_path(mount, ws, "newbr");
        assert_eq!(
            out,
            PathBuf::from("/tmp/agentharborfs-fuse/mount/branches/newbr")
        );
    }

    /// The branch a workspace inside a mount's branch directory lives in;
    /// none for a workspace at the mount root level or outside the mount.
    #[test]
    fn the_enclosing_branch_of_a_workspace_is_read_from_its_path() {
        let mount = Path::new("/tmp/agentharborfs-fuse/mount");
        for (ws, expected) in [
            ("/tmp/agentharborfs-fuse/mount/branches/old", Some("old")),
            (
                "/tmp/agentharborfs-fuse/mount/branches/old/project/src",
                Some("old"),
            ),
            ("/tmp/agentharborfs-fuse/mount/branches", None),
            ("/tmp/agentharborfs-fuse/mount/project", None),
            ("/elsewhere/project", None),
        ] {
            assert_eq!(
                enclosing_branch_of_workspace(mount, Path::new(ws)).as_deref(),
                expected,
                "{ws}"
            );
        }
    }

    #[test]
    #[cfg(target_os = "windows")]
    fn workspace_on_different_drive_windows() {
        let mount = Path::new(r"C:\Users\u\AppData\Local\AgentHarbor\agentharborfs");
        let ws = Path::new(r"D:\ah\dev\agent-harbor");
        let out = compute_branch_exec_path(mount, ws, "abc123");
        assert_eq!(
            out,
            PathBuf::from(
                r"C:\Users\u\AppData\Local\AgentHarbor\agentharborfs\branches\abc123\ah\dev\agent-harbor"
            )
        );
    }

    /// Windows: workspace INSIDE the mount root (e.g. a test that stages a
    /// source tempdir inside the AgentHarborFS overlay). The WinFsp branch still
    /// lays files out at the workspace's full drive-relative path — the
    /// legacy strip-of-mount-root here would produce
    /// `<mount>\branches\<id>\.tmpXXXX`, a directory WinFsp never
    /// materialises, so spawning an agent with that CWD used to fail with
    /// ERROR_DIRECTORY (Windows os error 267).
    ///
    /// The branch's workspace_prefix remaps the mount's own workspace to a
    /// new location, so pre-existing files that lived at
    /// `<mount>/<rel>/<file>` before the branch was created show up at
    /// `<branch>/<drive-relative-workspace>/<rel>/<file>` (one extra
    /// level).  The exec_path must include that suffix so read-through of
    /// files seeded into the source dir lines up with the CWD.
    #[test]
    #[cfg(target_os = "windows")]
    fn workspace_inside_mount_root_windows_double_nests_under_prefix() {
        let mount = Path::new(r"C:\Users\u\AppData\Local\AgentHarbor\agentharborfs");
        let ws = Path::new(r"C:\Users\u\AppData\Local\AgentHarbor\agentharborfs\.tmpqpee7x");
        let out = compute_branch_exec_path(mount, ws, "abc123");
        assert_eq!(
            out,
            PathBuf::from(
                r"C:\Users\u\AppData\Local\AgentHarbor\agentharborfs\branches\abc123\Users\u\AppData\Local\AgentHarbor\agentharborfs\.tmpqpee7x\.tmpqpee7x"
            )
        );
    }

    #[test]
    fn drive_relative_components_windows_style() {
        assert_eq!(
            drive_relative_components(Path::new(r"D:\ah\dev\agent-harbor")),
            PathBuf::from(if cfg!(windows) {
                r"ah\dev\agent-harbor"
            } else {
                "ah/dev/agent-harbor"
            })
        );
    }

    #[test]
    fn drive_relative_components_posix_style() {
        assert_eq!(
            drive_relative_components(Path::new("/home/u/proj")),
            PathBuf::from("home/u/proj")
        );
    }
}

// The WinFsp launcher's readiness check asks the host it started who it is
// through the same control-file transport (see `fuse::query_host_identity`).
#[cfg(target_os = "windows")]
pub(crate) use fuse::query_host_identity;

// On Linux, FUSE is the primary mechanism for AgentHarborFS.
// On macOS, FUSE can be used alongside or instead of interpose (requires macFUSE).
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
mod fuse {
    use super::*;
    use agentharborfs_proto::{Request, Response};
    use ssz::{Decode, Encode};
    use std::env;
    use std::fs::OpenOptions;
    use std::io;
    #[cfg(unix)]
    use std::os::fd::AsRawFd;
    #[cfg(target_os = "windows")]
    use std::os::windows::io::AsRawHandle;
    use std::time::Duration;
    #[cfg(target_os = "windows")]
    use windows_sys::Win32::Foundation::HANDLE;
    #[cfg(target_os = "windows")]
    use windows_sys::Win32::System::IO::DeviceIoControl;

    // IOCTL command for AgentHarborFS control operations.
    // On Linux glibc, ioctl request is c_ulong (u64 on x86_64).
    // On Linux musl, ioctl request is c_int (i32).
    // We use libc::Ioctl on Linux to ensure cross-libc compatibility.
    // The double cast (u32 -> i32 -> Ioctl) handles the value being > i32::MAX
    // by reinterpreting the bit pattern, which is correct for ioctl commands.
    // On macOS, libc::ioctl takes c_ulong directly (no Ioctl type alias).
    #[cfg(target_os = "linux")]
    const AGENTHARBORFS_IOCTL_CMD: libc::Ioctl = 0xD000_4146u32 as i32 as libc::Ioctl;
    #[cfg(target_os = "macos")]
    const AGENTHARBORFS_IOCTL_CMD: libc::c_ulong = 0xD000_4146 as libc::c_ulong;
    #[cfg(target_os = "windows")]
    // WinFSP requires a control code with custom DeviceType bit 0x8000 set and METHOD_BUFFERED.
    // Equivalent to CTL_CODE(0x8000, 0x800, METHOD_BUFFERED, FILE_ANY_ACCESS).
    const AGENTHARBORFS_IOCTL_CMD: u32 = 0x8000_2000;

    #[derive(Clone)]
    pub struct ControlClient {
        control_path: PathBuf,
    }

    #[derive(Clone)]
    pub struct FuseWorkspace {
        pub control: ControlClient,
        pub workspace_path: PathBuf,
        pub mount_root: PathBuf,
    }

    #[derive(Clone)]
    pub struct SnapshotRecord {
        pub id: String,
        pub label: Option<String>,
    }

    // Scaffolding for FUSE-based snapshot export (mirrors the working interpose path
    // in AgentHarborFsSession). Will be wired up when FUSE transport supports exports.
    #[derive(Clone)]
    #[allow(dead_code)]
    pub struct SnapshotExportRecord {
        pub path: PathBuf,
        pub cleanup_token: String,
    }

    #[derive(Clone)]
    pub struct BranchRecord {
        pub id: String,
        #[allow(dead_code)]
        pub label: Option<String>,
    }

    impl FuseWorkspace {
        pub fn discover(repo: &Path) -> Result<Self> {
            let absolute = if repo.is_absolute() {
                repo.to_path_buf()
            } else {
                env::current_dir()
                    .map_err(|err| {
                        Error::provider(format!(
                            "failed to resolve working directory while probing {}: {}",
                            repo.display(),
                            err
                        ))
                    })?
                    .join(repo)
            };
            let workspace_path = repo.canonicalize().unwrap_or(absolute);

            let mut cursor = workspace_path.as_path();
            loop {
                let control_path = cursor.join(".agentharborfs").join("control");
                if control_path.exists() {
                    let control = ControlClient::new(control_path)?;
                    return Ok(Self {
                        control,
                        workspace_path: workspace_path.clone(),
                        mount_root: cursor.to_path_buf(),
                    });
                }

                cursor = match cursor.parent() {
                    Some(parent) => parent,
                    None => {
                        return Err(Error::provider(format!(
                            "AgentHarborFS control file not found while probing {}. Ensure the path resides inside the mounted filesystem.",
                            repo.display()
                        )));
                    }
                };
            }
        }

        /// Create a FuseWorkspace from an AgentHarborFS control endpoint and external workspace path.
        /// This is used when the workspace is outside the FUSE mount (for bind-mount scenarios).
        ///
        /// The `control_endpoint` can be either:
        /// - A control file path (e.g., `{mount}/.agentharborfs/control`) - mount_root is derived by
        ///   stripping the `.agentharborfs/control` suffix
        /// - A daemon socket path - mount_root is derived from `DaemonPaths::default().mount_point()`
        #[allow(dead_code)] // Reserved for bind-mount scenarios and testing
        pub fn from_socket(control_endpoint: &Path, workspace_path: &Path) -> Result<Self> {
            // Determine if this is a control file path or daemon socket path
            let endpoint_str = control_endpoint.to_string_lossy();
            let (control_path, mount_root) = if endpoint_str.ends_with(".agentharborfs/control")
                || endpoint_str.ends_with(".agentharborfs\\control")
            {
                // It's a control file path - derive mount_root by stripping suffix
                let mount_root = control_endpoint
                    .parent() // .agentharborfs
                    .and_then(|p| p.parent()) // mount root
                    .ok_or_else(|| {
                        Error::provider(format!(
                            "Invalid control file path structure: {}",
                            control_endpoint.display()
                        ))
                    })?
                    .to_path_buf();
                (control_endpoint.to_path_buf(), mount_root)
            } else {
                // It's a daemon socket path - use DaemonPaths to get mount point
                let mount_root = ah_domain_types::get_default_mount_point();
                let control_path = mount_root.join(".agentharborfs").join("control");
                (control_path, mount_root)
            };

            tracing::debug!(
                control_endpoint = %control_endpoint.display(),
                mount_root = %mount_root.display(),
                control_path = %control_path.display(),
                "FuseWorkspace::from_socket deriving paths"
            );

            let control = ControlClient::new(control_path)?;

            let absolute_workspace = if workspace_path.is_absolute() {
                workspace_path.to_path_buf()
            } else {
                env::current_dir()
                    .map_err(|err| {
                        Error::provider(format!("failed to resolve working directory: {}", err))
                    })?
                    .join(workspace_path)
            };

            Ok(Self {
                control,
                workspace_path: absolute_workspace,
                mount_root,
            })
        }
    }

    /// Perform the raw request/response ioctl exchange against `control_path`.
    ///
    /// Split out of [`ControlClient::send_request`] so it can run on the
    /// watchdog thread that bounds it: both the `open` and the ioctl block
    /// indefinitely against a mount whose filesystem host has stopped
    /// answering, and a thread parked there cannot be reclaimed from user
    /// space.  Owning all of its inputs (an owned `PathBuf` is passed by the
    /// caller's clone, and `frame` is moved in) is what lets the caller
    /// abandon it safely on timeout.
    ///
    /// Returns the buffer with the response written over the request.
    fn control_ioctl_exchange(control_path: &Path, mut frame: Vec<u8>) -> Result<Vec<u8>> {
        let file = OpenOptions::new().read(true).write(true).open(control_path).map_err(|err| {
            Error::provider(format!(
                "failed to open AgentHarborFS control file {}: {}",
                control_path.display(),
                err
            ))
        })?;

        #[cfg(unix)]
        let result = {
            let fd = file.as_raw_fd();
            unsafe {
                libc::ioctl(
                    fd,
                    AGENTHARBORFS_IOCTL_CMD as _,
                    frame.as_mut_ptr() as *mut libc::c_void,
                )
            }
        };

        #[cfg(target_os = "windows")]
        let result = {
            let buffer_len = frame.len();
            let mut bytes_returned = 0u32;
            let ok = unsafe {
                DeviceIoControl(
                    file.as_raw_handle() as HANDLE,
                    AGENTHARBORFS_IOCTL_CMD,
                    frame.as_mut_ptr() as *mut core::ffi::c_void,
                    buffer_len as u32,
                    frame.as_mut_ptr() as *mut core::ffi::c_void,
                    buffer_len as u32,
                    &mut bytes_returned as *mut u32,
                    core::ptr::null_mut(),
                )
            };
            if ok == 0 { -1 } else { 0 }
        };
        drop(file);

        if result < 0 {
            return Err(Error::provider(format!(
                "AgentHarborFS ioctl failed for {}: {}",
                control_path.display(),
                io::Error::last_os_error()
            )));
        }
        Ok(frame)
    }

    /// The floor the ioctl buffer never shrinks below, on every platform:
    /// large enough for every existing small request (`host.identity`,
    /// `branch.bind`, …) and for responses to them, independent of how big
    /// the *outgoing* payload is.
    const IOCTL_BUFFER_FLOOR: usize = 4096;

    /// On Windows only: the hard ceiling on how large the ioctl buffer is
    /// allowed to grow to fit one outgoing payload.
    ///
    /// This is NOT a free choice: `DeviceIoControl`'s `nInBufferSize`/
    /// `nOutBufferSize` have no small limit of their own, but WinFsp does
    /// not transfer a `Control` call's buffers directly — the filter
    /// driver relays every `Control`/`DeviceControl` dispatch to the
    /// `agentharborfs-winfsp-host.exe` user-mode service through its own
    /// `FSP_FSCTL_TRANSACT_REQ`/`_RSP` exchange
    /// (`FspFsctlTransactFileSystemControlKind` / `DeviceControlKind`),
    /// and that exchange hard-caps the WHOLE message —header plus
    /// payload— at `winfsp_sys::FSP_FSCTL_TRANSACT_REQ_SIZEMAX` (16320) /
    /// `_RSP_SIZEMAX` (16384) bytes. A buffer sized past that is not a
    /// `DeviceIoControl` parameter problem; it fails inside WinFsp's own
    /// relay with `ERROR_INVALID_USER_BUFFER` (os error 1784), which is
    /// exactly what a real, heavily-used profile on this host hit when
    /// this fix first used an arbitrary 256 KiB ceiling instead of this
    /// one — see the regression test's measurement and
    /// `agent-harbor-pm/issues/2026-10-29-agentharborfs-control-channel-fixed-4096-buffer-rejects-real-profiles.md`.
    ///
    /// The payload margin below `_SIZEMAX` is the request/response
    /// struct's own header (`FSP_FSCTL_TRANSACT_REQ`/`_RSP`, everything
    /// before the variable-length buffer) plus this crate's own 4-byte
    /// length prefix; subtracting `size_of::<FSP_FSCTL_TRANSACT_REQ>()`
    /// mirrors how `winfsp-rs` itself computes
    /// `FSP_FSCTL_TRANSACT_REQ_BUFFER_SIZEMAX` for the same struct. Using
    /// the smaller of the request/response margins keeps one buffer size
    /// safe for both directions of the single request-then-response
    /// exchange `control_rpc` performs.
    #[cfg(target_os = "windows")]
    const IOCTL_BUFFER_CEILING: usize = {
        const REQ_MAX: usize = winfsp_sys::FSP_FSCTL_TRANSACT_REQ_SIZEMAX as usize
            - std::mem::size_of::<winfsp_sys::FSP_FSCTL_TRANSACT_REQ>();
        const RSP_MAX: usize = winfsp_sys::FSP_FSCTL_TRANSACT_RSP_SIZEMAX as usize
            - std::mem::size_of::<winfsp_sys::FSP_FSCTL_TRANSACT_RSP>();
        if REQ_MAX < RSP_MAX { REQ_MAX } else { RSP_MAX }
    };

    /// The buffer size for one ioctl exchange carrying `payload_len` bytes
    /// of outgoing request.
    ///
    /// On Windows, `AGENTHARBORFS_IOCTL_CMD` is a `CTL_CODE` (DeviceType +
    /// Function + METHOD_BUFFERED): the control code itself carries no
    /// transfer-size limit of its own at the `DeviceIoControl` layer — but
    /// see [`IOCTL_BUFFER_CEILING`] for the real limit one layer down, in
    /// WinFsp's own driver-to-service relay. Below that ceiling, the
    /// WinFsp host's `control` callback (`agentharborfs-winfsp-host/src/main.rs`)
    /// already accepts whatever-sized `input`/`output` slices WinFsp hands
    /// it, so the buffer can grow to fit the payload with no server-side
    /// change.
    ///
    /// On Linux/macOS, `AGENTHARBORFS_IOCTL_CMD` is built with the classic
    /// `_IOWR('A', 'F', <size>)` convention (see the comment on the
    /// constant's definition above), which bakes the transfer size into the
    /// command number's `_IOC_SIZE` field — 4096, matching
    /// [`IOCTL_BUFFER_FLOOR`]. Growing the buffer there without also
    /// minting a new command number (kept in lock-step with the FUSE host,
    /// and re-validated against the kernel's own ioctl-size handling) would
    /// at best transfer nothing extra and at worst silently truncate the
    /// payload, so Unix keeps the original fixed-size behavior unchanged;
    /// see the Linux/macOS follow-up noted in
    /// `agent-harbor-pm/issues/2026-10-29-agentharborfs-control-channel-fixed-4096-buffer-rejects-real-profiles.md`.
    fn control_frame_buffer_size(payload_len: usize) -> Result<usize> {
        let needed = payload_len + 4;
        #[cfg(target_os = "windows")]
        {
            if needed > IOCTL_BUFFER_CEILING {
                return Err(Error::provider(format!(
                    "AgentHarborFS control request too large ({payload_len} bytes, max {} bytes)",
                    IOCTL_BUFFER_CEILING - 4
                )));
            }
            Ok(needed.max(IOCTL_BUFFER_FLOOR))
        }
        #[cfg(not(target_os = "windows"))]
        {
            if needed > IOCTL_BUFFER_FLOOR {
                return Err(Error::provider(format!(
                    "AgentHarborFS control request too large ({payload_len} bytes)"
                )));
            }
            Ok(IOCTL_BUFFER_FLOOR)
        }
    }

    /// One framed request/response exchange over the control file at
    /// `control_path`, bounded by `timeout`. A [`Response::Error`] reply is
    /// returned as an error.
    fn control_rpc(control_path: &Path, request: Request, timeout: Duration) -> Result<Response> {
        // The ioctl exchanges one buffer that holds the request on the way
        // in and the response on the way out; see `control_frame_buffer_size`
        // for why its size can (Windows) or cannot (Unix) grow past the
        // original 4096-byte floor to fit a larger payload.
        let payload = request.as_ssz_bytes();
        let buffer_size = control_frame_buffer_size(payload.len())?;

        let mut frame = Vec::with_capacity(buffer_size);
        frame.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        frame.extend_from_slice(&payload);
        frame.resize(buffer_size, 0); // Ensure buffer is large enough for response

        // Run the blocking open+ioctl exchange under a deadline.  Both
        // halves are synchronous round-trips into the filesystem driver
        // serving the mount, so when the host behind that mount stops
        // answering — killed mid-request, suspended, deadlocked — they
        // never return and this process parks in the kernel until
        // something external kills it.  That is precisely how the
        // `sandbox_workspace_agentharborfs_windows` cases turned into ~20
        // anonymous 720-second nextest timeouts.  The macOS FSKit client
        // below already guards its equivalent exchange the same way; this
        // is the FUSE/WinFsp sibling.  See `crate::mount_probe`.
        let owned_path = control_path.to_path_buf();
        let frame = crate::mount_probe::run_bounded(
            "AgentHarborFS control RPC",
            control_path,
            timeout,
            move || control_ioctl_exchange(&owned_path, frame),
        )
        .map_err(|e| provider_error("AgentHarborFS control RPC", e))??;

        if frame.len() < 4 {
            return Err(Error::provider(
                "AgentHarborFS control response truncated".to_string(),
            ));
        }
        let mut len_bytes = [0u8; 4];
        len_bytes.copy_from_slice(&frame[..4]);
        let resp_len = u32::from_le_bytes(len_bytes) as usize;
        if resp_len == 0 || 4 + resp_len > frame.len() {
            return Err(Error::provider(format!(
                "invalid AgentHarborFS control response length {}",
                resp_len
            )));
        }

        let response = Response::from_ssz_bytes(&frame[4..4 + resp_len]).map_err(|err| {
            Error::provider(format!(
                "failed to decode AgentHarborFS control response: {:?}",
                err
            ))
        })?;

        if let Response::Error(err) = &response {
            return Err(Error::provider(format!(
                "AgentHarborFS control error: {} (errno={})",
                String::from_utf8_lossy(&err.error),
                err.code.unwrap_or_default()
            )));
        }

        Ok(response)
    }

    /// Ask the host serving the mount whose control file is `control_path`
    /// who it is ([`Request::HostIdentity`]), within `timeout`.
    ///
    /// For the WinFsp launcher's readiness check
    /// (`crate::winfsp_host::wait_for_host_ready`): the caller has already
    /// seen the control file, so this does not probe for it again.
    #[cfg(target_os = "windows")]
    pub(crate) fn query_host_identity(
        control_path: &Path,
        timeout: Duration,
    ) -> Result<agentharborfs_proto::HostIdentityResponse> {
        match control_rpc(control_path, Request::host_identity(), timeout)? {
            Response::HostIdentity(identity) => Ok(identity),
            other => Err(Error::provider(format!(
                "unexpected response to host_identity: {other:?}"
            ))),
        }
    }

    impl ControlClient {
        pub(super) fn new(control_path: PathBuf) -> Result<Self> {
            // Bounded: the control file lives ON the mount, so this predicate
            // is a synchronous round-trip into the filesystem driver and hangs
            // forever when the host stops answering (see `crate::mount_probe`).
            let present = crate::mount_probe::path_exists_bounded(&control_path)
                .map_err(|e| provider_error("probe the AgentHarborFS control file", e))?;
            if !present {
                return Err(Error::provider(format!(
                    "AgentHarborFS control file missing at {}",
                    control_path.display()
                )));
            }
            Ok(Self { control_path })
        }

        fn send_request(&self, request: Request) -> Result<Response> {
            control_rpc(
                &self.control_path,
                request,
                crate::mount_probe::control_rpc_timeout(),
            )
        }

        pub fn snapshot_create(
            &self,
            label: Option<&str>,
            branch_id: Option<&str>,
        ) -> Result<SnapshotRecord> {
            let request = Request::snapshot_create(
                label.map(|s| s.to_string()),
                branch_id.map(|s| s.to_string()),
            );
            match self.send_request(request)? {
                Response::SnapshotCreate(resp) => Ok(SnapshotRecord {
                    id: utf8_from_vec(resp.snapshot.id)?,
                    label: resp.snapshot.name.map(utf8_from_vec).transpose()?,
                }),
                other => Err(Error::provider(format!(
                    "unexpected response to snapshot_create: {:?}",
                    other
                ))),
            }
        }

        pub fn branch_create(&self, from: &str, name: Option<&str>) -> Result<BranchRecord> {
            self.branch_create_with_prefix(from, name, None)
        }

        /// Create a branch and record the workspace's drive-relative
        /// POSIX prefix.  See [`branch_create_with_policy`] for the
        /// fuller per-branch policy variant.
        pub fn branch_create_with_prefix(
            &self,
            from: &str,
            name: Option<&str>,
            workspace_prefix: Option<String>,
        ) -> Result<BranchRecord> {
            self.branch_create_with_policy(from, name, workspace_prefix, None)
        }

        /// Create a branch with the workspace prefix AND a per-branch
        /// [`agentharborfs_core::PathPolicyConfig`] (the spec §5.2 path-class
        /// tree compiled from sandbox CLI flags + ambient defaults).
        /// The host serialises the policy to JSON over the control
        /// channel; the daemon / WinFsp host store the parsed policy
        /// on the branch and consult it on every VFS access.
        ///
        /// See `specs/Sandboxing/Local-Sandboxing-on-Windows.md`
        /// §5.2 and
        /// `specs/AgentHarborFS/AgentHarborFS-Per-process-FS-mounts.md`.
        pub fn branch_create_with_policy(
            &self,
            from: &str,
            name: Option<&str>,
            workspace_prefix: Option<String>,
            path_policy: Option<&agentharborfs_core::PathPolicyConfig>,
        ) -> Result<BranchRecord> {
            let path_policy_json =
                match path_policy {
                    Some(p) => Some(serde_json::to_vec(p).map_err(|e| {
                        Error::provider(format!("serialising PathPolicyConfig: {e}"))
                    })?),
                    None => None,
                };
            let request = Request::branch_create_with_prefix_and_policy(
                from.to_string(),
                name.map(|value| value.to_string()),
                workspace_prefix,
                path_policy_json,
            );
            match self.send_request(request)? {
                Response::BranchCreate(resp) => Ok(BranchRecord {
                    id: utf8_from_vec(resp.branch.id)?,
                    label: resp.branch.name.map(utf8_from_vec).transpose()?,
                }),
                other => Err(Error::provider(format!(
                    "unexpected response to branch_create: {:?}",
                    other
                ))),
            }
        }

        /// Bind a process to a branch (interpose mode only).
        /// In FUSE mode, branch binding is not needed - access happens via /branches/<id>/... paths.
        #[allow(dead_code)]
        pub fn branch_bind(&self, branch: &str, pid: Option<u32>) -> Result<()> {
            let request = Request::branch_bind(branch.to_string(), pid);
            match self.send_request(request)? {
                Response::BranchBind(_) => Ok(()),
                other => Err(Error::provider(format!(
                    "unexpected response to branch_bind: {:?}",
                    other
                ))),
            }
        }

        /// Delete a branch and reclaim its storage.
        ///
        /// This is used during cleanup after a sandbox session ends. The branch must
        /// not have any bound processes (they should be unbound first or will fail
        /// with EBUSY), unless `force` is set.
        ///
        /// # F18: Branch Cleanup
        /// This is part of the bind-mount approach for AgentHarborFS isolation. When a sandbox
        /// exits, its mount namespace is destroyed (taking the bind mount with it).
        /// This method is then called to delete the branch and reclaim storage.
        pub fn branch_delete(&self, branch: &str) -> Result<()> {
            // Don't force deletion - require processes to be unbound first
            let request = Request::branch_delete(branch.to_string(), false);
            match self.send_request(request)? {
                Response::BranchDelete(_) => Ok(()),
                other => Err(Error::provider(format!(
                    "unexpected response to branch_delete: {:?}",
                    other
                ))),
            }
        }

        /// Unbind the current process from whatever branch it's bound to.
        ///
        /// This is used before branch deletion to ensure no processes are bound to
        /// the branch. Note: The current protocol only supports unbinding by PID,
        /// not by branch ID. The caller should track which processes are bound.
        ///
        /// # F18: Branch Cleanup
        /// Part of the cleanup sequence for AgentHarborFS sandbox sessions.
        #[allow(dead_code)] // Reserved for future use in cleanup
        pub fn branch_unbind(&self, pid: Option<u32>) -> Result<()> {
            let request = Request::branch_unbind(pid);
            match self.send_request(request)? {
                Response::BranchUnbind(_) => Ok(()),
                other => Err(Error::provider(format!(
                    "unexpected response to branch_unbind: {:?}",
                    other
                ))),
            }
        }

        pub fn snapshot_list(&self) -> Result<Vec<SnapshotRecord>> {
            match self.send_request(Request::snapshot_list())? {
                Response::SnapshotList(resp) => resp
                    .snapshots
                    .into_iter()
                    .map(|info| {
                        Ok(SnapshotRecord {
                            id: utf8_from_vec(info.id)?,
                            label: info.name.map(utf8_from_vec).transpose()?,
                        })
                    })
                    .collect(),
                other => Err(Error::provider(format!(
                    "unexpected response to snapshot_list: {:?}",
                    other
                ))),
            }
        }

        /// Per-snapshot disk-cost figures (Milestone 3 —
        /// AgentHarborFS-FUSE per-snapshot byte counter, 2026-06-01).
        ///
        /// `(used_bytes, referenced_bytes)`:
        ///   * `used_bytes` — bytes that would be reclaimed if this
        ///     snapshot were destroyed (this snapshot is the sole
        ///     referrer for the underlying `ContentId`s).
        ///   * `referenced_bytes` — total content reachable from
        ///     the snapshot root, no refcount filtering.
        ///
        /// Backs `AgentHarborFsProvider::snapshot_usage` for FUSE-mode
        /// sessions; interpose-mode sessions never invoke this
        /// (their snapshots are metadata-only). Only reachable on
        /// macOS/Linux — the Windows WinFsp path uses a different
        /// mechanism to report snapshot cost.
        /// `snapshot.delete` through the mount's control file, returning the
        /// bytes reclaimed; `EBUSY` while a live branch was made from it.
        pub fn snapshot_delete(&self, snapshot_id: &str) -> Result<u64> {
            let request = Request::snapshot_delete(snapshot_id.to_string());
            match self.send_request(request)? {
                Response::SnapshotDelete(resp) => Ok(resp.bytes_reclaimed),
                other => Err(Error::provider(format!(
                    "unexpected response to snapshot_delete: {:?}",
                    other
                ))),
            }
        }

        #[cfg(any(target_os = "macos", target_os = "linux"))]
        pub fn snapshot_info(&self, snapshot_id: &str) -> Result<(u64, u64)> {
            let request = Request::snapshot_info(snapshot_id.to_string());
            match self.send_request(request)? {
                Response::SnapshotInfo(resp) => Ok((resp.used_bytes, resp.referenced_bytes)),
                other => Err(Error::provider(format!(
                    "unexpected response to snapshot_info: {:?}",
                    other
                ))),
            }
        }

        // Scaffolding for FUSE-based snapshot export (mirrors AgentHarborFsClient::snapshot_export).
        // Will be called when FuseSession implements export support.
        #[allow(dead_code)]
        pub fn snapshot_export(
            &self,
            snapshot: &str,
            export_path: Option<&str>,
        ) -> Result<SnapshotExportRecord> {
            let request =
                Request::snapshot_export(snapshot.to_string(), export_path.map(str::to_string));
            match self.send_request(request)? {
                Response::SnapshotExport(resp) => Ok(SnapshotExportRecord {
                    path: PathBuf::from(utf8_from_vec(resp.path)?),
                    cleanup_token: utf8_from_vec(resp.cleanup_token)?,
                }),
                other => Err(Error::provider(format!(
                    "unexpected response to snapshot_export: {:?}",
                    other
                ))),
            }
        }

        #[allow(dead_code)]
        pub fn snapshot_export_release(&self, cleanup_token: &str) -> Result<()> {
            let request = Request::snapshot_export_release(cleanup_token.to_string());
            match self.send_request(request)? {
                Response::SnapshotExportRelease(_) => Ok(()),
                other => Err(Error::provider(format!(
                    "unexpected response to snapshot_export_release: {:?}",
                    other
                ))),
            }
        }
    }

    pub(super) fn utf8_from_vec(bytes: Vec<u8>) -> Result<String> {
        String::from_utf8(bytes).map_err(|err| {
            Error::provider(format!(
                "invalid UTF-8 returned by AgentHarborFS control plane: {}",
                err
            ))
        })
    }

    #[cfg(test)]
    mod control_frame_buffer_size_tests {
        use super::*;

        /// A small, ordinary request (e.g. `host.identity`) keeps the
        /// original 4096-byte buffer on every platform — no behavior change
        /// for the common case.
        #[test]
        fn small_payload_keeps_the_original_floor() {
            assert_eq!(control_frame_buffer_size(16).unwrap(), IOCTL_BUFFER_FLOOR);
            assert_eq!(control_frame_buffer_size(0).unwrap(), IOCTL_BUFFER_FLOOR);
        }

        /// A payload that is exactly at the old boundary still fits, and one
        /// byte past it is the first to need growth.
        #[test]
        fn boundary_at_the_old_limit() {
            // payload.len() + 4 == IOCTL_BUFFER_FLOOR is the largest payload
            // the OLD fixed-size code accepted.
            let at_boundary = IOCTL_BUFFER_FLOOR - 4;
            assert_eq!(
                control_frame_buffer_size(at_boundary).unwrap(),
                IOCTL_BUFFER_FLOOR
            );
        }

        /// The realistic defect scenario: a profile whose resolved
        /// `PathPolicyConfig` serializes to something comfortably past the
        /// old 4096-byte buffer (this host's real blacklist alone measures
        /// well above this — see the regression test below and the filed
        /// issue). On Windows this must now succeed with a buffer sized to
        /// fit it; on Unix it must still be rejected exactly as before,
        /// since the Linux/macOS ioctl command's encoded size was not
        /// touched by this fix.
        #[test]
        fn payload_past_the_old_floor() {
            let big = IOCTL_BUFFER_FLOOR + 1900; // ~= the low end of the reported 4568-7889 byte range
            #[cfg(target_os = "windows")]
            {
                assert_eq!(
                    control_frame_buffer_size(big).unwrap(),
                    big + 4,
                    "the buffer must grow to exactly fit a payload past the old floor"
                );
            }
            #[cfg(not(target_os = "windows"))]
            {
                assert!(
                    control_frame_buffer_size(big).is_err(),
                    "Unix keeps the original fixed-size rejection: the ioctl command's \
                     encoded _IOC_SIZE was not changed by this fix"
                );
            }
        }

        /// A sanity ceiling still exists on Windows: this is a bound against
        /// a malformed/adversarial request, not a realistic policy size.
        #[cfg(target_os = "windows")]
        #[test]
        fn still_rejects_past_the_windows_ceiling() {
            assert!(control_frame_buffer_size(IOCTL_BUFFER_CEILING + 1).is_err());
        }

        /// End-to-end regression for the reported defect: build the same
        /// `branch_create_with_prefix_and_policy` request production code
        /// sends (`ControlClient::branch_create_with_policy`), with a
        /// `PathPolicyConfig.blacklisted_paths` taken from THIS real,
        /// ordinarily-used host's own environment
        /// (`ah_domain_types::agent_harbor_state::host_agent_harbor_sensitive_paths`,
        /// the same call `platform_default_sensitive_paths` makes) rather
        /// than a synthetic fixture, and confirm:
        ///
        /// 1. a realistic (not contrived) profile's `PathPolicyConfig`
        ///    already exceeds the OLD fixed 4096-byte floor — so the defect
        ///    is not specific to a profile loaded with unusual chat/mail
        ///    clients, see the `agent-harbor-pm` issue filed alongside this
        ///    fix; and
        /// 2. `control_frame_buffer_size` now accepts it on Windows.
        ///
        /// The profile is built with
        /// [`ah_domain_types::agent_harbor_state::agent_harbor_sensitive_paths_on_host`]
        /// against a *synthetic* `%LOCALAPPDATA%\agent-harbor` /
        /// `%APPDATA%\agent-harbor` (an explicit `EnvLookup` closure over a
        /// `TempDir`, not the ambient process environment — the test harness
        /// deliberately fakes `LOCALAPPDATA`/`APPDATA` for every test process
        /// per the repo's test-isolation policy, so reading the *real*
        /// ambient env here would silently measure the harness's isolated
        /// stand-in instead of a real profile) that reproduces, directory
        /// name for directory name, what this bug's investigation measured
        /// on an actual, ordinarily-used dev profile: a handful of
        /// subdirectories (`bin`, `browser-entities`, a per-worktree state
        /// dir, `vm-images`, …) that `ah` itself creates during routine use,
        /// each contributing `SENSITIVE_STATE_FILE_NAMES` +
        /// `SENSITIVE_STATE_DIR_NAMES` through the pre-existing recursive
        /// scan — plus SDS9's `communication_client_stores`.
        ///
        /// Proven to fail without the fix: temporarily changing
        /// `control_frame_buffer_size`'s Windows branch to unconditionally
        /// use `IOCTL_BUFFER_FLOOR` (the old behavior) makes this test fail
        /// with exactly the reported `AgentHarborFS control request too
        /// large (<N> bytes)` error against this same payload.
        #[test]
        fn a_realistic_path_policy_exceeds_the_old_floor_and_the_fix_accepts_it() {
            let profile = tempfile::tempdir().expect("create synthetic profile TempDir");
            let local_appdata = profile.path().join("AppData").join("Local");
            let roaming_appdata = profile.path().join("AppData").join("Roaming");

            // Ordinary subdirectories a long-lived `ah` install accumulates
            // under %LOCALAPPDATA%\agent-harbor (mirrors the real host this
            // bug was investigated on): several per-worktree dev-build state
            // mirrors (this very investigation found three concurrent
            // worktrees under `D:\ah-temp\wt-*` — each a full development
            // checkout that gets its own suffixed AgentHarborFS state root,
            // `ah_domain_types::workspace::get_worktree_suffix`), plus the
            // feature-specific dirs `ah` itself creates that do NOT mirror
            // the state layout (so they contribute nothing — only
            // `entries_of_state_root` names that actually exist under a
            // child directory are added: see
            // `agent_harbor_sensitive_paths_on_host`'s `symlink_metadata`
            // check). `recordings` is included at the top level to confirm
            // the pre-existing skip-list (`SENSITIVE_STATE_DIR_NAMES`) still
            // excludes it from this recursive walk, as it must.
            let local_root = local_appdata.join("agent-harbor");
            for worktree_suffix in [
                "agent-harbor-57e0732b",
                "agent-harbor-9c21fb84",
                "agent-harbor-c4f0a913",
            ] {
                let mirror = local_root.join(worktree_suffix);
                std::fs::create_dir_all(&mirror).expect("create synthetic per-worktree mirror dir");
                for file in ah_domain_types::agent_harbor_state::SENSITIVE_STATE_FILE_NAMES {
                    std::fs::write(mirror.join(file), b"")
                        .expect("create synthetic per-worktree state file");
                }
                for dir in ah_domain_types::agent_harbor_state::SENSITIVE_STATE_DIR_NAMES {
                    std::fs::create_dir_all(mirror.join(dir))
                        .expect("create synthetic per-worktree state directory");
                }
            }
            for sub in [
                "bin",
                "browser-entities",
                "request-capture-codex-homes",
                "vm-images",
                "vm-work",
                "voice-captures",
                "recordings",
            ] {
                std::fs::create_dir_all(local_root.join(sub))
                    .expect("create synthetic LOCALAPPDATA subdirectory");
            }
            let roaming_root = roaming_appdata.join("agent-harbor");
            for sub in ["credentials", "safety-action-store", "recordings"] {
                std::fs::create_dir_all(roaming_root.join(sub))
                    .expect("create synthetic APPDATA subdirectory");
            }

            let env = |key: &str| -> Option<std::ffi::OsString> {
                match key {
                    "LOCALAPPDATA" => Some(local_appdata.clone().into_os_string()),
                    "APPDATA" => Some(roaming_appdata.clone().into_os_string()),
                    "USERPROFILE" => Some(profile.path().as_os_str().to_owned()),
                    _ => None,
                }
            };
            let blacklist =
                ah_domain_types::agent_harbor_state::agent_harbor_sensitive_paths_on_host(
                    ah_domain_types::agent_harbor_state::StatePlatform::Windows,
                    &env,
                );
            // Sanity: the recursive scan must still skip `recordings/` by
            // name (it is whole-directory sensitive on its own, not walked
            // for individual entries) — otherwise this fixture would not be
            // representative of the real scan's behavior.
            assert!(
                blacklist.contains(&local_root.join("recordings")),
                "the whole `recordings/` directory must still be blacklisted: {blacklist:?}"
            );
            assert!(
                !blacklist.contains(&local_root.join("recordings").join("daemon.sqlite")),
                "the scan must not have descended into `recordings/` for individual entries: \
                 {blacklist:?}"
            );

            let policy = agentharborfs_core::PathPolicyConfig {
                blacklisted_paths: blacklist,
                ..Default::default()
            };
            let policy_json = serde_json::to_vec(&policy).expect("serialize PathPolicyConfig");
            let request = Request::branch_create_with_prefix_and_policy(
                "snapshot-under-test".to_string(),
                Some("branch-under-test".to_string()),
                Some("/workspace".to_string()),
                Some(policy_json),
            );
            let payload = request.as_ssz_bytes();

            // This is the realistic-size assertion the whole test exists to
            // make: a profile with nothing more exotic than a handful of
            // ordinary AgentHarborFS state subdirectories already exceeds
            // the old fixed buffer, well before counting
            // `workspace_roots`/`overlay_paths`/`writable_carveouts` or an
            // unusually large SDS9 client-store match.
            assert!(
                payload.len() + 4 > IOCTL_BUFFER_FLOOR,
                "expected this realistic profile's serialized PathPolicyConfig ({} bytes) to \
                 exceed the old 4096-byte floor — if this fails, the fixture no longer \
                 reproduces the reported defect's realistic precondition",
                payload.len()
            );

            #[cfg(target_os = "windows")]
            {
                let buffer_size = control_frame_buffer_size(payload.len())
                    .expect("a realistic profile's PathPolicyConfig must fit the control buffer");
                assert!(buffer_size >= payload.len() + 4);
            }
            #[cfg(not(target_os = "windows"))]
            {
                // Unix's ioctl command size was intentionally left
                // unchanged by this fix (see `control_frame_buffer_size`'s
                // doc comment) — this documents, rather than regresses, the
                // known Linux/macOS follow-up.
                assert!(control_frame_buffer_size(payload.len()).is_err());
            }
        }
    }
}

/// FSKit control client — sends SSZ control messages via the `.agentharborfs/control`
/// pseudo-file on the mounted FSKit filesystem.
///
/// Protocol: write framed SSZ request (4-byte LE length + payload), then read
/// framed SSZ response. The FSKit extension intercepts these operations and
/// routes them through `af_control_request` to the in-process FsCore.
#[cfg(target_os = "macos")]
mod fskit_control {
    use super::fuse::{BranchRecord, SnapshotRecord};
    use super::*;
    use agentharborfs_proto::{Request, Response};
    use ssz::{Decode, Encode};
    use std::sync::OnceLock;

    #[derive(Clone)]
    pub struct FSKitControlClient {
        /// The mount point root directory, used as the xattr RPC target.
        control_path: PathBuf,
        /// Serializes the request/response xattr exchange for this mount.
        rpc_lock: Arc<Mutex<()>>,
    }

    /// Upper bound on a single FSKit control-RPC xattr exchange.
    ///
    /// The exchange is a blocking `setxattr`/`getxattr` against the mount that
    /// crosses into the AgentHarborFS FSKit extension. If the extension wedges (see
    /// the `FS_INSTANCES`/self-referential-`stat` deadlock), an *untimed* call
    /// blocks in the kernel forever and the calling process becomes unkillable —
    /// SIGKILL cannot reap a thread parked inside an FSKit vnode operation. That
    /// is exactly how a `just test-rust` run turned into a 21-hour hang that
    /// nextest's per-test kill and global timeout could not clear. Bounding the
    /// exchange makes a wedge surface as a fast provider error instead.
    ///
    /// Override with `AH_FSKIT_CONTROL_RPC_TIMEOUT_MS` (milliseconds).
    fn control_rpc_timeout() -> std::time::Duration {
        std::env::var("AH_FSKIT_CONTROL_RPC_TIMEOUT_MS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .map(std::time::Duration::from_millis)
            .unwrap_or_else(|| std::time::Duration::from_secs(60))
    }

    /// Perform the raw request/response xattr exchange against `control_path`.
    ///
    /// Returns the framed response bytes (`[4-byte LE len][SSZ payload]`). This
    /// runs on a watchdog thread spawned by [`FSKitControlClient::send_request`],
    /// so it owns all of its inputs and shares no state with the caller.
    fn control_xattr_exchange(control_path: PathBuf, frame: Vec<u8>) -> Result<Vec<u8>> {
        use std::os::unix::ffi::OsStrExt;

        // Use xattrs for the RPC protocol to bypass FSKit's VFS data cache.
        // The write+seek+read approach doesn't work because FSKit caches
        // written data and serves it for subsequent reads without calling
        // the volume's read handler.
        let xattr_name = std::ffi::CString::new("user.afs.rpc").unwrap();
        let path_cstr = std::ffi::CString::new(control_path.as_os_str().as_bytes())
            .map_err(|e| Error::provider(format!("invalid control path: {}", e)))?;

        // Set the request xattr (triggers processing in the extension)
        let rc = unsafe {
            libc::setxattr(
                path_cstr.as_ptr(),
                xattr_name.as_ptr(),
                frame.as_ptr() as *const libc::c_void,
                frame.len(),
                0, // position (macOS-specific, 0 for normal)
                0, // options
            )
        };
        if rc != 0 {
            return Err(Error::provider(format!(
                "failed to set FSKit control xattr: {}",
                std::io::Error::last_os_error()
            )));
        }

        // Get the response xattr
        let resp_size = unsafe {
            libc::getxattr(
                path_cstr.as_ptr(),
                xattr_name.as_ptr(),
                std::ptr::null_mut(),
                0,
                0, // position
                0, // options
            )
        };
        if resp_size < 0 {
            return Err(Error::provider(format!(
                "failed to get FSKit control xattr size: {}",
                std::io::Error::last_os_error()
            )));
        }

        let mut response_frame = vec![0u8; resp_size as usize];
        let actual_size = unsafe {
            libc::getxattr(
                path_cstr.as_ptr(),
                xattr_name.as_ptr(),
                response_frame.as_mut_ptr() as *mut libc::c_void,
                response_frame.len(),
                0, // position
                0, // options
            )
        };
        if actual_size < 0 {
            return Err(Error::provider(format!(
                "failed to read FSKit control xattr: {}",
                std::io::Error::last_os_error()
            )));
        }
        response_frame.truncate(actual_size as usize);
        Ok(response_frame)
    }

    impl FSKitControlClient {
        pub fn new(mount_point: &Path) -> Result<Self> {
            // Use the mount point root directory as the xattr RPC target.
            // Validate it with a *bounded* stat: an unbounded `is_dir()` against a
            // wedged extension hangs this thread unkillably, which would defeat the
            // watchdog `send_request` installs one call later (f7f6701a7).
            match crate::fskit_mount_paths::is_mount_dir_bounded(mount_point) {
                Ok(true) => {}
                Ok(false) => {
                    return Err(Error::provider(format!(
                        "FSKit mount point is not a directory: {}",
                        mount_point.display()
                    )));
                }
                Err(reason) => return Err(Error::provider(reason)),
            }
            let control_path = mount_point.to_path_buf();
            Ok(Self {
                rpc_lock: Self::rpc_lock_for_path(&control_path),
                control_path,
            })
        }

        fn rpc_lock_for_path(control_path: &Path) -> Arc<Mutex<()>> {
            static RPC_LOCKS: OnceLock<Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>> = OnceLock::new();

            let locks = RPC_LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
            let mut locks = locks.lock().expect("FSKit control RPC lock registry poisoned");
            locks
                .entry(control_path.to_path_buf())
                .or_insert_with(|| Arc::new(Mutex::new(())))
                .clone()
        }

        fn send_request(&self, request: Request) -> Result<Response> {
            let payload = request.as_ssz_bytes();

            // Frame: [4-byte LE length][SSZ payload]
            let mut frame = Vec::with_capacity(4 + payload.len());
            frame.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            frame.extend_from_slice(&payload);

            let _rpc_guard = self
                .rpc_lock
                .lock()
                .map_err(|_| Error::provider("FSKit control RPC lock poisoned"))?;

            // Run the blocking setxattr/getxattr exchange on a watchdog thread and
            // wait on it with a bounded timeout. If the extension is wedged the
            // syscall never returns, so an inline call would hang this process
            // forever and unkillably (SIGKILL cannot reap a thread parked in an
            // FSKit vnode op). Timing out here converts that into a recoverable
            // provider error. The worker thread is intentionally left detached: if
            // its syscall is truly stuck there is nothing we can safely do to
            // reclaim it from user space, but it holds no lock the caller needs.
            let timeout = control_rpc_timeout();
            let control_path = self.control_path.clone();
            let (tx, rx) = std::sync::mpsc::channel::<Result<Vec<u8>>>();
            std::thread::Builder::new()
                .name("fskit-control-rpc".to_string())
                .spawn(move || {
                    let _ = tx.send(control_xattr_exchange(control_path, frame));
                })
                .map_err(|e| {
                    Error::provider(format!("failed to spawn FSKit control RPC thread: {}", e))
                })?;

            let response_frame = match rx.recv_timeout(timeout) {
                Ok(result) => result?,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    return Err(Error::provider(format!(
                        "FSKit control RPC timed out after {}s (mount={}); the AgentHarborFS \
                         extension is likely wedged. Recover with `sudo killall \
                         AgentHarborFSKitExtension` then `umount -f <mount>`. Adjust the bound via \
                         AH_FSKIT_CONTROL_RPC_TIMEOUT_MS.",
                        timeout.as_secs(),
                        self.control_path.display()
                    )));
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(Error::provider(
                        "FSKit control RPC worker thread terminated before responding".to_string(),
                    ));
                }
            };

            if response_frame.len() < 4 {
                return Err(Error::provider(
                    "FSKit control response truncated".to_string(),
                ));
            }

            let mut len_bytes = [0u8; 4];
            len_bytes.copy_from_slice(&response_frame[..4]);
            let resp_len = u32::from_le_bytes(len_bytes) as usize;
            if resp_len == 0 || 4 + resp_len > response_frame.len() {
                return Err(Error::provider(format!(
                    "invalid FSKit control response length {}",
                    resp_len
                )));
            }

            let resp_bytes = &response_frame[4..4 + resp_len];
            tracing::debug!(
                total_frame_len = response_frame.len(),
                resp_len = resp_len,
                resp_hex = %resp_bytes.iter().take(32).map(|b| format!("{:02x}", b)).collect::<Vec<_>>().join(" "),
                "FSKit control response bytes"
            );
            let response =
                Response::from_ssz_bytes(resp_bytes).map_err(|err| {
                    tracing::error!(
                        resp_len = resp_len,
                        resp_hex = %resp_bytes.iter().take(64).map(|b| format!("{:02x}", b)).collect::<Vec<_>>().join(" "),
                        "Failed to decode FSKit control response"
                    );
                    Error::provider(format!(
                        "failed to decode FSKit control response: {:?}",
                        err
                    ))
                })?;

            if let Response::Error(err) = &response {
                return Err(Error::provider(format!(
                    "FSKit control error: {} (errno={})",
                    String::from_utf8_lossy(&err.error),
                    err.code.unwrap_or_default()
                )));
            }

            Ok(response)
        }

        pub fn snapshot_create(
            &self,
            label: Option<&str>,
            branch_id: Option<&str>,
        ) -> Result<SnapshotRecord> {
            let request = Request::snapshot_create(
                label.map(|s| s.to_string()),
                branch_id.map(|s| s.to_string()),
            );
            match self.send_request(request)? {
                Response::SnapshotCreate(resp) => Ok(SnapshotRecord {
                    id: fuse::utf8_from_vec(resp.snapshot.id)?,
                    label: resp.snapshot.name.map(fuse::utf8_from_vec).transpose()?,
                }),
                other => Err(Error::provider(format!(
                    "unexpected response to snapshot_create: {:?}",
                    other
                ))),
            }
        }

        pub fn branch_create(&self, from: &str, name: Option<&str>) -> Result<BranchRecord> {
            self.branch_create_with_prefix(from, name, None)
        }

        /// FSKit / interpose-mode counterpart to FUSE's
        /// `branch_create_with_prefix` — see that method's doc-comment
        /// for the rationale.  FSKit / interpose hosts currently ignore
        /// the prefix (no per-branch device-map redirect on Apple
        /// platforms), but the wire shape stays uniform across hosts.
        pub fn branch_create_with_prefix(
            &self,
            from: &str,
            name: Option<&str>,
            workspace_prefix: Option<String>,
        ) -> Result<BranchRecord> {
            let request = Request::branch_create_with_prefix(
                from.to_string(),
                name.map(|v| v.to_string()),
                workspace_prefix,
            );
            match self.send_request(request)? {
                Response::BranchCreate(resp) => Ok(BranchRecord {
                    id: fuse::utf8_from_vec(resp.branch.id)?,
                    label: resp.branch.name.map(fuse::utf8_from_vec).transpose()?,
                }),
                other => Err(Error::provider(format!(
                    "unexpected response to branch_create: {:?}",
                    other
                ))),
            }
        }

        /// Set the overlay root directory on the FSKit extension.
        /// This configures the FsCore to serve files from the given host
        /// directory as the lower (read-only) layer of the overlay filesystem.
        pub fn set_overlay_root(&self, path: &Path) -> Result<()> {
            use std::os::unix::ffi::OsStrExt;

            let xattr_name = std::ffi::CString::new("user.afs.overlay").unwrap();
            let path_cstr = std::ffi::CString::new(self.control_path.as_os_str().as_bytes())
                .map_err(|e| Error::provider(format!("invalid control path: {}", e)))?;

            let path_bytes = path.as_os_str().as_bytes();

            let rc = unsafe {
                libc::setxattr(
                    path_cstr.as_ptr(),
                    xattr_name.as_ptr(),
                    path_bytes.as_ptr() as *const libc::c_void,
                    path_bytes.len(),
                    0, // position (macOS-specific)
                    0, // options
                )
            };
            if rc != 0 {
                return Err(Error::provider(format!(
                    "failed to set overlay root via xattr: {}",
                    std::io::Error::last_os_error()
                )));
            }

            tracing::info!(
                overlay_root = %path.display(),
                "Set FSKit overlay root"
            );
            Ok(())
        }

        /// Configure the FsCore backstore to use BumpAllocator mode with the given
        /// device path. This switches from InMemory to BumpAllocator, enabling
        /// kernel-assisted I/O via physical extent reporting.
        ///
        /// The value is sent as a JSON payload via the `user.afs.backstore` xattr.
        pub fn configure_backstore(&self, device_path: &Path, block_size: u64) -> Result<()> {
            use std::os::unix::ffi::OsStrExt;

            let xattr_name = std::ffi::CString::new("user.afs.backstore").unwrap();
            let path_cstr = std::ffi::CString::new(self.control_path.as_os_str().as_bytes())
                .map_err(|e| Error::provider(format!("invalid control path: {}", e)))?;

            let json_str = format!(
                r#"{{"device_path":"{}","block_size":{}}}"#,
                device_path.to_str().unwrap_or(""),
                block_size,
            );
            let json_bytes = json_str.as_bytes();

            let rc = unsafe {
                libc::setxattr(
                    path_cstr.as_ptr(),
                    xattr_name.as_ptr(),
                    json_bytes.as_ptr() as *const libc::c_void,
                    json_bytes.len(),
                    0, // position (macOS-specific)
                    0, // options
                )
            };
            if rc != 0 {
                return Err(Error::provider(format!(
                    "failed to configure backstore via xattr: {}",
                    std::io::Error::last_os_error()
                )));
            }

            tracing::info!(
                device_path = %device_path.display(),
                block_size = block_size,
                "Configured FSKit backstore to BumpAllocator mode"
            );
            Ok(())
        }

        pub fn snapshot_list(&self) -> Result<Vec<SnapshotRecord>> {
            match self.send_request(Request::snapshot_list())? {
                Response::SnapshotList(resp) => resp
                    .snapshots
                    .into_iter()
                    .map(|info| {
                        Ok(SnapshotRecord {
                            id: fuse::utf8_from_vec(info.id)?,
                            label: info.name.map(fuse::utf8_from_vec).transpose()?,
                        })
                    })
                    .collect(),
                other => Err(Error::provider(format!(
                    "unexpected response to snapshot_list: {:?}",
                    other
                ))),
            }
        }

        #[allow(dead_code)] // Will be used in M3 (mount reuse)
        pub fn branch_delete(&self, branch: &str) -> Result<()> {
            let request = Request::branch_delete(branch.to_string(), false);
            match self.send_request(request)? {
                Response::BranchDelete(_) => Ok(()),
                other => Err(Error::provider(format!(
                    "unexpected response to branch_delete: {:?}",
                    other
                ))),
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn fskit_control_clients_for_same_mount_share_rpc_lock() {
            let mount = Path::new("/tmp/agentharborfs-fskit-shared-rpc-lock");
            let other_mount = Path::new("/tmp/agentharborfs-fskit-other-rpc-lock");

            let first = FSKitControlClient::rpc_lock_for_path(mount);
            let second = FSKitControlClient::rpc_lock_for_path(mount);
            let other = FSKitControlClient::rpc_lock_for_path(other_mount);

            assert!(Arc::ptr_eq(&first, &second));
            assert!(!Arc::ptr_eq(&first, &other));
        }
    }
}

/// The directory of the per-user root that holds the runtime directories of
/// interpose sessions a client names. It is not the daemon's own default
/// (`<root>/interpose`, the runtime directory of a session that names none),
/// which belongs to its caller: a directory above a caller's must be the
/// daemon's (`containment`).
#[cfg(any(target_os = "macos", target_os = "linux"))]
const INTERPOSE_SESSIONS_DIR: &str = "interpose-sessions";

/// A name for a new interpose session's runtime directory, unique to this
/// process and call, and short enough to keep the socket in it within the
/// limit of a Unix socket path (`unix(7)`).
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn unique_interpose_session_name() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.subsec_nanos())
        .unwrap_or_default();
    format!(
        "{}-{}-{nanos:08x}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

/// The socket and runtime directory hints of a new interpose session that
/// the daemon at `client` serves for `uid:gid` (the identity the mount
/// request names): `<per-user root>/interpose-sessions/<unique>/` and
/// `agentharborfs.sock` in it.
///
/// The root daemon serves an interpose session only when its runtime
/// directory and socket lie strictly beneath the caller's per-user root
/// `<base>/<uid>/` (`specs/Sandboxing/Privileged-Daemon.md` § "Request paths
/// are contained"), so the root is asked for first (`ResolveUserRoot`). The
/// caller creates nothing there: the daemon makes `interpose-sessions` as its
/// own and the runtime directory as the caller's, and removes the runtime
/// directory with the session. `None` for a daemon that predates the request
/// (and containment): the caller keeps its pre-containment location.
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub fn interpose_session_hints(
    client: &ah_fs_snapshots_daemon::client::DaemonClient,
    uid: u32,
    gid: u32,
) -> std::result::Result<
    Option<ah_fs_snapshots_daemon::client::AgentHarborFsInterposeMountHints>,
    ah_fs_snapshots_daemon::client::DaemonError,
> {
    let Some(user_root) = client.user_root_if_supported(uid, gid)? else {
        return Ok(None);
    };
    let runtime_dir = user_root.join(INTERPOSE_SESSIONS_DIR).join(unique_interpose_session_name());
    let socket_path = runtime_dir.join("agentharborfs.sock");
    Ok(Some(
        ah_fs_snapshots_daemon::client::AgentHarborFsInterposeMountHints {
            socket_path: socket_path.to_string_lossy().into_owned().into_bytes(),
            runtime_dir: runtime_dir.to_string_lossy().into_owned().into_bytes(),
        },
    ))
}

/// The uid and gid this process names in an `ah-fs-snapshots-daemon` mount
/// request (`MountAgentHarborFsFuse`, `MountAgentHarborFsInterpose[WithHints]`)
/// for files rooted at `owner_dir`.
///
/// The daemon authorises a requested identity against the connection's peer
/// credentials: a non-root peer may name only its own uid and a gid it holds
/// (`specs/Sandboxing/Privileged-Daemon.md` § "Requested identities are
/// authorised against the peer"). A root caller still names the directory's
/// owner, so overlay files belong to the workspace owner rather than to root.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn daemon_mount_identity(owner_dir: &Path) -> (u32, u32) {
    use std::os::unix::fs::MetadataExt;

    // SAFETY: geteuid/getegid have no preconditions and cannot fail.
    let (euid, egid) = unsafe { (libc::geteuid(), libc::getegid()) };
    let owner = std::fs::metadata(owner_dir).ok().map(|meta| (meta.uid(), meta.gid()));
    select_daemon_mount_identity(euid, egid, owner, caller_holds_supplementary_group)
}

/// Pure decision behind [`daemon_mount_identity`], separated so the rule can
/// be tested without a second user or group on the host.
///
/// * `euid == 0`: the directory owner (falling back to root's own identity
///   when the directory cannot be read), as before the daemon checked it.
/// * otherwise: the caller's own uid, and the directory's group when the
///   caller holds it as its effective gid or (per `holds_supplementary`) as a
///   supplementary group the daemon can verify; otherwise the effective gid.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn select_daemon_mount_identity(
    euid: u32,
    egid: u32,
    owner: Option<(u32, u32)>,
    holds_supplementary: impl Fn(u32) -> bool,
) -> (u32, u32) {
    if euid == 0 {
        return owner.unwrap_or((euid, egid));
    }
    let gid = match owner {
        Some((_, gid)) if gid == egid || holds_supplementary(gid) => gid,
        _ => egid,
    };
    (euid, gid)
}

/// Whether this process holds `gid` as a supplementary group that the daemon
/// can see. The Linux daemon reads the peer's supplementary groups with
/// `SO_PEERGROUPS`, which reports the same set as `getgroups(2)`.
#[cfg(target_os = "linux")]
fn caller_holds_supplementary_group(gid: u32) -> bool {
    // SAFETY: a zero-length call only returns the group count.
    let count = unsafe { libc::getgroups(0, std::ptr::null_mut()) };
    if count <= 0 {
        return false;
    }
    let mut groups = vec![0 as libc::gid_t; count as usize];
    // SAFETY: `groups` has room for exactly `count` entries.
    let filled = unsafe { libc::getgroups(count, groups.as_mut_ptr()) };
    filled > 0 && groups[..filled as usize].contains(&gid)
}

/// The macOS daemon sees only the peer's primary gid (`getpeereid(2)`), so no
/// supplementary group is one it would accept.
#[cfg(target_os = "macos")]
fn caller_holds_supplementary_group(_gid: u32) -> bool {
    false
}

#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
mod daemon_mount_identity_tests {
    use super::select_daemon_mount_identity;

    fn holds_none(_gid: u32) -> bool {
        false
    }

    #[test]
    fn root_caller_names_the_directory_owner() {
        assert_eq!(
            select_daemon_mount_identity(0, 0, Some((1000, 100)), holds_none),
            (1000, 100)
        );
        assert_eq!(select_daemon_mount_identity(0, 0, None, holds_none), (0, 0));
    }

    #[test]
    fn non_root_caller_names_itself_not_a_foreign_owner() {
        // A workspace owned by another user, or by root, must not make an
        // unprivileged caller name that identity: the daemon would refuse it.
        assert_eq!(
            select_daemon_mount_identity(1000, 1000, Some((1001, 1001)), holds_none),
            (1000, 1000)
        );
        assert_eq!(
            select_daemon_mount_identity(1000, 1000, Some((0, 0)), holds_none),
            (1000, 1000)
        );
    }

    #[test]
    fn non_root_caller_keeps_a_directory_group_it_holds() {
        assert_eq!(
            select_daemon_mount_identity(1000, 1000, Some((1000, 1000)), holds_none),
            (1000, 1000)
        );
        assert_eq!(
            select_daemon_mount_identity(1000, 1000, Some((1000, 2000)), |gid| gid == 2000),
            (1000, 2000)
        );
        assert_eq!(
            select_daemon_mount_identity(1000, 1000, Some((1000, 2000)), holds_none),
            (1000, 1000)
        );
        assert_eq!(
            select_daemon_mount_identity(1000, 1000, None, holds_none),
            (1000, 1000)
        );
    }
}

// FuseSession is used on both Linux and macOS when FUSE mode is active
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
struct FuseSession {
    control: fuse::ControlClient,
    cleanup_token: String,
    workspace_path: PathBuf,
    mount_root: PathBuf,
    branch_id: String,
    current_snapshot: Mutex<Option<String>>,
    #[allow(dead_code)]
    mode: WorkingCopyMode,
    // Scaffolding for FUSE-based snapshot export cleanup on session teardown
    // (mirrors AgentHarborFsSession::readonly_exports in the interpose path).
    #[allow(dead_code)]
    readonly_exports: Vec<ReadonlyExport>,
}

#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
struct ReadonlyExport {
    cleanup_token: String,
}

/// Whether FSKit can serve AgentHarborFS on this macOS host, as every
/// `auto` decision of this provider reads it.
///
/// Test seam (debug builds only): `AGENTHARBORFS_TEST_FSKIT_UNAVAILABLE=<reason>`
/// makes FSKit report unavailable with that reason, so the FSKit-to-interpose
/// resolution of `auto` can be exercised on a host whose FSKit extension is
/// enabled without changing the host (the extension is shared host state;
/// WA3b `f1_macos_auto_without_fskit_resolves_interpose`). A release build
/// never reads it.
#[cfg(target_os = "macos")]
mod macos_fskit {
    use super::AgentHarborFsMode;

    /// The seam's variable.
    pub(super) const TEST_UNAVAILABLE_ENV: &str = "AGENTHARBORFS_TEST_FSKIT_UNAVAILABLE";

    fn test_reason() -> Option<String> {
        if !cfg!(debug_assertions) {
            return None;
        }
        std::env::var(TEST_UNAVAILABLE_ENV).ok().filter(|reason| !reason.is_empty())
    }

    /// `None` when FSKit is usable, else why not.
    pub(super) fn unavailable_reason() -> Option<String> {
        if let Some(reason) = test_reason() {
            return Some(format!("{reason} ({TEST_UNAVAILABLE_ENV})"));
        }
        if agentharborfs::modes::supports_fskit() {
            None
        } else {
            Some(
                agentharborfs::modes::fskit_unavailable_reason()
                    .unwrap_or_else(|| "FSKit is unavailable on this host".to_string()),
            )
        }
    }

    /// Whether FSKit is usable here.
    pub(super) fn supported() -> bool {
        unavailable_reason().is_none()
    }

    /// The transport `auto` resolves AgentHarborFS to on macOS: FSKit when it
    /// is usable, else interpose (`specs/CLI/snapshot.md` § `ah branch
    /// exec`, "the transport `auto` uses on macOS when FSKit is unavailable").
    pub(super) fn auto_mode(fskit_unavailable: Option<&str>) -> AgentHarborFsMode {
        match fskit_unavailable {
            None => AgentHarborFsMode::FSKit,
            Some(_) => AgentHarborFsMode::Interpose,
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// WA3b F1: with FSKit reported unavailable, `auto` on macOS resolves
        /// AgentHarborFS to the interpose transport; with FSKit usable, to
        /// FSKit. The seam reports unavailable with its reason. (The
        /// `ah branch create` half, which records an interpose binding, is
        /// `f1_macos_auto_without_fskit_records_an_interpose_binding` in
        /// `crates/ah-cli/tests/branch_exec_interpose.rs`.)
        #[test]
        fn f1_macos_auto_without_fskit_resolves_interpose() {
            assert_eq!(
                auto_mode(Some("not registered")),
                AgentHarborFsMode::Interpose
            );
            assert_eq!(auto_mode(None), AgentHarborFsMode::FSKit);
            // SAFETY: this test is the only one in the crate touching the
            // seam variable, and it restores it.
            unsafe { std::env::set_var(TEST_UNAVAILABLE_ENV, "seam") };
            let reason = unavailable_reason();
            unsafe { std::env::remove_var(TEST_UNAVAILABLE_ENV) };
            assert!(
                reason.as_deref().is_some_and(|r| r.starts_with("seam")),
                "{reason:?}"
            );
        }
    }
}

/// The interpose-branch operations of `ah branch exec` and `ah branch
/// delete`, which reach a branch through the daemon endpoint its working-copy
/// record names rather than through a session of this process.
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub use runtime::{
    delete_interpose_branch, interpose_branch_is_served, release_interpose_session_if_empty,
};

#[cfg(any(target_os = "macos", target_os = "linux"))]
mod runtime {
    use super::*;
    use agentharborfs_client::{AgentHarborFsClient, ClientConfig};
    use ah_fs_snapshots_daemon::client::{
        AgentHarborFsFuseState, AgentHarborFsInterposeMountHints,
        AgentHarborFsInterposeMountRequest, AgentHarborFsInterposeStatusData, DaemonClient,
    };
    use anyhow::{Context, Result, anyhow};
    use fslock::LockFile;
    use std::ffi::{CString, OsString};
    use std::path::{Path, PathBuf};
    use std::process::Child;
    use std::time::{Duration, Instant};
    use tempfile::TempDir;

    #[derive(Clone)]
    pub struct AgentHarborFsHarness {
        inner: Arc<AgentHarborFsHarnessInner>,
    }

    struct SupervisorMountIdentity {
        socket_path: Vec<u8>,
        runtime_dir: Vec<u8>,
        repo_root: Vec<u8>,
        backstore_root: Vec<u8>,
    }

    impl SupervisorMountIdentity {
        fn from_status(status: &AgentHarborFsInterposeStatusData) -> Self {
            Self {
                socket_path: status.socket_path.clone(),
                runtime_dir: status.runtime_dir.clone(),
                repo_root: status.repo_root.clone(),
                backstore_root: status.backstore_root.clone(),
            }
        }

        fn matches(&self, status: &AgentHarborFsInterposeStatusData) -> bool {
            self.socket_path == status.socket_path
                && self.runtime_dir == status.runtime_dir
                && self.repo_root == status.repo_root
                && self.backstore_root == status.backstore_root
        }

        fn describe(&self) -> String {
            format!(
                "socket={}, runtime={}, repo={}, backstore={}",
                String::from_utf8_lossy(&self.socket_path),
                String::from_utf8_lossy(&self.runtime_dir),
                String::from_utf8_lossy(&self.repo_root),
                String::from_utf8_lossy(&self.backstore_root),
            )
        }
    }

    struct OwnedSupervisorMount {
        client: DaemonClient,
        identity: SupervisorMountIdentity,
        session_owners: usize,
    }

    impl OwnedSupervisorMount {
        fn new(client: DaemonClient, status: &AgentHarborFsInterposeStatusData) -> Self {
            Self {
                client,
                identity: SupervisorMountIdentity::from_status(status),
                session_owners: 0,
            }
        }

        fn socket(&self) -> PathBuf {
            PathBuf::from(String::from_utf8_lossy(&self.identity.socket_path).into_owned())
        }

        /// Unmount the session this mount created, by its socket: the
        /// supervisor serves any number of sessions, and every other one is
        /// left running. A daemon that predates addressed requests answers
        /// for its one session, which the identity check below still
        /// distinguishes.
        fn unmount_if_current(&self) -> Result<()> {
            let socket = self.socket();
            let status = self.client.status_agentharborfs_interpose_at(&socket).map_err(|err| {
                anyhow!(
                    "failed to identify owned AgentHarborFS interpose supervisor session ({}): {err}",
                    self.identity.describe()
                )
            })?;

            if status.state == AgentHarborFsFuseState::Unmounted.as_code() {
                return Ok(());
            }

            if !self.identity.matches(&status) {
                tracing::info!(
                    owned_session = %self.identity.describe(),
                    current_socket = %String::from_utf8_lossy(&status.socket_path),
                    current_runtime = %String::from_utf8_lossy(&status.runtime_dir),
                    current_repo = %String::from_utf8_lossy(&status.repo_root),
                    current_backstore = %String::from_utf8_lossy(&status.backstore_root),
                    "Owned AgentHarborFS supervisor session was already replaced; preserving the current session"
                );
                return Ok(());
            }

            self.client
                .unmount_agentharborfs_interpose_at(&socket)
                .map_err(|err| {
                    anyhow!(
                        "failed to unmount owned AgentHarborFS interpose supervisor session ({}): {err}",
                        self.identity.describe()
                    )
                })
        }
    }

    struct AgentHarborFsHarnessInner {
        _temp_dir: Mutex<Option<TempDir>>,
        // Holds the process-wide AgentHarborFS lock so no other test can reuse the daemon socket.
        _lock: Mutex<Option<LockFile>>,
        /// Supervisor mount created by `start()`. The last harness owner must
        /// unmount it so the supervisor reaps the daemon and its backstore.
        /// Harnesses connected to an existing socket do not own that mount.
        supervisor_mount: Mutex<Option<OwnedSupervisorMount>>,
        socket_path: PathBuf,
        daemon: Mutex<Option<Child>>,
        workspace_path: PathBuf,
        source_repo: PathBuf,
        client_config: ClientConfig,
        previous_socket: Option<OsString>,
        previous_exe: Option<OsString>,
        previous_branch_id: Option<OsString>,
        previous_runtime_dir: Option<OsString>,
        runtime_dir_set: Option<OsString>,
        exe_path: PathBuf,
        /// HostFs backstore upper-layer root, as reported by the
        /// supervisor (`AgentHarborFsInterposeStatusData.backstore_root`).
        /// `prepare_agentharborfs_workspace` returns this as `exec_path`
        /// so the sandbox bind-mount path activates and writes the
        /// daemon performs at `backstore_root/<vfs_path>` become
        /// kernel-visible at `workspace/<vfs_path>` inside the
        /// sandbox.  `None` when the daemon predates the
        /// backstore_root field or when the harness connected to an
        /// existing daemon that didn't surface it.
        backstore_root: Mutex<Option<PathBuf>>,
        /// The branch view the daemon mounts for a store-backed session
        /// (`AgentHarborFsInterposeStatusData.branch_view_root`); see
        /// [`AgentHarborFsHarness::exec_root_for_branch`].
        branch_view_root: Mutex<Option<PathBuf>>,
    }

    impl AgentHarborFsHarnessInner {
        fn lock_supervisor_mount(&self) -> std::sync::MutexGuard<'_, Option<OwnedSupervisorMount>> {
            match self.supervisor_mount.lock() {
                Ok(owner) => owner,
                Err(poisoned) => {
                    tracing::warn!(
                        "AgentHarborFS supervisor mount ownership lock was poisoned; recovering ownership"
                    );
                    poisoned.into_inner()
                }
            }
        }
    }

    impl Drop for AgentHarborFsHarnessInner {
        fn drop(&mut self) {
            let supervisor_mount = match self.supervisor_mount.get_mut() {
                Ok(owner) => owner,
                Err(poisoned) => {
                    tracing::warn!(
                        "AgentHarborFS supervisor mount ownership lock was poisoned during drop; recovering ownership"
                    );
                    poisoned.into_inner()
                }
            };
            if let Some(owner) = supervisor_mount.as_ref() {
                if let Err(err) = owner.unmount_if_current() {
                    tracing::warn!(
                        error = %err,
                        socket = %self.socket_path.display(),
                        "Failed to unmount owned AgentHarborFS interpose supervisor session during drop"
                    );
                } else {
                    supervisor_mount.take();
                }
            }

            if let Ok(mut child_guard) = self.daemon.lock() {
                if let Some(mut child) = child_guard.take() {
                    let _ = child.kill();
                    let _ = child.wait();
                }
            }

            let owns_runtime = self._temp_dir.lock().map(|guard| guard.is_some()).unwrap_or(false);

            if owns_runtime {
                if let Some(socket) = self.socket_path.to_str() {
                    let _ = std::fs::remove_file(socket);
                }
            }

            if let Ok(mut guard) = self._lock.lock() {
                if let Some(mut lock) = guard.take() {
                    let _ = lock.unlock();
                }
            }

            let current_socket = std::env::var_os("AGENTHARBORFS_INTERPOSE_SOCKET");
            let should_restore = current_socket
                .as_ref()
                .map(|val| val.as_os_str() == self.socket_path.as_os_str())
                .unwrap_or(false);

            if should_restore {
                match &self.previous_socket {
                    Some(prev) => std::env::set_var("AGENTHARBORFS_INTERPOSE_SOCKET", prev),
                    None => std::env::remove_var("AGENTHARBORFS_INTERPOSE_SOCKET"),
                }

                let current_exe_env = std::env::var_os("AGENTHARBORFS_INTERPOSE_EXE");
                let should_restore_exe = current_exe_env
                    .as_ref()
                    .map(|val| val.as_os_str() == self.exe_path.as_os_str())
                    .unwrap_or(false);
                if should_restore_exe {
                    match &self.previous_exe {
                        Some(prev) => std::env::set_var("AGENTHARBORFS_INTERPOSE_EXE", prev),
                        None => std::env::remove_var("AGENTHARBORFS_INTERPOSE_EXE"),
                    }
                }

                if let Some(set_dir) = &self.runtime_dir_set {
                    let current_runtime = std::env::var_os("AGENTHARBORFS_INTERPOSE_RUNTIME_DIR");
                    let should_restore_runtime = current_runtime
                        .as_ref()
                        .map(|val| val.as_os_str() == set_dir.as_os_str())
                        .unwrap_or(false);
                    if should_restore_runtime {
                        match &self.previous_runtime_dir {
                            Some(prev) => {
                                std::env::set_var("AGENTHARBORFS_INTERPOSE_RUNTIME_DIR", prev)
                            }
                            None => std::env::remove_var("AGENTHARBORFS_INTERPOSE_RUNTIME_DIR"),
                        }
                    }
                }

                let current_branch_env = std::env::var_os("AGENTHARBORFS_BRANCH_ID");
                let should_restore_branch = current_branch_env.as_ref().is_some(); // Restore if we set any branch ID
                if should_restore_branch {
                    match &self.previous_branch_id {
                        Some(prev) => std::env::set_var("AGENTHARBORFS_BRANCH_ID", prev),
                        None => std::env::remove_var("AGENTHARBORFS_BRANCH_ID"),
                    }
                }
            }
        }
    }

    struct PendingSupervisorMount {
        owner: Option<OwnedSupervisorMount>,
    }

    impl PendingSupervisorMount {
        fn new(client: DaemonClient, status: &AgentHarborFsInterposeStatusData) -> Self {
            Self {
                owner: Some(OwnedSupervisorMount::new(client, status)),
            }
        }

        fn transfer_to(mut self, harness: &AgentHarborFsHarness) -> Result<()> {
            let mut owner = harness.inner.lock_supervisor_mount();
            if owner.is_some() {
                return Err(anyhow!(
                    "AgentHarborFS harness already owns a supervisor mount"
                ));
            }
            *owner = self.owner.take();
            Ok(())
        }

        fn finish_cleanup(&mut self) -> Result<()> {
            let Some(owner) = self.owner.as_ref() else {
                return Ok(());
            };
            owner.unmount_if_current()?;
            self.owner.take();
            Ok(())
        }
    }

    impl Drop for PendingSupervisorMount {
        fn drop(&mut self) {
            if let Err(err) = self.finish_cleanup() {
                tracing::warn!(
                    error = %err,
                    "Failed to unmount AgentHarborFS interpose supervisor session after startup error"
                );
            }
        }
    }

    pub struct SupervisorSessionOwnership {
        inner: Arc<AgentHarborFsHarnessInner>,
        active: bool,
    }

    impl SupervisorSessionOwnership {
        pub fn finish_cleanup(&mut self) -> Result<()> {
            if !self.active {
                return Ok(());
            }

            let mut slot = self.inner.lock_supervisor_mount();
            let Some(owner) = slot.as_mut() else {
                self.active = false;
                return Ok(());
            };
            if owner.session_owners == 0 {
                return Err(anyhow!(
                    "AgentHarborFS supervisor mount session ownership underflow"
                ));
            }
            if owner.session_owners > 1 {
                owner.session_owners -= 1;
                self.active = false;
                return Ok(());
            }

            owner.unmount_if_current()?;
            slot.take();
            self.active = false;
            Ok(())
        }
    }

    impl Drop for SupervisorSessionOwnership {
        fn drop(&mut self) {
            if let Err(err) = self.finish_cleanup() {
                tracing::warn!(
                    error = %err,
                    "Failed to release AgentHarborFS supervisor session ownership during drop"
                );
            }
        }
    }

    impl AgentHarborFsHarness {
        pub fn start(repo: &Path) -> Result<Self> {
            let client = DaemonClient::new();
            let harness_lock = acquire_global_lock()?;
            let mut lock_slot = Some(harness_lock);
            let mut owned_runtime_dir: Option<tempfile::TempDir> = None;
            // Read hints for socket/runtime dir locations.
            // IMPORTANT: Only read the _HINT suffixed env vars, NOT the regular ones.
            // The regular env vars (AGENTHARBORFS_INTERPOSE_SOCKET, AGENTHARBORFS_INTERPOSE_RUNTIME_DIR)
            // are set by activate_interpose_env() after a successful mount. If we fall back
            // to reading them as hints, concurrent workers would pick them up and send
            // different hint signatures than the first worker, causing the daemon to
            // unnecessarily replace sessions and kill the running agentharborfs-daemon.
            let mut socket_hint = std::env::var_os("AGENTHARBORFS_INTERPOSE_SOCKET_HINT")
                .filter(|val| !val.is_empty())
                .map(|val| val.to_string_lossy().into_owned().into_bytes())
                .unwrap_or_default();
            let mut runtime_hint = std::env::var_os("AGENTHARBORFS_INTERPOSE_RUNTIME_DIR_HINT")
                .filter(|val| !val.is_empty())
                .map(|val| val.to_string_lossy().into_owned().into_bytes())
                .unwrap_or_default();

            // Name the caller's identity (or, for a root caller, the
            // workspace owner's), never the daemon's euid: the daemon may run
            // as root, and it refuses an identity the caller does not hold.
            let (owner_uid, owner_gid) = super::daemon_mount_identity(repo);

            if socket_hint.is_empty() && runtime_hint.is_empty() {
                // The daemon serves a session only under the identity's
                // per-user root; ask it where that is
                // (`super::interpose_session_hints`). The daemon makes the
                // runtime directory and removes it with the session.
                match super::interpose_session_hints(&client, owner_uid, owner_gid) {
                    Ok(Some(hints)) => {
                        socket_hint = hints.socket_path;
                        runtime_hint = hints.runtime_dir;
                    }
                    Ok(None) => {}
                    Err(err) => {
                        return Err(anyhow!(
                            "failed to launch AgentHarborFS interpose daemon via supervisor: {err}"
                        ));
                    }
                }
            }

            if socket_hint.is_empty() && runtime_hint.is_empty() {
                // A daemon that predates path containment: create the
                // ephemeral runtime dir under XDG_RUNTIME_DIR (e.g.
                // `/run/user/$UID/...`) rather than `/tmp`, so the socket is
                // reachable inside Linux sandboxes that remount `/tmp` as a
                // private tmpfs.  `/run/user/$UID` is owned by the invoking
                // user and inherited as-is across mount/PID namespaces
                // created by sandbox-core (it is not shadowed by the
                // sandbox's tmpfs).
                let runtime_base: PathBuf = std::env::var_os("XDG_RUNTIME_DIR")
                    .map(PathBuf::from)
                    .filter(|p| p.is_dir())
                    .and_then(|p| {
                        let dir = p.join("agentharborfs-interpose-sessions");
                        std::fs::create_dir_all(&dir).ok().map(|_| dir)
                    })
                    .unwrap_or_else(std::env::temp_dir);
                let temp_dir = tempfile::Builder::new()
                    .prefix("agentharborfs-driver-")
                    .tempdir_in(&runtime_base)
                    .context("failed to create AgentHarborFS runtime directory")?;
                let socket_path = temp_dir.path().join("agentharborfs.sock");
                socket_hint = socket_path.to_string_lossy().into_owned().into_bytes();
                runtime_hint = temp_dir.path().to_string_lossy().into_owned().into_bytes();
                owned_runtime_dir = Some(temp_dir);
            }

            let hints = if socket_hint.is_empty() && runtime_hint.is_empty() {
                None
            } else {
                Some(AgentHarborFsInterposeMountHints {
                    socket_path: socket_hint.clone(),
                    runtime_dir: runtime_hint.clone(),
                })
            };

            let request = AgentHarborFsInterposeMountRequest {
                repo_root: repo.to_string_lossy().into_owned().into_bytes(),
                uid: owner_uid,
                gid: owner_gid,
                mount_timeout_ms: 5_000,
            };

            let status = match hints {
                Some(hints) => client
                    .mount_agentharborfs_interpose_with_hints(request.clone(), hints)
                    .map_err(|err| {
                        anyhow!(
                            "failed to launch AgentHarborFS interpose daemon via supervisor: {err}"
                        )
                    })?,
                None => client.mount_agentharborfs_interpose(request.clone()).map_err(|err| {
                    anyhow!("failed to launch AgentHarborFS interpose daemon via supervisor: {err}")
                })?,
            };
            let pending_supervisor_mount = PendingSupervisorMount::new(client.clone(), &status);
            let socket_path =
                PathBuf::from(String::from_utf8_lossy(&status.socket_path).into_owned());
            let runtime_dir_path =
                PathBuf::from(String::from_utf8_lossy(&status.runtime_dir).into_owned());

            wait_for_socket(&socket_path, Duration::from_secs(3)).with_context(|| {
                format!(
                    "agentharborfs-daemon did not expose socket {}",
                    socket_path.display()
                )
            })?;

            // Allow up to ~12s for heavily loaded CI environments (120 * 100ms sleeps).
            // Use activate_env=false during retries to avoid activating the interpose
            // shim before the daemon is fully ready. This prevents the shim from
            // intercepting syscalls and sending requests to a daemon that isn't ready,
            // which would cause "broken pipe" errors.
            const MAX_ATTEMPTS: usize = 120;
            let mut attempts = 0;
            let harness = loop {
                match Self::connect_to_socket_impl(
                    &socket_path,
                    repo,
                    Some(&runtime_dir_path),
                    false,
                ) {
                    Ok(handle) => break handle,
                    Err(err) => {
                        attempts += 1;
                        if attempts >= MAX_ATTEMPTS {
                            return Err(anyhow!(
                                "failed to connect to managed AgentHarborFS daemon after retries: {}",
                                err
                            ));
                        }
                        std::thread::sleep(Duration::from_millis(100));
                    }
                }
            };
            pending_supervisor_mount.transfer_to(&harness)?;

            // Now that we've confirmed the daemon is ready and accepting connections,
            // activate the interpose environment variables and trigger reconnect.
            harness.activate_interpose_env();

            // Capture the HostFs backstore upper-layer root the supervisor
            // created for this interpose session.  The Linux sandbox uses
            // it as the bind-mount source in
            // `mount_agentharborfs_overlay`, so writes the daemon performs at
            // `backstore_root/<vfs_path>` become kernel-visible inside the
            // sandbox at the workspace path without leaking to the host.
            if !status.backstore_root.is_empty() {
                let backstore =
                    PathBuf::from(String::from_utf8_lossy(&status.backstore_root).into_owned());
                if let Ok(mut guard) = harness.inner.backstore_root.lock() {
                    *guard = Some(backstore);
                }
            }
            harness.set_branch_view_root_from_bytes(&status.branch_view_root);

            if let Some(temp_dir) = owned_runtime_dir {
                if let Ok(mut guard) = harness.inner._temp_dir.lock() {
                    *guard = Some(temp_dir);
                }
            }

            if let Some(lock) = lock_slot.take() {
                if let Ok(mut guard) = harness.inner._lock.lock() {
                    *guard = Some(lock);
                }
            }

            Ok(harness)
        }

        /// Connect to an existing AgentHarborFS daemon at the specified socket path.
        ///
        /// When `activate_env` is false, the connection is tested but environment variables
        /// are not set. This is used during the retry loop in `start()` to avoid activating
        /// the interpose shim before the daemon is fully ready.
        pub fn connect_to_socket(
            socket_path: &Path,
            repo: &Path,
            runtime_dir: Option<&Path>,
        ) -> Result<Self> {
            Self::connect_to_socket_impl(socket_path, repo, runtime_dir, true)
        }

        /// Connect to a daemon already used by the active interpose shim.
        ///
        /// Preloaded harness subprocesses connect from the shim constructor before
        /// Rust code runs. For those processes, forcing another reconnect is unsafe
        /// because the shim stream is process-global and may be in use by sibling
        /// matrix worker threads.
        pub fn connect_to_active_socket(
            socket_path: &Path,
            repo: &Path,
            runtime_dir: Option<&Path>,
        ) -> Result<Self> {
            Self::connect_to_socket_impl(socket_path, repo, runtime_dir, false)
        }

        /// Internal implementation that controls whether to activate env vars.
        fn connect_to_socket_impl(
            socket_path: &Path,
            repo: &Path,
            runtime_dir: Option<&Path>,
            activate_env: bool,
        ) -> Result<Self> {
            let previous_socket = std::env::var_os("AGENTHARBORFS_INTERPOSE_SOCKET");
            let previous_exe = std::env::var_os("AGENTHARBORFS_INTERPOSE_EXE");
            let previous_branch_id = std::env::var_os("AGENTHARBORFS_BRANCH_ID");
            let previous_runtime_dir = std::env::var_os("AGENTHARBORFS_INTERPOSE_RUNTIME_DIR");

            let client_config =
                ClientConfig::builder("ah-fs-snapshots-provider", env!("CARGO_PKG_VERSION"))
                    .feature("control-plane-only")
                    .build()
                    .context("failed to construct AgentHarborFS client configuration")?;

            // Test the connection
            let _client = AgentHarborFsClient::connect(socket_path, &client_config)
                .map_err(|err| {
                    tracing::warn!(
                        socket = %socket_path.display(),
                        error = %err,
                        "AgentHarborFS harness could not connect to daemon socket"
                    );
                    err
                })
                .context("failed to connect to existing AgentHarborFS daemon")?;

            let current_exe =
                std::env::current_exe().context("failed to resolve current executable")?;

            let runtime_dir_set = runtime_dir
                .map(PathBuf::from)
                .or_else(|| socket_path.parent().map(PathBuf::from));

            // Only set environment variables and trigger reconnect when requested.
            // During the retry loop in start(), we skip this to avoid activating
            // the interpose shim before the daemon is fully ready. If the process
            // was already launched with the same interpose context, avoid a
            // redundant reconnect: the shim connection is process-global and
            // concurrent reconnects can temporarily clear it for sibling threads.
            let socket_runtime_already_active = interpose_socket_runtime_matches(
                previous_socket.as_ref(),
                previous_runtime_dir.as_ref(),
                socket_path,
                runtime_dir_set.as_deref(),
            );
            if activate_env && !socket_runtime_already_active {
                if let Some(dir) = runtime_dir_set.as_ref() {
                    std::env::set_var("AGENTHARBORFS_INTERPOSE_RUNTIME_DIR", dir);
                }
                std::env::set_var("AGENTHARBORFS_INTERPOSE_SOCKET", socket_path);
                std::env::set_var("AGENTHARBORFS_INTERPOSE_EXE", &current_exe);
                trigger_interpose_reconnect();
                tracing::info!(
                    target: "ah::sandbox::agentharborfs",
                    socket = %socket_path.display(),
                    runtime_dir = ?runtime_dir_set,
                    "Configured AgentHarborFS interpose env for existing daemon"
                );
            } else if activate_env {
                if !os_env_path_matches(previous_exe.as_ref(), &current_exe) {
                    std::env::set_var("AGENTHARBORFS_INTERPOSE_EXE", &current_exe);
                }
                tracing::debug!(
                    target: "ah::sandbox::agentharborfs",
                    socket = %socket_path.display(),
                    runtime_dir = ?runtime_dir_set,
                    "AgentHarborFS interpose env already targets this daemon; keeping existing shim connection"
                );
            }

            Ok(Self {
                inner: Arc::new(AgentHarborFsHarnessInner {
                    _temp_dir: Mutex::new(None), // No temp dir for existing daemon
                    supervisor_mount: Mutex::new(None),
                    socket_path: socket_path.to_path_buf(),
                    daemon: Mutex::new(None), // No daemon process to manage
                    workspace_path: repo.to_path_buf(),
                    source_repo: repo.to_path_buf(),
                    client_config,
                    previous_socket,
                    previous_exe,
                    previous_branch_id,
                    previous_runtime_dir,
                    runtime_dir_set: runtime_dir_set.map(|p| p.into_os_string()),
                    exe_path: current_exe,
                    _lock: Mutex::new(None),
                    backstore_root: Mutex::new(None),
                    branch_view_root: Mutex::new(None),
                }),
            })
        }

        pub fn socket_path(&self) -> &Path {
            &self.inner.socket_path
        }

        /// Activate the interpose environment variables and trigger reconnect.
        ///
        /// This should be called after confirming the daemon is ready and accepting
        /// connections. It sets AGENTHARBORFS_INTERPOSE_SOCKET, AGENTHARBORFS_INTERPOSE_EXE, and
        /// optionally AGENTHARBORFS_INTERPOSE_RUNTIME_DIR, then triggers the shim to reconnect.
        pub fn activate_interpose_env(&self) {
            if let Some(dir) = self.inner.runtime_dir_set.as_ref() {
                std::env::set_var("AGENTHARBORFS_INTERPOSE_RUNTIME_DIR", dir);
            }
            std::env::set_var("AGENTHARBORFS_INTERPOSE_SOCKET", &self.inner.socket_path);
            std::env::set_var("AGENTHARBORFS_INTERPOSE_EXE", &self.inner.exe_path);
            trigger_interpose_reconnect();
            tracing::info!(
                target: "ah::sandbox::agentharborfs",
                socket = %self.inner.socket_path.display(),
                runtime_dir = ?self.inner.runtime_dir_set,
                "Activated AgentHarborFS interpose env after confirming daemon ready"
            );
        }

        pub fn connect(&self) -> Result<AgentHarborFsClient> {
            AgentHarborFsClient::connect(self.socket_path(), &self.inner.client_config)
        }

        pub fn claim_supervisor_session_ownership(
            &self,
        ) -> Result<Option<SupervisorSessionOwnership>> {
            let mut slot = self.inner.lock_supervisor_mount();
            let Some(owner) = slot.as_mut() else {
                return Ok(None);
            };
            owner.session_owners = owner.session_owners.checked_add(1).ok_or_else(|| {
                anyhow!("AgentHarborFS supervisor mount session ownership overflow")
            })?;
            Ok(Some(SupervisorSessionOwnership {
                inner: self.inner.clone(),
                active: true,
            }))
        }

        pub fn release_supervisor_session_ownership(&self) {
            self.inner.lock_supervisor_mount().take();
        }

        /// Keep the runtime directory this harness created for the daemon
        /// (its socket lives there) when the harness is dropped: a branch
        /// handed to its ledger obligation outlives this process, and the
        /// supervisor reclaims the directory with the session.
        pub fn keep_runtime_dir(&self) {
            if let Ok(mut guard) = self.inner._temp_dir.lock() {
                if let Some(dir) = guard.take() {
                    let _ = dir.keep();
                }
            }
        }

        /// Set the branch ID environment variable for interposition
        pub fn set_branch_id_env(&self, branch_id: &str) {
            std::env::set_var("AGENTHARBORFS_BRANCH_ID", branch_id);
        }

        pub fn workspace_path(&self) -> Result<PathBuf> {
            Ok(self.inner.workspace_path.clone())
        }

        /// The daemon's backstore root (its `--backstore-root`), as
        /// reported by the supervisor at session-mount time.  `Some` for
        /// harnesses created by `start()` against a supervisor that
        /// surfaces `backstore_root` in its status; `None` when connected
        /// to a pre-existing daemon (`connect_to_socket` /
        /// `connect_to_active_socket`) that hasn't been re-queried,
        /// or when the daemon ran in a mode without a HostFs
        /// backstore.  Processes name its path-mirrored upper, never the
        /// root itself: see [`Self::scratch_upper`].
        pub fn backstore_root(&self) -> Option<PathBuf> {
            self.inner.backstore_root.lock().ok().and_then(|g| g.clone())
        }

        /// The path-mirrored upper of a scratch (HostFs) session, under
        /// [`Self::backstore_root`] beside the content blobs
        /// (`agentharborfs_core::storage::path_mirrored_upper`). Returned
        /// as the `exec_path` of the prepared workspace so the sandbox
        /// triggers its bind-mount over the application's workspace path
        /// (see AgentHarborFS.md §"Interpose Mode Critical Requirements"
        /// for the isolation contract), and named to the shim as
        /// `AGENTHARBORFS_INTERPOSE_BACKSTORE_ROOT`.
        pub fn scratch_upper(&self) -> Option<PathBuf> {
            self.backstore_root()
                .map(|root| agentharborfs_core::storage::path_mirrored_upper(&root))
        }

        /// The directory the sandbox binds over the workspace for `branch`:
        /// the branch's directory on the daemon's branch view when the
        /// daemon serves a store (`AgentHarborFS-Persistence.md` § The
        /// interpose transport, item 2; `Local-Sandboxing-on-Linux.md` § 5.1,
        /// "the AgentHarborFS branch view"), else the path-mirrored upper of
        /// a scratch session.
        pub fn exec_root_for_branch(&self, branch: &str) -> Option<PathBuf> {
            match self.branch_view_root() {
                Some(view) => Some(view.join("branches").join(branch)),
                None => self.scratch_upper(),
            }
        }

        /// See [`Self::exec_root_for_branch`].
        pub fn branch_view_root(&self) -> Option<PathBuf> {
            self.inner.branch_view_root.lock().ok().and_then(|g| g.clone())
        }

        pub fn set_branch_view_root_from_bytes(&self, raw: &[u8]) {
            if raw.is_empty() {
                return;
            }
            let view = PathBuf::from(String::from_utf8_lossy(raw).into_owned());
            if let Ok(mut guard) = self.inner.branch_view_root.lock() {
                *guard = Some(view);
            }
        }

        pub fn set_backstore_root_from_bytes(&self, raw: &[u8]) {
            if raw.is_empty() {
                return;
            }
            let backstore = PathBuf::from(String::from_utf8_lossy(raw).into_owned());
            if let Ok(mut guard) = self.inner.backstore_root.lock() {
                *guard = Some(backstore);
            }
        }

        #[allow(dead_code)]
        pub fn source_repo(&self) -> &Path {
            &self.inner.source_repo
        }
    }

    pub fn snapshot_ids_at_socket(socket_path: &Path) -> Result<Vec<String>> {
        snapshot_ids_at_socket_with_timeout(socket_path, crate::mount_probe::control_rpc_timeout())
    }

    pub(super) fn snapshot_ids_at_socket_with_timeout(
        socket_path: &Path,
        timeout: Duration,
    ) -> Result<Vec<String>> {
        let client_config =
            ClientConfig::builder("ah-fs-snapshots-presence", env!("CARGO_PKG_VERSION"))
                .feature("control-plane-only")
                .read_timeout(timeout)
                .write_timeout(timeout)
                .build()
                .context("failed to construct AgentHarborFS presence client configuration")?;
        let mut client = AgentHarborFsClient::connect(socket_path, &client_config)
            .context("failed to connect to persisted AgentHarborFS control socket")?;
        let snapshots = client.snapshot_list().context("AgentHarborFS snapshot_list failed")?;
        Ok(snapshots.into_iter().map(|snapshot| snapshot.id).collect())
    }

    /// A control-plane client of the interpose daemon at `socket_path`.
    fn control_client(socket_path: &Path) -> Result<AgentHarborFsClient> {
        let client_config =
            ClientConfig::builder("ah-fs-snapshots-provider", env!("CARGO_PKG_VERSION"))
                .feature("control-plane-only")
                .read_timeout(crate::mount_probe::control_rpc_timeout())
                .write_timeout(crate::mount_probe::control_rpc_timeout())
                .build()
                .context("failed to construct AgentHarborFS client configuration")?;
        AgentHarborFsClient::connect(socket_path, &client_config).with_context(|| {
            format!(
                "connect to AgentHarborFS daemon at {}",
                socket_path.display()
            )
        })
    }

    /// Whether the interpose daemon at `socket_path` holds branch
    /// `daemon_branch_id`: the check `ah branch exec` makes before it starts
    /// a process bound to the branch, so a branch whose daemon is gone or
    /// no longer holds it is refused, naming both, instead of binding to
    /// nothing.
    pub fn interpose_branch_is_served(socket_path: &Path, daemon_branch_id: &str) -> Result<bool> {
        let mut client = control_client(socket_path)?;
        let branches = client.branch_list().context("AgentHarborFS branch_list failed")?;
        Ok(branches.iter().any(|branch| branch.id == daemon_branch_id))
    }

    /// `branch.delete` of interpose branch `daemon_branch_id` on the daemon
    /// at `socket_path`, **without** force: the daemon refuses (`EBUSY`,
    /// code 16, named in the error) while a live process is bound to it
    /// (`specs/CLI/snapshot.md` § `delete`). `Ok(false)` when the daemon no
    /// longer holds it, or the daemon itself is gone (its socket removed):
    /// its interpose branches went with it.
    pub fn delete_interpose_branch(socket_path: &Path, daemon_branch_id: &str) -> Result<bool> {
        if !socket_path.exists() {
            tracing::warn!(
                socket = %socket_path.display(),
                branch = daemon_branch_id,
                "the AgentHarborFS daemon of an interpose branch is gone; the branch went with it"
            );
            return Ok(false);
        }
        let mut client = control_client(socket_path)?;
        match client.branch_delete(daemon_branch_id, false) {
            Ok(_) => Ok(true),
            Err(error) if format!("{error:#}").contains("(code 2)") => Ok(false),
            Err(error) => Err(error),
        }
    }

    /// End the supervisor session serving the interpose daemon at
    /// `socket_path` when it holds nothing anyone can use any more: no
    /// branch but the default one and no snapshot. Returns whether it was
    /// ended. Called after `ah branch delete` and `ah snapshot delete` of
    /// an interpose object: the daemon "stops when `ah branch delete`
    /// reclaims the branch" (`specs/CLI/snapshot.md` § `ah branch exec`,
    /// "The binding belongs to the branch"), and the supervisor reclaims the
    /// session's runtime directory with it. A daemon that is gone has
    /// nothing to end. A session that still holds a branch (a child of the
    /// deleted one, D1) or a snapshot (which `ah branch create
    /// --from-snapshot` may still branch) keeps running.
    pub fn release_interpose_session_if_empty(socket_path: &Path) -> Result<bool> {
        if !socket_path.exists() {
            return Ok(false);
        }
        let mut client = control_client(socket_path)?;
        let branches = client.branch_list()?;
        if branches.iter().any(|branch| branch.id.bytes().any(|byte| byte != b'0')) {
            return Ok(false);
        }
        if !client.snapshot_list()?.is_empty() {
            return Ok(false);
        }
        drop(client);
        // The object the caller deleted is gone either way; a session the
        // supervisor cannot end is reported, and its runtime directory is
        // what remains of it.
        match DaemonClient::new().unmount_agentharborfs_interpose_at(socket_path) {
            Ok(()) => Ok(true),
            Err(err) => {
                tracing::warn!(
                    socket = %socket_path.display(),
                    error = %err,
                    "could not end the emptied AgentHarborFS interpose session"
                );
                Ok(false)
            }
        }
    }

    /// `snapshot.delete` of `snapshot_id` on the interpose daemon at
    /// `socket_path`, returning the bytes reclaimed. The daemon refuses
    /// (`EBUSY`, named in the error) while a live branch was made from the
    /// snapshot.
    pub fn snapshot_delete_at_socket(socket_path: &Path, snapshot_id: &str) -> Result<u64> {
        control_client(socket_path)?.snapshot_delete(snapshot_id)
    }

    pub fn close_interpose_session_at_socket(
        socket_path: &Path,
        cleanup_token: &str,
    ) -> Result<()> {
        let client_config =
            ClientConfig::builder("ah-fs-snapshots-provider", env!("CARGO_PKG_VERSION"))
                .feature("control-plane-only")
                .build()
                .context("failed to construct AgentHarborFS client configuration")?;
        let mut client =
            AgentHarborFsClient::connect(socket_path, &client_config).with_context(|| {
                format!(
                    "connect to AgentHarborFS daemon at {}",
                    socket_path.display()
                )
            })?;
        client
            .close_session(cleanup_token)
            .context("close AgentHarborFS branch session")?;
        Ok(())
    }

    /// Serialize AgentHarborFS harness usage across the entire test process.
    ///
    /// Multiple binaries (unit + integration tests) all speak to the same privileged daemon.
    /// Requiring a global lock prevents one test from tearing down the daemon socket while
    /// another is still waiting to connect, eliminating the flakiness we saw when `nextest`
    /// ran AgentHarborFS scenarios in parallel across crates.
    fn acquire_global_lock() -> Result<LockFile> {
        let lock_path = std::env::temp_dir().join("agentharborfs-provider.lock");
        let mut lock = LockFile::open(&lock_path).with_context(|| {
            format!(
                "failed to open AgentHarborFS global lock file at {}",
                lock_path.display()
            )
        })?;
        lock.lock().with_context(|| {
            format!(
                "failed to acquire AgentHarborFS global lock at {}",
                lock_path.display()
            )
        })?;
        Ok(lock)
    }

    fn interpose_socket_runtime_matches(
        current_socket: Option<&OsString>,
        current_runtime_dir: Option<&OsString>,
        expected_socket: &Path,
        expected_runtime_dir: Option<&Path>,
    ) -> bool {
        os_env_path_matches(current_socket, expected_socket)
            && match expected_runtime_dir {
                Some(expected) => os_env_path_matches(current_runtime_dir, expected),
                None => current_runtime_dir.is_none(),
            }
    }

    fn os_env_path_matches(current: Option<&OsString>, expected: &Path) -> bool {
        current
            .map(|value| paths_equivalent(Path::new(value), expected))
            .unwrap_or(false)
    }

    fn paths_equivalent(left: &Path, right: &Path) -> bool {
        if left == right {
            return true;
        }

        match (left.canonicalize(), right.canonicalize()) {
            (Ok(left), Ok(right)) => left == right,
            _ => false,
        }
    }

    fn trigger_interpose_reconnect() {
        unsafe {
            tracing::debug!("AgentHarborFsHarness: attempting to trigger interpose reconnect");
            let symbol = CString::new("agentharborfs_interpose_force_reconnect")
                .expect("CString conversion for reconnect symbol");
            let func_ptr = libc::dlsym(libc::RTLD_DEFAULT, symbol.as_ptr());
            if func_ptr.is_null() {
                tracing::debug!(
                    "AgentHarborFsHarness: reconnect symbol not found in interpose shim (expected when shim is only in child process)"
                );
                return;
            }
            let func: unsafe extern "C" fn() = std::mem::transmute(func_ptr);
            func();
        }
    }

    #[allow(dead_code)]
    fn wait_for_socket(path: &Path, timeout: Duration) -> Result<()> {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if path.exists() {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        Err(anyhow!(
            "socket {} not created within {:?}",
            path.display(),
            timeout
        ))
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn interpose_socket_runtime_matches_existing_active_context() {
            let socket = PathBuf::from("/tmp/agentharborfs.sock");
            let runtime = PathBuf::from("/tmp/agentharborfs-runtime");
            let socket_env = socket.clone().into_os_string();
            let runtime_env = runtime.clone().into_os_string();

            assert!(interpose_socket_runtime_matches(
                Some(&socket_env),
                Some(&runtime_env),
                &socket,
                Some(&runtime),
            ));
        }

        #[test]
        fn interpose_socket_runtime_stays_active_when_exe_is_missing() {
            let socket = PathBuf::from("/tmp/agentharborfs.sock");
            let runtime = PathBuf::from("/tmp/agentharborfs-runtime");
            let socket_env = socket.clone().into_os_string();
            let runtime_env = runtime.clone().into_os_string();

            assert!(interpose_socket_runtime_matches(
                Some(&socket_env),
                Some(&runtime_env),
                &socket,
                Some(&runtime),
            ));
        }

        #[test]
        fn path_matching_accepts_canonical_equivalent_paths() {
            let current_dir = std::env::current_dir().expect("current directory should resolve");
            let Some(name) = current_dir.file_name() else {
                return;
            };
            let equivalent = current_dir.join("..").join(name);

            assert!(paths_equivalent(&current_dir, &equivalent));
        }
    }
}

#[cfg(test)]
mod tests {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    use super::*;

    /// The no-daemon error on macOS is actionable: it names the absent socket,
    /// says the daemon is a launchd service that is not spawned on demand, and
    /// gives the install path and the spec reference. Runnable on Linux because
    /// `macos_daemon_not_running_error` is compiled under `test` too.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn macos_daemon_not_running_error_is_actionable() {
        let socket = std::path::Path::new("/var/run/agent-harbor/ah-fs-snapshots-daemon");
        let msg = macos_daemon_not_running_error(socket).to_string();
        assert!(msg.contains("not running"), "{msg}");
        assert!(msg.contains("launchd"), "{msg}");
        assert!(msg.contains("install"), "{msg}");
        assert!(
            msg.contains("/var/run/agent-harbor/ah-fs-snapshots-daemon"),
            "{msg}"
        );
        assert!(msg.contains("FS-Snapshots-Overview.md"), "{msg}");
        assert!(!msg.contains("via supervisor"), "{msg}");
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    struct TestLog {
        file: std::fs::File,
        path: PathBuf,
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    impl TestLog {
        fn new(test_name: &str) -> Self {
            use std::io::Write;

            let log_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../target/test-logs/ah-fs-snapshots");
            std::fs::create_dir_all(&log_dir).expect("create AgentHarborFS test log directory");
            let path = log_dir.join(format!("{test_name}-{}.log", generate_unique_id()));
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
                .expect("create unique AgentHarborFS test log");
            writeln!(file, "test={test_name}").expect("write AgentHarborFS test log header");
            Self { file, path }
        }

        fn record(&mut self, message: impl std::fmt::Display) {
            use std::io::Write;

            writeln!(self.file, "{message}").expect("write AgentHarborFS test log");
        }
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    impl Drop for TestLog {
        fn drop(&mut self) {
            use std::io::Write;

            let _ = self.file.flush();
            if std::thread::panicking() {
                let size =
                    std::fs::metadata(&self.path).map(|metadata| metadata.len()).unwrap_or(0);
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "AgentHarborFS test log: {} ({} bytes)",
                    self.path.display(),
                    size
                );
            }
        }
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn snapshot_presence_without_durable_control_endpoint_fails_closed() {
        let mut log = TestLog::new("agentharborfs-snapshot-presence-durable-control-gap");
        let snapshot = SnapshotRef {
            id: "agentharborfs-presence-snapshot".to_string(),
            label: None,
            provider: SnapshotProviderKind::AgentHarborFs,
            meta: HashMap::from([
                (
                    META_SNAPSHOT_ID.to_string(),
                    "agentharborfs-presence-snapshot".to_string(),
                ),
                (
                    META_SESSION_TOKEN.to_string(),
                    "agentharborfs-session:persisted".to_string(),
                ),
                (META_BRANCH_ID.to_string(), "persisted-branch".to_string()),
            ]),
        };

        let result = AgentHarborFsProvider::new().snapshot_presence(&snapshot);
        log.record(format!("snapshot={snapshot:?}\npresence_result={result:?}"));
        let error = result.expect_err(
            "session-only AgentHarborFS metadata cannot prove absence after process restart",
        );
        assert!(
            error.to_string().contains("no recoverable durable control endpoint"),
            "unexpected AgentHarborFS recovery error; log={}",
            log.path.display()
        );
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn snapshot_presence_accepts_parent_alias_and_rejects_final_symlink() {
        use std::os::unix::fs::FileTypeExt;

        let mut log = TestLog::new("agentharborfs-snapshot-presence-exact-control-path");
        let temp = tempfile::tempdir().expect("create AgentHarborFS control-path tempdir");
        let real_parent = temp.path().join("real-control");
        std::fs::create_dir(&real_parent).expect("create real AgentHarborFS control parent");
        let aliased_parent = temp.path().join("control-alias");
        std::os::unix::fs::symlink(&real_parent, &aliased_parent)
            .expect("create AgentHarborFS control parent symlink");
        let socket = real_parent.join("agentharborfs.sock");
        let _listener = std::os::unix::net::UnixListener::bind(&socket)
            .expect("bind exact AgentHarborFS control socket");
        let aliased_socket = aliased_parent.join("agentharborfs.sock");
        let alias_result =
            inspect_exact_persisted_path_bounded(&aliased_socket, "test control socket");
        log.record(format!("parent_alias_result={alias_result:?}"));
        assert!(
            alias_result.expect("stable parent alias must resolve").file_type().is_socket(),
            "resolved parent alias must retain the socket endpoint; log={}",
            log.path.display()
        );

        let final_symlink = temp.path().join("agentharborfs-final-symlink.sock");
        std::os::unix::fs::symlink(&socket, &final_symlink)
            .expect("create final AgentHarborFS socket symlink");
        let final_error =
            inspect_exact_persisted_path_bounded(&final_symlink, "test final control socket")
                .expect_err("the final persisted endpoint must never be followed");
        log.record(format!("final_symlink_error={final_error}"));
        assert!(
            final_error.to_string().contains("is a symlink"),
            "unexpected final-component error; log={}",
            log.path.display()
        );

        let dangling_parent = temp.path().join("dangling-control-parent");
        std::os::unix::fs::symlink(temp.path().join("missing-control-parent"), &dangling_parent)
            .expect("create dangling AgentHarborFS control parent");
        let dangling_error = inspect_exact_persisted_path_bounded(
            &dangling_parent.join("agentharborfs.sock"),
            "test dangling control socket",
        )
        .expect_err("a dangling parent cannot prove endpoint or snapshot absence");
        log.record(format!("dangling_parent_error={dangling_error}"));
        assert!(
            dangling_error.to_string().contains("Cannot resolve AgentHarborFS"),
            "unexpected dangling-parent error; log={}",
            log.path.display()
        );
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn snapshot_presence_socket_exchange_times_out_when_daemon_is_unresponsive() {
        let mut log = TestLog::new("agentharborfs-snapshot-presence-unresponsive-socket");
        let temp = tempfile::tempdir().expect("create unresponsive AgentHarborFS socket tempdir");
        let socket = temp.path().join("agentharborfs.sock");
        let listener = std::os::unix::net::UnixListener::bind(&socket)
            .expect("bind unresponsive AgentHarborFS control socket");
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accept AgentHarborFS presence client");
            let _stream = stream;
            let _ = release_rx.recv_timeout(std::time::Duration::from_secs(2));
        });
        let timeout = std::time::Duration::from_millis(100);
        let started = std::time::Instant::now();
        let result = runtime::snapshot_ids_at_socket_with_timeout(&socket, timeout);
        let elapsed = started.elapsed();
        let _ = release_tx.send(());
        server.join().expect("join unresponsive AgentHarborFS listener");
        log.record(format!(
            "timeout={timeout:?} elapsed={elapsed:?} result={result:?}"
        ));

        let error = result.expect_err("an unresponsive control socket must remain an error");
        let socket_error = error
            .chain()
            .find_map(|cause| cause.downcast_ref::<std::io::Error>())
            .expect("timeout error chain must retain the socket I/O error");
        assert!(
            matches!(
                socket_error.kind(),
                std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
            ),
            "unexpected socket error kind {:?}; log={}",
            socket_error.kind(),
            log.path.display()
        );
        assert!(
            elapsed >= timeout / 2,
            "listener must remain live long enough to exercise the read timeout; log={}",
            log.path.display()
        );
        assert!(
            elapsed < std::time::Duration::from_secs(1),
            "presence exchange exceeded its prompt timeout bound; log={}",
            log.path.display()
        );
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn assert_release_outcome(
        provider: &AgentHarborFsProvider,
        token: &str,
        session: MacOsSession,
        expected_released: bool,
        log: &mut TestLog,
    ) {
        provider
            ._state
            .lock()
            .expect("AgentHarborFS provider state poisoned")
            .sessions
            .insert(token.to_string(), session);

        let result = provider.release_cleanup_ownership(token);
        log.record(format_args!(
            "token={token} expected_released={expected_released} result={result:?}"
        ));

        if expected_released {
            assert!(
                result.is_ok(),
                "handoff-capable session was rejected; log={}",
                log.path.display()
            );
        } else {
            assert!(
                matches!(
                    result,
                    Err(Error::Provider { ref message })
                        if message == "this AgentHarborFS session owns process-local resources and cannot be handed off"
                ),
                "process-local session returned the wrong handoff result; log={}",
                log.path.display()
            );
        }

        let remains_registered = provider
            ._state
            .lock()
            .expect("AgentHarborFS provider state poisoned")
            .sessions
            .contains_key(token);
        assert_eq!(
            remains_registered,
            !expected_released,
            "handoff must remove transferable sessions and restore rejected sessions; log={}",
            log.path.display()
        );
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn release_cleanup_ownership_preserves_platform_session_contract() {
        let mut log = TestLog::new("release-cleanup-ownership-preserves-platform-session-contract");
        let mount = tempfile::tempdir().expect("create fake AgentHarborFS mount");
        let control_dir = mount.path().join(".agentharborfs");
        std::fs::create_dir(&control_dir).expect("create fake AgentHarborFS control directory");
        let control_path = control_dir.join("control");
        std::fs::write(&control_path, []).expect("create fake AgentHarborFS control file");

        let provider = AgentHarborFsProvider::new();
        let fuse_token = fuse_cleanup_token("test-fuse-branch", mount.path());
        let fuse_session = FuseSession {
            control: fuse::ControlClient::new(control_path)
                .expect("construct fake FUSE control client"),
            cleanup_token: fuse_token.clone(),
            workspace_path: mount.path().join("workspace"),
            mount_root: mount.path().to_path_buf(),
            branch_id: "test-fuse-branch".to_string(),
            current_snapshot: Mutex::new(None),
            mode: WorkingCopyMode::CowOverlay,
            readonly_exports: Vec::new(),
        };
        assert_release_outcome(
            &provider,
            &fuse_token,
            MacOsSession::Fuse(fuse_session),
            true,
            &mut log,
        );

        #[cfg(target_os = "macos")]
        {
            for (token, owns_mount) in [("test-fskit-reused", false), ("test-fskit-owned", true)] {
                let session = FSKitSession {
                    fskit_mode: owns_mount.then(agentharborfs::FSKitMode::new),
                    control: fskit_control::FSKitControlClient::new(mount.path())
                        .expect("construct fake FSKit control client"),
                    cleanup_token: token.to_string(),
                    mount_point: mount.path().to_path_buf(),
                    source_repo: mount.path().to_path_buf(),
                    branch_id: format!("branch-{token}"),
                    current_snapshot: Mutex::new(None),
                    owns_mount,
                    pool_entry_id: None,
                };
                assert_release_outcome(
                    &provider,
                    token,
                    MacOsSession::FSKit(session),
                    !owns_mount,
                    &mut log,
                );
            }
        }

        log.record("ownership contract verified");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn owned_fskit_mounts_are_not_preserved_without_pool_acquire_path() {
        assert!(
            !AgentHarborFsProvider::preserve_owned_fskit_mounts_in_pool(),
            "owned FSKit cleanup must tear mounts down until pool acquisition is implemented"
        );
    }

    #[cfg(target_os = "macos")]
    #[tokio::test(flavor = "multi_thread")]
    async fn owned_future_bridge_runs_inside_multi_thread_tokio_runtime() {
        let value = AgentHarborFsProvider::block_on_owned_future("test future", async { 42usize })
            .expect("owned future should run inside a multi-thread Tokio runtime");

        assert_eq!(value, 42);
    }

    #[cfg(target_os = "macos")]
    #[tokio::test(flavor = "current_thread")]
    async fn owned_future_bridge_runs_inside_current_thread_tokio_runtime() {
        let value = AgentHarborFsProvider::block_on_owned_future("test future", async { 42usize })
            .expect("owned future should run inside a current-thread Tokio runtime");

        assert_eq!(value, 42);
    }
}

/// Windows mode-dispatch regressions.
///
/// Until `8735467c6` the Windows arm of
/// `AgentHarborFsProvider::prepare_writable_workspace` **never read
/// `self.mode`** — the mode dispatch was gated to
/// `#[cfg(any(target_os = "macos", target_os = "linux"))]`. So
/// `--fs-snapshots agentharborfs-interpose` and `--fs-snapshots
/// agentharborfs` produced the same `PreparedWorkspace`: both mounted a
/// WinFsp volume and returned an `exec_path` inside a branch under it.
/// That is the root defect behind the 76 %-of-adapter-time-on-passthrough
/// measurement in `docs/AgentHarborFS-Overhead-Research-Log.md`.
#[cfg(all(test, target_os = "windows"))]
mod windows_mode_dispatch_tests {
    use super::*;
    use ah_fs_snapshots_traits::FsSnapshotProvider;

    /// RAII env guard. Tests in this module mutate a process-global and
    /// must restore it; nextest runs each test in its own process, so the
    /// mutation cannot race a sibling.
    struct EnvGuard {
        key: &'static str,
        prior: Option<std::ffi::OsString>,
    }

    impl EnvGuard {
        fn set(key: &'static str, value: &str) -> Self {
            let prior = std::env::var_os(key);
            // SAFETY: see the module note above.
            unsafe { std::env::set_var(key, value) };
            Self { key, prior }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            // SAFETY: see the module note above.
            unsafe {
                match self.prior.take() {
                    Some(v) => std::env::set_var(self.key, v),
                    None => std::env::remove_var(self.key),
                }
            }
        }
    }

    /// The safety-net decision must accept exactly the same "switched
    /// off" spellings the launcher's own `env_value_is_disabled` does.
    ///
    /// They are two functions that must agree, and they used to be two
    /// independent reads of the environment: the provider did not consult
    /// the variable at all and mounted unconditionally, while the launcher
    /// did. Drift here reintroduces "mounted a volume nothing redirects
    /// to" silently.
    #[test]
    fn safety_net_recognises_every_off_spelling_and_defaults_on() {
        for off in ["0", "false", "off", "no", "disabled", "  OFF  ", "False"] {
            let _g = EnvGuard::set(ENV_INTERPOSE_SAFETY_NET, off);
            assert!(
                !windows_interpose_safety_net_enabled(),
                "`{off}` must switch the interpose safety net OFF"
            );
        }
        for on in ["1", "true", "on", "yes", ""] {
            let _g = EnvGuard::set(ENV_INTERPOSE_SAFETY_NET, on);
            assert!(
                windows_interpose_safety_net_enabled(),
                "`{on}` must leave the interpose safety net ON                  (default-on is the posture-preserving choice)"
            );
        }
        {
            let prior = std::env::var_os(ENV_INTERPOSE_SAFETY_NET);
            // SAFETY: see the module note above.
            unsafe { std::env::remove_var(ENV_INTERPOSE_SAFETY_NET) };
            let enabled = windows_interpose_safety_net_enabled();
            unsafe {
                match prior {
                    Some(v) => std::env::set_var(ENV_INTERPOSE_SAFETY_NET, v),
                    None => std::env::remove_var(ENV_INTERPOSE_SAFETY_NET),
                }
            }
            assert!(enabled, "absent variable must mean the safety net is ON");
        }
    }

    /// With the safety net off, an interpose session must run at its
    /// **real workspace path** and must not mount anything.
    ///
    /// Two independent assertions, because each catches a different half
    /// of the old behaviour:
    ///
    ///  * `exec_path == repo` — previously it was
    ///    `<mount>ranches\<id>\<drive-relative-workspace>`, i.e. a path
    ///    inside a WinFsp volume;
    ///  * the cleanup token is the interpose-direct shape, which proves we
    ///    did not go through `prepare_writable_workspace_with_policy` (the
    ///    only producer of `agentharborfs:fuse:` tokens, and the function
    ///    that creates the branch).
    ///
    /// Hermetic: no WinFsp, no daemon, no control endpoint. That is the
    /// point — before the fix this call could not even be made without a
    /// live mount, because the provider always tried to join one.
    #[test]
    fn interpose_without_the_safety_net_runs_at_the_real_workspace_and_mounts_nothing() {
        let _g = EnvGuard::set(ENV_INTERPOSE_SAFETY_NET, "0");
        // Deliberately point the control endpoint at a path that does not
        // exist. If the provider still tried to join a mount, it would
        // fail here rather than silently succeeding against the
        // developer's real shared host.
        let _control = EnvGuard::set(
            "AGENTHARBORFS_CONTROL_PATH",
            r"D:	his-path-must-not-existgentharborfs\control",
        );

        let repo = tempfile::tempdir().expect("temp workspace");
        let provider = AgentHarborFsProvider::with_mode(AgentHarborFsMode::Interpose);

        let prepared = provider
            .prepare_writable_workspace(repo.path(), WorkingCopyMode::CowOverlay)
            .expect(
                "interpose mode with the safety net off must prepare a workspace without                  mounting anything",
            );

        assert_eq!(
            prepared.exec_path,
            repo.path(),
            "an interpose session with no device map must run at the real workspace              path; an exec_path under a mount means a WinFsp volume was created and              the whole-drive redirect was expected to point at it"
        );
        assert!(
            prepared
                .cleanup_token
                .starts_with(AGENTHARBORFS_INTERPOSE_DIRECT_CLEANUP_PREFIX),
            "expected an interpose-direct cleanup token (no branch to delete); got `{}`.              A `{AGENTHARBORFS_FUSE_CLEANUP_PREFIX}`-shaped token means the branch-creating              WinFsp path ran.",
            prepared.cleanup_token
        );
        assert_eq!(prepared.provider, SnapshotProviderKind::AgentHarborFs);

        // Cleanup must be a no-op, not an attempt to reach a control
        // endpoint that never existed.
        provider
            .cleanup(&prepared.cleanup_token)
            .expect("cleanup of a mount-less interpose session must succeed as a no-op");
    }

    /// FSKit is a macOS transport; asking for it on Windows must be an
    /// explicit error rather than silently landing on WinFsp.
    ///
    /// Before the dispatch existed this was exactly what happened: every
    /// mode, FSKit included, ran the WinFsp block.
    #[test]
    fn fskit_mode_is_rejected_on_windows() {
        let repo = tempfile::tempdir().expect("temp workspace");
        let provider = AgentHarborFsProvider::with_mode(AgentHarborFsMode::FSKit);
        let err = provider
            .prepare_writable_workspace(repo.path(), WorkingCopyMode::CowOverlay)
            .expect_err("FSKit must not be silently satisfied by the WinFsp transport");
        let text = err.to_string();
        assert!(
            text.contains("FSKit"),
            "the error must name FSKit so the operator knows what was rejected; got `{text}`"
        );
    }
}
