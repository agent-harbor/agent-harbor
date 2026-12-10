# Session Starting Points

Session starting points are pre-built, snapshot-backed workspace states from which agent
sessions launch almost instantly. Instead of cloning and building a repository from scratch
for every agent task, a starting point provides a ready-to-use workspace created from a
previous snapshot -- cutting session startup time from minutes to seconds.

This guide covers usage, configuration, troubleshooting, and internal architecture.

**Full specification**: [Session-Starting-Points.md](../specs/Session-Starting-Points.md)

---

## Table of Contents

1. [User Guide](#user-guide)
2. [Configuration Reference](#configuration-reference)
3. [Troubleshooting Guide](#troubleshooting-guide)
4. [Architecture (Developer Reference)](#architecture-developer-reference)

---

## User Guide

### What Are Starting Points?

A starting point is a snapshot of a repository workspace at a known state. When you launch
an agent session with `ah agent start`, the system can restore a starting point in
milliseconds (using copy-on-write filesystem snapshots) rather than performing a fresh clone
and build. Each agent gets an isolated working copy branched from the snapshot, so changes
made during one session never leak into another.

### Kinds of Starting Points

There are three kinds of starting points, each trading off differently between speed,
storage, and predictability:

| Kind            | What It Contains                                                                              | Best For                                            |
| --------------- | --------------------------------------------------------------------------------------------- | --------------------------------------------------- |
| **clean-clone** | Pristine VCS checkout at a specific commit, no build artifacts                                | Reproducible investigations, clean-room review      |
| **clean-build** | Clean clone + result of running the configured build command                                  | Fast agent launches with pre-built dependencies     |
| **dirty**       | Snapshot of your current development state, including uncommitted changes and build artifacts | "Hand off to the agent exactly what I'm looking at" |

### Backing Artifacts

Every new starting point also records a provider-neutral backing artifact. Artifact kinds are:

| Artifact kind         | Backing storage example                                      |
| --------------------- | ------------------------------------------------------------ |
| `filesystem-snapshot` | ZFS, Btrfs, AgentHarborFS, or Git snapshot                   |
| `oci-image`           | OCI image manifest digest                                    |
| `local-vm-image`      | QCOW2/raw/VHDX or another local VM image reference           |
| `cloud-vm-image`      | AMI, GCE image, Azure gallery image version, or Glance image |

Artifact identity is deterministic and immutable. It is computed from the artifact kind,
parent layer, recipe cache key, resolved source commit, source ref, execution environment,
architecture, and provider-native artifact reference. If any of those inputs changes, the
artifact is a different artifact and gets a different identity.

Artifact lifecycle metadata is mutable and does not affect identity: size, build duration,
created timestamp, last-used timestamp, use count, and retention class may be updated as
the cache is used or reconciled. Reusing an existing artifact ID for different content or a
different provider-native reference is invalid; create a new artifact record instead.
The provider-native reference is immutable: an OCI tag is resolved to its manifest
digest when the artifact is created ([Session-Starting-Points.md](../specs/Session-Starting-Points.md#artifact-identity-and-immutability)).

The auto-selection algorithm (mode `auto`) picks the best available starting point using a
cost function that balances launch time, disk usage, and predictability. See
[Configuration Reference](#configuration-reference) for how to tune the weights.

### Quick Start

#### Creating a Starting Point

Create a clean-clone starting point for the current repository and commit:

```bash
ah starting-points create --kind clean-clone
```

Create a clean-build starting point (runs the configured build command after cloning):

```bash
ah starting-points create --kind clean-build --build-command "cargo build"
```

#### Listing Starting Points

List all starting points for the current repository:

```bash
ah starting-points list
```

The output shows each starting point's ID, kind, commit, age, and disk usage.

#### Showing Starting Point Details

Inspect a specific starting point:

```bash
ah starting-points show <id>
```

This displays the full metadata including the backing snapshot provider, storage
information, and whether the entry is active or tombstoned.

#### Deleting a Starting Point

Remove a starting point that is no longer needed:

```bash
ah starting-points delete <id>
```

Deletion tombstones the database record (for audit purposes) and removes the backing
filesystem snapshot. Tombstoned records are purged automatically after the configured
retention period.

### Using Starting Points with Agent Sessions

Launch an agent session from a specific starting point:

```bash
ah agent start --starting-point <id> --task "Fix the login bug"
```

Let the system auto-select the best starting point for the current commit:

```bash
ah agent start --starting-point auto --task "Add unit tests for parser"
```

Force a clean environment (no build cache, no dirty state):

```bash
ah agent start --starting-point clean --task "Investigate flaky test"
```

Use your current working directory state as-is:

```bash
ah agent start --starting-point dirty --task "Continue where I left off"
```

### Capturing Dirty State

Capture a snapshot of your current workspace (including uncommitted changes and build
artifacts) as a dirty starting point:

```bash
ah starting-points capture
```

This creates a new starting point from the live filesystem state. The agent can then
launch from exactly the state you were working in. Dirty captures include:

- Staged and unstaged changes
- Partially built artifacts
- Developer-specific tool configuration within the workspace
- Untracked files (if `include-untracked` is enabled)

### Example Workflows

#### Workflow 1: Pre-build for a Team Repository

Set up a clean-build starting point so team members get fast agent launches:

```bash
# Configure the build command for this repo
ah repo init --build-command "npm ci && npm run build"

# Create the starting point at the current commit
ah starting-points create --kind clean-build

# Team members now get instant sessions
ah agent start --starting-point auto --task "Refactor auth module"
```

#### Workflow 2: Hand Off In-Progress Work

You are halfway through debugging an issue and want an agent to continue:

```bash
# Capture your current state
ah starting-points capture

# Launch the agent from your exact state
ah agent start --starting-point dirty --task "The bug is in src/parser.rs line 42, please fix it"
```

#### Workflow 3: Reproducible Investigation

Start from a pristine checkout to rule out environmental contamination:

```bash
ah starting-points create --kind clean-clone
ah agent start --starting-point clean --task "This test fails on CI but passes locally. Investigate."
```

---

## Configuration Reference

Starting point behavior is controlled via a layered configuration system. Settings can be
specified at multiple levels, with higher levels taking precedence.

### Configuration Precedence (highest to lowest)

1. CLI flags (e.g. `--cost-weights`)
2. Environment variables (`AH_STARTING_POINT_*`)
3. Repo-user config (`.agents/config.user.toml`)
4. Repo config (`.agents/config.toml`)
5. User config (`~/.config/agent-harbor/config.toml`)
6. System defaults

### TOML Configuration

All starting point settings live under the `[starting-point]` section:

```toml
[starting-point]
mode = "auto"                         # "auto", "clean", or "dirty"
build-command = "make -j$(nproc)"     # Shell command for clean-build creation
max-age = "30d"                       # Max age before stale warning
include-untracked = false             # Include untracked files in dirty captures
exclude = [".git", "node_modules"]    # Paths to exclude from capture

[starting-point.cost-weights]
time = 1.0                            # Higher = prefer fast-to-launch SPs
space = 1.0                           # Higher = prefer smaller SPs
predictability = 1.0                  # Higher = prefer clean SPs over dirty

[starting-point.cache]
max-size = "10GiB"                    # Maximum total cache size
eviction-threshold = "8GiB"           # Start eviction above this threshold
per-repo-quota = "5GiB"              # Per-repository storage quota
tombstone-retention = "7d"            # How long to keep tombstone records

[starting-point.local-vm-image-launcher]
enabled = false                       # Opt in to QEMU/KVM Layer-4 image launch
qemu-base-dir = "/var/lib/agent-harbor/qemu"
```

### Settings Reference

#### General Settings

| Key                 | Type     | Default                                             | Description                                                                             |
| ------------------- | -------- | --------------------------------------------------- | --------------------------------------------------------------------------------------- |
| `mode`              | string   | `"auto"`                                            | Selection mode: `auto` (cost-based), `clean` (always clean), `dirty` (always dirty)     |
| `build-command`     | string   | _(none)_                                            | Shell command for clean-build creation. Auto-detected from build system files if unset. |
| `max-age`           | duration | `"30d"`                                             | Starting points older than this trigger a stale warning in health checks                |
| `include-untracked` | bool     | `false`                                             | Whether to include untracked files when capturing dirty starting points                 |
| `exclude`           | string[] | `[".git", "node_modules", "target", "__pycache__"]` | Glob patterns for paths to exclude from capture                                         |

#### Which shell interprets `build-command`

`build-command` is a single string, so an interpreter has to run it. Agent
Harbor uses **the platform's native command interpreter**, chosen from the
target alone:

| Host    | Interpreter                                  |
| ------- | -------------------------------------------- |
| Unix    | `sh -c <command>`                            |
| Windows | `%ComSpec% /C <command>` (i.e. `cmd.exe /C`) |

The choice never depends on what happens to be installed. In particular,
Windows does **not** fall back to an MSYS/Git-for-Windows `sh` when one is on
`PATH`: that would make the same repository configuration behave differently on
two Windows machines, and would hand a `cmd`-flavoured command to `sh` on a
developer box that has Git Bash. `%ComSpec%` always exists on Windows, so this
interpreter can never fail with "program not found".

A consequence worth planning for: a `build-command` written in POSIX shell
(`make -j$(nproc)`, `[ -f x ] && …`) will **not** run under `cmd.exe`. The
`command-execution-shell` configuration keys select a different interpreter
explicitly — see
[Configuration.md §"Command execution shell"](../specs/Configuration.md#command-execution-shell)
for the full contract:

```toml
# In your user config (~/.config/agent-harbor/config.toml): run POSIX build
# commands under a POSIX shell on Windows, and leave every other platform on
# its native default.
command-execution-shell-windows = ["C:\\Program Files\\Git\\bin\\sh.exe", "-c"]
```

These keys choose the program the machine runs, so they are security-critical
and read only from trusted scopes: a repository's `.agents/config.toml` (or
`.agents/config.user.toml`) cannot set them, and `ah config --explain-security`
shows a repository value that would otherwise apply as ignored. They are top-level keys, so the
invoking user can also set them as `AH_COMMAND_EXECUTION_SHELL` /
`AH_COMMAND_EXECUTION_SHELL_WINDOWS` through the standard environment layer.

`ah repo init` already emits a detected `build-command` that is valid for the
platform it ran on (`make -j%NUMBER_OF_PROCESSORS%` and `.\gradlew.bat build` on
Windows), so this key is needed only when a project deliberately wants one
command string interpreted the same way everywhere. When a build command fails,
the error names the interpreter that ran it and the configuration key that
selected it, so a cross-platform mismatch is diagnosable rather than mysterious.

#### Cost Weights (`[starting-point.cost-weights]`)

These weights control the auto-selection cost function. Only the ratios between weights
matter -- `time=2, space=1` is identical to `time=4, space=2`. All default to `1.0`
(equal importance).

| Key              | Type | Default | Description                                                                                                  |
| ---------------- | ---- | ------- | ------------------------------------------------------------------------------------------------------------ |
| `time`           | f64  | `1.0`   | Weight for launch speed. Higher values prefer starting points that are fast to create (i.e. already cached). |
| `space`          | f64  | `1.0`   | Weight for storage footprint. Higher values prefer smaller starting points.                                  |
| `predictability` | f64  | `1.0`   | Weight for determinism. Higher values prefer clean starting points over dirty ones.                          |

The cost function normalizes each dimension to `[0, 1]`:

- **Time score**: `min(creation_duration_secs / 600, 1.0)`
- **Space score**: `min(disk_usage_bytes / 10 GiB, 1.0)`
- **Predictability score**: `clean-clone = 0.0`, `clean-build = 0.3`, `dirty = 1.0`

See [`crates/ah-starting-point/src/cost.rs`](../crates/ah-starting-point/src/cost.rs) for
the implementation.

#### Cache Settings (`[starting-point.cache]`)

| Key                   | Type     | Default   | Description                                              |
| --------------------- | -------- | --------- | -------------------------------------------------------- |
| `max-size`            | byte str | `"10GiB"` | Maximum total cache size across all repositories         |
| `eviction-threshold`  | byte str | `"8GiB"`  | LRU eviction triggers when total cache exceeds this      |
| `per-repo-quota`      | byte str | `"5GiB"`  | Maximum cache size for a single repository               |
| `tombstone-retention` | duration | `"7d"`    | How long tombstoned records are kept before being purged |

#### GC Settings (CLI flags for `ah gc starting-points`)

These settings control the garbage collection pipeline and can be passed as CLI flags.
They have different defaults from the config-file cache settings because GC operates
over a whole tenant's store (all of its repositories); it never reads another tenant's
records:

| Flag                    | Default  | Description                                                                              |
| ----------------------- | -------- | ---------------------------------------------------------------------------------------- |
| `--tombstone-retention` | 30 days  | Days to retain tombstoned records before purging                                         |
| `--max-age`             | 90 days  | Starting points older than this are removed                                              |
| `--eviction-threshold`  | 50 GiB   | Total cache size threshold for LRU eviction                                              |
| `--per-repo-quota`      | 10 GiB   | Per-repository size quota                                                                |
| `--dry-run`             | _(off)_  | Show what would be removed without removing                                              |
| `--json`                | _(off)_  | Output results in JSON format                                                            |
| `--known-repos`         | _(none)_ | Comma-separated list of known repo URLs; orphaned entries (not in this list) are removed |

### Environment Variables

All configuration fields can be overridden via environment variables with the
`AH_STARTING_POINT_` prefix. The variable name is derived from the TOML path by
uppercasing and replacing hyphens/dots with underscores:

| Environment Variable                                      | Maps To                                                |
| --------------------------------------------------------- | ------------------------------------------------------ |
| `AH_STARTING_POINT_MODE`                                  | `starting-point.mode`                                  |
| `AH_STARTING_POINT_BUILD_COMMAND`                         | `starting-point.build-command`                         |
| `AH_STARTING_POINT_MAX_AGE`                               | `starting-point.max-age`                               |
| `AH_STARTING_POINT_INCLUDE_UNTRACKED`                     | `starting-point.include-untracked`                     |
| `AH_STARTING_POINT_COST_WEIGHTS_TIME`                     | `starting-point.cost-weights.time`                     |
| `AH_STARTING_POINT_COST_WEIGHTS_SPACE`                    | `starting-point.cost-weights.space`                    |
| `AH_STARTING_POINT_COST_WEIGHTS_PREDICTABILITY`           | `starting-point.cost-weights.predictability`           |
| `AH_STARTING_POINT_CACHE_MAX_SIZE`                        | `starting-point.cache.max-size`                        |
| `AH_STARTING_POINT_CACHE_EVICTION_THRESHOLD`              | `starting-point.cache.eviction-threshold`              |
| `AH_STARTING_POINT_CACHE_PER_REPO_QUOTA`                  | `starting-point.cache.per-repo-quota`                  |
| `AH_STARTING_POINT_CACHE_TOMBSTONE_RETENTION`             | `starting-point.cache.tombstone-retention`             |
| `AH_STARTING_POINT_LOCAL_VM_IMAGE_LAUNCHER_ENABLED`       | `starting-point.local-vm-image-launcher.enabled`       |
| `AH_STARTING_POINT_LOCAL_VM_IMAGE_LAUNCHER_QEMU_BASE_DIR` | `starting-point.local-vm-image-launcher.qemu-base-dir` |

### Config File Locations

| Level     | Path                                      | Scope                          |
| --------- | ----------------------------------------- | ------------------------------ |
| System    | Built-in defaults                         | All users, all repos           |
| User      | `~/.config/agent-harbor/config.toml`      | All repos for the current user |
| Repo      | `.agents/config.toml` (in repo root)      | All users of this repo         |
| Repo-user | `.agents/config.user.toml` (in repo root) | Current user, this repo only   |

See also: [Configuration specification](../specs/Configuration.md)

---

## Troubleshooting Guide

### Common Issues

#### "Starting point not found"

**Symptom**: `ah agent start --starting-point <id>` fails with "starting point not found".

**Possible causes**:

1. The starting point was deleted or garbage-collected.
2. The starting point was tombstoned because its backing snapshot is missing.
3. The ID was mistyped.

**Resolution**:

```bash
# Check if the starting point exists (including tombstoned entries)
ah starting-points show <id>

# If tombstoned, the backing snapshot was missing. Create a new one:
ah starting-points create --kind clean-build
```

#### Stale or Corrupted Entries

**Symptom**: `ah starting-points list` shows entries that cannot be used, or agent
sessions fail to launch from an existing starting point.

**Resolution**:

```bash
# Run garbage collection to clean up corrupted and stale entries
ah gc starting-points

# Use --dry-run first to preview what will be removed
ah gc starting-points --dry-run
```

GC Phase 5 specifically detects corrupted or incomplete starting points (entries with
malformed `storage_json`, zero-byte disk usage, or other integrity violations) and
removes them.

#### Missing Backing Snapshots

**Symptom**: A starting point exists in the database, but the underlying filesystem
snapshot has been deleted externally (e.g. ZFS dataset destroyed manually).

**How self-healing works**: The system uses a tombstone mechanism. When any read operation
(list, find, get) discovers that a backing snapshot is missing, it automatically tombstones
the database record. The tombstoned record is kept for the configured retention period
(default: 7 days in config, 30 days in GC) for diagnostic purposes, then purged by the
GC pipeline.

**Manual resolution**:

```bash
# Run GC to reconcile database state with filesystem
ah gc starting-points

# Phase 1 (reconciliation sweep) verifies every active record and
# tombstones any entries whose backing snapshot no longer exists.
```

#### Cache Too Large

**Symptom**: Disk usage from starting point snapshots has grown beyond acceptable limits.

**Resolution**:

```bash
# Run GC with default thresholds (50 GiB global, 10 GiB per-repo)
ah gc starting-points

# Or with custom thresholds
ah gc starting-points --eviction-threshold 20000000000 --per-repo-quota 5000000000

# Preview before running
ah gc starting-points --eviction-threshold 20000000000 --dry-run
```

GC applies LRU (Least Recently Used) eviction: the oldest, least-used starting points
are removed first until the cache is within the threshold.

#### Build Command Failures

**Symptom**: `ah starting-points create --kind clean-build` fails because the build
command exits with a non-zero status.

**Resolution**:

1. Check the build logs for the specific error.
2. Verify the build command works in a clean checkout of the repository.
3. If the failure is transient, retry with `--rebuild` to start from a fresh clean-clone:
   ```bash
   ah starting-points create --kind clean-build --rebuild
   ```
4. If the build command is misconfigured, update it:
   ```bash
   # In .agents/config.toml
   [starting-point]
   build-command = "npm ci && npm run build"
   ```

### Health Diagnostics

Run the starting-points health check to get a diagnostic overview:

```bash
ah health --starting-points
```

This reports:

- Total number of active starting points
- Number of tombstoned entries (warning if > 0)
- Per-repository breakdown with disk usage
- Stale entries (older than `max-age`)
- Overall cache size vs. configured thresholds

### GC Command Reference

The `ah gc starting-points` command runs a 7-phase garbage collection pipeline:

| Phase | Name                    | What It Does                                                                                   |
| ----- | ----------------------- | ---------------------------------------------------------------------------------------------- |
| 1     | Reconciliation sweep    | Verifies every active record's backing snapshot exists; tombstones missing ones                |
| 2     | Tombstone purge         | Permanently deletes tombstoned records older than the retention period                         |
| 3     | Orphan removal          | Removes starting points for repositories not in `--known-repos` (skipped if flag not provided) |
| 4     | Stale removal           | Removes starting points older than `--max-age`                                                 |
| 5     | Corruption detection    | Removes entries with malformed metadata or zero-byte disk usage                                |
| 6     | LRU eviction            | Evicts least-recently-used entries until total cache is below `--eviction-threshold`           |
| 7     | Per-repo quota eviction | Evicts oldest entries per repository until each repo is below `--per-repo-quota`               |

Example usage:

```bash
# Standard GC run
ah gc starting-points

# Preview without changes
ah gc starting-points --dry-run

# Custom retention and thresholds
ah gc starting-points \
  --tombstone-retention 14 \
  --max-age 60 \
  --eviction-threshold 30000000000 \
  --per-repo-quota 5000000000

# Include orphan detection
ah gc starting-points --known-repos "https://github.com/org/repo1,https://github.com/org/repo2"

# Machine-readable output
ah gc starting-points --json
```

### Local Image-Store GC

`ah vm gc` reconciles a selected local VM or devcontainer image store with the
active Layer-3 and Layer-4 image-artifact records in the local starting-point
database. This is distinct from `ah gc starting-points`: it applies native
image retention (`--keep` and `--older-than`), cleans backend-owned interrupted
image operations, and removes catalog rows whose provider-native image no
longer exists.

Reconciliation is scoped to the selected backend. A local VM record's provider
and `local-vm` execution-environment name must both identify that backend. OCI
reconciliation currently requires an `oci` provider and the selected
`devcontainer`/`docker` backend. Records for cloud providers, unselected local
providers, non-image starting points, base images, and artifacts used by active
or resumable sessions are not removed.

Use `--dry-run` before applying cleanup:

```bash
ah vm --orchestrator qemu --json gc --keep 3 --dry-run
ah vm --orchestrator qemu --json gc --keep 3
```

Dry-run reports native image candidates, interrupted-operation residue, stale
metadata records, and inspection failures without creating GC claims or
deleting provider/catalog state. Apply mode atomically claims each catalog row,
checks session use again, and re-probes provider state before removal. A
provider inspection error leaves the row and image unchanged. A failed native
deletion restores the exact claim; successful deletion finalizes only that
claim.

JSON output includes `image_candidate_count`,
`metadata_residue_candidate_count`, `metadata_residue_removed`,
`metadata_records_removed`, and identity-bearing failure entries. Human-readable
output names affected records and ends with candidate, deletion, metadata, and
failure counts. Repeating a successful run is idempotent.

---

## Architecture (Developer Reference)

This section is intended for developers working on the Agent Harbor codebase. It explains
the internal design of the starting points subsystem.

### Layer Model

The starting points subsystem is organized into two layers:

```
+--------------------------------------------------------------+
|  Layer 2: StartingPointProvider                               |
|  Repository-aware, build-aware, lifecycle management          |
|  Crate: ah-starting-point                                    |
+--------------------------------------------------------------+
|  Layer 1: FsSnapshotProvider                                  |
|  Pure filesystem snapshot operations (create/restore/delete)  |
|  Crate: ah-fs-snapshots-traits (trait) + ah-fs-snapshots      |
+--------------------------------------------------------------+
|  Filesystem backends: ZFS, Btrfs, AgentHarborFS, Git                |
+--------------------------------------------------------------+
```

**Layer 1 (`FsSnapshotProvider`)** handles raw snapshot operations: creating a snapshot of
a directory, restoring it as a writable working copy, listing snapshots, and deleting them.
It has no knowledge of repositories, commits, or builds. The trait is defined in
[`crates/ah-fs-snapshots-traits/src/lib.rs`](../crates/ah-fs-snapshots-traits/src/lib.rs),
with backend implementations in:

- [`crates/ah-fs-snapshots/src/zfs.rs`](../crates/ah-fs-snapshots/src/zfs.rs) (ZFS)
- [`crates/ah-fs-snapshots/src/btrfs.rs`](../crates/ah-fs-snapshots/src/btrfs.rs) (Btrfs)
- [`crates/ah-fs-snapshots/src/git.rs`](../crates/ah-fs-snapshots/src/git.rs) (Git)
- [`crates/ah-fs-snapshots/src/agentharborfs.rs`](../crates/ah-fs-snapshots/src/agentharborfs.rs) (AgentHarborFS)
- [`crates/ah-fs-snapshots/src/lib.rs`](../crates/ah-fs-snapshots/src/lib.rs) (provider selection)

See also: [FS-Snapshots-Overview](../specs/FS-Snapshots/FS-Snapshots-Overview.md)

**Layer 2 (`StartingPointProvider`)** adds repository, commit, and build semantics on top
of Layer 1. It manages the creation of clean-clone, clean-build, and dirty starting points,
auto-selection via the cost function, and the tombstone lifecycle. The trait is defined in
[`crates/ah-starting-point/src/provider.rs`](../crates/ah-starting-point/src/provider.rs).

### Database Schema

Starting point metadata is stored in the `starting_points` table in the local SQLite
database managed by the `ah-local-db` crate. The table schema
(from [`crates/ah-local-db/migrations/20260921000001_genesis.up.sql`](../crates/ah-local-db/migrations/20260921000001_genesis.up.sql), which defines `starting_points`; the per-feature migrations that previously carried this table were flattened into that single genesis migration):

| Column                 | Type    | Description                                                                 |
| ---------------------- | ------- | --------------------------------------------------------------------------- |
| `id`                   | TEXT PK | Unique starting point identifier (UUID)                                     |
| `tenant_id`            | TEXT    | Multi-tenant isolation key                                                  |
| `kind`                 | TEXT    | One of `clean-clone`, `clean-build`, `dirty`                                |
| `repo_url`             | TEXT    | Repository URL this starting point belongs to                               |
| `base_commit`          | TEXT    | Git commit hash at which the starting point was created                     |
| `working_copy_patch`   | BLOB    | Optional patch for dirty starting points                                    |
| `storage_json`         | TEXT    | JSON describing the backing snapshot (provider kind, snapshot ID, metadata) |
| `created_at`           | TEXT    | ISO 8601 creation timestamp                                                 |
| `disk_usage_bytes`     | INTEGER | Estimated disk usage of the backing snapshot                                |
| `creation_duration_ms` | INTEGER | How long creation took (used by the cost function)                          |
| `status`               | TEXT    | `active` or `tombstone`                                                     |
| `tombstoned_at`        | TEXT    | ISO 8601 timestamp when tombstoned (NULL if active)                         |
| `updated_at`           | TEXT    | ISO 8601 last-modified timestamp                                            |

Key indexes support efficient lookups by `(tenant_id, repo_url)`,
`(tenant_id, repo_url, base_commit)`, `(tenant_id, status)`, and
`(status, tombstoned_at)` for GC queries.

### Tombstone Lifecycle

Starting points follow a three-state lifecycle:

```
  create          backing snapshot missing          retention expired
 -------> active --------------------------> tombstone ----------------> purged
            |                                    ^                    (record deleted)
            |        manual delete               |
            +------------------------------------+
```

1. **Active**: The starting point is usable. Its backing snapshot exists on the filesystem.
2. **Tombstoned**: The backing snapshot is missing (deleted externally, or explicitly
   removed via `ah starting-points delete`). The database record is kept with a
   `tombstoned_at` timestamp for diagnostics. Self-healing: any read operation that
   discovers a missing snapshot automatically tombstones the record.
3. **Purged**: The tombstoned record has exceeded the retention period and is permanently
   deleted from the database by GC Phase 2.

### Provider Chain

The flow from CLI command to filesystem operation:

```
CLI (ah starting-points create)
  |
  v
StartingPointProvider (crates/ah-starting-point/src/provider.rs)
  |  - Validates parameters
  |  - Manages database records via ah-local-db
  |  - Orchestrates build commands for clean-build
  |
  v
FsSnapshotProvider (crates/ah-fs-snapshots-traits/src/lib.rs)
  |  - Creates/restores/deletes filesystem snapshots
  |  - Platform-specific implementation (ZFS, Btrfs, Git, AgentHarborFS)
  |
  v
Filesystem (ZFS dataset, Btrfs subvolume, Git worktree, etc.)
```

For agent session launch:

```
CLI (ah agent start --starting-point <id>)
  |
  v
StartingPointProvider.prepare_workspace()
  |  - Looks up the starting point by ID or runs auto-selection
  |  - Calls FsSnapshotProvider to create a writable branch from the snapshot
  |  - Applies workspace delta if needed (for cross-environment scenarios)
  |
  v
Agent runs in the isolated working copy
```

### Key Crates

| Crate                    | Role                                                                                 | Entry Point                                                                                       |
| ------------------------ | ------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------- |
| `ah-starting-point`      | Core provider trait, auto-selection algorithm, cost function, host-FS implementation | [`crates/ah-starting-point/src/lib.rs`](../crates/ah-starting-point/src/lib.rs)                   |
| `ah-local-db`            | SQLite persistence for starting point records (CRUD, queries, tombstoning)           | [`crates/ah-local-db/src/lib.rs`](../crates/ah-local-db/src/lib.rs)                               |
| `ah-domain-types`        | Data types: `StartingPoint`, `StartingPointId`, `StartingPointKind`, `BuildConfig`   | [`crates/ah-domain-types/src/starting_point.rs`](../crates/ah-domain-types/src/starting_point.rs) |
| `ah-fs-snapshots`        | Unified filesystem snapshot dispatcher (delegates to backend providers)              | [`crates/ah-fs-snapshots/src/lib.rs`](../crates/ah-fs-snapshots/src/lib.rs)                       |
| `ah-fs-snapshots-traits` | `FsSnapshotProvider` trait definition                                                | [`crates/ah-fs-snapshots-traits/src/lib.rs`](../crates/ah-fs-snapshots-traits/src/lib.rs)         |
| `ah-workspace-delta`     | Workspace delta computation and application for cross-environment transfers          | [`crates/ah-workspace-delta/src/lib.rs`](../crates/ah-workspace-delta/src/lib.rs)                 |
| `ah-config-types`        | `StartingPointConfig`, `CostWeightsConfig`, `CacheConfig` types                      | [`crates/ah-config-types/src/starting_point.rs`](../crates/ah-config-types/src/starting_point.rs) |
| `ah-cli`                 | CLI commands (`starting-points`, `gc starting-points`, `health --starting-points`)   | [`crates/ah-cli/src/starting_points.rs`](../crates/ah-cli/src/starting_points.rs)                 |

### Auto-Selection Algorithm

When the starting point mode is `auto`, the system selects the optimal starting point
using a cost function (see
[`crates/ah-starting-point/src/auto_select.rs`](../crates/ah-starting-point/src/auto_select.rs)):

1. List the tenant's active starting points for the target repository and commit whose
   execution environment and architecture are the session's. Across environments a dirty
   starting point is not a candidate
   ([Session-Starting-Points.md](../specs/Session-Starting-Points.md), Cross-Environment
   Handling). Only these candidates are ranked.
2. For each candidate, compute a scalar cost:
   ```
   cost = w_time * time_score + w_space * space_score + w_pred * predictability_score
   ```
   Where weights are normalized so they sum to 1.0, and each dimension score is in `[0, 1]`.
3. Select the candidate with the lowest cost.
4. If no candidates exist, recommend creating a new clean-clone.

The algorithm is intentionally pure (no I/O, no async) for testability. The integration
entry point `resolve_auto_starting_point` in the same module combines provider I/O
(listing candidates) with the pure cost-based selection.

### Delta Application

When an agent session runs in a different environment (e.g. a Linux VM on a macOS host),
the workspace delta system transfers only VCS-tracked file differences rather than the
full workspace. The implementation lives in the `ah-workspace-delta` crate:

- [`crates/ah-workspace-delta/src/compute.rs`](../crates/ah-workspace-delta/src/compute.rs) -- computes the delta between two workspace states
- [`crates/ah-workspace-delta/src/apply.rs`](../crates/ah-workspace-delta/src/apply.rs) -- applies a computed delta to a target workspace

Delta application is relevant for dirty starting points in cross-environment scenarios
where the full filesystem state cannot be transferred directly.

### GC Pipeline

The garbage collection pipeline (implemented in
[`crates/ah-cli/src/gc.rs`](../crates/ah-cli/src/gc.rs)) runs seven phases sequentially:

1. **Reconciliation sweep**: Iterates all active records and verifies each backing
   snapshot exists via the `SnapshotVerifier` trait. Missing snapshots are tombstoned.
   In-use starting points (checked via `InUseChecker`) are never modified.

2. **Tombstone purge**: Deletes tombstoned records whose `tombstoned_at` timestamp
   exceeds the retention period.

3. **Orphan removal**: If `--known-repos` is provided, removes starting points
   whose `repo_url` is not in the known set. Skipped if the flag is absent. In-use
   entries are skipped.

4. **Stale removal**: Removes active starting points whose `created_at` timestamp
   exceeds `--max-age` days. In-use entries are skipped.

5. **Corruption detection**: Identifies entries with a negative
   `disk_usage_bytes` or an unknown kind, and deletes them unless in use. A zero
   size is not corruption. Malformed `storage_json` is reported by health
   diagnostics; reconciliation keeps such rows rather than deleting them.

6. **LRU eviction**: If the total cache size exceeds `--eviction-threshold`, evicts
   the least-recently-used entries (by `last_used_at`, or `created_at` for an entry
   never used) until the cache is within budget.
   In-use entries are skipped.

7. **Per-repo quota eviction**: For each repository, if the total size exceeds
   `--per-repo-quota`, evicts the oldest entries until within budget. In-use entries
   are skipped.

Every deletion, in every phase, first takes an atomic claim on the record that holds
only while the record is not in use, so a session that acquires a starting point after
the phase listed it keeps it. A failed provider deletion restores the claim.

Each phase operates independently and reports its actions. The `--dry-run` flag causes
all phases to report planned actions without making changes.
