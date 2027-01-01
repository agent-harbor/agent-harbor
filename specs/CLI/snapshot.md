# AH CLI: Snapshots, Branches, and Feedback

<!-- cspell:words usedbydataset -->

[← Back to CLI Overview](README.md)

---

## 4) Snapshots, Branches, Feedback, and Manager Channels

### ah snapshot

```text
ah snapshot list [--workspace-path <PATH> | --session <SESSION_ID> | --branch <BRANCH_ID>] [--remote-server <URL>]
ah snapshot create [--workspace-path <PATH> | --session <SESSION_ID> | --branch <BRANCH_ID>] [--name <TEXT>]
                   [--fs-snapshots <auto|git|zfs|btrfs|agentharborfs|…>] [--remote-server <URL>]
ah snapshot show <SNAPSHOT_ID> [--remote-server <URL>]
ah snapshot delete <SNAPSHOT_ID> [--remote-server <URL>]
ah snapshot diff <SNAPSHOT_ID> <AGAINST_SNAPSHOT_ID> [--remote-server <URL>]
```

`ah snapshot` routes as `ah branch` does: with `--remote-server` each
subcommand is that server's (`/api/v1/snapshots`), unchanged. Without one,
`create`, `list`, `show` and `delete` work on this host:

- **`create`** captures through the shared provider selection
  ([FS Snapshot Provider Selection](../CLI-FS-Snapshot-Provider-Selection.md)),
  honouring `--fs-snapshots` and then the `fs-snapshots` key. `--branch`
  names a local branch (id or live `--name`); its snapshot is taken of the
  branch's working copy at its provider path, with the branch's own provider.
  `--workspace-path` (default: the current directory) names a directory; run
  inside a branch, a path in that branch's working copy is a snapshot of the
  branch. The snapshot is recorded in the local starting-point store, with the
  branch it was taken of, which is where `ah branch create --from-snapshot
<id>` resolves it; a branch made from it has that branch as its parent.
  `--session` names a server's session and needs `--remote-server`.
- **`list`** lists the snapshots `create` recorded here (`--branch` and
  `--workspace-path` filter them), **`show`** one of them, and **`delete`**
  releases its snapshot through its provider and then its record; a failed
  release keeps the record, so the delete can be retried.

### ah branch

`ah branch` is the **provider-agnostic** entry point for creating, inspecting,
and reclaiming isolated branches/workspaces. `create` provisions an isolated
working copy (using **any** snapshot provider — ZFS, Btrfs, Git worktrees,
AgentHarborFS, …) and reports where the agent should run plus how to reclaim it
later; `list`/`show`/`diff`/`file`/`delete` inspect and manage existing
branches. It works locally (against the local state DB and the selected
snapshot provider) and, when `--remote-server` is given, against a server's
`/api/v1/branches` endpoints. Every subcommand accepts `--json` for
machine-readable output.

**`ah branch` is not `ah session branch`.** A `branch` here is a **filesystem**
branch — a writable working copy over a snapshot. `ah session branch` forks a
**session**'s timeline, and `ah session branches` lists the forks taken from a
session. Three neighbouring commands, one word, three objects; see
[session.md § Three commands are named `branch`](session.md#three-commands-are-named-branch-for-three-different-objects).
None of them answers "what did this session spawn?" — that is
[`ah session children`](session.md#ah-session-children--ah-session-tree).

> **Supersedes `ah agent workspace prepare`.** `ah branch create` subsumes every
> use case of the former `ah agent workspace prepare` (provider selection,
> working-copy mode, `--cwd`, `--task-id`, `--json`, and the `exec_path` +
> `cleanup_token` output contract). `ah agent workspace prepare` has been
> **removed** — see [its migration note](server.md#ah-agent-workspace-prepare).

```text
ah branch create [--from-snapshot <SNAPSHOT_ID>] [--name <NAME>]
                 [--fs-snapshots <auto|git|zfs|btrfs|agentharborfs|agentharborfs-fuse|agentharborfs-fskit|agentharborfs-winfsp|agentharborfs-interpose|disable>]
                 [--working-copy <auto|cow-overlay|worktree|in-place>]
                 [--cwd <PATH>] [--task-id <ID>] [--exec <CMD>...]
                 [--session <SESSION_ID>] [--remote-server <URL>] [--json]
ah branch exec   <BRANCH> -- <CMD>...
ah branch enter  <BRANCH> [-- <CMD>...]
ah branch export <BRANCH> <FOLDER> [--changes]
ah branch        # no subcommand: pick a local branch interactively and enter it
ah branch list   [--workspace-path <PATH>] [--session <SESSION_ID>] [--remote-server <URL>] [--json]
ah branch show   <BRANCH> [--remote-server <URL>] [--json]
ah branch delete <BRANCH> [--remote-server <URL>] [--json]
ah branch diff   <BRANCH_ID> [--remote-server <URL>] [--json]
ah branch file   <BRANCH_ID> <PATH> [--remote-server <URL>] [--json]
```

**`ah branch create`** provisions an isolated branch/workspace and, by default,
prints where it is and how to reclaim it (it does **not** spawn a shell — it is
the script-first primitive; use `--exec`, or `ah agent branch`, to run
something inside it):

- **Provider & working-copy selection** — `--fs-snapshots` picks the snapshot
  provider via the standard
  [FS Snapshot Provider Selection](../CLI-FS-Snapshot-Provider-Selection.md)
  algorithm; `--working-copy` picks the isolation mode (`cow-overlay`,
  `worktree`, `in-place`, or `auto`). Both default to `auto` and fall back to
  the `fs-snapshots` / `working-copy` config keys.
- **Source** — `--cwd` selects the repository/directory to branch from
  (default: current directory); `--from-snapshot` branches from a specific
  snapshot instead of the live working copy.
- **Parent** — a branch made inside another branch is its **child**. Run
  inside branch `B` (its branch context exported and confirmed, see
  "Stacking" below), `create` without `--from-snapshot` branches `B`'s current
  state at `--cwd`, which must lie inside `B`'s working copy, and the new
  branch's parent is `B`. With `--from-snapshot`, the parent is the branch the
  snapshot was taken of, or none when it was taken of a plain directory. The
  parent is recorded with the branch's cleanup obligation. A provider whose
  obligation is a resource-ledger row (ZFS, AgentHarborFS) commits the
  parent with that row, before allocation. A provider whose branch is
  reclaimed through its recorded cleanup token (Git, Btrfs) has no ledger
  row, and is given none for the parent, because a ledger row would route
  its reclaim through the ledger instead of the token; its parent is
  recorded with the branch's working-copy record, which is that obligation.
  Branches form a tree of genesis: the parent is recorded once and never
  changes. A branch's lifetime does not depend on its parent's: deleting a
  parent leaves its children, which keep their recorded parent.
- **Task branch** — `--task-id <ID>` creates/checks-out a git branch named
  `<ID>` inside the prepared workspace (per-task isolation + PR tracking),
  exactly as the former `ah agent workspace prepare --task-id` did.
- **Name** — `--name <NAME>` gives the branch a handle `ah branch exec`,
  `ah branch enter`, `ah branch show` and `ah branch delete` accept in place of
  its id. The name is recorded on this host together with the branch's working
  copy, must be a single word of at most 128 characters, must not have the shape
  of a branch id, and must be unique among live branches — a clash is refused
  naming the branch that holds it, **before** anything is allocated. Deleting a
  branch frees its name.
- **Run inside** — `--exec <CMD>...` runs a command inside the freshly created
  branch instead of just reporting the path, through the same launcher
  `ah branch exec` uses: the same branch context, the same path-preserving view
  for a `cow-overlay` branch, and the command's own exit status.
- **Lifecycle hooks** — the repo's `[branch] pre-create` command runs on the
  host (in the source workspace) **before** allocation, and `[branch]
post-create` runs **inside** the new branch **after** allocation to bootstrap
  it, through the launcher `ah branch exec` uses (bound to the branch when the
  branch is served by process interposition). Because these can come from untrusted repo scope they are trust-tiered
  and consent-gated — see
  [Configuration → `[branch]`](../Configuration.md#branch-section).
- **Resource obligation** — a durable cleanup obligation is recorded in the
  resource-intent ledger **before** the resource is allocated (R1), so an
  interrupted create never leaks; `ah branch delete` discharges it only after
  the resource is confirmed gone (R2). See
  [Task-Resource-Management.md](../Task-Resource-Management.md).

**Output.** With `--json`, `create` emits the machine-readable contract task
managers consume — identical to the former `ah agent workspace prepare --json`
plus `branch_id`:

```json
{
  "branch_id": "br_9f3a…",
  "exec_path": "/path/to/workspace",
  "working_copy": "cow_overlay",
  "provider": "zfs",
  "cleanup_token": "zfs:ah_12345_67890",
  "task_branch": "my-task-123"
}
```

- `exec_path` — the directory the provider created the working copy at, and the
  directory agent processes (agent, lazygit, editors) `cwd` into. For a
  `cow-overlay` branch this is the CoW clone's own path; `ah branch exec` and
  `ah branch enter` additionally bind it over the original repository path so a
  command sees the branch there (see [`ah branch exec`](#ah-branch-exec)).
- `cleanup_token` — provider-prefixed teardown handle. It is a convenience
  mirror of the durable ledger obligation, **not** the sole record: a crashed
  caller's branch is still reclaimed by the reaper even if the token is lost.
- `interpose` — present only for an AgentHarborFS interpose branch:
  `{ "endpoint": "<daemon socket>", "branch_id": "<daemon branch id>" }`, the
  binding `ah branch exec` binds to ([Branches served by process
  interposition](#branches-isolated-by-process-interposition)). The branch's
  working-copy record keeps the same binding, so `exec`, `enter`, `delete`
  and `ah snapshot create --branch` reach the branch through that endpoint;
  interposition is never inferred from `exec_path`. For such a branch
  `exec_path` is where the daemon keeps the branch's upper layer (or the
  source path, when the daemon reports no separate one).

**Working copies of launches.** `ah agent start`, a task and a REST session make
their working copy with this command and tell it so. The program they start is
not bound to an interpose branch, so for a launch the command refuses the
`agentharborfs-interpose` provider, whether `--fs-snapshots`, `AH_FS_SNAPSHOTS`
or the `fs-snapshots` configuration key names it, and a `--from-snapshot` taken
of an interpose branch. It refuses before a hook runs or anything is made, and
says where the choice comes from. On macOS a launch's `agentharborfs` is FSKit;
without FSKit it is refused, and `auto` takes a Git worktree and says so. A
launch whose folder lies in the AgentHarborFS daemon's branch view is refused by
the launcher. A session of the ACP access point follows the same rules, with the notice
in the access point's log. An executor does not resume a session in the daemon's
branch view. See
[AgentHarborFS.md § Interpose Mode: Critical Requirements](../AgentHarborFS/AgentHarborFS.md#interpose-mode-critical-requirements),
item 4.

**Stacking with `ah sandbox` and `ah <agent>`.** `ah branch` composes with
process isolation and agent launchers just as `ah agent branch` does — a branch
(filesystem isolation) + a sandbox (process isolation) + the agent:

- _Interactively / stacked_: `ah branch enter <BRANCH>`,
  `ah branch exec <BRANCH> -- …` and `ah branch create --exec bash` all export
  `AH_BRANCH_ID` and `AH_BRANCH_PATH`; a nested `ah sandbox -- …` or
  `ah <agent>` auto-detects them, runs inside the same branch, and does **not**
  prepare a second nested workspace — no explicit `--branch` needed.
  The variables are a claim, not proof: every descendant inherits them,
  including a process that runs outside the branch's view, where
  `AH_BRANCH_PATH` names the source tree. A nested launch therefore compares
  the directory at `AH_BRANCH_PATH` with the one at `AH_BRANCH_EXEC_PATH`
  (device and inode). When they are the same, it runs in place. When they differ, it
  builds the branch's view itself (the same bind `ah branch exec` makes) and
  runs there. When it cannot compare them, it refuses. A branch used at its
  own path (a worktree, an in-place branch) has only one path, so its name
  proves nothing: it is confirmed against `AH_BRANCH_EXEC_INODE`, the device
  and inode its launcher recorded, and a claim without that fingerprint — an
  `AH_BRANCH_PATH` set by hand, by a hook or by an older launcher — or with a
  different directory at the path, is refused. It never runs on the source
  tree with snapshots disabled.
- _Agent launchers_: `ah <agent> --branch <BRANCH>` is the same composition as
  `ah branch exec <BRANCH> -- ah <agent>`. For a `cow-overlay` clone the
  launcher re-runs itself inside the branch's path-preserving view, so the
  agent — sandboxed or not, ACP or not — works at the repository's own path.
  A launch that provisions its own `cow-overlay` workspace on ZFS or Btrfs does
  the same with that workspace, and removes it when the re-run ends. The
  launcher is the process its callers know, so it stands in for the re-run:
  `SIGHUP`, `SIGINT` and `SIGTERM` sent to it are passed on to the re-run
  (a terminal's Ctrl-C, which already reaches the whole foreground process
  group, is not sent twice), it waits for the re-run, removes the workspace
  and exits with the re-run's status. If the launcher is killed outright, the
  re-run — and the agent it `exec`s — dies with it, and a workspace it
  provisioned is reclaimed by the resource reaper from the intent the launch
  recorded before allocating it. Before it builds the view, the launcher
  creates the launched agent's configuration and credential directories on the
  host if they are missing, so that a first login inside the branch writes
  where the host reads (see "Agent Harbor's own state" below).
- _Programmatically_: a task manager reads `exec_path` from `--json`, sets it as
  the working directory, and launches `ah <agent>` / `ah sandbox` there.

This stacking (and the branch's isolation + cleanup obligations) is exercised by
the Task-Resource-Management **M14** branch isolation + cleanup integration
tests.

`list`/`show`/`diff`/`file`/`delete` inspect and manage existing branches;
`file` previews bytes from the branch head snapshot and includes a `text` field
in JSON output when the content is valid UTF-8.

**`list` / `show` / `delete` route local-vs-remote exactly as `create` does.**
With a REST target (`--remote-server`, `--api-base-url`, `AH_REMOTE_SERVER`,
`AH_REST_BASE_URL`, or a configured `remote-server`) they address that server's
`/api/v1/branches` endpoints. With no REST target named at all they address the
**local resource-intent ledger**, which is where `ah branch create`'s local
provisioning records its obligations:

- **`list`** prints each branch the ledger owns with its age, idle time and
  abandonment flag — the listing
  [Task-Resource-Management.md](../Task-Resource-Management.md) §6 requires of
  `ah branch list` — plus one line per resource the branch still owns (provider,
  obligation state, substrate identity). That is the same vocabulary
  `ah branch resources` prints, from the same rows and through the same code, so
  the two surfaces cannot disagree about which branches a host owns. `--json`
  emits `{ "branches": [{ "branch_id", "age_secs", "idle_secs", "abandoned",
"resources": [...] }], "count" }`. `--workspace-path` and `--session` filter a
  _server's_ branch index and are refused locally rather than silently ignored.
  `list` also prints, for each branch this host recorded a working copy for, the
  `--name` it was created with, that working copy's path, its provider and its
  working-copy mode — the facts that make the printed branch enterable. Branches
  whose provider records no ledger obligation at all (git worktrees, Btrfs
  subvolumes, in-place branches) are listed from that same record; they were
  previously invisible, which is how a user could create a branch and then not be
  able to name it. `--json` carries the same facts as `name`, `exec_path`,
  `provider` and `working_copy`, `null` when nothing was recorded.
  `list` shows the branches as a tree: each child is indented under its parent,
  depth first. Run inside a branch, it shows that branch's subtree. `--json`
  stays a flat list, parents before children, and each entry gains
  `parent_branch_id` (`null` for a root). `show` adds `parent_branch_id` and
  `children`.
  Both also report the [space the branch holds](#held-space).
- **`show`** resolves a branch id **or a live `--name`** against the same ledger
  and record, and reports the same facts for that one branch. A handle neither
  holds is an error naming `ah branch list`, not an empty success.
- **`delete`** takes a branch id or a live `--name` and discharges the branch's
  cleanup obligation through the **same** reclaim `ah branch rm` runs (the
  durable ZFS closure, then every other local provider, children before
  parents). It deletes that branch only. It reclaims nothing while a session
  whose workspace is the branch or one of its descendants is not terminal, on
  every provider: it fails naming each such session and `ah session stop`,
  whether or not the substrate would itself refuse (ZFS `dataset is busy`, the
  interpose daemon's `EBUSY`). Its child branches stay, keep their
  recorded parent, and `list` shows each as the root of its own subtree,
  marked `parent <id> (deleted)` (`"parent_deleted": true` in `--json`).
  Whatever a child still needs of the deleted branch is kept for the child:
  on ZFS the snapshots daemon, in one request authorized like the exact
  delete of the branch's clone, deletes the branch's snapshots that nothing
  depends on (its retained snapshots through their own obligations), then
  promotes (`zfs promote`) the clone that depends on the branch's newest
  depended-on snapshot and charges to the promoted branch what that clone
  now holds of the deleted branch (see
  [Task-Resource-Management.md § the leak GC](../Task-Resource-Management.md));
  on AgentHarborFS a snapshot a child was made from survives as an orphan
  snapshot until its last dependent is deleted, and a snapshot of the
  deleted branch that no child was made from stays as an explicit snapshot
  until it is deleted. Run inside a branch, `delete`
  accepts only that branch's descendants; the branch itself and anything
  above or beside it are refused. A branch with no ledger obligation is reclaimed through its recorded
  cleanup token instead, so a git worktree or Btrfs subvolume created by
  `ah branch create` can be removed by `ah branch delete`. Either way the
  recorded working copy is retired only **after** the reclaim is confirmed, which
  is what makes the branch's `--name` reusable and makes a stale handle report
  "was deleted" rather than point at a directory that is gone. It takes no
  confirmation prompt, because the id is already explicit. An unknown id fails naming `ah branch list`; a
  reclaim that fails — including a ZFS clone that still holds its own snapshots
  (`filesystem has children`) — fails with the branch and the blocking resource
  named, never as a silent non-zero exit.
- **`rm`** is `delete` behind a confirmation: the same handle resolution (id or
  live `--name`) and the same reclaim, ledger closure or cleanup token. It asks
  `[y/N]` unless `--yes` (or `--json`) is given. A removal that is not confirmed
  — including a prompt answered by a closed stdin — removes nothing and **exits
  non-zero** naming `--yes`; reporting it as success would be indistinguishable
  from a removal to any caller not reading the prompt.

#### Held space

☐ _Planned in [Task-Resource-Management M23](../../milestones/Task-Resource-Management.milestones.org); not implemented yet._

`list` and `show` report how much disk space deleting a ZFS branch would free
at least. For each dataset the branch was made from (its workspace, and each
build cache of it, see
[What a ZFS Branch Keeps on Disk](../FS-Snapshots/FS-Snapshots-Overview.md#what-a-zfs-branch-keeps-on-disk))
there are two figures, from ZFS's own accounting
([zfsprops(7)](https://openzfs.github.io/openzfs-docs/man/master/7/zfsprops.7.html)):

- **the branch's own data**: `usedbydataset` of the clone, and `used` of each
  snapshot taken in it that nothing depends on;
- **old versions**: `used` of the origin snapshot, that is, files the source has
  changed or deleted since. ZFS leaves out blocks that another snapshot shares.

Both are lower bounds, and the text says "at least". An origin snapshot that
outlives the branch, because a child or another branch needs it, is shown but
not counted. A dataset that holds both the workspace and a cache is listed
once.

`list` prints one line for each branch, and `show` adds one for each dataset:

```text
holds at least 14.2 GiB: 1.1 GiB of its own, 13.1 GiB of old versions
holds: unknown (old versions of tank/home/ws: permission denied); 1.1 GiB of its own
holds: not measured (btrfs)
```

A figure that cannot be read is shown as unknown with the reason, never as
zero, and then no total is printed. Zero means that ZFS reported zero. A branch
of another provider is "not measured". ZFS updates the figures within a few
seconds of a write, so they can lag behind.

`--json` adds `held_space` to each branch. It is `null` for a provider that is
not measured:

```json
{
  "held_space": {
    "at_least_bytes": 15247300198,
    "datasets": [
      {
        "source": "tank/home/ws",
        "role": "workspace",
        "clone": "tank/home/ws-ah_branch_br_9f3a",
        "clone_bytes": 1181116006,
        "origin_snapshot": "tank/home/ws@ah_snapshot_br_9f3a",
        "origin_bytes": 14066184192,
        "origin_outlives_branch": false,
        "error": null
      }
    ]
  }
}
```

`role` is `workspace` or `cache`, and `workspace` when a dataset is both. A figure that could not be read is `null`,
`error` gives the reason, and `at_least_bytes` is then `null` too. The figures
of all branches are read with one `zfs get`. It exits non-zero when one object
is missing, and the rows it still prints are used: only the missing figures are
unknown. The branches are always listed, and the exit status stays that of the
listing.

#### ah branch exec

```text
ah branch exec <BRANCH> -- <CMD>...
```

Runs `CMD` in a branch's working copy with the
[branch context](../Composable-Branch-Agent-Workflow.md#commands) exported, and
exits with `CMD`'s status. This is the primitive the task executor and the
milestone-driven planning flow are built on
(`ah branch exec my-feature -- ah claude "Implement login"`).

- **`<BRANCH>`** is the branch id (`branch-…`) or the `--name` the branch was
  created with. Ids resolve first, which is why a `--name` may not have the shape
  of an id.
- **`--` is mandatory** and everything after it belongs to `CMD`: in
  `ah branch exec b -- ls --json`, `--json` is `ls`'s. `CMD` is executed
  directly, with **no shell** — write `-- sh -c '…'` when you want shell syntax.
- **Local only.** A working copy is a directory on this host, and no REST
  endpoint runs a process in a branch, so an ambient REST target
  (`AH_REMOTE_SERVER`, a configured `remote-server`, …) is ignored rather than
  redirecting the launch. `NOT IMPLEMENTED: --remote-server` — passing it is a
  usage error (exit 2).
- **No `--json`.** The command owns stdout.

**Working directory and path preservation.** `CMD` runs with its working
directory at the branch's working copy. When the working copy is a CoW clone at a
different path (`--working-copy cow-overlay` on ZFS/Btrfs, or an AgentHarborFS
branch made through the kernel transport), `ah` builds a
path-preserving view on Linux: the clone is bind-mounted over the original
repository path inside a private mount namespace, so `CMD` sees the branch **at
the path the repository normally occupies**, with copy-on-write isolation — the
behaviour
[FS-Snapshots-Overview.md](../FS-Snapshots/FS-Snapshots-Overview.md) requires
("mount/bind so the agent sees the workspace at the original repo path with CoW
isolation"). Absolute paths, build caches and compiler artifacts therefore stay
valid. The bind lives only in that command's mount namespace: other processes,
editors and the host keep seeing the unchanged repository. The namespace's tree
is a recursive _slave_ of the caller's (`MS_REC|MS_SLAVE` on `/`), not a
private copy of it: the view's own binds never propagate out, while mounts and
unmounts the host makes after the view started still reach it. A private copy
would freeze the caller's mount table at the moment the command started and keep
every host mount it held busy for as long as the command runs, which for an
agent session can be days. A host unmount of the source dataset the bind covers
does not take the bind with it: the kernel keeps the bind in place in the view,
so the running command keeps its branch. (`ah sandbox` keeps a recursively
private tree; that is the sandbox's own scope decision.)

**What is bound is the dataset, not only the repository.** A ZFS clone copies
the whole dataset, so the clone's root is bound over the source dataset's mount
point, and `CMD` starts at the repository path inside it. Everything else in
the dataset is the branch's copy at its usual path: sibling repositories, a
`.repo` directory that a `.git` link points into, and `~/.cache` with its warm
build outputs. Shapes that are not a dataset clone keep the narrow bind of the
working copy over the repository: a Btrfs snapshot subvolume, a dataset
mounted at `/`, and a working copy that is itself a bind of a subtree.
Two kinds of path keep their host content across the bind:

- **Mounts below the dataset root.** A loop-mounted filesystem under
  `~/.cache`, a ZFS _child_ dataset (a clone never includes its children) and a
  sandbox's tmpfs masks are carried over the bind. A build-cache dataset is the
  exception: the branch has its own clone of it or an empty directory, never the live one
  ([The datasets of a workspace](../FS-Snapshots/FS-Snapshots-Overview.md#the-datasets-of-a-workspace);
  ☐ _planned, not implemented yet_). A mount _inside the
  repository_ is refused with its name, because the branch does not contain it
  and carrying it would send writes there to the host.
- **Agent Harbor's own state, and agent credentials.** Several paths stay live:
  the managed state root (`$AH_HOME` or `~/.agent-harbor`, which holds the agent
  homes whose transcripts the recorder reads) and **every** other Agent Harbor
  state directory — each `agent-harbor` directory under the configuration,
  data, state, cache and runtime bases (`~/.config`, `~/.local/share` with the
  daemon database, logs, recordings, session reports and detached-run logs,
  `~/.local/state` with the CLI database, `~/.cache`) and every explicit
  override (`AH_CACHE_HOME`, `AH_RECORDINGS_DIR`, `AH_DETACHED_RUNS_DIR`, the
  directory of `AH_DAEMON_DB_PATH`), from one list every view uses
  (`ah_core::ah_state_roots`) — then every agent's configuration directory
  under the real home, the directories holding agent credential files, and the
  running `ah` executable. These must be written where the host reads them. An OAuth refresh written
  into a clone would rotate the host's token away. Credential _files_ directly
  in the home (`~/.claude.json`) are the branch's copy: a file bind cannot be
  replaced by an atomic rename. A launcher in the view reads this state too —
  a launch re-run inside the view resolves its `--branch` again — and the
  clone's copy of it is the past: the branch it is in may not exist there.
  Only directories that exist can be carried; every view creates the Agent
  Harbor state directories on the host first, and an agent launcher its own
  agent's directories. A carried path that the branch's copy lacks gets an
  empty mount point created in the copy.
- **A sandbox's writable paths.** `--mount-rw`/`rw-paths` persist to the host
  ([Local-Sandboxing-on-Linux.md](../Sandboxing/Local-Sandboxing-on-Linux.md)
  §5.4.1), and an `ah sandbox` that binds a snapshot or a branch keeps that
  promise: a writable path beside the repository is carried. One that contains
  the repository (`--mount-rw ~`) cannot be carried without carrying the
  repository back, so the bind stays narrow: the repository is the branch's,
  the rest of that path the host's. One inside the repository is part of the
  working copy and belongs to the branch.

The view is **filesystem** isolation only — not a sandbox. `CMD` keeps the
caller's devices, network and credentials, because process isolation is the
separate, composable `ah sandbox` layer (see "Stacking" above). The user
namespace it runs in maps only the caller's own user and group, which has
consequences: every other user and group appears as the overflow id
(`nobody`/`nogroup`); `setuid` and file-capability binaries such as `sudo` do
not gain privileges; and host administration that needs real privileges —
`zfs`, `btrfs`, mounting — fails. This applies equally to an agent launcher
that enters the view (`ah <agent> --branch`, or a launch that provisions its
own `cow-overlay` workspace on ZFS, Btrfs or AgentHarborFS through the kernel
transport), so an **unsandboxed**
(`--no-sandbox`) agent in such a branch has the same limits. The branch is not
path-preserved for a git worktree (a worktree's `.git` file points back into
the repository the bind would cover) or on macOS/Windows, where path stability
is an AgentHarborFS adapter feature. In those cases `CMD` runs at the working
copy's own path. `ah branch exec` stands in for `CMD` the way an agent
launcher stands in for its re-run: termination signals sent to it are passed
on, and `CMD` dies with it.

**Resuming a session that ran in a branch.** A session that ran in a branch is
resumed in that branch, or the resume is refused and names it. The server
resumes it in a new copy of the branch, which stays when the branch is
deleted, and the session says so when it starts; a provider that cannot make
such a copy refuses. A working directory the user names stands.
`ah session resume-ahr` does not know the branch; it prints a hint when the
folder has branches.
☐ _Decided 2026-12-27 by the principles council; not implemented yet._

<a id="branches-isolated-by-process-interposition"></a>

**Branches served by process interposition.** An AgentHarborFS branch in
interpose mode (`--fs-snapshots agentharborfs-interpose`, or the transport
`auto` uses on macOS when FSKit is unavailable) has no directory a plain
process could enter. Only processes **bound** to the branch see it
([AgentHarborFS.md § Interpose](../AgentHarborFS/AgentHarborFS.md#interpose)).
The branch is served by a long-lived AgentHarborFS daemon on this host. The
file operations of a bound process go through the interpose shim to that
daemon. `ah branch exec` therefore runs `CMD` bound to the branch:

- `CMD` starts with the shim loaded (`LD_PRELOAD` on Linux,
  `DYLD_INSERT_LIBRARIES` on macOS, Detours injection on Windows). Its
  environment names the daemon endpoint and the AgentHarborFS branch id. The
  shim binds `CMD` to the branch when it connects, before `CMD`'s first
  filesystem call.
- Every descendant of `CMD` is bound to the same branch. A child always runs
  in its parent's branch. The daemon binds a process it has not seen to its
  nearest bound ancestor's branch. The shim, the preload and the environment
  pass to every process `CMD` starts. A process outside the tree enters the
  branch only through another `ah branch exec`. Any number of them may be
  bound to one branch at once.
- `CMD` runs at the source path, where bound processes see the branch. The
  branch is path-preserving by construction: `AH_BRANCH_PATH` is the source
  path. `AH_BRANCH_EXEC_PATH` names the directory where the daemon keeps the
  branch's upper layer. No process uses it as a working directory.
- Binding fails closed. Suppose the daemon cannot be reached, does not hold
  the branch, or refuses the bind. Then the shim fails `CMD`'s filesystem
  calls instead of serving them from the source or another branch, and
  `ah branch exec` exits `1`, naming the branch and the daemon.
- A bound process cannot start an image the shim cannot load into. On macOS
  that is a SIP-protected executable; on Linux, a statically linked one; on
  Windows, an image of another architecture. Such a process would run unbound
  and write into the source. The start fails (`EPERM`, or
  `ERROR_NOT_SUPPORTED` on Windows) and names the image. When `CMD` itself is
  such an image, `ah branch exec` exits `126`.
  - On macOS, `ah branch exec` puts the packaged `sandbox-tools` first on
    `PATH`, as `ah sandbox` does
    ([Packaging.md § Sandbox Tools Rationale](../Packaging.md#sandbox-tools-rationale)).
    `sh`, `git` and the core utilities then resolve to images the shim loads
    into.
  - On Windows, the shim's architecture gate already refuses a foreign image
    ([Local-Sandboxing-on-Windows.md](../Sandboxing/Local-Sandboxing-on-Windows.md)
    § 5.8, "The architecture gate").
- The binding belongs to the branch, not to the launcher. The daemon keeps
  serving an interpose branch made by `ah branch create` after `ah branch
create` exits. It stops when `ah branch delete` reclaims the branch.
  `delete` deletes it without force: while a live process is bound to the
  branch the daemon refuses (`EBUSY`), the branch stays, and `ah branch
  delete` exits `1` naming it. A branch whose daemon is gone went with it,
  and `delete` only discharges its record. Each interpose branch made by
  `ah branch create` has a daemon session of its own on this host, which
  serves it, the branches made inside it and their snapshots; creating
  another interpose branch, of this source or another, starts another
  session and ends none. The session ends when `ah branch delete` or
  `ah snapshot delete` removes the last branch or snapshot it holds, and
  its runtime directory (the daemon's socket, status and log) is removed
  with it.
- The binding is filesystem isolation only, not a sandbox. A nested
  `ah sandbox` or `ah <agent>` inside `CMD` stays in the branch and binds every
  process it starts. Paths outside the source are the host's: a bound process
  reads and writes them as an unbound one would (the branch's path policy
  makes everything outside the source a writable carve-out), so a nested `ah`
  keeps its ledger and logs where it always does. A sandbox narrows that for
  the processes it starts.

`ah branch enter`, `ah branch create --exec` and the `[branch] post-create`
hook use the same launcher, so each of them runs bound in an interpose branch.

<a id="branches-inside-branches"></a>

**Branches inside branches.** A branch may be created, entered and deleted
from inside another branch. Run inside branch `B`, `ah branch exec X -- CMD`
accepts `B` itself and `B`'s descendants, and refuses any other branch with
exit `1`, naming `B`. `CMD` gets `X`'s branch context in place of `B`'s. It
sees `X` where the caller saw `B`: in a nested view over the same source path
on Linux ZFS and Btrfs, in `X`'s branch directory on the AgentHarborFS kernel
transports, and under interpose by a binding that moves down from `B` to `X`.
A binding never moves up or sideways. Process-level confinement does not
change. `CMD` is still the caller's descendant, so a nested `ah branch exec`
never leaves an enclosing `ah sandbox`, and that sandbox's hidden paths still
apply. A branch created under `CMD` is a child of `X`
([`ah branch create`](#ah-branch), "Parent").

**Environment.** The canonical names are
[the ones the Composable spec defines](../Composable-Branch-Agent-Workflow.md#commands);
the others are extensions or legacy aliases that readers should treat as
fallbacks:

| Variable                    | Value                                                                                                                                                                                                                                                                                           |
| --------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `AH_BRANCH_ID`              | the branch id                                                                                                                                                                                                                                                                                   |
| `AH_BRANCH_PATH`            | where the working copy is **visible** — the working directory                                                                                                                                                                                                                                   |
| `AH_SNAPSHOT_PROVIDER`      | `git`, `zfs`, `btrfs` or `agentharborfs`; **unset** for any other value, because `none` would disable snapshotting rather than mean "unknown"                                                                                                                                                   |
| `AH_BRANCH_EXEC_PATH`       | legacy alias: where the **provider** created the working copy. Equal to `AH_BRANCH_PATH` unless the view is bound over the source path, in which case a snapshot of this branch must resolve this path                                                                                          |
| `AH_BRANCH_EXEC_INODE`      | extension: `<device>:<inode>` of the provider's working copy as the exporting launcher saw it — what a nested launch confirms a branch used at its own path against                                                                                                                             |
| `AH_BRANCH_PROVIDER`        | legacy alias: the raw provider name, including `pending` and `none`                                                                                                                                                                                                                             |
| `AH_BRANCH_TASK_ID`         | the git task branch `--task-id` checked out, when there is one                                                                                                                                                                                                                                  |
| `AH_SNAPSHOT_CLEANUP_TOKEN` | **removed** — it belongs to whichever workspace an outer launcher prepared                                                                                                                                                                                                                      |
| `AH_BRANCH_BINDING`         | extension: `interpose` in a process bound to an AgentHarborFS interpose branch (with `AGENTHARBORFS_INTERPOSE_SOCKET` and `AGENTHARBORFS_BRANCH_ID` naming the binding); **removed** for every other branch. A nested launch confirms it by the shim being loaded into it, not by the variables |

**Exit status.**

- `CMD`'s own status, unchanged: an exit code is reported verbatim, and a signal
  death is re-raised so the calling shell reports it as one.
- `127` when `CMD` was not found, `126` when it was found but could not be
  executed — the codes `sh` uses.
- `1` when the branch argument cannot be resolved to a usable working copy.
- `2` for a usage error.

**When a branch cannot be entered**, the diagnostic says which of these it is,
because they call for different actions: unknown id or name; a name matching more
than one branch; a branch that was deleted, that has been reclaimed, or whose
delete is still in flight; a branch the resource ledger owns but for which no
working copy was ever recorded; a recorded working copy that is not there (an
unmounted ZFS clone, a worktree removed outside `ah`); a branch isolated by
**process interposition** that cannot be bound, because its AgentHarborFS
daemon is not running or no longer holds the branch (see "Branches isolated by
process interposition" above); and, run inside a branch, a branch outside that
branch's subtree (see "Branches inside branches" above).

#### ah branch enter

```text
ah branch enter <BRANCH> [-- <CMD>...]
```

Enters a branch: identical to `ah branch exec` in every respect above, except
that `CMD` is optional and defaults to the user's `$SHELL` (`%ComSpec%` on
Windows). Entering is an interactive act and the shell is a personal preference,
which is why this honors `$SHELL` while `[branch]` lifecycle hooks deliberately
do not (see [Configuration → `[branch]`](../Configuration.md#branch-section)).
The exit status is the shell's. With no terminal the shell reads its commands from
stdin, so `enter` stays scriptable.

`ah branch` with **no subcommand** picks one of this host's branches
interactively and enters it. It needs a terminal on stdin and stdout; without one
it says so and points at `ah branch list` + `ah branch enter <BRANCH>`.
Cancelling the picker is not an error.

#### ah branch export

```text
ah branch export <BRANCH> <FOLDER> [--changes]
```

Writes a branch into a new folder: the project's files as the branch shows
them, or with `--changes` only what the branch changed, with a list of what it
deleted. It never writes into an existing folder and leaves the branch
unchanged. While a session writes in the branch, the result is not a picture of
one moment.

☐ _Decided 2026-12-27 by the principles council; not implemented yet._

### ah feedback

```text
ah feedback list --task <TASK_ID> [--status <STATUS>] [--type <TYPE>] [--session <SESSION_ID>] [--tag <TAG>] [--remote-server <URL>]
ah feedback show <FEEDBACK_ID> --task <TASK_ID> [--with-request] [--remote-server <URL>]
ah feedback tag <FEEDBACK_ID> --task <TASK_ID> [--add <TAG>]... [--remove <TAG>]... [--set <TAG>]... [--clear] [--remote-server <URL>]
ah feedback respond <FEEDBACK_ID> --task <TASK_ID> (--text <TEXT> | --response-json <JSON> | --response-file <FILE>) [--comment <TEXT>] [--remote-server <URL>]
ah feedback withdraw <FEEDBACK_ID> --task <TASK_ID> [--remote-server <URL>]
ah feedback content list <FEEDBACK_ID> --task <TASK_ID> [--remote-server <URL>]
ah feedback content get <FEEDBACK_ID> <PATH> --task <TASK_ID> [--remote-server <URL>]
ah feedback content put <FEEDBACK_ID> <PATH> --task <TASK_ID> --file <FILE> [--content-type <TYPE>] [--remote-server <URL>]
ah feedback content delete <FEEDBACK_ID> <PATH> --task <TASK_ID> [--remote-server <URL>]
```

These commands use the M17 feedback request, response, and content endpoints.

**Tags** (☐ approved 2026-12-26;
[Agent-Feedback.md → AFB-REQ8](../Agent-Feedback.md#afb-req8-a-question-carries-free-form-tags-agents-change-at-any-time)).
`ah feedback tag` changes a request's tags at any time, whatever its status
(`PATCH /api/v1/tasks/{id}/feedback/{fid}/tags`): `--add` and `--remove` (each
repeatable) change them in place, `--set` (repeatable) replaces them, `--clear`
removes them all; `--set` and `--clear` exclude each other and at least one option
is required. It prints the tags after the change (`--json`: `{id, taskId, sessionId,
tags}`). `ah feedback list --tag <TAG>` lists only the requests carrying the tag
(`?tag=`), and its rows (and `--json` items) carry each request's tags. A request is
created with tags by the `tags` field of `POST /api/v1/tasks/{id}/feedback` and the
`tags` option of the TypeScript and Python wrappers
([Agent-Feedback.md § Tags](../Agent-Feedback.md#tags)). The rules a tag must meet
are the server's; a refused tag fails the command with the server's reason.

`ah feedback show` is the retrieval command a `feedback.responded` notification names
([Agent-Notification-Channel.md](../Agent-Notification-Channel.md) § "3. Messages
addressed to this agent"), and it returns **the response alone** by default — the
answer, its comment and who answered, under a line labelling it as the responder's
words. `--with-request` prints the original question (and its options) above the
response, for an agent whose context was compacted between parking the question and the
answer arriving. `--json` makes the same cut: `{id, taskId, sessionId, status, response,
comment, respondedBy}`, plus `request: {type, question, options, context}` only with
`--with-request`. A request with no response yet says so.

### CLI/REST parity table

This table is parsed by `verify_cli_rest_parity`. Commands marked `planned`
must include a note and are not treated as implemented mappings.

<!-- CLI_REST_PARITY:BEGIN -->

| Status      | Endpoint                                                     | Command                                                                     | Notes                                                                                      |
| ----------- | ------------------------------------------------------------ | --------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------ |
| planned     | POST /api/v1/tasks                                           | ah task create --remote-server <URL>                                        | Direct CLI remote task creation is not wired in M18                                        |
| implemented | GET /api/v1/tasks/{id}                                       | ah task get <TASK_ID>                                                       | -                                                                                          |
| implemented | GET /api/v1/tasks/{id}/sessions                              | ah task sessions <TASK_ID>                                                  | -                                                                                          |
| implemented | POST /api/v1/tasks/{id}/pause                                | ah task pause <TASK_ID>                                                     | -                                                                                          |
| implemented | POST /api/v1/tasks/{id}/resume                               | ah task resume <TASK_ID>                                                    | -                                                                                          |
| implemented | POST /api/v1/tasks/{id}/stop                                 | ah task stop <TASK_ID>                                                      | -                                                                                          |
| implemented | DELETE /api/v1/tasks/{id}                                    | ah task cancel <TASK_ID>                                                    | -                                                                                          |
| implemented | GET /api/v1/tasks/{id}/diff                                  | ah task diff <TASK_ID>                                                      | Deprecated task-level diff                                                                 |
| implemented | GET /api/v1/sessions                                         | ah session list                                                             | -                                                                                          |
| implemented | GET /api/v1/sessions/{id}                                    | ah session show <SESSION_ID>                                                | Alias ah session get                                                                       |
| implemented | GET /api/v1/sessions/{id}/logs                               | ah session logs <SESSION_ID>                                                | Alias ah session tail                                                                      |
| implemented | POST /api/v1/sessions/{id}/prompt                            | ah session prompt <SESSION_ID> --message <TEXT>                             | -                                                                                          |
| implemented | POST /api/v1/sessions/{id}/pause                             | ah session pause <SESSION_ID>                                               | -                                                                                          |
| implemented | POST /api/v1/sessions/{id}/resume                            | ah session resume <SESSION_ID>                                              | Message injection is separate                                                              |
| implemented | POST /api/v1/sessions/{id}/stop                              | ah session stop <SESSION_ID>                                                | -                                                                                          |
| implemented | DELETE /api/v1/sessions/{id}                                 | ah session cancel <SESSION_ID>                                              | -                                                                                          |
| implemented | GET /api/v1/sessions/{id}/files                              | ah session files <SESSION_ID>                                               | -                                                                                          |
| implemented | GET /api/v1/sessions/{id}/files/content/{path}               | ah session file <SESSION_ID> <PATH>                                         | -                                                                                          |
| implemented | GET /api/v1/sessions/{id}/diff                               | ah session diff <SESSION_ID>                                                | -                                                                                          |
| implemented | GET /api/v1/sessions/{id}/diff/{path}                        | ah session diff <SESSION_ID> <PATH>                                         | -                                                                                          |
| implemented | GET /api/v1/sessions/{id}/timeline                           | ah session timeline <SESSION_ID>                                            | -                                                                                          |
| implemented | GET /api/v1/sessions/{id}/delivery-operations/{operation_id} | ah session delivery <SESSION_ID> <OPERATION_ID>                             | Read-back of a `manager.corrected` pointer                                                 |
| implemented | GET /api/v1/sessions/{id}/fs-snapshots                       | ah session snapshots <SESSION_ID>                                           | -                                                                                          |
| implemented | POST /api/v1/sessions/{id}/fs-snapshots                      | ah session snapshot <SESSION_ID>                                            | -                                                                                          |
| implemented | POST /api/v1/sessions/{id}/moments                           | ah session moment <SESSION_ID>                                              | -                                                                                          |
| implemented | POST /api/v1/sessions/{id}/seek                              | ah session seek <SESSION_ID>                                                | -                                                                                          |
| implemented | POST /api/v1/sessions/{id}/branch                            | ah session branch <SESSION_ID>                                              | -                                                                                          |
| implemented | POST /api/v1/sessions/{id}/session-branch                    | ah session branch-from-session <SESSION_ID>                                 | -                                                                                          |
| implemented | GET /api/v1/sessions/{id}/branches                           | ah session branches <SESSION_ID>                                            | -                                                                                          |
| implemented | POST /api/v1/sessions/{id}/summarize                         | ah session summarize <SESSION_ID>                                           | -                                                                                          |
| implemented | GET /api/v1/sessions/{id}/recording                          | ah session recording <SESSION_ID>                                           | -                                                                                          |
| implemented | POST /api/v1/sessions/{id}/continuations                     | ah session resume <SESSION_ID> --agent <AGENT>                              | -                                                                                          |
| implemented | POST /api/v1/sessions/{id}/continuations/launch              | ah session resume <SESSION_ID> --agent <AGENT> --executor <EXECUTOR>        | -                                                                                          |
| implemented | POST /api/v1/native-sessions/resume                          | ah session resume --native <AGENT:NATIVE_ID> --executor <EXECUTOR>          | -                                                                                          |
| implemented | GET /api/v1/snapshots                                        | ah snapshot list                                                            | -                                                                                          |
| implemented | POST /api/v1/snapshots                                       | ah snapshot create                                                          | -                                                                                          |
| implemented | GET /api/v1/snapshots/{id}                                   | ah snapshot show <SNAPSHOT_ID>                                              | -                                                                                          |
| implemented | DELETE /api/v1/snapshots/{id}                                | ah snapshot delete <SNAPSHOT_ID>                                            | -                                                                                          |
| implemented | GET /api/v1/snapshots/{id}/diff                              | ah snapshot diff <SNAPSHOT_ID> <AGAINST>                                    | against is a query parameter                                                               |
| implemented | GET /api/v1/branches                                         | ah branch list                                                              | -                                                                                          |
| implemented | POST /api/v1/branches                                        | ah branch create --from-snapshot <SNAPSHOT_ID>                              | -                                                                                          |
| implemented | GET /api/v1/branches/{id}                                    | ah branch show <BRANCH_ID>                                                  | -                                                                                          |
| implemented | DELETE /api/v1/branches/{id}                                 | ah branch delete <BRANCH_ID>                                                | -                                                                                          |
| implemented | GET /api/v1/branches/{id}/diff                               | ah branch diff <BRANCH_ID>                                                  | -                                                                                          |
| implemented | GET /api/v1/branches/{id}/files/{path}                       | ah branch file <BRANCH_ID> <PATH>                                           | -                                                                                          |
| planned     | PUT /api/v1/branches/{id}/files/{path}                       | ah branch file put <BRANCH_ID> <PATH>                                       | REST endpoint is implemented; CLI write command is not wired in M18                        |
| planned     | DELETE /api/v1/branches/{id}/files/{path}                    | ah branch file delete <BRANCH_ID> <PATH>                                    | REST endpoint is implemented; CLI delete command is not wired in M18                       |
| planned     | POST /api/v1/branches/{id}/directories/{path}                | ah branch mkdir <BRANCH_ID> <PATH>                                          | REST endpoint is implemented; CLI mkdir command is not wired in M18                        |
| planned     | POST /api/v1/branches/{id}/moves                             | ah branch mv <BRANCH_ID> <FROM> <TO>                                        | REST endpoint is implemented; CLI move command is not wired in M18                         |
| implemented | GET /api/v1/agentharborfs/blobs/{algorithm}/{hash}           | none                                                                        | CAS blob fetch; `algorithm=b3` supported                                                   |
| implemented | GET /api/v1/agentharborfs/branches/{id}/manifest             | none                                                                        | Supports `prefix`, `limit`, `cursor`; ETag is manifest hash                                |
| implemented | GET /api/v1/agentharborfs/snapshots/{id}/manifest            | none                                                                        | Supports `prefix`, `limit`, `cursor`; ETag is manifest hash                                |
| implemented | GET /api/v1/agentharborfs/branches/{id}/ahr                  | none                                                                        | Exports branch head as snapshot-carrying AHR; supports `includeSnapshot`                   |
| implemented | GET /api/v1/agentharborfs/snapshots/{id}/ahr                 | none                                                                        | Exports snapshot as snapshot-carrying AHR; supports `includeSnapshot`                      |
| implemented | GET /api/v1/agentharborfs/branches/{id}/status               | none                                                                        | Local/import materialization, fetch progress, and import evidence                          |
| implemented | POST /api/v1/agentharborfs/imports                           | none                                                                        | Loopback `agent-harbor://fs/branch/{bid}?host=...` import; returns mount path              |
| implemented | POST /api/v1/agentharborfs/imports/ahr                       | ah agent record import <FILE.ahr>                                           | Imports AHR snapshot payload and returns mount path                                        |
| implemented | DELETE /api/v1/agentharborfs/imports/{id}                    | none                                                                        | Removes local import mount and releases CAS pins                                           |
| implemented | POST /api/v1/agentharborfs/branches/{id}/prefetch            | none                                                                        | Warms imported branch blobs with prefix/glob/limit filters                                 |
| implemented | GET /api/v1/tasks/{id}/feedback                              | ah feedback list --task <TASK_ID>                                           | -                                                                                          |
| implemented | GET /api/v1/tasks/{id}/feedback/{fid}                        | ah feedback show <FEEDBACK_ID> --task <TASK_ID>                             | -                                                                                          |
| implemented | PATCH /api/v1/tasks/{id}/feedback/{fid}/tags                 | ah feedback tag <FEEDBACK_ID> --task <TASK_ID> --add <TAG>                  | AFB-REQ8                                                                                   |
| implemented | PATCH /api/v1/sessions/{id}/feedback/{request}/tags          | ah inbox tag <ITEM_ID> --add <TAG>                                          | AFB-REQ8; resolves the item's session and requestId                                        |
| implemented | POST /api/v1/tasks/{id}/feedback/{fid}/respond               | ah feedback respond <FEEDBACK_ID> --task <TASK_ID>                          | -                                                                                          |
| implemented | DELETE /api/v1/tasks/{id}/feedback/{fid}                     | ah feedback withdraw <FEEDBACK_ID> --task <TASK_ID>                         | -                                                                                          |
| implemented | GET /api/v1/tasks/{id}/feedback/{fid}/content                | ah feedback content list <FEEDBACK_ID> --task <TASK_ID>                     | -                                                                                          |
| implemented | GET /api/v1/tasks/{id}/feedback/{fid}/content/{path}         | ah feedback content get <FEEDBACK_ID> <PATH> --task <TASK_ID>               | -                                                                                          |
| implemented | PUT /api/v1/tasks/{id}/feedback/{fid}/content/{path}         | ah feedback content put <FEEDBACK_ID> <PATH> --task <TASK_ID> --file <FILE> | -                                                                                          |
| implemented | DELETE /api/v1/tasks/{id}/feedback/{fid}/content/{path}      | ah feedback content delete <FEEDBACK_ID> <PATH> --task <TASK_ID>            | -                                                                                          |
| implemented | GET /api/v1/manager/status                                   | ah manager status                                                           | -                                                                                          |
| implemented | GET /api/v1/manager/channels                                 | ah manager channels list                                                    | -                                                                                          |
| implemented | POST /api/v1/manager/channels                                | ah manager channels create --type <TYPE>                                    | -                                                                                          |
| implemented | GET /api/v1/manager/channels/{id}                            | ah manager channels show <CHANNEL_ID>                                       | -                                                                                          |
| implemented | PATCH /api/v1/manager/channels/{id}                          | ah manager channels update <CHANNEL_ID>                                     | -                                                                                          |
| implemented | DELETE /api/v1/manager/channels/{id}                         | ah manager channels delete <CHANNEL_ID>                                     | -                                                                                          |
| implemented | POST /api/v1/manager/channels/{id}/test                      | ah manager channels test <CHANNEL_ID>                                       | -                                                                                          |
| planned     | POST /api/v1/chat/start-tokens                               | ah manager join <NETWORK>                                                   | Mints private-chat start-token; body carries network; see External-Conversation-Routing.md |
| planned     | GET /api/v1/chat/bindings                                    | ah manager bindings list [--network <NETWORK>]                              | Lists current user's private-chat bindings across networks                                 |
| planned     | DELETE /api/v1/chat/bindings/{id}                            | ah manager bindings revoke <BINDING_ID>                                     | Revokes a private-chat binding                                                             |
| planned     | POST /api/v1/chat/room-tokens                                | ah manager rooms invite <NETWORK> --workspace <WS>                          | Mints group-binding token; body carries network + workspace                                |
| planned     | GET /api/v1/chat/rooms                                       | ah manager rooms list                                                       | Group-chat bindings index across networks                                                  |
| planned     | GET /api/v1/chat/rooms/{id}                                  | ah manager rooms show <ROOM_BINDING_ID>                                     | Group-chat binding detail                                                                  |
| planned     | DELETE /api/v1/chat/rooms/{id}                               | ah manager rooms revoke <ROOM_BINDING_ID>                                   | Group-chat binding revoke                                                                  |
| planned     | POST /api/v1/chat/{network}/webhook/{secret}                 | none                                                                        | Network → AH inbound delivery; secret resolves to a `manager_channels` row                 |
| implemented | GET /api/v1/manager/voice-descriptors                        | none                                                                        | REST metadata for future manager voice MCP/UI wiring                                       |
| implemented | GET /api/v1/sdk                                              | none                                                                        | TaskOrchestrationSDK capability discovery                                                  |
| implemented | POST /api/v1/tasks/{id}/sub-sessions                         | none                                                                        | TaskOrchestrationSDK task-scoped sub-session spawn                                         |
| implemented | GET /api/v1/tasks/{id}/loop-state                            | none                                                                        | TaskOrchestrationSDK loop-state read with ETag                                             |
| implemented | PUT /api/v1/tasks/{id}/loop-state                            | none                                                                        | TaskOrchestrationSDK loop-state write with If-Match                                        |
| implemented | POST /api/v1/tasks/{id}/milestones/append                    | none                                                                        | TaskOrchestrationSDK milestone append                                                      |
| implemented | GET /api/v1/tasks/{id}/memory/{filename}                     | none                                                                        | TaskOrchestrationSDK manager memory read                                                   |
| implemented | PUT /api/v1/tasks/{id}/memory/{filename}                     | none                                                                        | TaskOrchestrationSDK manager memory replace                                                |
| implemented | POST /api/v1/tasks/{id}/memory/{filename}/append             | none                                                                        | TaskOrchestrationSDK manager memory append                                                 |
| implemented | POST /api/v1/tasks/{id}/memory/search                        | none                                                                        | TaskOrchestrationSDK manager memory search                                                 |
| implemented | POST /api/v1/manager/notifications                           | none                                                                        | TaskOrchestrationSDK outbound notification                                                 |
| planned     | none                                                         | ah session resume <SESSION_ID> --message <TEXT>                             | REST resume has no message body; use ah session prompt after resume                        |
| implemented | WS /api/v1/sessions/{id}/terminal                            | ah session attach <SESSION_ID>                                              | Cross-machine terminal attach; server mediates over the executor enrollment channel        |
| planned     | none                                                         | ah session run <SESSION_ID> <PROCESS>                                       | Local namespace process launch has no REST endpoint or CLI implementation in M18           |
| planned     | none                                                         | ah session diff --format split/html                                         | Current CLI prints server unified diffs only                                               |
| planned     | POST /api/v1/scheduled-tasks                                 | ah task create --schedule <SPEC>                                            | Creates a ScheduledTask record; see Scheduled-Tasks.md                                     |
| planned     | GET /api/v1/scheduled-tasks                                  | ah scheduled-task list                                                      | Tenant-scoped list                                                                         |
| planned     | GET /api/v1/scheduled-tasks/{id}                             | ah scheduled-task show <ID>                                                 | Includes next 5 fires                                                                      |
| planned     | PATCH /api/v1/scheduled-tasks/{id}                           | none                                                                        | Manager-agent tool only (no direct CLI update; use pause/resume/trigger)                   |
| planned     | DELETE /api/v1/scheduled-tasks/{id}                          | ah scheduled-task delete <ID>                                               | Soft delete (status=Disabled)                                                              |
| planned     | POST /api/v1/scheduled-tasks/{id}/pause                      | ah scheduled-task pause <ID>                                                | Sets paused=true; no further fires until resumed                                           |
| planned     | POST /api/v1/scheduled-tasks/{id}/resume                     | ah scheduled-task resume <ID>                                               | Does NOT catch up pause-window fires                                                       |
| planned     | POST /api/v1/scheduled-tasks/{id}/trigger                    | ah scheduled-task trigger <ID>                                              | Subject to concurrency_policy                                                              |
| planned     | GET /api/v1/scheduled-tasks/{id}/runs                        | ah scheduled-task runs <ID>                                                 | Persistent run history                                                                     |
| planned     | GET /api/v1/scheduled-tasks/{id}/runs/{run_id}               | none                                                                        | Run detail (covered by `runs` list)                                                        |
| planned     | POST /api/v1/scheduled-tasks/{id}/runs/{run_id}/cancel       | ah scheduled-task cancel-run <ID> <RUN_ID>                                  | Cancels in-flight run                                                                      |
| planned     | POST /api/v1/scheduled-tasks/validate-schedule               | none                                                                        | WebUI / TUI preview hook; CLI translates natural-language hints via this endpoint          |
| planned     | GET /api/v1/scheduled-tasks/{id}/next-fires                  | none                                                                        | Surfaced inline by `ah scheduled-task show`                                                |

<!-- CLI_REST_PARITY:END -->

---

[← Back to CLI Overview](README.md)
