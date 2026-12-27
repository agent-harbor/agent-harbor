# Git‑Based Snapshots — Provider Specification

## Purpose

Define a portable snapshot provider that works anywhere Git is available. It captures the current working state as Git commits without mutating the user’s branch, and provisions writable workspaces using `git worktree`.

This provider complements CoW filesystem and AgentHarborFS providers and participates in the same `FsSnapshotProvider` trait.

## Design Goals

- Zero changes to the user’s working tree and index
- Capture staged and unstaged changes; optional inclusion of untracked files
- Fast provisioning via a persistent shadow repository and `git worktree`
- Namespaced refs for snapshots and branches; explicit cleanup
- Compatible with Time‑Travel seek/branch, and path‑preserving mounting via AgentHarborFS when requested

## Terminology

- Base commit: `HEAD` of the user’s current branch at session start
- Snapshot commit: a commit object that records the working state at a moment in time
- Session branch: a writable branch created from a snapshot commit, materialized as a worktree
- Provider ref namespace:
  - Snapshots: `refs/ah/sessions/<sid>/snapshots/<n>`
  - Branches: `refs/ah/branches/<sid>/<name>`

## Shadow Repository (Performance Backbone)

To avoid mutating the user’s repository and to keep each snapshot O(changes), the provider maintains a persistent bare “shadow repo” per project that shares objects with the primary repo.

- Location: `git.shadowRepoDir/<repo-id>.git` (configurable); if unset, default to the main repo’s `.git` directory.
- Creation (idempotent):
  - `git init --bare --shared=group <shadow>`
  - Configure alternates so the shadow reuses the primary object store:
    - Write `<primary>/.git/objects` to `<shadow>/objects/info/alternates`
  - Set knobs: `gc.auto=0`, `receive.denyCurrentBranch=ignore`, `core.logAllRefUpdates=true`.
- Index per session: maintain a persistent index file at `<shadow>/index-<sid>` to seed subsequent snapshots from the last commit quickly.
- Object locality: new/changed blobs may be written into the primary repo (seen via alternates) or directly into the shadow; both are acceptable. The default writes to the primary via `git hash-object -w` for maximal reuse.

Benefits:

- Seeding from the last snapshot avoids re‑enumerating the entire tree.
- Alternates guarantee zero duplication for unchanged content.
- Using a persistent per‑session index has predictable O(changes) behavior.

## Capturing a Snapshot

The provider uses the session’s shadow index file to avoid touching the primary index and branch. Each snapshot produces a single commit representing the working state at capture time.

First snapshot of a session (tracked changes only):

1. Resolve repo root and ensure no in‑progress operations (`rebase`, `merge`, `bisect`) that would cause ambiguous state.
2. Ensure the shadow repo exists and the session index path `<shadow>/index-<sid>` is created.
3. Seed the session index from HEAD: `GIT_INDEX_FILE=<shadow>/index-<sid> git -C <shadow> read-tree -m <primary-HEAD>`.
4. Overlay staged+unstaged tracked changes efficiently:
   - Fast path: enumerate changed tracked files: `git -C <primary> ls-files -m -z`.
   - For each path, compute blob OIDs in the primary: `git -C <primary> hash-object -w -- <path>` (batch with `--stdin-paths`).
   - Update the shadow index entries directly: `git -C <shadow> update-index --index-info` (lines: `MODE OID\tPATH`).
   - Simpler (slower) alternative: `GIT_INDEX_FILE=<shadow>/index-<sid> git -C <primary> add -A`.
5. Write a tree: `GIT_INDEX_FILE=<shadow>/index-<sid> git -C <shadow> write-tree` → `TREE_OID`.
6. Create a commit object parented to `<primary-HEAD>`: `git -C <shadow> commit-tree TREE_OID -p <primary-HEAD> -m "ah: snapshot <sid>/<n> <label?> <ts>"` → `COMMIT_OID`.
7. Atomically set the session ref: `git -C <shadow> update-ref --create-reflog refs/ah/sessions/<sid>/snapshots/<n> COMMIT_OID`.

Including untracked files (opt‑in):

- Enumerate untracked files (excluding ignored): `git -C <primary> ls-files --others --exclude-standard -z`.
- Batch hash and write them into the primary object store: `git -C <primary> hash-object -w --stdin-paths -z`.
- Add to the shadow index with `git -C <shadow> update-index --add --index-info` before the write‑tree step.

Properties:

- No changes to the user’s working directory or primary index; temporary index and objects are garbage‑collectable.
- Snapshot commit parents `HEAD` to preserve history context for diffs.

Subsequent snapshots in the same session (incremental):

1. Seed index from the last session snapshot tree instead of `<primary-HEAD>`:
   - Read last commit: `PREV=$(git -C <shadow> rev-parse --verify refs/ah/sessions/<sid>/snapshots/<n-1>)`
   - `GIT_INDEX_FILE=<shadow>/index-<sid> git -C <shadow> read-tree -m $PREV^{tree}`
2. Overlay only changed tracked files since the last capture (same as steps above, but the set to update is still computed vs the primary working copy). This minimizes re‑hashing unchanged paths.
3. Continue with write‑tree, commit (parent to PREV), and update the snapshot ref `<n>`.

## Writable Workspaces (Session Branches)

1. Create a namespaced branch from a snapshot commit: `git branch --force refs/ah/branches/<sid>/<name> <COMMIT_OID>`.
2. Materialize a worktree: `git worktree add --detach <worktrees_dir>/<sid>/<name> <COMMIT_OID>`.
   - Optionally check out the branch instead of detached HEAD: `git worktree add <dir> refs/ah/branches/<sid>/<name>`.
3. Return `exec_path = <dir>` when `WorkingCopyMode::Worktree`.
4. Cow‑overlay is not supported by the Git provider. If cow‑overlay is requested, the orchestrator SHALL select a provider that supports it (ZFS/Btrfs on Linux, AgentHarborFS on macOS/Windows) or fall back to Worktree with a diagnostic.

In‑Place compatibility:

- When `WorkingCopyMode::InPlace`, the provider does not create a workspace. The agent runs in the original working copy, and snapshots are captured by producing commits using the temporary‑index method. Branching from a snapshot may still create a worktree for the branch (mode may differ from the main session mode).

Notes:

- Multiple concurrent branches/worktrees per session are supported.
- The provider MAY set `core.worktree` in a worktree‑local config for clarity; global repo state is never altered.

## Read‑Only Mount for Seek

For read‑only inspection, the provider uses `git worktree add --detach --locked` to create a read‑only materialization. The provider returns a filesystem path to the materialized tree; the caller manages lifetime.

Cow‑overlay (path‑stable) read‑only views are not supported by the Git provider; select AgentHarborFS when a path‑stable view is required on macOS/Windows.

## Cleanup

When a session ends or `cleanup(token)` is invoked:

- Remove worktrees created by the session: `git worktree remove --force <dir>`.
- Delete namespaced branches and snapshot refs:
  - `git update-ref -d refs/ah/branches/<sid>/<name>`
  - `git update-ref -d refs/ah/sessions/<sid>/snapshots/<n>` (or prune the whole `refs/ah/sessions/<sid>`)
- Optionally run `git gc --prune=now` when all refs are gone (guarded by a heuristic to avoid heavy GC during active work).
  - Shadow repo GC is deferred; a scheduled maintenance task MAY repack shared objects when the project is idle.

### Task session worktrees

A worktree the local task manager prepares for a task session (a `worktree`,
`isolated` or `cow-overlay` launch with the Git provider, through
`ah branch create`: `ah task`, the dashboard, every `prepare_session` launch;
its token is `git:worktree:…` or `git:branch:…`) is owned by that session and
is removed by the task manager **when the session ends** — when the session
reaches a terminal state (`Completed`, `Failed`, `Cancelled`; or `Stopped` /
`Merged` when the recorder itself reported that status before it disconnected)
through the recorder's exit report or the recorder's disconnect — and before
the task manager publishes that state on the session's status watcher, so an
observer of the published terminal state can rely on the worktree being gone
(a terminal `Status` event the agent's own event stream relays earlier is not
that publication: the task manager defers the authoritative one to the
recorder's end). A reused branch worktree
(`git:reuse:…`) outlives the session and is never removed by its end. A failed
removal is logged at error level, never changes the session's terminal state,
and leaves the obligation recorded for the next reconciliation.

The removal is a durable obligation, not a property of the task manager's
memory: the task manager records it (the session id, the cleanup token, the
workspace path, the provider; `session_workspace_cleanups` in the local
database) **before** the prepared session is handed to the launcher — if the
record cannot be written the workspace is rolled back and the launch fails —
and deletes the record only after the removal succeeded. The daemon's startup
reconciliation finishes the removals a restart interrupted: after its
stale-recording reconciliation has waited out the recorder reconnect grace
period, it removes the worktree of every recorded session that has no live
recorder; a session whose recorder reconnected within the grace period is
running, and its worktree is kept. ZFS session workspaces are not recorded
here: they have an owner-liveness worker and the resource-intent ledger
([Task-Resource-Management.md](../Task-Resource-Management.md)).

Only a task manager that outlives the sessions it prepares — the daemon's —
records the obligation durably. A launcher that exits right after the launch
(`ah task`'s in-process task manager, whose recorder socket is private to
that process) keeps the obligation in memory only: it cannot discharge it at a
session end it does not live to see, and a daemon start must never remove a
worktree whose session it cannot see, so no record of it is left to reap. The
removal of such a worktree is pending the product decision recorded in the
issue.

### Launch-owned worktrees

A worktree a launcher prepares for itself — `ah agent start` with
`--working-copy worktree` (or `isolated`/`cow-overlay` resolved to the Git
provider), `ah sandbox` with `--fs-snapshots git` — is owned by that launcher
process, which is the only thing that removes it. It does so on every path
that ends the launch short of `SIGKILL`: after the agent or the sandboxed
command exits, when the launch fails after the preparation, and on a stop
signal (`SIGTERM`, `SIGINT`, `SIGHUP`) it handles — including one that arrives
**before the agent is spawned**, which removes the worktree before the launch
ends by that signal. On Linux the delegated-scope supervisor of a sandboxed
launch waits for the relaunched `ah`'s exit before it kills the scope, so that
this removal can finish
([Task-Resource-Management.md § Processes](../Task-Resource-Management.md)).

An agent launch removes its worktree only if the worktree holds no change; one
that does stays, and the launch names it
([FS-Snapshots-Overview.md § Operational Notes](FS-Snapshots-Overview.md#a-launchs-working-copy-with-changes-stays)).
☐ _Decided 2026-12-27 by the principles council; not implemented yet._

Both launchers arm the same guard as soon as the worktree is prepared: it
removes the worktree when the launch returns before the path that runs the
command removed it, and registers it for the stop path. `ah sandbox` on Linux
holds a stop signal that arrives **while the worktree is prepared** (there is
no sandbox to pass it on to yet): once the worktree is prepared it is removed
and the launch ends by that signal, without running the command. On macOS a
launch that owns a Git worktree does not `exec` the sandboxed command over
itself: it runs the command as its stand-in under the same Seatbelt profile,
waits for it, removes the worktree, and reports a failed command in its own
exit status, as the Linux launch does
([Local-Sandboxing-on-macOS.md § 13](../Sandboxing/Local-Sandboxing-on-macOS.md)).

## Edge Cases and Safeguards

- Reentrancy: A session ID is unique; provider uses it to scope all refs and directories.
- Large repos: Snapshot cost is proportional to the number of changed paths; tree writing is O(changes). The provider MAY parallelize blob hashing across CPU cores.
- Submodules: By default, record the superproject gitlink; deep capture of submodules is out of scope in v1.
- Unmerged entries: Abort snapshot with a clear error when index contains conflicts (or capture the current index as‑is on opt‑in).
- Line ending filters and smudge/clean: The temporary index respects repository attributes, matching the behavior of a real commit.
- Permissions: Executable bit captured per Git semantics; xattrs are not represented.
- LFS: Untracked inclusion may store large binaries as loose objects; default `includeUntracked = false`. Future work: LFS‑aware capture.

## Configuration Keys (Provider‑specific)

- `git.includeUntracked`: boolean (default false) — include untracked files during snapshot capture.
- `git.worktreesDir`: path (optional) — base directory for worktrees; default `.git/worktrees-ah/` under repo `.git` directory, falling back to an OS temp directory when `.git` is bare or not writable.
- `git.shadowRepoDir`: path (optional) — location of the shadow bare repository used for namespaced refs and the per‑session index. By default this is the main repo `.git` directory; when isolation is desired, a separate bare repository may be created under the project’s cache directory (recorded in session metadata).

Keys live under the `[fs]` section; see [Configuration.md](../Configuration.md).

## Mapping to FsSnapshotProvider Trait

- kind: `SnapshotProviderKind::Git`
- detect_capabilities: check `git` binary presence, worktree support, `.git` writability; path‑preserving = false.
- prepare_writable_workspace(repo, Worktree, ..) → create worktree from the selected snapshot commit (first snapshot uses `<primary-HEAD>`; later snapshots use the latest session commit).
- snapshot_now(ws, label) → commit under namespaced ref (tracked only or with untracked per config).
- branch_from_snapshot(snap, Worktree, ..) → worktree at snapshot commit; CowOverlay flow is handled by the orchestrator using AgentHarborFS or namespaces.
- cleanup(token) → remove worktrees and delete refs for the session.

## CLI Diagnostics

- `ah doctor` prints detection results and the selected provider.
- `ah session info` shows `{ provider, workingCopy, execPath }` and latest snapshot ref.

## Security Considerations

- Provider never amends or force‑moves the user’s branches; all refs live under `refs/ah/...`.
- Worktrees are owned by the current user; no privilege escalation required.

## Future Work

- Optional content‑addressed asset cache to speed up first materialization of large generated trees
- Deep submodule capture and restoration
- Integration with LFS lock/status for better user feedback
