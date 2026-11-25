# Composable Branch + Agent Workflow

## Overview

Agent Harbor's workflow is decomposed into **three composable steps**:

1. **Branch** — create/enter a filesystem branch (determines snapshot provider)
2. **Agent** — launch a coding agent with recording enabled
3. **Session Viewer** — optionally overlay our TUI for snapshot navigation

Each step is a standalone command. Users compose them freely:

```sh
# Full workflow: branch → agent → session viewer
ah branch enter my-feature
ah claude "Implement the login page"

# Minimal: agent only, no branch, no snapshots
ah claude --no-snapshots "Fix the typo"

# Advanced: branch with specific provider, then agent
ah branch create --from-snapshot snap-42 --name refactor
ah codex "Refactor the auth module" --non-interactive
```

## Commands

### `ah branch` (promoted from `ah agent branch`)

```
ah branch                           # fuzzy-select and enter an existing branch
ah branch create [OPTIONS]          # create a new branch
ah branch enter <BRANCH> [-- CMD]   # enter a branch (run CMD or $SHELL)
ah branch exec <BRANCH> -- CMD      # run CMD in branch context without entering
ah branch list                      # list branches
ah branch delete <BRANCH>           # delete a branch
```

**Key flags for `create`:**

- `--name <NAME>` — human-readable branch name
- `--from-snapshot <ID>` — base snapshot (default: latest)
- `--no-enter` — create without entering
- `--fs-snapshots <PROVIDER>` — force provider (auto-detected by default)

**Branch context:** When inside a branch, the following environment is set:

- `AH_BRANCH_ID` — the branch identifier
- `AH_BRANCH_PATH` — absolute path to the branch root, i.e. where the branch's
  working copy is **visible** to this command
- `AH_SNAPSHOT_PROVIDER` — the provider that created this branch (git, zfs,
  btrfs, agentharborfs). It is **omitted** when the branch has no such provider
  (an in-place branch, or a branch created with snapshots disabled), because the
  value `none` would switch snapshotting off rather than say "unknown"
- CWD is set to the branch path

Three further variables are exported for compatibility and should be read only as
fallbacks: `AH_BRANCH_EXEC_PATH` (where the **provider** created the working
copy — equal to `AH_BRANCH_PATH` unless the branch view is bound over the source
path, in which case a snapshot of the branch must resolve this path),
`AH_BRANCH_PROVIDER` (the raw provider name, including `pending` and `none`), and
`AH_BRANCH_TASK_ID` (the git task branch, when one was created).
`AH_SNAPSHOT_CLEANUP_TOKEN` is **removed**: it names whichever workspace an outer
launcher prepared, not this branch.

### `ah claude`, `ah codex`, `ah goose`, `ah opencode`, etc

These commands launch the agent with AHR session recording enabled by
default. When run inside a branch, they inherit the branch's snapshot
provider. When the agent exits, the launcher stops whatever the agent left
running in its branch view before it removes the workspace it prepared
([Task-Resource-Management.md § Processes a session leaves behind](Task-Resource-Management.md#processes-a-session-leaves-behind)).

```
ah claude "prompt"                      # record session, use session viewer
ah claude "prompt" --no-viewer          # record session, no overlay
ah claude "prompt" --no-record          # no recording at all
ah claude "prompt" --no-snapshots       # record but skip snapshots
ah claude "prompt" --sandbox            # enable sandbox (default)
ah claude "prompt" --no-sandbox         # disable sandbox
```

**Recording behavior:**

- AHR file is created automatically in the standard recordings directory
- Session socket is set up for follower terminals
- Command-trace shim is injected via LD_PRELOAD/DYLD_INSERT_LIBRARIES
- Turn-boundary hooks are installed for Claude Code (recorder notifications);
  the PostToolUse snapshot hook only when continuous snapshots are opted into
  ([FS-Snapshots-Overview.md § Continuous snapshots are opt-in](FS-Snapshots/FS-Snapshots-Overview.md#continuous-snapshots-are-opt-in))
- The session viewer overlay is shown by default (toggle with F2) when there is
  a terminal to draw it on. A detached launch (`--detach`) never has one, and a
  launch with no terminal on stdin and no openable `/dev/tty` (cron, a service)
  has none either; both record headless, as `--no-viewer` would

**Snapshot behavior:**

- Continuous snapshots (one per file-changing tool call) are off unless the
  launch names a provider with `--fs-snapshots <PROVIDER>` or the
  `fs-snapshots` configuration key names one; `auto` and no flag mean off
- When on, if `AH_SNAPSHOT_PROVIDER` is set (inside a branch), that provider is used
- If not in a branch, the named provider is used
- `--no-snapshots` and `--fs-snapshots disable` disable snapshot creation entirely

In a devcontainer, `ah branch` creates the branch in the same container. A
session fork into a new container is specified in
[Devcontainer-Forking.md](Devcontainer-Forking.md).

### `ah branch exec` — Execute in Branch

Runs a command in the context of a branch without entering an interactive
shell. This is the primitive the task executor uses:

```
ah branch exec my-feature -- ah claude "Implement login"
```

This:

1. Resolves `<BRANCH>` against this host's branches — its id first, then the
   `--name` it was created with. A handle that names no enterable working copy
   fails with exit 1, saying which case it is: unknown, ambiguous, deleted,
   reclaimed, being deleted, recorded without a path, a working copy that is not
   there, or a branch isolated by process interposition that cannot be bound.
   `CMD` enters an interpose branch bound to it, and its descendants inherit
   the binding
   ([snapshot.md § Branches isolated by process interposition](CLI/snapshot.md#branches-isolated-by-process-interposition)).
   Run inside a branch, it accepts only that branch and its descendants
   ([snapshot.md § Branches inside branches](CLI/snapshot.md#branches-inside-branches)).
2. Sets `AH_BRANCH_ID`, `AH_BRANCH_PATH`, `AH_SNAPSHOT_PROVIDER` (plus the
   compatibility aliases above)
3. Sets CWD to the branch path. When the branch's working copy is a CoW clone
   elsewhere, Linux builds a path-preserving view first — the clone's dataset
   root is bind-mounted over the source dataset's mount point in a mount
   namespace of the command's own, whose tree is a recursive slave of the
   caller's (the bind never leaks out; the host's later unmounts still reach the
   view) — so the branch path **is** the repository's usual path,
   absolute paths stay valid, and the repository's siblings in the dataset are
   the branch's copies too. Agent launchers given `--branch` enter the same
   view, and a nested launch confirms by inode that it is inside the view
   before it trusts the branch variables. See
   [`ah branch exec` in the CLI spec](CLI/snapshot.md#ah-branch-exec) for the
   cases where that is not possible.
4. Executes the command directly — no shell is involved, so use `-- sh -c '…'`
   for shell syntax
5. Returns the command's exit code, unchanged; a signal death is propagated as a
   signal death, and a command that could not be started yields `127` (not found)
   or `126` (not executable), as `sh` does

`ah branch enter` is the same with the command defaulting to `$SHELL`, and its
exit status is the shell's. What the command leaves running in the branch is not stopped when
it exits — unlike an agent launch, which stops everything it left in its view;
see [Task-Resource-Management.md § Processes a session leaves behind](Task-Resource-Management.md#processes-a-session-leaves-behind). Both are **local**: they enter branches created on
this host, and `--remote-server` is not implemented for them.

## Planning Entry Point: `ah plan`

`ah plan` is a first-class entry point for creating milestone-driven
branches. Run inside (or alongside) a branch to generate a
`*.milestones.org` file that the Manager Agent and Loop Driver can
execute against. Like `ah spec` and `ah research`, `ah plan` has a
`new` / `refine` shape (bare `ah plan` == `ah plan new`; `ah plan refine`
drives an existing plan to its coherence gate). The command defaults to
the iterative discovery → draft → review → fix loop documented in
[Iterative-Planning.md](Iterative-Planning.md); pass
`--iterations=1` to fall back to the legacy single-pass generation
template. The produced milestone file lives in the branch and is the
durable contract every subsequent `ah claude` / `ah codex` invocation
reads.

```sh
# Create a milestone-driven branch from a goal
ah branch create --name new-feature --no-enter
ah branch exec new-feature -- ah plan \
  "Add OAuth login with provider X" \
  --iterations=auto

# The produced .milestones.org becomes the branch's plan-of-record.
# Subsequent agent invocations consume it:
ah branch exec new-feature -- ah claude --resume
```

See [Iterative-Planning.md](Iterative-Planning.md) for the full
CLI/REST surface and
[Iterative Planning Pattern Guide](../ah-lib/guides/Iterative-Planning-Pattern.md)
for design rationale.

## Task Executor Integration

The REST server's task executor currently has awkward bifurcated logic for
workspace provisioning (executor provisions vs agent provisions). The new
flow replaces this with composable commands:

**Current (awkward):**

```
TaskExecutor::start_task()
  → provision_workspace()           # executor provisions (maybe)
  → spawn_agent_process_with_env()  # agent provisions (maybe)
  → working_copy_mode = InPlace | Overlay | ...  # depends on who provisioned
```

**New (composable):**

```
TaskExecutor::start_task()
  → ah branch create --no-enter --name "task-{id}" --from-snapshot {snap}
  → ah branch exec "task-{id}" -- ah {agent} "{prompt}" --non-interactive
```

The executor no longer needs to know about workspace provisioning
internals — `ah branch create` handles it. The executor no longer needs
to know about recording setup — `ah {agent}` handles it.

## Context Discovery (File-Based, Not Env Vars)

Environment variables are **unreliable** for passing context through deeply
nested child processes — hooks, sub-agents, and sandbox processes may not
inherit them. Instead, context is communicated through **files at well-known
paths**, following the same pattern as the sandbox context mechanism.

### AgentHarborFS branches: `/.agentharborfs/context`

When a process is inside an AgentHarborFS branch, the virtual `/.agentharborfs/context`
file is served by AgentHarborFS itself. It contains JSON with the branch metadata:

```json
{
  "provider": "agentharborfs",
  "branch_id": "a1b2c3d4e5f67890",
  "workspace_token": "agentharborfs:branch:a1b2c3d4e5f67890",
  "daemon_socket": "/run/user/1000/agentharborfs.sock"
}
```

This file is visible to ALL processes inside the branch — including deeply
nested hook commands and sub-agents — because it's served by the virtual
filesystem, not inherited through process environment.

### Sandbox processes: `/run/ah/sandbox-context`

Already implemented. The sandbox launcher writes a context file to a tmpfs
that's mounted inside the sandbox's mount namespace:

```json
{
  "provider": "git",
  "workspace_token": "test:inplace:/path/to/repo",
  "daemon_socket": ""
}
```

### Non-AgentHarborFS branches (git, ZFS, Btrfs): `.ah/branch-context`

For branches created with non-AgentHarborFS providers (where we don't control
the filesystem layer), a physical `.ah/branch-context` file is written to
the workspace root. This is less robust than the AgentHarborFS approach (it can
be accidentally deleted) but works for git-based workflows:

```json
{
  "provider": "git",
  "branch_id": "task-42",
  "workspace_token": "git:inplace:/path/to/repo"
}
```

### Discovery Priority

`ah agent fs snapshot` first decides whether to take a snapshot at all
(continuous snapshots are opt-in: its own `--fs-snapshots`, then the launch's
`AH_CONTINUOUS_SNAPSHOTS`, then a provider context or configured provider; see
[FS-Snapshots-Overview.md § Continuous snapshots are opt-in](FS-Snapshots/FS-Snapshots-Overview.md#continuous-snapshots-are-opt-in)),
then discovers its provider through this priority chain:

1. `--fs-snapshots <PROVIDER>` CLI flag (explicit override)
2. `/.agentharborfs/context` virtual file (AgentHarborFS branch)
3. `/run/ah/sandbox-context` file (sandbox)
4. `.ah/branch-context` file in workspace root (non-AgentHarborFS branch)
5. `ah_fs_snapshots::provider_for(&cwd)` auto-detection (fallback)

### Environment Variables (Supplementary Only)

Env vars like `AH_RECORDER_IPC_SOCKET` are still used for recorder ↔ hook
communication within a single process tree. But the **snapshot provider
identity** must be discoverable from the filesystem, not the environment.

| Variable                 | Purpose            | Reliability                                 |
| ------------------------ | ------------------ | ------------------------------------------- |
| `AH_RECORDER_IPC_SOCKET` | Recorder IPC path  | OK — set by direct parent                   |
| `AH_BRANCH_ID`           | Branch identifier  | Supplementary — prefer file-based discovery |
| `AH_SESSION_ID`          | Session identifier | OK — set by direct parent                   |
