## AgentHarborFS Control Messages — Delivery and Wire Contract

### Overview

AgentHarborFS exposes a small control plane to manage snapshots and branches on a mounted filesystem volume. The CLI (`ah agent fs ...`) and other tools communicate with the running user‑space filesystem server (adapter) using OS‑specific transports, but the payloads and semantics are shared.

### Operations

- snapshot.create — create a new snapshot (optional name; optional `branch_id`, which defaults to the caller's own branch: under interpose the branch the calling process is bound to, otherwise the default branch)
- snapshot.list — list existing snapshots (at version 2, each with its source branch and orphan flag; see Versioning)
- snapshot.delete — delete a snapshot and reclaim what only it held: `{ snapshot } -> { snapshot, bytes_reclaimed }`. Refused with `EBUSY` (16) while a live branch was made from it; an orphan snapshot (its source branch deleted) is refused the same way until its last dependent is gone, and then deletes. A snapshot the server does not hold is already deleted: the reply succeeds with nothing reclaimed. On a bound channel only a snapshot in the caller's scope (§ Bound control channels; anything else is `outside_branch_scope`). Served by the interpose daemon and the FUSE, FSKit and WinFsp hosts. A request variant appended to the union (§ Versioning), so a server that predates it answers it as an unknown request.
- branch.create — create a writable branch from a snapshot (optional name)
- branch.list — list existing branches (at version 2, each with its genesis parent; see Versioning)
- host.identity — which host process serves this mount: `-> { pid: u32, instance_nonce: bytes }`, the nonce being the `--instance-nonce` the host was started with (empty without one). A launcher reports a host it started ready only when the mount answers with that host's pid and nonce ([AgentHarborFS-WinFsp-Adapter](AgentHarborFS-WinFsp-Adapter.md) § "Host Startup and Readiness"). Served by the WinFsp host; other servers answer it with an error.
- handles.list — the server core's open file handles that lie under a path. The request is `{ path_prefix }`; which reply a caller gets depends on who the caller is, never on what it asks, because the detail names other processes and the files they hold open:
  - **Detail**, only for a daemon-scoped caller (an unbound connection to the interpose daemon): `{ path_prefix, total, handles: [{ handle, owner, read, write, path }] }`. `owner` is the core PID the handle was opened under; `handles` lists the matching handles in ascending handle id only while the reply's SSZ encoding stays within 2048 bytes, and `total` counts all of them. On a bound channel the request is `daemon_scope_refused` (§ Bound control channels).
  - **Counts**, for every other caller: `{ path_prefix, total, read, write }` — how many open file handles lie under the path, and how many of them are open for reading and for writing. It names no file, handle or process. This is the reply of the FSKit extension's control RPC and of the FSKit host's control service: neither treats any caller as daemon-scoped. The server resolves `path_prefix` as it resolves any path a caller names: on an FSKit mount, `/branches/<id>/…` is a path in branch `<id>`, `/branches/<id>` that branch, `/` and `/branches` every branch, and any other path a path in the default branch (the FSKit extension; the FSKit host serves files only under `/branches`). A handle counts only in the branch it was opened in, so a count never includes another branch's opens of the same path.

  In both, `path_prefix` is an absolute path of at most 1024 bytes of UTF-8, compared with each handle's path component by component; `/` covers every open file handle. A handle's path is the path, within its branch, it was opened by: a rename or removal of the file does not change it, so a file removed while open still counts under the directory it was opened in. Directory handles do not count. The reply echoes `path_prefix`, so a client can tell its reply from the reply to another request; a count reply fits the FSKit extension's 4096-byte control response buffer whatever the prefix. A prefix that is not an absolute UTF-8 path, or is longer than 1024 bytes, is refused with `EINVAL` (22). Served by the interpose daemon (detail), the FSKit extension and the FSKit host's control service (counts); other servers answer it with an error. A test uses it to check that every open of a file it made was closed ([AgentHarborFS-FsKit-Adapter](AgentHarborFS-FsKit-Adapter.md) § Open Records). The request and both replies are variants appended to their unions (§ Versioning), so a server that predates them answers the request as an unknown request.

  _Approved 2026-12-20 by ZK (q-20261220T104059-eb9488)._

**Branch Directory Model:**

Branch resolution is determined by path prefix (`/branches/<branch-id>/...`), not PID binding. See [Branch-Directory-Architecture.md](Branch-Directory-Architecture.md). Processes are isolated via the sandbox infrastructure (see [Local-Sandboxing-on-Linux.md](../Sandboxing/Local-Sandboxing-on-Linux.md)).

**Note:** The `branch.bind` control message does not exist in FUSE, FSKit, or WinFsp modes. It is only implemented in interpose mode, where FD-forwarding requires PID-based branch lookup for performance reasons.

Versioning is handled via a message prefix: `(version, length, ssz_bytes)`. Current version: `1`.

**Mount-before-control requirement:** All transports (FUSE ioctl, FSKit xattr, WinFSP DeviceIoControl) operate through the mounted VFS. The filesystem must be mounted before any control operations can be issued. This is by design — the control pseudo-file (`<MOUNT>/.agentharborfs/control`) only exists within the mounted filesystem.

## New: Backstore lifecycle

- `backstore.create_ramdisk { fs: "apfs|zfs|nilfs|btrfs|ext4|refs|ntfs", size_mb: u32, opts?: {...} } -> { mount, supports_native_snapshots }`
- `backstore.attach_hostfs { root: Path } -> { root }`
- `backstore.status -> { kind, root_or_mount, supports_native_snapshots }`

## New: FD-forwarding / Interpose

- `fd.open { path, flags, access, share } -> { ok, handle } | { err: FORWARDING_UNAVAILABLE, reason: "no_reflink|size_threshold|policy" }`
  - On success: Unix returns handle via `SCM_RIGHTS` on the control socket; Windows duplicates via `DuplicateHandle`.
  - On failure: the server declines FD-forwarding **for that one file** and the shim fails that open — the bounded T8 case in [AgentHarborFS-Core-Testing.md](AgentHarborFS-Core-Testing.md). Interpose mounts no volume, so there is nothing to fall back to; a declined directory is listed through `dir.*` below. (Implementation status: until [WA3d](../../milestones/2026-10-06-Workspace-and-Execution-Profiles.milestones.org) the Windows interpose launcher still mounts a WinFsp volume and the shim opens a declined file through it; see [Local-Sandboxing-on-Windows.md](../Sandboxing/Local-Sandboxing-on-Windows.md) § 5.8.)
- `path.op { op: "rename|unlink|chmod|..." , args... } -> { ok }`
- `dir.open { path, through_handle } -> { handle }`, `dir.read { handle, with_identities, with_dot_entries } -> { entries }`, `dir.close { handle } -> {}` — a directory's entries as the core sees them in the caller's branch, served over the interpose control socket. The shim lists every mediated directory through them (POSIX `opendir`, `fdopendir`, `readdir` and `glob`; Windows directory queries), so a listing needs no mounted volume. A directory whose open the server declines (a directory of a store-backed session, which has no host copy) is still listed this way: without a branch view, the descriptor the process holds is an empty, read-only placeholder directory, and the shim's hooks resolve it by its logical path, so nothing unhooked reaches the baseline through it.

## New: Interpose policy configuration

- `interpose.set { forwarding: "eager_upperize|disabled", max_copy_bytes: u64, require_reflink: bool }`
- `interpose.get -> { forwarding, max_copy_bytes, require_reflink }`

## New: Windows open-redirect policy (experimental)

- `policy.set { windows: { open_redirect: bool } }`
- `policy.get -> ...`

## Snapshot on backstore

- `snapshot.native { label } -> { id }` (if supported)
- `snapshot.copy_active { label } -> { id }`

### Schemas

- Request Logical Schema: `specs/Schemas/agentharborfs-control.request.logical.json`
- Response Logical Schema: `specs/Schemas/agentharborfs-control.response.logical.json`

Adapters and clients MUST validate messages against these schemas. Messages are encoded using SSZ (Simple Serialize) format for compact, secure binary serialization. The schemas define the logical structure; implementations MUST use SSZ-compatible types that remain semantically equivalent to the schema. Versioning is handled via the message prefix, not a version field.

### Error Mapping

- Success responses follow the op‑specific response schema.
- Errors return an Error struct with `error: string` and optional `code: integer`:
  - Windows: adapter maps internal status to NTSTATUS and also returns an error SSZ in the output buffer when applicable.
  - FUSE/FSKit: adapter returns `-errno`; any SSZ body is optional, but recommended for diagnostics.

### Message validation and errors

- All messages are versioned; core returns `ERR_UNSUPPORTED` when capability absent.

### Transports by Platform

#### Windows (WinFsp)

- Transport: `DeviceIoControl` on the mounted volume handle, handled by WinFsp `FSP_FILE_SYSTEM_INTERFACE::Control`.
- Requirements (per winfsp.h `Control` docs):
  - IOCTL code uses a DeviceType with bit `0x8000` set and `METHOD_BUFFERED`.
  - Input/Output buffers are small and copied via the FSD.
- Client steps:
  1. `HANDLE h = CreateFileW(L"\\\\.\\X:", GENERIC_READ|GENERIC_WRITE, FILE_SHARE_READ|FILE_SHARE_WRITE, ...)`.
  2. Build request SSZ, e.g. encoded `{ "op":"snapshot.create", "name":"clean" }`.
  3. `DeviceIoControl(h, IOCTL_AGENTHARBORFS_SNAPSHOT_CREATE, inBuf, inLen, outBuf, outLen, &bytes, NULL)`.
- Server behavior:
  - Parse SSZ request, call `FsCore::{snapshot_create|snapshot_list|branch_create_from_snapshot|bind_process_to_branch}`.
  - Write a response SSZ per schema; map errors to NTSTATUS on return.

#### Linux/macOS (FUSE)

- Transport: `ioctl` on a special control file inside the mount, e.g. `<MOUNT>/.agentharborfs/control`.
- Client steps:
  1. `int fd = open("<MOUNT>/.agentharborfs/control", O_RDWR)`.
  2. Issue `ioctl(fd, AGENTHARBORFS_IOCTL_CMD, &buffer)` where buffer contains SSZ-encoded request.
  3. On success, read SSZ response from the same buffer; `ioctl` returns `0`. Errors return `-errno`.
- Server behavior:
  - Implement libfuse `.ioctl` for the control file only; ignore for other inodes.
  - Decode SSZ requests, validate against schema, call `FsCore` methods, and encode response SSZ to user buffer.

#### macOS (FSKit)

- Transport: xattr-based RPC on `<MOUNT>/.agentharborfs/control` using the `user.afs.rpc` extended attribute.
- Client steps:
  1. `setxattr("<MOUNT>/.agentharborfs/control", "user.afs.rpc", framed_request, len, 0, 0)` where `framed_request` is `(len: u32_le, ssz_bytes)`.
  2. `getxattr("<MOUNT>/.agentharborfs/control", "user.afs.rpc", buffer, size, 0, 0)` to retrieve the framed SSZ response.
- Server behavior:
  - The FSKit extension intercepts `setXattr` on the control pseudo-file, calls `af_control_request` FFI to process the SSZ request, and stores the framed response for the subsequent `getxattr`.
- Note: FSKit extensions are sandboxed and cannot register Mach services, so XPC is not available. The xattr approach reuses the existing VFS control file.

### Security and Access Control

- Restrict control plane access to trusted principals:
  - Windows: inspect caller token in the Control handler.
  - FUSE: set strict permissions on `.agentharborfs` (e.g. root:root, 0700) or validate UID/GID at the adapter.
  - FSKit: control file permissions restrict access to the owning user; xattr operations go through the VFS permission model.
- Validate string sizes and enforce reasonable limits on names and counts.

#### Bound control channels

A **bound** channel is one whose requests come from a branch: an interpose
connection from a process bound to a branch, or a request through a branch's
own control endpoint (`/branches/<B>/.agentharborfs/control`). Its **branch**
is the branch the process is bound to, or the branch whose endpoint was used.
Its **scope** is that branch and every branch and snapshot created on a
channel whose scope lay within it. The server records, for each branch and
snapshot, the scope of the channel that created it (`created_within`; none
for an unbound channel), with the object itself, so it survives a restart
of a server whose store persists. A branch cannot change its own details, but it can
create new branches.

Scope follows who created an object, not only lineage: a branch the operator
makes from one of the session's snapshots on an unbound channel is a child of
the session's branch in the tree, but it is not in the session's scope.
Under interpose every file operation of a session goes to the daemon's
socket, so a session reaches the daemon's control requests as well; that is
why the daemon applies this section itself.

**How the server knows a channel is bound.** It decides when it accepts the
connection, from facts the client cannot forge:

- **The endpoint.** A launcher that binds a process tree for an `enforced`
  (hosted) session asks for a **scoped endpoint** over its own unbound
  connection (`branch.endpoint { branch } -> { path }`). Every connection on
  that endpoint is bound, and its scope never exceeds that branch's. The
  endpoint lives as long as the branch. The session's sandbox hides the
  daemon's unbound endpoint and every other scoped endpoint
  ([Workspace-Repositories.md](../Workspace-Repositories.md), hosted
  placement).
- **The kernel-attested peer process.** On the unbound endpoint, a connection
  is bound when its peer process, as the kernel reports it (`SO_PEERCRED`,
  `LOCAL_PEERPID`, `GetNamedPipeClientProcessId`), is bound or has a bound
  ancestor. The pid, ppid, uid and gid a handshake claims are used only for
  permission identity, never to decide scope. This rule keeps unsandboxed
  local sessions consistent. The scoped endpoint is what makes the boundary
  hold for hosted sessions, including against a process that was reparented
  before it connected.
  - On Linux and macOS the daemon takes the client's pid from the kernel
    (`SO_PEERCRED`, `LOCAL_PEERPID`) and its parent from the kernel as well
    (`/proc/<pid>/stat`, `proc_pidinfo`), and refuses a connection whose peer
    the kernel does not name. A process inherits its parent's binding through
    that parent. A remote-mode daemon (SSH stream-forward) keeps the
    handshake's values, because its socket peer is the forwarder.

**Allowed on a bound channel** (branch `B`, scope `S`):

| Operation                                         | Allowed when                                                                                                                                                                |
| ------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| File operations (`fd.open`, `path.op`, `stat`, …) | always; they are served in the process's own branch                                                                                                                         |
| `snapshot.create { branch_id? }`                  | the branch is in `S`; with no `branch_id`, it snapshots the caller's own branch                                                                                             |
| `snapshot.list`, `snapshot.info`                  | answer for snapshots in `S` only                                                                                                                                            |
| `snapshot.delete`                                 | the snapshot is in `S` (still `EBUSY` while a live branch was made from it)                                                                                                 |
| `branch.create { from }`                          | `from` is a snapshot in `S`; the new branch's parent is the snapshot's source branch; it takes its parent's path policy and workspace prefix                                |
| `branch.list`                                     | answers for branches in `S` only, with `parent`                                                                                                                             |
| `branch.bind { branch, pid? }`                    | `branch` is in `S` and is the caller's own branch or a descendant of it, and `pid` is the caller or a descendant of the caller (kernel-attested); a binding only moves down |
| `branch.delete`, `close_session`                  | the branch is a strict descendant of `B`; only that branch is deleted                                                                                                       |
| `branch.endpoint`                                 | the branch is in `S`                                                                                                                                                        |

**Refused on a bound channel**, each with `code = 1` (`EPERM`) and an `error`
that begins with the name:

| Error name                | Refused requests                                                                                                                                                                                                                                                                                                                                       |
| ------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `bound_connection_rebind` | `branch.bind` to a branch that is not the caller's own branch or below it, a `branch.bind` of a process that is not the caller or its descendant, and every `branch.unbind`                                                                                                                                                                            |
| `own_branch_immutable`    | `branch.delete`, `close_session`, a policy or name change, or `branch.endpoint` revocation naming the caller's own branch                                                                                                                                                                                                                              |
| `outside_branch_scope`    | any request naming a branch or snapshot not in `S`: an ancestor of `B` (the baseline among them), a sibling, an unrelated branch, or an id the server does not hold (an unknown id gets the same answer, so the error reveals nothing); `branch.create` with an empty `from` (a blank branch reads the lower layer, that is, the baseline or the host) |
| `branch_policy_inherited` | `branch.create` that names a `path_policy` or `workspace_prefix`; a child takes its parent's                                                                                                                                                                                                                                                           |
| `daemon_scope_refused`    | `interpose.set`, `policy.set`, `backstore.*`, `snapshot.export` and its release, the `daemon_state.*` queries and `handles.list`                                                                                                                                                                                                                       |

An unbound channel is not restricted by this section. The server applies these
checks itself; a client-side check in `ah` is a convenience, not the boundary.

Approved by Zahary Karadjov, 2026-11-25 (WA3b v5, D2).

`handles.list` in the `daemon_scope_refused` row: approved 2026-12-20 by ZK
(q-20261220T104059-eb9488).

Implementation status (2026-11-25): on Linux and macOS the interpose daemon
enforces this section: the kernel-attested caller (pid, parent, uid and gid;
a process not yet bound takes its nearest bound ancestor's binding by the
kernel's parent links, also when a process between them never connected),
the scoped endpoint (`branch.endpoint`, served beside the daemon's socket,
or under a short per-user directory in `/tmp` when a path beside it would
not fit a Unix socket path, and revoked when its branch is deleted), `bound_connection_rebind`,
`outside_branch_scope`, `branch_policy_inherited`, `own_branch_immutable`
(`branch.delete`, `close_session`), `daemon_scope_refused` (`interpose.set`,
`snapshot.export` and its release, the `daemon_state.*` queries,
`backstore.status` and `handles.list`), `branch.delete` (a strict descendant only on a bound
channel; a branch a live process is bound to is `EBUSY` without `force`) and
the scoped lists, and `created_within` kept in the persistent store with
each branch and snapshot (`d2c29f77c01` for the four defects of
`issues/2026-11-20-the-interpose-daemon-does-not-confine-bound-connections.org`,
and the WA3b A2 slice). Linux is verified by
`crates/agentharborfs-daemon/tests/bound_connections.rs`; macOS is built
from the same code and not run. There is no `policy.set` request and no
endpoint revocation request yet, so neither has a refusal to enforce.
Not yet implemented, and part of
[WA3b](../../milestones/2026-10-06-Workspace-and-Execution-Profiles.milestones.org):
a launcher that hands a hosted session its scoped endpoint (no launcher
starts a hosted interpose session yet: session subsets reach interpose
through WA3b's composition deliverables, and their launch through WA3c), and
the per-branch
control endpoints of the kernel transports (WA3n). On Windows the interpose
daemon still takes the handshake pid for these decisions and serves no
scoped endpoint until WA3d.

### Versioning

- Messages use a prefix format: `(version: u16, length: u32, ssz_bytes)`. Servers MUST reject unsupported versions with an error.
- New ops or fields SHOULD be additive; when incompatible changes are required, bump `version`.
- In the SSZ encoding the version is carried by each request (its `version`
  field, `"1"`), and an op's reply is a variant of the response union. A
  field added to an existing SSZ container is not additive: containers have
  no room for an unknown field, so it changes the layout both ways between
  a client and a server of different builds (an interpose daemon is
  long-lived, so a newer `ah` meets an older daemon routinely). Such a field
  therefore goes into a new container, served only at a new request
  version, as a reply variant appended at the end of the union. The
  version-1 reply keeps its layout.
- `branch.list` and `snapshot.list` have a version `"2"`, which adds the
  genesis facts: each branch's genesis parent (`parent_branch`), and each
  snapshot's source branch (`source_branch`) and whether that branch was
  deleted (`orphaned`). A server answers a version-2 request with the
  version-2 reply, a version-1 request with the version-1 reply, and any
  other version with an error. A client asks at version 2; a server that
  predates it answers the version-1 reply or refuses the version, and the
  client then reports the genesis facts as unknown rather than as absent.
  (Approved as the existing rule above; this paragraph applies it,
  WA3b, 2026-11-25.)

### Notes for Adapter Implementers

- WinFsp: `Control` requires METHOD_BUFFERED and a `0x8000` DeviceType; see `reference_projects/winfsp/inc/winfsp/winfsp.h` for details. Keep SSZ responses small.
- FUSE: consult `reference_projects/libfuse/example/ioctl.c` for a pattern; ensure the handler only applies to the control file inode. Use SSZ encoding/decoding.
- FSKit: implement xattr handler on the control pseudo-file; route through `af_control_request` FFI. Use SSZ encoding/decoding.
