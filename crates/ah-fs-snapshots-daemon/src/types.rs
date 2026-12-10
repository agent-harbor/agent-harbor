// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use ssz_derive::{Decode, Encode};

// SSZ Union-based request/response types for type-safe daemon communication
// Using Vec<u8> for strings as SSZ supports variable-length byte vectors

#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
#[ssz(enum_behaviour = "union")]
pub enum Request {
    Ping(Vec<u8>),             // empty vec for ping
    ListZfsSnapshots(Vec<u8>), // dataset
    // Legacy ZFS mutation selectors remain decodable for wire compatibility,
    // but the daemon rejects them because they carry no durable AH identity.
    CloneZfs((Vec<u8>, Vec<u8>)),      // (snapshot, clone)
    SnapshotZfs((Vec<u8>, Vec<u8>)),   // (source, snapshot)
    DeleteZfs(Vec<u8>),                // target
    CloneBtrfs((Vec<u8>, Vec<u8>)),    // (source, destination)
    SnapshotBtrfs((Vec<u8>, Vec<u8>)), // (source, destination)
    DeleteBtrfs(Vec<u8>),              // target
    MountAgentHarborFsFuse(AgentHarborFsFuseMountRequest),
    UnmountAgentHarborFsFuse(Vec<u8>),
    StatusAgentHarborFsFuse(Vec<u8>),
    MountAgentHarborFsInterpose(AgentHarborFsInterposeMountRequest),
    UnmountAgentHarborFsInterpose(Vec<u8>),
    StatusAgentHarborFsInterpose(Vec<u8>),
    MountAgentHarborFsInterposeWithHints(
        (
            AgentHarborFsInterposeMountRequest,
            AgentHarborFsInterposeMountHints,
        ),
    ),
    /// macOS-only: launch a sandboxed process via the privileged daemon trampoline.
    LaunchAgentHarborFsSandbox(MacosLaunchRequest),
    /// Legacy unowned mountpoint mutation. Retained only to decode selector 16;
    /// the daemon rejects it.
    SetMountpointZfs((Vec<u8>, Vec<u8>)),
    /// Legacy unowned unmount. Retained only to decode selector 17; the daemon
    /// rejects it.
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
    /// session-socket signal/resize/exit relay as `LaunchAgentHarborFsSandbox`. The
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
    /// macOS-only: recover a WEDGED AgentHarborFS FSKit stack — the case `ResetFskit`
    /// deliberately refuses (it will not touch a live mount). When the
    /// `AgentHarborFSKitExtension` deadlocks, its mounts hang unkillably and `fskitd`
    /// keeps death-monitoring the hung extension, so the only reboot-free
    /// recovery is: `killall AgentHarborFSKitExtension` (unblocks the stuck in-kernel
    /// syscalls — fskitd then clears the registration), force-unmount every
    /// live `AgentHarborFS` mount + detach its device, then run the standard
    /// `fskitd` reset. Needs root, so it lives in the daemon to keep dev
    /// recovery sudo-free. Reuses `Response::Success`/`Error`. Lives at the end
    /// of the union to preserve byte-stable selectors for earlier variants.
    RecoverAgentHarborFsWedge(RecoverAgentHarborFsWedgeRequest),
    /// Create a ZFS snapshot with AH ownership and lease properties applied by
    /// the same `zfs snapshot` command. Appended to preserve existing union
    /// selectors.
    SnapshotZfsOwned((Vec<u8>, Vec<u8>, ZfsResourceIdentity)),
    /// Create a ZFS clone with AH ownership and lease properties applied by
    /// the same `zfs clone` command. Appended to preserve existing selectors.
    CloneZfsOwned((Vec<u8>, Vec<u8>, ZfsResourceIdentity)),
    /// Delete a ZFS resource only after its locally-set AH ownership and
    /// lifecycle properties match this policy. Appended for selector stability.
    DeleteZfsOwned((Vec<u8>, ZfsResourcePolicy)),
    /// Unmount a ZFS resource only after the same fail-closed ownership check
    /// used by [`Request::DeleteZfsOwned`].
    UnmountZfsOwned((Vec<u8>, ZfsResourcePolicy)),
    /// Validate both the dataset allowlist and support for the owned-ZFS
    /// mutation protocol without changing filesystem state. Clients use this
    /// selector to reject older daemons that can answer `Ping` and
    /// `ValidateZfsDataset` but cannot decode the owned mutation selectors.
    ValidateZfsOwnedProtocol(Vec<u8>),
    /// Create and mount a child ZFS filesystem with AH ownership and lease
    /// properties applied by the allocating command. The daemon derives the
    /// mountpoint from the configured parent dataset and returns it to the
    /// caller. Appended to preserve all existing union selectors.
    CreateZfsOwned((Vec<u8>, ZfsResourceIdentity)),
    /// Validate support for [`Request::CreateZfsOwned`] and the dataset
    /// allowlist without allocating anything. This separate selector lets
    /// callers reject daemons that support the earlier owned snapshot/clone
    /// protocol but predate owned child-filesystem creation.
    ValidateZfsOwnedCreateProtocol(Vec<u8>),
    /// Renew the lease on an exact owned ZFS closure. The daemon validates
    /// every target before changing any property and serializes renewal with
    /// owned deletion, so teardown cannot race an expiry-only renewal.
    /// Appended to preserve all existing union selectors.
    RenewZfsLease(ZfsLeaseRenewalRequest),
    /// Delete a production workspace resource only when its complete stable
    /// identity matches. Appended so the older owned-delete payload remains
    /// wire compatible.
    DeleteZfsExact((Vec<u8>, ZfsExactResourcePolicy)),
    /// Unmount under the same exact production authority as
    /// [`Request::DeleteZfsExact`].
    UnmountZfsExact((Vec<u8>, ZfsExactResourcePolicy)),
    /// Confirm that an exact production ZFS target is absent without issuing a
    /// mutation. Cleanup uses this list-back before committing terminal state;
    /// the selector is appended to preserve every existing discriminant.
    ConfirmZfsAbsentExact((Vec<u8>, ZfsExactResourcePolicy)),
    /// Make an exact production workspace clone deletable without touching
    /// a branch that depends on it (WA3b D1, `specs/CLI/snapshot.md` §
    /// `delete`): when a snapshot of the clone has dependent clones, promote
    /// the dependent clone of the newest such snapshot (`zfs promote`), so
    /// the snapshots it needs move to it, and charge the clone's own origin
    /// snapshot to it when the promoted clone now depends on that. Authorized
    /// like [`Request::DeleteZfsExact`] on the clone; the promoted clone must
    /// be an AH workspace clone of the same owner. Answers
    /// [`Response::SuccessWithList`] with a JSON [`ZfsCloneTeardownPlan`].
    /// Appended to preserve every existing selector.
    PrepareZfsCloneTeardownExact((Vec<u8>, ZfsExactResourcePolicy)),
}

/// What [`Request::PrepareZfsCloneTeardownExact`] did, and what the clone's
/// teardown must delete besides the closure its cleanup token names.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ZfsCloneTeardownPlan {
    /// The dependent clone that was promoted, if one was.
    pub promoted: Option<String>,
    /// Snapshots of the clone that carried its exact identity and that
    /// nothing depended on, which the daemon deleted before any promote (a
    /// branch that was itself promoted holds its former origin snapshot as
    /// one). Reported so the teardown can confirm them absent.
    pub own_snapshots: Vec<String>,
    /// The clone's current origin when it carries the clone's exact identity
    /// and is not the one its cleanup token names: deleted after the clone.
    /// A promoted branch's origin is the one charged to it by the promote.
    pub origin: Option<String>,
    /// Retained (`retained-snapshot`) snapshots of the clone that nothing
    /// depends on and that the promote would move. Nothing was promoted:
    /// the teardown deletes them through their own obligations, as it does
    /// every retained snapshot of a clone it deletes, and asks again.
    #[serde(default)]
    pub retained_first: Vec<String>,
    /// Snapshots the promote moved to the promoted clone and charged to the
    /// promoted branch: retained snapshots a branch still depends on, and
    /// snapshots charged to the deleted branch. Each now carries the
    /// promoted branch's identity, lifecycle `ephemeral-workspace` and
    /// [`ZFS_CHARGED_FROM_PROPERTY`] naming its former owner.
    #[serde(default)]
    pub charged: Vec<String>,
}

/// The ZFS property a promote stamps on a snapshot it charges to the
/// promoted branch: the `branch/lease-id` it was charged from. An exact
/// delete or absence check by that former owner then finds the snapshot no
/// longer its own, instead of failing on the changed identity.
pub const ZFS_CHARGED_FROM_PROPERTY: &str = "ah:charged-from";

/// Durable AH identity stamped atomically onto a ZFS filesystem, snapshot, or
/// clone.
///
/// Related resources in one temporary workspace carry correlated values so
/// inventory can reconstruct their teardown closure after creator death.
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
pub struct ZfsResourceIdentity {
    /// AH deployment owner (`ah:owner`).
    pub owner: Vec<u8>,
    /// Owning local branch/session identity (`ah:branch`).
    pub branch: Vec<u8>,
    /// Stable identity shared by the snapshot and clone (`ah:lease-id`).
    pub lease_id: Vec<u8>,
    /// Unix epoch second through which an intent-less create is protected.
    pub lease_expires_epoch: u64,
    /// Explicit lifecycle/purpose (`ah:lifecycle`). This is deliberately a
    /// byte string so the daemon can reject empty, unknown, and unsafe values
    /// before it invokes `zfs`; do not infer lifecycle from a dataset name.
    pub lifecycle: Vec<u8>,
}

/// Minimum authority required for a destructive operation on an AH ZFS
/// resource. The daemon additionally requires complete, locally-set branch and
/// lease properties on the target before it executes the operation.
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
pub struct ZfsResourcePolicy {
    /// Expected AH deployment owner (`ah:owner`).
    pub owner: Vec<u8>,
    /// Expected explicit lifecycle (`ah:lifecycle`).
    pub lifecycle: Vec<u8>,
}

/// Exact stable authority for production workspace teardown. Lease expiry is
/// deliberately omitted because concurrent renewal may extend it; the daemon
/// serializes renewal and deletion while comparing all stable identity fields.
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
pub struct ZfsExactResourcePolicy {
    pub owner: Vec<u8>,
    pub branch: Vec<u8>,
    pub lease_id: Vec<u8>,
    pub lifecycle: Vec<u8>,
}

/// Exact authority for renewing an ephemeral ZFS workspace lease.
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
pub struct ZfsLeaseRenewalRequest {
    /// One clone, or a clone plus its private origin snapshot.
    pub targets: Vec<Vec<u8>>,
    /// Expected complete stable identity. `lease_expires_epoch` is the new
    /// deadline; all other fields must already match every target locally.
    pub identity: ZfsResourceIdentity,
}

/// ZFS user property that classifies an AH resource's deletion lifecycle.
pub const ZFS_LIFECYCLE_PROPERTY: &str = "ah:lifecycle";
/// A temporary workspace snapshot/clone closure. These resources may be
/// reclaimed after their lease and normal GC safety checks expire.
pub const ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE: &str = "ephemeral-workspace";
/// A user-visible `SnapshotRef` time-travel snapshot. It is retained unless
/// the caller explicitly opts into session-snapshot cleanup.
pub const ZFS_LIFECYCLE_RETAINED_SNAPSHOT: &str = "retained-snapshot";

#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
#[ssz(enum_behaviour = "union")]
pub enum Response {
    Success(Vec<u8>),               // empty vec for success
    SuccessWithMountpoint(Vec<u8>), // mountpoint
    SuccessWithPath(Vec<u8>),       // path
    SuccessWithList(Vec<u8>),       // JSON-encoded list
    Error(Vec<u8>),                 // message
    AgentHarborFsFuseStatus(AgentHarborFsFuseStatusData),
    AgentHarborFsInterposeStatus(AgentHarborFsInterposeStatusData),
    AgentHarborFsLaunchResult(MacosLaunchResult),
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
    /// `AgentHarborFsLaunchResult`. Lives at the end of the union to preserve
    /// byte-stable selectors for earlier variants.
    ElevatedResult(ElevatedResult),
}

/// Registration of a single-use `decision_token` for a later `RunElevated`
/// (Sudo-Broker M7). The broker mints the token after policy + approval and
/// binds it to the canonical command and requested identity; the daemon stores
/// it and validates+consumes it when the matching `RunElevated` arrives.
///
/// `Debug` is written by hand so the token never reaches a log: see
/// [`RedactedLen`].
#[derive(Clone, PartialEq, Eq, Encode, Decode)]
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
/// identity. Authorization is by the single-use `decision_token`, bound to the
/// peer process that registered it.
///
/// `Debug` is written by hand so neither the token nor an environment value
/// reaches a log: see [`RedactedLen`] and [`EnvKeys`].
#[derive(Clone, PartialEq, Eq, Encode, Decode)]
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

/// Request payload for [`Request::RecoverAgentHarborFsWedge`]. Currently carries no
/// options — recovery is unconditional and always forced (it is the escalation
/// used precisely when the stack is wedged). A struct (rather than a bare
/// variant) keeps room for future knobs without breaking the SSZ union layout.
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
pub struct RecoverAgentHarborFsWedgeRequest {}

/// macOS privileged launch request (trampoline).
///
/// `Debug` is written by hand so no environment value (the workload's
/// environment carries its credentials) reaches a log: see [`EnvKeys`].
#[derive(Clone, PartialEq, Eq, Encode, Decode)]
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

/// Formats a secret as its length only: `<redacted, N bytes>`.
///
/// The daemon logs every request it decodes at `info` (`process_request`), and
/// a request's `Debug` is what that line prints. A decision token is a bearer
/// capability until it is consumed, and an environment value can be a
/// credential, so neither may appear in a log in any form: raw, hex, or the
/// byte list a derived `Debug` prints for a `Vec<u8>`
/// (`specs/Logging-Guidelines.md`: never log tokens or other secrets).
pub struct RedactedLen(pub usize);

impl std::fmt::Debug for RedactedLen {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "<redacted, {} bytes>", self.0)
    }
}

/// Formats an environment as its variable names only; every value is left
/// out, because any of them can be a credential.
pub struct EnvKeys<'a>(pub &'a [(Vec<u8>, Vec<u8>)]);

impl std::fmt::Debug for EnvKeys<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list()
            .entries(self.0.iter().map(|(key, _)| String::from_utf8_lossy(key)))
            .finish()
    }
}

// The three impls below destructure `self` exhaustively, so a field added to
// one of these requests fails to compile until its author decides how the
// field is printed, instead of being printed raw by default.

impl std::fmt::Debug for DecisionTokenRegistration {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self {
            decision_token,
            canonical_command,
            run_as_uid,
            run_as_gid,
        } = self;
        f.debug_struct("DecisionTokenRegistration")
            .field("decision_token", &RedactedLen(decision_token.len()))
            .field("canonical_command", canonical_command)
            .field("run_as_uid", run_as_uid)
            .field("run_as_gid", run_as_gid)
            .finish()
    }
}

impl std::fmt::Debug for RunElevatedRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self {
            argv,
            env,
            workdir,
            run_as_uid,
            run_as_gid,
            decision_token,
            canonical_command,
            stdio_mode,
            fd_count,
            session_socket,
        } = self;
        f.debug_struct("RunElevatedRequest")
            .field("argv", argv)
            .field("env_keys", &EnvKeys(env))
            .field("workdir", workdir)
            .field("run_as_uid", run_as_uid)
            .field("run_as_gid", run_as_gid)
            .field("decision_token", &RedactedLen(decision_token.len()))
            .field("canonical_command", canonical_command)
            .field("stdio_mode", stdio_mode)
            .field("fd_count", fd_count)
            .field("session_socket", session_socket)
            .finish()
    }
}

impl std::fmt::Debug for MacosLaunchRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self {
            argv,
            env,
            workdir,
            chroot,
            uid,
            gid,
            allow_read,
            allow_write,
            allow_exec,
            deny_read,
            allow_unix_sockets,
            allow_network,
            allow_file_map,
            mmap_exec_policy,
            mmap_exec_allowlist,
            harden_process,
            apply_seatbelt,
            session_socket,
            stdio_mode,
            fd_count,
            apply_chroot,
        } = self;
        f.debug_struct("MacosLaunchRequest")
            .field("argv", argv)
            .field("env_keys", &EnvKeys(env))
            .field("workdir", workdir)
            .field("chroot", chroot)
            .field("uid", uid)
            .field("gid", gid)
            .field("allow_read", allow_read)
            .field("allow_write", allow_write)
            .field("allow_exec", allow_exec)
            .field("deny_read", deny_read)
            .field("allow_unix_sockets", allow_unix_sockets)
            .field("allow_network", allow_network)
            .field("allow_file_map", allow_file_map)
            .field("mmap_exec_policy", mmap_exec_policy)
            .field("mmap_exec_allowlist", mmap_exec_allowlist)
            .field("harden_process", harden_process)
            .field("apply_seatbelt", apply_seatbelt)
            .field("session_socket", session_socket)
            .field("stdio_mode", stdio_mode)
            .field("fd_count", fd_count)
            .field("apply_chroot", apply_chroot)
            .finish()
    }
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
pub struct AgentHarborFsFuseMountRequest {
    pub mount_point: Vec<u8>,
    pub uid: u32,
    pub gid: u32,
    pub allow_other: bool,
    pub allow_root: bool,
    pub auto_unmount: bool,
    pub writeback_cache: bool,
    pub mount_timeout_ms: u32,
    pub backstore: AgentHarborFsFuseBackstore,
    /// Overlay materialization mode for branch creation.
    /// See AgentHarborFS.md §Overlay Materialization Modes for semantics.
    pub materialization_mode: AgentHarborFsMaterializationMode,
}

/// Overlay materialization mode for branch creation.
///
/// Controls whether the entire lower layer is materialized at branch creation time.
/// See [AgentHarborFS.md §Overlay Materialization Modes] for detailed semantics.
///
/// The earlier `CloneEager` variant was folded into `Eager` — `Eager`
/// now uses reflink/clonefile/block-clone when the backstore filesystem
/// supports it and falls back to byte-copy otherwise.
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
#[ssz(enum_behaviour = "union")]
pub enum AgentHarborFsMaterializationMode {
    /// Lazy mode: files remain in lower layer until first write. O(1) branch creation.
    Lazy(Vec<u8>),
    /// Eager mode: copy every file from lower to upper at branch
    /// creation; uses reflink when the backstore filesystem supports
    /// it, otherwise byte-copy.
    Eager(Vec<u8>),
}

impl Default for AgentHarborFsMaterializationMode {
    fn default() -> Self {
        Self::Lazy(vec![])
    }
}

impl AgentHarborFsMaterializationMode {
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

    /// Convert to CLI argument string for passing to agentharborfs-fuse-host.
    pub fn to_cli_arg(&self) -> &'static str {
        match self {
            Self::Lazy(_) => "lazy",
            Self::Eager(_) => "eager",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
#[ssz(enum_behaviour = "union")]
pub enum AgentHarborFsFuseBackstore {
    InMemory(Vec<u8>),
    HostFs(AgentHarborFsHostFsBackstore),
    RamDisk(AgentHarborFsRamDiskBackstore),
    /// Overlay an existing host path as the read-through lower layer, with the
    /// daemon choosing a separate per-workspace backstore for copy-up
    /// (`FsConfig::for_workspace`). `root` is the lower-layer path (the
    /// workspace), NOT the backstore — the two must differ
    /// (`config::default_backstore_root`). This is the on-demand branch-create
    /// shape: the source repo does not live inside a pre-existing mount
    /// (`specs/AgentHarborFS/AgentHarborFS.md:23`), so the host is launched
    /// with the workspace overlaid as the lower layer and branch divergence
    /// materialized into the daemon-owned backstore.
    Overlay(AgentHarborFsHostFsBackstore),
}

impl Default for AgentHarborFsFuseBackstore {
    fn default() -> Self {
        Self::InMemory(vec![])
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
pub struct AgentHarborFsHostFsBackstore {
    pub root: Vec<u8>,
    pub prefer_native_snapshots: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
pub struct AgentHarborFsRamDiskBackstore {
    pub size_mb: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
pub struct AgentHarborFsFuseStatusData {
    pub state: u8,
    pub mount_point: Vec<u8>,
    pub pid: u64,
    pub restart_count: u32,
    pub log_path: Vec<u8>,
    pub runtime_dir: Vec<u8>,
    pub last_error: Vec<u8>,
    pub backstore: AgentHarborFsFuseBackstore,
}

#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
pub struct AgentHarborFsInterposeMountRequest {
    pub repo_root: Vec<u8>,
    pub uid: u32,
    pub gid: u32,
    pub mount_timeout_ms: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode, Default)]
pub struct AgentHarborFsInterposeMountHints {
    pub socket_path: Vec<u8>,
    pub runtime_dir: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
pub struct AgentHarborFsInterposeStatusData {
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
    /// invisible on the host.  See AgentHarborFS.md §"Interpose Mode
    /// Critical Requirements" for the isolation contract.
    pub backstore_root: Vec<u8>,
    /// Host path of the branch view the daemon mounts for a store-backed
    /// session: the session's branch is served at
    /// `branch_view_root/branches/<id>/`, which the sandbox binds over the
    /// workspace (`AgentHarborFS-Persistence.md` § The interpose transport,
    /// item 2). Empty when the daemon serves no branch view.
    pub branch_view_root: Vec<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentHarborFsFuseState {
    Unknown = 0,
    Starting = 1,
    Running = 2,
    BackingOff = 3,
    Unmounted = 4,
    Failed = 5,
}

impl AgentHarborFsFuseState {
    pub fn as_code(self) -> u8 {
        self as u8
    }

    pub fn from_code(code: u8) -> Self {
        match code {
            1 => AgentHarborFsFuseState::Starting,
            2 => AgentHarborFsFuseState::Running,
            3 => AgentHarborFsFuseState::BackingOff,
            4 => AgentHarborFsFuseState::Unmounted,
            5 => AgentHarborFsFuseState::Failed,
            _ => AgentHarborFsFuseState::Unknown,
        }
    }
}

// Constructors for SSZ union variants (convert String to Vec<u8>)
#[allow(dead_code)]
impl Request {
    /// Stable, payload-free name of this request's selector.
    ///
    /// Cost logging on both sides of the daemon boundary needs to say *which*
    /// operation a duration belongs to without formatting the payload (which
    /// carries dataset names, identities, and launch arguments) into every
    /// line.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Ping(..) => "Ping",
            Self::ListZfsSnapshots(..) => "ListZfsSnapshots",
            Self::CloneZfs(..) => "CloneZfs",
            Self::SnapshotZfs(..) => "SnapshotZfs",
            Self::DeleteZfs(..) => "DeleteZfs",
            Self::CloneBtrfs(..) => "CloneBtrfs",
            Self::SnapshotBtrfs(..) => "SnapshotBtrfs",
            Self::DeleteBtrfs(..) => "DeleteBtrfs",
            Self::MountAgentHarborFsFuse(..) => "MountAgentHarborFsFuse",
            Self::UnmountAgentHarborFsFuse(..) => "UnmountAgentHarborFsFuse",
            Self::StatusAgentHarborFsFuse(..) => "StatusAgentHarborFsFuse",
            Self::MountAgentHarborFsInterpose(..) => "MountAgentHarborFsInterpose",
            Self::UnmountAgentHarborFsInterpose(..) => "UnmountAgentHarborFsInterpose",
            Self::StatusAgentHarborFsInterpose(..) => "StatusAgentHarborFsInterpose",
            Self::MountAgentHarborFsInterposeWithHints(..) => {
                "MountAgentHarborFsInterposeWithHints"
            }
            Self::LaunchAgentHarborFsSandbox(..) => "LaunchAgentHarborFsSandbox",
            Self::SetMountpointZfs(..) => "SetMountpointZfs",
            Self::UnmountZfs(..) => "UnmountZfs",
            Self::QgroupShowBtrfs(..) => "QgroupShowBtrfs",
            Self::ZfsListSnapshot(..) => "ZfsListSnapshot",
            Self::RegisterDecisionToken(..) => "RegisterDecisionToken",
            Self::RunElevated(..) => "RunElevated",
            Self::ResetFskit(..) => "ResetFskit",
            Self::ValidateZfsDataset(..) => "ValidateZfsDataset",
            Self::RecoverAgentHarborFsWedge(..) => "RecoverAgentHarborFsWedge",
            Self::SnapshotZfsOwned(..) => "SnapshotZfsOwned",
            Self::CloneZfsOwned(..) => "CloneZfsOwned",
            Self::DeleteZfsOwned(..) => "DeleteZfsOwned",
            Self::UnmountZfsOwned(..) => "UnmountZfsOwned",
            Self::ValidateZfsOwnedProtocol(..) => "ValidateZfsOwnedProtocol",
            Self::CreateZfsOwned(..) => "CreateZfsOwned",
            Self::ValidateZfsOwnedCreateProtocol(..) => "ValidateZfsOwnedCreateProtocol",
            Self::RenewZfsLease(..) => "RenewZfsLease",
            Self::DeleteZfsExact(..) => "DeleteZfsExact",
            Self::UnmountZfsExact(..) => "UnmountZfsExact",
            Self::ConfirmZfsAbsentExact(..) => "ConfirmZfsAbsentExact",
            Self::PrepareZfsCloneTeardownExact(..) => "PrepareZfsCloneTeardownExact",
        }
    }

    /// The ZFS names this request **mutates** (creates, destroys, unmounts or
    /// re-leases), or `None` for a request that changes no ZFS state.
    ///
    /// The client refuses a mutation from a process under the test harness
    /// whose targets lie outside the ZFS test pool before sending it
    /// (`ah_domain_types::test_harness`). A snapshot name without a dataset
    /// part is relative to its source, so the source alone decides it.
    pub fn zfs_mutation_targets(&self) -> Option<Vec<String>> {
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
        let with_named = |base: &[u8], other: &[u8]| {
            let mut targets = vec![text(base)];
            let other = text(other);
            if other.contains('/') || other.contains('@') {
                targets.push(other);
            }
            targets
        };
        Some(match self {
            Self::CloneZfs((snapshot, clone)) => vec![text(snapshot), text(clone)],
            Self::SnapshotZfs((source, snapshot)) => with_named(source, snapshot),
            Self::DeleteZfs(target) | Self::UnmountZfs(target) => vec![text(target)],
            Self::SetMountpointZfs((dataset, _)) => vec![text(dataset)],
            Self::SnapshotZfsOwned((source, snapshot, _)) => with_named(source, snapshot),
            Self::CloneZfsOwned((snapshot, clone, _)) => vec![text(snapshot), text(clone)],
            Self::DeleteZfsOwned((target, _))
            | Self::UnmountZfsOwned((target, _))
            | Self::DeleteZfsExact((target, _))
            | Self::UnmountZfsExact((target, _))
            | Self::PrepareZfsCloneTeardownExact((target, _)) => vec![text(target)],
            Self::CreateZfsOwned((dataset, _)) => vec![text(dataset)],
            Self::RenewZfsLease(request) => request.targets.iter().map(|t| text(t)).collect(),
            _ => return None,
        })
    }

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

    pub fn snapshot_zfs_owned(
        source: String,
        snapshot: String,
        identity: ZfsResourceIdentity,
    ) -> Self {
        Self::SnapshotZfsOwned((source.into_bytes(), snapshot.into_bytes(), identity))
    }

    pub fn clone_zfs_owned(snapshot: String, clone: String, identity: ZfsResourceIdentity) -> Self {
        Self::CloneZfsOwned((snapshot.into_bytes(), clone.into_bytes(), identity))
    }

    pub fn create_zfs_owned(dataset: String, identity: ZfsResourceIdentity) -> Self {
        Self::CreateZfsOwned((dataset.into_bytes(), identity))
    }

    /// Create a request that proves the daemon supports owned child-dataset
    /// creation and authorizes the supplied parent dataset.
    pub fn validate_zfs_owned_create_protocol(dataset: String) -> Self {
        Self::ValidateZfsOwnedCreateProtocol(dataset.into_bytes())
    }

    pub fn delete_zfs(target: String) -> Self {
        Self::DeleteZfs(target.into_bytes())
    }

    pub fn delete_zfs_owned(target: String, policy: ZfsResourcePolicy) -> Self {
        Self::DeleteZfsOwned((target.into_bytes(), policy))
    }

    pub fn unmount_zfs_owned(target: String, policy: ZfsResourcePolicy) -> Self {
        Self::UnmountZfsOwned((target.into_bytes(), policy))
    }

    pub fn renew_zfs_lease(targets: Vec<String>, identity: ZfsResourceIdentity) -> Self {
        Self::RenewZfsLease(ZfsLeaseRenewalRequest {
            targets: targets.into_iter().map(String::into_bytes).collect(),
            identity,
        })
    }

    pub fn delete_zfs_exact(target: String, policy: ZfsExactResourcePolicy) -> Self {
        Self::DeleteZfsExact((target.into_bytes(), policy))
    }

    pub fn prepare_zfs_clone_teardown_exact(clone: String, policy: ZfsExactResourcePolicy) -> Self {
        Self::PrepareZfsCloneTeardownExact((clone.into_bytes(), policy))
    }

    pub fn unmount_zfs_exact(target: String, policy: ZfsExactResourcePolicy) -> Self {
        Self::UnmountZfsExact((target.into_bytes(), policy))
    }

    pub fn confirm_zfs_absent_exact(target: String, policy: ZfsExactResourcePolicy) -> Self {
        Self::ConfirmZfsAbsentExact((target.into_bytes(), policy))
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

    pub fn mount_agentharborfs_fuse(request: AgentHarborFsFuseMountRequest) -> Self {
        Self::MountAgentHarborFsFuse(request)
    }

    /// `mount_point` selects the host to act on; an empty vector means every
    /// host (daemon shutdown / legacy callers that name no mount point).
    pub fn unmount_agentharborfs_fuse(mount_point: Vec<u8>) -> Self {
        Self::UnmountAgentHarborFsFuse(mount_point)
    }

    /// `mount_point` selects the host to report; an empty vector reports a
    /// representative live host, if any (legacy callers, `ah health`).
    pub fn status_agentharborfs_fuse(mount_point: Vec<u8>) -> Self {
        Self::StatusAgentHarborFsFuse(mount_point)
    }

    pub fn mount_agentharborfs_interpose(request: AgentHarborFsInterposeMountRequest) -> Self {
        Self::MountAgentHarborFsInterpose(request)
    }

    pub fn mount_agentharborfs_interpose_with_hints(
        request: AgentHarborFsInterposeMountRequest,
        hints: AgentHarborFsInterposeMountHints,
    ) -> Self {
        Self::MountAgentHarborFsInterposeWithHints((request, hints))
    }

    /// Unmount every interpose session (the payload names none).
    pub fn unmount_agentharborfs_interpose() -> Self {
        Self::UnmountAgentHarborFsInterpose(vec![])
    }

    /// Unmount the interpose session whose socket is `socket`. A daemon
    /// that predates addressed requests ignores the payload and unmounts
    /// its one session.
    pub fn unmount_agentharborfs_interpose_at(socket: &std::path::Path) -> Self {
        Self::UnmountAgentHarborFsInterpose(socket.to_string_lossy().into_owned().into_bytes())
    }

    /// The status of the newest interpose session (the payload names none).
    pub fn status_agentharborfs_interpose() -> Self {
        Self::StatusAgentHarborFsInterpose(vec![])
    }

    /// The status of the interpose session whose socket is `socket`.
    pub fn status_agentharborfs_interpose_at(socket: &std::path::Path) -> Self {
        Self::StatusAgentHarborFsInterpose(socket.to_string_lossy().into_owned().into_bytes())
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

    /// Create a request that proves the daemon supports owned-ZFS mutations
    /// and authorizes the supplied dataset.
    pub fn validate_zfs_owned_protocol(dataset: String) -> Self {
        Self::ValidateZfsOwnedProtocol(dataset.into_bytes())
    }

    /// Create a request to recover a wedged AgentHarborFS FSKit stack (kill the hung
    /// extension, force-unmount live AgentHarborFS mounts, reset fskitd).
    pub fn recover_agentharborfs_wedge() -> Self {
        Self::RecoverAgentHarborFsWedge(RecoverAgentHarborFsWedgeRequest {})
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

    pub fn agentharborfs_fuse_status(status: AgentHarborFsFuseStatusData) -> Self {
        Self::AgentHarborFsFuseStatus(status)
    }

    pub fn agentharborfs_interpose_status(status: AgentHarborFsInterposeStatusData) -> Self {
        Self::AgentHarborFsInterposeStatus(status)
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

/// The phrase an exact ZFS absence confirmation answers with when the target
/// is still present *and* passes the exact ownership policy — positive
/// evidence that the owned resource exists, as opposed to any other refusal.
pub const ZFS_TARGET_REMAINS_PRESENT: &str = "remains present after exact cleanup";

/// The forms in which `secret` appears in `text`: raw, hex, or as the byte
/// list a derived `Debug` prints for a `Vec<u8>` (compared with whitespace
/// removed, which also catches the pretty-printed `{:#?}` list). Empty when it
/// appears in none of them.
#[cfg(test)]
pub(crate) fn leaked_forms(text: &str, secret: &[u8]) -> Vec<&'static str> {
    let compact: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    // The list without its brackets, so a list split across lines or nested
    // in a larger one is still found.
    let byte_list: String = format!("{secret:?}")
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '[' && *c != ']')
        .collect();
    let hex_lower: String = secret.iter().map(|byte| format!("{byte:02x}")).collect();
    let hex_upper = hex_lower.to_uppercase();
    let mut forms = Vec::new();
    if text.contains(String::from_utf8_lossy(secret).as_ref()) {
        forms.push("raw");
    }
    if text.contains(&hex_lower) || text.contains(&hex_upper) {
        forms.push("hex");
    }
    if compact.contains(&byte_list) {
        forms.push("{:?} byte list");
    }
    forms
}

#[cfg(test)]
mod tests {
    use super::*;
    use ssz::{Decode, Encode};

    fn test_log() -> std::path::PathBuf {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock after UNIX_EPOCH")
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "ah-test-zfs-request-ssz-{}-{now}.log",
            std::process::id()
        ));
        std::fs::write(&path, "legacy selectors and lifecycle roundtrip\n")
            .expect("write test log");
        path
    }

    struct FailureLog<'a>(&'a std::path::Path);

    impl Drop for FailureLog<'_> {
        fn drop(&mut self) {
            if std::thread::panicking() {
                use std::io::Write as _;

                let size = std::fs::metadata(self.0).map(|meta| meta.len()).unwrap_or(0);
                let mut stderr = std::io::stderr().lock();
                let _ = writeln!(stderr, "test log: {} ({size} bytes)", self.0.display());
            }
        }
    }

    /// Request variants up through RecoverAgentHarborFsWedge predate the owned ZFS
    /// requests on the current development line. Their union selectors must
    /// remain byte-stable forever.
    #[test]
    fn request_ssz_legacy_selectors_and_lifecycle_roundtrip() {
        let log = test_log();
        let _failure_log = FailureLog(&log);
        let fuse = AgentHarborFsFuseMountRequest {
            mount_point: vec![],
            uid: 0,
            gid: 0,
            allow_other: false,
            allow_root: false,
            auto_unmount: false,
            writeback_cache: false,
            mount_timeout_ms: 0,
            backstore: AgentHarborFsFuseBackstore::InMemory(vec![]),
            materialization_mode: AgentHarborFsMaterializationMode::Lazy(vec![]),
        };
        let interpose = AgentHarborFsInterposeMountRequest {
            repo_root: vec![],
            uid: 0,
            gid: 0,
            mount_timeout_ms: 0,
        };
        let macos = MacosLaunchRequest {
            argv: vec![],
            env: vec![],
            workdir: vec![],
            chroot: vec![],
            uid: 0,
            gid: 0,
            allow_read: vec![],
            allow_write: vec![],
            allow_exec: vec![],
            deny_read: vec![],
            allow_unix_sockets: vec![],
            allow_network: false,
            allow_file_map: false,
            mmap_exec_policy: 0,
            mmap_exec_allowlist: vec![],
            harden_process: false,
            apply_seatbelt: false,
            session_socket: vec![],
            stdio_mode: 0,
            fd_count: 0,
            apply_chroot: false,
        };
        let elevated = RunElevatedRequest {
            argv: vec![],
            env: vec![],
            workdir: vec![],
            run_as_uid: 0,
            run_as_gid: 0,
            decision_token: vec![],
            canonical_command: vec![],
            stdio_mode: 0,
            fd_count: 0,
            session_socket: vec![],
        };
        // These selectors are intentionally literals, not derived from this
        // vector's position: inserting a request before an existing variant
        // must fail this compatibility test.
        let requests = vec![
            (0, Request::Ping(vec![])),
            (1, Request::ListZfsSnapshots(vec![])),
            (2, Request::CloneZfs((vec![], vec![]))),
            (3, Request::SnapshotZfs((vec![], vec![]))),
            (4, Request::DeleteZfs(vec![])),
            (5, Request::CloneBtrfs((vec![], vec![]))),
            (6, Request::SnapshotBtrfs((vec![], vec![]))),
            (7, Request::DeleteBtrfs(vec![])),
            (8, Request::MountAgentHarborFsFuse(fuse)),
            (9, Request::UnmountAgentHarborFsFuse(vec![])),
            (10, Request::StatusAgentHarborFsFuse(vec![])),
            (11, Request::MountAgentHarborFsInterpose(interpose.clone())),
            (12, Request::UnmountAgentHarborFsInterpose(vec![])),
            (13, Request::StatusAgentHarborFsInterpose(vec![])),
            (
                14,
                Request::MountAgentHarborFsInterposeWithHints((
                    interpose,
                    AgentHarborFsInterposeMountHints::default(),
                )),
            ),
            (15, Request::LaunchAgentHarborFsSandbox(macos)),
            (16, Request::SetMountpointZfs((vec![], vec![]))),
            (17, Request::UnmountZfs(vec![])),
            (18, Request::QgroupShowBtrfs(vec![])),
            (19, Request::ZfsListSnapshot(vec![])),
            (
                20,
                Request::RegisterDecisionToken(DecisionTokenRegistration {
                    decision_token: vec![],
                    canonical_command: vec![],
                    run_as_uid: 0,
                    run_as_gid: 0,
                }),
            ),
            (21, Request::RunElevated(elevated)),
            (22, Request::ResetFskit(ResetFskitRequest { force: false })),
            (23, Request::ValidateZfsDataset(vec![])),
            (24, Request::recover_agentharborfs_wedge()),
            (29, Request::ValidateZfsOwnedProtocol(vec![])),
            (31, Request::ValidateZfsOwnedCreateProtocol(vec![])),
        ];
        for (selector, request) in requests {
            let encoded = request.as_ssz_bytes();
            assert_eq!(
                encoded.first().copied(),
                Some(selector),
                "selector changed; log={}",
                log.display()
            );
            assert_eq!(
                Request::from_ssz_bytes(&encoded).expect("decode legacy request"),
                request
            );
        }
        for (lifecycle, snapshot_selector, clone_selector, delete_selector, unmount_selector) in [
            (ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE, 25, 26, 27, 28),
            (ZFS_LIFECYCLE_RETAINED_SNAPSHOT, 25, 26, 27, 28),
        ] {
            let identity = ZfsResourceIdentity {
                owner: b"ah-local".to_vec(),
                branch: b"branch".to_vec(),
                lease_id: b"lease".to_vec(),
                lease_expires_epoch: 1,
                lifecycle: lifecycle.as_bytes().to_vec(),
            };
            let requests = [
                (
                    Request::snapshot_zfs_owned(
                        "pool/work".to_string(),
                        "pool/work@snap".to_string(),
                        identity.clone(),
                    ),
                    snapshot_selector,
                ),
                (
                    Request::clone_zfs_owned(
                        "pool/work@snap".to_string(),
                        "pool/work-clone".to_string(),
                        identity,
                    ),
                    clone_selector,
                ),
                (
                    Request::delete_zfs_owned(
                        "pool/work@snap".to_string(),
                        ZfsResourcePolicy {
                            owner: b"ah-local".to_vec(),
                            lifecycle: lifecycle.as_bytes().to_vec(),
                        },
                    ),
                    delete_selector,
                ),
                (
                    Request::unmount_zfs_owned(
                        "pool/work-clone".to_string(),
                        ZfsResourcePolicy {
                            owner: b"ah-local".to_vec(),
                            lifecycle: lifecycle.as_bytes().to_vec(),
                        },
                    ),
                    unmount_selector,
                ),
            ];
            for (request, selector) in requests {
                let encoded = request.as_ssz_bytes();
                assert_eq!(
                    encoded.first().copied(),
                    Some(selector),
                    "owned selector changed; log={}",
                    log.display()
                );
                assert_eq!(
                    Request::from_ssz_bytes(&encoded).expect("decode owned request"),
                    request
                );
            }
        }
        let create = Request::create_zfs_owned(
            "pool/work/child".to_string(),
            ZfsResourceIdentity {
                owner: b"ah-local".to_vec(),
                branch: b"branch".to_vec(),
                lease_id: b"lease".to_vec(),
                lease_expires_epoch: 1,
                lifecycle: ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE.as_bytes().to_vec(),
            },
        );
        let encoded = create.as_ssz_bytes();
        assert_eq!(
            encoded.first().copied(),
            Some(30),
            "owned create selector changed; log={}",
            log.display()
        );
        assert_eq!(
            Request::from_ssz_bytes(&encoded).expect("decode owned create request"),
            create
        );

        let renew = Request::renew_zfs_lease(
            vec!["pool/work-clone".to_string()],
            ZfsResourceIdentity {
                owner: b"ah-local".to_vec(),
                branch: b"branch".to_vec(),
                lease_id: b"lease".to_vec(),
                lease_expires_epoch: 2,
                lifecycle: ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE.as_bytes().to_vec(),
            },
        );
        let encoded = renew.as_ssz_bytes();
        assert_eq!(
            encoded.first().copied(),
            Some(32),
            "lease-renewal selector changed; log={}",
            log.display()
        );
        assert_eq!(
            Request::from_ssz_bytes(&encoded).expect("decode lease renewal request"),
            renew
        );

        let exact = ZfsExactResourcePolicy {
            owner: b"ah-local".to_vec(),
            branch: b"branch".to_vec(),
            lease_id: b"lease".to_vec(),
            lifecycle: ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE.as_bytes().to_vec(),
        };
        for (request, selector) in [
            (
                Request::delete_zfs_exact("pool/work-clone".to_string(), exact.clone()),
                33,
            ),
            (
                Request::unmount_zfs_exact("pool/work-clone".to_string(), exact),
                34,
            ),
        ] {
            let encoded = request.as_ssz_bytes();
            assert_eq!(
                encoded.first().copied(),
                Some(selector),
                "exact-cleanup selector changed; log={}",
                log.display()
            );
            assert_eq!(
                Request::from_ssz_bytes(&encoded).expect("decode exact cleanup request"),
                request
            );
        }

        let confirm = Request::confirm_zfs_absent_exact(
            "pool/work-clone".to_string(),
            ZfsExactResourcePolicy {
                owner: b"ah-local".to_vec(),
                branch: b"branch".to_vec(),
                lease_id: b"lease".to_vec(),
                lifecycle: ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE.as_bytes().to_vec(),
            },
        );
        let encoded = confirm.as_ssz_bytes();
        assert_eq!(
            encoded.first().copied(),
            Some(35),
            "exact-absence selector changed; log={}",
            log.display()
        );
        assert_eq!(
            Request::from_ssz_bytes(&encoded).expect("decode exact absence request"),
            confirm
        );
    }

    /// A decision token and the values of an environment never appear in a
    /// request's `Debug`, which is the form the daemon logs every request in
    /// (`process_request`), compact or pretty; the token's length, the
    /// variable names and the request kinds do.
    #[test]
    fn decision_token_and_env_values_are_redacted_from_debug() {
        let log = std::env::temp_dir().join(format!(
            "ah-test-decision-token-debug-{}-{}.log",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system clock after UNIX_EPOCH")
                .as_nanos()
        ));
        std::fs::write(
            &log,
            "decision token and env values are redacted from Debug\n",
        )
        .expect("write test log");
        let _failure_log = FailureLog(&log);

        let token = b"tok-SECRET-0a1b2c3d4e5f".to_vec();
        let value = b"env-SECRET-6a7b8c9d".to_vec();
        let env = vec![
            (b"PATH".to_vec(), b"/usr/bin:/bin".to_vec()),
            (b"AH_TEST_SECRET".to_vec(), value.clone()),
        ];
        let registration = Request::RegisterDecisionToken(DecisionTokenRegistration {
            decision_token: token.clone(),
            canonical_command: b"true".to_vec(),
            run_as_uid: 0,
            run_as_gid: 0,
        });
        let run = Request::RunElevated(RunElevatedRequest {
            argv: vec![b"true".to_vec()],
            env: env.clone(),
            workdir: b"/".to_vec(),
            run_as_uid: 0,
            run_as_gid: 0,
            decision_token: token.clone(),
            canonical_command: b"true".to_vec(),
            stdio_mode: 1,
            fd_count: 3,
            session_socket: vec![],
        });
        let launch = Request::LaunchAgentHarborFsSandbox(MacosLaunchRequest {
            argv: vec![b"true".to_vec()],
            env,
            workdir: b"/".to_vec(),
            chroot: vec![],
            uid: 0,
            gid: 0,
            allow_read: vec![],
            allow_write: vec![],
            allow_exec: vec![],
            deny_read: vec![],
            allow_unix_sockets: vec![],
            allow_network: false,
            allow_file_map: false,
            mmap_exec_policy: 0,
            mmap_exec_allowlist: vec![],
            harden_process: false,
            apply_seatbelt: false,
            session_socket: vec![],
            stdio_mode: 0,
            fd_count: 0,
            apply_chroot: false,
        });

        for (request, carries_token) in [(&registration, true), (&run, true), (&launch, false)] {
            for rendering in [format!("{request:?}"), format!("{request:#?}")] {
                for (secret, what) in [(&token, "the decision token"), (&value, "an env value")] {
                    let forms = leaked_forms(&rendering, secret);
                    assert!(
                        forms.is_empty(),
                        "{what} is in a request's Debug ({forms:?}): {rendering}; log={}",
                        log.display()
                    );
                }
                assert!(
                    rendering.contains(request.kind()),
                    "the request kind is gone from its Debug: {rendering}; log={}",
                    log.display()
                );
                if carries_token {
                    assert!(
                        rendering.contains("decision_token: <redacted, 23 bytes>"),
                        "the token's place and length are gone from its Debug: {rendering}; \
                         log={}",
                        log.display()
                    );
                }
                if !matches!(request, Request::RegisterDecisionToken(_)) {
                    assert!(
                        rendering.contains("\"PATH\"") && rendering.contains("\"AH_TEST_SECRET\""),
                        "the environment's variable names are gone from its Debug: {rendering}; \
                         log={}",
                        log.display()
                    );
                }
            }
        }
    }
}
