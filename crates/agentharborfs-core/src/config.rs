// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Configuration types for AgentHarborFS Core

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Case sensitivity modes
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub enum CaseSensitivity {
    Sensitive,
    InsensitivePreserving,
}

/// Memory policy for storage backends
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MemoryPolicy {
    pub max_bytes_in_memory: Option<u64>,
    pub spill_directory: Option<PathBuf>,
}

impl Default for MemoryPolicy {
    fn default() -> Self {
        Self {
            // 64 GiB. The in-memory backstore only grows lazily on writes,
            // so a generous ceiling lets self-hosting workloads (e.g. a full
            // agent-harbor cargo build) finish without ENOSPC, while modest
            // workloads still pay only for what they actually use.
            max_bytes_in_memory: Some(64 * 1024 * 1024 * 1024),
            spill_directory: None,
        }
    }
}

/// System limits
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FsLimits {
    pub max_open_handles: u32,
    pub max_branches: u32,
    pub max_snapshots: u32,
}

impl Default for FsLimits {
    fn default() -> Self {
        Self {
            // 65536, as specified by the `FsLimits` construction in
            // `specs/AgentHarborFS/AgentHarborFS-Core.md` §"Usage
            // Sketch (Rust)". The code previously defaulted to 10000, which
            // disagreed with the spec and had no documented derivation.
            //
            // The spec value is also the operationally correct one. This
            // limit is a *backstop* against unbounded growth of the handle
            // table, not a workload budget: the thing that actually bounds
            // the table in a long-lived daemon is per-process handle reaping
            // (see `Handle::owner` in `vfs.rs`, which exists precisely
            // because the kernel reaps a dying process's HANDLEs without the
            // interpose shim's `NtClose` hook ever running). Before reaping
            // existed, `bench-nim`'s `koch boot` — which spawns thousands of
            // short-lived gcc/cc1/as/ld processes — walked the table into the
            // 10000 cap partway through the run and every subsequent
            // `opendir` failed with `TooManyOpenFiles`. A cap that a real
            // build workload can reach is a cap set too low: crossing it is
            // indistinguishable, from the caller's side, from a genuine
            // resource exhaustion, so it must sit well above any legitimate
            // concurrent-handle count. 65536 is one handle table's natural
            // granularity (a 16-bit index space) and leaves that headroom
            // while still bounding a runaway leak to a bounded table.
            //
            // `insert_handle` enforces it atomically under the handle-table
            // mutex (`vfs.rs`), returning `FsError::TooManyOpenFiles`.
            max_open_handles: 65536,
            max_branches: 1000,
            max_snapshots: 10000,
        }
    }
}

/// Cache policy settings
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CachePolicy {
    pub attr_ttl_ms: u32,
    pub entry_ttl_ms: u32,
    pub negative_ttl_ms: u32,
    pub enable_readdir_plus: bool,
    pub auto_cache: bool,
    pub writeback_cache: bool,
    /// Reply with `FOPEN_DIRECT_IO` for every regular-file open so the kernel
    /// bypasses its page cache.  The trade-off: each `read(2)` round-trips
    /// to userspace (slower hot reads), but the kernel's `inode.size`
    /// short-circuit on `read(2)` is skipped, which fixes the
    /// cross-process "reader sees zero-length file" race that the FUSE
    /// protocol's WRITE reply can't close on its own (the reply doesn't
    /// carry updated attrs).  Recommended for write-heavy build workloads
    /// (cargo, ninja, …); leave off for read-mostly workloads.
    #[serde(default)]
    pub direct_io: bool,
    /// Attempt to negotiate `FUSE_PASSTHROUGH` at session init so the
    /// kernel routes `read(2)`/`write(2)` for handles with a real backing
    /// path straight to the backing fd, bypassing the userspace daemon
    /// for the hot I/O path.  Required for parallel build workloads on
    /// HostFs-backed mounts to dodge the cross-process read-after-write
    /// race that surfaces as flaky `E0463: can't find crate`.  Falls
    /// back gracefully when the kernel lacks the capability (Linux
    /// < 6.9 or `CONFIG_FUSE_PASSTHROUGH=n`) — the negotiation just
    /// logs the rejection and the adapter continues with regular FUSE
    /// reads/writes.  Per-handle passthrough is also a no-op for
    /// InMemory backstores (no path to forward to), so defaulting on
    /// is safe across all currently-supported backstores.  Set
    /// `AGENTHARBORFS_FUSE_PASSTHROUGH=0` to force-disable as a kill switch.
    #[serde(default = "default_enable_passthrough")]
    pub enable_passthrough: bool,
}

fn default_enable_passthrough() -> bool {
    // Re-enabled after the cross-process EIO race was identified and
    // fixed.  Root cause: the kernel's `fuse_inode_uncached_io_start`
    // returns `-EBUSY` when a second passthrough open arrives for an
    // inode that already has a *different* `struct fuse_backing`
    // registered — the FUSE adapter was creating one backing per
    // `fh` (via `FUSE_DEV_IOC_BACKING_OPEN`), so two concurrent opens
    // of the same path produced two backing ids and the second open
    // failed.  The adapter now reuses one `Arc<BackingId>` per inode
    // across concurrent opens (`PassthroughHandle::backing` /
    // `AgentHarborFsFuse::passthrough_inode_backings`).  Verified with the
    // standalone reproducer (`scripts/ah-fuse-passthrough-repro.sh`)
    // and the integration test
    // (`crates/agentharborfs-fuse-host/tests/daemon_passthrough_tests.rs`):
    // 10 fresh-mount runs × 32 procs × 50 iters now pass cleanly.
    true
}

impl Default for CachePolicy {
    fn default() -> Self {
        Self {
            attr_ttl_ms: 1000,
            entry_ttl_ms: 1000,
            negative_ttl_ms: 1000,
            enable_readdir_plus: true,
            auto_cache: true,
            writeback_cache: false,
            direct_io: false,
            enable_passthrough: default_enable_passthrough(),
        }
    }
}

/// Main filesystem configuration
///
/// All fields support `#[serde(default)]` so that partial JSON configs
/// (e.g. from `agentharborfs-winfsp-host --config`) only need to specify the
/// fields they want to override.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct FsConfig {
    #[serde(default = "default_case_sensitivity")]
    pub case_sensitivity: CaseSensitivity,
    #[serde(default)]
    pub memory: MemoryPolicy,
    #[serde(default)]
    pub limits: FsLimits,
    #[serde(default)]
    pub cache: CachePolicy,
    #[serde(default = "default_true")]
    pub enable_xattrs: bool,
    #[serde(default)]
    pub enable_ads: bool,
    #[serde(default)]
    pub track_events: bool,
    #[serde(default)]
    pub security: SecurityPolicy,
    #[serde(default)]
    pub backstore: BackstoreMode,
    #[serde(default)]
    pub overlay: OverlayConfig,
    #[serde(default)]
    pub interpose: InterposeConfig,
}

fn default_case_sensitivity() -> CaseSensitivity {
    CaseSensitivity::Sensitive
}

/// The case policy a mount should use when it is serving **this host's**
/// applications and the caller has no reason to want something else.
///
/// This is deliberately *not* `default_case_sensitivity()`.  `FsConfig`'s
/// `Default`/serde default stays [`CaseSensitivity::Sensitive`] on every
/// target, because flipping a shared default would silently change the
/// semantics of every `FsConfig::default()` in the tree — including the
/// Linux FUSE hosts, where case sensitivity is not a preference but a fact
/// about ext4/btrfs/xfs.  Instead, the entry points that mount a filesystem
/// *for the local OS's processes* call this and get the platform-correct
/// answer in one place.
///
/// - **Windows → [`CaseSensitivity::InsensitivePreserving`].**
///   `specs/Sandboxing/Local-Sandboxing-on-Windows.md` §5.6 requires
///   the shim and the AgentHarborFS server to canonicalize consistently, and lists
///   *"case-preserving but case-insensitive lookup"* among the Windows path
///   forms that must be handled.  A case-sensitive Windows mount makes
///   `git init` leave both `config` and `CoNfIg` in `.git`, and makes
///   `stat LOWER.TXT` fail for a file created as `lower.txt`.
/// - **Everything else → [`CaseSensitivity::Sensitive`].**  Linux
///   filesystems genuinely are case-sensitive.  macOS is the one arguable
///   case (default APFS is case-insensitive/preserving, and
///   `specs/AgentHarborFS/AgentHarborFS-FsKit-Adapter.md` says to default to
///   case-insensitive-preserving there) — but its real mounts already opt in
///   explicitly at their own entry points (`agentharborfs-ffi`'s `c_api`, and
///   `agentharborfs-fskit-host`), so this function deliberately does not change
///   behaviour for any other macOS consumer.  Widening it is a separate,
///   macOS-verified change.
pub fn default_case_sensitivity_for_host() -> CaseSensitivity {
    if cfg!(windows) {
        CaseSensitivity::InsensitivePreserving
    } else {
        CaseSensitivity::Sensitive
    }
}

fn default_true() -> bool {
    true
}

impl Default for FsConfig {
    fn default() -> Self {
        Self {
            case_sensitivity: CaseSensitivity::Sensitive,
            memory: MemoryPolicy::default(),
            limits: FsLimits::default(),
            cache: CachePolicy::default(),
            enable_xattrs: true,
            enable_ads: false,
            track_events: false,
            security: SecurityPolicy::default(),
            backstore: BackstoreMode::default(),
            overlay: OverlayConfig::default(),
            interpose: InterposeConfig::default(),
        }
    }
}

/// The historical, workspace-independent backstore base: a per-user
/// cache directory on the **user-profile volume**.  Mirrors the platform
/// conventions `ah_domain_types::DaemonPaths::for_current_platform` uses
/// for the AgentHarborFS mount point and daemon socket, without taking a
/// dependency on that crate (the core must stay usable standalone).
///
/// This is now the **fallback**, used whenever the workspace's own volume
/// cannot host a clone-capable backstore — see
/// [`backstore_placement_for_workspace`] for why the workspace's volume
/// is preferred (clone primitives are intra-volume on every platform).
///
/// `AH_AGENTHARBORFS_BACKSTORE_BASE` overrides the whole decision, so
/// tests — and users whose `%LOCALAPPDATA%` / `$HOME` lives on a small
/// volume — can relocate the tree with one variable.
fn user_profile_backstore_base_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        if let Ok(local) = std::env::var("LOCALAPPDATA") {
            if !local.is_empty() {
                return PathBuf::from(local).join("AgentHarbor").join("agentharborfs-backstores");
            }
        }
    }

    #[cfg(target_os = "macos")]
    {
        if let Ok(home) = std::env::var("HOME") {
            if !home.is_empty() {
                return PathBuf::from(home)
                    .join("Library")
                    .join("Caches")
                    .join("agent-harbor")
                    .join("agentharborfs-backstores");
            }
        }
    }

    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        if let Ok(cache) = std::env::var("XDG_CACHE_HOME") {
            if !cache.is_empty() {
                return PathBuf::from(cache).join("agent-harbor").join("agentharborfs-backstores");
            }
        }
        if let Ok(home) = std::env::var("HOME") {
            if !home.is_empty() {
                return PathBuf::from(home)
                    .join(".cache")
                    .join("agent-harbor")
                    .join("agentharborfs-backstores");
            }
        }
    }

    std::env::temp_dir().join("agent-harbor").join("agentharborfs-backstores")
}

/// Why [`backstore_placement_for_workspace`] chose the base directory it
/// chose.  Recorded (and logged) so a silent fallback to a volume that
/// cannot clone is impossible to miss — a silent fallback is exactly how
/// the "reflink can never fire on Windows" defect survived unnoticed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackstorePlacementReason {
    /// `AH_AGENTHARBORFS_BACKSTORE_BASE` was set; the operator's choice
    /// wins unconditionally and is not second-guessed.
    EnvOverride,
    /// The workspace's own volume supports block cloning, so the
    /// backstore was placed there and copy-up can reflink.
    WorkspaceVolumeSupportsCloning,
    /// The workspace's volume does **not** support block cloning (e.g.
    /// an NTFS workspace on Windows), so the per-user cache directory on
    /// the user-profile volume is used instead.  Copy-up will byte-copy.
    WorkspaceVolumeCannotClone,
    /// The workspace's volume supports cloning but the per-volume
    /// directory could not be used: it could not be created (permissions,
    /// read-only volume), it would have landed inside the workspace, or it
    /// exists and cannot be made private to the current user — another
    /// account owns it, or it is a link (`crate::private_dir`).  Falls
    /// back to the per-user cache directory; copy-up will byte-copy.
    WorkspaceVolumeUnusable,
    /// The workspace path has no volume we can reason about (UNC share,
    /// or a platform where per-volume placement is not implemented).
    NoVolumeIdentified,
}

impl BackstorePlacementReason {
    /// Short, stable token for logs and test assertions.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::EnvOverride => "env-override",
            Self::WorkspaceVolumeSupportsCloning => "workspace-volume-supports-cloning",
            Self::WorkspaceVolumeCannotClone => "workspace-volume-cannot-clone",
            Self::WorkspaceVolumeUnusable => "workspace-volume-unusable",
            Self::NoVolumeIdentified => "no-volume-identified",
        }
    }
}

/// Where a workspace's backstore tree was placed, and whether copy-up
/// can take the O(metadata) clone path from there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackstorePlacement {
    /// Base directory holding one subdirectory per workspace.
    pub base: PathBuf,
    /// `true` when `base`'s volume supports block cloning **and** is the
    /// same volume as the workspace, i.e. when
    /// `crate::reflink::try_reflink` can actually succeed for copy-up.
    pub clone_capable: bool,
    pub reason: BackstorePlacementReason,
}

/// Per-process memo of the placement decision, keyed on the workspace
/// root.  The decision involves a `GetVolumeInformationW` call and a
/// `create_dir_all`; both are cheap but neither belongs on a hot path,
/// and re-logging the announcement on every call would be noise.
static PLACEMENT_MEMO: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashMap<PathBuf, BackstorePlacement>>,
> = std::sync::OnceLock::new();

/// Decide where `workspace_root`'s backstore tree should live, preferring
/// a volume on which copy-up can **clone** rather than copy.
///
/// ## Why this is not simply "a per-user cache directory"
///
/// `specs/AgentHarborFS/AgentHarborFS-Core.md` § "Interpose / FD
/// forwarding control-plane" specifies copy-up as a ladder whose first
/// rung is "**reflink/clone** (O(metadata) cost) when supported by the
/// backstore filesystem".  Clone primitives are **intra-volume** on
/// every platform AgentHarborFS targets:
///
/// - Windows `FSCTL_DUPLICATE_EXTENTS_TO_FILE` fails with
///   `ERROR_NOT_SAME_DEVICE` across volumes —
///   <https://learn.microsoft.com/windows/win32/api/winioctl/ni-winioctl-fsctl_duplicate_extents_to_file>
/// - Linux `FICLONE` fails with `EXDEV`
/// - macOS `clonefile(2)` fails with `EXDEV`
///
/// So placing the backstore on a *different* volume from the workspace
/// makes the first rung of the specified ladder **unreachable by
/// construction**, regardless of filesystem support.  That was the
/// shipped behaviour: [`user_profile_backstore_base_dir`] always
/// resolves to the user-profile volume, and on a typical Windows
/// developer box the workspace is on a second (often ReFS **Dev
/// Drive**) volume while `%LOCALAPPDATA%` is on the NTFS system volume.
/// Two independent reasons for reflink to be impossible, and
/// `FsConfig::for_workspace`'s doc comment claimed the opposite.
///
/// ## Placement rules
///
/// 1. `AH_AGENTHARBORFS_BACKSTORE_BASE` always wins (operators need an
///    escape hatch for small/full volumes). `clone_capable` still
///    reports the truth for that location so the choice is observable.
/// 2. Otherwise, if the **workspace's volume** supports block cloning,
///    use `<volume-root>/AgentHarbor/agentharborfs-backstores`, private
///    to the current user: created with a protected owner-only DACL, or,
///    if it exists, tightened when this user or Administrators own it and
///    refused otherwise ([`crate::private_dir::ensure_private_dir_all`]).
///    A volume root's ACL hands `Authenticated Users: Modify` to what is
///    created below it, which would let any local account plant or
///    replace the backstores and leases kept here.
/// 3. Otherwise (or if that directory cannot be created or made private)
///    fall back to the per-user cache directory, and say so.
///
/// The per-volume directory sits at the volume root rather than beside
/// the workspace so it satisfies the invariant documented on
/// [`default_backstore_root`]: **the backstore must never live inside
/// the workspace it overlays.** Rule 3 also catches the pathological
/// case where it would (a workspace at `D:\` or `D:\AgentHarbor`).
pub fn backstore_placement_for_workspace(workspace_root: &Path) -> BackstorePlacement {
    let memo =
        PLACEMENT_MEMO.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()));
    let key = workspace_root.to_path_buf();
    if let Some(hit) = memo.lock().ok().and_then(|m| m.get(&key).cloned()) {
        return hit;
    }

    let placement = compute_backstore_placement(workspace_root);

    // Announce once per workspace.  A backstore that silently cannot
    // clone is a 100x copy-up regression that looks like nothing at all,
    // so this is deliberately `info!`, not `debug!`.
    tracing::info!(
        target: "agentharborfs::backstore",
        workspace = %workspace_root.display(),
        base = %placement.base.display(),
        clone_capable = placement.clone_capable,
        reason = placement.reason.as_str(),
        "AgentHarborFS backstore placement selected"
    );

    if let Ok(mut m) = memo.lock() {
        m.insert(key, placement.clone());
    }
    placement
}

fn compute_backstore_placement(workspace_root: &Path) -> BackstorePlacement {
    if let Ok(base) = std::env::var("AH_AGENTHARBORFS_BACKSTORE_BASE") {
        if !base.is_empty() {
            let base = PathBuf::from(base);
            // Report the truth about the operator's choice rather than
            // assuming it: an override onto a non-cloning volume is a
            // legitimate decision, but it must not look like a cloning one.
            let clone_capable = same_volume(&base, workspace_root)
                && crate::reflink::volume_supports_block_clone(&base);
            return BackstorePlacement {
                base,
                clone_capable,
                reason: BackstorePlacementReason::EnvOverride,
            };
        }
    }

    let fallback = |reason| BackstorePlacement {
        base: user_profile_backstore_base_dir(),
        clone_capable: false,
        reason,
    };

    // Per-volume placement is implemented for Windows only.  On Linux and
    // macOS the workspace and the per-user cache commonly share one
    // filesystem already (`$HOME` and the checkout both on the root fs),
    // there is no cheap per-filesystem capability query (only a probe,
    // which needs a directory that exists), and moving the backstore off
    // `$XDG_CACHE_HOME` would change teardown/GC assumptions on those
    // platforms for no measured gain.  Revisit with a measurement, not
    // by symmetry.
    if !cfg!(target_os = "windows") {
        return fallback(BackstorePlacementReason::NoVolumeIdentified);
    }

    let Some(volume_root) = crate::reflink::volume_root(workspace_root) else {
        return fallback(BackstorePlacementReason::NoVolumeIdentified);
    };

    if !crate::reflink::volume_supports_block_clone(&volume_root) {
        return fallback(BackstorePlacementReason::WorkspaceVolumeCannotClone);
    }

    match prepare_per_volume_base(
        workspace_root,
        &volume_root,
        crate::private_dir::ensure_private_dir_all,
    ) {
        Ok(base) => BackstorePlacement {
            base,
            clone_capable: true,
            reason: BackstorePlacementReason::WorkspaceVolumeSupportsCloning,
        },
        Err(reason) => fallback(reason),
    }
}

/// The per-volume base on `volume_root`,
/// `<volume>\AgentHarbor\agentharborfs-backstores`, made private to the
/// current user by `ensure_private` (`crate::private_dir::ensure_private_dir_all`
/// in production): first `<volume>\AgentHarbor`, then the base inside it.
/// `Err` carries the placement reason to fall back with.
///
/// Both directories, not just the base: the volume root's ACL lets every
/// authenticated user create entries in it, and an `<volume>\AgentHarbor`
/// that another account created — as a directory or as a junction — or
/// that inherited that ACL is one whose children other accounts can
/// replace, the base among them (#639). Created private when missing,
/// tightened when the user or Administrators own it, refused otherwise.
/// The volume root itself is never changed.
///
/// Each directory is held while the next is checked, so neither can be
/// swapped out between the two checks.
pub(crate) fn prepare_per_volume_base<G>(
    workspace_root: &Path,
    volume_root: &Path,
    ensure_private: impl Fn(&Path) -> std::io::Result<G>,
) -> Result<PathBuf, BackstorePlacementReason> {
    let agent_harbor = volume_root.join("AgentHarbor");
    let candidate = agent_harbor.join("agentharborfs-backstores");

    // Never let the upper layer land inside the lower layer — see
    // `default_backstore_root`'s doc comment for the three contracts that
    // breaks.  Only possible for a workspace at or above
    // `<volume>\AgentHarbor`, but that is exactly the kind of edge a
    // silent placement rule must not get wrong.
    if candidate.starts_with(workspace_root) {
        return Err(BackstorePlacementReason::WorkspaceVolumeUnusable);
    }

    // Created private to the current user — or an existing one checked,
    // and tightened or refused — never with `create_dir_all`: below the
    // volume root it would inherit the root's ACL, which on a default NTFS
    // or ReFS volume lets every authenticated user plant or replace the
    // backstores and leases kept here (#639; `crate::private_dir`).
    let mut held = Vec::with_capacity(2);
    for dir in [&agent_harbor, &candidate] {
        match ensure_private(dir) {
            Ok(guard) => held.push(guard),
            Err(e) => {
                tracing::warn!(
                    target: "agentharborfs::backstore",
                    candidate = %candidate.display(),
                    directory = %dir.display(),
                    error = %e,
                    "Workspace volume supports block cloning but its backstore \
                     directory could not be created or made private to this user; \
                     falling back to the per-user cache directory (copy-up will \
                     byte-copy, not clone)"
                );
                return Err(BackstorePlacementReason::WorkspaceVolumeUnusable);
            }
        }
    }
    Ok(candidate)
}

/// Check the backstore root `config` opens before a core uses it, when that
/// root sits directly in its workspace's backstore base (Windows; #639).
///
/// The base is made private
/// ([`crate::private_dir::ensure_private_dir_all`]), and the root must be a
/// directory nobody but the current user, `SYSTEM` and Administrators can
/// have written to ([`crate::private_dir::ensure_trusted_dir`]): created
/// private when missing, refused — never tightened — otherwise. A root that
/// predates the base being made private (a persistent store the WinFsp
/// host's `--backstore persistent` reopens on every start) inherited the
/// volume root's ACL, so another account may already have replaced its
/// blobs; tightening it now would protect them.
///
/// `None` when nothing was checked: another backstore mode, no workspace
/// (`overlay.lower_root`), a root elsewhere — an explicit root is the
/// operator's choice and used as it is — or a platform other than Windows.
/// Otherwise the checked root, held open; keep it until the store is open.
pub fn ensure_backstore_root_trusted(
    config: &FsConfig,
) -> std::io::Result<Option<crate::private_dir::PrivateDir>> {
    if !cfg!(windows) {
        return Ok(None);
    }
    let Some(root) =
        managed_backstore_root(config, |ws| backstore_placement_for_workspace(ws).base)
    else {
        return Ok(None);
    };
    if let Some(base) = root.parent() {
        crate::private_dir::ensure_private_dir_all(base)?;
    }
    crate::private_dir::ensure_trusted_dir(root).map(Some)
}

/// The HostFs or persistent store root `config` opens, when it sits
/// directly in `base_of(workspace)`, the workspace's backstore base:
/// whichever of the per-volume base, the per-user fallback and
/// `AH_AGENTHARBORFS_BACKSTORE_BASE` placement chose.
pub(crate) fn managed_backstore_root(
    config: &FsConfig,
    base_of: impl FnOnce(&Path) -> PathBuf,
) -> Option<&Path> {
    let (BackstoreMode::HostFs { root, .. } | BackstoreMode::Persistent { root }) =
        &config.backstore
    else {
        return None;
    };
    let workspace = config.overlay.lower_root.as_deref()?;
    let parent = root.parent()?;
    (parent == base_of(workspace)).then_some(root.as_path())
}

/// `true` when both paths resolve to the same volume, so an intra-volume
/// clone primitive could apply.  Conservative: an unidentifiable volume
/// (UNC, non-Windows) answers `false`.
fn same_volume(a: &Path, b: &Path) -> bool {
    match (
        crate::reflink::volume_root(a),
        crate::reflink::volume_root(b),
    ) {
        (Some(x), Some(y)) => x.as_os_str().eq_ignore_ascii_case(y.as_os_str()),
        _ => false,
    }
}

/// The default HostFs backstore root for `workspace_root`.
///
/// **The backstore must never live inside the workspace it overlays.**
/// The backstore *is* the overlay's upper layer, and the workspace is the
/// overlay's lower layer (`OverlayConfig::lower_root`).  Nesting upper
/// inside lower breaks three separate contracts:
///
///  1. `specs/AgentHarborFS/AgentHarborFS.md` § "Kernel-Backstore Proxy (KBP)":
///     *"The backstore path is **never visible** to applications."*  A
///     backstore under `<workspace>/.ah/backstore` is served straight back
///     out through the same overlay at exactly that path.
///  2. Eager materialization walks the lower layer and copies it into the
///     backstore — including the backstore itself, which then nests one
///     level deeper on every branch creation until Windows' `MAX_PATH`
///     rejects it.  `FsCore::apply_materialization` currently has to
///     *detect this configuration and silently degrade to Lazy* to stay
///     alive; with the backstore outside the workspace the configured
///     mode is simply honoured.
///  3. The workspace is the user's own checkout.  Copy-up blobs landing
///     in it are indistinguishable from build output: they show up in
///     `git status --ignored`, they are counted by any `du` of the
///     working tree, and they survive teardown.
///
/// The layout is `<base>/<workspace-dir-name>-<hash>`, where `<hash>` is a
/// short BLAKE3 digest of the absolute workspace path.  The name keeps the
/// directory greppable for humans; the hash keeps two same-named
/// workspaces (`~/a/project` and `~/b/project`) from colliding.
///
/// `<base>` is chosen by [`backstore_placement_for_workspace`], which
/// prefers the workspace's own volume when that volume supports block
/// cloning so the specified reflink rung of copy-up is actually
/// reachable.  Call that function directly when you need to know
/// *whether* cloning is possible, not just where the tree lives.
///
/// **This fixed path is only a nominal default.** A HostFs backstore is
/// process-scoped (see [`crate::session_backstore`]): two processes must
/// never share one, and it must go away with its last user. The WinFsp
/// host therefore does not use this directory; it allocates a leased
/// `<base>/<leaf>-<hash>.host-<token>` session backstore instead, which is
/// removed or swept once the host is gone — except under `--backstore
/// persistent`, whose store lives here and is reopened on every start; a
/// core checks it first ([`ensure_backstore_root_trusted`], #639). The
/// Linux/macOS FUSE hosts still use this path directly (see
/// `specs/AgentHarborFS/AgentHarborFS-Backing-Storage-Lifecycle.md` § 7).
pub fn default_backstore_root(workspace_root: &Path) -> PathBuf {
    backstore_placement_for_workspace(workspace_root)
        .base
        .join(backstore_leaf_for_workspace(workspace_root))
}

/// The per-workspace leaf directory name used under a backstore base.
/// Split out so the session-private interpose backstore
/// (`ah-cli`'s `spawn_windows_interpose_daemon`) can reuse the same
/// naming scheme under the same base.
pub fn backstore_leaf_for_workspace(workspace_root: &Path) -> String {
    let key = workspace_root.to_string_lossy();
    // Windows paths are case-insensitive and mix separators; fold both so
    // `D:\ws` and `d:/ws` share one backstore instead of silently forking
    // the upper layer in two.
    let normalized: String = key
        .chars()
        .map(|c| if c == '/' { '\\' } else { c })
        .flat_map(|c| c.to_lowercase())
        .collect();
    let digest = blake3::hash(normalized.as_bytes());
    let hash = hex::encode(&digest.as_bytes()[..8]);

    let leaf = workspace_root
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "workspace".to_string());
    // Keep the human-readable half filesystem-safe and bounded.
    let leaf: String = leaf
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .take(48)
        .collect();

    format!("{leaf}-{hash}")
}

impl FsConfig {
    /// Build the default user-facing AgentHarborFS configuration for a given workspace.
    ///
    /// This is the constructor that **all real entry points** (the WinFsp host,
    /// the FUSE host(s), and the snapshots daemon) should use — `Default::default()`
    /// remains the historical InMemory + overlay-off configuration so existing
    /// unit tests keep compiling unchanged.
    ///
    /// Spec: `specs/Configuration.md` § "Filesystem Snapshots" /
    /// `[agentharborfs]` section, `specs/AgentHarborFS/AgentHarborFS-Core.md`
    /// § "Materialization Modes" (the reflink-using `Eager` mode), and
    /// the workspace-root definition in `specs/Glossary.md`
    /// § "Workspace".
    ///
    /// What this produces (the new default user experience):
    ///
    /// - **HostFs backstore** at [`default_backstore_root`] — a per-user,
    ///   per-workspace directory OUTSIDE the workspace
    ///   (`prefer_native_snapshots = true`), so upper-layer writes land on a
    ///   real filesystem.  [`backstore_placement_for_workspace`] puts that
    ///   directory on the **workspace's own volume** when that volume
    ///   supports block cloning, which is what makes the
    ///   reflink/clonefile/block-clone optimization in `crate::reflink`
    ///   reachable at all: every clone primitive is intra-volume, so a
    ///   backstore on a different volume from the workspace can never
    ///   clone no matter what filesystem it sits on.  When the workspace
    ///   volume cannot clone, placement falls back to the per-user cache
    ///   directory and says so in its
    ///   [`BackstorePlacement::reason`] — copy-up then byte-copies.
    /// - **Overlay enabled** with `lower_root = <workspace_root>`, so the
    ///   user's source tree is visible read-through and per-branch
    ///   divergence is materialized into the backstore.
    /// - **Materialization = `Lazy`** — unmodified files are read straight
    ///   from the lower layer and only copied up on first write.  This is
    ///   the default the specs state:
    ///   `specs/AgentHarborFS/Branch-Directory-Architecture.md` documents the
    ///   host CLI as `--materialization <MODE>  lazy|eager (default: lazy)`
    ///   and `specs/AgentHarborFS/AgentHarborFS.md` § "Branch Isolation
    ///   Guarantees" describes read-through from the lower layer as what
    ///   happens "when using the default `Lazy` materialization mode".
    ///   Callers that want ZFS-like point-in-time isolation opt in with
    ///   `MaterializationMode::Eager`.
    ///
    /// Callers that need a different shape (notably `InMemory` backstore for
    /// unit tests, or a no-overlay raw FsCore) should mutate the returned
    /// value or use `FsConfig::default()` and set fields explicitly.
    pub fn for_workspace(workspace_root: impl Into<PathBuf>) -> Self {
        let workspace_root = workspace_root.into();
        let backstore_root = default_backstore_root(&workspace_root);
        Self {
            backstore: BackstoreMode::HostFs {
                root: backstore_root,
                prefer_native_snapshots: true,
            },
            overlay: OverlayConfig {
                enabled: true,
                lower_root: Some(workspace_root),
                copyup_mode: CopyUpMode::Lazy,
                visible_subdir: None,
                materialization: MaterializationMode::Lazy,
                require_reflink: false,
                path_policy: PathPolicyConfig::default(),
            },
            ..Self::default()
        }
    }

    /// The workspace's drive-relative POSIX prefix, derived from
    /// `overlay.lower_root`.  Used by the WinFsp host to lay out the
    /// workspace inside a branch at its drive-shaped path — see
    /// `specs/AgentHarborFS/AgentHarborFS-Per-process-FS-mounts.md` for the
    /// architectural rationale.
    ///
    /// Examples:
    ///
    /// | Platform | lower_root                  | workspace_prefix()                 |
    /// | -------- | --------------------------- | ---------------------------------- |
    /// | Windows  | `D:\ah\dev\agent-harbor`    | `Some("/ah/dev/agent-harbor")`    |
    /// | Windows  | `C:\Users\u\code\proj`      | `Some("/Users/u/code/proj")`      |
    /// | Linux    | `/home/u/proj`              | `Some("/home/u/proj")`            |
    /// | Linux    | `/`                         | `Some("/")`                        |
    ///
    /// Returns `None` when overlay is disabled or `lower_root` is unset.
    pub fn workspace_prefix(&self) -> Option<String> {
        let root = self.overlay.lower_root.as_ref()?;
        Some(workspace_prefix_for_path(root))
    }
}

/// Compute the drive-relative POSIX prefix for a workspace root path.
///
/// On Windows: strips the drive-letter prefix (`D:`) and the backslash
/// root, normalizes separators to `/`, and prepends `/`.  Trailing
/// separator is stripped; the empty prefix becomes `/`.
///
/// On Unix: returns the path as-is (assumed already POSIX-shaped).
pub fn workspace_prefix_for_path(root: &Path) -> String {
    use std::path::Component;
    let mut out = String::new();
    for c in root.components() {
        match c {
            // Drop drive-letter (Prefix) and root-separator components — the
            // drive lives in the device-map binding, not the VFS.
            Component::Prefix(_) | Component::RootDir => {}
            Component::Normal(s) => {
                out.push('/');
                out.push_str(&s.to_string_lossy());
            }
            Component::CurDir | Component::ParentDir => {
                // for_workspace is documented to receive an absolute path;
                // skip the misuse silently rather than panic.
            }
        }
    }
    if out.is_empty() { "/".to_string() } else { out }
}

/// Separator between a branch id and a drive letter in the name of a
/// branch's **view of another drive**: `<mount>\branches\<id>@<L>`.
///
/// A branch's own directory, `<mount>\branches\<id>`, is shaped like the
/// drive its workspace is on (`specs/AgentHarborFS/AgentHarborFS-Per-process-FS-mounts.md`
/// § "Drive-Shaped Branch Layout"): everything off the workspace prefix
/// passes through to **that** drive. A session whose `--mount-rw`,
/// `--overlay` or `--blacklist` roots are on a second drive has that drive
/// redirected too (`specs/Sandboxing/Local-Sandboxing-on-Windows.md` § 5.8),
/// and it needs a target that passes through to the second drive, not to
/// the workspace's — `<id>@<L>` is it. Every path under it is a host path on
/// `<L>:`, classified by the branch's policy like any other passthrough.
///
/// `@` cannot occur in a canonical branch id (16 lower-case hex digits), so
/// the two names never collide.
pub const OTHER_DRIVE_VIEW_SEPARATOR: char = '@';

/// The directory name, under `<mount>\branches\`, of branch
/// `branch_dir_name`'s view of drive `letter` — `"<id>@<L>"`, letter upper
/// case. `None` when `letter` is not an ASCII letter.
///
/// The inverse is [`parse_other_drive_view_name`]; the launcher composes
/// with this and the WinFsp host parses with that, so the two cannot
/// disagree about the spelling.
pub fn other_drive_view_name(branch_dir_name: &str, letter: char) -> Option<String> {
    letter.is_ascii_alphabetic().then(|| {
        format!(
            "{branch_dir_name}{OTHER_DRIVE_VIEW_SEPARATOR}{}",
            letter.to_ascii_uppercase()
        )
    })
}

/// Split a `<mount>\branches\` entry name of the form `"<id>@<L>"` into the
/// branch id's spelling and the upper-case drive letter. `None` for any
/// other name — including a plain branch id, an empty id, and a suffix that
/// is not exactly one ASCII letter.
///
/// The id half is returned unparsed: the caller validates it as a branch id
/// with the same parser it uses for `<mount>\branches\<id>`.
pub fn parse_other_drive_view_name(name: &str) -> Option<(&str, char)> {
    let (id, letter) = name.rsplit_once(OTHER_DRIVE_VIEW_SEPARATOR)?;
    let mut chars = letter.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) if c.is_ascii_alphabetic() && !id.is_empty() => {
            Some((id, c.to_ascii_uppercase()))
        }
        _ => None,
    }
}

#[cfg(test)]
mod other_drive_view_name_tests {
    use super::{other_drive_view_name, parse_other_drive_view_name};

    #[test]
    fn composes_and_parses_back() {
        let name = other_drive_view_name("00000000000000ab", 'c').expect("letter");
        assert_eq!(name, "00000000000000ab@C");
        assert_eq!(
            parse_other_drive_view_name(&name),
            Some(("00000000000000ab", 'C'))
        );
    }

    #[test]
    fn rejects_everything_that_is_not_one_id_and_one_letter() {
        assert_eq!(other_drive_view_name("00000000000000ab", '1'), None);
        assert_eq!(other_drive_view_name("00000000000000ab", ':'), None);
        for name in [
            "00000000000000ab",
            "00000000000000ab@",
            "00000000000000ab@CD",
            "00000000000000ab@1",
            "00000000000000ab@:",
            "@C",
            "",
        ] {
            assert_eq!(parse_other_drive_view_name(name), None, "{name:?}");
        }
        // Lower case is accepted and normalised: drive letters are
        // case-insensitive on Windows.
        assert_eq!(
            parse_other_drive_view_name("00000000000000ab@d"),
            Some(("00000000000000ab", 'D'))
        );
    }
}

#[cfg(test)]
mod workspace_prefix_tests {
    use super::workspace_prefix_for_path;
    use std::path::Path;

    // `std::path::Path` only recognises drive prefixes (`D:`), verbatim
    // prefixes (`\\?\`), and `\` separators when compiled for Windows. On
    // other targets these strings parse as a single opaque component, so the
    // Windows-syntax assertions below are only meaningful — and only correct —
    // on Windows. The posix_* tests cover Unix targets.
    #[cfg(windows)]
    #[test]
    fn windows_drive_letter_path() {
        let p = Path::new(r"D:\ah\dev\agent-harbor");
        assert_eq!(workspace_prefix_for_path(p), "/ah/dev/agent-harbor");
    }

    #[cfg(windows)]
    #[test]
    fn windows_root_only() {
        let p = Path::new(r"D:\");
        assert_eq!(workspace_prefix_for_path(p), "/");
    }

    #[cfg(windows)]
    #[test]
    fn windows_with_verbatim_prefix() {
        let p = Path::new(r"\\?\C:\Users\u\code");
        let s = workspace_prefix_for_path(p);
        // The verbatim prefix encodes the drive; both prefix and rootdir
        // are dropped, leaving the in-tree components.
        assert_eq!(s, "/Users/u/code");
    }

    #[test]
    fn posix_absolute_path() {
        let p = Path::new("/home/u/proj");
        assert_eq!(workspace_prefix_for_path(p), "/home/u/proj");
    }

    #[test]
    fn posix_root_returns_root() {
        let p = Path::new("/");
        assert_eq!(workspace_prefix_for_path(p), "/");
    }
}

/// Security/permissions/ownership policy
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct SecurityPolicy {
    /// If true, enforce POSIX permission checks (future)
    pub enforce_posix_permissions: bool,
    /// Default uid assigned to newly created nodes
    pub default_uid: u32,
    /// Default gid assigned to newly created nodes
    pub default_gid: u32,
    /// Enable Windows ACL compatibility bridge (future)
    pub enable_windows_acl_compat: bool,
    /// If true, emulate Unix root DAC override (root bypasses discretionary checks)
    pub root_bypass_permissions: bool,
}

/// Backstore configuration
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
pub enum BackstoreMode {
    /// Store upper layer data in memory (default)
    #[default]
    InMemory,
    /// Store upper layer data in a host filesystem directory
    HostFs {
        /// Root directory for upper layer storage
        root: PathBuf,
        /// Whether to prefer native filesystem snapshots
        prefer_native_snapshots: bool,
    },
    /// A persistent store: snapshots and branches survive the process that
    /// serves them, and the next process to open the store gets them back
    /// (`specs/AgentHarborFS/AgentHarborFS-Persistence.md`). One process
    /// owns a store at a time.
    Persistent {
        /// The store directory (`store.lock`, `meta.sqlite`, `blobs/`).
        root: PathBuf,
    },
    /// Create and use a RAM disk with APFS filesystem
    RamDisk {
        /// Size of RAM disk in megabytes
        size_mb: u32,
    },
    /// Bump-pointer allocator on a memory-mapped file or block device.
    /// Enables kernel-assisted I/O via physical extent reporting.
    BumpAllocator {
        /// Path to the backing file or block device.
        device_path: PathBuf,
        /// Block alignment size in bytes (typically 4096).
        block_size: u64,
    },
}

/// Policy for paths outside the workspace
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
pub enum OutsideWorkspacePolicy {
    /// Read-only passthrough to host filesystem (default)
    #[default]
    ReadOnly,
    /// Deny all access (strict sandbox)
    Deny,
}

/// Path policy configuration for overlay filesystem
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PathPolicyConfig {
    /// Directories that get full overlay semantics (workspace directories).
    /// Paths inside these directories are overlaid with upper layer for writes.
    /// In interpose mode with FD forwarding, eager upperization is performed.
    #[serde(default)]
    pub workspace_roots: Vec<PathBuf>,
    /// Paths that can be written to outside the workspace (package caches, etc.)
    /// Writes go directly to host filesystem, no overlay.
    #[serde(default)]
    pub writable_carveouts: Vec<PathBuf>,
    /// Overlay-backed cache paths (spec §5.2 row 2).
    ///
    /// Reads pass through to the host filesystem (so pre-existing host cache
    /// contents remain visible inside the sandbox), but writes copy-up into
    /// the session upper layer and are discarded at branch teardown — the
    /// host copy is never mutated.  Distinct from `writable_carveouts`, which
    /// mutate the host directly and persist past teardown.
    ///
    /// Classifier priority (see [`classify_path`]): below `blacklisted_paths`
    /// and `workspace_roots`, above `writable_carveouts`.  A path that appears
    /// in both `workspace_roots` and `overlay_paths` classifies as `Workspace`.
    #[serde(default)]
    pub overlay_paths: Vec<PathBuf>,
    /// Paths that are completely blocked (sensitive directories)
    #[serde(default)]
    pub blacklisted_paths: Vec<PathBuf>,
    /// Default policy for paths outside workspace: ReadOnly or Deny
    #[serde(default)]
    pub default_outside_policy: OutsideWorkspacePolicy,
}

impl Default for PathPolicyConfig {
    fn default() -> Self {
        Self {
            workspace_roots: vec![],
            writable_carveouts: vec![],
            overlay_paths: vec![],
            blacklisted_paths: vec![],
            default_outside_policy: OutsideWorkspacePolicy::ReadOnly,
        }
    }
}

/// Overlay configuration
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OverlayConfig {
    /// Enable overlay mode (default: false)
    pub enabled: bool,
    /// Root path of the lower filesystem (required when enabled)
    pub lower_root: Option<PathBuf>,
    /// Copy-up policy for metadata-only changes
    pub copyup_mode: CopyUpMode,
    /// Optional subdirectory within the lower filesystem exposed to clients (defaults to root)
    pub visible_subdir: Option<PathBuf>,
    /// Materialization mode for branch creation (default: Lazy)
    ///
    /// Controls whether the entire lower layer is materialized at branch creation time.
    /// See `MaterializationMode` for detailed semantics.
    #[serde(default)]
    pub materialization: MaterializationMode,
    /// Require filesystem reflink support for `Eager` materialization.
    /// (default: false)
    ///
    /// When true and `materialization == Eager`, branch creation fails
    /// with an actionable error if the backstore filesystem doesn't
    /// support reflink/clonefile/block-clone.  When false, the per-file
    /// path silently falls back to byte-copy.
    ///
    /// Renamed from `require_clone_support` — the `CloneEager`
    /// materialization variant was merged into `Eager` (see
    /// `MaterializationMode`).
    #[serde(default, alias = "require_clone_support")]
    pub require_reflink: bool,
    /// Path access policy (writable carve-outs, blacklist, default policy for outside-workspace paths)
    #[serde(default)]
    pub path_policy: PathPolicyConfig,
}

impl Default for OverlayConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            lower_root: None,
            copyup_mode: CopyUpMode::Lazy,
            visible_subdir: None,
            materialization: MaterializationMode::default(),
            require_reflink: false,
            path_policy: PathPolicyConfig::default(),
        }
    }
}

/// Copy-up mode for overlay operations
///
/// This controls *per-file* copy-up timing during operations - when a file
/// in the lower layer should be copied to the upper layer.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
pub enum CopyUpMode {
    /// Copy up on first data write only
    #[default]
    Lazy,
    /// Copy up immediately on any metadata change
    Eager,
}

/// Materialization mode for branch creation
///
/// This controls whether the *entire lower layer* is materialized at branch
/// creation time. This is distinct from `CopyUpMode` which controls per-file
/// copy-up timing during operations.
///
/// See [AgentHarborFS.md §Overlay Materialization Modes](specs/AgentHarborFS/AgentHarborFS.md)
/// for detailed semantics and use case guidance.
///
/// **Two modes only.**  An earlier draft of the spec had a third
/// variant `CloneEager` for "reflink-based eager".  It was folded into
/// `Eager`: when the backstore filesystem supports reflink/clonefile/
/// block-clone, `Eager` uses it automatically (cheap, metadata-only);
/// otherwise it falls back to byte-copy.  `require_reflink` lets the
/// caller force a hard failure instead of the silent byte-copy
/// fallback.  See `crate::reflink` for the per-platform syscalls and
/// the cached capability probe.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
pub enum MaterializationMode {
    /// No upfront materialization — files remain in the lower layer
    /// until first write.  O(1) branch creation, minimal storage
    /// overhead.  Lower-layer mutations after branch creation may
    /// become visible to branch processes that haven't yet accessed
    /// the affected files.
    ///
    /// **Best for**: controlled environments (CI runners, containers,
    /// dedicated build machines) where the lower layer is stable and
    /// not subject to concurrent modifications.  This is the right
    /// choice for CI admins.
    #[default]
    Lazy,

    /// Eager materialization — copy every lower-layer file into the
    /// upper layer at branch creation, giving ZFS-like point-in-time
    /// snapshot semantics: the branch sees a frozen view immune to
    /// later lower-layer mutations.
    ///
    /// **Uses reflink/clonefile/block-clone when the backstore
    /// filesystem supports it** (APFS, Btrfs, XFS-with-reflink, ReFS),
    /// so per-file materialization is metadata-only — branch creation
    /// is O(file-count syscalls), not O(bytes).  On a non-reflink
    /// filesystem the per-file path falls back to a byte-copy, which
    /// makes branch creation O(bytes); set `require_reflink=true` to
    /// fail loudly instead of degrading silently.
    ///
    /// **Best for**: end-user workstations where background activity
    /// (file sync, IDE indexing, package managers) may modify the
    /// lower layer during sandbox execution.  This is the user-facing
    /// default selected by `FsConfig::for_workspace`.
    Eager,
}

/// Interpose configuration for FD-forwarding mode
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct InterposeConfig {
    /// Enable interpose mode (default: false)
    pub enabled: bool,
    /// Maximum file size for bounded copy (bytes)
    pub max_copy_bytes: u64,
    /// Require reflink support for forwarding (default: false)
    pub require_reflink: bool,
    /// Allow experimental Windows reparse fast-path (default: false)
    pub allow_windows_reparse: bool,
    /// Windows-only: install a per-process device map that redirects the
    /// workspace's drive letter to an unreachable NT target as a
    /// belt-and-suspenders safety net against future hook-coverage
    /// regressions in `agentharborfs-interpose` mode (default: true).
    ///
    /// **Subst is NOT the primary isolation mechanism in interpose mode**
    /// — the shim's hook coverage is.  If subst were the primary
    /// mechanism, we'd be in WinFsp mode (`--fs-snapshots agentharborfs` on
    /// Windows).  This flag controls a defense-in-depth safety net only,
    /// and exists so the test infrastructure can disable it to verify
    /// the shim's hook coverage alone provides isolation
    /// (`e2e_windows_sandbox_interpose_no_safety_net_still_isolates`).
    ///
    /// The CLI's Windows interpose launch path also honours the
    /// `AGENTHARBORFS_INTERPOSE_SAFETY_NET` env var, which overrides this
    /// config field for the lifetime of a single `ah sandbox`
    /// invocation: `0`/`false`/`off` disables the safety net, anything
    /// else (or unset) leaves the config-derived value in effect.
    #[serde(default = "default_true")]
    pub safety_net_subst: bool,
}

impl Default for InterposeConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            max_copy_bytes: DEFAULT_INTERPOSE_MAX_COPY_BYTES,
            require_reflink: false,
            allow_windows_reparse: false,
            safety_net_subst: true,
        }
    }
}

/// `interpose-max-copy-bytes` default: the byte budget for the
/// **bounded copy** rung of the copy-up ladder in
/// `specs/AgentHarborFS/AgentHarborFS-Core.md`
/// § "Interpose / FD forwarding control-plane". Files larger than this
/// are only forwardable via the clone rung; beyond that, forwarding is
/// declined with `FORWARDING_UNAVAILABLE`.
pub const DEFAULT_INTERPOSE_MAX_COPY_BYTES: u64 = 64 * 1024 * 1024;

impl InterposeConfig {
    /// The configuration an interpose-serving daemon should use.
    ///
    /// Exists because four `InterposeConfig` literals had been copied
    /// across `agentharborfs-daemon`'s `FsConfig` constructors; they
    /// agreed by luck, and a fifth would have to be found by grep. It
    /// also gives the two knobs below a single place to be honoured.
    ///
    /// ## Knobs
    ///
    /// - `AGENTHARBORFS_INTERPOSE_MAX_COPY_BYTES` — the bounded-copy
    ///   budget in bytes. Lowering it is how a test reaches the
    ///   `FORWARDING_UNAVAILABLE` rung
    ///   (`AgentHarborFS-Core-Testing.md` T8) without producing a
    ///   multi-gigabyte fixture; raising it trades memory-bandwidth for
    ///   forwarding coverage on a backstore that cannot clone.
    /// - `AGENTHARBORFS_INTERPOSE_REQUIRE_REFLINK` — refuse to pay
    ///   O(bytes) for copy-up at all ("Forwarding Declined (Policy)").
    ///
    /// Both announce themselves on stderr when set, so a run whose
    /// behaviour was altered by the environment says so rather than
    /// looking like a code change.
    pub fn for_interpose_session() -> Self {
        let mut cfg = Self {
            enabled: true,
            ..Self::default()
        };

        if let Ok(raw) = std::env::var("AGENTHARBORFS_INTERPOSE_MAX_COPY_BYTES") {
            match raw.trim().parse::<u64>() {
                Ok(bytes) => {
                    tracing::info!(
                        target: "agentharborfs::interpose",
                        max_copy_bytes = bytes,
                        default = DEFAULT_INTERPOSE_MAX_COPY_BYTES,
                        "AGENTHARBORFS_INTERPOSE_MAX_COPY_BYTES override in effect"
                    );
                    cfg.max_copy_bytes = bytes;
                }
                Err(e) => {
                    tracing::warn!(
                        target: "agentharborfs::interpose",
                        value = %raw,
                        error = %e,
                        "ignoring unparseable AGENTHARBORFS_INTERPOSE_MAX_COPY_BYTES"
                    );
                }
            }
        }

        if let Ok(raw) = std::env::var("AGENTHARBORFS_INTERPOSE_REQUIRE_REFLINK") {
            let on = !matches!(
                raw.trim().to_ascii_lowercase().as_str(),
                "" | "0" | "false" | "off" | "no" | "disabled"
            );
            if on {
                tracing::info!(
                    target: "agentharborfs::interpose",
                    "AGENTHARBORFS_INTERPOSE_REQUIRE_REFLINK is set — copy-up will \
                     decline rather than byte-copy"
                );
            }
            cfg.require_reflink = on;
        }

        cfg
    }
}

/// Top-level AgentHarborFS configuration, matching the `[agentharborfs]` TOML section.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentHarborFsConfig {
    pub backing_storage: BackingStorageConfig,
    pub resource_pool: ResourcePoolConfig,
    pub archival: ArchivalConfig,
}

/// Per-branch backing storage defaults.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct BackingStorageConfig {
    /// Maximum memory for in-memory upper layer before spilling to disk (bytes).
    /// When set to 0, writes go directly to disk-backed storage.
    pub memory_budget_bytes: u64,
    /// Whether to use kernel-assisted I/O (FSKit blockmapFile, FUSE passthrough).
    pub kernel_assisted_io: bool,
    /// Maximum size of the sparse file-backed block device (e.g. "10G").
    pub sparse_device_size: String,
}

impl Default for BackingStorageConfig {
    fn default() -> Self {
        Self {
            memory_budget_bytes: 268_435_456, // 256 MB
            kernel_assisted_io: true,
            sparse_device_size: "10G".to_string(),
        }
    }
}

/// Resource pool configuration for pre-provisioned resources.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ResourcePoolConfig {
    /// Target number of ready resources in the pool.
    pub pool_size: u32,
    /// Whether to populate the pool at system boot (via launchd).
    pub pool_populate_on_boot: bool,
    /// Whether to populate the pool when ah binary/TUI/REST server launches.
    pub pool_populate_on_launch: bool,
}

impl Default for ResourcePoolConfig {
    fn default() -> Self {
        Self {
            pool_size: 4,
            pool_populate_on_boot: false,
            pool_populate_on_launch: true,
        }
    }
}

/// Branch data archival configuration.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ArchivalConfig {
    pub pruning_policy: PruningPolicy,
    pub compression: CompressionAlgorithm,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum PruningPolicy {
    Aggressive,
    #[default]
    Conservative,
    Disabled,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum CompressionAlgorithm {
    #[default]
    Zstd,
    Gzip,
    None,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_agentharborfs_config_toml_roundtrip() {
        let config = AgentHarborFsConfig::default();
        let toml_str = toml::to_string_pretty(&config).unwrap();
        let parsed: AgentHarborFsConfig = toml::from_str(&toml_str).unwrap();

        // Verify backing storage defaults
        assert_eq!(parsed.backing_storage.memory_budget_bytes, 268_435_456);
        assert!(parsed.backing_storage.kernel_assisted_io);
        assert_eq!(parsed.backing_storage.sparse_device_size, "10G");

        // Verify resource pool defaults
        assert_eq!(parsed.resource_pool.pool_size, 4);
        assert!(!parsed.resource_pool.pool_populate_on_boot);
        assert!(parsed.resource_pool.pool_populate_on_launch);

        // Verify archival defaults
        assert_eq!(parsed.archival.pruning_policy, PruningPolicy::Conservative);
        assert_eq!(parsed.archival.compression, CompressionAlgorithm::Zstd);
    }

    #[test]
    fn test_agentharborfs_config_deserialize_partial_toml() {
        let toml_str = r#"
            [backing_storage]
            memory_budget_bytes = 0
        "#;
        let parsed: AgentHarborFsConfig = toml::from_str(toml_str).unwrap();

        // Overridden field
        assert_eq!(parsed.backing_storage.memory_budget_bytes, 0);
        // Remaining fields use defaults
        assert!(parsed.backing_storage.kernel_assisted_io);
        assert_eq!(parsed.resource_pool.pool_size, 4);
        assert_eq!(parsed.archival.compression, CompressionAlgorithm::Zstd);
    }

    // ── Default backstore placement ────────────────────────────────
    //
    // `specs/AgentHarborFS/AgentHarborFS.md` § "Kernel-Backstore Proxy (KBP)"
    // states the backstore path is *never visible* to applications.  The
    // backstore is the overlay's UPPER layer and the workspace is its
    // LOWER layer, so a backstore nested inside the workspace is served
    // straight back out through the same overlay — and, on a real
    // checkout, shows up in `git status --ignored` and in every `du` of
    // the working tree.
    //
    // Concrete regression: `for_workspace` used to return
    // `<workspace>/.ah/backstore`.  With the WinFsp host pinned to the
    // sandboxed repo (commit 44f984518) ~20k copy-up blobs landed in the
    // benchmark's measured checkout, tripping `check_workspace_clean` in
    // `bench/ah_bench.py` and inflating the reported `wt_bytes` disk
    // figures with the sandbox's own upper layer.

    fn sample_workspace(rel: &str) -> PathBuf {
        if cfg!(windows) {
            PathBuf::from(format!("D:\\{}", rel.replace('/', "\\")))
        } else {
            PathBuf::from(format!("/{rel}"))
        }
    }

    #[test]
    fn default_backstore_root_is_outside_the_workspace() {
        let ws = sample_workspace("ah/dev/.repo/projects/bench-repos/nim-bootstrap");
        let root = default_backstore_root(&ws);
        assert!(
            !root.starts_with(&ws),
            "default backstore {} is INSIDE the workspace {} — the overlay's \
             upper layer would be visible through its own lower layer \
             (AgentHarborFS.md: the backstore path is never visible to \
             applications) and its blobs would dirty the user's checkout",
            root.display(),
            ws.display(),
        );
    }

    #[test]
    fn for_workspace_backstore_is_outside_lower_root() {
        let ws = sample_workspace("ws/proj");
        let cfg = FsConfig::for_workspace(&ws);
        let BackstoreMode::HostFs { ref root, .. } = cfg.backstore else {
            panic!("for_workspace must default to a HostFs backstore");
        };
        let lower = cfg.overlay.lower_root.clone().expect("overlay lower_root");
        assert_eq!(lower, ws);
        assert!(
            !root.starts_with(&lower),
            "FsConfig::for_workspace put the backstore ({}) inside lower_root \
             ({}). `FsCore::apply_materialization` then has to detect the \
             self-nesting and silently degrade Eager to Lazy to avoid copying \
             the backstore into itself once per branch creation.",
            root.display(),
            lower.display(),
        );
    }

    #[test]
    fn default_backstore_root_is_deterministic_and_workspace_specific() {
        let a = sample_workspace("x/project");
        let b = sample_workspace("y/project");
        assert_eq!(default_backstore_root(&a), default_backstore_root(&a));
        assert_ne!(
            default_backstore_root(&a),
            default_backstore_root(&b),
            "two same-named workspaces in different parents must not share \
             one upper layer — that would cross-contaminate their branches",
        );
    }

    /// The shared default must NOT be flipped per-platform: it is what
    /// every `FsConfig::default()` in the tree inherits, including the Linux
    /// FUSE hosts.  Windows-facing mounts opt in through
    /// `default_case_sensitivity_for_host()` at their own entry points.
    #[test]
    fn fsconfig_default_case_sensitivity_is_sensitive_on_every_platform() {
        assert!(matches!(
            FsConfig::default().case_sensitivity,
            CaseSensitivity::Sensitive
        ));
        assert!(matches!(
            default_case_sensitivity(),
            CaseSensitivity::Sensitive
        ));
        // The serde default must agree with the `Default` impl, or a partial
        // JSON config silently means something different from an in-code one.
        let parsed: FsConfig = serde_json::from_str("{}").expect("empty config parses");
        assert!(matches!(
            parsed.case_sensitivity,
            CaseSensitivity::Sensitive
        ));
    }

    /// Windows mounts must be case-preserving but case-insensitive
    /// (`specs/Sandboxing/Local-Sandboxing-on-Windows.md` §5.6);
    /// Linux filesystems genuinely are case-sensitive.
    #[test]
    fn host_case_sensitivity_is_insensitive_only_on_windows() {
        let actual = default_case_sensitivity_for_host();
        if cfg!(windows) {
            assert!(
                matches!(actual, CaseSensitivity::InsensitivePreserving),
                "a Windows AgentHarborFS mount that is case-sensitive leaves both                  `config` and `CoNfIg` in a freshly `git init`-ed `.git`"
            );
        } else {
            assert!(matches!(actual, CaseSensitivity::Sensitive));
        }
    }

    /// `specs/AgentHarborFS/Branch-Directory-Architecture.md` documents
    /// the host CLI as `--materialization <MODE>  lazy|eager (default:
    /// lazy)`, and `specs/AgentHarborFS/AgentHarborFS.md` § "Branch Isolation
    /// Guarantees" describes lower-layer read-through as what happens
    /// "when using the default `Lazy` materialization mode".
    #[test]
    fn for_workspace_defaults_to_lazy_materialization() {
        let ws = sample_workspace("ws/proj");
        let cfg = FsConfig::for_workspace(&ws);
        assert!(
            matches!(cfg.overlay.materialization, MaterializationMode::Lazy),
            "spec default is lazy; eager byte-copies the whole lower tree on \
             every branch creation when the backstore filesystem cannot \
             reflink (plain NTFS / ext4)",
        );
    }
}
