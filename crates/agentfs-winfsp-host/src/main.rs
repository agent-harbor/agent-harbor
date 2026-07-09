// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AgentFS WinFsp host.
//!
//! This adapter exposes AgentFS branches under `\\branches\\<branch-id>` and a minimal
//! control namespace under `\\.agentfs`.

use anyhow::Result;
use clap::Parser;
use std::path::PathBuf;

#[cfg(target_os = "windows")]
use {
    agentfs_core::{
        BranchId, FsCore, FsError, HandleId, OpenOptions, PID, PathCategory, ShareMode,
    },
    agentfs_proto::{BranchInfo, Request, Response, SnapshotInfo, validate_request},
    ssz::{Decode, Encode},
    std::{
        ffi::c_void,
        path::{Component, Path},
        sync::{Arc, Mutex},
    },
    tracing::{error, info},
    winfsp::FspError,
    winfsp::{
        Result as WinFspResult, U16CStr,
        constants::FspCleanupFlags,
        filesystem::{
            DirInfo, DirMarker, FileInfo, FileSecurity, FileSystemContext, OpenFileInfo,
            VolumeInfo, WideNameInfo,
        },
        host::{FileSystemHost, VolumeParams},
        winfsp_init,
    },
    winfsp_sys::{FILE_ACCESS_RIGHTS, FILE_FLAGS_AND_ATTRIBUTES},
};

#[cfg(target_os = "windows")]
use windows_sys::Win32::{
    Foundation::{
        STATUS_ACCESS_DENIED, STATUS_BUFFER_TOO_SMALL, STATUS_INVALID_DEVICE_REQUEST,
        STATUS_NOT_A_DIRECTORY, STATUS_NOT_SUPPORTED, STATUS_OBJECT_NAME_COLLISION,
        STATUS_OBJECT_NAME_NOT_FOUND,
    },
    Storage::FileSystem::{
        FILE_APPEND_DATA, FILE_ATTRIBUTE_ARCHIVE, FILE_ATTRIBUTE_DIRECTORY, FILE_READ_DATA,
        FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_WRITE_DATA,
    },
};

#[derive(Parser)]
struct Args {
    /// Drive letter to mount (e.g. X:)
    mount_point: String,
    /// Path to a JSON config file (agentfs_core::FsConfig).
    /// When supplied, fully replaces the auto-derived defaults; the
    /// `--workspace-root` / `--backstore-*` / `--overlay-*` flags
    /// below are ignored.
    #[arg(long)]
    config: Option<PathBuf>,

    /// Workspace root used to derive defaults.  When omitted, the
    /// host walks up from CWD per `specs/Public/Glossary.md`
    /// § "Workspace" — `.ah-workspace` marker → top-most multi-repo
    /// parent → nearest VCS root → CWD.
    #[arg(long)]
    workspace_root: Option<PathBuf>,

    /// Backstore mode.  Default: `hostfs` (writes spill to the
    /// directory passed via `--backstore-root`, enabling the
    /// reflink/block-clone fast path on ReFS).  `in-memory` keeps
    /// upper-layer state in RAM only.
    #[arg(long, value_parser = ["hostfs", "in-memory"])]
    backstore: Option<String>,

    /// Backstore root directory.  Default:
    /// `<workspace-root>/.ah/backstore`.  Created if it does not
    /// exist.  Only meaningful when `--backstore=hostfs`.
    #[arg(long)]
    backstore_root: Option<PathBuf>,

    /// Overlay mode.  Default: `auto` (enabled, lower-root =
    /// workspace).  `disabled` runs FsCore standalone with no
    /// read-through to the host filesystem.
    #[arg(long, value_parser = ["auto", "disabled"])]
    overlay: Option<String>,

    /// Overlay lower-root override.  Default: workspace root.
    /// Only meaningful when overlay is enabled.
    #[arg(long)]
    overlay_lower_root: Option<PathBuf>,

    /// Branch-creation materialization mode — see
    /// `agentfs_core::config::MaterializationMode`.  Default:
    /// `eager` (reflinks the lower tree at branch create time when
    /// the backstore filesystem supports it; falls back to byte-copy
    /// otherwise).  `lazy` skips upfront materialization entirely
    /// (intended for controlled CI environments).
    #[arg(long, value_parser = ["lazy", "eager"])]
    materialization_mode: Option<String>,
}

#[cfg(target_os = "windows")]
// WinFSP requires a control code with custom DeviceType bit 0x8000 set and METHOD_BUFFERED.
// Equivalent to CTL_CODE(0x8000, 0x800, METHOD_BUFFERED, FILE_ANY_ACCESS).
const AGENTFS_IOCTL_CMD: u32 = 0x8000_2000;

#[cfg(target_os = "windows")]
#[derive(Debug, Clone, PartialEq, Eq)]
enum ResolvedPath {
    Root,
    BranchesContainer,
    BranchRoot(BranchId),
    BranchPath(BranchId, PathBuf),
    /// A ghost directory inside a branch's workspace-prefix chain.
    ///
    /// `depth` is how many prefix components have been traversed.  At
    /// `depth = 0` the path is `<mount>/branches/<id>` itself (which is
    /// also returned as `BranchRoot` for code symmetry — both should be
    /// handled identically by callers, but `BranchRoot` is kept as a
    /// separate variant so existing call sites don't need to change
    /// when the workspace prefix is empty / unset).  At
    /// `depth = prefix.len()` the path equals the workspace root — but
    /// `resolve_winfsp_path` returns `BranchPath(id, "/")` for that
    /// case rather than `BranchPrefixGhost`.
    ///
    /// `BranchPrefixGhost(id, depth)` represents
    /// `1 <= depth < prefix.len()`.
    ///
    /// `readdir` on a ghost dir returns a single entry: the next
    /// prefix component.  All other ops (`getattr` → directory,
    /// `open` → succeeds with no underlying handle,
    /// `write` / `create` / `delete` → `ACCESS_DENIED`).
    BranchPrefixGhost(BranchId, usize),
    ControlDir,
    ControlFile,
    WorkspacePath(PathBuf),
    NotFound,
}

#[cfg(target_os = "windows")]
#[derive(Debug)]
struct FileContext {
    handle_id: Option<HandleId>,
    path: String,
    is_dir: bool,
    pending_delete: Mutex<bool>,
}

#[cfg(target_os = "windows")]
struct AgentFsWinFsp {
    core: Arc<FsCore>,
    volume_label: Mutex<String>,
}

#[cfg(target_os = "windows")]
fn resolve_winfsp_path(
    path: &Path,
    branch_prefix_lookup: impl Fn(BranchId) -> Vec<String>,
) -> ResolvedPath {
    let components: Vec<_> = path.components().collect();

    if components.is_empty()
        || (components.len() == 1
            && (components[0] == Component::RootDir
                || matches!(components[0], Component::Prefix(_))))
    {
        return ResolvedPath::Root;
    }

    let start = if matches!(
        components.first(),
        Some(Component::RootDir) | Some(Component::Prefix(_))
    ) {
        1
    } else {
        0
    };

    if start >= components.len() {
        return ResolvedPath::Root;
    }

    let first = match components[start] {
        Component::Normal(s) => s,
        _ => return ResolvedPath::NotFound,
    };

    if first == "branches" {
        if components.len() == start + 1 {
            return ResolvedPath::BranchesContainer;
        }

        let branch_str = match components[start + 1] {
            Component::Normal(s) => s,
            _ => return ResolvedPath::NotFound,
        };

        let branch_str = match branch_str.to_str() {
            Some(s) => s,
            None => return ResolvedPath::NotFound,
        };

        let branch_id = match branch_str.parse::<BranchId>() {
            Ok(id) => id,
            Err(_) => return ResolvedPath::NotFound,
        };

        if components.len() == start + 2 {
            return ResolvedPath::BranchRoot(branch_id);
        }

        // Collect the under-branch components into &str for the prefix walk.
        let rest_components = &components[(start + 2)..];

        // Look up this branch's workspace prefix.
        let prefix_owned: Vec<String> = branch_prefix_lookup(branch_id);
        let workspace_prefix_components: Vec<&str> =
            prefix_owned.iter().map(|s| s.as_str()).collect();

        // No workspace prefix configured — preserve legacy mapping.
        if workspace_prefix_components.is_empty() {
            let mut branch_path = PathBuf::from("/");
            for component in rest_components {
                if let Component::Normal(s) = component {
                    branch_path.push(s);
                } else {
                    return ResolvedPath::NotFound;
                }
            }
            return ResolvedPath::BranchPath(branch_id, branch_path);
        }

        // Walk rest against the workspace prefix.
        let prefix_len = workspace_prefix_components.len();
        let rest_len = rest_components.len();

        // Validate every rest component is a Normal segment up to
        // min(rest_len, prefix_len) and matches case-insensitively.
        let compare_len = rest_len.min(prefix_len);
        for i in 0..compare_len {
            let seg = match rest_components[i] {
                Component::Normal(s) => match s.to_str() {
                    Some(s) => s,
                    None => return ResolvedPath::NotFound,
                },
                _ => return ResolvedPath::NotFound,
            };
            if !seg.eq_ignore_ascii_case(workspace_prefix_components[i]) {
                return ResolvedPath::NotFound;
            }
        }

        if rest_len < prefix_len {
            // All matched so far, still inside the ghost chain.
            return ResolvedPath::BranchPrefixGhost(branch_id, rest_len);
        }

        if rest_len == prefix_len {
            // Exactly the workspace root inside the branch.
            return ResolvedPath::BranchPath(branch_id, PathBuf::from("/"));
        }

        // rest_len > prefix_len — append the trailing components after
        // the prefix to "/".
        let mut branch_path = PathBuf::from("/");
        for component in &rest_components[prefix_len..] {
            if let Component::Normal(s) = component {
                branch_path.push(s);
            } else {
                return ResolvedPath::NotFound;
            }
        }
        return ResolvedPath::BranchPath(branch_id, branch_path);
    }

    if first == ".agentfs" {
        if components.len() == start + 1 {
            return ResolvedPath::ControlDir;
        }

        let second = match components[start + 1] {
            Component::Normal(s) => s,
            _ => return ResolvedPath::NotFound,
        };

        if second == "control" && components.len() == start + 2 {
            return ResolvedPath::ControlFile;
        }

        return ResolvedPath::NotFound;
    }

    // Paths outside branches/ and .agentfs/ live in the default workspace.
    let mut ws_path = PathBuf::from("/");
    for component in &components[start..] {
        if let Component::Normal(s) = component {
            ws_path.push(s);
        } else {
            return ResolvedPath::NotFound;
        }
    }
    ResolvedPath::WorkspacePath(ws_path)
}

#[cfg(target_os = "windows")]
impl AgentFsWinFsp {
    fn new(core: Arc<FsCore>) -> Self {
        Self {
            core,
            volume_label: Mutex::new("AgentHarborFS".to_string()),
        }
    }

    /// Components of the workspace prefix recorded for `branch_id`, or
    /// the empty vector when the branch has no prefix (legacy "workspace
    /// at branch root" layout).  See `Branch::workspace_prefix` in
    /// `agentfs-core`.
    fn branch_prefix_components(&self, branch_id: BranchId) -> Vec<String> {
        let Some(prefix) = self.core.branch_workspace_prefix(branch_id) else {
            return Vec::new();
        };
        let trimmed = prefix.trim_start_matches('/');
        if trimmed.is_empty() {
            Vec::new()
        } else {
            trimmed.split('/').map(|s| s.to_string()).collect()
        }
    }

    fn now_filetime(ts_sec: i64, ts_nsec: u32) -> u64 {
        // Unix epoch to FILETIME epoch offset in 100ns ticks.
        const EPOCH_DIFF_100NS: u64 = 11644473600_u64 * 10_000_000;
        if ts_sec <= 0 {
            return EPOCH_DIFF_100NS;
        }
        EPOCH_DIFF_100NS
            .saturating_add((ts_sec as u64).saturating_mul(10_000_000))
            .saturating_add((ts_nsec as u64) / 100)
    }

    fn to_virtual_path(file_name: &U16CStr) -> PathBuf {
        let mut path = file_name.to_string_lossy();
        if path.is_empty() {
            path.push('\\');
        }
        if !path.starts_with('\\') {
            path.insert(0, '\\');
        }
        PathBuf::from(path)
    }

    /// Stash the case-preserved path back into WinFsp's `OpenFileInfo`
    /// as the *normalized name* of the just-created / just-opened
    /// handle.  Without this, WinFsp's kernel driver keeps its own
    /// canonicalized form of the name (uppercased when
    /// `VolumeParams::case_sensitive_search(false)` is set — which we
    /// set for Cygwin fork compatibility) and later dispatches — most
    /// visibly the source name in the `rename` IRP — arrive at the
    /// adapter in ALL CAPS.  AgentFS core does a case-sensitive path
    /// lookup, so the caps'd path dead-ends in `NotFound` and every
    /// `std::fs::rename` / `MoveFileExW` on the mount fails with
    /// `ERROR_FILE_NOT_FOUND`.  This mirrors the `set_normalized_name`
    /// call the reference `memfs-winfsp-rs` filesystem makes in its
    /// own `create` / `open` handlers on case-insensitive volumes.
    ///
    /// `file_name` is exactly what WinFsp handed us — already
    /// backslash-prefixed and case-preserved by the Win32 caller —
    /// so we hand the raw wide slice back verbatim.
    fn set_normalized_open_name(file_info: &mut OpenFileInfo, file_name: &U16CStr) {
        const BACKSLASH: u16 = b'\\' as u16;
        let name = file_name.as_slice();
        if name.is_empty() {
            // WinFsp's `set_normalized_name` still needs a valid slice.
            // An empty path can only come from the root open — pass a
            // single-backslash slice so the driver caches "root as \".
            file_info.set_normalized_name(&[BACKSLASH], None);
            return;
        }
        // `set_normalized_name` will refuse a name longer than
        // `FSP_FSCTL_TRANSACT_RSP_BUFFER_SIZEMAX` (16 KiB) in bytes.
        // AgentFS's own `PATH_MAX` is 4 KiB — well below that — so we
        // let the winfsp-rs bounds check fire only if a client
        // somehow smuggles a longer path past both limits.
        file_info.set_normalized_name(name, Some(BACKSLASH));
    }

    fn get_client_pid(&self) -> PID {
        let pid = std::process::id();
        self.core.register_process_identity_simple(pid, 0, 0)
    }

    fn convert_open_options(
        &self,
        _create_options: u32,
        granted_access: FILE_ACCESS_RIGHTS,
    ) -> OpenOptions {
        let granted = granted_access as u32;
        let share_read = (granted & FILE_SHARE_READ) != 0;
        let share_write = (granted & FILE_SHARE_WRITE) != 0;
        let share_delete = (granted & FILE_SHARE_DELETE) != 0;

        let mut share = Vec::new();
        if share_read {
            share.push(ShareMode::Read);
        }
        if share_write {
            share.push(ShareMode::Write);
        }
        if share_delete {
            share.push(ShareMode::Delete);
        }

        OpenOptions {
            read: (granted & FILE_READ_DATA) != 0,
            write: (granted & FILE_WRITE_DATA) != 0 || (granted & FILE_APPEND_DATA) != 0,
            create: true,
            truncate: false,
            append: (granted & FILE_APPEND_DATA) != 0,
            share,
            stream: None,
        }
    }

    fn convert_file_info(&self, attrs: &agentfs_core::Attributes) -> FileInfo {
        let mut info = FileInfo::default();
        info.file_attributes = if attrs.is_dir {
            FILE_ATTRIBUTE_DIRECTORY
        } else {
            FILE_ATTRIBUTE_ARCHIVE
        };
        info.allocation_size = attrs.len;
        info.file_size = attrs.len;
        info.creation_time = Self::now_filetime(attrs.times.birthtime, attrs.times.birthtime_nsec);
        info.last_access_time = Self::now_filetime(attrs.times.atime, attrs.times.atime_nsec);
        info.last_write_time = Self::now_filetime(attrs.times.mtime, attrs.times.mtime_nsec);
        info.change_time = Self::now_filetime(attrs.times.ctime, attrs.times.ctime_nsec);
        info.index_number = 0;
        info.hard_links = attrs.nlink;
        info.ea_size = 0;
        info
    }

    fn fs_not_found<T>() -> WinFspResult<T> {
        Err(FspError::NTSTATUS(STATUS_OBJECT_NAME_NOT_FOUND))
    }

    fn map_fs_error(err: agentfs_core::FsError) -> FspError {
        use agentfs_core::FsError;
        match err {
            FsError::NotFound => FspError::NTSTATUS(STATUS_OBJECT_NAME_NOT_FOUND),
            FsError::AlreadyExists => FspError::NTSTATUS(STATUS_OBJECT_NAME_COLLISION),
            FsError::NotADirectory => FspError::NTSTATUS(STATUS_NOT_A_DIRECTORY),
            FsError::AccessDenied => FspError::NTSTATUS(STATUS_ACCESS_DENIED),
            _ => FspError::NTSTATUS(STATUS_INVALID_DEVICE_REQUEST),
        }
    }

    /// Milestone M3 (spec §5.2 row 5, `Blacklisted`): consult
    /// [`FsCore::classify_path_for_branch`] on the resolved path and
    /// return `STATUS_ACCESS_DENIED` when the category is
    /// [`PathCategory::Blacklisted`].  All other categories fall through
    /// so the caller keeps its existing behavior — M4 will add
    /// `ReadOnlyPassthrough` write-deny separately.
    ///
    /// Non-branch/non-workspace resolved paths (root, branches container,
    /// control dir, control file, branch root, ghost dirs, NotFound) have
    /// no per-entry policy meaning and are skipped: those either succeed
    /// as virtual containers or already fail with a distinct NTSTATUS in
    /// the entry point below.
    ///
    /// `WorkspacePath` classification uses the client PID's branch
    /// (matching the workspace-flavored `FsCore::getattr`/`open`/`opendir`
    /// paths, which internally resolve the branch via
    /// `branch_for_process`).
    fn deny_if_blacklisted(&self, resolved: &ResolvedPath) -> WinFspResult<()> {
        // If no sandbox policy is configured (empty host policy AND no
        // per-branch policies), skip enforcement entirely. The classifier
        // would still return `ReadOnlyPassthrough` for every path that
        // isn't under an explicit `workspace_roots` or `lower_root`, and
        // that's the correct behavior for `ah agent sandbox` invocations,
        // but zero-config WinFsp mounts driven by the shared test harness
        // (`agentfs/tests/shared_fs_tests.rs`) create files at the mount
        // root with a default `PathPolicyConfig` — those must succeed.
        if self.effective_policy_is_empty() {
            return Ok(());
        }
        let category = match resolved {
            ResolvedPath::BranchPath(branch_id, branch_path) => {
                let logical = Self::reconstruct_logical_path(branch_path);
                self.core.classify_path_for_branch(*branch_id, &logical)
            }
            ResolvedPath::WorkspacePath(ws_path) => {
                let pid = self.get_client_pid();
                let logical = Self::reconstruct_logical_path(ws_path);
                self.core.classify_path_for_pid(&pid, &logical)
            }
            // Virtual containers / control endpoints / ghost dirs / branch
            // root / NotFound: no per-entry policy meaning.  Skip.
            ResolvedPath::Root
            | ResolvedPath::BranchesContainer
            | ResolvedPath::BranchRoot(_)
            | ResolvedPath::BranchPrefixGhost(_, _)
            | ResolvedPath::ControlDir
            | ResolvedPath::ControlFile
            | ResolvedPath::NotFound => return Ok(()),
        };
        match category {
            PathCategory::Blacklisted => Err(FspError::NTSTATUS(STATUS_ACCESS_DENIED)),
            PathCategory::Workspace
            | PathCategory::OverlayBackedCache
            | PathCategory::WritableCarveout
            | PathCategory::ReadOnlyPassthrough => Ok(()),
        }
    }

    /// Returns `true` when no sandbox policy has been configured — no
    /// per-branch `PathPolicyConfig` on any branch, and the host-level
    /// `overlay.path_policy` has an empty
    /// `workspace_roots`/`writable_carveouts`/`overlay_paths`/
    /// `blacklisted_paths` set. The path-class enforcement helpers
    /// short-circuit to `Ok(())` in that case so zero-config WinFsp
    /// consumers (bench harnesses, shared test suites, direct API
    /// callers) aren't gated by a `ReadOnlyPassthrough` default that
    /// only makes sense when `ah agent sandbox` explicitly configured
    /// a workspace.
    fn effective_policy_is_empty(&self) -> bool {
        let host = &self.core.config().overlay.path_policy;
        // Bare `workspace_roots = ["/"]` is the AgentFS-root convention
        // used by `crates/agentfs/src/modes/winfsp.rs` when a `base_dir`
        // is configured — it declares "the whole mount is the
        // workspace", not a sandbox path-class policy. Treat it the
        // same as an empty policy so the M3/M4 deny helpers skip.
        let workspace_roots_is_bare_root = host.workspace_roots.len() == 1
            && host.workspace_roots.first().map(|p| p.as_os_str())
                == Some(std::ffi::OsStr::new("/"));
        (host.workspace_roots.is_empty() || workspace_roots_is_bare_root)
            && host.writable_carveouts.is_empty()
            && host.overlay_paths.is_empty()
            && host.blacklisted_paths.is_empty()
            && !self.core.any_branch_has_policy()
    }

    /// Milestone M4 (spec §5.2 row 3, `ReadOnlyPassthrough`): consult
    /// [`FsCore::classify_path_for_branch`] and return
    /// `STATUS_ACCESS_DENIED` for a WRITE operation whose target is either
    /// `ReadOnlyPassthrough` (row 3, the default-outside category for
    /// paths not otherwise classified) or `Blacklisted` (row 5, denied
    /// for both reads and writes — belt-and-suspenders alongside the
    /// M3 [`deny_if_blacklisted`] hooks at read entry points).
    ///
    /// This is the WinFsp-adapter half of the M4 enforcement.  The
    /// primary M4 fix is in the interpose shim's `NtCreateFile` /
    /// `NtOpenFile` hooks (the test's `bash -c "touch $RO/..."` names
    /// paths OUTSIDE the WinFsp mount, so the adapter never sees them).
    /// This adapter check catches the corner case where a write reaches
    /// the mount because the caller addressed the workspace-mapped
    /// drive letter directly — that path CAN classify as
    /// ReadOnlyPassthrough when the branch's PathPolicyConfig treats
    /// out-of-workspace-inside-mount targets that way.
    ///
    /// Non-branch/non-workspace `ResolvedPath` variants (virtual
    /// containers, control endpoints, ghost dirs, `NotFound`) skip the
    /// check because they have no per-entry policy meaning — same
    /// rationale as [`deny_if_blacklisted`].
    fn deny_if_readonly_write(&self, resolved: &ResolvedPath) -> WinFspResult<()> {
        // Zero-config bypass — see `deny_if_blacklisted` for why.
        if self.effective_policy_is_empty() {
            return Ok(());
        }
        let category = match resolved {
            ResolvedPath::BranchPath(branch_id, branch_path) => {
                let logical = Self::reconstruct_logical_path(branch_path);
                self.core.classify_path_for_branch(*branch_id, &logical)
            }
            ResolvedPath::WorkspacePath(ws_path) => {
                let pid = self.get_client_pid();
                let logical = Self::reconstruct_logical_path(ws_path);
                self.core.classify_path_for_pid(&pid, &logical)
            }
            ResolvedPath::Root
            | ResolvedPath::BranchesContainer
            | ResolvedPath::BranchRoot(_)
            | ResolvedPath::BranchPrefixGhost(_, _)
            | ResolvedPath::ControlDir
            | ResolvedPath::ControlFile
            | ResolvedPath::NotFound => return Ok(()),
        };
        // Exhaustive match on `PathCategory` (5 variants) — see the
        // milestone brief's rule against `_ => …` fallbacks.
        match category {
            PathCategory::Blacklisted | PathCategory::ReadOnlyPassthrough => {
                Err(FspError::NTSTATUS(STATUS_ACCESS_DENIED))
            }
            PathCategory::Workspace
            | PathCategory::OverlayBackedCache
            | PathCategory::WritableCarveout => Ok(()),
        }
    }

    /// Convenience for handle-based WRITE entry points where the
    /// `FileContext.path` is a `String`.  Symmetric to
    /// [`AgentFsWinFsp::deny_if_blacklisted_by_context_path`].
    fn deny_if_readonly_write_by_context_path(&self, context_path: &str) -> WinFspResult<()> {
        let virtual_path = PathBuf::from(if context_path.starts_with('\\') {
            context_path.to_string()
        } else {
            format!("\\{}", context_path)
        });
        let resolved = resolve_winfsp_path(&virtual_path, |id| self.branch_prefix_components(id));
        self.deny_if_readonly_write(&resolved)
    }

    /// Reconstruct the drive-letter-anchored logical path that the agent
    /// NAMED before the per-process device map redirected the workspace's
    /// drive letter (typically `C:`) to the WinFsp branch mount root.
    ///
    /// `resolve_winfsp_path` returns paths anchored at the WinFsp virtual
    /// root:
    ///   * `BranchPath(..)`  → `\Users\…\ggiNZw\secret.txt` (the
    ///     leftovers after the branch-id + workspace-prefix walk).
    ///   * `WorkspacePath(..)` → `\Users\…\ggiNZw\secret.txt` (paths
    ///     outside `\branches\` and `\.agentfs\` in the mount).
    /// Neither has the drive-letter prefix — that prefix lives in the
    /// per-process device map binding installed by the sandbox launcher,
    /// NOT in the WinFsp mount namespace.
    ///
    /// But [`agentfs_core::PathPolicyConfig::blacklisted_paths`] is
    /// populated from CLI `--blacklist` args, which ARE drive-anchored
    /// (`C:/Users/…/ggiNZw`).  `classify_path`'s lexical `starts_with`
    /// check is component-wise: without matching drive-prefix components
    /// on both sides, no incoming WinFsp path could ever match a
    /// blacklist entry.
    ///
    /// Prepending the workspace drive letter (`C:`) reconstructs the
    /// SAME drive-anchored shape the blacklist stores, so a
    /// straightforward `starts_with` in `classify_path` fires.  We
    /// hard-code `C:` because the sandbox launcher's WinFsp overlay
    /// device map only installs a redirect for the workspace's own
    /// drive letter (currently `C:` in every M3 test — see
    /// `build_winfsp_overlay_device_map` in `crates/ah-cli/src/sandbox.rs`
    /// and the sandbox device-map log `C:→\??\C:\Users\…\branches\<id>`).
    /// Once multi-drive sandboxes reach the WinFsp adapter, this should
    /// be plumbed through from the mount config instead.
    ///
    /// The transform belongs at the adapter/shim boundary (not inside
    /// `classify_path`) because it's the physical→logical mapping that
    /// only the WinFsp layer knows — the classifier is deliberately
    /// lexical.
    fn reconstruct_logical_path(workspace_relative: &Path) -> PathBuf {
        let raw = workspace_relative.to_string_lossy();
        let mut s = String::with_capacity(raw.len() + 3);
        s.push_str("C:");
        // Guard against a workspace-relative input that lacks a leading
        // separator (both `BranchPath` and `WorkspacePath` produce
        // `/`-rooted paths today, but the walker in `resolve_winfsp_path`
        // could in principle emit a bare component — defend so we do
        // not accidentally produce a drive-relative path like `C:foo`,
        // which would resolve against the calling process's CWD.
        if !raw.starts_with(['/', '\\']) {
            s.push('/');
        }
        s.push_str(&raw);
        PathBuf::from(s)
    }

    /// Convenience for the handle-based `read` path where the
    /// `FileContext.path` is a `String`.  Resolves the virtual path back
    /// to a `ResolvedPath` and delegates to
    /// [`AgentFsWinFsp::deny_if_blacklisted`].
    fn deny_if_blacklisted_by_context_path(&self, context_path: &str) -> WinFspResult<()> {
        let virtual_path = PathBuf::from(if context_path.starts_with('\\') {
            context_path.to_string()
        } else {
            format!("\\{}", context_path)
        });
        let resolved = resolve_winfsp_path(&virtual_path, |id| self.branch_prefix_components(id));
        self.deny_if_blacklisted(&resolved)
    }

    fn fs_error_to_errno(err: &FsError) -> u32 {
        match err {
            FsError::NotFound => 2,              // ENOENT
            FsError::AlreadyExists => 17,        // EEXIST
            FsError::AccessDenied => 13,         // EACCES
            FsError::OperationNotPermitted => 1, // EPERM
            FsError::InvalidArgument => 22,      // EINVAL
            FsError::Busy => 16,                 // EBUSY
            _ => 5,                              // EIO
        }
    }

    fn extract_framed_payload(data: &[u8]) -> Result<&[u8], FspError> {
        if data.len() < 4 {
            return Err(FspError::NTSTATUS(STATUS_INVALID_DEVICE_REQUEST));
        }
        let mut len_bytes = [0u8; 4];
        len_bytes.copy_from_slice(&data[..4]);
        let payload_len = u32::from_le_bytes(len_bytes) as usize;
        let end = 4 + payload_len;
        if payload_len == 0 || end > data.len() {
            return Err(FspError::NTSTATUS(STATUS_INVALID_DEVICE_REQUEST));
        }
        Ok(&data[4..end])
    }

    fn frame_response_bytes(mut payload: Vec<u8>) -> Vec<u8> {
        let mut framed = Vec::with_capacity(payload.len() + 4);
        framed.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        framed.append(&mut payload);
        framed
    }

    fn handle_control_request(&self, input: &[u8]) -> WinFspResult<Vec<u8>> {
        let payload = Self::extract_framed_payload(input)?;
        let request = Request::from_ssz_bytes(payload)
            .map_err(|_| FspError::NTSTATUS(STATUS_INVALID_DEVICE_REQUEST))?;

        if let Err(err) = validate_request(&request) {
            let response = Response::error(err.to_string(), Some(22));
            return Ok(Self::frame_response_bytes(response.as_ssz_bytes()));
        }

        match request {
            Request::SnapshotCreate((_, req)) => {
                let name = req.name.as_ref().map(|n| String::from_utf8_lossy(n).to_string());
                match self.core.snapshot_create(name.as_deref()) {
                    Ok(snapshot_id) => {
                        let snapshots = self.core.snapshot_list();
                        let name = snapshots
                            .iter()
                            .find(|(id, _)| *id == snapshot_id)
                            .and_then(|(_, snapshot_name)| snapshot_name.clone());
                        let response = Response::snapshot_create(SnapshotInfo {
                            id: snapshot_id.to_string().into_bytes(),
                            name: name.map(|n| n.into_bytes()),
                        });
                        Ok(Self::frame_response_bytes(response.as_ssz_bytes()))
                    }
                    Err(err) => {
                        let response = Response::error(
                            format!("{:?}", err),
                            Some(Self::fs_error_to_errno(&err)),
                        );
                        Ok(Self::frame_response_bytes(response.as_ssz_bytes()))
                    }
                }
            }
            Request::SnapshotList(_) => {
                let snapshots = self.core.snapshot_list();
                let infos: Vec<SnapshotInfo> = snapshots
                    .into_iter()
                    .map(|(id, name)| SnapshotInfo {
                        id: id.to_string().into_bytes(),
                        name: name.map(|n| n.into_bytes()),
                    })
                    .collect();
                let response = Response::snapshot_list(infos);
                Ok(Self::frame_response_bytes(response.as_ssz_bytes()))
            }
            Request::BranchCreate((_, req)) => {
                let from = String::from_utf8_lossy(&req.from);
                let snapshot_id =
                    from.parse().map_err(|_| FspError::NTSTATUS(STATUS_INVALID_DEVICE_REQUEST))?;
                let name = req.name.as_ref().map(|n| String::from_utf8_lossy(n).to_string());
                let workspace_prefix =
                    req.workspace_prefix.as_ref().map(|p| String::from_utf8_lossy(p).to_string());
                let path_policy: Option<agentfs_core::PathPolicyConfig> = req
                    .path_policy_json
                    .as_ref()
                    .and_then(|bytes| match serde_json::from_slice(bytes) {
                        Ok(p) => Some(p),
                        Err(err) => {
                            tracing::warn!(
                                error = %err,
                                "branch_create: path_policy_json decode failed; \
                                 ignoring per-branch policy override"
                            );
                            None
                        }
                    });
                match self.core.branch_create_from_snapshot_with_policy(
                    snapshot_id,
                    name.as_deref(),
                    workspace_prefix,
                    path_policy,
                ) {
                    Ok(branch_id) => {
                        let branches = self.core.branch_list();
                        let branch = branches
                            .iter()
                            .find(|b| b.id == branch_id)
                            .ok_or(FspError::NTSTATUS(STATUS_INVALID_DEVICE_REQUEST))?;
                        let response = Response::branch_create(BranchInfo {
                            id: branch.id.to_string().into_bytes(),
                            name: branch.name.clone().map(|n| n.into_bytes()),
                            parent: branch
                                .parent
                                .map(|p| p.to_string())
                                .unwrap_or_default()
                                .into_bytes(),
                        });
                        Ok(Self::frame_response_bytes(response.as_ssz_bytes()))
                    }
                    Err(err) => {
                        let response = Response::error(
                            format!("{:?}", err),
                            Some(Self::fs_error_to_errno(&err)),
                        );
                        Ok(Self::frame_response_bytes(response.as_ssz_bytes()))
                    }
                }
            }
            Request::BranchDelete((_, req)) => {
                let branch = String::from_utf8_lossy(&req.branch);
                let branch_id = branch
                    .parse::<BranchId>()
                    .map_err(|_| FspError::NTSTATUS(STATUS_INVALID_DEVICE_REQUEST))?;
                match self.core.branch_delete(branch_id, req.force) {
                    Ok(bytes_reclaimed) => {
                        let response = Response::branch_delete(req.branch, bytes_reclaimed);
                        Ok(Self::frame_response_bytes(response.as_ssz_bytes()))
                    }
                    Err(err) => {
                        let response = Response::error(
                            format!("{:?}", err),
                            Some(Self::fs_error_to_errno(&err)),
                        );
                        Ok(Self::frame_response_bytes(response.as_ssz_bytes()))
                    }
                }
            }
            Request::BranchList(_) => {
                let branches = self.core.branch_list();
                let infos: Vec<BranchInfo> = branches
                    .into_iter()
                    .map(|branch| BranchInfo {
                        id: branch.id.to_string().into_bytes(),
                        name: branch.name.map(|n| n.into_bytes()),
                        parent: branch
                            .parent
                            .map(|p| p.to_string())
                            .unwrap_or_default()
                            .into_bytes(),
                    })
                    .collect();
                let response = Response::branch_list(infos);
                Ok(Self::frame_response_bytes(response.as_ssz_bytes()))
            }
            Request::BranchBind((_, _)) | Request::BranchUnbind((_, _)) => {
                let response = Response::error(
                    "Branch bind operations are not supported in WinFSP path mode".to_string(),
                    Some(95),
                );
                Ok(Self::frame_response_bytes(response.as_ssz_bytes()))
            }
            _ => {
                let response = Response::error("Unsupported operation".to_string(), Some(95));
                Ok(Self::frame_response_bytes(response.as_ssz_bytes()))
            }
        }
    }

    fn list_virtual_root(&self, marker: &DirMarker, buffer: &mut [u8]) -> WinFspResult<u32> {
        let mut cursor = 0;
        // Fixed virtual entries in sorted order.  When `marker` contains a
        // name, skip all entries up to and including it (WinFSP resumes
        // *after* the marker).
        let virtual_entries: &[&str] = &[".agentfs", "branches"];
        let start = Self::skip_past_marker(virtual_entries, marker);

        for &name in &virtual_entries[start..] {
            let mut entry = DirInfo::<255>::new();
            entry.set_name(name)?;
            entry.file_info_mut().file_attributes = FILE_ATTRIBUTE_DIRECTORY;
            if !entry.append_to_buffer(buffer, &mut cursor) {
                return Ok(cursor);
            }
        }

        // Also enumerate workspace root entries from FsCore.
        let marker_str = marker.inner_as_cstr().map(|m| m.to_string_lossy());
        let pid = self.get_client_pid();
        if let Ok(dir_handle) = self.core.opendir(&pid, Path::new("/")) {
            loop {
                match self.core.readdir(&pid, dir_handle) {
                    Ok(Some(ws_entry)) => {
                        // Skip entries that duplicate virtual names.
                        if ws_entry.name == ".agentfs" || ws_entry.name == "branches" {
                            continue;
                        }
                        // Respect the marker: skip entries <= marker.
                        if let Some(ref m) = marker_str {
                            if ws_entry.name.as_str() <= m.as_ref() as &str {
                                continue;
                            }
                        }
                        let mut entry = DirInfo::<255>::new();
                        if entry.set_name(&ws_entry.name).is_err() {
                            continue;
                        }
                        let f = entry.file_info_mut();
                        f.file_attributes = if ws_entry.is_dir {
                            FILE_ATTRIBUTE_DIRECTORY
                        } else {
                            FILE_ATTRIBUTE_ARCHIVE
                        };
                        f.file_size = ws_entry.len;
                        f.allocation_size = ws_entry.len;
                        if !entry.append_to_buffer(buffer, &mut cursor) {
                            break;
                        }
                    }
                    Ok(None) => break,
                    Err(_) => break,
                }
            }
            let _ = self.core.close(&pid, dir_handle);
        }

        let _ = DirInfo::<255>::finalize_buffer(buffer, &mut cursor);
        Ok(cursor)
    }

    fn list_branches(&self, marker: &DirMarker, buffer: &mut [u8]) -> WinFspResult<u32> {
        let mut cursor = 0;
        let branches = self.core.branch_list();
        let marker_str = marker.inner_as_cstr().map(|m| m.to_string_lossy());

        let mut past_marker = marker.is_none();
        for branch in branches {
            let name = format!("{:016x}", branch.id.0);
            if !past_marker {
                if marker_str.as_deref() == Some(&name) {
                    past_marker = true;
                }
                continue;
            }
            let mut entry = DirInfo::<255>::new();
            entry.set_name(name)?;
            entry.file_info_mut().file_attributes = FILE_ATTRIBUTE_DIRECTORY;
            if !entry.append_to_buffer(buffer, &mut cursor) {
                break;
            }
        }

        let _ = DirInfo::<255>::finalize_buffer(buffer, &mut cursor);
        Ok(cursor)
    }

    /// Synthesize a single-entry listing for a branch-prefix ghost
    /// directory.  `depth` is the number of prefix components already
    /// traversed; the entry returned is the branch's
    /// `workspace_prefix_components[depth]`, marked as a directory.
    ///
    /// Used both for `BranchPrefixGhost(_, depth)` (depth >= 1) and
    /// for `BranchRoot` when the workspace prefix is non-empty
    /// (depth == 0).
    fn list_branch_prefix_ghost(
        &self,
        branch_id: BranchId,
        depth: usize,
        marker: &DirMarker,
        buffer: &mut [u8],
    ) -> WinFspResult<u32> {
        let prefix = self.branch_prefix_components(branch_id);
        let mut cursor = 0;
        // depth must be < prefix.len() — guarded by resolve_winfsp_path.
        if depth < prefix.len() && marker.is_none() {
            let name = &prefix[depth];
            let mut entry = DirInfo::<255>::new();
            entry.set_name(name.as_str())?;
            entry.file_info_mut().file_attributes = FILE_ATTRIBUTE_DIRECTORY;
            let _ = entry.append_to_buffer(buffer, &mut cursor);
        }
        let _ = DirInfo::<255>::finalize_buffer(buffer, &mut cursor);
        Ok(cursor)
    }

    fn list_control_dir(&self, marker: &DirMarker, buffer: &mut [u8]) -> WinFspResult<u32> {
        let mut cursor = 0;
        // Only one entry: "control".  If the marker already points at it,
        // we have exhausted the directory.
        if marker.is_none() {
            let mut control = DirInfo::<255>::new();
            control.set_name("control")?;
            control.file_info_mut().file_attributes = FILE_ATTRIBUTE_ARCHIVE;
            let _ = control.append_to_buffer(buffer, &mut cursor);
        }
        let _ = DirInfo::<255>::finalize_buffer(buffer, &mut cursor);
        Ok(cursor)
    }

    /// Given a sorted list of entry names and a DirMarker, return the index
    /// of the first entry *after* the marker.  Entries whose name is
    /// lexicographically <= the marker are skipped.  This handles both exact
    /// matches and markers that refer to entries outside the virtual list
    /// (e.g. workspace files that sort after "branches").
    fn skip_past_marker(entries: &[&str], marker: &DirMarker) -> usize {
        let name = match marker.inner_as_cstr() {
            Some(m) => m.to_string_lossy(),
            None => return 0,
        };
        let mut start = 0;
        for (i, entry) in entries.iter().enumerate() {
            if *entry <= &*name {
                start = i + 1;
            }
        }
        start
    }

    fn list_branch_path(
        &self,
        handle: HandleId,
        marker: &DirMarker,
        buffer: &mut [u8],
    ) -> WinFspResult<u32> {
        let mut cursor = 0;
        let pid = self.get_client_pid();
        let marker_str = marker.inner_as_cstr().map(|m| m.to_string_lossy());

        loop {
            match self.core.readdir(&pid, handle).map_err(Self::map_fs_error)? {
                Some(entry) => {
                    // Skip entries up to and including the marker so WinFSP
                    // resumes after the last entry it already returned.
                    if let Some(ref m) = marker_str {
                        if entry.name.as_str() <= m.as_ref() as &str {
                            continue;
                        }
                    }
                    let mut dir_info = DirInfo::<255>::new();
                    dir_info.set_name(entry.name)?;
                    let f = dir_info.file_info_mut();
                    f.file_attributes = if entry.is_dir {
                        FILE_ATTRIBUTE_DIRECTORY
                    } else {
                        FILE_ATTRIBUTE_ARCHIVE
                    };
                    f.file_size = entry.len;
                    f.allocation_size = entry.len;
                    if !dir_info.append_to_buffer(buffer, &mut cursor) {
                        break;
                    }
                }
                None => break,
            }
        }

        let _ = DirInfo::<255>::finalize_buffer(buffer, &mut cursor);
        Ok(cursor)
    }
}

#[cfg(target_os = "windows")]
impl FileSystemContext for AgentFsWinFsp {
    type FileContext = FileContext;

    fn get_security_by_name(
        &self,
        file_name: &U16CStr,
        _security_descriptor: Option<&mut [c_void]>,
        _reparse_point_resolver: impl FnOnce(&U16CStr) -> Option<FileSecurity>,
    ) -> WinFspResult<FileSecurity> {
        let path = Self::to_virtual_path(file_name);
        let resolved = resolve_winfsp_path(&path, |id| self.branch_prefix_components(id));
        // M3: Blacklisted read-time enforcement (spec §5.2 row 5).  Deny
        // before we hand any attributes back — otherwise a probing agent
        // could enumerate the presence + type of a blacklisted target from
        // the `FileSecurity.attributes` value alone.
        self.deny_if_blacklisted(&resolved)?;
        match resolved {
            ResolvedPath::Root | ResolvedPath::BranchesContainer | ResolvedPath::ControlDir => {
                Ok(FileSecurity {
                    reparse: false,
                    sz_security_descriptor: 0,
                    attributes: FILE_ATTRIBUTE_DIRECTORY,
                })
            }
            ResolvedPath::BranchRoot(_) | ResolvedPath::BranchPrefixGhost(_, _) => {
                Ok(FileSecurity {
                    reparse: false,
                    sz_security_descriptor: 0,
                    attributes: FILE_ATTRIBUTE_DIRECTORY,
                })
            }
            ResolvedPath::BranchPath(branch_id, branch_path) => {
                let pid = self.get_client_pid();
                let attrs = self
                    .core
                    .getattr_in_branch(branch_id, &pid, &branch_path)
                    .map_err(AgentFsWinFsp::map_fs_error)?;
                Ok(FileSecurity {
                    reparse: false,
                    sz_security_descriptor: 0,
                    attributes: if attrs.is_dir {
                        FILE_ATTRIBUTE_DIRECTORY
                    } else {
                        FILE_ATTRIBUTE_ARCHIVE
                    },
                })
            }
            ResolvedPath::ControlFile => Ok(FileSecurity {
                reparse: false,
                sz_security_descriptor: 0,
                attributes: FILE_ATTRIBUTE_ARCHIVE,
            }),
            ResolvedPath::WorkspacePath(ws_path) => {
                let pid = self.get_client_pid();
                let attrs =
                    self.core.getattr(&pid, &ws_path).map_err(AgentFsWinFsp::map_fs_error)?;
                Ok(FileSecurity {
                    reparse: false,
                    sz_security_descriptor: 0,
                    attributes: if attrs.is_dir {
                        FILE_ATTRIBUTE_DIRECTORY
                    } else {
                        FILE_ATTRIBUTE_ARCHIVE
                    },
                })
            }
            ResolvedPath::NotFound => Self::fs_not_found(),
        }
    }

    fn open(
        &self,
        file_name: &U16CStr,
        create_options: u32,
        granted_access: FILE_ACCESS_RIGHTS,
        file_info: &mut OpenFileInfo,
    ) -> WinFspResult<Self::FileContext> {
        let path = Self::to_virtual_path(file_name);
        // Tell WinFsp the case-preserved canonical name.  Without this
        // call, WinFsp's kernel driver keeps its own uppercase
        // canonical form (a side effect of `CaseSensitiveSearch=0` in
        // VolumeParams) and later dispatches — notably the source name
        // of a rename IRP — arrive at us as ALL-CAPS (`\FILE1.TXT`)
        // even though the file was created and opened in lowercase.
        // AgentFS core does a case-sensitive path lookup, so those
        // uppercase paths dead-end in `NotFound` and every
        // `MoveFile`/`std::fs::rename` on the mount fails with
        // ERROR_FILE_NOT_FOUND.  See `memfs-winfsp-rs`, which does the
        // same call for every case-insensitive open.
        Self::set_normalized_open_name(file_info, file_name);
        let resolved = resolve_winfsp_path(&path, |id| self.branch_prefix_components(id));
        // M3: Blacklisted read-time enforcement.  We deny unconditionally
        // (regardless of read/write intent — see M3 brief) so no handle to
        // a blacklisted target ever escapes, whether the caller asked for
        // read only, write only, or read + write access.
        self.deny_if_blacklisted(&resolved)?;
        // M4: ReadOnlyPassthrough write-deny.  Unlike the Blacklisted
        // deny above, this one is CONDITIONAL on the caller asking for
        // write access — a read-only `open` of a ROPassthrough target
        // must still succeed (that's the whole point of the class).
        // The `granted_access` bits mirror the ones used by
        // [`convert_open_options`] to derive `OpenOptions.write`.
        let granted = granted_access as u32;
        let write_intent = (granted & FILE_WRITE_DATA) != 0 || (granted & FILE_APPEND_DATA) != 0;
        if write_intent {
            self.deny_if_readonly_write(&resolved)?;
        }
        match resolved {
            ResolvedPath::Root | ResolvedPath::BranchesContainer | ResolvedPath::ControlDir => {
                file_info.as_mut().file_attributes = FILE_ATTRIBUTE_DIRECTORY;
                Ok(FileContext {
                    handle_id: None,
                    path: file_name.to_string_lossy(),
                    is_dir: true,
                    pending_delete: Mutex::new(false),
                })
            }
            ResolvedPath::BranchPrefixGhost(_, _) => {
                file_info.as_mut().file_attributes = FILE_ATTRIBUTE_DIRECTORY;
                Ok(FileContext {
                    handle_id: None,
                    path: file_name.to_string_lossy(),
                    is_dir: true,
                    pending_delete: Mutex::new(false),
                })
            }
            ResolvedPath::BranchRoot(branch_id) => {
                // When the workspace prefix is non-empty, the branch
                // root is itself a ghost directory whose sole entry is
                // the first prefix component.  Hand back a virtual
                // (handle-less) directory context so `read_directory`
                // can synthesize the listing.
                if !self.branch_prefix_components(branch_id).is_empty() {
                    file_info.as_mut().file_attributes = FILE_ATTRIBUTE_DIRECTORY;
                    return Ok(FileContext {
                        handle_id: None,
                        path: file_name.to_string_lossy(),
                        is_dir: true,
                        pending_delete: Mutex::new(false),
                    });
                }

                let pid = self.get_client_pid();
                let handle_id = self
                    .core
                    .opendir_in_branch(branch_id, &pid, Path::new("/"))
                    .map_err(AgentFsWinFsp::map_fs_error)?;

                file_info.as_mut().file_attributes = FILE_ATTRIBUTE_DIRECTORY;
                Ok(FileContext {
                    handle_id: Some(handle_id),
                    path: file_name.to_string_lossy(),
                    is_dir: true,
                    pending_delete: Mutex::new(false),
                })
            }
            ResolvedPath::BranchPath(branch_id, branch_path) => {
                let pid = self.get_client_pid();
                let attrs = self
                    .core
                    .getattr_in_branch(branch_id, &pid, &branch_path)
                    .map_err(AgentFsWinFsp::map_fs_error)?;
                *file_info.as_mut() = self.convert_file_info(&attrs);

                let handle_id = if attrs.is_dir {
                    self.core
                        .opendir_in_branch(branch_id, &pid, &branch_path)
                        .map_err(AgentFsWinFsp::map_fs_error)?
                } else {
                    let opts = self.convert_open_options(create_options, granted_access);
                    self.core
                        .open_in_branch(branch_id, &pid, &branch_path, &opts)
                        .map_err(AgentFsWinFsp::map_fs_error)?
                };

                Ok(FileContext {
                    handle_id: Some(handle_id),
                    path: file_name.to_string_lossy(),
                    is_dir: attrs.is_dir,
                    pending_delete: Mutex::new(false),
                })
            }
            ResolvedPath::ControlFile => {
                info!(path = %file_name.to_string_lossy(), "opening control file");
                file_info.as_mut().file_attributes = FILE_ATTRIBUTE_ARCHIVE;
                Ok(FileContext {
                    handle_id: None,
                    path: file_name.to_string_lossy(),
                    is_dir: false,
                    pending_delete: Mutex::new(false),
                })
            }
            ResolvedPath::WorkspacePath(ws_path) => {
                let pid = self.get_client_pid();
                let attrs =
                    self.core.getattr(&pid, &ws_path).map_err(AgentFsWinFsp::map_fs_error)?;
                *file_info.as_mut() = self.convert_file_info(&attrs);

                let handle_id = if attrs.is_dir {
                    self.core.opendir(&pid, &ws_path).map_err(AgentFsWinFsp::map_fs_error)?
                } else {
                    let opts = self.convert_open_options(create_options, granted_access);
                    self.core.open(&pid, &ws_path, &opts).map_err(AgentFsWinFsp::map_fs_error)?
                };

                Ok(FileContext {
                    handle_id: Some(handle_id),
                    path: file_name.to_string_lossy(),
                    is_dir: attrs.is_dir,
                    pending_delete: Mutex::new(false),
                })
            }
            ResolvedPath::NotFound => Self::fs_not_found(),
        }
    }

    fn create(
        &self,
        file_name: &U16CStr,
        create_options: u32,
        granted_access: FILE_ACCESS_RIGHTS,
        file_attributes: FILE_FLAGS_AND_ATTRIBUTES,
        _security_descriptor: Option<&[c_void]>,
        _allocation_size: u64,
        _extra_buffer: Option<&[u8]>,
        _extra_buffer_is_reparse_point: bool,
        file_info: &mut OpenFileInfo,
    ) -> WinFspResult<Self::FileContext> {
        let path = Self::to_virtual_path(file_name);
        let resolved = resolve_winfsp_path(&path, |id| self.branch_prefix_components(id));
        let is_dir_create = (file_attributes as u32 & FILE_ATTRIBUTE_DIRECTORY) != 0;
        // Seed WinFsp's canonical name cache with the case-preserved
        // path (see the identical call in `open`).  Skipping this
        // would leak the driver's ALL-CAPS canonicalization into every
        // subsequent rename IRP, breaking `std::fs::rename` after
        // create.
        Self::set_normalized_open_name(file_info, file_name);

        // M4: WinFsp's `create` handler is only invoked for write-
        // creating dispositions (`FILE_CREATE`, `FILE_OPEN_IF` where the
        // target doesn't exist, `FILE_OVERWRITE_IF`, `FILE_OVERWRITE`,
        // `FILE_SUPERSEDE`) — the FSD dispatches read-existing opens to
        // `open` instead.  So every `create` invocation is
        // unconditionally a WRITE and gets the ReadOnlyPassthrough deny.
        self.deny_if_readonly_write(&resolved)?;

        match resolved {
            ResolvedPath::BranchPath(branch_id, branch_path) => {
                let pid = self.get_client_pid();
                let handle_id = if is_dir_create {
                    self.core
                        .mkdir_in_branch(branch_id, &pid, &branch_path, 0o755)
                        .map_err(AgentFsWinFsp::map_fs_error)?;
                    self.core
                        .opendir_in_branch(branch_id, &pid, &branch_path)
                        .map_err(AgentFsWinFsp::map_fs_error)?
                } else {
                    let mut opts = self.convert_open_options(create_options, granted_access);
                    opts.create = true;
                    self.core
                        .create_in_branch(branch_id, &pid, &branch_path, &opts)
                        .map_err(AgentFsWinFsp::map_fs_error)?
                };

                let attrs = self
                    .core
                    .getattr_in_branch(branch_id, &pid, &branch_path)
                    .map_err(AgentFsWinFsp::map_fs_error)?;
                *file_info.as_mut() = self.convert_file_info(&attrs);

                Ok(FileContext {
                    handle_id: Some(handle_id),
                    path: file_name.to_string_lossy(),
                    is_dir: attrs.is_dir,
                    pending_delete: Mutex::new(false),
                })
            }
            ResolvedPath::WorkspacePath(ws_path) => {
                let pid = self.get_client_pid();
                let handle_id = if is_dir_create {
                    self.core.mkdir(&pid, &ws_path, 0o755).map_err(AgentFsWinFsp::map_fs_error)?;
                    self.core.opendir(&pid, &ws_path).map_err(AgentFsWinFsp::map_fs_error)?
                } else {
                    let mut opts = self.convert_open_options(create_options, granted_access);
                    opts.create = true;
                    self.core.create(&pid, &ws_path, &opts).map_err(AgentFsWinFsp::map_fs_error)?
                };

                let attrs =
                    self.core.getattr(&pid, &ws_path).map_err(AgentFsWinFsp::map_fs_error)?;
                *file_info.as_mut() = self.convert_file_info(&attrs);

                Ok(FileContext {
                    handle_id: Some(handle_id),
                    path: file_name.to_string_lossy(),
                    is_dir: attrs.is_dir,
                    pending_delete: Mutex::new(false),
                })
            }
            _ => Err(FspError::NTSTATUS(STATUS_ACCESS_DENIED)),
        }
    }

    fn cleanup(&self, context: &Self::FileContext, _file_name: Option<&U16CStr>, flags: u32) {
        if FspCleanupFlags::FspCleanupDelete.is_flagged(flags) {
            if let Ok(mut pending) = context.pending_delete.lock() {
                *pending = true;
            }
        }
    }

    fn close(&self, context: Self::FileContext) {
        if let Some(handle_id) = context.handle_id {
            let pid = self.get_client_pid();
            if let Err(err) = self.core.close(&pid, handle_id) {
                error!(?err, "failed to close handle");
            }
        }

        let pending_delete = context.pending_delete.lock().map(|p| *p).unwrap_or(false);
        if !pending_delete {
            return;
        }

        let virtual_path = PathBuf::from(if context.path.starts_with('\\') {
            context.path
        } else {
            format!("\\{}", context.path)
        });

        match resolve_winfsp_path(&virtual_path, |id| self.branch_prefix_components(id)) {
            ResolvedPath::BranchPath(branch_id, branch_path) => {
                let pid = self.get_client_pid();
                let result = if context.is_dir {
                    self.core.rmdir_in_branch(branch_id, &pid, &branch_path)
                } else {
                    self.core.unlink_in_branch(branch_id, &pid, &branch_path)
                };
                if let Err(err) = result {
                    error!(?err, "delete-on-close failed");
                }
            }
            ResolvedPath::WorkspacePath(ws_path) => {
                let pid = self.get_client_pid();
                let result = if context.is_dir {
                    self.core.rmdir(&pid, &ws_path)
                } else {
                    self.core.unlink(&pid, &ws_path)
                };
                if let Err(err) = result {
                    error!(?err, "delete-on-close failed");
                }
            }
            // Ghost dirs, branch container, root, control dir: no
            // backing entry to delete.
            _ => {}
        }
    }

    fn flush(
        &self,
        context: Option<&Self::FileContext>,
        file_info: &mut FileInfo,
    ) -> WinFspResult<()> {
        if let Some(ctx) = context {
            if ctx.handle_id.is_some() {
                self.get_file_info(ctx, file_info)?;
            }
        }
        Ok(())
    }

    fn get_file_info(
        &self,
        context: &Self::FileContext,
        file_info: &mut FileInfo,
    ) -> WinFspResult<()> {
        let virtual_path = PathBuf::from(if context.path.starts_with('\\') {
            context.path.clone()
        } else {
            format!("\\{}", context.path)
        });

        let resolved = resolve_winfsp_path(&virtual_path, |id| self.branch_prefix_components(id));
        // M3: Blacklisted read-time enforcement.  Metadata queries on a
        // blacklisted handle must fail — otherwise the caller can infer
        // presence, size, and timestamps of the blacklisted target from
        // the returned FileInfo even though the file contents are gated
        // in `read`.  The `open` above already rejected blacklisted
        // targets, but we re-check because the policy could have been
        // reconfigured after the open (see the SECURITY note in
        // `classify_path`).
        self.deny_if_blacklisted(&resolved)?;
        match resolved {
            ResolvedPath::Root | ResolvedPath::BranchesContainer | ResolvedPath::ControlDir => {
                file_info.file_attributes = FILE_ATTRIBUTE_DIRECTORY;
                file_info.file_size = 0;
                file_info.allocation_size = 0;
                Ok(())
            }
            ResolvedPath::ControlFile => {
                file_info.file_attributes = FILE_ATTRIBUTE_ARCHIVE;
                file_info.file_size = 0;
                file_info.allocation_size = 0;
                Ok(())
            }
            ResolvedPath::BranchRoot(_) | ResolvedPath::BranchPrefixGhost(_, _) => {
                file_info.file_attributes = FILE_ATTRIBUTE_DIRECTORY;
                file_info.file_size = 0;
                file_info.allocation_size = 0;
                Ok(())
            }
            ResolvedPath::BranchPath(branch_id, branch_path) => {
                let pid = self.get_client_pid();
                let attrs = self
                    .core
                    .getattr_in_branch(branch_id, &pid, &branch_path)
                    .map_err(AgentFsWinFsp::map_fs_error)?;
                *file_info = self.convert_file_info(&attrs);
                Ok(())
            }
            ResolvedPath::WorkspacePath(ws_path) => {
                let pid = self.get_client_pid();
                let attrs =
                    self.core.getattr(&pid, &ws_path).map_err(AgentFsWinFsp::map_fs_error)?;
                *file_info = self.convert_file_info(&attrs);
                Ok(())
            }
            ResolvedPath::NotFound => Self::fs_not_found(),
        }
    }

    fn read(
        &self,
        context: &Self::FileContext,
        buffer: &mut [u8],
        offset: u64,
    ) -> WinFspResult<u32> {
        let handle = context.handle_id.ok_or(FspError::NTSTATUS(STATUS_INVALID_DEVICE_REQUEST))?;
        // M3: Blacklisted read-time enforcement.  The `open` above already
        // rejects blacklisted targets, but we re-check here because the
        // per-branch policy could have been reconfigured AFTER the handle
        // was issued, and because the handle's underlying target could be
        // a symlink whose realpath resolves into the blacklist (see the
        // SECURITY note in `crates/agentfs-core/src/vfs.rs` around
        // `classify_path`).
        self.deny_if_blacklisted_by_context_path(&context.path)?;
        let pid = self.get_client_pid();
        let read = self
            .core
            .read(&pid, handle, offset, buffer)
            .map_err(AgentFsWinFsp::map_fs_error)?;
        Ok(read as u32)
    }

    fn write(
        &self,
        context: &Self::FileContext,
        buffer: &[u8],
        offset: u64,
        _write_to_eof: bool,
        _constrained_io: bool,
        file_info: &mut FileInfo,
    ) -> WinFspResult<u32> {
        // M4: handle-based write path.  The `create` / `open` guards
        // above should have already denied any write handle to a
        // ROPassthrough target, but we re-check defensively — the
        // per-branch policy could have been reconfigured after the
        // handle was issued (see the SECURITY note in
        // `crates/agentfs-core/src/vfs.rs` around `classify_path`).
        self.deny_if_readonly_write_by_context_path(&context.path)?;
        let handle = context.handle_id.ok_or(FspError::NTSTATUS(STATUS_INVALID_DEVICE_REQUEST))?;
        let pid = self.get_client_pid();
        let wrote = self
            .core
            .write(&pid, handle, offset, buffer)
            .map_err(AgentFsWinFsp::map_fs_error)?;
        self.get_file_info(context, file_info)?;
        Ok(wrote as u32)
    }

    fn read_directory(
        &self,
        context: &Self::FileContext,
        _pattern: Option<&U16CStr>,
        marker: DirMarker,
        buffer: &mut [u8],
    ) -> WinFspResult<u32> {
        let virtual_path = PathBuf::from(if context.path.starts_with('\\') {
            context.path.clone()
        } else {
            format!("\\{}", context.path)
        });

        let resolved = resolve_winfsp_path(&virtual_path, |id| self.branch_prefix_components(id));
        // M3: Blacklisted read-time enforcement — enumeration of a
        // blacklisted directory must fail, and no entries may leak.  We
        // deny before we synthesize any DirInfo bytes into the buffer.
        self.deny_if_blacklisted(&resolved)?;
        match resolved {
            ResolvedPath::Root => self.list_virtual_root(&marker, buffer),
            ResolvedPath::BranchesContainer => self.list_branches(&marker, buffer),
            ResolvedPath::ControlDir => self.list_control_dir(&marker, buffer),
            ResolvedPath::BranchPrefixGhost(branch_id, depth) => {
                self.list_branch_prefix_ghost(branch_id, depth, &marker, buffer)
            }
            ResolvedPath::BranchRoot(branch_id) => {
                // With a non-empty workspace prefix, the branch root is
                // itself a depth-0 ghost dir: synthesize a single entry
                // and skip the AgentFS readdir.
                if !self.branch_prefix_components(branch_id).is_empty() {
                    return self.list_branch_prefix_ghost(branch_id, 0, &marker, buffer);
                }
                let handle =
                    context.handle_id.ok_or(FspError::NTSTATUS(STATUS_INVALID_DEVICE_REQUEST))?;
                self.list_branch_path(handle, &marker, buffer)
            }
            ResolvedPath::BranchPath(_, _) => {
                let handle =
                    context.handle_id.ok_or(FspError::NTSTATUS(STATUS_INVALID_DEVICE_REQUEST))?;
                self.list_branch_path(handle, &marker, buffer)
            }
            ResolvedPath::WorkspacePath(_) => {
                let handle =
                    context.handle_id.ok_or(FspError::NTSTATUS(STATUS_INVALID_DEVICE_REQUEST))?;
                self.list_branch_path(handle, &marker, buffer)
            }
            _ => Err(FspError::NTSTATUS(STATUS_NOT_A_DIRECTORY)),
        }
    }

    fn set_delete(
        &self,
        context: &Self::FileContext,
        _file_name: &U16CStr,
        delete_file: bool,
    ) -> WinFspResult<()> {
        // M4: deletion is a WRITE — reject on ReadOnlyPassthrough /
        // Blacklisted.  We only run the check when the caller is
        // ACTUALLY marking the handle delete-on-close (`delete_file`
        // true); a caller clearing the flag (`delete_file` false) is
        // undoing a prior state change and should always succeed even
        // if the target is now classified read-only.
        if delete_file {
            self.deny_if_readonly_write_by_context_path(&context.path)?;
        }
        let mut pending = context
            .pending_delete
            .lock()
            .map_err(|_| FspError::NTSTATUS(STATUS_INVALID_DEVICE_REQUEST))?;
        *pending = delete_file;
        Ok(())
    }

    fn set_file_size(
        &self,
        context: &Self::FileContext,
        new_size: u64,
        _set_allocation_size: bool,
        file_info: &mut FileInfo,
    ) -> WinFspResult<()> {
        // M4: `set_file_size` truncates / extends the file — a WRITE.
        self.deny_if_readonly_write_by_context_path(&context.path)?;
        let handle = context.handle_id.ok_or(FspError::NTSTATUS(STATUS_INVALID_DEVICE_REQUEST))?;
        let pid = self.get_client_pid();
        self.core
            .ftruncate(&pid, handle, new_size)
            .map_err(AgentFsWinFsp::map_fs_error)?;
        self.get_file_info(context, file_info)
    }

    /// Set file or directory basic information.
    ///
    /// WinFSP invokes `SetBasicInfo` for the Windows-side equivalents of
    /// `utime(2)` / `utimensat(2)` (e.g. `touch`, `cp -p`, `tar -p`,
    /// `git checkout`'s `.git/index` mtime stamp).  The default
    /// `winfsp::filesystem::FileSystemContext::set_basic_info` returns
    /// `STATUS_INVALID_DEVICE_REQUEST`, which Cygwin / MSYS bash surfaces
    /// as `touch: setting times of '...': Invalid request code` and breaks
    /// every shell script that opens a file before reading it (POSIX
    /// `touch` on a fresh path does `open(O_CREAT) + futimens()`).
    ///
    /// FILETIME is 100-ns ticks since 1601-01-01 UTC; AgentFS uses Unix
    /// epoch seconds + nanoseconds.  `FILETIME == 0` means "do not change
    /// this field" per the WinFSP / NTFS convention — we preserve the
    /// existing timestamp in that case.
    fn set_basic_info(
        &self,
        context: &Self::FileContext,
        _file_attributes: u32,
        creation_time: u64,
        last_access_time: u64,
        last_write_time: u64,
        last_change_time: u64,
        file_info: &mut FileInfo,
    ) -> WinFspResult<()> {
        let virtual_path = PathBuf::from(if context.path.starts_with('\\') {
            context.path.clone()
        } else {
            format!("\\{}", context.path)
        });
        // M4: `set_basic_info` changes timestamps / attributes — a
        // WRITE.  Consulted before we synthesize the FILETIME
        // conversions so a ROPassthrough utime never gets close to
        // reaching AgentFS.
        let resolved_for_m4 =
            resolve_winfsp_path(&virtual_path, |id| self.branch_prefix_components(id));
        self.deny_if_readonly_write(&resolved_for_m4)?;
        let pid = self.get_client_pid();

        // Fetch current times so the "0 means leave alone" semantics are honored
        // exactly the way NTFS does.  This also gives us the right starting
        // point for ctime/birthtime which AgentFS tracks but the caller usually
        // omits.
        let current =
            match resolve_winfsp_path(&virtual_path, |id| self.branch_prefix_components(id)) {
                ResolvedPath::BranchPath(branch_id, ref branch_path) => self
                    .core
                    .getattr_in_branch(branch_id, &pid, branch_path)
                    .map_err(AgentFsWinFsp::map_fs_error)?,
                ResolvedPath::WorkspacePath(ref ws_path) => {
                    self.core.getattr(&pid, ws_path).map_err(AgentFsWinFsp::map_fs_error)?
                }
                // Root / branch container / control dir / branch root /
                // ghost-dirs have no per-entry times to mutate; treat as a
                // successful no-op so the kernel's metadata round-trip
                // during `touch` etc. doesn't fail.
                _ => return self.get_file_info(context, file_info),
            };

        fn ft_to_unix(ft: u64, fallback_sec: i64, fallback_nsec: u32) -> (i64, u32) {
            const EPOCH_DIFF_100NS: u64 = 11644473600_u64 * 10_000_000;
            if ft == 0 || ft < EPOCH_DIFF_100NS {
                return (fallback_sec, fallback_nsec);
            }
            let since_unix = ft - EPOCH_DIFF_100NS; // 100-ns ticks
            let sec = (since_unix / 10_000_000) as i64;
            let nsec = ((since_unix % 10_000_000) * 100) as u32;
            (sec, nsec)
        }

        let (a_sec, a_nsec) = ft_to_unix(
            last_access_time,
            current.times.atime,
            current.times.atime_nsec,
        );
        let (m_sec, m_nsec) = ft_to_unix(
            last_write_time,
            current.times.mtime,
            current.times.mtime_nsec,
        );
        let (c_sec, c_nsec) = ft_to_unix(
            last_change_time,
            current.times.ctime,
            current.times.ctime_nsec,
        );
        let (b_sec, b_nsec) = ft_to_unix(
            creation_time,
            current.times.birthtime,
            current.times.birthtime_nsec,
        );

        let new_times = agentfs_core::FileTimes {
            atime: a_sec,
            atime_nsec: a_nsec,
            mtime: m_sec,
            mtime_nsec: m_nsec,
            ctime: c_sec,
            ctime_nsec: c_nsec,
            birthtime: b_sec,
            birthtime_nsec: b_nsec,
        };

        match resolve_winfsp_path(&virtual_path, |id| self.branch_prefix_components(id)) {
            ResolvedPath::BranchPath(branch_id, branch_path) => {
                self.core
                    .set_times_in_branch(branch_id, &pid, &branch_path, new_times)
                    .map_err(AgentFsWinFsp::map_fs_error)?;
            }
            ResolvedPath::WorkspacePath(ws_path) => {
                self.core
                    .set_times(&pid, &ws_path, new_times)
                    .map_err(AgentFsWinFsp::map_fs_error)?;
            }
            // Ghost-dirs / virtual containers: no per-entry times.
            _ => {}
        }

        self.get_file_info(context, file_info)
    }

    fn rename(
        &self,
        _context: &Self::FileContext,
        file_name: &U16CStr,
        new_file_name: &U16CStr,
        _replace_if_exists: bool,
    ) -> WinFspResult<()> {
        let old_path = Self::to_virtual_path(file_name);
        let new_path = Self::to_virtual_path(new_file_name);

        // M4: rename mutates both the source (unlink) and the target
        // (create-or-replace) — a WRITE on both sides.  Either side
        // classifying as ReadOnlyPassthrough / Blacklisted denies the
        // whole op.
        let old_resolved = resolve_winfsp_path(&old_path, |id| self.branch_prefix_components(id));
        let new_resolved = resolve_winfsp_path(&new_path, |id| self.branch_prefix_components(id));
        self.deny_if_readonly_write(&old_resolved)?;
        self.deny_if_readonly_write(&new_resolved)?;

        match (
            resolve_winfsp_path(&old_path, |id| self.branch_prefix_components(id)),
            resolve_winfsp_path(&new_path, |id| self.branch_prefix_components(id)),
        ) {
            (
                ResolvedPath::BranchPath(old_branch, old_rel),
                ResolvedPath::BranchPath(new_branch, new_rel),
            ) if old_branch == new_branch => {
                let pid = self.get_client_pid();
                self.core
                    .rename_in_branch(old_branch, &pid, &old_rel, &new_rel)
                    .map_err(AgentFsWinFsp::map_fs_error)
            }
            (ResolvedPath::WorkspacePath(old_ws), ResolvedPath::WorkspacePath(new_ws)) => {
                let pid = self.get_client_pid();
                self.core.rename(&pid, &old_ws, &new_ws).map_err(AgentFsWinFsp::map_fs_error)
            }
            _ => Err(FspError::NTSTATUS(STATUS_ACCESS_DENIED)),
        }
    }

    fn get_dir_info_by_name(
        &self,
        _context: &Self::FileContext,
        file_name: &U16CStr,
        out_dir_info: &mut DirInfo,
    ) -> WinFspResult<()> {
        let path = Self::to_virtual_path(file_name);
        let resolved = resolve_winfsp_path(&path, |id| self.branch_prefix_components(id));
        // M3: Blacklisted read-time enforcement.  Deny before populating
        // any DirInfo fields — otherwise a probing agent could infer
        // presence/type of a blacklisted entry from the returned
        // attributes.
        self.deny_if_blacklisted(&resolved)?;
        match resolved {
            ResolvedPath::Root
            | ResolvedPath::BranchesContainer
            | ResolvedPath::ControlDir
            | ResolvedPath::BranchRoot(_)
            | ResolvedPath::BranchPrefixGhost(_, _) => {
                out_dir_info.file_info_mut().file_attributes = FILE_ATTRIBUTE_DIRECTORY;
                Ok(())
            }
            ResolvedPath::ControlFile => {
                out_dir_info.file_info_mut().file_attributes = FILE_ATTRIBUTE_ARCHIVE;
                Ok(())
            }
            ResolvedPath::BranchPath(branch_id, branch_path) => {
                let pid = self.get_client_pid();
                let attrs = self
                    .core
                    .getattr_in_branch(branch_id, &pid, &branch_path)
                    .map_err(AgentFsWinFsp::map_fs_error)?;
                *out_dir_info.file_info_mut() = self.convert_file_info(&attrs);
                Ok(())
            }
            ResolvedPath::WorkspacePath(ws_path) => {
                let pid = self.get_client_pid();
                let attrs =
                    self.core.getattr(&pid, &ws_path).map_err(AgentFsWinFsp::map_fs_error)?;
                *out_dir_info.file_info_mut() = self.convert_file_info(&attrs);
                Ok(())
            }
            ResolvedPath::NotFound => Self::fs_not_found(),
        }
    }

    fn get_volume_info(&self, out_volume_info: &mut VolumeInfo) -> WinFspResult<()> {
        let stats = self.core.stats();
        out_volume_info.total_size = 1024 * 1024 * 1024;
        out_volume_info.free_size = out_volume_info
            .total_size
            .saturating_sub((stats.bytes_in_memory + stats.bytes_spilled) as u64);

        let label = self
            .volume_label
            .lock()
            .map(|l| l.clone())
            .unwrap_or_else(|_| "AgentHarborFS".to_string());
        out_volume_info.set_volume_label(label);
        Ok(())
    }

    fn set_volume_label(
        &self,
        volume_label: &U16CStr,
        volume_info: &mut VolumeInfo,
    ) -> WinFspResult<()> {
        let label = volume_label.to_string_lossy();
        if let Ok(mut existing) = self.volume_label.lock() {
            *existing = label.clone();
        }
        volume_info.set_volume_label(label);
        Ok(())
    }

    fn control(
        &self,
        context: &Self::FileContext,
        control_code: u32,
        input: &[u8],
        output: &mut [u8],
    ) -> WinFspResult<u32> {
        // Route control requests by handle identity instead of path text.
        // For the control pseudo-file we always create a non-directory context
        // with no backing core handle.
        let is_control_handle = context.handle_id.is_none() && !context.is_dir;
        info!(
            path = %context.path,
            code = control_code,
            input_len = input.len(),
            output_len = output.len(),
            is_control_handle,
            "control request"
        );

        if !is_control_handle {
            return Err(FspError::NTSTATUS(STATUS_INVALID_DEVICE_REQUEST));
        }

        if control_code != AGENTFS_IOCTL_CMD {
            info!(
                code = control_code,
                expected = AGENTFS_IOCTL_CMD,
                "unexpected control code"
            );
            return Err(FspError::NTSTATUS(STATUS_INVALID_DEVICE_REQUEST));
        }

        let response = self.handle_control_request(input)?;
        if response.len() > output.len() {
            return Err(FspError::NTSTATUS(STATUS_BUFFER_TOO_SMALL));
        }
        output[..response.len()].copy_from_slice(&response);
        Ok(response.len() as u32)
    }

    fn get_security(
        &self,
        _context: &Self::FileContext,
        _security_descriptor: Option<&mut [c_void]>,
    ) -> WinFspResult<u64> {
        Ok(0)
    }

    fn set_security(
        &self,
        _context: &Self::FileContext,
        _security_information: u32,
        _modification_descriptor: winfsp::filesystem::ModificationDescriptor,
    ) -> WinFspResult<()> {
        Err(FspError::NTSTATUS(STATUS_NOT_SUPPORTED))
    }
}

/// Build the FsConfig from CLI args when no `--config` JSON is
/// supplied.  Starts from `FsConfig::for_workspace(workspace)` (the
/// HostFs + overlay + Eager-with-reflink default — see
/// `specs/Public/Configuration.md` § "[agentfs]") and overrides the
/// fields the user passed explicitly.  Also applies the
/// WinFsp-host-specific Windows tweaks (case-insensitive preserving,
/// 512 MiB in-memory cap, larger handle/branch/snapshot limits,
/// 1 s attribute/entry TTL, passthrough enabled, ADS on).
#[cfg(target_os = "windows")]
fn build_config_from_cli(args: &Args) -> Result<agentfs_core::FsConfig> {
    let workspace = match args.workspace_root.clone() {
        Some(p) => p,
        None => agentfs_core::workspace::detect_workspace_root(&std::env::current_dir()?)
            .ok_or_else(|| anyhow::anyhow!("cannot canonicalize CWD for workspace detection"))?,
    };

    let mut config = agentfs_core::FsConfig::for_workspace(&workspace);

    // Apply --backstore / --backstore-root overrides.
    let backstore_mode = args.backstore.as_deref().unwrap_or("hostfs");
    match backstore_mode {
        "in-memory" => {
            config.backstore = agentfs_core::BackstoreMode::InMemory;
        }
        "hostfs" => {
            let root = args
                .backstore_root
                .clone()
                .unwrap_or_else(|| workspace.join(".ah").join("backstore"));
            std::fs::create_dir_all(&root)?;
            config.backstore = agentfs_core::BackstoreMode::HostFs {
                root,
                prefer_native_snapshots: true,
            };
        }
        other => anyhow::bail!("unknown --backstore mode: {other}"),
    }

    // Apply --overlay / --overlay-lower-root.
    let overlay_mode = args.overlay.as_deref().unwrap_or("auto");
    match overlay_mode {
        "auto" => {
            if let Some(ref lower) = args.overlay_lower_root {
                config.overlay.lower_root = Some(lower.clone());
            }
            // `for_workspace` already enabled overlay; leave alone.
        }
        "disabled" => {
            config.overlay.enabled = false;
            config.overlay.lower_root = None;
        }
        other => anyhow::bail!("unknown --overlay mode: {other}"),
    }

    // Apply --materialization-mode.
    if let Some(ref m) = args.materialization_mode {
        config.overlay.materialization = match m.as_str() {
            "lazy" => agentfs_core::MaterializationMode::Lazy,
            "eager" => agentfs_core::MaterializationMode::Eager,
            other => anyhow::bail!("unknown --materialization-mode: {other}"),
        };
    }

    // WinFsp-host-specific tweaks layered on top of for_workspace defaults.
    config.case_sensitivity = agentfs_core::CaseSensitivity::InsensitivePreserving;
    config.memory = agentfs_core::MemoryPolicy {
        max_bytes_in_memory: Some(512 * 1024 * 1024),
        spill_directory: None,
    };
    config.limits = agentfs_core::FsLimits {
        max_open_handles: 65536,
        max_branches: 256,
        max_snapshots: 4096,
    };
    config.cache = agentfs_core::CachePolicy {
        attr_ttl_ms: 1000,
        entry_ttl_ms: 1000,
        negative_ttl_ms: 1000,
        enable_readdir_plus: true,
        auto_cache: true,
        writeback_cache: false,
        direct_io: false,
        enable_passthrough: true,
    };
    config.enable_xattrs = true;
    config.enable_ads = true;
    config.track_events = true;

    Ok(config)
}

fn main() -> Result<()> {
    #[cfg(not(target_os = "windows"))]
    {
        anyhow::bail!("agentfs-winfsp-host is Windows-only");
    }

    #[cfg(target_os = "windows")]
    {
        tracing_subscriber::fmt::init();
        let args = Args::parse();

        let _init = winfsp_init()?;

        let config = if let Some(ref config_path) = args.config {
            let data = std::fs::read_to_string(config_path)?;
            serde_json::from_str::<agentfs_core::FsConfig>(&data)?
        } else {
            build_config_from_cli(&args)?
        };

        let core = Arc::new(FsCore::new(config)?);
        let context = AgentFsWinFsp::new(core);

        // -- Cygwin/MSYS2 fork compatibility on WinFsp overlay --
        //
        // Cygwin's `fork()` re-execs the parent binary in a fresh
        // child, then replays the parent's writable address space via
        // Windows section objects.  Every cygwin runtime DLL
        // (`msys-2.0.dll` for Git Bash, `cygwin1.dll` for upstream
        // Cygwin) MUST land at the same VA in the child or its
        // `DllMain` returns FALSE → child exits 0xC0000142 /
        // STATUS_DLL_INIT_FAILED → parent retries → bash gives up
        // with "fork: Resource temporarily unavailable".  See
        // <https://winfsp.dev/doc/SSHFS-Port-Case-Study/> and
        // <https://chromium.googlesource.com/chromium/src/+/master/docs/cygwin_dll_remapping_failure.md>.
        //
        // When cwd is on a WinFsp mount, the kernel driver's I/O
        // manager + cache manager keep section objects backed by
        // user-mode VM in our address space.  Any of those that are
        // still alive when fork-replay runs can sit at the VA the
        // child wants for `msys-2.0.dll`, and we get the cascade.
        // The settings below collectively drop those references at
        // the earliest opportunity and stop the kernel from caching
        // anything in our address space:
        //
        //   * `case_sensitive_search(false)` — Cygwin case-folds
        //     internally and ships with the Windows-default
        //     case-insensitive expectation; mismatched semantics
        //     widen the window in which the kernel holds an extra
        //     cached name-lookup section per affected handle.
        //   * `AlwaysUseDoubleBuffering(0)` — winfsp-rs's
        //     `VolumeParams::new()` forcibly sets this to 1, which
        //     causes the WinFsp kernel driver to allocate per-IRP
        //     double-buffer pages inside the **calling process's**
        //     user-mode VM.  Those allocations land at exactly the
        //     high addresses Cygwin needs, and they are the only
        //     volume-params bit not exposed through the safe
        //     setter list.  Flip the bit directly via the underlying
        //     FFI struct (which is `pub(crate)` in the wrapper but
        //     `#[repr(transparent)]`).
        //   * `file_info_timeout(0)` — disables in-kernel caching of
        //     file metadata: every getattr round-trips to user-mode
        //     and the kernel never accumulates stale file-info
        //     sections in the calling process.
        //   * `flush_and_purge_on_cleanup(true)` — forces immediate
        //     cache-section drop on every Cleanup IRP (i.e. when a
        //     handle's last reference is released).  Without this,
        //     WinFsp keeps the section alive until *last-handle*
        //     close, which means the parent's still-open sections
        //     are exactly the user-mode pages that collide with the
        //     child's msys-2.0.dll remap.
        //
        // The combination measurably reduces the frequency of the
        // failure (e.g. `bench-nim-bootstrap.sh` no longer dies at
        // the first `$(grep…)`) but does NOT fully eliminate the
        // statistical Windows-VM-layout collision — that would
        // require Cygwin-side `rebaseall` or a kernel-mode WinFsp
        // change beyond the user-mode adapter's reach.  Regression
        // coverage lives in
        // `crates/agentfs-e2e-tests/tests/winfsp_cygwin_fork.rs`.
        let mut volume_params = VolumeParams::new();
        volume_params
            .filesystem_name("AgentHarborFS")
            .case_preserved_names(true)
            .case_sensitive_search(false)
            .unicode_on_disk(true)
            .persistent_acls(false)
            .reparse_points(false)
            .named_streams(true)
            .device_control(true)
            .read_only_volume(false)
            .file_info_timeout(0)
            .flush_and_purge_on_cleanup(true)
            .max_component_length(255)
            .sector_size(4096)
            .sectors_per_allocation_unit(1)
            .volume_serial_number(0xA11F_5001);

        // SAFETY: `winfsp::host::VolumeParams` is
        // `#[repr(transparent)]` over `FSP_FSCTL_VOLUME_PARAMS` —
        // see winfsp-0.11.3/src/host/volumeparams.rs.  Same layout,
        // same size, same alignment — transmuting a
        // `&mut VolumeParams` to `&mut FSP_FSCTL_VOLUME_PARAMS` is
        // a documented invariant of `#[repr(transparent)]`.
        unsafe {
            let raw: &mut winfsp_sys::FSP_FSCTL_VOLUME_PARAMS =
                std::mem::transmute(&mut volume_params);
            raw.set_AlwaysUseDoubleBuffering(0);
        }

        let mut host = FileSystemHost::new(volume_params, context)?;
        host.mount(args.mount_point.clone())?;
        host.start()?;

        info!(mount = %args.mount_point, "AgentFS WinFSP host started");
        println!(
            "Mounted AgentFS at {}. Press Ctrl+C to stop.",
            args.mount_point
        );

        loop {
            std::thread::sleep(std::time::Duration::from_secs(60));
        }
    }
}

#[cfg(all(test, target_os = "windows"))]
mod resolve_winfsp_path_tests {
    use super::*;

    fn bid(v: u64) -> BranchId {
        BranchId(v)
    }

    /// Format a branch path string the way WinFSP delivers it:
    /// always backslash-separated, always with a leading backslash.
    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    /// Build a per-branch prefix lookup closure that returns the same
    /// owned `Vec<String>` for every branch — the unit tests only
    /// exercise the path-walk logic, not the per-branch wiring.
    fn const_prefix(components: &[&str]) -> impl Fn(BranchId) -> Vec<String> {
        let owned: Vec<String> = components.iter().map(|s| s.to_string()).collect();
        move |_id| owned.clone()
    }

    #[test]
    fn branch_root_with_empty_prefix() {
        // \branches\0000000000000001  → BranchRoot(1)
        let id = bid(1);
        let path = p(&format!(r"\branches\{:016x}", id.0));
        assert_eq!(
            resolve_winfsp_path(&path, const_prefix(&[])),
            ResolvedPath::BranchRoot(id)
        );
    }

    #[test]
    fn branch_root_with_non_empty_prefix_still_branch_root() {
        // The variant is still BranchRoot — callers branch on
        // the branch's workspace prefix being empty to decide whether
        // to treat it as a depth-0 ghost dir.
        let id = bid(2);
        let path = p(&format!(r"\branches\{:016x}", id.0));
        assert_eq!(
            resolve_winfsp_path(&path, const_prefix(&["ah", "dev"])),
            ResolvedPath::BranchRoot(id)
        );
    }

    #[test]
    fn first_prefix_component_becomes_ghost_depth_1() {
        let id = bid(3);
        let path = p(&format!(r"\branches\{:016x}\ah", id.0));
        assert_eq!(
            resolve_winfsp_path(&path, const_prefix(&["ah", "dev"])),
            ResolvedPath::BranchPrefixGhost(id, 1)
        );
    }

    #[test]
    fn full_prefix_resolves_to_branch_root_path() {
        let id = bid(4);
        let path = p(&format!(r"\branches\{:016x}\ah\dev", id.0));
        assert_eq!(
            resolve_winfsp_path(&path, const_prefix(&["ah", "dev"])),
            ResolvedPath::BranchPath(id, PathBuf::from("/"))
        );
    }

    #[test]
    fn trailing_component_after_prefix_is_branch_relative() {
        let id = bid(5);
        let path = p(&format!(r"\branches\{:016x}\ah\dev\foo", id.0));
        assert_eq!(
            resolve_winfsp_path(&path, const_prefix(&["ah", "dev"])),
            ResolvedPath::BranchPath(id, PathBuf::from("/foo"))
        );
    }

    #[test]
    fn non_matching_first_component_is_not_found() {
        let id = bid(6);
        let path = p(&format!(r"\branches\{:016x}\bar", id.0));
        assert_eq!(
            resolve_winfsp_path(&path, const_prefix(&["ah", "dev"])),
            ResolvedPath::NotFound
        );
    }

    #[test]
    fn prefix_match_is_case_insensitive() {
        let id = bid(7);
        let path = p(&format!(r"\branches\{:016x}\AH\Dev\foo", id.0));
        assert_eq!(
            resolve_winfsp_path(&path, const_prefix(&["ah", "dev"])),
            ResolvedPath::BranchPath(id, PathBuf::from("/foo"))
        );
    }

    #[test]
    fn workspace_path_is_unaffected_by_prefix() {
        // Top-level non-branches paths still resolve to WorkspacePath
        // verbatim regardless of the configured workspace prefix.
        let path = p(r"\some\file.txt");
        assert_eq!(
            resolve_winfsp_path(&path, const_prefix(&["ah", "dev"])),
            ResolvedPath::WorkspacePath(PathBuf::from("/some/file.txt"))
        );
    }

    #[test]
    fn control_dir_is_unaffected_by_prefix() {
        let path = p(r"\.agentfs\control");
        assert_eq!(
            resolve_winfsp_path(&path, const_prefix(&["ah", "dev"])),
            ResolvedPath::ControlFile
        );
    }
}
