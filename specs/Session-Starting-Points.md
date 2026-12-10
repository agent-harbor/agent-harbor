---
title: Session Starting Points
status: Draft, Partially Implemented
last_updated: 2026-12-04
---

<!-- cspell:words runquota MAKEFLAGS -->

# Session Starting Points

## Summary

This specification defines the framework for managing **starting points** for agent sessions across all execution contexts. A starting point is a prepared workspace state from which an agent task begins execution, potentially including pre-built artifacts, cached dependencies, and a known filesystem state.

The framework generalizes starting-point provisioning beyond the REST server's
original workspace cache to cover:

- Local mode (single-machine, no server)
- REST server (networked, multi-tenant)
- Long-lived devcontainer sandboxes (filesystem snapshots inside container)
- Long-lived VM sandboxes (filesystem snapshots inside VM)
- Project-bound remote development sessions only when they explicitly use a
  managed workspace backend; generic SSH/WinRM administration is out of scope

In long-lived execution environments, starting points are **filesystem
snapshots** (ZFS, Btrfs, AgentHarborFS, or Git-based) created inside the execution
environment. Image-backed starting points use the same semantic lifecycle but
store the prepared state in reusable container, VM, or cloud image artifacts.
The low-level `FsSnapshotProvider` trait
(`crates/ah-fs-snapshots-traits/src/lib.rs`) handles filesystem snapshot
operations, while the higher-level `StartingPointProvider` trait manages
repository-aware build caching, selection, and lifecycle logic.

## Goals

1. **Fast task launch**: Minimize time from task creation to agent execution by reusing cached build states.
2. **Space efficiency**: Enable sharing of common baseline states across tasks via copy-on-write semantics.
3. **User control**: Allow users to choose between predictable clean starting points and their actual development state.
4. **Cross-context consistency**: Provide uniform abstractions that work across host filesystems, containers, and VMs.
5. **Cross-environment support**: Handle scenarios where the execution environment differs from the host in architecture, OS, or distribution (dirty mode is not usable; delta application transfers only VCS-tracked files).

## Non-Goals

- Replacing VCS (git) for version control
- Long-term artifact storage or caching (that's CI/CD territory)
- Full backup/restore functionality

## Core Concepts

### Starting Point Types

#### Clean Starting Points

Clean mode maintains **two snapshots per commit**:

1. **Clean clone snapshot** — A pristine VCS checkout at commit X with no build artifacts, editor configs, or developer state. Created by branching from the current filesystem state (snapshot + writable clone), then resetting the clone's index and working tree to commit X, which discards staged and unstaged changes alike (`git checkout --detach --force X`), and removing everything not tracked at X (`git clean -fdx`).

2. **Clean build snapshot** — The result of running the configured `build-command` on top of the clean clone. This is the snapshot that agent sessions actually start from.

**Bootstrap flow** (creating clean snapshots for commit X from the current workspace):

1. Snapshot the current filesystem state
2. Create a writable branch from that snapshot
3. Run VCS cleanup to produce a pristine checkout → snapshot as **clean clone @ X**
4. Run `build-command` on the clean clone → snapshot as **clean build @ X**

**Advancing to commit X+N**:

- **Default (incremental build)**: Start from the **clean build** at commit X, check out commit X+N, run `build-command` (incremental build benefits from warm caches), snapshot as **clean build @ X+N**. The clean clone at X+N is created lazily if a clean rebuild is later requested.
- **Clean rebuild** (`--rebuild`): Start from the **clean clone** at commit X, perform VCS operations to reach commit X+N, run VCS cleanup again → snapshot as **clean clone @ X+N**, then run `build-command` → snapshot as **clean build @ X+N**.

Properties:

- **Reproducible**: Same commit always produces equivalent starting point
- **Space-efficient**: Multiple tasks from the same commit share the baseline; CoW snapshots mean the two snapshots share most data
- **Predictable**: Known state, no developer-specific modifications
- **Creation cost**: Initial bootstrap requires checkout + build; advancing is usually just an incremental build

Use cases:

- CI/CD-style task execution
- Reproducible bug investigation
- Clean-room code review
- Space-constrained environments

#### Dirty Starting Points

A **dirty starting point** is captured from an in-progress development session, including:

- Uncommitted changes (staged and unstaged)
- Partially built artifacts
- Developer-specific tool state (editor configs, shell history in workspace)

Properties:

- **Zero setup time**: Already exists from ongoing work
- **Reflects actual state**: Matches what the developer sees locally
- **May be bloated**: Accumulated build artifacts, temporary files (only a concern for copy-based providers like Git worktrees; CoW providers snapshot instantly regardless of size)
- **Unpredictable**: State depends on developer's workflow

Use cases:

- "Continue where I left off" workflows
- Quick iteration on a specific task
- Long-horizon session branching (fork from a mid-session state)
- Time-sensitive users who prioritize speed over space

### Starting Point Lifecycle

```
┌──────────────────────────────────────────────────────────────────────────────┐
│                          Starting Point Lifecycle                            │
├──────────────────────────────────────────────────────────────────────────────┤
│                                                                              │
│  [Current Workspace]                                                         │
│         │                                                                    │
│         ├────────────── Clean Path ──────────────┐                           │
│         │                                         │                          │
│         ▼                                         ▼                          │
│  Snapshot + Branch                         ┌─────────────┐                   │
│         │                                  │ Development │                   │
│         ▼                                  │   Session   │                   │
│  VCS Cleanup                               └──────┬──────┘                   │
│         │                                          │                         │
│         ▼                                          ▼                         │
│  ┌──────────────┐                          ┌─────────────┐                   │
│  │ Clean Clone  │                          │    Dirty    │                   │
│  │  Snapshot    │                          │  Snapshot   │                   │
│  └──────┬───────┘                          └──────┬──────┘                   │
│         │                                          │                         │
│         ▼                                          │                         │
│  Run build-command                                 │                         │
│         │                                          │                         │
│         ▼                                          │                         │
│  ┌──────────────┐                                  │                         │
│  │ Clean Build  │                                  │                         │
│  │  Snapshot    │                                  │                         │
│  └──────┬───────┘                                  │                         │
│         │                                          │                         │
│         └──────────────────┬───────────────────────┘                         │
│                            │                                                 │
│                            ▼                                                 │
│                   ┌─────────────────┐                                        │
│                   │ Starting Point  │                                        │
│                   │    Selection    │                                        │
│                   └────────┬────────┘                                        │
│                            │                                                 │
│                            ▼                                                 │
│                   ┌─────────────────┐                                        │
│                   │  Agent Session  │                                        │
│                   │   (new branch)  │                                        │
│                   └─────────────────┘                                        │
└──────────────────────────────────────────────────────────────────────────────┘
```

## Execution Environment Models

Before discussing storage backends, we must distinguish between two execution models:

### Per-Task Environments (Ephemeral)

Each task gets a fresh, isolated environment:

- **Per-task VMs**: New VM spawned for each task from a base image
- **Per-task containers**: New container spawned for each task from a base image

In this model, starting points would be stored as:

- QCOW2 backing files (VMs)
- OCI image layers (containers)

**Tradeoffs**: Maximum isolation, but higher resource overhead and slower startup.

### Long-Lived Environments (Persistent)

A single environment stays alive during development:

- **Long-lived VMs**: VM enrolled via Lima, stays running, tasks execute inside
- **Long-lived devcontainers**: Container stays running, tasks execute inside

In this model, starting points are **filesystem snapshots inside the environment**:

- The VM/container has ZFS, Btrfs, or AgentHarborFS configured on its filesystem
- A REST access point runs inside the environment, using `StartingPointProvider` and `FsSnapshotProvider` internally — the same stack as on a bare-metal host
- The host interacts with the environment's REST API to create tasks; all snapshot operations happen locally inside the environment
- Environment lifecycle (boot/pause/resume) is managed separately by VM orchestrators or container runtimes (CRIU for container checkpoint/restore)

**Tradeoffs**: Better resource utilization, faster task launch, but shared state between tasks.

### Remote Development Sessions

SSH/WinRM are transports and administration mechanisms, not starting-point
backends. They become relevant to this spec only when AH uses them to run a
software-development session against a particular project workspace. Generic
remote administration commands are out of scope.

Project-bound remote development sessions are specified separately in
[SSH-Remote-Sessions.md](SSH-Remote-Sessions.md). They have different starting
point semantics from managed VM/container execution:

- **In-place mode** is the default for `ah ssh`/`ah task --remote`. The remote
  host's existing working tree is the workspace, and AH forwards file and
  command operations directly to that real filesystem. This is not a managed
  starting point. It should not be treated as clean, dirty, restorable,
  branchable, or eligible for automatic rollback.
- **AgentHarborFS mode** (`--agentharborfs`) runs the remote daemon with an AgentHarborFS overlay.
  This mode can support snapshot-backed starting points on the remote host once
  the remote daemon exposes the same starting-point lifecycle or a compatible
  provider bridge.
- **Sandbox mode** (`--sandbox`) builds on the AgentHarborFS mode with an additional
  sandbox profile. Its starting-point semantics should match AgentHarborFS mode after
  remote sandbox-profile enforcement is implemented.

Remote project sessions MUST NOT silently reinterpret an unsupported
starting-point selector. If a selector cannot be honored in the selected remote
mode, the launch command must fail with a clear message that names the
unsupported mode and suggests the supported alternative. For generic remote
administration, starting-point selectors are not applicable.

### Recommended Model: Long-Lived Environments

Agent Harbor adopts the **long-lived environment model** as the default for devcontainers and VMs:

1. **Resource efficiency**: No VM/container startup overhead per task
2. **Unified abstractions**: Each environment runs the same `StartingPointProvider` + `FsSnapshotProvider` stack via its own REST access point; the host simply talks to whichever access point manages the target environment
3. **Developer experience**: Matches how developers actually work (persistent dev environments)
4. **Alignment with VM orchestration**: See [VM-Orchestration-Overview.md](VM-Orchestration/VM-Orchestration-Overview.md) for VM provisioning and enrollment

Per-task ephemeral environments may be supported as an opt-in mode for CI/CD scenarios requiring maximum isolation.

## Storage Backends

With the long-lived environment model, starting points are always filesystem snapshots. The storage backend depends on what's available in the execution environment:

| Execution Host          | Storage Backend                              | Snapshot Mechanism         | CoW Support |
| ----------------------- | -------------------------------------------- | -------------------------- | ----------- |
| Local (macOS/Linux)     | ZFS/Btrfs/AgentHarborFS/Git                  | See FS-Snapshots-Overview  | Yes         |
| REST Server             | Same as local + LRU cache                    | Delegated to provider      | Yes         |
| Long-lived devcontainer | ZFS/Btrfs/AgentHarborFS/Git inside container | Container must have CoW FS | Yes         |
| Long-lived VM (Lima)    | ZFS/Btrfs/AgentHarborFS/Git inside VM        | VM image includes CoW FS   | Yes         |

### Host Filesystem Providers

See [FS-Snapshots-Overview.md](FS-Snapshots/FS-Snapshots-Overview.md) for detailed provider specifications. The low-level `FsSnapshotProvider` trait (`crates/ah-fs-snapshots-traits/src/lib.rs`) provides the filesystem primitives that `StartingPointProvider` builds upon:

- `snapshot_from_path()`: Import a filesystem path as an immutable snapshot
- `snapshot_now()`: Capture current workspace state as a snapshot
- `branch_from_snapshot()`: Create new writable workspace from existing snapshot
- `delete_snapshot()`: Destroy a single snapshot
- `delete_workspace()`: Destroy a workspace (unmount, remove clone/worktree/branch) without touching the snapshot it was branched from
- `list_snapshots()`: Enumerate existing snapshots

Higher-level operations are free functions over the trait, not trait methods:

- `prepare_writable_workspace(provider, repo, mode)`: Composes `snapshot_from_path()` + `branch_from_snapshot()` for creating a workspace from a live repo path.
- GC/eviction algorithms (LRU, age-based, disk-pressure): Compose `list_snapshots()` + `delete_snapshot()`/`delete_workspace()` with policy logic. Defined in `ah-starting-point`.

Concrete implementations: `ZfsProvider`, `BtrfsProvider`, `GitProvider`, `AgentHarborFsProvider` (all in `crates/ah-fs-snapshots/src/`).

### Devcontainer Filesystem Requirements

For starting points to work inside devcontainers, the container must support CoW snapshots:

1. **AgentHarborFS inside container**: Preferred option — pure userspace FUSE filesystem, no kernel modules or special privileges needed
2. **ZFS inside container**: Container runs with `--privileged` or appropriate capabilities, ZFS pool created on container volume
3. **Btrfs inside container**: Container volume formatted as Btrfs subvolume
4. **Git fallback**: Always available, but no true CoW - uses worktrees

The devcontainer image build process should configure the appropriate filesystem. See [Sandboxing/Agent-Harbor-Sandboxing-Strategies.md](Sandboxing/Agent-Harbor-Sandboxing-Strategies.md).

### VM Filesystem Requirements

VM images must include CoW filesystem support:

1. **AgentHarborFS inside VM**: Preferred option — pure userspace FUSE filesystem, no kernel modules beyond FUSE
2. **ZFS**: VM image includes ZFS kernel modules and userspace tools
3. **Btrfs**: VM root or data partition formatted as Btrfs
4. **Git fallback**: Always available, but no true CoW - uses worktrees

See [VM-Orchestration-Overview.md](VM-Orchestration/VM-Orchestration-Overview.md) for VM provisioning. VMs are provisioned with standard Agent Harbor installation, and ZFS/Btrfs/AgentHarborFS can be optionally configured for optimal snapshot performance.

### Ephemeral Environment Backends (Future/Opt-in)

If per-task ephemeral environments are enabled, additional backends apply:

| Context            | Storage Backend     | Snapshot Mechanism          |
| ------------------ | ------------------- | --------------------------- |
| Per-task container | OCI image layers    | `docker commit` or buildkit |
| Per-task VM        | QCOW2 backing files | VM disk snapshots           |

These are not the default model for long-lived local development
environments, but they are the primary model for clouds and for highly
isolated per-task execution.

### Image-Backed Starting Point Layers

Image-backed starting points use the same semantic lifecycle as filesystem
snapshots, but the backing artifact is a reusable environment image rather
than a local CoW filesystem snapshot. This model applies to per-task
containers, local VM backends, and cloud VM providers.

The image-backed model has three reusable layers above the upstream OS image:

| Layer                                | Cadence                               | Contents                                                                                                                         | Examples                                                                     |
| ------------------------------------ | ------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------- |
| Layer 2: AH base image               | AH release                            | `ah` binary, agent user, enrollment stack, agent CLIs, snapshot tooling, sudo policy needed by AH services                       | OCI base image, QCOW2 base image, cloud AMI/GCE image/ACG image              |
| Layer 3: project dependency image    | Project recipe or dependency change   | Declared dependency inputs, Nix/devshell or language dependencies, package caches, toolchain caches, optional test harness setup | `ah vm build` project image, devcontainer project image                      |
| Layer 4: branch starting-point image | Tracked branch tip or explicit commit | Latest selected commit/ref materialized on top of Layer 3, configured build command already run, incremental build caches warmed | `ah vm starting-point`, OCI `startingpoint-*` tag, cloud reusable task image |

Layer 4 is the artifact that per-task agents should normally start from when
using ephemeral containers or VMs. For incremental build performance, the
builder SHOULD advance from the nearest existing Layer 4 ancestor or from the
Layer 3 project image, apply only source-level VCS changes, run the configured
build command, and publish the resulting image atomically.

**Images built from directories (NSP4).** The local image adapter also builds
an image without a container runtime: `OciLayoutImageBuilder` writes an [OCI
image layout](https://github.com/opencontainers/image-spec/blob/v1.1.0/image-layout.md)
directory from an ordered list of layers, each a host directory placed at a
path in the image and written as one uncompressed tar layer
(`application/vnd.oci.image.layer.v1.tar`), with the config, manifest and
index content-addressed by SHA-256 and the layout published by one rename.
The result is an `oci-image` artifact whose provider-native reference is the
layout directory (`provider = "oci-layout"`, the manifest digest in its
metadata). A contracted starting point's image is built this way from the
remaining repositories only, one layer each, never by deleting from a larger
image ([Named Starting Points](Named-Starting-Points.md#a-contracted-session-nsp4)).

### Artifact Identity and Immutability

Starting points have a provider-neutral backing artifact record so schedulers,
CLI clients, and REST clients can reason about filesystem snapshots and reusable
images without provider-specific branching. Supported artifact kinds are:

- `filesystem-snapshot`
- `oci-image`
- `local-vm-image`
- `cloud-vm-image`

Each artifact stores:

- parent layer identity, when built from another reusable layer
- recipe cache key, when recipe-driven
- resolved source commit and requested source ref
- execution environment selector
- target architecture selector
- provider-native artifact reference
- size, build duration, created timestamp, last-used timestamp, use count, and
  retention class

Artifact identity is deterministic over the immutable selector fields. Legacy
full-checkout artifacts use the v1 identity over artifact kind, parent layer,
recipe cache key, resolved source commit, source ref, execution environment,
architecture, and provider-native artifact reference. Dependency-only Layer-3
artifacts use the v2 identity over artifact kind, parent layer, recipe cache
key, source-materialization kind, execution environment, architecture,
provider, and content-addressed provider reference. Their source commit and ref
remain provenance but are excluded from identity so an unchanged dependency
artifact is reused across ordinary source changes. Mutable lifecycle fields
(`size_bytes`, `build_duration`, `created_at`, `last_used_at`, `use_count`, and
`retention_class`) are excluded from both identity versions so usage tracking,
size reconciliation, and retention policy changes do not rewrite artifact
identity.

An artifact record is immutable with respect to its selector fields. A provider
must never repoint an existing artifact identity at different backing content or
a different provider-native reference. Instead, it must create a new artifact
record and update starting-point selection to reference the new identity.

The provider-native artifact reference in either identity names content that
cannot change: an `oci-image` reference is a manifest digest
(`<repository>@sha256:<digest>`), and a tag given at creation is resolved to its
digest then and kept only as mutable metadata. Other kinds record the provider's
immutable version (a snapshot id, an AMI id, an image version, a file digest).
A restore resolves the artifact by that reference alone and refuses a provider
answer whose content does not match it, so a moved tag never changes what an
identity restores.

### Portable Recipe Semantics

The project recipe is the source of truth for Layer 3 and Layer 4 setup. The
same semantic steps SHOULD be reusable across:

- OCI/container builds, where stages are lowered to Dockerfile or BuildKit
  steps when possible.
- Local VM image builds, where stages execute inside a transient build VM and
  the finalized disk becomes the reusable image.
- Cloud VM image builds, where stages execute in a temporary cloud VM and the
  provider's native image primitive captures the reusable result.

Recipe stages MUST be written in an idempotent "check before install" style:
re-running a stage against an already prepared image should verify or repair
state rather than blindly reinstalling, duplicating configuration, or depending
on hidden host state. The recipe driver may still decide to rebuild from an
earlier layer when cache keys require it, but stage scripts must be safe when
executed more than once during retries, partial rebuilds, or cloud recovery.

The same recipe should separate:

1. **Base-to-project steps**: install project dependencies and warm durable
   dependency caches, producing Layer 3.
2. **Project-to-ref steps**: materialize a target commit/ref, apply any
   portable source delta, run the starting-point build/verify commands, and
   produce Layer 4.

### Dependency-First Layer-3 Boundary

A dependency-first Layer-3 recipe MUST establish its cache boundary before it
receives ordinary project source. The warmup phase MAY receive only a bounded,
tracked dependency context: declared lockfiles and manifests, flake and Nix
inputs, package-manager configuration, and the scripts that perform the
warmup. It MUST NOT receive the whole checkout, an untracked file, host Git
configuration, credentials, or branch-specific host binaries. In particular,
large host artifacts such as `target/debug/ah` belong in the post-warmup
carrier.

The driver MUST derive that bounded context from tracked Git content and fail
when a declared input is absent or a required tracked dependency input is not
covered. Recipe tests MUST cover the declared dependency surface; for Nix this
includes tracked files reached by path imports outside the recipe's `nix/`
tree. A real compact-context evaluation is required for a production recipe
whose warmup enters a Nix devshell, so host checkout success cannot mask a
missing input.

Before build lowering, the driver MUST create a bounded checkout carrier from
the same frozen source snapshot. The carrier contains the selected
superproject commit and its reachable trees/blobs, direct submodule commits
and their materialization metadata, and one combined patch representing tracked
staged and unstaged changes. It MUST exclude all
untracked content and host-only Git state such as `.git/config`, hooks, and
`.git/info`. The finalization phase materializes that carrier at the declared
guest-local destination. A changed tracked source file can therefore produce a
new final image without invalidating the dependency warmup layer.

The snapshot used for dependency context, checkout seed, and dirty patches MUST
be frozen before build lowering begins. A source race after this point MUST NOT
silently combine dependency inputs from one revision with a checkout or patch
from another; the driver must use the frozen snapshot or fail closed.

Only direct Git submodules are supported by this carrier contract. Recursive or
otherwise unresolved nested submodules MUST fail closed rather than being
silently omitted or copied from host state.

### Provider-Neutral Phase Contract

Dependency-first recipes have the same phase semantics for OCI/BuildKit, local
VM, and cloud image lowering:

1. Materialize and validate the bounded dependency context.
2. Run and reuse the dependency-warmup intermediate by its dependency cache
   identity.
3. Publish and materialize the already-frozen bounded checkout/dirty-state
   carrier after warmup.
4. Run final bootstrap and verification, then publish the finalized project or
   starting-point artifact by its source identity.

Providers may use Docker layers, a VM disk, or a provider-native cloud image,
but they MUST NOT move a source or host-artifact input into phase 1 merely for
implementation convenience. The dependency-warmup intermediate identity is the
base identity plus recipe and bounded dependency-input identity. The finalized
project/starting-point artifact additionally includes the frozen superproject
commit, direct-submodule manifest, tracked dirty patch identity when applicable,
final-stage scripts, and post-warmup carriers. Production Linux VM and
devcontainer recipes express the warmup as an explicit dependency-only Layer 3
and checkout/bootstrap/build/verification as Layer 4. A Layer-3 build publishes
a content-addressed provider reference and immutable artifact record that are
independent of ordinary tracked-source commits; Layer 4 records the frozen
source identity and its Layer-3 parent. Legacy recipes may retain an in-Layer-3
checkout boundary by declaring post-warmup Layer-3 stages.
Conditional dependency-warmup stages MUST fail closed unless every enabled
provider evaluates the condition with identical inputs and places the source
boundary at the same point; the current dependency-first lowering therefore
rejects `only_if` before the checkout boundary.
Cache metadata, timestamps, image tags, size, and retention policy are mutable
metadata, not cache-identity inputs.

### Cloud Image Adapters

Cloud-backed starting points require a provider-neutral image artifact
interface over each provider's native reusable image primitive. The adapter
records a stable AH artifact identity plus the cloud-native image reference.

Expected cloud mappings include:

| Provider family    | Native reusable image primitive                      |
| ------------------ | ---------------------------------------------------- |
| AWS EC2            | AMI plus EBS snapshots                               |
| GCP Compute Engine | Custom image / image family                          |
| Azure              | Azure Compute Gallery image version or managed image |
| Oracle Cloud       | Custom compute image                                 |
| Hetzner            | Account-local snapshot/image                         |
| DigitalOcean       | Custom image or snapshot                             |
| OVH/OpenStack      | Glance image                                         |
| KubeVirt           | ContainerDisk image or PVC snapshot-derived image    |
| Nomad              | OCI/rootfs image consumed by the task driver         |

Cloud image adapters MUST support at least: create or import image, resolve
image by AH artifact identity, list, size/cost metadata when available, delete,
and reconcile orphaned images after crashes. Provider-specific sharing,
replication, and visibility rules are delegated to the cloud VM adapter layer,
but starting-point metadata must retain enough information to drive cleanup and
launch selection without provider-specific code in the scheduler.

### Tracked Branch Maintenance

Projects may configure a set of branches or refs whose Layer 4 starting points
should be kept warm. A server or daemon maintenance loop is responsible for:

1. Fetching the configured refs on a schedule or webhook trigger.
2. Resolving the latest commit for each tracked ref.
3. Checking whether a valid Layer 4 artifact already exists for the target
   execution environment.
4. Building or refreshing the missing artifact from the best available parent
   layer.
5. Recording image size, build duration, parent layer, recipe cache key,
   source commit, and provider-specific artifact references.
6. Applying retention and crash-recovery cleanup.

Only one updater may own a `(project, execution-environment, ref)` at a time.
Concurrent task launches may wait for the in-flight build, use a previous valid
artifact according to policy, or fall back to on-demand materialization.

For a named starting point (a workspace or a subset of one) the same rule holds
per `(workspace, starting point, execution-environment, ref)`, and every tracked
ref of the definition moves the one starting point it keeps current; the previous
publication is served until its replacement is published
([Named Starting Points](Named-Starting-Points.md#preparation-serves-nsp-areq1-nsp-areq2-nsp-areq3--nsp3)).
Its maintenance loop is the REST server's named starting-point maintenance
worker, started beside this one and, like it, only when configured
(`[named-starting-points]`): instead of fetching the tracked refs on its own
schedule it reads the heads the workspace feed's commit sweep recorded, runs a
pass after every sweep, and backs off failures with the same policy (one
minute, doubled per further failure, at most thirty).

The loop builds image-backed Layer-4 artifacts only (`devcontainer`/`oci-image`
and `local-vm`/`local-vm-image`). Keeping a host filesystem-snapshot clean build
current for `local-sandbox` jobs is planned in
[Planned Changes: Filesystem-Snapshot Maintenance for `local-sandbox` Starting Points](#planned-changes-filesystem-snapshot-maintenance-for-local-sandbox-starting-points).

### Image Artifact Cleanup

Image-backed starting points participate in the same logical GC policy as
filesystem-backed starting points, but cleanup must go through the relevant
image adapter. Before creating a cloud image, AH MUST persist enough intent
metadata to reconcile and destroy the image if the server, host, adapter, or
agent process crashes. This follows the same safety principle as cloud VM
lifecycle persistence: no reusable image, volume snapshot, or cloud VM created
for an AH task may be left without a discoverable owner and retention policy.

## Cross-Environment Handling

When the execution environment differs significantly from the development host — whether in CPU architecture (e.g., ARM Mac → x86 Linux microVM), operating system (e.g., macOS → Linux devcontainer), or distribution (e.g., Ubuntu host → Alpine guest) — the standard **dirty mode cannot be used**. Dirty starting points snapshot the entire workspace including build artifacts, tool state, and OS-specific files; these are not portable across environments and would produce broken or misleading results.

Instead, cross-environment scenarios use **delta application**, which operates exclusively on version-controlled files:

1. **Find closest cached ancestor**: Search for the nearest ancestor commit that has a cached starting point **in the target environment**.

2. **Compute working copy delta**: Calculate the VCS diff between the ancestor commit and the desired starting state. The delta consists of three layers, each computed separately:
   - **Committed changes**: All commits between the ancestor and HEAD (`ancestor..HEAD`)
   - **Staged changes**: Changes in the VCS staging area (index)
   - **Unstaged changes**: Modified tracked files not yet staged
   - **Untracked files** (optional): Files not ignored by the VCS but not yet tracked — controlled by the `include-untracked` config option (default: false)

   The delta contains only VCS-managed files (no build artifacts, no OS-specific state).

3. **Apply delta in target environment**:
   - Start from the cached ancestor starting point
   - If the target is recipe-driven, reset/fetch the guest-local checkout to
     the delta ancestor before applying any patch layers
   - Apply committed changes (cherry-pick or rebase equivalent)
   - Apply staged and unstaged changes as patches
   - Optionally copy untracked files (if `include-untracked` is enabled)
   - Optionally: run the configured build command to warm caches
   - Snapshot the result as the task's starting point

This is the only safe strategy because it transfers only source code (VCS-tracked files), letting the target environment's own toolchain produce correct build artifacts. The delta is computed on the host side and applied inside the target environment via its REST API.

**Important**: All VCS operations (diff computation, staging area inspection, untracked file enumeration, patch creation/application) must be implemented through the `ah-repo` crate's VCS abstractions (`crates/ah-repo/`), not by calling git commands directly. This ensures multi-VCS support and testability. The `ah-workspace-delta` crate depends on `ah-repo` for all VCS interactions.

```
Host (ARM Mac)                    Target (x86 Linux MicroVM)
──────────────────                ─────────────────────────────
Working copy @ HEAD~3             Cached starting point @ HEAD~5
  + commits HEAD~3..HEAD            │
  + staged changes                  ▼
  + unstaged changes              Apply commits HEAD~5..HEAD~3
  + untracked files (optional)      │
         │                          ▼
         ▼                        Apply staged + unstaged patches
  Compute delta ─────────────────► Copy untracked files (if enabled)
                                    │
                                    ▼
                                  Run build-command (once)
                                    │
                                    ▼
                                  Snapshot as starting point
                                    │
                      ┌─────────────┼─────────────┐
                      ▼             ▼             ▼
                   Agent 1      Agent 2      Agent N
```

**Multi-agent tasks**: When a task launches multiple agents, the build command executes only once. The resulting state is snapshotted and all agents start from the same starting point, each in their own isolated workspace branch.

A session forked into a new devcontainer gets its workspace by this delta
application, through the switch-os materialization
([Devcontainer-Forking.md](Devcontainer-Forking.md)).

### Build Cache Warming After Delta

After applying the delta, the system runs the user-configured `build-command` (from the `[starting-point]` config section) to warm build caches. We intentionally do **not** attempt to detect build systems or compute minimal rebuilds — there are too many build systems and the user knows best what command to run.

Build systems already handle incremental builds themselves when caches are warm from the ancestor starting point (ccache, sccache, Cargo incremental compilation, etc.). The `build-command` can be populated during `ah repo init` or set manually in the config file.

If no `build-command` is configured, only the delta is applied (no build step). Build failures are reported but do not discard the delta-applied workspace.

### How `build-command` Is Interpreted

`build-command` is a single **command string**, not an argv vector, so an interpreter must run it. Which one is a deliberate, configuration-driven decision:

1. `command-execution-shell-<os>` for the operating system the build runs on, if set.
2. `command-execution-shell`, if set.
3. Otherwise the **platform's native command interpreter**: `sh -c` on Unix, `%ComSpec% /C` (i.e. `cmd.exe /C`) on Windows.

See [Configuration.md §"Command execution shell"](Configuration.md#command-execution-shell) for the keys, their value forms, and the accepted OS identifiers.

The built-in default is derived from the **target platform alone** and never from what happens to be installed. In particular, Windows does not fall back to an MSYS/Git-for-Windows `sh` when one is on `PATH`: that would make the same committed configuration behave differently on two Windows machines, and would hand a `cmd`-flavoured command to `sh` on a developer box that has Git Bash. A user who wants one POSIX command string interpreted the same way everywhere says so explicitly with `command-execution-shell-windows`, in a trusted scope such as their own user configuration: the key family is security-critical, so a repository's value is ignored and reported ([Configuration.md §"Command execution shell"](Configuration.md#command-execution-shell), **Security**).

A consequence: a `build-command` written in POSIX shell (`make -j$(nproc)`, `[ -f x ] && …`) does **not** run under `cmd.exe`. When a build command fails, the diagnostic names the interpreter that ran it and the configuration key that selected it (or, for the default, the key that would change it).

The interpreter is a property of the **host and its deployment**, not of a build request. It is therefore resolved by whichever component loaded the configuration and handed to the starting-point provider; it is never carried in a build request payload, so a tenant of a multi-tenant server cannot choose the program the server spawns.

### Auto-Detected Build Commands

`ah repo init` may populate `build-command` from well-known build-system files. Because the detected command is executed by the interpreter above, detection is **platform-aware** and must emit a command that is valid for the platform it ran on:

| Detected file           | Unix                      | Windows                         |
| ----------------------- | ------------------------- | ------------------------------- |
| `Justfile` / `justfile` | `just build`              | `just build`                    |
| `Makefile` / `makefile` | `make -j$(nproc)`         | `make -j%NUMBER_OF_PROCESSORS%` |
| `Cargo.toml`            | `cargo build`             | `cargo build`                   |
| `package.json`          | `npm ci && npm run build` | `npm ci && npm run build`       |
| `CMakeLists.txt`        | `cmake --build build`     | `cmake --build build`           |
| `build.gradle[.kts]`    | `./gradlew build`         | `.\gradlew.bat build`           |

More specialized build systems take priority over generic ones, in the order listed. `$(...)` is POSIX command substitution and `nproc` is GNU coreutils, so neither survives `cmd.exe`; Gradle generates a `gradlew.bat` alongside `gradlew` for exactly this reason, and `cmd.exe` does not accept a `./` prefix. A freshly initialised repository must build without the user having to discover the `command-execution-shell` key first.

## Cost-Based Selection Policy

When both clean and dirty starting points are available, the system uses a configurable cost function to decide which to use (when the user hasn't explicitly specified).

### Cost Model

```
cost(starting_point) = setup_time_weight * setup_time
                     + disk_space_weight * disk_usage
                     + predictability_weight * unpredictability_score
```

Where:

- `setup_time`: Time to prepare the starting point for use (0 for dirty, build_time for CleanBuild if not cached, cleanup_time for CleanClone)
- `disk_usage`: Incremental disk space consumed by this starting point
- `unpredictability_score`: 0 for clean, estimated based on age/divergence for dirty

### Default Weights

Most users are time-sensitive, so defaults favor fast launch:

```toml
[starting-point.cost-weights]
setup-time = 1.0      # High weight: prefer fast launch
disk-space = 0.1      # Low weight: disk is cheap
predictability = 0.2  # Medium weight: some preference for clean
```

Space-conscious profile:

```toml
[starting-point.cost-weights]
setup-time = 0.3
disk-space = 1.0      # High weight: minimize disk usage
predictability = 0.5
```

### Decision Algorithm

```
function select_starting_point(task):
    available = list_available_starting_points(task.repo, task.target_commit)

    if user_preference == "clean":
        return find_or_create_clean_build(task.target_commit)

    if user_preference == "dirty":
        dirty = find_dirty_starting_point(task.working_copy)
        if dirty:
            return dirty
        error("No dirty starting point available for this workspace")

    # Auto mode: use cost function
    candidates = []
    for sp in available:
        candidates.append((sp, compute_cost(sp)))

    # Include option to create new clean build if none cached
    if not has_clean_build_for_commit(task.target_commit):
        estimated_clean = estimate_clean_build_creation(task.target_commit)
        candidates.append((estimated_clean, compute_cost(estimated_clean)))

    return min(candidates, key=lambda x: x[1])[0]
```

## User Configuration

### CLI Flags

```bash
# Explicit starting point selection
ah task --starting-point clean "Fix the authentication bug"
ah task --starting-point dirty "Continue the refactoring"
ah task --starting-point auto "Implement the new feature"  # default

# Use specific snapshot
ah task --from-snapshot snap-abc123 "Review the changes"

# Force clean starting point creation (even if cached)
ah task --starting-point clean --rebuild "Test from scratch"
```

### TUI Dashboard

The TUI dashboard's Advanced Launch Options dialog includes a starting point selector (in the "Sandbox & Environment" section of `AdvancedLaunchOptions`). Users can choose between auto/clean/dirty modes or select a specific starting point by ID. The selector shows available starting points for the currently selected repository and branch. Defaults to "auto" when not explicitly set.

### Configuration File

Configuration follows the project's layered config convention (see [Configuration.md](Configuration.md)). Keys use kebab-case and match CLI flag names. The `[starting-point]` section follows the same pattern as `[sandbox]`:

```toml
[starting-point]
# Default mode: "auto" | "clean" | "dirty"
mode = "auto"
# Build command to run when creating or updating starting points.
# Can be populated by `ah repo init`. The system does not attempt to
# detect build systems — the user provides the exact command.
build-command = "just build"
# Maximum age before considering a clean starting point stale
max-age = "7d"
# Include untracked files (not ignored by VCS) in cross-environment deltas.
# Default false — only committed, staged, and unstaged tracked files are transferred.
include-untracked = false
# Paths to exclude from dirty snapshots (reduce bloat).
# Only relevant for providers that copy files (e.g. Git worktrees);
# CoW providers (ZFS, Btrfs, AgentHarborFS) snapshot the entire filesystem
# instantly and ignore this setting.
exclude = [
    "**/node_modules/.cache",
    "**/target/debug/incremental",
    "**/.pytest_cache",
]

# Cost weights for auto mode
[starting-point.cost-weights]
setup-time = 1.0
disk-space = 0.1
predictability = 0.2

# Cache management
[starting-point.cache]
max-size = "100GB"
eviction-threshold = "90GB"
per-repo-quota = "20GB"
# How long to keep tombstoned records (backing snapshot deleted) before purging.
tombstone-retention = "30d"

# Provider-native local VM image launch. Disabled by default so server startup
# does not probe QEMU/KVM or create the default ~/.ah-vm/qemu state directory.
[starting-point.local-vm-image-launcher]
enabled = false
qemu-base-dir = "/var/lib/agent-harbor/qemu"
```

When this launcher is enabled and a selected local-VM image artifact omits
explicit `targetRestUrl`/`targetWorkspaceIdentity` metadata, launch-time
bootstrap provisions an in-guest loopback REST access point with
`ah webui --host 127.0.0.1 --port <guestPort>` and exposes it to the host
through a retained SSH local port-forward bound to `127.0.0.1:<ephemeralPort>`.
Explicit metadata remains supported for legacy/test artifacts and bypasses
tunnel creation. Bootstrapped local-VM images currently use `/workspace` as the
target workspace identity, matching the Layer-4 image workspace convention used
by the devcontainer/OCI launcher; live image validation still needs to confirm
that concrete QEMU/KVM images mount or provide that path.

### Environment Variables

```bash
AH_STARTING_POINT_MODE=clean|dirty|auto
AH_STARTING_POINT_BUILD_COMMAND="just build"
AH_STARTING_POINT_CACHE_MAX_SIZE=100GB
AH_STARTING_POINT_LOCAL_VM_IMAGE_LAUNCHER_ENABLED=false
AH_STARTING_POINT_LOCAL_VM_IMAGE_LAUNCHER_QEMU_BASE_DIR=/var/lib/agent-harbor/qemu
```

## Integration with Existing Systems

### Architecture: Two Distinct Layers

The design separates concerns into two layers that must not be conflated:

**Layer 1 — Low-level filesystem snapshots** (`FsSnapshotProvider`):

- **Existing trait**: `crates/ah-fs-snapshots-traits/src/lib.rs`
- **Existing implementations**: `crates/ah-fs-snapshots/src/` (ZFS, Btrfs, Git, AgentHarborFS)
- **Scope**: Pure filesystem operations — import paths as snapshots, take snapshots, branch from snapshots, delete snapshots/workspaces, list. No knowledge of repositories, commits, builds, or tasks.
- **Trait methods** (low-level primitives): `snapshot_from_path()`, `snapshot_now()`, `branch_from_snapshot()`, `delete_snapshot()`, `delete_workspace()`, `list_snapshots()`
- **Free functions** (algorithms over the trait): `prepare_writable_workspace()` (snapshot + branch), GC/eviction (list + delete with policy)

**Layer 2 — High-level starting point management** (`StartingPointProvider`):

- **Target crate**: `crates/ah-starting-point/` (new, standalone-testable)
- **Existing precursor code**: the former REST `SnapshotCache` and the current
  `TaskExecutor::provision_workspace()` path in
  `crates/ah-rest-server/src/executor.rs`
- **Existing auto-snapshot logic**: `crates/ah-rest-server/src/auto_snapshot.rs`
- **Scope**: Repository-aware build caching, LRU eviction, clean/dirty selection, cost-based selection, workspace provisioning orchestration. Delegates to `FsSnapshotProvider` for actual snapshot operations.
- **Key operations**: List/find starting points by repo+commit, create clean clone (branch + VCS cleanup + snapshot) and clean build (build-command + snapshot) starting points, capture dirty starting points, select best starting point, prepare workspace for agent execution.

The `StartingPointProvider` trait proposed below generalizes the existing REST server code into a reusable abstraction. Its `HostFsStartingPointProvider` implementation wraps a `FsSnapshotProvider` and adds the repository/build/cache semantics.

**Related new crates**:

- `crates/ah-workspace-delta/` — Delta computation and application (ancestor search, working copy diff, delta apply, build command execution). Depends on `ah-repo` for all VCS operations. Standalone-testable with temporary git repos.
- `crates/ah-vm/` — VM orchestration trait and backends (Lima, QEMU/KVM, Hyper-V).
- `crates/ah-devcontainer/` — Devcontainer lifecycle management (devcontainer.json parsing, image building, REST access point bootstrap). Depends on `ah-container-runtime`.

Every execution environment — whether the local host, a long-lived VM, or a long-lived container — runs the same REST access point with the same `StartingPointProvider` → `FsSnapshotProvider` stack internally. The host never reaches into a remote environment to manipulate snapshots; it simply creates tasks via the environment's REST API:

```
Host                              Long-lived VM / Container
─────                             ──────────────────────────
ah CLI / WebUI                    REST access point
    │                                 │
    └── REST API call ───────────►    ├── StartingPointProvider (Layer 2)
                                      │       └── FsSnapshotProvider (Layer 1)
                                      └── TaskExecutor → agent process
```

Environment lifecycle (boot/pause/resume) is managed separately by VM orchestrators (Lima, QEMU/KVM, Hyper-V) or container runtimes (CRIU for checkpoint/restore), not by the starting point layer.

### StartingPointProvider Trait

```rust
/// A starting point that can be used to launch agent sessions.
pub struct StartingPoint {
    /// Unique identifier for this starting point.
    pub id: StartingPointId,

    /// The type of starting point (CleanClone, CleanBuild, or Dirty).
    pub kind: StartingPointKind,

    /// Repository URL this starting point is associated with.
    pub repo_url: String,

    /// The base commit this starting point was created from.
    pub base_commit: String,

    /// For dirty starting points: the working copy state (staged + unstaged changes,
    /// and optionally untracked files not ignored by the VCS).
    pub working_copy_patch: Option<Vec<u8>>,

    /// For dirty starting points: the SHA-256 of `working_copy_patch`, which
    /// tells two captures at the same `base_commit` apart.
    pub working_copy_digest: Option<Sha256Digest>,

    /// For clean build starting points: the digest of the `BuildConfig` the
    /// build ran (its command and every input it declares).
    pub build_config_digest: Option<Sha256Digest>,

    /// Storage backend metadata.
    pub storage: StorageBackend,

    /// Creation timestamp.
    pub created_at: DateTime<Utc>,

    /// Disk space consumed by this starting point (delta from parent).
    pub disk_usage_bytes: u64,

    /// Time taken to create this starting point.
    pub creation_duration: Duration,
}

pub enum StartingPointKind {
    /// Pristine VCS checkout at a specific commit — no build artifacts,
    /// no editor configs, no developer state. Created by branching from
    /// the workspace and running an aggressive VCS cleanup.
    CleanClone,
    /// Clean clone + successful build-command execution. This is the
    /// snapshot that agent sessions typically start from.
    CleanBuild,
    /// Captured from in-progress development (may include uncommitted changes).
    Dirty,
}

/// What a lookup asks for. Platform and environment are the provider's own:
/// each environment runs its own provider instance.
pub struct StartingPointSelector {
    pub repo_url: String,
    pub commit: String,
    pub kind: StartingPointKind,
    /// Required for `Dirty`.
    pub working_copy_digest: Option<Sha256Digest>,
    /// Required for `CleanBuild`.
    pub build_config_digest: Option<Sha256Digest>,
}

pub enum StorageBackend {
    /// Filesystem snapshot (ZFS, Btrfs, AgentHarborFS, Git).
    /// The same backend is used in every execution context (local host,
    /// long-lived containers, long-lived VMs) because each environment
    /// runs its own StartingPointProvider + FsSnapshotProvider stack.
    FsSnapshot(FsSnapshotRef),
}

/// Trait for managing starting points within a single execution environment.
/// Each environment (host, container, VM) runs its own instance of this trait
/// behind a REST access point.
#[async_trait]
pub trait StartingPointProvider: Send + Sync {
    /// List available starting points for a repository.
    async fn list(&self, repo_url: &str) -> Result<Vec<StartingPoint>>;

    /// Find the starting point that matches every field of the selector.
    /// A selector names exactly one content: `Dirty` requires
    /// `working_copy_digest` and `CleanBuild` requires `build_config_digest`,
    /// and a selector missing the field its kind requires is an error, never
    /// a match on the remaining fields.
    async fn find(
        &self,
        selector: &StartingPointSelector,
    ) -> Result<Option<StartingPoint>>;

    /// Get a specific starting point by ID. Returns an error if not found.
    async fn get(&self, id: &StartingPointId) -> Result<StartingPoint>;

    /// Create a clean clone starting point: branch from current workspace,
    /// run VCS cleanup to produce a pristine checkout, snapshot the result.
    async fn create_clean_clone(
        &self,
        repo_url: &str,
        commit: &str,
    ) -> Result<StartingPoint>;

    /// Create a clean build starting point: start from a clean clone (or
    /// a previous clean build for incremental builds), run build-command,
    /// snapshot the result.
    async fn create_clean_build(
        &self,
        repo_url: &str,
        commit: &str,
        build_config: &BuildConfig,
    ) -> Result<StartingPoint>;

    /// Capture a dirty starting point from current working copy.
    async fn capture_dirty(
        &self,
        workspace: &PreparedWorkspace,
    ) -> Result<StartingPoint>;

    /// Prepare a workspace from a starting point for agent execution.
    /// `WorkingCopyMode` is the existing enum from `crates/ah-domain-types/src/fs_snapshots.rs`
    /// (Auto, Overlay, Worktree, etc.) that controls how writable workspaces are created.
    async fn prepare_workspace(
        &self,
        starting_point: &StartingPoint,
        working_copy_mode: WorkingCopyMode,
    ) -> Result<PreparedWorkspace>;

    /// Delete a starting point and reclaim storage.
    async fn delete(&self, id: &StartingPointId) -> Result<()>;

    /// Get storage statistics.
    async fn storage_stats(&self) -> Result<StorageStats>;
}
```

### REST Server Integration

The REST server's `TaskExecutor` (`crates/ah-rest-server/src/executor.rs`) now
owns a `StartingPointProvider`, but workspace provisioning is only partially
migrated: `provision_workspace()` still shells out to `ah agent workspace
prepare` for the actual prepared workspace. The remaining Phase 1 M8-M9 work is
to make the selected starting point resolve and prepare directly through the
provider-backed path, then prove task workspaces use that selected state.

The intended completed migration shape is:

```rust
impl TaskExecutor {
    async fn provision_workspace(&self, session: &Session) -> Result<PreparedWorkspace> {
        let provider = self.starting_point_provider();

        // Determine user preference from session config
        let mode = session.config.starting_point_mode.unwrap_or(StartingPointMode::Auto);

        let starting_point = match mode {
            StartingPointMode::Clean => {
                // Find the clean build of this commit made with this build
                // config, or create one (clone + build)
                let selector = StartingPointSelector::clean_build(
                    &session.repo_url, &session.commit, build_config.digest());
                match provider.find(&selector).await? {
                    Some(found) => found,
                    None => provider.create_clean_build(&session.repo_url, &session.commit, &build_config).await?,
                }
            }
            StartingPointMode::Dirty => {
                // The capture of the working copy the session was launched
                // from, never another capture at the same commit
                let selector = StartingPointSelector::dirty(
                    &session.repo_url, &session.commit, session.working_copy_digest()?);
                provider.find(&selector)
                    .await?
                    .ok_or_else(|| anyhow!("No dirty starting point for this working copy"))?
            }
            StartingPointMode::Auto => {
                self.select_starting_point_by_cost(&session).await?
            }
            StartingPointMode::Specific(id) => {
                provider.get(&id).await?
            }
        };

        provider.prepare_workspace(&starting_point, session.working_copy_mode).await
    }
}
```

### Long-Horizon Task Execution Integration

Long-horizon sessions use dirty starting points for session branching and review workflows:

- When forking a session at a specific moment, the workspace state of the snapshot that moment resolves to ([Agent-Time-Travel.md](Agent-Time-Travel.md)) becomes a dirty starting point
- The forked session starts from that dirty starting point with the injected message
- **Review agents**: When an implementer agent completes its work, review agents are launched using the implementer's final workspace state as their starting point. This ensures reviewers see exactly the code changes the implementer produced.
- See [Agent-Time-Travel.md](Agent-Time-Travel.md) for session branching details
- See [Long-Horizon-Task-Execution.md](Long-Horizon-Task-Execution.md) for the implementer→reviewer workflow

### Sandboxing Integration

Every execution environment runs its own REST access point with `StartingPointProvider` + `FsSnapshotProvider` internally. The host creates tasks by calling the target environment's REST API:

- **Local sandbox**: The host's own REST access point manages starting points directly. The agent session runs inside an OS-level sandbox (namespaces/seccomp on Linux, Seatbelt on macOS) — see [Sandboxing-Strategies.md](Sandboxing/Agent-Harbor-Sandboxing-Strategies.md).
- **Long-lived devcontainer**: A REST access point runs inside the container. The host creates tasks via the container's REST API. Container lifecycle (start/stop/pause/resume via CRIU) is managed by the container runtime, independently of starting point operations.
- **Long-lived VM**: A REST access point runs inside the VM. The host creates tasks via the VM's REST API. VM lifecycle (boot/stop/pause/resume) is managed by VM orchestrators (Lima, QEMU/KVM, Hyper-V), independently of starting point operations.

This means there is no `RemoteStartingPointProvider` — each environment is self-contained. The starting point layer does not need to know whether it runs on bare metal, inside a container, or inside a VM.

For future per-task ephemeral environments (opt-in), starting points would be stored differently (QCOW2 backing files for VMs, OCI layers for containers), but this is not the default model.

## Cache Management

### LRU Eviction

Starting points are evicted using LRU (Least Recently Used) when cache limits are exceeded:

1. Track last-used timestamp for each starting point
2. When total cache size exceeds `eviction-threshold`, identify candidates
3. Evict least-recently-used starting points until under threshold
4. Never evict a starting point that a session holds (see "A starting point in use is never deleted" below)

#### A starting point in use is never deleted

A session holds its starting point from the moment the session is recorded
until its resources are given back (`reclaimed`): while it is queued,
provisioning, running, paused, stopping, dormant (`stopped`, `interrupted`,
`paused_by_budget`) or `finished`, it references the starting point by
record id and, for an image, by artifact identity. A launch records its
session, naming the starting point it selected, before it prepares the
workspace, so the reference exists before anything is read from the
snapshot.

Deletion, by eviction, `ah gc` or `delete`, first claims the starting point
with one conditional transition from `active` to `tombstone`, refused while
any session of the tenant holds it. The claim and a launch's session insert
are serialized by the database, so exactly one of them proceeds: a claimed
starting point is never prepared (preparing reads only an `active` record),
and a held one is never claimed. Provider deletion happens only after a
successful claim; a deletion that fails restores the claim it made.

### Database Self-Healing

The local database stores metadata about starting points as a secondary index over the filesystem provider (ZFS/Btrfs/AgentHarborFS/Git), which is the source of truth. Backing snapshots may disappear at any time — manual deletion, crash recovery, external `zfs destroy`, disk failure, etc.

**Tombstone protocol**: All code paths that read starting point records must verify the backing snapshot still exists via `FsSnapshotProvider`. If the snapshot is missing, the record is tombstoned (status set to `tombstone`, `tombstoned_at` set to now). Tombstoned records are excluded from normal queries (list, find, auto-select) but retained for diagnostics. After a configurable retention period (default: 30 days), tombstoned records are purged.

This self-healing approach means no separate reconciliation process is required — inconsistencies are detected and marked lazily as they are encountered. The `ah gc --starting-points` command also performs a full sweep.

### Garbage Collection

Periodic garbage collection removes:

- Orphaned starting points (no associated repository)
- Starting points older than `max-age` (if configured)
- Corrupted or incomplete starting points
- Tombstoned records past their retention period

Daemon startup also runs provider-native image artifact reconciliation before
publishing REST. The latest startup reconciliation outcome is persisted in the
tenant-scoped `image_gc_reconciliation_runs` table and exposed read-only via
`GET /api/v1/starting-points/gc/status` as `lastReconciliation`, including the
run status, timing, dry-run flag, cleanup counters, and any error message. If no
startup run has been recorded for the tenant, REST reports `status = "not-run"`;
if the status lookup itself fails, REST reports `status = "unavailable"`.

```bash
# Manual garbage collection
ah gc --starting-points
```

## Diagnostics

### Status Command

```bash
$ ah starting-points status

Repository: github.com/user/project
━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

Clean Starting Points:
  ID              Commit      Age    Size     Build Time
  sp-abc123       a1b2c3d     2d     1.2 GB   3m 42s
  sp-def456       e5f6g7h     5d     1.1 GB   3m 38s

Dirty Starting Points:
  ID              Base        Age    Size     Working Copy
  sp-dirty-001    a1b2c3d     4h     2.8 GB   +15 files, -3 files

Cache Statistics:
  Total size:     5.1 GB / 100 GB (5.1%)
  Starting points: 3
  Oldest:         5 days
  Most used:      sp-abc123 (12 launches)
```

### Health Check

The existing `ah health` command is extended with starting point diagnostics:

```bash
$ ah health --starting-points

Checking starting points...
  ✓ Cache directory exists and is writable
  ✓ Provider available: ZFS (score: 100)
  ✓ 3 starting points in cache
  ⚠ 1 starting point may be stale (older than 7 days)
  ⚠ 2 tombstoned starting points (backing snapshots missing)
  ✓ No orphaned starting points
  ✓ Total cache size within limits
```

## Implementation Status

See [Session-Starting-Points.plan.org](../milestones/Session-Starting-Points.plan.org) for implementation milestones and progress tracking.

Current implementation notes:

- The reusable `StartingPointProvider` layer exists in
  `crates/ah-starting-point/`, with host filesystem providers, cost-based
  selection helpers, local CLI/REST surfaces, and focused integration tests.
- `ah vm starting-point --clean` exists for Linux VM recipes and
  devcontainer recipes. It materializes a Layer-4 image from the project's
  Layer-3 recipe, checks out the requested commit via host-created Git
  bundles, runs the configured starting-point build command, runs the
  configured verification command, and caches the result by recipe content,
  helper script content, AH binary digest, Layer-3 cache key, and target
  commit.
- The clean VM/devcontainer recipe path is a practical Layer-4 image
  materialization path. It is not yet the full long-lived VM/container model
  where the target environment exposes its own REST access point and performs
  all `StartingPointProvider` operations internally.
- Cross-environment dirty delta primitives exist in `ah-workspace-delta`, and
  recipe-driven `ah vm starting-point --dirty` materialization computes a
  tracked-source payload on the host, copies it as a stage input, resets the
  guest-local checkout to the resolved ancestor/ref, and applies the payload
  inside the target environment. Long-lived VM/devcontainer targets still use
  the target REST delta API for the same operation. Direct host-share copying
  is not an acceptable fallback.
- Recipe build contexts for VM/devcontainer Layer-3 images are VCS-filtered and
  may carry host-computed patches for tracked dirty files so a dirty local
  checkout can be reproduced inside an isolated guest-local workspace. Clean
  Layer-4 starting points still reset to the requested committed ref and must
  not depend on uncommitted host filesystem artifacts.
- Linux QEMU clean starting-point materialization was validated on
  2026-06-24 for the Agent Harbor project recipe:
  `ah vm starting-point --from-recipe .ah/vm-recipe-linux.toml --backend qemu
--clean` rebuilt the Layer-3 project image, produced a distinct Layer-4
  image named
  `ah-linux-nixos-24.11-agent-harbor-startingpoint-<short-sha>-<materialization-hash>`,
  and deleted both transient build VMs after image finalization. A full fixed
  materialization at `7df5937920152f813bdecf44a5d8113f82f108a1` took 9m20.99s
  wall time after the AH binary digest changed; the Layer-3 stage took 90.431s
  and the Layer-4 `agent-harbor-starting-point` stage took 329.539s. The
  immediate same-input repeat returned Layer-3 and Layer-4 cache hits without
  booting a VM in 34.94s. The cache-hit path still spends tens of seconds
  hashing qcow2 images and should be optimized separately.
- A later Linux QEMU validation run on 2026-07-06 after rebuilding/importing
  the QEMU base image did not complete. With the then-current
  `.ah/vm-recipe-linux.toml` shape of 4 vCPU, 8192 MiB RAM, and 160 GiB disk,
  the Layer-3 bootstrap entered the `nix develop path:.#ci` warmup with
  `--accept-flake-config --command true`, locally built the CI devshell, saturated guest I/O,
  OOM-killed a compiler, and then hit the 3600s stage timeout. The Linux VM
  recipe is now sized to the documented AH test guest resource profile
  (8 vCPU, 16384 MiB RAM, 160 GiB disk); live QEMU materialization after that
  resize remains unproven.
- A 2026-08-25 full production QEMU run at
  `073310168a282267fc1035e1b9e474acf72f5a07` booted the real Layer-3 build VM,
  then failed closed before evaluating the project flake because the bounded
  dependency-context verifier could not find `python3` in the Layer-2 system
  path. The watchdog deleted the VM and left the scoped QEMU inventory empty.
  The QEMU NixOS Layer-2 module now includes one direct trusted `pkgs.python3`
  bootstrap package, matching the devcontainer boundary, and a real Nix
  evaluation proves that exact output is present once in both
  `environment.systemPackages` and the generated system path with `/bin`
  linked. The full live production recipe still requires a rerun.
- Generated clean starting-point Git bundle carriers are marked
  `cache_key = "metadata"` in the derived recipe. Their semantic identity is
  the resolved commit, submodule manifest, helper scripts, Layer-3 cache key,
  and AH binary digest; hashing Git bundle bytes directly caused repeated
  same-input Layer-4 materializations to rebuild because bundle archives are
  carrier files rather than stable cache-key inputs.
- The Agent Harbor Linux VM starting-point recipe keeps Cargo incremental
  compilation enabled by default, so the warmed image contains
  `target/debug/incremental` data for later task sessions. Recipes may set
  `AH_STARTING_POINT_CARGO_INCREMENTAL=0` when smaller images are more
  important than post-launch incremental build speed.
- The fully automated tracked-branch maintenance loop is not yet implemented.
  Current VM/devcontainer Layer 4 images are materialized on demand by
  explicit CLI/session paths, not continuously refreshed by the server for a
  project-configured branch set. Host filesystem-snapshot clean builds for
  `local-sandbox` jobs are not maintained at all: the command-backed builder
  refuses that target. Their maintenance is an approved planned change
  ([below](#planned-changes-filesystem-snapshot-maintenance-for-local-sandbox-starting-points)).
- The cloud reusable-image adapter model is specified here as of 2026-06-30.
  REST task launch has a `cloud-vm-image` route for the supported cloud
  orchestrator ids. As of NSP10 (2026-11-15) an exactly selected `aws-ec2`
  image launches through the daemon's AWS launcher and runs the session as a
  child VM session ([Cloud-VM-Adapters.md § "Cloud VM image starting points"](Cloud-VM-Adapters.md#cloud-vm-image-starting-points));
  the other providers still fail closed, and size/cost reporting for cloud
  image artifacts remains open.
- The shared idempotent recipe action contract is lowered by the current
  Dockerfile/BuildKit and local VM recipe builders. Cloud build planning retains
  the same action contract, but no in-repository production consumer currently
  executes that plan and no concrete live cloud adapter proof is claimed.
- `ah ssh` / `ah task --remote` project-bound remote development sessions exist
  in the current codebase. Their default in-place mode uses the remote real
  filesystem directly and does not restore managed starting points.
  AgentHarborFS/sandbox remote modes need explicit starting-point semantics and
  launch-time validation so unsupported selectors fail clearly. Generic
  SSH/WinRM administration remains outside this spec.

Validation expectations for VM/devcontainer review sessions:

- First materialization at a commit may run the configured build command; a
  repeated materialization with the same inputs should report a Layer-4 cache
  hit or a much shorter no-work path.
- Logs should show the Layer-3 project image selection, the
  `agent-harbor-starting-point` stage, the configured build/verify commands,
  and the final starting-point image tag
  `startingpoint-<short-sha>-<materialization-hash>`.
- The warmed workspace should be verified by observing incremental build
  behavior in later agent-session logs, not just by confirming that the image
  exists.
- Dirty cross-environment validation must cover both recipe-driven
  materialization and long-lived target REST application: apply an
  `ah-workspace-delta` payload inside the target environment, run the
  configured post-delta build command there, and snapshot that state without
  copying host build artifacts.

## Related Specifications

- [FS-Snapshots-Overview.md](FS-Snapshots/FS-Snapshots-Overview.md): Host filesystem snapshot providers
- [Agent-Time-Travel.md](Agent-Time-Travel.md): Session branching using dirty starting points
- [REST-Service/API.md](REST-Service/API.md): Task execution workflow in REST server
- [Sandboxing/Agent-Harbor-Sandboxing-Strategies.md](Sandboxing/Agent-Harbor-Sandboxing-Strategies.md): Sandbox strategies
- [Local-Mode.md](Local-Mode.md): Local mode operation
- [Long-Horizon-Task-Execution.md](Long-Horizon-Task-Execution.md): Long-horizon session management
- [Configuration.md](Configuration.md): Configuration file format
- [Devcontainer-Forking.md](Devcontainer-Forking.md)

## Planned Changes: Full Workspace Baselines and Session Subsets

☐ Prepare starting points keyed by workspace source revision, repository commit
map, dependency closure, materializer/build inputs, platform, and tenant. Derive
each session subset as a copy-on-write clone of the baseline in which excluded
repositories are renamed into a parking directory hidden from the agent; preserve
shared baselines, warm artifacts, dependency closure, and linked Git metadata. No
move journal is kept: a crash discards the clone. Providers without copy-on-write
clones materialize only the selected closure. See
[Workspace Repositories](Workspace-Repositories.md#full-workspace-starting-points-and-session-subsets).

☐ Name starting points, build them from a workspace or a subset of one (a
monorepo included), declare how their caches are produced and combined (composable
or whole-workspace only), let sessions contract them, and deliver them as bundles
to targets without images. See [Named Starting Points](Named-Starting-Points.md).

## Planned Changes: Filesystem-Snapshot Maintenance for `local-sandbox` Starting Points

> **Status:** `[status:approved]`. Approved, 2026-12-06, by the operator,
> Zahary Karadjov (relayed by rq-reform-mgr). Not yet implemented.

Serves: [Direct-Sandbox-Launch § Starting a job from a starting point](REST-Service/Direct-Sandbox-Launch.md#starting-a-job-from-a-starting-point).
That section makes freshness of a ref-resolved starting point the job of
[tracked branch maintenance](#tracked-branch-maintenance) and forbids a launch
to build inline. A runner pool that launches `local-sandbox` jobs with
`"startingPoint": { "repo", "ref", "kind": "clean-build" }` therefore needs that
loop to keep a host filesystem-snapshot clean build current, and today it
cannot: the command-backed builder supports only `devcontainer`/`oci-image` and
`local-vm`/`local-vm-image` and refuses every other target (`backend_for_request`,
[`branch_maintenance_command_builder.rs:182-221`](../crates/ah-rest-server/src/branch_maintenance_command_builder.rs)).

The change adds a third target to the **same** maintenance model: the same key,
worker, service, catalog, backoff, status and child-command bridge. It adds no
parallel loop. Where the existing paths already settle a question, this section
says only that the answer applies unchanged.

The target is **Linux only**. A Windows or macOS host refuses a `local-host`
tracked ref at startup. Native sandboxes on Windows hosts are a later step that
is specified and proven separately.

### What is maintained

- ☐ `[status:approved]` **Target.** A `starting-point.tracked-refs` entry whose
  execution environment has `kind = "local-host"` and
  `artifact-kind = "filesystem-snapshot"` is maintained as a **clean-build**
  host starting point. Its key is the existing `BranchMaintenanceKey`
  `(project, repo-url, ref, environment, architecture, artifact-kind)`
  ([`branch_maintenance.rs:31-87`](../crates/ah-starting-point/src/branch_maintenance.rs)).
  The environment name is `local-sandbox`. An entry whose `os` is not `linux`,
  or whose `os`/`arch` is not the host's (`StartingPointArchitecture::current()`),
  is rejected at startup.
- ☐ `[status:approved]` **Where it is written.** The starting point is created
  in the store from which the `local-sandbox` substrate resolves jobs: the
  daemon database, default tenant and branching snapshot provider that
  `daemon_starting_points` opens
  ([`crates/ah-cli/src/sandbox_jobs.rs:129-185`](../crates/ah-cli/src/sandbox_jobs.rs)).
  When that function reports starting points unsupported, the server refuses a
  `local-host` tracked ref at startup with the same reason. It never maintains
  a store that no job reads.
- ☐ `[status:approved]` **Checkout.** `repo-url` stays the repository identity
  that jobs name in `startingPoint.repo`. A `local-host` entry also names
  `checkout`: an existing Git checkout of that repository on the filesystem the
  branching provider snapshots. Maintenance fetches the tracked ref into the
  checkout. Today resolution of a local path only runs `git rev-parse`
  ([`branch_maintenance.rs:900-935`](../crates/ah-starting-point/src/branch_maintenance.rs)).
  The published record's `repo_url` is `repo-url`, never the checkout path, so
  that `ProviderStartingPointSource::resolve` finds it with `list(repo)`
  ([`sandbox_jobs/starting_points.rs:230-279`](../crates/ah-rest-server/src/sandbox_jobs/starting_points.rs)).
- ☐ `[status:approved]` **One seed repository per pool.** A pool's starting
  point is keyed by repository, commit and kind, like every host starting
  point. Each pool uses its own seed repository, so one tracked-ref entry
  maintains one seed. The filesystem (dataset) holding the checkout is
  configuration. This spec does not name it.
- ☐ `[status:approved]` **Build command from the seed repository.** The
  build command is `[starting-point] build-command` from the seed repository's
  `<repo>/.agents/config.toml` (repo scope, [Configuration](Configuration.md)),
  read at the resolved commit. The server's configuration names no command. A
  commit whose file names none fails the build, and nothing is published.
  `issues/2026-11-17-the-starting-point-catalog-takes-definitions-from-a-workspace-file-layer-of-any-trust-tier.org`
  records why a command from an in-tree file is untrusted input. Here the
  operator's tracked-ref entry, in the server's trusted configuration, is the
  decision to run that repository's command, and only the command is read
  from the file: no other key from it affects maintenance. The repository's
  code runs in any case, because a build command evaluates the repository. The
  sandbox described below is what confines it.
- ☐ `[status:approved]` **Records carry the ref.** A maintained clean build
  records the tracked ref as its artifact's `source_ref` and `local-host` as its
  execution environment. Today a host clean build records no `source_ref`
  (`completed_starting_point_from_snapshot`,
  [`host_fs.rs:1254-1289`](../crates/ah-starting-point/src/host_fs.rs)), so a
  ref-form job launch can match it only by commit.
- ☐ `[status:approved]` **Catalog.** `DbLayer4ArtifactCatalog` matches such
  records for `local-host` keys: clean-build kind, `filesystem-snapshot`
  artifact and the key's provider kind. Today it considers image-backed Layer-4
  records only (`record_matches_branch_maintenance_key` through
  `image_backed_layer4_record`,
  [`branch_maintenance_catalog.rs:90-97`](../crates/ah-rest-server/src/branch_maintenance_catalog.rs)).

### What triggers a refresh

- ☐ `[status:approved]` **The existing triggers, unchanged.** The scheduled
  pass runs every `refresh-cadence` (default 15 min,
  [`branch_maintenance.rs:109-134`](../crates/ah-starting-point/src/branch_maintenance.rs),
  started at [`server.rs:4564-4590`](../crates/ah-rest-server/src/server.rs)).
  It polls the ref and builds only when no valid artifact exists for the
  resolved commit (`find_valid_artifact`). The repository webhook
  `POST /api/v1/starting-points/branch-maintenance/webhook` and the manual
  `.../refresh` trigger a pass at once. Polling is the guaranteed path; the
  webhook only shortens latency. A pool that wants a refresh within minutes
  lowers `refresh-cadence` or wires the webhook.
- ☐ `[status:approved]` **Debounce.** A webhook or manual trigger for a key
  starts its pass after `debounce` (default `30s`) passes with no further
  trigger for that key, so a burst of pushes resolves the ref once. A trigger
  that arrives while the key's build runs does not queue a build of its own.
  It marks the key, and when the build ends exactly one follow-up pass runs and
  resolves the head current at that moment, skipping intermediate commits. This
  replaces, for every kind of key, the present behaviour in which each waiter
  serialized on the key's lock runs a full refresh after the owner
  ([`branch_maintenance.rs:446-454`](../crates/ah-starting-point/src/branch_maintenance.rs)).
- ☐ `[status:approved]` **Age.** As for image targets, `stale-after` (default
  2 h) rebuilds an unchanged commit once its current build is older than that.
  A job's `maxAgeSeconds` is compared with the starting point's creation time,
  so an operator sets `stale-after` below the smallest `maxAgeSeconds` that its
  pools use.

### How the clean build runs

- ☐ `[status:approved]` **Bridge.** `CommandBackedLayer4ArtifactBuilder` gains
  a `(LocalHost, FilesystemSnapshot)` arm. Like the existing arms, it spawns
  this executable as a child with the server's secrets scrubbed and hands over
  only the starting-point database
  ([`branch_maintenance_command_builder.rs:243-268, 437-452`](../crates/ah-rest-server/src/branch_maintenance_command_builder.rs)).
  The child is
  `ah starting-points create <checkout> --json --commit <resolved> --source-ref <ref> --repo-url <repo-url> --sandbox static`.
  The child reads the build command from the checked-out commit's
  `.agents/config.toml`.
  Its JSON summary is parsed with the same commit-mismatch check as
  `parse_starting_point_summary` (lines 312-378).
- ☐ `[status:approved]` **Base.** The build starts from a fresh writable
  branch of a snapshot, never from a live tree. The base is chosen in the order
  `create_clean_build_zfs` already uses
  ([`host_fs.rs:1004-1022`](../crates/ah-starting-point/src/host_fs.rs)),
  which is the default advance rule of [Clean Starting Points](#clean-starting-points):
  1. a clean clone of the target commit, when one exists;
  2. otherwise the nearest published clean build whose commit is an ancestor
     (incremental: check out the new commit, keep the untracked build outputs
     and the warm cache, run the command);
  3. otherwise a new clean clone (a build from scratch).

  A force-pushed ref therefore rebuilds from scratch. `rebuild = "clean"` on
  the entry always starts from a clean clone.

- ☐ `[status:approved]` **Sandbox.** Only the build command runs confined; the
  child performs the snapshot operations outside the sandbox. The command runs
  in the Linux static-mode sandbox used for `local-sandbox` jobs
  ([Local Sandboxing on Linux §5.4.1](Sandboxing/Local-Sandboxing-on-Linux.md)).
  The candidate workspace and a private `/tmp` are the only writable paths.
  Agent Harbor's state is hidden. `HOME` is a fresh directory inside the
  candidate. Network access is the job default, because fetching is the point
  of a warm build. No repository credential is released into the sandbox, as
  for named starting-point maintenance. The build has no container runtime and
  no `/dev/kvm`. An entry that sets `containers = true` gives its build the
  container runtime that sandbox jobs get
  ([Local Sandboxing on Linux §23](Sandboxing/Local-Sandboxing-on-Linux.md)),
  with that section's per-container admission only when the build's
  `admission` integration enables it, and nothing else. Today a host clean build runs its command
  unconfined ([`host_fs.rs:1066-1090`](../crates/ah-starting-point/src/host_fs.rs));
  without `--sandbox static` that behaviour is unchanged for an interactive
  `ah starting-points create`.
- ☐ `[status:approved]` **Identity.** The build runs as the daemon's own
  account, the account to which the snapshots daemon delegates the dataset. It
  is never elevated and holds no privilege that a job lacks. Snapshot and clone
  operations go through the snapshots daemon as they do today. As with named
  starting-point maintenance, a multi-tenant server does not run these builds.
- ☐ `[status:approved]` **Limits.** `build-timeout` (default `1h`) kills the
  build's process tree and fails the build. `build-limits` sets the cgroup v2
  `memory-max` and `pids-max` of the sandbox as safety limits; when it is
  unset, the static sandbox's defaults apply. A build that exceeds one fails.
  There is no CPU limit key. Without an admission integration, the static
  sandbox's default applies, which sets no CPU quota. With one, the build's
  width is what the integration grants, and a fixed `cpu.max` would hold the
  build below it.
- ☐ `[status:approved]` **Admission, opt-in.** By default a maintenance build
  is admitted by Agent Harbor alone: builds run one at a time per server
  (§ Concurrency), and no resource governor is involved. An entry may name an
  `admission` integration, so that a host's resource governor admits each
  build. Agent Harbor requires no particular governor. The integration is
  configuration only, and has two generic parts:
  - **`admission.wrapper`**: an argv prefix that the build command runs
    under, inside the sandbox. Placeholders `{org}`, `{seed}` and
    `{host-cpus}` are substituted; `{org}`/`{seed}` are the last two path
    components of `repo-url`, with a trailing `.git` removed from `{seed}`.
    The wrapper waits for admission, runs the command, and exits with its
    status. A wrapper that cannot admit the build exits non-zero, and the
    build fails and backs off like any failed build. It is never retried
    without the wrapper.
  - **`admission.sandbox`**: the name of a sandbox integration from the
    sandbox configuration that the build's sandbox gets: an exposed host
    endpoint, a delegated cgroup subtree, and the environment variables it
    sets ([Local Sandboxing on Linux §5.4.2](Sandboxing/Local-Sandboxing-on-Linux.md)).
    It is what lets the wrapper, and the build tools under it, reach the
    governor.
  - **`admission.env`**: further variables set for the wrapper, with the
    same placeholders.

  The candidate is allocated before the wrapper runs, because the wrapper
  runs inside the candidate's sandbox. A build waiting for admission is in
  flight, not failed.

- ☐ `[status:approved]` **The `runquota` preset.** `admission = { preset =
"runquota" }` is a shortcut that fills the generic settings for RunQuota:
  - `wrapper = ["runquota", "jobserver", "--width", "<width>", "--"]`. The
    width defaults to `1:{host-cpus}`, so the build can be granted less under
    load and more when the host is idle; the preset's `width` key overrides
    it. The jobserver holds the build's lease, exports the lease variables to
    the build (`RUNQUOTA_PARENT_LEASE` among them), and serves `make` and
    `cargo` one jobserver token per granted CPU slot through a FIFO reachable
    inside the sandbox. Agent Harbor sets none of the lease variables, so the
    build sees exactly the lease the jobserver holds. A `repro`, `nix`, `make`
    or `cargo` inside the build takes a sub-lease of it.
  - `sandbox`: the RunQuota preset of the sandbox-jobs integration (its class
    socket, so the lease has class `ci`, and its placement root, so the tree
    runs at the granted width).
  - `env`: `RUNQUOTA_SESSION=ci/{org}/{seed}/maintenance`. A name longer than
    RunQuota's 128-byte limit for session names is cut and ends in `-` and
    the CRC-32 of the full name in eight hex digits. All builds of one seed
    share one session group.

  The preset adds nothing that the generic settings cannot express, so
  another governor is wired in by writing those settings, or by a preset of
  its own.

### Publication

- ☐ `[status:approved]` **Atomic switch.** The candidate is allocated under a
  write-ahead intent. One transaction publishes it by inserting the
  starting-point record together with its exact snapshot closure
  (`allocate_zfs_starting_point_candidate`, `publish_zfs_starting_point`,
  [`host_fs.rs:591-656`](../crates/ah-starting-point/src/host_fs.rs)). An
  unpublished candidate is never listed. Job resolution takes the newest
  matching record by creation time (`select_newest_for_ref`,
  [`sandbox_jobs/starting_points.rs:155-168`](../crates/ah-rest-server/src/sandbox_jobs/starting_points.rs)),
  so the commit of that transaction is the moment new launches switch, and the
  record's creation time is its publication time. The other branching
  providers (Btrfs, AgentHarborFS) follow the same rule: the record is
  inserted only after the snapshot is complete.
- ☐ `[status:approved]` **Running jobs.** A job that is already running keeps
  its own branch of the previous snapshot. That snapshot is in use, so it is
  neither evicted nor deleted while the job's branch exists
  (Direct-Sandbox-Launch, "Cleanup").

### Retention and garbage collection

- ☐ `[status:approved]` **Old builds.** After each publication, maintenance
  deletes the key's maintained clean builds beyond the newest
  `retention.keep-successful` (default `2`) and, when `retention.max-age` is
  set, those older than it. Keeping two lets a launch that resolved just before
  the switch still branch. It deletes the clean clones it made as bases too,
  except the newest. A starting point that is in use is skipped and retried on
  the next pass. [LRU eviction](#lru-eviction) never chooses the current
  maintained starting point.
- ☐ `[status:approved]` **Warm cache.** The warm cache the build writes, such
  as the directory a job later uses as `XDG_CACHE_HOME`, must lie inside the
  checkout. It is then captured, versioned, branched and retired with the
  snapshot. Agent Harbor keeps no separate warm-cache store and does not set a
  job's environment from it; the pool's launch request does.
- ☐ `[status:approved]` **Nix roots.** The Nix store paths that a warm build
  realizes lie outside the snapshot. The build names the store paths to keep
  by leaving symbolic links to them, such as `nix build --out-link` results,
  in `.agents/gc-roots/` inside the candidate. At publication Agent Harbor
  reads that directory and registers each link that resolves into the Nix
  store as a garbage-collection root under the daemon state directory, one
  set per publication; Nix keeps each root's closure. It drops the set when
  that publication is retired. A store path that no link names is not
  protected. A link that does not resolve into the Nix store fails the build,
  and nothing is published. A published warm build keeps its store paths through any host
  collection, and a retired one releases them. Roots that the build writes into
  the checkout are not relied on, because they would point from clones that
  disappear, and the host's collection policy alone could remove the store
  paths of a published build.
- ☐ `[status:approved]` **Abandoned candidates.** A failed or crashed
  candidate is never published, and the existing intent recovery reclaims it.

### Failure handling

- ☐ `[status:approved]` A failed build publishes nothing. Causes include a
  non-zero exit, a timeout, a limit, an admission wrapper that cannot admit,
  and a fetch, snapshot or
  publication error. The previous starting point stays current. The failure
  is recorded in the key's status with its diagnostic redacted, backs off
  from one minute, doubled up to thirty
  (`backoff_for_failure`, [`branch_maintenance.rs:779`](../crates/ah-starting-point/src/branch_maintenance.rs)),
  and is logged at `warn`. There is no other fallback. Once the previous
  starting point is older than a job's `maxAgeSeconds`, that launch answers
  `422 starting-point-unavailable` as already specified. A pool therefore sees
  cold-start refusals rather than stale or empty workspaces it cannot tell
  apart from warm ones.

### Concurrency

- ☐ `[status:approved]` The existing key lock allows one build per key.
  Without an admission integration, builds of different keys run one at a
  time per server. With one, the server does not limit them: each waits in its
  own wrapper, and the governor decides how many run at once on the host.
  `max-concurrent-builds` sets an explicit bound in either case; it defaults
  to `1` without an integration and to no bound with one.

### Observability

- ☐ `[status:approved]` **Status.** For each key,
  `GET .../branch-maintenance/status` adds the current publication
  (`snapshotId`, `sourceCommit`, `publishedAt`, `ageSeconds`), the last build
  (`base`: `clean-clone` | `incremental` | `scratch`; `durationMs`,
  `logPath`). `durationMs` includes any time the admission wrapper waited;
  a governor reports its own wait times (RunQuota in its observation store).
- ☐ `[status:approved]` **Logs.** One `info` event when a build starts and one
  when it ends, with the key, commit, base snapshot, outcome and duration. The
  build command's full output goes to a log per attempt under the daemon state
  directory, of which the last ten per key are kept. The status carries a
  2 KiB excerpt of it (`output_excerpt`).
- ☐ `[status:approved]` **Metrics**, on the server's metrics listener:
  `ah_hub_starting_point_maintenance_builds_total{outcome}`,
  `ah_hub_starting_point_maintenance_build_duration_seconds`,
  and the gauge
  `ah_hub_starting_point_current_age_seconds{project,ref,environment}`. The
  configured tracked refs bound the gauge's label set.

### Configuration

The new keys belong to a `starting-point.tracked-refs` entry. They apply only
to `local-host` environments, and an entry that sets them for another
environment is refused.

```toml
[[starting-point.tracked-refs]]
project = "ci-seed"
repo-url = "https://example.invalid/org/ci-seed"
ref = "refs/heads/main"
refresh-cadence = "5m"
stale-after = "12h"
retention = { keep-successful = 2 }
checkout = "/path/on/the/snapshotted/filesystem/ci-seed"   # planned
debounce = "30s"                                           # planned
rebuild = "incremental"                                    # planned: incremental | clean
build-timeout = "1h"                                       # planned
build-limits = { memory-max = "16G", pids-max = 4096 }    # planned, safety limits only
admission = { preset = "runquota" }                        # planned, optional; no admission integration by default
# admission = { preset = "runquota", width = "2:16" }      # the preset with its width range overridden
# admission = { wrapper = ["my-governor", "wait", "--group", "ci/{org}/{seed}", "--"],
#               sandbox = "my-governor", env = { MY_GOVERNOR_CLASS = "ci" } }   # any other governor
containers = false                                         # planned, optional (default false)
fetch-credential = "…"                                     # planned; form open, see Open questions
execution-environments = [
  { kind = "local-host", name = "local-sandbox", os = "linux", arch = "x86_64", artifact-kind = "filesystem-snapshot" },
]
```

### Gating tests

Each test fails before the change, because the builder refuses the target or
the behaviour is absent, and passes after it. The real-ZFS tests run on the ZFS
test dataset through the snapshots daemon and fail, naming the remedy, when
either is missing
([Test Filesystem § Real-ZFS tests stay on the test dataset](Test-Filesystem.md#real-zfs-tests-stay-on-the-test-dataset)),
as `e2e_nsp3_tracked_ref_move_refreshes_without_operator_steps` does. On hosts
without ZFS the same scenarios run over the in-memory AgentHarborFS provider
that the AH5 job tests use
(`crates/ah-rest-server/src/sandbox_jobs/tests/starting_points_agentharborfs.rs`).

- ☐ Unit, `crates/ah-rest-server/src/branch_maintenance_command_builder.rs`:
  `command_builder_invokes_sandboxed_clean_build_for_local_host_filesystem_snapshot`
  checks the exact argv, the checkout as working directory, the scrubbed
  environment and the database handoff;
  `command_builder_refuses_local_host_without_checkout`
  checks that no command is spawned; `local_host_clean_build_reads_build_command_from_seed_repo_config`
  (`crates/ah-cli/src/starting_points.rs`) checks that the command comes
  from the commit's `.agents/config.toml` and that a commit without one fails
  and publishes nothing. The existing
  `command_builder_fails_closed_for_unsupported_environment_artifact_kind`
  keeps its cloud case.
- ☐ Unit, `crates/ah-starting-point/src/branch_maintenance.rs`:
  `triggers_during_an_in_flight_build_coalesce_into_one_follow_up_pass` and
  `a_burst_of_triggers_within_the_debounce_window_resolves_once`.
- ☐ Unit, `crates/ah-rest-server/src/branch_maintenance_catalog.rs`:
  `catalog_matches_published_host_clean_build_by_source_ref_and_provider`.
- ☐ Unit, `crates/ah-starting-point/src/host_fs.rs`:
  `maintained_clean_build_records_its_tracked_ref`.
- ☐ Integration, real ZFS on Linux,
  `crates/ah-rest-server/tests/local_sandbox_starting_point_maintenance_e2e.rs`.
  The production server and daemon run against real Git with a bare `file://`
  remote and no mocks. The test only pushes refs and waits on observable state.
  - `e2e_local_sandbox_ref_move_publishes_clean_build_and_jobs_resolve_it`: a
    push yields a new publication, and a ref-form job launch echoes the new
    `sourceCommit` and sees the warm-cache file the build wrote. Vacuity guard:
    the build counter moved. Negative control:
    `e2e_local_sandbox_unrelated_ref_move_builds_nothing`.
  - `e2e_local_sandbox_running_job_keeps_previous_starting_point`: a job
    started before the publication reads the old content to its end, a job
    started after reads the new, and the old snapshot is deleted only after the
    first job exits.
  - `e2e_local_sandbox_failed_build_keeps_previous_then_max_age_yields_422`.
  - `e2e_local_sandbox_build_is_confined_and_inherits_no_secret`: the build
    command's attempts to write `$HOME` outside the candidate and to read the
    daemon database fail, and a server secret is absent from its environment.
  - `e2e_local_sandbox_build_timeout_and_memory_limit_fail_the_build`.
  - `e2e_local_sandbox_retention_keeps_in_use_and_retires_unused`.
  - `e2e_local_sandbox_crash_before_publication_keeps_previous_and_reclaims_candidate`,
    using an abort point before the publication transaction, as NSP3 does.
  - `e2e_local_sandbox_build_without_admission_runs_unwrapped`: an entry
    with no `admission` builds with no wrapper and no sandbox integration
    (no endpoint visible, no delegated subtree), and two keys build one at a
    time. No resource governor runs on the test host or is consulted.
  - `e2e_local_sandbox_generic_admission_wraps_the_build`, RunQuota-free: a
    test-owned governor (a socket server the test starts, exposed through a
    generic sandbox integration, and a wrapper script that asks it for
    admission) gates the build. The build does not start until the test
    grants admission; the wrapper sees the substituted `{org}`/`{seed}` and
    the integration's environment; two keys build at once when both are
    granted. Negative control: the governor refuses, the wrapper exits
    non-zero, and the build fails and publishes nothing.
  - `e2e_local_sandbox_runquota_preset_leases_the_build`, against a real
    RunQuota daemon that the test starts and that serves `class-ci.sock`: an
    entry with `admission = { preset = "runquota" }` builds under a lease of
    class `ci`, in session group `ci/<org>/<seed>/maintenance`, whose width is
    a range. A `runquota run` inside the build takes a sub-lease of it (its
    parent in `runquota leases --json`), and a `make -j` inside it receives
    jobserver tokens. Negative control: the daemon stopped, the build fails
    and nothing is published.
  - `e2e_local_sandbox_build_has_no_container_runtime_or_kvm` by default.
  - `e2e_local_sandbox_publication_holds_nix_roots_until_retirement`: a store
    path that the build links from `.agents/gc-roots/` survives a collection
    while its publication is current and is collected after retirement.
    Negative control: a store path the build realized but did not link is
    collected while the publication is current.
- ☐ Integration, AgentHarborFS on Linux hosts without ZFS:
  `agentharborfs_ref_move_publishes_clean_build_and_jobs_resolve_it` and
  `agentharborfs_failed_build_keeps_previous_starting_point`.

### Open questions

- **Decision needed (operator).** How the fetch authenticates. Seed
  repositories are private, per organisation. Maintenance fetches the tracked
  ref into the checkout outside the sandbox, so the fetch needs a credential
  that the build never sees. The proposed shape is a per-entry
  `fetch-credential` reference that names a credential held by the server's
  credential store; its form, and which store holds it, are pending with the
  operator.
- **Decision needed (operator).** Confirm the Nix-roots rule above (one root
  per publication, dropped on retirement). The alternatives were roots written
  by the build into the checkout, which dangle once their clones are deleted,
  and the host's collection policy alone, which can remove a published warm
  build's store paths.
- **Decision needed (developer).** Reading the build command from the seed
  repository's `.agents/config.toml` treats the operator's tracked-ref entry as
  consent to run that repository's command. The interim rule for named
  starting points refuses commands from an untrusted in-tree layer (issue of
  2026-11-17). Confirm that a tracked-ref entry is sufficient trust here, or
  require the command to come from a commit the operator has accepted.
- **Decision needed (developer).** Whether a clean rebuild should also run
  periodically, every N incremental generations, to bound the drift of a seed
  that only ever advances incrementally.
