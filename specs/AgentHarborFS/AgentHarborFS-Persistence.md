---
title: AgentHarborFS Persistence
status: proposed
last_updated: 2026-10-12
---

# AgentHarborFS Persistence

## Summary

AgentHarborFS snapshots and branches persist the way ZFS snapshots and
clones do. A snapshot is an immutable point-in-time tree; a branch is a
writable tree that started from a snapshot. Creating either is a metadata
operation that copies nothing. Both survive the process that hosts the
filesystem: after a crash, a restart or a reboot, reopening the store
brings back every snapshot and every branch with the same identifiers and
the same contents, up to the last committed transaction.

Persistence is a property of `agentharborfs-core`. It is implemented once,
in `FsCore` and its backing store, and every transport gets it unchanged:
FUSE, WinFsp, FSKit and interpose are only the ways a process's API calls
reach the core. No adapter keeps state of its own that persistence depends
on.

Persistence is local bookkeeping, not content addressing: a store does not
depend on the content-addressed blob store of
[Cross-Machine-Branch-Sharing.md](Cross-Machine-Branch-Sharing.md). The two
are complementary. A snapshot is also a **transportable delta**: it is
associated with a VCS commit, and what it adds to that commit (the commit's
tree is available on any machine that has the repository) is what moves
between machines, as session migration already does
(`Session-Leadership-Migration.md`). A store therefore records, for each
snapshot taken over a repository, the repository and base commit it was
taken against, and can export a snapshot as a delta against that commit and
import such a delta as a new snapshot. Content identity (`ah1s:` ids and
manifests) is computed at export, not kept as the store's naming scheme.

Portability has limits. The version-controlled part of a delta (sources,
as session migration carries) is valid on any machine. Untracked content —
build output, dependency trees, tool caches — is only valid where the
environment that produced it matches: operating system, architecture,
toolchains and their versions, and the environment variables the build
read. A snapshot that carries such content records the identity of that
environment, and an import onto a machine whose environment identity
differs is refused or keeps only the version-controlled part. Without a
hermetic environment (a pinned Nix closure, a reprobuild-provided
toolchain) that identity cannot be established reliably, so such content
is treated as local-only.

## Goals and non-goals

Goals:

- Snapshot and branch survive any termination of the hosting process,
  including `SIGKILL` and power loss, with crash-consistent state.
- `snapshot.create`, `branch.create` (from a snapshot or from a branch's
  current state) are O(1) in the size of the tree.
- Identifiers are stable across restarts and never reused.
- A snapshot records the VCS commit it is a delta against, so it can be
  exported to and imported from another machine.
- Deleting a branch or a snapshot reclaims the space only it used.
- One implementation for every transport and platform.

Non-goals:

- Sharing one store between machines (that is
  [Cross-Machine-Branch-Sharing.md](Cross-Machine-Branch-Sharing.md)).
- Two processes writing one store at the same time (one owner at a time,
  see [Ownership](#ownership)).
- Durability of an individual write before its transaction commits, other
  than through `fsync` (see [Transactions](#transactions-and-durability)).

## The store

A **store** is a directory that holds one AgentHarborFS instance's durable
state:

```
<store>/
├── store.lock        held exclusively by the owning process
├── meta.sqlite       metadata (SQLite, WAL)
├── meta.sqlite-wal
└── blobs/
    └── <ab>/<id>     file content, one immutable-once-shared blob per stream version
```

- **Metadata** lives in SQLite (WAL journal, `synchronous=FULL`), opened
  synchronously from the core. Object versions are stored once and shared
  by every table that contains them; a table is stored as its parent's
  table (the snapshot it was created from) plus the versions it replaced
  or removed, so a snapshot or branch costs rows only for what changed.
  It holds: object versions (kind, mode, owner, times,
  flags, nlink, stable inode, host identity), directory entries, streams
  (name, blob, size), extended attributes and ACLs, branches (root node,
  parent snapshot, name, materialization mode, `sealed_from_lower`,
  workspace prefix, path policy), whiteouts and opaque directories,
  snapshots (root node, name, creation time, transaction), and a `meta`
  table with the store format version, the configuration fingerprint (see
  [Configuration](#configuration-the-store-is-opened-with)) and identifier
  high-water marks.
- **Content** lives in `blobs/<ab>/<id>`, named by an unpredictable
  64-bit identifier and created with `create_new` (a name that exists is
  never opened; another is drawn), then never truncated or renamed. Blob
  names never collide with each other, across processes or restarts, and
  never share a namespace with anything else in the store.

Runtime-only state is never persisted: open handles, locks, process
bindings and identities, event subscriptions, caches, and cached
passthrough descriptors.

## Copy-on-write model

The model is ZFS's object set: objects have stable numbers, and each branch
and each snapshot has its own copy-on-write object table.

- Every file, directory and link is an **object** with a number (`NodeId`)
  that is stable for its whole life, in every branch and snapshot that
  contains it. Directory entries name objects by number. A hard link is one
  object named by several entries.
- Each branch and each snapshot has an **object table** mapping object
  numbers to object versions. Tables share versions structurally.
- `snapshot.create` copies the branch's table by reference (O(1)); the
  snapshot's table is never modified. `branch.create` from a snapshot does
  the same from the snapshot's table; `branch.create` from a branch's
  current state snapshots it implicitly first.
- Changing an object in a branch replaces that object's version in the
  branch's table only; nothing else is copied, no parent is rewritten, and
  open handles keep naming the same object number.
- File content follows at stream level: a stream whose blob is shared with
  another table is cloned (reflink when available, copy otherwise) before
  its first write. Kernel-backed passthrough and `mmap` writes go straight
  to the blob, so a shared blob is cloned when a file is opened for
  writing, before any descriptor to it is handed out.
- Open question: a snapshot taken while a passthrough descriptor is open
  for writing shares that blob with the descriptor; writes through it after
  the snapshot must not reach the snapshot (the descriptor is revoked and
  reissued onto a clone, or the snapshot waits for it to close).

Reclaiming space: a node or blob is reclaimed when no branch or snapshot
can reach it. `branch.delete` and `snapshot.delete` remove the root
reference and reclaim what became unreachable; `snapshot.delete` of a
snapshot that a live branch was created from is refused, as today.

- The store indexes which blobs each stored object version names, so a
  deletion finds the blobs nothing else references without reading other
  branches and snapshots. The deletion commits first; the blobs are
  removed after its transaction (a crash in between leaves them to the
  sweep on the next open).
- Deleting a branch reclaims everything the branch alone wrote, including
  content it later replaced or unlinked. Deleting a snapshot reclaims the
  content every branch built on it had replaced.
- Content a live branch replaced or unlinked is not removed at once,
  because the branch may still have it open. It is recorded against the
  branch and removed when the branch is deleted, or by the sweep on the
  next open, whichever comes first.
- A blob that cannot be removed when it is reclaimed (open elsewhere on a
  platform that refuses removing open files) is left to the sweep on the
  next open.

## Transports

Every transport reaches the same core and the same store; none changes how
content is stored. In particular, interpose sessions store file content in
the store's blobs like every other transport, not in a path-mirrored upper
directory (today's `interpose_upper_path` layout, keyed by path and not by
branch, is replaced). A transport that hands the kernel or a process a
descriptor onto content (FUSE passthrough, WinFsp, interposed `open`) gets
a descriptor onto the stream's blob, after the copy-on-write clone above.

### Moving interpose content into the store (proposed)

Status: proposed, awaiting a decision between the options below. Nothing
here is implemented; interpose cores are refused by `open_persistent`.

**How interpose stores content today.** One upper directory per daemon,
mirroring workspace paths (`<backstore root>/<path>`), is the only copy of
the content of every file an interposed process wrote; file nodes carry no
stream, and an empty stream map is what marks a node as passthrough. All
branches a daemon serves share that directory, so dropping a branch has to
delete its entries from disk. The shim sends path operations (open, stat,
readdir, rename, unlink, mkdir, links, xattrs) to the daemon, but the
process reads, writes and maps the descriptor it gets back natively, and
the core learns sizes and new entries lazily (an `fstat` of a cached
descriptor, a reconcile on `NotFound`, a union of the upper directory into
readdir). On Linux the sandbox also bind-mounts the upper directory over
the workspace, so whatever bypasses the shim (static binaries, raw
syscalls, `exec`, the kernel's own name lookups) reads and writes the
upper directory directly. Windows hands out handles onto the upper copy
and rewrites the names the kernel reports for them.

**Why blobs alone do not replace it.** Blobs are named by id, not by path.
Whatever bypasses the shim needs a path tree that the kernel resolves, and
a descriptor onto a blob that is shared with a snapshot can be written
without the core seeing it, which would change the snapshot.

Options:

- **A. A file system mount replaces the bind mount (recommended).** On
  Linux the sandbox mounts the branch through FUSE (the FUSE host, or
  the daemon serving FUSE) instead of bind-mounting an upper directory,
  so access that bypasses the shim also goes through the core. The shim
  keeps its fast path: a hooked open gets a descriptor onto the stream's
  blob after the copy-on-write clone (as FUSE passthrough already does).
  On macOS, where nothing is bind-mounted, hooked opens get blob
  descriptors and `exec` stages from the blob. On Windows the daemon
  duplicates a handle onto the blob and the name rewriting maps the blob
  back to its workspace name per handle. The upper directory, its
  reconciliation, and the per-branch disk cleanup all go away. Cost: the
  Linux sandbox needs FUSE (`/dev/fuse` inside it, and an unprivileged
  FUSE mount in its user namespace, available since Linux 4.18), and
  unhooked I/O pays FUSE's per-operation overhead.
- **B. A per-branch working tree as a cache over blobs.** Each branch gets
  its own path-mirrored tree (fixing the shared-upper problem). Files in
  it are ingested into blobs at each commit or snapshot (a reflink where
  the file system supports it, a copy otherwise). The bind mount stays.
  Cost: a snapshot is O(changed files), not O(1); a crash loses writes
  since the last ingestion even when they were `fsync`ed through an
  unhooked descriptor; there are two sources of truth to keep consistent.
- **C. Keep interpose scratch-only.** Interpose sessions stay on scratch
  backstores, and persistent branches are served only through FUSE,
  WinFsp and FSKit. This is the current state, written down as a
  decision.

Under A, the work splits into phases, each gated by real-process tests
with no mocks:

1. **Core.** In a persistent core, an interposed open returns a
   descriptor onto the stream's blob (after the copy-on-write clone), and
   new files get streams. Gate: the interpose end-to-end tests
   (`agentharborfs-e2e-tests`, `interpose_end_to_end_*`) on a persistent
   store, plus the Persistence § Testing cases over interpose.
2. **Linux sandbox.** A FUSE mount replaces the bind mount. Gate: the
   `ah-cli` `sandbox_workspace_agentharborfs_linux` tests, including
   static binaries and `exec` of a file the sandbox created.
3. **Windows.** Handles onto blobs and per-handle name mapping. Gate: the
   WinFsp/interpose Windows tests on a Windows host (with AH9.5).
4. **macOS.** Blob descriptors and `exec` staging from blobs. Gate: the
   macOS interpose end-to-end tests on a macOS host.

The upper directory and its reconciliation code are removed when the last
platform has moved.

## Transactions and durability

- Mutations accumulate in memory and are committed to the store in
  transactions (group commit). A transaction is committed at the latest
  after a bounded interval (default 1 s), and immediately on `fsync`,
  `fdatasync`, `snapshot.create`, `branch.create`, `branch.delete`,
  `snapshot.delete`, and clean shutdown.
- Ordering: blob data written in a transaction is made durable (`fsync` of
  the blobs, or one sync of the whole filesystem the store is on) before the metadata
  transaction commits. A committed transaction therefore never references
  content that is not on disk. On Windows a blob is flushed through a handle
  opened for writing: `FlushFileBuffers` refuses a read-only handle with
  `ERROR_ACCESS_DENIED`, which once failed every commit of a persistent store
  there, and so every snapshot of the REST snapshot service. The store's
  persistence tests run on Windows as well.
- After a crash the store reopens at the last committed transaction.
  Changes after it are lost; nothing before it is. A snapshot or branch
  whose creation returned to the caller exists after the crash.
- Streams written through a passthrough descriptor change size outside the
  core's view. On recovery, the size of a stream whose blob was written in
  the last open transaction is taken from the blob.

## Recovery

Opening a store:

1. Take `store.lock` exclusively; fail if another process holds it.
2. Check the format version and the configuration fingerprint.
3. Load the metadata; the identifier high-water marks resume above every
   identifier ever issued.
4. Mark and sweep: nodes reachable from a branch or snapshot, and blobs
   reachable from those nodes, are kept; everything else (nodes of deleted
   branches, files unlinked while open, blobs of an interrupted
   transaction) is deleted.
5. Serve. Transports attach to the branches by their identifiers.

## Identifiers

`SnapshotId` and `BranchId` keep their formats. New identifiers are drawn
from a random source and checked against the store, so identifiers never
repeat across restarts. The default branch keeps `0000000000000000`.

## Configuration the store is opened with

A store records the configuration that determines how its contents are
interpreted: case sensitivity (whiteouts are kept case-folded), the
overlay lower root, and the workspace prefix. Reopening a store with a
different value is refused rather than reinterpreting the data.

**The overlay lower.** A branch that is not sealed from its lower reads
unmodified files from the lower directory on demand. Its persisted state is
only the difference from the lower, so after a restart it shows whatever the
lower contains then. A snapshot meant to be a fixed point in time (a
starting point, for example) is taken from a branch that is sealed from the
lower, or from a branch whose content was built inside it.

## Ownership

- One process owns a store at a time, by holding `store.lock` exclusively
  for as long as it serves it. Other processes reach the filesystem through
  a transport attached to the owner, never by opening the store.
- The owner is a long-lived process (the agent-harbor daemon, or a host it
  starts). When it exits, the store stays on disk; the next owner reopens
  it.
- A store is never swept. The session-backstore lease and sweep of
  [AgentHarborFS-Backing-Storage-Lifecycle.md § 7](AgentHarborFS-Backing-Storage-Lifecycle.md#7-session-backstore-lifecycle)
  applies only to **scratch** cores, which are explicitly non-persistent
  (in-memory, or a disposable directory removed when its owner is gone).

## Which hosts serve persistent stores

- `BackstoreMode::Persistent { root }` names a store; `FsCore::new` opens it
  (creating it if needed), so any host that builds its core from a
  configuration gets persistence from the configuration alone.
- The FUSE hosts (`agentharborfs-fuse-host`, `agentharborfs-fuse`) serve a
  persistent store by default (`--backstore persistent`), at
  `--backstore-root` or the workspace's backstore root; `--backstore hostfs`
  and `in-memory` remain scratch modes.
- `ah-fs-snapshots-daemon` turns a disk (`HostFs`) backstore request into a
  persistent store, so a host it restarts reopens every snapshot and branch;
  in-memory and tmpfs (RamDisk) requests stay scratch.
- The REST snapshot service keeps one persistent store per workspace under
  its storage root (`stores/<hash of the workspace path>`).
- The WinFsp host offers `--backstore persistent`; its default stays the
  leased scratch backstore until the Windows half is verified on a Windows
  host (AH9.5).
- Interpose sessions are refused until their content moves into the
  store's blobs (see [Transports](#transports)).

## Backstore modes

- **Persistent** (a store directory): the mode of this document.
- **Scratch** (in-memory, or a disposable host directory under the session
  lease and sweep): for throwaway filesystems, including tests.
- Device-backed allocators (the bump and device allocators used for
  kernel-offloaded I/O on FSKit) persist their extent maps in the same
  metadata store before they can back a persistent store; until then they
  are scratch-only.

## Testing

Each of these runs against every transport available on the platform
(FUSE and interpose on Linux; WinFsp on Windows; FSKit on macOS), with a
real host process and no mocks:

1. **Survives a kill.** Create files, a snapshot, a branch from it, and
   divergent changes in both branches; `SIGKILL` the host; restart it.
   Every snapshot and branch is present with the same identifiers and
   byte-identical content, metadata and hard links.
2. **Crash during writes.** Kill the host during sustained writes and
   during snapshot and branch creation. After restart the store opens, the
   tree invariants hold, and state equals some committed transaction.
3. **O(1) creation.** Snapshot and branch creation time does not grow with
   the number of files in the tree.
4. **Snapshot immutability.** Changes in a branch, including directory
   changes, never appear in a snapshot or in another branch.
5. **Reclamation.** Deleting branches and snapshots returns the store's
   size to what the remaining ones need, after a restart as well.
6. **Single owner.** A second process cannot open a store that is owned.

## Relation to other documents

- [AgentHarborFS-Core.md](AgentHarborFS-Core.md) — the core API; its
  crash-safety invariant refers here.
- [AgentHarborFS-Snapshots-and-Branching.md](AgentHarborFS-Snapshots-and-Branching.md) — the snapshot/branch model.
- [AgentHarborFS-Backing-Storage-Lifecycle.md](AgentHarborFS-Backing-Storage-Lifecycle.md) — scratch backstores, leases and sweeps.
- [Cross-Machine-Branch-Sharing.md](Cross-Machine-Branch-Sharing.md) — moving snapshots and branches between machines.
- [Task-Resource-Management.md](../Task-Resource-Management.md) § 6/§ 7 — branch durability and reboot re-establishment, which rely on this document.
