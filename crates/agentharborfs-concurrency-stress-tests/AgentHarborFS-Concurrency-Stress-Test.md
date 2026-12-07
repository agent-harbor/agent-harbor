# AgentHarborFS Concurrency Stress Test Specification

## Overview

This document specifies a property-based stress test suite to verify that the AgentHarborFS daemon correctly handles concurrent access from multiple processes and threads, as required by the core AgentHarborFS specification.

## Motivation

The AgentHarborFS specification explicitly requires:

> "The FS will support concurrent access from multiple threads and processes, just as a kernel filesystem would. It must handle parallel operations, synchronization, and locking correctly under heavy load."

Current test infrastructure serializes AgentHarborFS tests to avoid failures, but this masks potential concurrency bugs in the daemon implementation.

## Test Categories

### 1. Intra-Branch Concurrency (Same Branch, Multiple Clients)

Multiple processes operating on the **same branch** must maintain coherence.

#### Properties to Verify

| Property                  | Description                                                                                                                                              |
| ------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Write Visibility**      | A write by process A is visible to process B after A's write completes                                                                                   |
| **Read-Your-Writes**      | A process always sees its own completed writes                                                                                                           |
| **No Lost Updates**       | Concurrent writes to different files don't cause data loss                                                                                               |
| **Atomic Rename**         | Renaming over an existing name replaces it atomically: an `open` of the destination never fails with `ENOENT`, and reads the old or the new file in full |
| **Directory Consistency** | `readdir` returns consistent results (no phantom entries, no missing entries)                                                                            |
| **Lock Correctness**      | POSIX advisory locks are respected across processes                                                                                                      |

#### Test Scenarios

```
Scenario: Concurrent File Creation
  Given: N worker processes on the same branch
  When: Each process creates M unique files, each written under a temporary name
        and renamed to its final name
  Then: All N*M files exist with correct content
  And: No process reads partial content under a final name

Scenario: Concurrent Read-Write
  Given: Process A publishing new versions of file F in a loop, each by writing a
         temporary file and renaming it over F
  Given: Process B opening and reading file F in a loop
  Then: Every read of B returns one complete version, never a mix of two
  And: B eventually sees A's latest version

Scenario: Concurrent In-Place Writes
  Given: Processes A and B writing distinct patterns to overlapping ranges of file F
  Given: Process C reading F in a loop
  Then: Every byte C reads passes the byte rule of § Operation History
  And: After A and B complete, F equals the result of applying their writes in an
       order the history admits

Scenario: Concurrent Directory Operations
  Given: N processes creating/deleting files in same directory
  Then: No ENOENT for existing files
  And: No duplicate entries in readdir
  And: Final state matches sum of successful operations
```

### 2. Inter-Branch Isolation (Different Branches, Multiple Clients)

Changes in one branch must **never** be visible in another branch.

#### Properties to Verify

| Property                  | Description                                               |
| ------------------------- | --------------------------------------------------------- |
| **Branch Isolation**      | A file created in branch A does not exist in branch B     |
| **No Cross-Branch Leaks** | Writing to branch A never affects reads in branch B       |
| **Independent Progress**  | Operations on branch A don't block operations on branch B |
| **Snapshot Isolation**    | Creating a snapshot doesn't affect ongoing operations     |

#### Test Scenarios

```
Scenario: Parallel Branch Modification
  Given: Branch B1 and Branch B2 (both derived from same snapshot)
  When: Process P1 modifies files in B1
  And: Process P2 modifies same-path files in B2 concurrently
  Then: P1's changes are only visible in B1
  And: P2's changes are only visible in B2
  And: Neither process observes the other's changes

Scenario: Branch Creation Under Load
  Given: Active writes on branch B1
  When: Snapshot S is taken from B1
  And: Branch B2 is created from S
  Then: B2 reflects a consistent point-in-time state
  And: B1 operations are not disrupted
```

### 3. Stress and Chaos Testing

Random operations under high concurrency to find edge cases.

#### Test Parameters

| Parameter         | Range     | Description                           |
| ----------------- | --------- | ------------------------------------- |
| `num_workers`     | 2-32      | Number of concurrent worker processes |
| `num_branches`    | 1-8       | Number of active branches             |
| `ops_per_worker`  | 100-10000 | Operations per worker                 |
| `file_size_range` | 0-10MB    | Random file sizes                     |
| `op_delay_range`  | 0-10ms    | Random delays between operations      |

#### Operation Mix

```rust
enum FsOperation {
    CreateFile { path: PathBuf, size: usize },
    WriteFile { path: PathBuf, offset: u64, data: Vec<u8> },
    ReadFile { path: PathBuf, offset: u64, len: usize },
    DeleteFile { path: PathBuf },
    Rename { from: PathBuf, to: PathBuf },
    Mkdir { path: PathBuf },
    Rmdir { path: PathBuf },
    Readdir { path: PathBuf },
    Stat { path: PathBuf },
    Chmod { path: PathBuf, mode: u32 },
    Truncate { path: PathBuf, size: u64 },
    Symlink { target: PathBuf, link: PathBuf },
    Hardlink { target: PathBuf, link: PathBuf },
    Readlink { link: PathBuf },
    // Advisory locks, held on a descriptor the worker keeps open between operations
    Open { path: PathBuf, handle: HandleId },
    Close { handle: HandleId },
    Lock { handle: HandleId, kind: LockKind, start: u64, len: u64, wait: bool },
    Unlock { handle: HandleId, start: u64, len: u64 },
    // Snapshot and branch lifecycle, issued while other workers write
    SnapshotCreate { branch: BranchId, snapshot: SnapshotId },
    BranchCreate { from: SnapshotId, branch: BranchId },
    BranchDelete { branch: BranchId },
}

enum LockKind { Shared, Exclusive, OfdShared, OfdExclusive }
```

A non-waiting `Lock` returns success or `EAGAIN`/`EACCES`; a waiting one returns when the
lock is granted. Each `Open` is a new open file description. The model releases locks as
POSIX defines:

- A `Close` of any handle on a file releases every `fcntl` lock the worker process holds on
  that file, including locks taken through another handle.
- An OFD lock belongs to the open file description it was taken through. Only `Unlock` through
  that handle, or `Close` of that handle, releases it. Closing another handle on the same file
  does not.
- A worker process that exits releases its `fcntl` locks and the OFD locks of its handles.

The generator opens one file twice in a worker, takes a lock through one handle and closes the
other, for both kinds. The chaos phase kills workers that hold locks.

The generator issues a waiting `Lock` only from a worker that holds no lock, and every lock a
worker takes is released later in its own sequence. A waiter therefore never waits on itself or
on another waiter. A waiting `Lock` that has gone the deadlock timeout with no conflicting lock
held and is still not granted is a daemon deadlock.

The lifecycle operations run on a coordinator worker while the other workers write. A
`SnapshotCreate` targets a branch that has writers. A `BranchCreate` starts a branch from a
snapshot taken during the run, and workers then write to it too. A `BranchDelete` targets a
branch the run created that no worker is bound to.

Each property of the tables above is checked by named generators and assertions, and a run
reports a property as covered only when its generator produced at least one operation:

| Property                                       | Generated by                                                         | Asserted by                                                                                                                                                     |
| ---------------------------------------------- | -------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Write Visibility, Read-Your-Writes             | `WriteFile`, `ReadFile`, `Truncate`                                  | History check (§ Operation History)                                                                                                                             |
| No Lost Updates, checksums                     | `CreateFile`, `WriteFile`                                            | Final state equals the model                                                                                                                                    |
| Atomic Rename                                  | `Rename` over an existing name, concurrent `Open`                    | No `ENOENT`; every read returns one complete version                                                                                                            |
| Directory Consistency                          | `Mkdir`, `Rmdir`, `CreateFile`, `DeleteFile`                         | `Readdir` results admitted by the history                                                                                                                       |
| Hard links                                     | `Hardlink`, then `WriteFile` through either name                     | Both names read the same content; `Stat` reports the same inode                                                                                                 |
| Symbolic links                                 | `Symlink`, `Readlink`                                                | `Readlink` returns the target byte for byte                                                                                                                     |
| Lock Correctness                               | `Lock`, `Unlock`, `Close`, worker kill                               | No two conflicting locks granted at once; release on close and exit                                                                                             |
| Branch Isolation, No Cross-Branch Leaks        | `CreateFile`, `WriteFile` on two branches over the same paths        | Each branch's final state equals its own model; no read in one branch returns another branch's write                                                            |
| Independent Progress                           | Workers on separate branches; a blocked `Lock` on branch A           | Branch-B operations complete while the branch-A `Lock` is blocked (below)                                                                                       |
| Snapshot Isolation, Branch Creation Under Load | `SnapshotCreate`, `BranchCreate`, `BranchDelete` while workers write | The new branch reads the model of its source at one point of the history inside the `SnapshotCreate` call; the source's writers see no error and lose no update |

The blocked `Lock` holds a branch-A call open inside the daemon: it waits on a conflicting lock
another branch-A worker holds until the branch-B operations have run. A branch-B operation still
pending when that lock is released fails the property. Every branch's workers finishing does
not show it, because a daemon that runs every branch's calls one at a time finishes too.

## Implementation Architecture

### Test Harness Structure

```
┌─────────────────────────────────────────────────────────────┐
│                    Test Orchestrator                         │
│  - Spawns worker processes                                   │
│  - Distributes operation sequences                           │
│  - Collects results and verifies properties                  │
└─────────────────────────────────────────────────────────────┘
        │              │              │              │
        ▼              ▼              ▼              ▼
   ┌─────────┐   ┌─────────┐   ┌─────────┐   ┌─────────┐
   │Worker 1 │   │Worker 2 │   │Worker 3 │   │Worker N │
   │Branch A │   │Branch A │   │Branch B │   │Branch B │
   └────┬────┘   └────┬────┘   └────┬────┘   └────┬────┘
        │              │              │              │
        └──────────────┴──────────────┴──────────────┘
                              │
                              ▼
                    ┌─────────────────┐
                    │  AgentHarborFS Daemon │
                    │   (FsCore)      │
                    └─────────────────┘
```

### Property-Based Test Framework

Use `proptest` crate for generating random operation sequences:

```rust
use proptest::prelude::*;

proptest! {
    #[test]
    fn concurrent_file_operations_preserve_consistency(
        ops in prop::collection::vec(arb_fs_operation(), 1..1000),
        num_workers in 2..16usize,
        num_branches in 1..4usize,
    ) {
        // Setup daemon and branches
        let daemon = setup_test_daemon();
        let branches = create_branches(&daemon, num_branches);

        // Distribute operations across workers
        let worker_ops = distribute_ops(ops, num_workers, &branches);

        // Execute concurrently
        let results = execute_concurrent(worker_ops);

        // Verify properties
        verify_no_data_corruption(&daemon, &branches)?;
        verify_branch_isolation(&daemon, &branches)?;
        verify_operation_results(&results)?;
    }
}
```

### Verification Strategies

#### 1. Checksum Verification

Each file write records expected checksum. Final verification reads all files and validates checksums.

#### 2. Operation History

Each worker records, for every operation, its invocation and completion instants on one
clock shared by all workers (`CLOCK_MONOTONIC`), its arguments, its return value or
`errno`, and the bytes it read. The checker accepts a history when some order of its
operations that respects real time (an operation that completed before another was
invoked comes first) gives every operation the result it returned under that operation's
sequential contract. Operations whose intervals overlap may take effect in either order.

A worker writes each invocation to a log the orchestrator owns before it makes the call,
so a worker that is killed leaves its last invocation behind. An operation with no
recorded completion is pending: the checker admits orders where it takes effect at some
point after its invocation and orders where it never does, and it has no result to
explain. Later observations decide between them.

The atomic units are single calls: `rename`, `link`, `symlink`, `unlink`, `mkdir`,
`rmdir`, `truncate`, `chmod`, and `open` with `O_CREAT | O_EXCL`. A `write` is not
assumed atomic with respect to a concurrent `read` of the same range. A `read` whose
interval overlaps a `write` to a byte it reads takes no place in the order; each of its
bytes is checked alone. The byte must come from a write `w` that began before the read
completed (the initial content counts as a write completed before the run), and no other
write to that byte may have begun after `w` completed and completed before the read
began. Every other operation is placed in the order. Whole-file atomicity is checked
only for files published by rename. Two probes are two observations: the checker never
combines separate calls (a `stat` of the source and a `stat` of the destination) into one
assertion about a single instant.

#### 3. Model Checking

Maintain expected state model. Compare actual daemon state against model after each batch.

```rust
struct ExpectedState {
    branches: HashMap<BranchId, BranchState>,
}

struct BranchState {
    // Directory entries name file objects; hard links are two entries naming one object
    entries: HashMap<PathBuf, Entry>,
    objects: HashMap<ObjectId, FileState>,
    locks: Vec<LockState>,
}

enum Entry {
    File(ObjectId),
    Directory,
    Symlink { target: Vec<u8> },
}

struct FileState {
    content: Vec<u8>, // or the ranges needed to reconstruct it, for large files
    mode: u32,
    nlink: u32,
}

struct LockState {
    object: ObjectId,
    owner: LockOwner, // the process for fcntl locks, the open file description for OFD locks
    kind: LockKind,
    start: u64,
    len: u64,
}
```

After each batch, once every worker is idle, the checker reads the daemon's state, and that
state is one more observation the history must explain. The checker accepts the batch when
some admissible order gives every operation its returned result and, applied to the model,
yields the state read. Two overlapping successful `chmod`s of one file admit either mode.

## Specific Bug Patterns to Detect

### Race Conditions

- **TOCTOU**: Check-then-act races (e.g., check exists, then create)
- **Lost Updates**: Concurrent writes to same file
- **Double-Free**: Concurrent deletes of same file

### Deadlocks

- **Lock Ordering**: Cross-branch lock acquisition order
- **Self-Deadlock**: Single operation acquiring same lock twice

### Data Corruption

- **Partial Writes**: Incomplete data visible to readers
- **Phantom Reads**: Deleted data still accessible
- **Dirty Reads**: Uncommitted changes visible

### Resource Leaks

- **FD Leaks**: File descriptors not properly closed
- **Memory Leaks**: Buffers not freed on error paths
- **Branch Leaks**: Branches not cleaned up after test

## Success Criteria

| Metric                        | Target                      |
| ----------------------------- | --------------------------- |
| No data corruption            | 100% of runs                |
| No deadlocks (within timeout) | 100% of runs                |
| Branch isolation maintained   | 100% of runs                |
| No lost updates (same branch) | 100% of runs                |
| Throughput scaling            | Near-linear up to 8 workers |

## Integration with CI

### Test Modes

1. **Quick Smoke Test** (CI default): 4 workers, 100 ops each, 1 branch
2. **Standard Test**: 8 workers, 1000 ops each, 2 branches
3. **Extended Stress Test** (nightly): 32 workers, 10000 ops each, 4 branches
4. **Chaos Test** (release): Random parameters, 1 hour duration

### Resource Requirements

| Mode     | CPU Cores | Memory | Duration |
| -------- | --------- | ------ | -------- |
| Quick    | 4         | 1GB    | <30s     |
| Standard | 8         | 2GB    | <5min    |
| Extended | 16+       | 8GB    | <30min   |
| Chaos    | 16+       | 16GB   | 1hr      |

## Implementation Phases

### Phase 1: Basic Concurrent Operations

- Single branch, multiple workers
- Basic CRUD operations only
- Checksum verification

### Phase 2: Multi-Branch Testing

- Multiple branches with isolation verification
- Branch creation/deletion under load
- Snapshot operations

### Phase 3: Property-Based Generation

- Full `proptest` integration
- Shrinking for minimal failing cases
- Deterministic replay

### Phase 4: Chaos Engineering

- Random process kills and restarts
- Network partition simulation (for distributed scenarios)
- Resource exhaustion scenarios

## Related Specifications

- [AgentHarborFS-Core.md](AgentHarborFS-Core.md) - Core API and locking semantics
- [AgentHarborFS-Snapshots-and-Branching.md](AgentHarborFS-Snapshots-and-Branching.md) - Branching model
- [AgentHarborFS-Per-process-FS-mounts.md](AgentHarborFS-Per-process-FS-mounts.md) - Process isolation
