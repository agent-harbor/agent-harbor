// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use ssz_derive::{Decode, Encode};

// SSZ Union-based request/response types for type-safe daemon communication
// Using Vec<u8> for strings as SSZ supports variable-length byte vectors

#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
#[ssz(enum_behaviour = "union")]
pub enum Request {
    Ping(Vec<u8>),                     // empty vec for ping
    ListZfsSnapshots(Vec<u8>),         // dataset
    CloneZfs((Vec<u8>, Vec<u8>)),      // (snapshot, clone)
    SnapshotZfs((Vec<u8>, Vec<u8>)),   // (source, snapshot)
    DeleteZfs(Vec<u8>),                // target
    CloneBtrfs((Vec<u8>, Vec<u8>)),    // (source, destination)
    SnapshotBtrfs((Vec<u8>, Vec<u8>)), // (source, destination)
    DeleteBtrfs(Vec<u8>),              // target
    MountAgentfsFuse(AgentfsFuseMountRequest),
    UnmountAgentfsFuse(Vec<u8>),
    StatusAgentfsFuse(Vec<u8>),
    MountAgentfsInterpose(AgentfsInterposeMountRequest),
    UnmountAgentfsInterpose(Vec<u8>),
    StatusAgentfsInterpose(Vec<u8>),
    MountAgentfsInterposeWithHints((AgentfsInterposeMountRequest, AgentfsInterposeMountHints)),
    /// macOS-only: launch a sandboxed process via the privileged daemon trampoline.
    LaunchAgentfsSandbox(MacosLaunchRequest),
    /// Set mountpoint on a ZFS dataset and mount it (for legacy mountpoint handling).
    /// Tuple: (dataset, mountpoint) - sets the mountpoint property and mounts the dataset.
    SetMountpointZfs((Vec<u8>, Vec<u8>)),
    /// Unmount a ZFS dataset.
    UnmountZfs(Vec<u8>),
    /// Query btrfs qgroup usage for a subvolume path (`btrfs qgroup show -e
    /// --raw -f <path>`). Returns a `BtrfsQgroupUsage((excl, rfer))` response
    /// on success, or `Error("quota disabled")` when qgroups aren't enabled
    /// on the parent filesystem so the caller can degrade gracefully.
    ///
    /// Added in Milestone 4 (2026-06-02) for the bench-nim phase_snap_usage
    /// column. Lives at the end of the union to preserve byte-stable
    /// selectors for earlier variants.
    QgroupShowBtrfs(Vec<u8>),
    /// Query ZFS snapshot disk usage (`zfs list -t snapshot <pool>/<ds>@<label>
    /// -H -p -o used,referenced`). Returns a `ZfsSnapshotUsage((used, referenced))`
    /// response. Routed through the daemon (which runs as root) because the
    /// in-sandbox user lacks ZFS-delegated perms to query snapshots directly;
    /// `zfs list` from inside the sandbox returns "no datasets available".
    ///
    /// Added 2026-06-02 (Issue 3 of bench-followup-bugs) — same shape as
    /// `QgroupShowBtrfs`. Lives at the end of the union to preserve
    /// byte-stable selectors for earlier variants.
    ZfsListSnapshot(Vec<u8>),
    /// Register a single-use `decision_token` in the daemon's in-memory
    /// capability table (Sudo-Broker M7). The broker, after policy + human
    /// approval, calls this to bind a token to (canonical command, requested
    /// identity); a later `RunElevated` carrying the same token is validated
    /// and the token consumed. Resolves Open Question 2 (capability table, no
    /// shared secret). Lives at the end of the union to preserve byte-stable
    /// selectors for earlier variants.
    RegisterDecisionToken(DecisionTokenRegistration),
    /// Run an approved privileged command as the requested identity (root by
    /// default) WITHOUT the privilege-drop step, reusing the same PTY modes +
    /// session-socket signal/resize/exit relay as `LaunchAgentfsSandbox`. The
    /// daemon authorizes via the broker-minted single-use `decision_token`
    /// (NOT raw peer uid), so the broker — not the daemon — owns sudo policy.
    /// Added in Sudo-Broker M7. Lives at the end of the union to preserve
    /// byte-stable selectors for earlier variants.
    RunElevated(RunElevatedRequest),
    /// macOS-only: perform the reboot-free `fskitd` reset (Task-Resource-
    /// Management M0 / FsKit-Resource-Management.md §3.4–§3.5). The root daemon
    /// detects phantom `livefsd` registrations + `fskitd` descriptor exhaustion,
    /// refuses if a live `AgentHarborFS` mount is present, then `killall fskitd`,
    /// clears the stale `livefsd` registry while it is down, and reclaims the
    /// now-unpinned cache attachments. `force` bypasses the warranted-gate (it
    /// still refuses over a live mount). Reuses `Response::Success`/`Error`.
    /// Lives at the end of the union to preserve byte-stable selectors for
    /// earlier variants.
    ResetFskit(ResetFskitRequest),
    /// Validate that the daemon policy allows privileged operations on the
    /// supplied ZFS dataset, without creating or destroying any ZFS state.
    ///
    /// Added for ZFS provider auto-detection. Lives at the end of the union to
    /// preserve byte-stable selectors for earlier variants.
    ValidateZfsDataset(Vec<u8>),
    /// macOS-only: recover a WEDGED AgentFS FSKit stack — the case `ResetFskit`
    /// deliberately refuses (it will not touch a live mount). When the
    /// `AgentFSKitExtension` deadlocks, its mounts hang unkillably and `fskitd`
    /// keeps death-monitoring the hung extension, so the only reboot-free
    /// recovery is: `killall AgentFSKitExtension` (unblocks the stuck in-kernel
    /// syscalls — fskitd then clears the registration), force-unmount every
    /// live `AgentHarborFS` mount + detach its device, then run the standard
    /// `fskitd` reset. Needs root, so it lives in the daemon to keep dev
    /// recovery sudo-free. Reuses `Response::Success`/`Error`. Lives at the end
    /// of the union to preserve byte-stable selectors for earlier variants.
    RecoverAgentfsWedge(RecoverAgentfsWedgeRequest),
}

#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
#[ssz(enum_behaviour = "union")]
pub enum Response {
    Success(Vec<u8>),               // empty vec for success
    SuccessWithMountpoint(Vec<u8>), // mountpoint
    SuccessWithPath(Vec<u8>),       // path
    SuccessWithList(Vec<u8>),       // JSON-encoded list
    Error(Vec<u8>),                 // message
    AgentfsFuseStatus(AgentfsFuseStatusData),
    AgentfsInterposeStatus(AgentfsInterposeStatusData),
    AgentfsLaunchResult(MacosLaunchResult),
    /// Result of `Request::QgroupShowBtrfs`: tuple of (`excl`, `referenced`)
    /// byte counts from the matching qgroup row. Added in Milestone 4
    /// (2026-06-02) — placed at the end of the union to preserve byte-stable
    /// selectors for earlier variants.
    BtrfsQgroupUsage((u64, u64)),
    /// Result of `Request::ZfsListSnapshot`: tuple of (`used`, `referenced`)
    /// byte counts parsed from `zfs list -p -o used,referenced`. Added
    /// 2026-06-02 (Issue 3 of bench-followup-bugs) — placed at the end of
    /// the union to preserve byte-stable selectors for earlier variants.
    ZfsSnapshotUsage((u64, u64)),
    /// Result of `Request::RunElevated` (Sudo-Broker M7). The spawn outcome:
    /// the child is launched and (when a `session_socket` is provided) its
    /// stdio/exit are relayed over that socket, exactly like
    /// `AgentfsLaunchResult`. Lives at the end of the union to preserve
    /// byte-stable selectors for earlier variants.
    ElevatedResult(ElevatedResult),
}

/// Registration of a single-use `decision_token` for a later `RunElevated`
/// (Sudo-Broker M7). The broker mints the token after policy + approval and
/// binds it to the canonical command and requested identity; the daemon stores
/// it and validates+consumes it when the matching `RunElevated` arrives.
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
pub struct DecisionTokenRegistration {
    /// Opaque single-use token bytes (broker-generated random nonce).
    pub decision_token: Vec<u8>,
    /// Canonical command string the token authorizes (the daemon binds the
    /// token to it so a stray `RunElevated` with a different command is
    /// refused). UTF-8 bytes.
    pub canonical_command: Vec<u8>,
    /// Target identity the token authorizes.
    pub run_as_uid: u32,
    pub run_as_gid: u32,
}

/// Request to run an approved privileged command (Sudo-Broker M7). Mirrors
/// `MacosLaunchRequest` minus the seatbelt/chroot fields — there is no
/// privilege-drop sandboxing here; the command runs *elevated* as the requested
/// identity. Authorization is by the single-use `decision_token`, not peer uid.
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
pub struct RunElevatedRequest {
    /// argv (program + args), each entry is UTF-8 bytes.
    pub argv: Vec<Vec<u8>>,
    /// Environment variables as (key, value) UTF-8 byte pairs.
    pub env: Vec<(Vec<u8>, Vec<u8>)>,
    /// Working directory to run in.
    pub workdir: Vec<u8>,
    /// Target identity (0 = root).
    pub run_as_uid: u32,
    pub run_as_gid: u32,
    /// Opaque, single-use decision token minted by the broker after policy +
    /// approval. The daemon validates it against the capability table and
    /// consumes it.
    pub decision_token: Vec<u8>,
    /// Canonical command string. Must match the registered token's binding.
    pub canonical_command: Vec<u8>,
    /// Stdio mode: 1=FDs via SCM_RIGHTS, 2=daemon PTY, 3=client PTY slave via
    /// SCM_RIGHTS (preferred).
    pub stdio_mode: u8,
    /// Number of fds attached (3 for mode 1, 1 for mode 3).
    pub fd_count: u8,
    /// Optional session socket path for the signal/resize/exit control plane.
    pub session_socket: Vec<u8>,
}

/// Result of a daemon-run elevated command (Sudo-Broker M7).
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
pub struct ElevatedResult {
    /// Spawn status: 0 on success (the child was launched; its exit status is
    /// relayed over the session socket as `ExitStatus`).
    pub status: u32,
    /// Stdio mode actually used by the daemon.
    pub stdio_mode: u8,
}

/// Request to perform the reboot-free `fskitd` reset (Task-Resource-Management
/// M0). Carries a single `force` flag; when set, the daemon resets even without
/// detected phantoms/exhaustion (it still refuses over a live `AgentHarborFS`
/// mount).
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
pub struct ResetFskitRequest {
    /// When true, reset even if no phantoms/exhaustion are detected. The
    /// live-mount safety gate still applies.
    pub force: bool,
}

/// Request payload for [`Request::RecoverAgentfsWedge`]. Currently carries no
/// options — recovery is unconditional and always forced (it is the escalation
/// used precisely when the stack is wedged). A struct (rather than a bare
/// variant) keeps room for future knobs without breaking the SSZ union layout.
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
pub struct RecoverAgentfsWedgeRequest {}

/// macOS privileged launch request (trampoline).
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
pub struct MacosLaunchRequest {
    /// argv (program + args), each entry is UTF-8 bytes.
    pub argv: Vec<Vec<u8>>,
    /// Environment variables as (key, value) UTF-8 byte pairs.
    pub env: Vec<(Vec<u8>, Vec<u8>)>,
    /// Working directory inside the (optional) chroot.
    pub workdir: Vec<u8>,
    /// Chroot root path; empty means no chroot.
    pub chroot: Vec<u8>,
    /// UID/GID to drop to before exec.
    pub uid: u32,
    pub gid: u32,
    /// Seatbelt: paths allowed for read/write/exec.
    pub allow_read: Vec<Vec<u8>>,
    pub allow_write: Vec<Vec<u8>>,
    pub allow_exec: Vec<Vec<u8>>,
    /// Seatbelt: paths to explicitly deny reading (blacklist for sensitive dirs).
    /// Deny rules are applied after allow rules, so they take precedence.
    pub deny_read: Vec<Vec<u8>>,
    /// Seatbelt: AF_UNIX sockets allowed.
    pub allow_unix_sockets: Vec<Vec<u8>>,
    /// Seatbelt: network egress allowed.
    pub allow_network: bool,
    /// Seatbelt: allow data mmaps.
    pub allow_file_map: bool,
    /// Seatbelt: mmap exec policy (0=Allow,1=DenyWithAllowlist,2=Deny).
    pub mmap_exec_policy: u8,
    /// Seatbelt: exec mmap allowlist (when policy==1).
    pub mmap_exec_allowlist: Vec<Vec<u8>>,
    /// Seatbelt: harden process info (deny process-info globally, allow self).
    pub harden_process: bool,
    /// Whether to apply seatbelt at all (testing-only escape hatch).
    pub apply_seatbelt: bool,
    /// Optional session socket path for PTY/control plane.
    pub session_socket: Vec<u8>,
    /// Stdio mode: 0=inherit daemon stdio, 1=pass 3 fds, 2=single PTY slave.
    pub stdio_mode: u8,
    /// Number of fds attached (for mode 1) or 1 for PTY.
    pub fd_count: u8,
    /// Whether to enter the provided chroot (testing-only escape hatch).
    pub apply_chroot: bool,
}

/// Result of a daemon-launched macOS sandbox process.
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
pub struct MacosLaunchResult {
    /// Exit status of the child process.
    pub status: u32,
    /// Captured stdout bytes.
    pub stdout: Vec<u8>,
    /// Captured stderr bytes.
    pub stderr: Vec<u8>,
    /// Stdio mode used by the daemon.
    pub stdio_mode: u8,
}

#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
pub struct AgentfsFuseMountRequest {
    pub mount_point: Vec<u8>,
    pub uid: u32,
    pub gid: u32,
    pub allow_other: bool,
    pub allow_root: bool,
    pub auto_unmount: bool,
    pub writeback_cache: bool,
    pub mount_timeout_ms: u32,
    pub backstore: AgentfsFuseBackstore,
    /// Overlay materialization mode for branch creation.
    /// See AgentFS.md §Overlay Materialization Modes for semantics.
    pub materialization_mode: AgentfsMaterializationMode,
}

/// Overlay materialization mode for branch creation.
///
/// Controls whether the entire lower layer is materialized at branch creation time.
/// See [AgentFS.md §Overlay Materialization Modes] for detailed semantics.
///
/// The earlier `CloneEager` variant was folded into `Eager` — `Eager`
/// now uses reflink/clonefile/block-clone when the backstore filesystem
/// supports it and falls back to byte-copy otherwise.
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
#[ssz(enum_behaviour = "union")]
pub enum AgentfsMaterializationMode {
    /// Lazy mode: files remain in lower layer until first write. O(1) branch creation.
    Lazy(Vec<u8>),
    /// Eager mode: copy every file from lower to upper at branch
    /// creation; uses reflink when the backstore filesystem supports
    /// it, otherwise byte-copy.
    Eager(Vec<u8>),
}

impl Default for AgentfsMaterializationMode {
    fn default() -> Self {
        Self::Lazy(vec![])
    }
}

impl AgentfsMaterializationMode {
    /// Create a Lazy materialization mode (files remain in lower layer until first write).
    #[allow(dead_code)] // Used by daemonctl and test harness
    pub fn lazy() -> Self {
        Self::Lazy(vec![])
    }

    /// Create an Eager materialization mode (copy all files at branch
    /// creation, using reflink when available).
    #[allow(dead_code)] // Used by daemonctl and test harness
    pub fn eager() -> Self {
        Self::Eager(vec![])
    }

    /// Convert to CLI argument string for passing to agentfs-fuse-host.
    pub fn to_cli_arg(&self) -> &'static str {
        match self {
            Self::Lazy(_) => "lazy",
            Self::Eager(_) => "eager",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
#[ssz(enum_behaviour = "union")]
pub enum AgentfsFuseBackstore {
    InMemory(Vec<u8>),
    HostFs(AgentfsHostFsBackstore),
    RamDisk(AgentfsRamDiskBackstore),
}

impl Default for AgentfsFuseBackstore {
    fn default() -> Self {
        Self::InMemory(vec![])
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
pub struct AgentfsHostFsBackstore {
    pub root: Vec<u8>,
    pub prefer_native_snapshots: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
pub struct AgentfsRamDiskBackstore {
    pub size_mb: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
pub struct AgentfsFuseStatusData {
    pub state: u8,
    pub mount_point: Vec<u8>,
    pub pid: u64,
    pub restart_count: u32,
    pub log_path: Vec<u8>,
    pub runtime_dir: Vec<u8>,
    pub last_error: Vec<u8>,
    pub backstore: AgentfsFuseBackstore,
}

#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
pub struct AgentfsInterposeMountRequest {
    pub repo_root: Vec<u8>,
    pub uid: u32,
    pub gid: u32,
    pub mount_timeout_ms: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode, Default)]
pub struct AgentfsInterposeMountHints {
    pub socket_path: Vec<u8>,
    pub runtime_dir: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
pub struct AgentfsInterposeStatusData {
    pub state: u8,
    pub socket_path: Vec<u8>,
    pub pid: u64,
    pub restart_count: u32,
    pub log_path: Vec<u8>,
    pub runtime_dir: Vec<u8>,
    pub last_error: Vec<u8>,
    pub repo_root: Vec<u8>,
    /// Host path to the HostFs backstore upper layer created for this
    /// session.  The sandbox bind-mounts this over the application's
    /// workspace path so writes the daemon performs at
    /// `backstore_root/<vfs_path>` are kernel-visible to the
    /// interposed process at `workspace/<vfs_path>` while staying
    /// invisible on the host.  See AgentFS.md §"Interpose Mode
    /// Critical Requirements" for the isolation contract.
    pub backstore_root: Vec<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentfsFuseState {
    Unknown = 0,
    Starting = 1,
    Running = 2,
    BackingOff = 3,
    Unmounted = 4,
    Failed = 5,
}

impl AgentfsFuseState {
    pub fn as_code(self) -> u8 {
        self as u8
    }

    pub fn from_code(code: u8) -> Self {
        match code {
            1 => AgentfsFuseState::Starting,
            2 => AgentfsFuseState::Running,
            3 => AgentfsFuseState::BackingOff,
            4 => AgentfsFuseState::Unmounted,
            5 => AgentfsFuseState::Failed,
            _ => AgentfsFuseState::Unknown,
        }
    }
}

// Constructors for SSZ union variants (convert String to Vec<u8>)
#[allow(dead_code)]
impl Request {
    pub fn ping() -> Self {
        Self::Ping(vec![])
    }

    pub fn list_zfs_snapshots(dataset: String) -> Self {
        Self::ListZfsSnapshots(dataset.into_bytes())
    }

    pub fn clone_zfs(snapshot: String, clone: String) -> Self {
        Self::CloneZfs((snapshot.into_bytes(), clone.into_bytes()))
    }

    pub fn snapshot_zfs(source: String, snapshot: String) -> Self {
        Self::SnapshotZfs((source.into_bytes(), snapshot.into_bytes()))
    }

    pub fn delete_zfs(target: String) -> Self {
        Self::DeleteZfs(target.into_bytes())
    }

    pub fn clone_btrfs(source: String, destination: String) -> Self {
        Self::CloneBtrfs((source.into_bytes(), destination.into_bytes()))
    }

    pub fn snapshot_btrfs(source: String, destination: String) -> Self {
        Self::SnapshotBtrfs((source.into_bytes(), destination.into_bytes()))
    }

    pub fn delete_btrfs(target: String) -> Self {
        Self::DeleteBtrfs(target.into_bytes())
    }

    pub fn mount_agentfs_fuse(request: AgentfsFuseMountRequest) -> Self {
        Self::MountAgentfsFuse(request)
    }

    pub fn unmount_agentfs_fuse() -> Self {
        Self::UnmountAgentfsFuse(vec![])
    }

    pub fn status_agentfs_fuse() -> Self {
        Self::StatusAgentfsFuse(vec![])
    }

    pub fn mount_agentfs_interpose(request: AgentfsInterposeMountRequest) -> Self {
        Self::MountAgentfsInterpose(request)
    }

    pub fn mount_agentfs_interpose_with_hints(
        request: AgentfsInterposeMountRequest,
        hints: AgentfsInterposeMountHints,
    ) -> Self {
        Self::MountAgentfsInterposeWithHints((request, hints))
    }

    pub fn unmount_agentfs_interpose() -> Self {
        Self::UnmountAgentfsInterpose(vec![])
    }

    pub fn status_agentfs_interpose() -> Self {
        Self::StatusAgentfsInterpose(vec![])
    }

    /// Create a request to set the mountpoint on a ZFS dataset and mount it.
    /// This handles legacy mountpoint cases where the clone inherits `mountpoint=legacy`.
    pub fn set_mountpoint_zfs(dataset: String, mountpoint: String) -> Self {
        Self::SetMountpointZfs((dataset.into_bytes(), mountpoint.into_bytes()))
    }

    /// Create a request to unmount a ZFS dataset.
    pub fn unmount_zfs(dataset: String) -> Self {
        Self::UnmountZfs(dataset.into_bytes())
    }

    /// Create a request to query btrfs qgroup usage for a subvolume path.
    pub fn qgroup_show_btrfs(path: String) -> Self {
        Self::QgroupShowBtrfs(path.into_bytes())
    }

    /// Create a request to query ZFS snapshot usage by snapshot id
    /// (`<pool>/<ds>@<label>`).
    pub fn zfs_list_snapshot(snapshot_id: String) -> Self {
        Self::ZfsListSnapshot(snapshot_id.into_bytes())
    }
    /// Create a request for the reboot-free `fskitd` reset (Task-Resource-
    /// Management M0). `force` bypasses the warranted-gate; the live-mount
    /// safety gate still applies.
    pub fn reset_fskit(force: bool) -> Self {
        Self::ResetFskit(ResetFskitRequest { force })
    }

    /// Create a request to validate that ZFS dataset operations are allowed.
    pub fn validate_zfs_dataset(dataset: String) -> Self {
        Self::ValidateZfsDataset(dataset.into_bytes())
    }

    /// Create a request to recover a wedged AgentFS FSKit stack (kill the hung
    /// extension, force-unmount live AgentHarborFS mounts, reset fskitd).
    pub fn recover_agentfs_wedge() -> Self {
        Self::RecoverAgentfsWedge(RecoverAgentfsWedgeRequest {})
    }
}

impl Response {
    pub fn success() -> Self {
        Self::Success(vec![])
    }

    pub fn success_with_mountpoint(mountpoint: String) -> Self {
        Self::SuccessWithMountpoint(mountpoint.into_bytes())
    }

    pub fn success_with_path(path: String) -> Self {
        Self::SuccessWithPath(path.into_bytes())
    }

    pub fn success_with_list(list: String) -> Self {
        Self::SuccessWithList(list.into_bytes())
    }

    pub fn error(message: String) -> Self {
        Self::Error(message.into_bytes())
    }

    pub fn agentfs_fuse_status(status: AgentfsFuseStatusData) -> Self {
        Self::AgentfsFuseStatus(status)
    }

    pub fn agentfs_interpose_status(status: AgentfsInterposeStatusData) -> Self {
        Self::AgentfsInterposeStatus(status)
    }

    pub fn btrfs_qgroup_usage(excl: u64, referenced: u64) -> Self {
        Self::BtrfsQgroupUsage((excl, referenced))
    }

    pub fn zfs_snapshot_usage(used: u64, referenced: u64) -> Self {
        Self::ZfsSnapshotUsage((used, referenced))
    }

    pub fn elevated_result(result: ElevatedResult) -> Self {
        Self::ElevatedResult(result)
    }
}
