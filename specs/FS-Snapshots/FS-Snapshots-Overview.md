This document specifies the filesystem snapshot abstraction used by Agent Harbor (Rust rewrite) and the provider matrix that implements it across platforms. It supersedes the legacy Ruby‑era overview while preserving the original objectives and context.

## Objectives & Context

- Isolated per‑agent workspaces: each agent runs against an independent working copy to avoid cross‑contamination and enable parallelism.
- Time‑Travel snapshots: capture point‑in‑time filesystem state aligned to SessionMoments so users can seek, inspect, and branch.
- Performance via CoW: prefer native CoW snapshots (ZFS, Btrfs) and lightweight user‑space snapshots (AgentHarborFS). Git‑based snapshots provide a ubiquitous fallback with excellent metadata ergonomics.
- Path preservation: when feasible, mount the agent’s isolated view under the same repo path so incremental builds remain fast and absolute paths remain valid.
- Cross‑platform delivery: unify Linux, macOS, and Windows by selecting the best provider automatically while allowing explicit control.
- Local and remote parity: the same abstractions apply to local machines, devcontainers/VMs, and remote hosts accessed over SSH.

Adaptations vs the legacy plan:

- We drop OverlayFS and direct file‑copy strategies in favor of Git‑based snapshots on platforms/filesystems without CoW support. This simplifies the matrix and keeps behavior consistent.
- AgentHarborFS provides copy-on-write branches and path-preserving views
  on Linux (FUSE), macOS (FSKit) and Windows (WinFsp). On Linux, ZFS and
  Btrfs are also native CoW providers, and path preservation uses mount
  namespaces and binds for all three: an AgentHarborFS branch made through
  the kernel transport is bound over the source path as a ZFS or Btrfs clone
  is, so a direct launch's agent and the session's workspace tools see it at
  the repository's own path. ZFS on macOS is experimental (§ "Providers by
  platform").

## Abstractions

### Rust Trait: FsSnapshotProvider

The CLI/core selects one concrete provider per session based on config and capability detection. Providers implement the following Rust trait (signatures shown for specification purposes):

```rust
use std::path::{Path, PathBuf};
use std::collections::HashMap;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SnapshotProviderKind { Auto, Zfs, Btrfs, AgentHarborFs, Git }

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WorkingCopyMode { Auto, CowOverlay, Worktree, InPlace }

#[derive(Clone, Debug)]
pub struct ProviderCapabilities {
    pub kind: SnapshotProviderKind,
    pub score: u8,                // higher is better (0..=100)
    pub supports_cow_overlay: bool, // supports path‑stable CoW view under original repo path
    pub notes: Vec<String>,       // detection notes shown in diagnostics
}

#[derive(Clone, Debug)]
pub struct PreparedWorkspace {
    pub exec_path: PathBuf,       // path where agent processes should run
    pub working_copy: WorkingCopyMode,
    pub provider: SnapshotProviderKind,
    pub cleanup_token: String,    // opaque handle for idempotent teardown across crashes/process boundaries (see rationale below)
}

#[derive(Clone, Debug)]
pub struct SnapshotRef {
    pub id: String,               // provider‑opaque snapshot id/ref
    pub label: Option<String>,
    pub provider: SnapshotProviderKind,
    pub meta: HashMap<String, String>,
}

pub trait FsSnapshotProvider: Send + Sync {
    fn kind(&self) -> SnapshotProviderKind;

    // Capability detection for current host/repo
    fn detect_capabilities(&self, repo: &Path) -> ProviderCapabilities;

    // Create a session workspace (independent or in‑place) for the selected working‑copy mode
    fn prepare_writable_workspace(
        &self,
        repo: &Path,
        mode: WorkingCopyMode,
    ) -> anyhow::Result<PreparedWorkspace>;

    // Snapshot current workspace state; label is optional UI hint
    fn snapshot_now(&self, ws: &PreparedWorkspace, label: Option<&str>) -> anyhow::Result<SnapshotRef>;

    // Read‑only inspection mount for a snapshot (optional)
    fn mount_readonly(&self, snap: &SnapshotRef) -> anyhow::Result<PathBuf>;

    // Create a new writable workspace (branch) from a snapshot
    fn branch_from_snapshot(
        &self,
        snap: &SnapshotRef,
        mode: WorkingCopyMode,
    ) -> anyhow::Result<PreparedWorkspace>;

    // Cleanup/destroy any resources created by this provider (workspaces, mounts)
    fn cleanup(&self, token: &str) -> anyhow::Result<()>;
}
```

Notes:

- Cow‑overlay mode allows executing the agent under the original repo path while keeping isolation (copy‑on‑write semantics). On Linux this is implemented via mount namespaces and bind mounts to a CoW clone — for a ZFS clone, its dataset root over the source dataset's mount point, so the whole dataset (sibling repositories, caches) is the clone's copy at its usual paths, while mounts below it and Agent Harbor's own state stay the host's ([CLI/snapshot.md](../CLI/snapshot.md#ah-branch-exec)). Agent launchers enter that view themselves, so agents in a branch run at the original path; on macOS/Windows via AgentHarborFS adapters (FSKit/WinFsp). When not feasible, `Worktree` runs from a separate directory. `InPlace` executes directly in the user’s working copy with no isolation.
- The trait abstracts both “creating an independently writable working copy” and “recording snapshots/branches,” covering AgentHarborFS’s responsibilities as well as native CoW filesystems and Git‑based snapshots.

Why `cleanup_token`?

- Providers often create multiple ephemeral resources (e.g., ZFS clones, Btrfs subvolumes, AgentHarborFS branches, temporary worktrees, temp directories, per‑process namespace bindings). A single opaque `cleanup_token` lets the orchestrator record one stable handle in the session state and later perform idempotent teardown even if the original process crashed or the workspace path moved.
- The token may encode multiple resource identifiers or reference a provider‑managed lease record. It avoids relying solely on filesystem paths or PIDs and supports remote/VM scenarios where control must be delegated to a helper.
- Recording this token alongside the session in the state DB enables robust leak detection and background garbage collection.

### Provider Matrix

- ZFS snapshots/clones
- Btrfs subvolume snapshots
- AgentHarborFS (user‑space CoW FS with branches; see `specs/AgentHarborFS/*.md`)
- Git‑based snapshots (see Git‑based Snapshots doc)

Providers expose the same operations via the trait; the Workspace Manager and Agent Time‑Travel are provider‑agnostic.

### Providers by platform

Decided by Zahary Karadjov on 2026-11-20.

| Provider                             | Linux              | macOS                                  | Windows            |
| ------------------------------------ | ------------------ | -------------------------------------- | ------------------ |
| ZFS (through the snapshots daemon)   | supported          | experimental, hidden (explicit opt-in) | not available      |
| Btrfs (through the snapshots daemon) | supported          | not available                          | not available      |
| AgentHarborFS, kernel transport      | supported (FUSE)   | supported (FSKit); FUSE experimental   | supported (WinFsp) |
| AgentHarborFS, interpose mode        | experimental       | experimental                           | experimental       |
| Git                                  | supported (no CoW) | supported (no CoW)                     | supported (no CoW) |

Every consumer that prepares an isolated copy-on-write workspace uses this
matrix through the one selection in § "Provider Selection (Auto)". That
covers agent workspaces, starting points, and session subsets
([Workspace Repositories](../Workspace-Repositories.md#full-workspace-starting-points-and-session-subsets)).
An experimental cell is never picked by `auto` unless this section says so.
Interpose is used only when named
(`--fs-snapshots agentharborfs-interpose`), or on macOS as the transport
when FSKit is unavailable. On macOS, FUSE (FUSE-T or macFUSE) is an
experimental transport for differential diagnosis and performance
comparisons only: it is used only when named
(`--fs-snapshots agentharborfs-fuse`), it is not part of the product for end
users, and its test coverage may be more limited (operator, 2026-12-07).

Two execution environments change what `auto` selects. Both were approved by
Zahary Karadjov on 2026-11-21 (G6 v5, D7″ and D10).

- Inside a devcontainer, a session's own workspace uses no provider unless
  fs-snapshots are requested, and the branch commands use AgentHarborFS over
  interpose, which every devcontainer runs
  ([CLI-FS-Snapshot-Provider-Selection.md § Inside a devcontainer](../CLI-FS-Snapshot-Provider-Selection.md#inside-a-devcontainer)).
- In a VM guest built from an Agent Harbor image, `auto` uses the guest OS's
  configured provider (Btrfs or ZFS on Linux, AgentHarborFS over WinFsp or
  FSKit on Windows and macOS), which the image guarantees
  ([CLI-FS-Snapshot-Provider-Selection.md § Inside a VM guest](../CLI-FS-Snapshot-Provider-Selection.md#inside-a-vm-guest)).

## Build-Cache Warmth in Isolated Branches

A core objective (above) is that an isolated branch builds **as warm as the host
would** — a one-line source change recompiles only what changed, not the world —
_without_ the branch's build writes touching the host or any sibling branch.
This section states that objective as requirements and the mechanism that
satisfies them. It applies to every CoW provider (ZFS clone, Btrfs snapshot,
AgentHarborFS branch); Git-worktree isolation cannot meet it and is the cold
fallback.

### Requirements

- **FSS-REQ-WARM1 (inherit, don't copy).** Preparing a branch MUST make the
  base workspace's build cache available to the branch at **zero copy cost**, by
  CoW inheritance of the backing filesystem — never by copying the target
  directory.
- **FSS-REQ-WARM2 (inherited artifacts are actually reused).** The inherited
  cache MUST be _valid_ for the branch, not merely present: the build tool's
  cache keys MUST resolve identically in the branch and on the host. Cargo keys
  its fingerprints on absolute paths (the workspace root, `CARGO_TARGET_DIR`, the
  `rustc`/wrapper path) and on toolchain identity; if any differ, every crate is
  rebuilt despite the artifacts being present. Meeting this is the purpose of
  **path preservation**: the branch is mounted at the base's canonical path so
  those keys match.
- **FSS-REQ-WARM3 (writes are branch-private and reclaimed).** A branch's build
  writes — new object files, test binaries, and the incremental graph — MUST
  diverge into that branch's own CoW storage, MUST NOT mutate the base cache or
  any sibling branch's cache, and MUST be reclaimed when the branch is torn down.
  **There is no shared, writable cache directory across branches.** Branches use
  the _same path_ (FSS-REQ-WARM2), which can look like one shared directory, but
  each is a distinct CoW view: the only sharing is read-only inheritance of the
  base's blocks, so concurrent branches never contend and never accumulate in a
  common location.
- **FSS-REQ-WARM4 (incremental stays on and effective).** Isolation MUST NOT
  force a cold or non-incremental build. The branch inherits the base's
  incremental compilation state (via FSS-REQ-WARM1) and continues from it.
  (Batch/CI runs may still disable incremental for disk reasons — an independent
  policy set at the invocation layer, e.g. the Justfile test recipes'
  `CARGO_INCREMENTAL=0` default with a per-run opt-out — orthogonal to this
  requirement.)
- **FSS-REQ-WARM5 (the session's build environment is PRESERVED from the
  launcher, not re-derived).** The environment inside the branch MUST resolve the
  same build-cache locations and toolchain as a host build — `CARGO_TARGET_DIR`,
  `CARGO_HOME`, `XDG_CACHE_HOME`, and the pinned compiler/toolchain on `PATH`.
  These are owned by the **dev shell**, which keys `CARGO_TARGET_DIR` on
  `${XDG_CACHE_HOME:-$HOME/.cache}/ah/cargo-target/<first 16 hex of the SHA-256 of
the canonical repo path>` (mirroring `ah_core::workspace::workspace_id`), so a
  launcher running inside the dev shell already has them set and valid for the
  canonical path. The launch MUST **preserve** them into the session unchanged:
  it MUST NOT re-derive them (the dev shell is the single source of truth;
  re-deriving risks drift) and MUST NOT scrub or drop them. The two exec paths
  differ in how preservation is achieved and MUST both honor it:
  - a raw (no-sandbox) exec inherits the launcher's environment, and
    `CARGO_TARGET_DIR` is **not** an internal/scrubbed variable, so it is
    preserved as-is;
  - a sandboxed exec passes only an allowlisted bounded environment, which today
    admits `XDG_CACHE_HOME`/`CARGO_HOME`/`RUSTUP_HOME`/`GOPATH`
    (`sandbox-fs` `DEFAULT_TOOL_CACHE_DIRS`) but **not `CARGO_TARGET_DIR`**; the
    allowlist MUST be extended to carry `CARGO_TARGET_DIR` or sandboxed branch
    builds go cold.

  A launch whose launcher does **not** have these set — `ah` started outside the
  dev shell — has nothing to preserve and builds cold into a per-directory
  default (`./target`); establishing the dev environment for the launcher is
  therefore part of the contract. (The current non-conformance for launchers that
  trust a foreign `IN_NIX_SHELL` is tracked in
  [the dev-shell launcher issue](../../issues/2026-10-29-dev-shell-launchers-trust-any-in-nix-shell-so-a-host-home-launch-from-a-foreign-nix-shell-builds-cold.org).)

### Mechanism

1. **Cache inside the snapshotted subtree.** The build cache lives under a
   directory the provider snapshots — for the ZFS/Btrfs home-clone path, the
   shared cache root under `~/.cache` (`CARGO_TARGET_DIR` and `CARGO_HOME` default
   beneath `${XDG_CACHE_HOME:-$HOME/.cache}/ah/`), which is inside the cloned
   dataset. The clone therefore contains the warm cache as a CoW copy of the
   base's blocks at its usual path ("the whole dataset — sibling repositories,
   caches — is the clone's copy at its usual paths"). A cache in a dataset of
   its own is cloned with the workspace instead
   ([§ The datasets of a workspace](#the-datasets-of-a-workspace)).
   (FSS-REQ-WARM1)
2. **Path preservation validates the inheritance.** The branch is mounted at the
   base's canonical path (Linux: mount namespace + bind/mount-over of the clone;
   macOS/Windows: AgentHarborFS path-preserving mount), so `CARGO_TARGET_DIR`
   (keyed on the canonical path) resolves to the same id and every absolute path
   cargo fingerprints is identical to the host's; inherited artifacts validate
   instead of rebuilding. (FSS-REQ-WARM2)
3. **Writes diverge into the branch.** CoW semantics send the branch's new blocks
   (fresh artifacts, incremental data) to the branch's own storage; the base and
   siblings are untouched. Teardown destroys the branch's dataset/subvolume/branch
   and reclaims exactly those divergent blocks (the `cleanup_token` path).
   (FSS-REQ-WARM3)
4. **Environment preservation, not re-derivation.** The dev shell computes the
   build-cache environment once, keyed on the canonical path, when the launcher
   enters it. The launch carries that environment through to the agent unchanged:
   on a raw exec by inheritance (the scrub list excludes the tool-cache and
   target variables), and on a sandboxed exec by the bounded-environment
   allowlist (which MUST list `CARGO_TARGET_DIR` alongside the other tool-cache
   variables). Because path preservation makes those exact paths valid inside the
   branch, the preserved `CARGO_TARGET_DIR` points at the CoW-inherited warm
   cache, so both `just`-mediated and bare `cargo` builds are warm. `ah`
   deliberately does **not** recompute these paths itself — the dev shell is their
   single source of truth, and preserving them keeps the two in agreement without
   duplicating the derivation. (FSS-REQ-WARM4, FSS-REQ-WARM5)

### Why Git-worktree isolation cannot be warm

A Git worktree is a separate directory at a **different** absolute path, not a
CoW view at the canonical path. It therefore fails FSS-REQ-WARM2 (cargo
fingerprints differ → full rebuild) and has no CoW inheritance for
FSS-REQ-WARM1. Git isolation is the correctness fallback where no CoW provider
or path-preserving mount is available; it is cold by construction, and callers
that need warmth MUST use a CoW provider with path preservation.

## What a ZFS Branch Keeps on Disk

☐ _Planned in [Task-Resource-Management M23](../../milestones/Task-Resource-Management.milestones.org); not implemented yet. Until then a branch pins the whole dataset its workspace lies in._

A ZFS branch keeps the old version of every file of its source datasets that
is changed or deleted after the branch was made. It therefore takes a
snapshot of as little as it can: the dataset of its workspace, and the
datasets of the build caches that workspace uses. When each of these is a
dataset of its own, a branch contains only its workspace and its build cache,
and nothing else on the host stays on disk because of it.

What a branch can pin is bounded by the size of those datasets when it was
made, and it lasts until the branch is deleted.
[`ah branch list`](../CLI/snapshot.md#ah-branch) shows the amount.

### Why the origin snapshot stays

The snapshot a branch was made from is neither dropped nor promoted away while
the branch lives:

- **ZFS does not allow it.** A snapshot with a clone cannot be destroyed
  ([zfs-destroy(8)](https://openzfs.github.io/openzfs-docs/man/master/8/zfs-destroy.8.html)).
  A deferred destroy (`-d`) only marks it, to go with its last clone.
- **It would free little.** Most old blocks are still files of the branch, and
  stay allocated as long as anything refers to them. Only what both sides have
  replaced since is held by the snapshot alone.
- **A promote only moves the snapshot.** `zfs promote` makes the clone the
  owner of the snapshot and the source its dependent
  ([zfs-promote(8)](https://openzfs.github.io/openzfs-docs/man/master/8/zfs-promote.8.html)).
  The same blocks are then charged to the branch, and the user's workspace
  depends on it. Promotion is used for one purpose only: a deleted branch hands
  its snapshot to a child that needs it
  ([snapshot.md § ah branch](../CLI/snapshot.md#ah-branch), `delete`).
- **A full copy** (`zfs send | zfs receive`) would end the sharing, but it
  costs the whole dataset at every create, which FSS-REQ-WARM1 forbids.

So the lever is what the snapshot covers, not how long it is listed.

### The datasets of a workspace

A workspace that branches cheaply has this layout, all in one pool and at the
paths the files already have:

| Dataset           | Holds                                                                                                                       | Belongs to     |
| ----------------- | --------------------------------------------------------------------------------------------------------------------------- | -------------- |
| workspace         | the directory a branch must contain: the repository, or the workspace root with its sibling repositories                    | this workspace |
| build output      | the workspace's own output outside the tree, such as its `CARGO_TARGET_DIR`                                                 | this workspace |
| shared tool cache | one tool's cache that several workspaces use, such as `CARGO_HOME` or a Go build cache; one dataset for each such directory | the host user  |

Build output inside the tree (`target/`, `node_modules/`) is part of the
workspace dataset and needs nothing more. A clone never includes child
datasets, so a cache dataset may lie below another dataset without being
pinned by its branches.

The workspace's record names the cache datasets its branches include. It is
written when the workspace gets its own dataset
([below](#giving-a-directory-its-own-dataset)), and the user can change it.

**Making a branch.** `ah branch create` snapshots and clones the workspace
dataset and each recorded cache dataset, and the branch's view mounts each
clone over the path of its source:

- _FSS-REQ-WARM1:_ every cache is inherited by copy-on-write. The cost is one
  snapshot, one clone and one mount for each dataset, whatever its size.
- _FSS-REQ-WARM2:_ every path is the one the host uses, so the cache keys
  match. File times are the source's too.
- _FSS-REQ-WARM3:_ the branch writes to its own clones only. The record gives
  an answer for each tool-cache directory outside the workspace
  (`XDG_CACHE_HOME`, `CARGO_HOME`, `GOPATH` and the others of the
  [default tool-cache overlays](../Sandboxing/Local-Sandboxing-on-Linux.md)):
  include it, or leave it out. For `XDG_CACHE_HOME` the answers are given for
  the directories in it, never for the whole, and `CARGO_TARGET_DIR` always has
  one. The most specific answer wins: a recorded cache is mounted over an empty
  parent. A cache the user left out is empty in the branch. One without an
  answer, because it is new, falls under the open point
  [below](#a-workspace-or-cache-still-in-a-larger-dataset). For a cache with an
  answer, the live directory is never used.
  Agent Harbor's own directories stay live as
  [snapshot.md § ah branch exec](../CLI/snapshot.md#ah-branch-exec) says.
- _FSS-REQ-WARM4:_ incremental state is part of the build output and is cloned
  with it.
- _FSS-REQ-WARM5:_ the cache variables pass through unchanged. `ah` reads
  their values to find the caches and never sets others.

Inside a branch, the sources are that branch's own clones, so a stacked branch
inherits the caches of its parent branch, not the host's.

Files outside these datasets are the host's live files in the branch's view, as
files outside the workspace's dataset are today. With a whole home in one
dataset the branch had its own copies of them. The command that makes the
layout says so before it changes anything.

**One moment for all.** The snapshots are taken with one `zfs snapshot` command
that names every dataset. ZFS makes all snapshots of one request in one pool in
a single step
([`dsl_dataset_snapshot`](https://github.com/openzfs/zfs/blob/master/module/zfs/dsl_dataset.c)).
So the branch never holds an old source beside output that was built from a
newer one, which a tool that compares file times, as
[Cargo](https://doc.rust-lang.org/nightly/nightly-rustc/cargo/compiler/fingerprint/index.html)
does, would take as current. A cache in another pool is snapshotted before the
workspace: a file edited in between is then newer than the cache and is rebuilt.

**Snapshots a branch can be made from later.** `ah snapshot create` and the
snapshots of a session cover the same datasets in the same way, as one set
under one snapshot id. The rule on
[what a retained snapshot may capture](#what-a-retained-zfs-snapshot-may-capture)
applies to the workspace, and a recorded cache counts as owned when it is the
root of its dataset. A set is kept or deleted as a whole, also by the cleanup's
age and count limits. `ah branch create --from-snapshot` uses the caches of
that set and never today's. Any cache the set does not hold starts
empty, and `create` says so.

**Deleting it.** Each clone with its origin snapshot is one cleanup obligation,
and all of a branch's obligations are recorded before the first snapshot is
made. The ownership rules are in
[Durable-Execution-State-and-HA.md](../Durable-Execution-State-and-HA.md) and
[Task-Resource-Management.md](../Task-Resource-Management.md) §4.
`ah branch delete` removes all of them, or fails and can be repeated. For a
branch with children it promotes and charges once for each dataset. Nothing a
branch built returns to the host's caches. The source datasets belong to the
user: no branch command and no cleanup pass destroys one. A tool or script that
empties a cache works as before. The space of the emptied files returns when
the last branch that inherited them is gone.

**A cache on a file system without copy-on-write** cannot be inherited. It
starts empty in the branch, and `create` says so.

**An empty cache directory** of a branch lies in Agent Harbor's state directory
on the host. It keeps what the branch writes between two `ah branch exec` runs,
starts empty again in a stacked branch, and is deleted with its branch.

**Without privileges.** Making, mounting and destroying datasets goes through
the snapshots daemon, which accepts a request only for directories that belong
to the caller. On Linux an ordinary user cannot mount a dataset even with
delegated permissions
([zfs-allow(8)](https://openzfs.github.io/openzfs-docs/man/master/8/zfs-allow.8.html)).
Without the daemon there are no ZFS branches at all, as today.

### Why this layout

Each design is judged by what a branch keeps on disk, what it contains, and
whether FSS-REQ-WARM1 to FSS-REQ-WARM5 hold.

| Design                                           | What a branch pins                                                 | What a branch contains                                                   | Cost of a create                      | Shared caches                                             | Result                                                                                                                                                                                                              |
| ------------------------------------------------ | ------------------------------------------------------------------ | ------------------------------------------------------------------------ | ------------------------------------- | --------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Today: the enclosing dataset**                 | everything in it, often the whole home                             | everything in it                                                         | one clone                             | cloned with every branch                                  | Warm, but pins and contains far more than the branch needs.                                                                                                                                                         |
| **A. Every cache inside the workspace dataset**  | the workspace and its caches                                       | the workspace and its caches                                             | one clone                             | each workspace needs its own copy of every download       | Rejected: tools write outside the tree by default, so `ah` would have to set their paths (FSS-REQ-WARM5 forbids it). A retained snapshot of the workspace would pin the caches too.                                 |
| **B. One dataset for the whole cache directory** | the workspace, and the build output of every workspace on the host | the workspace, and the caches of every program and workspace of the user | two clones                            | cloned with every branch                                  | Rejected: build output is what changes most, so a branch would go on pinning and containing files of other workspaces.                                                                                              |
| **C. A dataset for each cache** (chosen)         | the workspace, its own output, and the shared caches it uses       | the same, and nothing else                                               | one clone for each dataset, a handful | cloned with every branch that uses them; mostly downloads | Meets FSS-REQ-WARM1 to FSS-REQ-WARM5 with the paths as they are.                                                                                                                                                    |
| **D. Copy the cache into the branch**            | the workspace                                                      | the workspace and the copied caches                                      | grows with the number of files        | copied                                                    | Rejected by FSS-REQ-WARM1. Even when the copy shares blocks, it creates every file: [one published case](https://helix.ml/blog/zfs-clones-for-agent-infrastructure) took almost six minutes for 1.29 million files. |

In all of them, paths are preserved by the branch's view, and the branch's
owner deletes what the branch made.

Other tools take the same course where they have the same problem:

- [OBuilder](https://github.com/ocurrent/obuilder/blob/master/lib/zfs_store.ml),
  a build tool on ZFS, keeps each named cache in a dataset of its own and gives
  every build a clone of its latest snapshot. It then makes the clone the new
  cache when no other build was faster. That last step is left out here,
  because FSS-REQ-WARM3 forbids a branch to change the base's cache.
- [LXD](https://canonical.com/lxd/docs/latest/reference/storage_zfs_internals/)
  cannot destroy a deleted image that instances were cloned from. It renames
  the dataset and removes it with its last instance: the origin stays there too.
- [BuildKit](https://github.com/moby/buildkit/blob/1e14e513236d79803c79478a8720635967a34be4/frontend/dockerfile/docs/syntax.md)
  offers one cache to all writers, a lock, or a private cache for each writer.
  The first is what FSS-REQ-WARM3 rules out, and a lock would make branches
  wait for each other.

### A workspace or cache still in a larger dataset

☐ _Open: what `--fs-snapshots auto` does here is not settled. Until it is, `auto` clones the enclosing dataset as it does today._

A repository that is a plain directory of the home dataset has none of the
datasets above until the user runs the command below. `auto` can do one of three
things:

| `auto`                                         | What a branch contains and pins                                                                                | Builds in the branch                                                                                                                                                                                      |
| ---------------------------------------------- | -------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **goes on as today**, and names the dataset    | the whole enclosing dataset                                                                                    | Warm: the caches in that dataset are inherited with it.                                                                                                                                                   |
| **takes another provider**: Git worktree       | the files of the last commit, without uncommitted changes; pins nothing                                        | Cold in every branch: the path differs, so everything is rebuilt ([why](#why-git-worktree-isolation-cannot-be-warm)). A cache outside the repository is the host's live one, which FSS-REQ-WARM3 forbids. |
| **takes another provider**: AgentHarborFS      | the workspace, read through to the live directory, so later changes on the host can show through; pins nothing | Warm only for output inside the workspace. A cache outside it is the host's live one, which FSS-REQ-WARM3 forbids, or starts cold. On Linux `auto` takes it only where its mount exists already.          |
| **stops with an error** that names the dataset | no branch is made                                                                                              | None are cold. The user first gives the directory its own dataset, or names `--fs-snapshots zfs` to go on as today.                                                                                       |

The same question arises for a single cache when the workspace has its own
dataset already. There, going on as today means that the branch uses the host's
live cache: warm, but against FSS-REQ-WARM3. The other choices are to clone the
dataset the cache lies in, which pins and contains all of it, to start that
cache empty, or to stop with an error.

The first three rows cost the same under every design, because the layout is not
there yet. After an error, the designs differ in what the user has to move once:

| Design | Moved once                                                                             | Builds afterwards                                                                             |
| ------ | -------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------- |
| A      | the workspace, with its caches at new paths                                            | The first build on the host is cold, because the path of the build output changed; then warm. |
| B      | the workspace, the whole cache directory, and any cache outside it, such as `~/.cargo` | Warm.                                                                                         |
| C      | the workspace, its build output, the caches it uses                                    | Warm.                                                                                         |
| D      | the workspace                                                                          | Warm, after every create has copied the caches.                                               |

### Giving a directory its own dataset

[`ah workspace dataset create <PATH>`](../CLI/workspace.md#ah-workspace-dataset)
moves an existing directory into a new dataset at the same path. It works for a
workspace and for a cache directory. Only this command does it, for the
directories the user names or confirms. `ah branch create` never does.

1. **Check.** The path must be a directory of the caller, on ZFS. When it is
   the root of a dataset already, nothing is moved and only the caches are
   recorded. The command refuses, and names the cause, when something is
   mounted below the directory or when the pool has less free space than the
   directory holds. It prints the directories it will move with their sizes,
   and asks.
2. **Copy.** The daemon records the intent and creates the dataset below the
   one the directory lies in, so it inherits that one's properties, encryption
   included. The mount point is the exception: it is set on the new dataset. The
   dataset is first mounted at a staging path beside the directory. The copy
   keeps owners, modes, times, links, extended attributes, ACLs and sparse
   files. The original is only read.
3. **Verify.** Copy and original are compared: names, metadata and content.
   What changed since is copied again and compared again.
4. **Switch.** No process may have an open or mapped file or its working
   directory in the original. When one has, the command names it (pid, name,
   user), changes nothing and can be run again. Otherwise the daemon swaps the
   original with an empty directory in one step (`renameat2` with
   `RENAME_EXCHANGE`). The empty directory belongs to root and takes no writes,
   so nothing can be created at the old path in the meantime. The original is
   now `<name>.before-dataset` beside it. The daemon looks for such processes
   once more, and if it finds one, it swaps back. Then it compares again by
   size, modification time and change time, copies what was written since step
   3, and records the state of the original. Only then is the dataset mounted
   at the old path.
5. **Keep.** The original stays under its new name until the user runs
   `ah workspace dataset finish <PATH>`. Until then the files take their space
   twice, and the command says so. `finish` first compares the original with
   the state recorded in step 4. When something was written to it since, it
   names the files and deletes nothing.

**After a reboot.** The daemon mounts a dataset it moved at its path when it
starts, unless the host has done so already. When the parent is not mounted or
the encryption key is not loaded yet, it tries again as soon as they are, and
before it serves a request for that path. `ah workspace dataset show` reports a
dataset that is not mounted, with the reason. Below a parent with
`mountpoint=legacy`, only the daemon mounts it (`canmount=noauto`), because the
host could otherwise mount it before the parent. The empty directory under the
mount takes no writes, so a program that runs too early fails and does not
write files that the mount would hide.

What can go wrong:

- **The disk fills up during the copy.** The command stops, destroys the
  unfinished dataset it made, and leaves the original as it was.
- **An interruption before the switch.** The original is in place and in use.
  Running the command again continues the copy; `undo` removes it.
- **An interruption during the switch.** For a short time the old path shows the empty directory.
  The recorded intent says how far the switch got, and the daemon completes it
  or swaps the original back when it starts, before it serves a request.
- **Undo after the switch.** `ah workspace dataset undo <PATH>` puts the
  original back. It refuses when files in the dataset changed since the switch,
  and names them, because the original does not have those changes. It also
  refuses while a branch or snapshot was made from the dataset, and names it.

The new dataset's name is printed, because a host backup that lists datasets by
name does not include it by itself.

## Configuration

Two top‑level options select snapshotting and working‑copy strategies. Both default to `auto`.

- fs-snapshots: `auto|zfs|btrfs|agentharborfs|git|disable`
- working-copy: `auto|cow-overlay|worktree|in-place`

Mapping:

- CLI flags: `--fs-snapshots` and `--working-copy`
- Env: `AH_FS_SNAPSHOTS`, `AH_WORKING_COPY`
- TOML: under `[fs]` in [Configuration.md](../Configuration.md) and JSON Schema

Rationale: Users may prefer a Git worktree–based flow even when a more efficient CoW setup is available, or enforce `worktree` mounting to avoid per‑process mounts.

### Continuous snapshots are opt-in

`fs-snapshots` answers two questions, and only the first one has a default:

1. **Which provider prepares an isolated working copy** (a CoW overlay, a
   worktree). `auto`, the default, selects one as described below; isolated
   working copies keep working with no flag at all.
2. **Whether the session takes continuous snapshots** — a snapshot after every
   file-changing tool call, taken by the agent's snapshot hook
   (`ah agent fs snapshot`), and the REST server's automatic per-event
   snapshots of a session's workspace. These are **off by default on every
   launch path**: `ah agent start` and the direct launchers (`ah claude`, …),
   `ah task`, sessions the TUI and the REST server create, and sandboxed
   launches.

Continuous snapshots are on only when the user opts in, by **naming a
provider**: `--fs-snapshots zfs|btrfs|git|agentharborfs…` on the launch, or —
when the flag is absent or `auto` — the `fs-snapshots` configuration key (or
`AH_FS_SNAPSHOTS`) naming one. `auto` selects a provider for workspace
preparation but does not opt in, so an orchestrator that forwards the default
`auto` (the TUI, `ah review`, the task executor) never turns snapshots on
behind the user's back. `disable` always means no snapshot of any kind. A
REST session opts in by naming a provider in its workspace's
`snapshot_provider`; a working-copy mode or no value there means off, and the
REST executor tells an agent it launches `--continuous-snapshots off` when it
names a provider only to prepare an overlay (`--continuous-snapshots on|off`
is a hidden orchestrator override on `ah agent start`).

The decision is recorded on the session's workspace record as
`continuousSnapshots` (`on` or `off`;
[CLI/README.md § Session Workspace Recording](../CLI/README.md#session-workspace-recording)).
A launcher records its own launch's decision, the one it exports as
`AH_CONTINUOUS_SNAPSHOTS`, only when the record holds none yet; the REST server
records it for a session it creates from a request, `on` when the request
names a provider in `snapshot_provider`, and the agent its executor then
launches (`--continuous-snapshots off`, which only keeps the agent's own hook
quiet) does not overwrite it. A record with no `continuousSnapshots` key is
off.

For the REST server's automatic per-event snapshots, `on` is necessary, not
sufficient: the server takes them only for a session it created itself from a
request whose record says `on`. A session whose launch recorded its own
workspace — a direct launch on ZFS, Btrfs or AgentHarborFS, a `--branch`
launch, an ACP launch in place or in a clone — takes its continuous snapshots
through its own hook when it opted in, and the server takes none for it.
Whether the server created a session is a fact of the session, persisted with
it; a session persisted without it counts as not created by the server. The
server never infers the decision from the recorded `snapshotProvider`, which
names the provider that made the workspace
(`zfs|btrfs|agentharborfs|git|disable`), so a session whose provider was
selected only to prepare its workspace (an `auto` that picked one) is not
snapshotted.

What an opted-out launch does, and does not do:

- It installs **no per-tool-call snapshot hook**. The turn-boundary hooks
  (`ah agent fs snapshot --activity awaiting-input|resumed`) only notify the
  session recorder and stay installed.
- It exports `AH_CONTINUOUS_SNAPSHOTS=off` to the agent (`on` when opted in).
- An opted-in launch's hook names its provider
  (`ah agent fs snapshot --fs-snapshots <provider>`), so it needs no other
  signal.

`ah agent fs snapshot` itself takes a snapshot only when asked to, decided
before any provider is consulted: `--fs-snapshots` on its own command line
(`disable` skips, any other value takes); otherwise
`AH_CONTINUOUS_SNAPSHOTS` from the launch (`off` skips even when the
configuration names a provider, so a snapshot hook an older build left in a
settings file takes nothing under a launch with `--fs-snapshots disable`);
otherwise an explicit provider context — a sandbox context, a branch's
`AH_SNAPSHOT_PROVIDER`, or a configured provider. With none of these it takes
nothing, says why on stderr, and exits 0 (a hook must not fail the agent's
tool call).

A hook that was asked for a snapshot and fails to take one, whatever its exit
status, reports the reason to the session's recorder, which records it as a warning in
the session's log
([ah-agent-record.md § Snapshot IPC](../ah-agent-record.md#8-snapshot-ipc)).
An unrecorded launch (`--no-record`) has no such log. A hook whose working
directory is gone, or that the agent stops at its timeout, reports nothing.

Rationale: per-tool-call snapshots multiply with the agent's activity, and on
a CoW filesystem each one pins the data it captures. Taken by default, they
filled a fleet host: an `ah claude --fs-snapshots disable` launch still
installed the hook, which auto-detected ZFS and took a retained snapshot of
the user's whole home dataset after every Bash or Edit call — 6,685 snapshots,
2.9 TB
([milestone HSL1](../../milestones/2026-11-02-Host-Home-Snapshot-Leak.milestones.org)).

### What a retained ZFS snapshot may capture

A ZFS snapshot always captures a whole dataset, and a retained one pins every
block of it for as long as it exists. A retained snapshot is therefore taken
only of a dataset the session **owns**:

- the working directory **is** the dataset's mount point, or
- the dataset is an Agent Harbor workspace of this deployment — its
  `ah:owner` is this deployment and it carries an `ah:lifecycle`, both set
  locally (inherited values never count): a session clone or a branch.

A working directory that is only a subdirectory of a larger dataset — a
repository in the user's home — is refused before anything is asked of the
snapshots daemon, with an error that names the dataset and its mount point and
offers the ways out: an isolated working copy (`--working-copy auto`), a
dataset of the workspace's own, or `--fs-snapshots git`. The check is part of
the ZFS provider's retained-snapshot planning, so every caller (snapshot hooks,
`ah agent fs snapshot`, the REST server's automatic snapshots) is bound by it.
Workspace preparation is unaffected: a CoW clone of the enclosing dataset is a
new dataset the session owns. A build cache that is the root of its own dataset
and is recorded for the workspace is owned too
([§ The datasets of a workspace](#the-datasets-of-a-workspace);
☐ _planned, not implemented yet_).

## Provider Selection (Auto)

Auto detection evaluates all available providers and picks the highest‑scoring capability for the host repo and requested working‑copy mode:

0. Disabled (explicit): bypass snapshotting entirely; Time‑Travel FsSnapshots disabled. No snapshot hook is installed and `ah agent fs snapshot` takes nothing under such a launch (§"Continuous snapshots are opt-in")
1. ZFS (dataset or ancestor dataset writable): cow-overlay through clone +
   bind. Linux; on macOS experimental, considered only when explicitly
   enabled.
2. Btrfs subvolume: cow-overlay through subvolume snapshot + bind. Linux
   only.
3. AgentHarborFS: cow-overlay on Linux (FUSE), macOS (FSKit) and Windows
   (WinFsp). It scores as preferred when its host can
   be brought up for the path, and below Git otherwise. Interpose mode is
   experimental on all three, and on a host and in a VM guest it is
   considered only when named. In a devcontainer it is the provider of the
   branch commands
   ([CLI-FS-Snapshot-Provider-Selection.md § Inside a devcontainer](../CLI-FS-Snapshot-Provider-Selection.md#inside-a-devcontainer)).
   <!-- Amended by D7″; approved by Zahary Karadjov, 2026-11-21 (G6 v5). -->
4. Git‑based snapshots: supports Worktree and In‑Place; does not support Cow‑Overlay. When Cow‑Overlay is requested and only Git is available, the orchestrator SHALL either select AgentHarborFS (if available) or fall back to Worktree with a diagnostic.

Working‑copy compatibility:

- When `workingCopy = InPlace`, select providers that support in‑place capture (e.g., Git commit‑tree with a temp index; ZFS/Btrfs native snapshots). Do not select providers that require a separate user‑space mount for isolation.

Diagnostics surface detection notes and the final decision in `ah doctor` and verbose logs.

## Workflow Overview

1. Prepare workspace (independent writable copy or in‑place):
   - ZFS/Btrfs: create snapshot + clone/subvolume snapshot
   - AgentHarborFS: create branch from base snapshot and bind process
   - Git: create a dedicated worktree/branch at a snapshot commit
   - In‑Place: no workspace preparation; run on the original working copy; when continuous snapshots are opted into, the provider may still capture snapshots in place (Git; ZFS/Btrfs only of a dataset or subvolume the session owns, §"What a retained ZFS snapshot may capture")

2. Working copy mode:
   - Cow‑overlay: mount/bind so the agent sees the workspace at the original repo path with CoW isolation
   - Worktree: run agent in the provider’s workspace directory (a separate checkout of the same repository, sharing its Git data)
   - In‑Place: run directly in the original working copy (no isolation), while still allowing snapshots when supported

## Rationale: Typed options vs. “stringly” options

The trait intentionally omits loosely‑typed `opts` maps. Common behavior is captured by strongly‑typed parameters (`WorkingCopyMode`) and provider selection occurs before invoking the trait. Any provider‑specific knobs MUST be configured when constructing the concrete provider (e.g., a `GitProvider::new(GitConfig { include_untracked: bool, worktrees_dir: PathBuf })`). This keeps the cross‑provider trait stable, strongly typed, and testable, while still allowing rich provider‑specific configuration via constructors/builders.

## State Persistence Integration

Before launching a local agent session, AH writes session workspace information to the local state DB (see State Persistence):

- Selected `provider` (zfs|btrfs|agentharborfs|git|disable) and `workingCopy` mode
- `workspace_path` (when applicable): where the agent's processes run — the source path for a working copy bound over it, with the working copy's own path recorded beside it
- `continuousSnapshots` (`on|off`), the launch's opt-in decision (§"Continuous snapshots are opt-in")
- `cleanup_token` (for robust teardown)
- Provider details in metadata JSON; for Git this includes the shadow repo/worktree base directory; for AgentHarborFS, the branch id and the `transport` the branch was made through

This record is created before the agent process starts and updated as snapshots/branches are created (rows in `fs_snapshots`).

3. Snapshot during session: `snapshot_now(label)` records points for Agent Time‑Travel

4. Branch from snapshot (intervene): create a new writable workspace using `branch_from_snapshot`

### ZFS Resource Reconciliation

ZFS workspaces create real datasets and snapshots that can consume disk until
they are destroyed. The `cleanup_token` is the normal teardown handle, but it is
not sufficient by itself when the AH process, the agent process, or the
filesystem-snapshots daemon crashes before cleanup runs. ZFS resources therefore
follow the same durable-resource safety principles as cloud/local VM leases in
[Durable-Execution-State-and-HA.md](../Durable-Execution-State-and-HA.md):

- intent before action: the orchestrator records the intended snapshot/clone
  names before creating them;
- confirm before terminal: cleanup is complete only after the clone/snapshot is
  no longer listed by ZFS;
- nothing left holding the clone: a session's teardown first stops the
  processes the agent left in its branch view, and only the post-session destroy
  of the clone's dataset waits out a busy target — see
  [Task-Resource-Management.md § Processes a session leaves behind](../Task-Resource-Management.md#processes-a-session-leaves-behind);
- reconciliation: AH can inventory resources named with provider-owned
  temporary-resource patterns (`ah_snapshot_*` snapshots and `-ah_clone_`
  clone datasets by default, plus explicitly opted-in `-ah_branch_` clone
  datasets and `ah_session_*` snapshots) and compare them with live
  session/snapshot metadata.

The operator/debugging CLI surface for local reconciliation is
`ah gc zfs-snapshots`. It performs a dry run by default, destroys eligible
clone datasets before eligible backing snapshots when `--apply` is passed,
supports `--dataset-prefix` scoping, and applies a conservative minimum-age
guard (`--min-age-hours`, default 24) before destructive cleanup. Resources
with missing or unparseable ZFS creation times remain protected unless the
operator explicitly passes `--min-age-hours 0`. The default temporary-resource
sweep excludes `ah_session_*` snapshots unless `--include-session-snapshots` is
set and excludes persistent `-ah_branch_` clone datasets unless
`--include-branch-clones` is set. Session snapshots and branch clone datasets
may be legitimate persistent/reused anchors, so automated reapers must consult
the session/snapshot metadata store before deleting them.
After an `--apply` run, the command also sweeps the temporary mount root for
empty mount-point directories whose clone dataset no longer exists and removes
them with `rmdir`; directories that are non-empty, younger than a few minutes,
or belong to a dataset that still exists are never touched.

### Reaping orphaned AgentHarborFS FUSE mounts

The ZFS reaper above keys on clone-dataset existence, which does not describe a
FUSE mount: when an `agentharborfs-fuse-host` dies without an orderly teardown
(a daemon crash, an idle-exit under `--idle-exit-after`, or an OOM kill) it
leaves behind (a) a kernel mount entry whose `/dev/fuse` connection is severed —
any access returns `ENOTCONN` ("transport endpoint is not connected") — and (b)
a `fuse-runtime/status.json` frozen in a non-terminal state (`starting`). The
supervisor's own cleanup retries "until gone", so it cannot run once its daemon
is gone, and nothing else reaped the residue, so it accumulated across daemon
restarts.

The `ah-fs-snapshots-daemon` therefore runs a **startup reaper** for
AgentHarborFS FUSE residue:

- It sweeps `/proc/self/mountinfo` for `agentharborfs-*` FUSE mount points,
  lazily unmounts (`fusermount -u -z`) and `rmdir`s every one whose endpoint
  reports `ENOTCONN` **and** which no live process serves, and leaves every
  other mount untouched. A severed FUSE connection is an unambiguous signal
  that the host is gone — a live host always answers `statfs` — so this is the
  dead-mount analogue of the ZFS reaper's "clone no longer exists" predicate and
  needs no wall-clock age guard; the no-owning-process check is the belt-and-
  suspenders guard against racing a host being (re)started.
- It transitions this daemon's own `status.json` from a non-terminal state to a
  terminal `failed` (resetting `restart_count`) and removes the stale
  `agentharborfs-fuse-host.pid` when the recorded mount is gone and the recorded
  pid is dead, so `ah health` and status queries stop reporting a host that is
  not there. A min-age guard (a status younger than a couple of minutes is left
  alone) protects a status a concurrent/just-started instance may be mid-write
  on, mirroring the "younger than a few minutes … never touched" guard above.

## Git‑Based Snapshots (Summary)

Git provider captures the working state as a commit without mutating the user’s branch, then uses `git worktree` for writable workspaces. Details are in "[Git-Based-Snapshots.md](Git-Based-Snapshots.md)". Key properties:

- Zero changes to the primary index and branch; uses a separate temporary index (`GIT_INDEX_FILE`) and `git stash create`/`commit‑tree` to capture staged + unstaged changes. Untracked files can be included via an opt‑in mode that enumerates untracked paths into the temporary index.
- Snapshot refs are stored under `refs/ah/sessions/<session>/snapshots/<n>`; writable branches under `refs/ah/branches/<session>/<name>`.
- Path‑preserving requires an AgentHarborFS bind mount or Linux mount namespace tricks; otherwise runs as a worktree.

## Integration with Agent Time‑Travel

Time‑Travel associates `SessionMoment`s with `SnapshotRef { id, provider }`. Seeking mounts the snapshot read‑only; branching calls `branch_from_snapshot`. The provider choice is opaque to the UI. See [specs/Agent-Time-Travel.md](../Agent-Time-Travel.md).

## Platform Strategies (Updated)

- Linux: ZFS, Btrfs and AgentHarborFS (FUSE) are all CoW providers, and
  selection picks the best one for the path. Git is the portable fallback.
- macOS: AgentHarborFS (FSKit) is the CoW provider. ZFS is experimental
  and hidden. Git is the fallback (worktree).
- Windows: AgentHarborFS (WinFsp) is the CoW provider. Git is the fallback
  (worktree).
- Interpose mode is experimental on all three platforms.
- Remote/VM: the same provider selection runs remotely; persistent sync (Mutagen) recommended for host↔VM file transfer.

## Provider Directory Layout

Each provider stores ephemeral workspaces and metadata under user-owned cache directories to persist across boots and avoid `/tmp` cleanup issues.

| Provider      | Directory                    | Purpose                                      |
| ------------- | ---------------------------- | -------------------------------------------- |
| ZFS           | `~/.cache/ah/zfs/`           | Clone mountpoints and session metadata       |
| Btrfs         | `~/.cache/ah/btrfs/`         | Subvolume snapshots                          |
| Git           | `~/.cache/ah/git-shadows/`   | Shadow bare repositories with shared objects |
| Git           | `~/.cache/ah/git-worktrees/` | Worktree materializations                    |
| AgentHarborFS | `~/.cache/ah/agentharborfs/` | Branch metadata and socket paths             |

Rationale: Using `~/.cache/ah/` rather than `/tmp` ensures:

- Persistence across reboots for session recovery
- User-owned permissions without privilege escalation
- Isolation from system tmpfs cleanup policies
- Consistent location across all providers

On systems where `~/.cache` is unavailable, providers fall back to platform-appropriate alternatives (e.g., `~/Library/Caches/ah/` on macOS).

### Daemon Architecture and Runtime Paths

The `ah-fs-snapshots-daemon` is a privileged helper process that manages filesystem operations requiring elevated permissions (ZFS/Btrfs snapshots, FUSE mounts). The daemon is **required on Linux and macOS** but **not needed on Windows**.

> **Why a privileged daemon, and not Linux namespace delegation.** OpenZFS has a
> Linux-only delegation mechanism (`zoned` / `zfs zone <nsfile> <dataset>`,
> `zfs-zone(8)`) that lets a user namespace administer a delegated dataset —
> create, snapshot, clone, destroy, and mount it — without being privileged on
> the host. The sandbox already creates user namespaces, so this looks like a way
> to drop the daemon. It was investigated in October 2026 and **deliberately not
> adopted**; the design above is a choice, not an oversight.
>
> The decisive reason is that delegated management requires the namespace to hold
> `/dev/zfs`, and a sandbox runs untrusted agent code. A disclosed, unfixed
> OpenZFS capability-scoping flaw evaluates `CAP_SYS_ADMIN` against the caller's
> own user namespace even for host-wide pool operations, so a namespace holding
> `/dev/zfs` is reported to reach pool create/destroy/import/export. Today's
> design — sandboxes never see `/dev/zfs`, the daemon performs every ZFS
> operation — keeps that surface out of the sandbox.
>
> Two secondary findings bound any future attempt: zoning is **not inherited** by
> nested namespaces, so each sandbox would need its own privileged `zfs zone`
> (which the unlimited-depth sandbox tree makes a per-invocation cost); and a
> zoned dataset cannot have `mountpoint` set from inside, so mounting must use
> legacy `mount -t zfs`. Delegation _is_ able to serve one branch to many
> sandboxes — a single dataset can be zoned to several namespaces and each can
> manage it — so the multiplicity requirement is not the obstacle.
>
> This should be revisited when OpenZFS ships `zoned_uid` (merged to master
> April 2026, unreleased as of 2.4.4), which delegates to **all namespaces owned
> by a UID** rather than to one namespace handle.
>
> Full measurements, sources and the test-setup decisions that follow are in
> [Unprivileged ZFS branching and Linux namespace delegation](../../docs/research/Unprivileged-ZFS-Branching-And-Namespace-Delegation.md).

| Platform | Daemon Required                | Communication         | Purpose                                                                                                                                                                                                                                                                                                                                                                              |
| -------- | ------------------------------ | --------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| Linux    | Yes                            | Unix socket           | ZFS/Btrfs operations (sudo), AgentHarborFS FUSE mount                                                                                                                                                                                                                                                                                                                                |
| macOS    | Yes                            | Unix socket           | AgentHarborFS interpose transport, sandbox launch helper                                                                                                                                                                                                                                                                                                                             |
| Windows  | Not for the shipping transport | Direct ioctl (WinFSP) | The WinFSP adapter — the Windows transport intended for end users — handles the filesystem directly via ioctl and needs no `ah-fs-snapshots-daemon`. A `--fs-snapshots agentharborfs-interpose` session is the exception: it spawns a per-session `agentharborfs-daemon` over a named pipe. See [Local-Sandboxing-on-Windows.md](../Sandboxing/Local-Sandboxing-on-Windows.md) § 1.1 |

#### Platform-Specific Socket and Mount Paths

The paths below show **production** locations (no `AH_DEV_MODE`). In dev mode, a workspace identifier is inserted into paths for isolation (see Development Mode below).

**Linux:**

- Daemon socket (system service): `/run/agentharborfsd/ah-fs-snapshots-daemon`
  - Listened on by the installed service: the `ah-fs-snapshots-daemon.socket` unit of
    the native packages and installers, or the NixOS `services.agent-harbor` module.
    The socket is `root:agent-harbor` mode `0660` in a `root`-owned `0750` directory:
    connecting grants root-level snapshot, clone and mount operations on the daemon's
    allowlisted datasets, so only members of the dedicated `agent-harbor` group may.
  - Every member may use every allowlisted dataset. Scoping each allowlisted dataset
    to the users and groups that may use it, identified by the socket's peer
    credentials, is planned in
    [Privileged-Daemon.md § Per-principal ZFS dataset scoping](../Sandboxing/Privileged-Daemon.md#per-principal-zfs-dataset-scoping)
    `[status:approved]`; the group stays the gate for connecting.
  - Deliberately not `/run/agent-harbor`, which the enrollment daemon owns.
- Daemon socket (user-started daemon): `/run/user/{uid}/agentharborfsd/ah-fs-snapshots-daemon`
  - Or: `$XDG_RUNTIME_DIR/agentharborfsd/ah-fs-snapshots-daemon`
- Resolution: a client uses the system socket whenever any entry exists at that path —
  a stale or inaccessible one included, which then fails socket validation loudly
  rather than being bypassed — and the user-started socket otherwise. A daemon running
  as root with no `--socket-path` binds the system socket.
- Per-user root: `/run/agentharborfsd-users/{uid}/` for the system service,
  a sibling of the socket directory (a user-started daemon:
  `$XDG_RUNTIME_DIR/agentharborfsd-users/{uid}/`;
  `AGENTHARBORFSD_USER_ROOT` overrides the base). The daemon serves a FUSE
  mount point, an interpose runtime directory or an interpose socket only
  strictly beneath the caller's per-user root, and refuses every other path
  ([Privileged-Daemon.md § Request paths are contained](../Sandboxing/Privileged-Daemon.md#request-paths-are-contained)).
  The root and every directory above a caller's are the daemon's; clients
  create nothing there and learn the root with `ResolveUserRoot`.
- On-demand FUSE mount (one per workspace):
  `<per-user root>/agentharborfs-{workspace-hash}` (dev mode:
  `agentharborfs-{workspace-id}-{workspace-hash}`), made by the daemon and
  given to the caller. `AGENTHARBORFS_FUSE_MOUNT_POINT` names one mount point
  verbatim; the daemon refuses it unless it lies beneath the per-user root.
- Interpose session (a client that names its paths):
  `<per-user root>/interpose-sessions/{session}/agentharborfs.sock`, the runtime
  directory `{session}` made by the daemon for the caller and removed with the
  session. A request that names no paths gets `<per-user root>/interpose/`.
  `AGENTHARBORFS_INTERPOSE_SOCKET_HINT` / `AGENTHARBORFS_INTERPOSE_RUNTIME_DIR_HINT`
  are sent verbatim, under the same rule.
- A daemon that predates `ResolveUserRoot` (and per-user roots) is served the
  former paths: the FUSE mount beside `$XDG_RUNTIME_DIR/agentharborfs`, and the
  interpose runtime directory under
  `$XDG_RUNTIME_DIR/agentharborfs-interpose-sessions/`.

##### How the daemon resolves its helper binaries

The `ah-fs-snapshots-daemon` serves AgentHarborFS by spawning two separate
helper processes:

| Helper                    | Spawned for                                         | Override variable                     |
| ------------------------- | --------------------------------------------------- | ------------------------------------- |
| `agentharborfs-fuse-host` | an `agentharborfs-fuse` mount (Linux)               | `$AGENTHARBORFS_FUSE_HOST_BIN`        |
| `agentharborfs-daemon`    | an `agentharborfs-interpose` session (Linux, macOS) | `$AGENTHARBORFS_INTERPOSE_DAEMON_BIN` |

Both helpers are **part of the installed daemon tooling**, and the daemon
resolves each of them the same way: **deterministically, never through the
ambient `PATH`**. A packaged/fleet daemon runs with a scrubbed `PATH` (zfs,
btrfs, coreutils) that never carries either helper, so a bare-name lookup could
only ever fail. Resolution order for a helper named `<helper>` (first existing
executable wins):

1. The helper's override variable (table above) — an explicit path. Set but not
   naming an executable file is an error, not a fall-through.
2. Beside the running daemon — the directory of its own `current_exe()`. On
   Linux `current_exe()` resolves `/proc/self/exe` to the real binary, so this
   is the daemon's build/install directory whether it was reached through a
   bundle symlink or not. A dev build places `ah-fs-snapshots-daemon` and both
   helpers side by side in the same cargo target directory.
3. A sibling `../libexec/<helper>` (and `../libexec/agent-harbor/<helper>`) —
   the documented install layout the activation-store upgrade tests assume.
4. When the daemon is itself a cargo test binary (its directory is `deps/`),
   the profile directory one level up, where cargo drops the stable copy of a
   sibling binary.

**Packaging rule.** The packaged daemon MUST ship every helper it spawns on
that platform **in the same directory as `ah-fs-snapshots-daemon`**: on Linux
the Nix derivation installs both `agentharborfs-fuse-host` and
`agentharborfs-daemon` into the daemon derivation's own `bin/`, so they are
true siblings in every bundle that carries the daemon (a symlink next to the
daemon in a bundle is not enough, because `current_exe()` names the real
binary).

**Fail fast.** The daemon resolves the helper **up front**, when the mount
request arrives and before it provisions any runtime state. When the helper
cannot be resolved, the request fails **immediately** with an error naming the
helper, its override variable and every searched candidate. A spawn that
still fails because the executable is missing or not executable (`ENOENT`,
`EACCES`) is equally terminal: the supervisor reports it as the session's
failure rather than retrying it with backoff. Neither may surface only as the
blind readiness timeout ("mount did not become ready within 15s", "daemon did
not become ready within 5s").

**`fusermount3`.** Both helpers make unprivileged FUSE mounts on Linux: the
FUSE host its main mount, and the interpose daemon its branch view. An
unprivileged mount goes through the setuid `fusermount3` (or `fusermount`)
helper, which the FUSE library runs by name from `PATH`; a daemon's unit `PATH`
may lack it (NixOS keeps the setuid wrapper in `/run/wrappers/bin`). **Every**
unprivileged FUSE mount a helper makes therefore goes through one shared
function that, when `PATH` holds no `fusermount3`/`fusermount`, prepends the
standard locations that do hold one (`/run/wrappers/bin`, `/usr/bin`, `/bin`,
`/usr/local/bin`). The ambient `PATH` is left untouched when it already finds
the helper.

**macOS:**

- Daemon socket: `/var/run/agent-harbor/ah-fs-snapshots-daemon`
- Interpose socket: beneath the caller's per-user root, as on Linux
  (`<per-user root>/interpose-sessions/{session}/agentharborfs.sock`)
- FUSE mount: `/tmp/agentharborfs-fuse`

**Windows:**

- No `ah-fs-snapshots-daemon` socket for the WinFSP transport (uses WinFSP ioctl directly). A `--fs-snapshots agentharborfs-interpose` session does run a per-session `agentharborfs-daemon` on a named pipe whose name begins with `agentharborfs-interpose-`
- WinFSP mount: `\\.\AgentHarborFS\branches\{branch-id}`
- Control path: `\\.\AgentHarborFS\.agentharborfs\control`

#### Development Mode (Worktree Isolation)

In production, a single daemon instance handles all workspaces on the machine.

During development, different git worktrees may contain incompatible modifications to the daemon. To avoid cross-contamination between test runs, dev mode (`AH_DEV_MODE=1`) isolates each worktree's daemon instance by inserting a workspace identifier into socket and mount paths:

- Workspace ID format: `{dirname}-{hash}` (e.g., `release-management-583df8bb`)
- Linux socket: `/run/user/{uid}/agentharborfsd/{workspace-id}/ah-fs-snapshots-daemon`
- Linux mount: `/run/user/{uid}/agentharborfs-{workspace-id}`
- macOS socket: `~/Library/Caches/agent-harbor/run/{workspace-id}/ah-fs-snapshots-daemon`
- macOS mount: `/tmp/agentharborfs-fuse-{workspace-id}`

This ensures tests only interact with their worktree's daemon. Dev mode never
resolves to the Linux system socket.

**Passwordless start and stop for agents** (`just
enable-agent-iteration-on-daemon`, `scripts/manage-agent-iteration-sudoers.sh`).
The sudoers drop-in names only a root-owned wrapper,
`/usr/local/libexec/agent-harbor/iteration-{workspace-id}/ah-iteration-daemon`,
with exactly `start`, `stop` or `restart`; the wrapper runs root-owned copies
of the lifecycle scripts and binaries with a fixed PATH and pinned paths.
Run as root, those scripts keep their launch records in
`/run/agentharborfsd-iteration/{workspace-id}/` (root:root 0755; deliberately
not `/run/agent-harbor`, the enrollment daemon's), never read or write a
record in the developer's runtime directory, do every step on a developer
path as the developer, and signal only a root process running the installed
daemon binary. This does **not** yet make the drop-in a security boundary:
the root daemon it starts can still be driven, through its socket, to chown
a directory the developer names (a FUSE mount point, or a FUSE runtime
directory swapped for a symlink) to the developer. Until the daemon confines
mount points and runtime directories in dev mode as well
([issue](../../issues/2026-12-11-the-root-test-snapshots-daemon-writes-and-mounts-at-paths-in-the-developers-directories.org)),
the drop-in gives every process running as the developer passwordless root.

**The worktree's daemon is a test daemon, selected only by tests** (operator
requirement of 2026-11-17,
[issue](../../issues/2026-11-12-home-pc-snapshot-daemon-refuses-the-home-dataset.org)).
`scripts/start-ah-fs-snapshots-daemon.sh` starts it with only the ZFS test
pool's dataset allowed, so it must be used only when running the test suite.
Every other use of `ah` inside the agent-harbor dev shell (an agent session,
`ah branch create`, `ah branch exec`) reaches the production (system-wide or
per-user) daemon. The dev environments therefore do not set `AH_DEV_MODE`
(`nix/devshell.nix`, the `just` shell `scripts/nix-env.sh`, the Windows dev
env `repro.nim`, the VM agents' cached dev-shell wrapper), and every way of
running a test selects it itself:

- `scripts/run-test-suite.sh`, the wrapper of every `just test-*` recipe and
  CI test step, exports it;
- every `cargo nextest run`, including one typed by hand
  (`AH_TEST_RESOURCE_GUARD=1 cargo nextest run -p <crate> <filter>`), runs the
  `resource-guard` setup script (`scripts/check-test-resource-guard.sh`, bound
  to `all()` in both nextest configurations), which hands it to every test
  process through `$NEXTEST_ENV`;
- a hand-typed `cargo test` is admitted by `dev-bin/cargo` (`cargo.cmd` on
  Windows) only with `AH_TEST_RESOURCE_GUARD=1`, and the shim exports it;
- the test-daemon scripts (`start`/`stop`/`check-ah-fs-snapshots-daemon.sh`,
  `scripts/test-filesystems-config.sh` and the scripts that source it), the
  display-server test wrappers, every shell or Python harness that drives
  the daemon or an AgentHarborFS mount, the sudoers scripts keyed by the test
  daemon's socket and the AgentHarborFS benchmark (`bench/ah_bench.py`,
  `scripts/bench-mount-fuse.sh`) export it at top level.

`scripts/check_test_daemon_selection.py` (the `verify-test-daemon-selection`
hook) fails when a dev environment sets it or a test entry point does not.

**A missing production daemon is reported, never replaced by the test daemon**
(operator decision, 2026-11-23).
When a workspace needs the privileged snapshots daemon and its ping fails
outside dev mode, `ah` starts nothing. It fails the launch with a message that
names the missing production daemon, the socket it tried and the command that
enables the installed service:
`sudo systemctl enable --now ah-fs-snapshots-daemon.socket` (the native
packages), `sudo ah-fs-snapshots-daemon install` (macOS), or the
`services.agent-harbor` module (NixOS). A host whose daemon is down (for
example after a reboot) therefore refuses snapshot-backed launches until the
daemon is started, instead of silently working on a daemon that allows only the
test dataset.

**`ah` never runs a daemon start script from a repository checkout.**
Not the workspace's `scripts/start-ah-fs-snapshots-daemon.sh`, not the one
beside the `ah` binary's build directory, and not any other file of any
checkout. The repository `ah` works in is not trusted, and a daemon start runs
outside the sandbox, as the operator and, through sudo, as root: a repository
shaped like Agent Harbor would otherwise have its own script run whenever `ah`
needed the daemon in it. Earlier versions of `ah` did exactly that, on by default
(`AH_FS_SNAPSHOTS_DAEMON_AUTOSTART`, now retired and ignored).

The one start `ah` performs is of the per-worktree **test** daemon, in dev mode
only, and only on an explicit opt-in:

- **Opt-in.** `AH_FS_SNAPSHOTS_DAEMON_DEV_AUTOSTART=1` (or `true`). Unset, a
  failed ping of the test daemon's socket fails the launch with both remedies:
  `just start-ah-fs-snapshots-daemon` in the Agent Harbor checkout, or the
  opt-in with the installed starter below. The opt-in is ignored, and the
  message says so, outside dev mode: it never starts anything in place of the
  production daemon.
- **The only starter.** The root-owned wrapper
  `/usr/local/libexec/agent-harbor/iteration-<workspace-id>/ah-iteration-daemon`,
  where `<workspace-id>` is the identifier in the test daemon's socket path
  (`/run/user/<uid>/agentharborfsd/<workspace-id>/ah-fs-snapshots-daemon`).
  `just enable-agent-iteration-on-daemon` installs it, with root-owned copies of the
  lifecycle scripts and daemon binaries and a sudoers drop-in naming exactly
  `<wrapper> start`. `ah` runs `sudo -n -- <wrapper> start`, with a root-owned
  `sudo` from fixed system locations (never `PATH`), from `/`. The layout is one
  constant in `crates/ah-cli/src/agent/workspace.rs`
  (`INSTALLED_TEST_DAEMON_STARTER`, read only by `installed_test_daemon_starter`),
  so a change of the installer's layout changes that constant and this paragraph.
- **What `ah` checks before running it.** `ah` resolves the wrapper's path one
  component at a time from `/`, reading each entry before following it, and
  every entry it passes must be owned by uid 0: each directory (`/` included,
  and every directory a symlink leads through), each symlink, and the file.
  Each directory and the file must be writable by neither group nor others, so
  a symlink in a directory someone else may write is refused, wherever it
  points (as `scripts/lib/root-owned-install.sh` refuses it for the sudoers
  installs). The path must end at a regular executable file outside the
  workspace's repository and outside every checkout (no directory above it
  holds `.git`). `ah` runs the resolved path. The `sudo` it uses passes the
  same ownership walk (it comes from a fixed system location, which is never
  inside a checkout). A
  missing or refused wrapper fails the launch with the reason and the install
  command, `just enable-agent-iteration-on-daemon`, run in the Agent Harbor
  checkout whose daemon is under test.

The test harness does not depend on this start. Its entry points only select
the test daemon; it is started beforehand, with
`just start-ah-fs-snapshots-daemon` (or the workspace prerequisite
`just clean-restart-ah-fs-snapshots-daemon` in `.agents/config.toml`). The tests
that drive real ZFS pin its socket (`AH_FS_SNAPSHOTS_DAEMON_SOCKET`), and for a
pinned socket a failed ping is always reported, never followed by a start.

> **Lands together with, or after, the sudoers rework.** The starter is the one
> the reworked `just enable-agent-iteration-on-daemon` installs
> ([issue](../../issues/2026-11-30-the-daemon-development-sudoers-rule-grants-passwordless-root-through-a-binary-path-the-developers-own-build-writes.org)).
> The recipe before that rework installs no such wrapper, so without it the
> opt-in finds no starter and refuses. Should the rework settle on another
> install layout, `INSTALLED_TEST_DAEMON_STARTER` and this section follow it.

A `release` build resolves these paths as if `AH_DEV_MODE` were unset
([Local-State-Channels.md § Build channels](../Local-State-Channels.md#build-channels)):
no workspace identifier, and the production socket above. `AH_DEV_MODE` still
sets the daemon's `--unrestricted` default in both channels, but only for a
daemon serving a per-user socket: on the Linux or macOS system-wide socket it
opens nothing, and only an explicit `--unrestricted` does.

#### Tests never reach a real dataset

A test that launches an agent through `ah`, or drives a session whose hooks
take snapshots, mutates ZFS from a child process it does not inspect, and a
child that resolves the machine-wide socket reaches a daemon whose allowlist
holds the host's real datasets. So a process **under the test harness** — one
whose environment carries cargo-nextest's `NEXTEST` (inherited by every child
of a test) or the explicit marker `AH_TEST_HARNESS`, which
`scripts/run-test-suite.sh` exports for every test run — may mutate ZFS
(snapshot, clone, create, destroy, unmount, renew) only:

- on a dataset of the ZFS test pool: a dataset path with an `AH_test_zfs`
  component, or the dataset `AH_ZFS_TEST_DATASET` names and its descendants
  and `-ah_…` siblings ([Test-Filesystem.md](../Test-Filesystem.md)); and
- never through a machine-wide socket — Linux's `/run/agentharborfsd/…` or the
  macOS LaunchDaemon's `/var/run/agent-harbor/…` — whatever the dataset, and
  on every platform. Each is recognised under the spelling a well-known
  symlink also gives it (`/var/run/agentharborfsd/…`,
  `/private/var/run/agent-harbor/…`); the check compares path components and
  never resolves a path.

Anything else fails loudly with a message naming the dataset or socket and the
rule, decided **before** a request is sent or a `zfs` command runs: in the
snapshots daemon client, which every ZFS mutation crosses, and in the direct
`zfs destroy` fallback of `ah gc zfs-snapshots`. Tests that drive real ZFS pin
this checkout's socket into every child (`AH_FS_SNAPSHOTS_DAEMON_SOCKET`,
validated by `ah_domain_types::test_harness::isolated_snapshots_socket`), and
tests that only need snapshots to exist name `--fs-snapshots git`. A test that
clears its child's environment clears the markers too, and must pin the socket
and dataset itself.

Reads that sweep the whole host are restricted too. The `ah` daemon runs two
**host-wide periodic ZFS passes**: the leak GC's ZFS half (a `zfs get -s local`
and a `zfs list` over every dataset and snapshot, every
`AH_LEAK_GC_INTERVAL_SECS`, default 10 minutes; also run opportunistically after
a retained-snapshot allocation) and the local resource reconciler's ZFS full
inventory (a `zfs list -t filesystem,snapshot` over the host plus two `zfs get`
per Agent Harbor object, every `AH_FS_RECONCILE_INTERVAL_SECS`, default 5
minutes). Under the test harness each runs only when the test turned its switch
on **explicitly** — `AH_LEAK_GC_ENABLED=1`, `AH_FS_RECONCILE_ENABLED=1` — and
an unset switch means off
(`ah_domain_types::test_harness::host_wide_zfs_pass_allowed`). The reconciler's
ledger-scoped startup passes, which ask only about the substrate names the
ledger records, still run, so a test's own ZFS intents are still re-established
and reconciled at startup. Outside the harness both passes keep their default
(on). The rule exists because leaked test daemons each ran both passes for as
long as they lived: on 2026-11-05 133 of them on one host left 601 `zfs`
processes in uninterruptible sleep (load ~11 700) until the OOM killer took the
user's session
(`issues/2026-11-05-leaked-test-daemons-poll-host-zfs-and-melt-the-host.org`;
the daemons' own lifetime is bound to their test run, see
[Auto-Daemonization.md § Test-run binding](../Auto-Daemonization.md#test-run-binding)).

#### Mount Visibility

Every mount the daemon makes on a client's behalf — a ZFS clone, a Btrfs snapshot, a
FUSE mount — exists to be used by that client, so it MUST be installed in the mount
namespace the client runs in, normally the host's initial one. A client MUST verify
that a mount the daemon reports is visible to it (for ZFS, `zfs mount` in the client's
own namespace) and refuse the workspace otherwise.

A service manager configuration for the daemon therefore MUST NOT give it a private
mount namespace. Under systemd that rules out every filesystem-namespacing directive —
`ProtectSystem=`, `ProtectHome=`, `PrivateTmp=`, `ReadWritePaths=`, `BindPaths=`,
`PrivateMounts=yes` and the like — even combined with `MountFlags=shared`: mounts made
inside such a namespace do not reach the host (measured on systemd 257). Hardening
that does not namespace the filesystem (`RestrictAddressFamilies=`,
`LockPersonality=`, `RestrictRealtime=`, `SystemCallArchitectures=`) remains
appropriate. `scripts/check-snapshot-daemon-units.sh` enforces this for the packaged
units.

#### Environment Variable Overrides

- `AH_FS_SNAPSHOTS_DAEMON_SOCKET`: Override daemon socket path
  - When it is unset (or empty), the macOS interpose sandbox sets it for the
    sandboxed process and its children to the socket the client and the daemon
    resolve for the running build — the production socket above, or in dev mode
    the per-workspace one — so the child does not resolve a socket of its own.
    A value `socket_path` would ignore (empty, or not UTF-8) is replaced the
    same way. With `HOME` unset or empty it pins nothing, since the dev-mode
    socket lives under `HOME`, and the child resolves the socket itself.
- `AGENTHARBORFS_FUSE_MOUNT_POINT`: Override FUSE mount point
- `AGENTHARBORFS_INTERPOSE_SOCKET`: Override interpose socket path (macOS)

### ZFS Legacy Mountpoint Support

ZFS datasets may be configured with `mountpoint=legacy`, meaning the mountpoint is managed externally (e.g., by systemd or NixOS). The ZFS provider handles this by:

1. Querying `/proc/mounts` (Linux) or `mount` output to discover actual mount locations
2. Matching dataset names to their runtime mountpoints
3. Using the discovered mountpoint for clone operations

This enables Agent Harbor to work correctly on NixOS and other systems that use legacy ZFS mount management.

## Operational Notes

- Cleanup is explicit via `cleanup(token)`; the CLI ensures cleanup on normal exit and on SIGINT via shutdown hooks. A stop signal (`SIGTERM`, `SIGINT`, `SIGHUP`) that a launch handles itself and that arrives **before its agent is spawned** removes the launch's Git worktree too, before the launch ends by that signal; the Linux delegated-scope supervisor waits for the relaunched `ah`'s exit before it kills the scope, so that this teardown can run ([Task-Resource-Management.md § Processes](../Task-Resource-Management.md)). `ah sandbox` removes a launch-owned Git worktree on **every exit of the command**: after the sandboxed command succeeded or failed, after a launch that failed between the preparation and the sandbox's build, and on the macOS launcher path, which waits for the sandboxed command as its stand-in instead of replacing the owning process with it.
- <a id="a-launchs-working-copy-with-changes-stays"></a>**A launch's working copy with changes stays.** A working copy that an agent launch prepared for itself is removed when the launch ends, if it holds no change against what it was made from: no changed, new or deleted file that Git does not ignore, and no commit that no branch or tag of the source reaches. A copy that holds one, or about which this cannot be told, stays. The launch names it at the end, with the commands that open and remove it. A stop signal counts as an end. ☐ _Decided 2026-12-27 by the principles council; not implemented yet: the copy is removed whatever it holds._
- Providers must be concurrency‑safe; multiple sessions for the same repo are allowed.
- Providers should emit human‑actionable errors (missing tools, insufficient privileges) and hints.

## Security

- Cow‑overlay mounts isolate processes using mount namespaces (Linux) or AgentHarborFS per‑process binding (macOS/Windows). When unavailable, default to `worktree`.
- Providers must not mutate the original working copy in `CowOverlay` or `Worktree` modes. In `InPlace` mode mutation is explicit and expected; the UI warns and Time‑Travel capabilities depend on the selected provider.
