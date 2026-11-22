## AgentHarborFS Control Messages — Delivery and Wire Contract

### Overview

AgentHarborFS exposes a small control plane to manage snapshots and branches on a mounted filesystem volume. The CLI (`ah agent fs ...`) and other tools communicate with the running user‑space filesystem server (adapter) using OS‑specific transports, but the payloads and semantics are shared.

### Operations

- snapshot.create — create a new snapshot (optional name)
- snapshot.list — list existing snapshots
- branch.create — create a writable branch from a snapshot (optional name)
- branch.list — list existing branches
- host.identity — which host process serves this mount: `-> { pid: u32, instance_nonce: bytes }`, the nonce being the `--instance-nonce` the host was started with (empty without one). A launcher reports a host it started ready only when the mount answers with that host's pid and nonce ([AgentHarborFS-WinFsp-Adapter](AgentHarborFS-WinFsp-Adapter.md) § "Host Startup and Readiness"). Served by the WinFsp host; other servers answer it with an error.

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
  - On failure: the server declines FD-forwarding **for that one file** and the shim falls back to KBP (the mounted volume) for that file only — the bounded T8 case in [AgentHarborFS-Core-Testing.md](AgentHarborFS-Core-Testing.md). It is a per-open decision inside interpose mode, not a transport-selection statement; see [Local-Sandboxing-on-Windows.md](../Sandboxing/Local-Sandboxing-on-Windows.md) § 1.1. Where no AgentHarborFS volume is mounted (Linux interpose without the optional branch view, [AgentHarborFS-Persistence.md § The interpose transport](AgentHarborFS-Persistence.md#the-interpose-transport), item 2) there is no KBP fallback: a declined directory is listed through `dir.*` below, and any other declined open fails.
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

### Versioning

- Messages use a prefix format: `(version: u16, length: u32, ssz_bytes)`. Servers MUST reject unsupported versions with an error.
- New ops or fields SHOULD be additive; when incompatible changes are required, bump `version`.

### Notes for Adapter Implementers

- WinFsp: `Control` requires METHOD_BUFFERED and a `0x8000` DeviceType; see `reference_projects/winfsp/inc/winfsp/winfsp.h` for details. Keep SSZ responses small.
- FUSE: consult `reference_projects/libfuse/example/ioctl.c` for a pattern; ensure the handler only applies to the control file inode. Use SSZ encoding/decoding.
- FSKit: implement xattr handler on the control pseudo-file; route through `af_control_request` FFI. Use SSZ encoding/decoding.
