<!-- cspell:words munmap pidversion -->

## AgentHarborFS — FSKit Adapter (macOS)

### Purpose

Describe a thin adapter that maps Apple FSKit file system operations to AgentHarborFS Core (`FsCore`) calls. FSKit is Apple’s user‑space filesystem framework (macOS 15+). This document focuses on the unary filesystem flow (FSUnaryFileSystem) as used in sample projects, mapping its key operations to core APIs. Control plane delivery and message schemas are detailed in [AgentHarborFS-Control-Messages](AgentHarborFS-Control-Messages.md).

### References

- FSKit concepts and sample: `reference_projects/FSKitSample/` and `fskit-docs/documentation/fskit/`
- Types: `FSUnaryFileSystem`, `FSUnaryFileSystemOperations`, `FSVolume`, `FSItem`, and protocol methods documented in the sample and docs set.

### Adapter Structure

- Implement an FSKit App Extension (`UnaryFileSystemExtension`) returning a custom class `AgentHarborFsUnary` that conforms to `FSUnaryFileSystem & FSUnaryFileSystemOperations`.
- On `loadResource`, create and retain an `FsCore` instance configured from adapter settings and present an `FSVolume` implementation (`AgentHarborFsVolume`).
- Propagate case‑insensitive‑preserving name policy by default (macOS convention), aligned with `FsConfig.case_sensitivity`.

### FSUnaryFileSystemOperations Mapping

- probeResource(resource, reply)
  - Determine supportability; reply with `.usable` result. No direct core call needed.

- loadResource(resource, options, reply)
  - Initialize `FsCore` with `FsConfig` and return `AgentHarborFsVolume` instance.

- unloadResource(resource, options, reply)
  - Drop volume and release resources; allow core to be dropped.

### FSVolume Operations Mapping (AgentHarborFsVolume)

Implement FSKit’s volume operations by delegating to `FsCore`. Concrete method names depend on FSKit SDK; based on the sample hierarchy, the following mappings apply:

- activate(options) -> FSItem (root)
  - Build an FSItem representing `/` using `FsCore::getattr("/")`.

- lookupItem(named: inDirectory:) -> FSItem
  - Resolve child path; use `FsCore::getattr(path)` to populate attributes; return item or error.

- createItem(named: type: inDirectory: ...) -> FSItem
  - If type directory: `FsCore::mkdir(path, mode)`
  - If type file: `FsCore::create(path, &OpenOptions{create:true})`, then close handle; return new FSItem.
  - If symlink: `FsCore::symlink(target, linkpath)`.

- removeItem(item:named:...) -> void
  - For file: `FsCore::unlink(path)`.
  - For dir: `FsCore::rmdir(path)`.

- enumerateDirectory(directory, ...) -> entries
  - `FsCore::readdir(path)`; return as FSKit directory entries with attributes when requested.

- Read/Write operations (FSVolume.ReadWriteOperations)
  - read(from:item:at:offset:length:buffer) → `FsCore::read` on the caller's open record opened for reading, else on a transient handle (`FsCore::open`, `FsCore::read`, `FsCore::close`); see [§ Open Records](#open-records).
  - write(contents:to:item:at:offset) → `FsCore::write` on the caller's open record opened for writing, else on a transient handle, as for read; handle truncation when needed via `FsCore::truncate`.

- Xattrs (FSVolume.XattrOperations)
  - xattr(named:of:) → `FsCore::xattr_get`
  - setXattr(named:to:...) → `FsCore::xattr_set`
  - xattrs(of:) → `FsCore::xattr_list`

- Item attribute updates
  - chmod/chown equivalents map to updating core’s mode/ownership fields.
  - utimens → `FsCore::set_times` with `FileTimes`.

### FSVolume Read/Write Mapping (KBP behavior)

- **Read**:
  - If no upper entry, open **lower RO** handle and service reads; **do not** create upper node.
  - If an upper entry exists, read via **upper backstore** handle.
- **Write**:
  - On first mutation, perform **copy-up**, open **upper RW** handle, then write.
    **Note:** FSKit does **not** support cross-FS handle splicing; data page-ins/page-outs still traverse this adapter.

### Metadata initialization

- On copy-up, initialize mode/uid/gid/ACL/xattrs from the **lower** entry per `copyup.*` policy; apply umask if configured.

### Case Sensitivity and Names

- Default to case‑insensitive‑preserving; configure `FsConfig.case_sensitivity` accordingly.
- FSKit presents names, xattr names and symlink targets as `FSFileName`, a byte string. The adapter passes those bytes to the core unchanged and returns the core's bytes to FSKit unchanged (`readlink`, directory and xattr listings); it never decodes them through a Swift `String` on the way. A value the core refuses (its C API takes a symlink target only as UTF-8) fails with the core's error (`EINVAL`), never with an empty or substituted value. A decoded `String` serves only logging.

### Caller Identity

Each operation runs under the identity of the process that made it ([AgentHarborFS-Permissions.md § Terminology](AgentHarborFS-Permissions.md#terminology), which also says what happens when none can be established):

- The identity comes from FSKit's per-call `FSAuditToken`: `pid`, `pidversion`, `euid` and `egid`, with the process's supplementary groups. A token that cannot be read counts as no token.
- The adapter registers the identity with the core without parent or branch inheritance (the branch comes from the path, § Branch Directory Model), and caches the registration under `(pid, pidversion)`, so a later process that reuses the PID is registered again.

A call has no caller identity when it carries no token, or when the core refuses to register the token's identity. What such a call does depends on whether the core enforces permissions:

- When the core enforces permissions, the call fails with `EPERM`, unless it is a close or a reclaim (below). It creates no open record and selects none ([§ Open Records](#open-records)).
- When the core does not enforce permissions, the call runs under the extension's own identity, so a mount used by one user works without caller identities. If the core refuses to register the extension's own identity as well, the call fails with `EPERM`: a call never runs under a PID the core has not registered.

A close (`closeItem`) and a reclaim (`reclaimItem`) never fail for want of a caller identity. A close without one retires a record by the kept modes alone, preferring no identity's records, and hands no handle on; a reclaim retires all of the item's records ([§ Open Records](#open-records)). Neither serves data or decides access, and refusing them would leave records and their core handles open until the volume is unmounted.

The core enforces permissions when its `security.enforce_posix_permissions` setting is true ([AgentHarborFS-Permissions.md § Configuration](AgentHarborFS-Permissions.md#configuration)). The adapter takes that answer from the core, through a query of the core's API, and keeps no copy of the setting. When the core gives no answer (for example, for an unknown core handle), the adapter treats it as enforcing.

Any setting that lets users other than the mount's owner reach a mount either turns enforcement on or is named in this rule beside it, as a further condition for `EPERM`.

_Approved 2026-12-20 by ZK (SEC-984 F1; q-20261220T104059-eb9488)._

### Open Records

An open belongs to the caller identity that made it: a close may retire another identity's record but never hands that record's handle on to anyone, and a call that fails for want of a caller identity ([§ Caller Identity](#caller-identity)) creates and selects no record.

The adapter keeps one open record per FSKit open of a regular file. The caller of an FSKit call is the identity [§ Caller Identity](#caller-identity) resolves for that call.

- FSKit calls `openItem(_:modes:)` once per open file description, with that open's modes. It opens a core handle under the caller's identity with the requested modes and creates one record `{handle, caller identity, registered core PID, modes}`.
- A read or write runs on a record whose identity is the caller's and whose modes allow the operation: a read needs a record opened for reading, a write one opened for writing. With no such record, the operation opens a transient handle under the caller's identity with the modes it needs and closes it on every exit path. The transient handle is opened by node id; only when that open fails without refusing access (as for a pass-through item) does the adapter open by path, and an access refusal (`EACCES` or `EPERM`) is returned as is, so a path that has since been renamed cannot bind a different file. A handle opened by one caller identity never serves another identity's I/O.
- FSKit calls `closeItem(_:modes:)` once per open file description that is closed: by the close of its last descriptor, or by the `munmap` that ends a close deferred while a mapping of the file is alive. The call receives the modes the item keeps after this close (FSKit SDK header `FSVolume.h`, `closeItem:keepingModes:`). A close that keeps no mode retires every record of the item, whichever identity opened it. Any other close retires one record:
  - one whose removal leaves the item's remaining records with the kept modes as the union of their modes; when the closing caller holds such a record, the retired record is one of the closing caller's;
  - when no record qualifies, one of the closing caller's records, else any record of the item.
- A close can retire another identity's record when the closing caller holds no qualifying record. Nothing is served across identities, but the holder loses that record: a read or write that none of its remaining records allows runs on a transient handle under its own identity.
- Retiring a record closes its handle in the core under the registered PID that opened it.
- The open records are the only store of open handles; `FSItem.userData` holds none. Reclaiming an item retires all its records.
- Removing or renaming over an item retires none of its records: an item removed while open stays open for the identities that hold it, as POSIX requires for an unlinked open file, and their closes retire their records.
- Every open is paired with a close. When a process exits, the kernel closes its descriptors and FSKit calls `closeItem` for each open file description it ends, so once the processes that opened an item are gone, none of their records remains. Each record holds one core handle opened by the item's path, so a record that outlives its opener is a core handle still open under that path: the `handles.list` control request (§ Control Plane) counts them, and the shared filesystem suite checks after every case on FSKit that the count under the case's directory reaches zero, allowing for the closes FSKit delivers after the case's processes have exited. The extension answers `handles.list` with counts only, never the handles' owners or paths, because it treats no caller of its control RPC as daemon-scoped; so an FSKit failure gives the case's directory and the number of handles left, and the same case on the interpose transport, whose daemon gives a daemon-scoped caller the detail, says which they are.

_Approved 2026-12-19 by ZK (SEC-984 spec amendments)._

_The section's lead sentence, the bullet on a close retiring another identity's record, and the transient handle's by-id-then-path rule: approved 2026-12-20 by ZK (q-20261220T104059-eb9488)._

_The bullet on every open being paired with a close: approved 2026-12-20 by ZK (q-20261220T104059-eb9488)._

### Branch Directory Model

The FSKit adapter implements the branch directory architecture (see [Branch-Directory-Architecture.md](Branch-Directory-Architecture.md)):

**Mount Layout:**

```
/Volumes/AgentHarborFS/
├── branches/
│   ├── 0000000000000000/     # Default branch (BranchId as 16 hex chars)
│   │   └── <overlaid content>
│   └── <branch-id>/
│       └── <overlaid content>
└── .agentharborfs/
    └── control               # Control plane endpoint
```

**Path Resolution:**

1. All FSKit operations receive paths like `/branches/<branch-id>/path/to/file`
2. Adapter parses the path prefix to extract `BranchId`
3. Calls `FsCore::*_in_branch(branch_id, stripped_path, ...)` variants
4. Returns synthesized FSItem entries for root and `/branches/` container

### Control Plane

The FSKit adapter uses an **xattr-based RPC** mechanism on the pseudo-file `<mount>/.agentharborfs/control`. This is the same control file used by the FUSE adapter, but instead of `ioctl` (which FSKit does not support), control messages are exchanged via extended attributes.

**Protocol:**

1. Client sets the `user.afs.rpc` xattr on `<mount>/.agentharborfs/control` with a framed SSZ request (4-byte LE length prefix + SSZ payload).
2. The FSKit extension intercepts the `setXattr` call, decodes the request, calls `af_control_request` FFI, and stores the framed SSZ response.
3. Client reads the `user.afs.rpc` xattr via `getxattr` to retrieve the response.

**Supported operations:**

- Creating snapshots
- Creating branches from snapshots
- Listing snapshots and branches
- Counting the core's open file handles under a path, by mode (`handles.list`, [AgentHarborFS-Control-Messages](AgentHarborFS-Control-Messages.md) § Operations): the count reply only, which names no file, handle or process; the per-handle detail is the interpose daemon's, for a daemon-scoped caller

**Note:** The `branch.bind` method does not exist in FSKit mode; branch resolution is path-based.

The `ah agent fs` CLI uses `ControlTransport::FSKit` (xattr-based) to communicate with the mounted filesystem.

**Design decision — mount-before-control:** Control operations require the filesystem to be mounted, since the xattr transport operates through the VFS. This is consistent with the FUSE adapter (which requires a mounted `ioctl` control file) and the WinFSP adapter (which requires a mounted volume for `DeviceIoControl`). All AgentHarborFS transports share this mount-first requirement by design. If a future need arises for pre-mount control operations, a Unix domain socket transport could be added as an alternative.

**Why not XPC?** Sandboxed FSKit extensions (`.appex`) are launched by `fskitd`, not `launchd`, and therefore cannot register Mach services via `NSXPCListener(machServiceName:)`. The xattr approach works through the already-mounted VFS and requires no additional IPC infrastructure.

### Notes and Limits

- FSKit exact method signatures are determined by Apple’s SDK; the above mappings follow the sample (`MyFS`, `MyFSVolume`, `MyFSItem`) operations shown in the reference project. Implementations should adhere to the SDK contracts without inventing additional entry points.
- Device files and block mappings are out of scope.
- For symlinks: implement via core `symlink`/`readlink` methods if the FSKit API exposes them; otherwise treat as regular items with a symlink attribute.
