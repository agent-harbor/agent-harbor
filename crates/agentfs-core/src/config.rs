// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Configuration types for AgentFS Core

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
            max_open_handles: 10000,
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
    /// `AGENTFS_FUSE_PASSTHROUGH=0` to force-disable as a kill switch.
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
    // `AgentFsFuse::passthrough_inode_backings`).  Verified with the
    // standalone reproducer (`scripts/ah-fuse-passthrough-repro.sh`)
    // and the integration test
    // (`crates/agentfs-fuse-host/tests/daemon_passthrough_tests.rs`):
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
/// (e.g. from `agentfs-winfsp-host --config`) only need to specify the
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

impl FsConfig {
    /// Build the default user-facing AgentFS configuration for a given workspace.
    ///
    /// This is the constructor that **all real entry points** (the WinFsp host,
    /// the FUSE host(s), and the snapshots daemon) should use — `Default::default()`
    /// remains the historical InMemory + overlay-off configuration so existing
    /// unit tests keep compiling unchanged.
    ///
    /// Spec: `specs/Public/Configuration.md` § "Filesystem Snapshots" /
    /// `[agentfs]` section, `specs/Public/AgentFS/AgentFS-Core.md`
    /// § "Materialization Modes" (the reflink-using `Eager` mode), and
    /// the workspace-root definition in `specs/Public/Glossary.md`
    /// § "Workspace".
    ///
    /// What this produces (the new default user experience):
    ///
    /// - **HostFs backstore** at `<workspace_root>/.ah/backstore`
    ///   (`prefer_native_snapshots = true`), so upper-layer writes land on a
    ///   real filesystem and the reflink/clonefile/block-clone optimization
    ///   in `crate::reflink` can actually fire.
    /// - **Overlay enabled** with `lower_root = <workspace_root>`, so the
    ///   user's source tree is visible read-through and per-branch
    ///   divergence is materialized into the backstore.
    /// - **Materialization = `Eager`**.  Branch creation reflinks the
    ///   lower-layer tree into the upper layer (APFS clonefile,
    ///   Btrfs/XFS reflink, ReFS block clone) — per-file metadata-only
    ///   work, no byte copies on a reflink-capable backstore.  This
    ///   gives ZFS-like point-in-time isolation, which is the right
    ///   choice for end-user workstations where background activity
    ///   (file sync, IDE indexing, package managers) may mutate the
    ///   lower layer mid-session.  `require_reflink = false`: on a
    ///   non-reflink filesystem we transparently degrade to byte-copy.
    ///   CI admins running in controlled environments should override
    ///   to `Lazy` to skip materialization entirely — see
    ///   `MaterializationMode::Lazy`.
    ///
    /// Callers that need a different shape (notably `InMemory` backstore for
    /// unit tests, or a no-overlay raw FsCore) should mutate the returned
    /// value or use `FsConfig::default()` and set fields explicitly.
    pub fn for_workspace(workspace_root: impl Into<PathBuf>) -> Self {
        let workspace_root = workspace_root.into();
        let backstore_root = workspace_root.join(".ah").join("backstore");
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
                materialization: MaterializationMode::Eager,
                require_reflink: false,
                path_policy: PathPolicyConfig::default(),
            },
            ..Self::default()
        }
    }

    /// The workspace's drive-relative POSIX prefix, derived from
    /// `overlay.lower_root`.  Used by the WinFsp host to lay out the
    /// workspace inside a branch at its drive-shaped path — see
    /// `specs/Public/AgentFS/AgentFS-Per-process-FS-mounts.md` for the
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
/// See [AgentFS.md §Overlay Materialization Modes](specs/Public/AgentFS/AgentFS.md)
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
    /// regressions in `agentfs-interpose` mode (default: true).
    ///
    /// **Subst is NOT the primary isolation mechanism in interpose mode**
    /// — the shim's hook coverage is.  If subst were the primary
    /// mechanism, we'd be in WinFsp mode (`--fs-snapshots agentfs` on
    /// Windows).  This flag controls a defense-in-depth safety net only,
    /// and exists so the test infrastructure can disable it to verify
    /// the shim's hook coverage alone provides isolation
    /// (`e2e_windows_sandbox_interpose_no_safety_net_still_isolates`).
    ///
    /// The CLI's Windows interpose launch path also honours the
    /// `AGENTFS_INTERPOSE_SAFETY_NET` env var, which overrides this
    /// config field for the lifetime of a single `ah agent sandbox`
    /// invocation: `0`/`false`/`off` disables the safety net, anything
    /// else (or unset) leaves the config-derived value in effect.
    #[serde(default = "default_true")]
    pub safety_net_subst: bool,
}

impl Default for InterposeConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            max_copy_bytes: 64 * 1024 * 1024, // 64MB
            require_reflink: false,
            allow_windows_reparse: false,
            safety_net_subst: true,
        }
    }
}

/// Top-level AgentFS configuration, matching the `[agentfs]` TOML section.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentFsConfig {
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
    fn test_agentfs_config_toml_roundtrip() {
        let config = AgentFsConfig::default();
        let toml_str = toml::to_string_pretty(&config).unwrap();
        let parsed: AgentFsConfig = toml::from_str(&toml_str).unwrap();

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
    fn test_agentfs_config_deserialize_partial_toml() {
        let toml_str = r#"
            [backing_storage]
            memory_budget_bytes = 0
        "#;
        let parsed: AgentFsConfig = toml::from_str(toml_str).unwrap();

        // Overridden field
        assert_eq!(parsed.backing_storage.memory_budget_bytes, 0);
        // Remaining fields use defaults
        assert!(parsed.backing_storage.kernel_assisted_io);
        assert_eq!(parsed.resource_pool.pool_size, 4);
        assert_eq!(parsed.archival.compression, CompressionAlgorithm::Zstd);
    }
}
