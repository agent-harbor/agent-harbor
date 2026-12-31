<!-- cspell:words runquota ahsbx unpushed fsmonitor -->

# Agent Harbor Sandboxing Strategies

## Implementation Status

- Status: Implemented (`✓`)
- Cross-platform sandbox provider abstraction: `✓` ([`crates/ah-sandbox`](../../crates/ah-sandbox))
- Platform implementations (Linux, macOS, Windows): `✓` ([`crates/sandbox-core`](../../crates/sandbox-core) — the native Linux engine, no external sandbox binary, see [Local Sandboxing on Linux](Local-Sandboxing-on-Linux.md); [`crates/ah-sandbox-macos`](../../crates/ah-sandbox-macos), [`crates/ah-sandbox-windows`](../../crates/ah-sandbox-windows))
- CLI Interface (`ah sandbox`): `✓` ([`crates/ah-cli/src/sandbox.rs`](../../crates/ah-cli/src/sandbox.rs), [`specs/CLI/sandbox.md`](../CLI/sandbox.md))

---

> **Scope:** Blocksense **agent-harbor** project. The primary "developer" is an **AI agent**, with humans able to enter sessions for manual testing. This document captures the **cross‑strategy, platform‑agnostic requirements** for sandboxed development. Strategy‑specific designs live in separate documents (e.g., _Local Sandboxing on Linux_).

## Principles

> **Status:** Approved, 2026-12-04, by the operator, Zahary Karadjov (relayed
> by rq-reform-mgr). These principles bind every sandbox strategy, every
> platform document and the configuration of sandboxes and integrations. A
> spec that conflicts with them is wrong, and changes.

### Tool neutrality

Agent Harbor requires no particular build system, development environment or
resource governor.

- It knows the quirks of popular build systems and development tools, and
  makes sure the sandbox does not interfere with them.
- **Harmless accommodations are on by default.** An accommodation that
  changes nothing for a user who does not use the tool it serves is enabled
  by default. An example is the blessed‑daemon variable that tells
  reprobuild's filesystem monitor which daemon connection belongs to Agent
  Harbor.
- **Integrations that change behaviour are opt‑in.** An integration that
  changes what a sandbox or a job does, such as admission by a resource
  governor like RunQuota, is enabled only by configuration. Without that
  configuration Agent Harbor neither needs nor uses it.
- **The mechanism is generic, and well‑known systems get shortcuts.** The
  sandbox configuration is generic enough that a competing system can be
  wired in by configuration alone, together with the user's own development
  environment and build system. Well‑known systems, RunQuota among them, get
  configuration shortcuts (presets) that fill in the generic settings.

The operator's words: "Agent Harbor can know about RunQuota and it can offer
configuration options to enable it, but its use should not be mandatory and
it needs to be opt-in." "agent harbor doesn't require any particular build
system or development tools to be used, but it can know the quirks of many
popular build systems and development tools, and it makes sure the sandbox
doesn't interfere with them ... This variable is enabled by default and it's
harmless for users that are not using reprobuild."

### The sandbox never blocks development progress

The operator's words: "The agent harbor sandbox is designed to never block
development progress. This is achieved by creating the illusion that the
development session can write everywhere where the user launching the
sandbox can write. For the paths outside of the workspace and the explicitly
designated writable host directories (configured by the user launching the
sandbox or by agent harbor itself), writes go to a created file system branch
that will be discarded. This requires all datasets currently mounted within
the filesystem and writable to the user to be snapshotted and branched on
startup if zfs or btrfs branches are being used."

So:

- Writes to the workspace and to the designated writable host directories
  are real.
- Every other path the launching user can write is writable in the sandbox,
  and its writes go to a filesystem branch that is discarded.
- With ZFS or Btrfs branching in use, every mounted dataset or subvolume the
  user can write is snapshotted and branched at startup.

The sandbox's hiding of sensitive paths and host control sockets is not a
blocked write, and stays: the principle widens where writes may land, not
what a session may read or reach.

### Consequences for the specifications

Each consequence below is a requirement. The detailed designs, approved
separately, are in the documents linked here.

- **Starting-point maintenance**
  ([Session Starting Points](../Session-Starting-Points.md)): admission of a
  maintenance build by a resource governor is opt‑in configuration. A build
  runs under a generic wrapper command that the configuration names, and a
  `runquota` preset fills that wrapper in. With no configuration, builds run without admission.
- **Sandboxes in a host's resource domain**
  ([Direct Sandbox Launch](../REST-Service/Direct-Sandbox-Launch.md),
  [Local Sandboxing on Linux](Local-Sandboxing-on-Linux.md),
  [Local Sandboxing on macOS](Local-Sandboxing-on-macOS.md),
  [Configuration](../Configuration.md#sandbox-configuration)): the sandbox
  configuration offers generic settings: expose a host endpoint or socket in
  the sandbox, map its owner ids, delegate a cgroup subtree, and pass
  environment variables. A `runquota` preset fills them in. Nothing in Agent
  Harbor requires RunQuota.
- **The snapshot daemon's datasets**
  ([Privileged Daemon](Privileged-Daemon.md)): branching the datasets the
  launching user can write, at sandbox startup, is how ZFS and Btrfs hosts
  realize the never‑block principle. Per‑principal scoping keeps one user's
  sandboxes from branching or destroying another user's datasets.
- **Docker and KVM in a job**
  ([Local Sandboxing on Linux](Local-Sandboxing-on-Linux.md),
  [Direct Sandbox Launch](../REST-Service/Direct-Sandbox-Launch.md)): leasing
  each container from a resource governor is opt‑in configuration, like
  every other admission.
- **Build‑tool monitors beside the command‑trace shim**
  ([Command Execution Tracing](../Command-Execution-Tracing.md)): the
  blessed‑daemon variable is a harmless accommodation, so it is set by
  default.

## Strategies in scope

- **Local Sandbox** (namespaces/OS primitives; no Docker): detailed separately.
- **Docker Devcontainer** (containerized dev env; VS Code/`devcontainer.json` compatible). (a session can be forked into a container of its own:
  [Devcontainer-Forking.md](../Devcontainer-Forking.md))
- **Virtual Machine** (lightweight VM or desktop VM image for dev).
- **No Sandbox** (operate in a pre‑sandboxed environment such as a corporate VDI, managed VM, or hosted Codespaces‑style setup).

---

## High‑level requirements (common to all strategies)

### 1) Security posture

- **No publicly known sandbox escapes**: defense‑in‑depth; apply least privilege everywhere.
- Depend on **up‑to‑date** OS/runtime with security patches.
- Clear **threat model**: potentially hostile tools/code; protect host, secrets, and other tenants.

### 2) Developer illusion & UX

- Environment should feel like the machine of the developer. Files and programs should be in their familiar location. Utilities should work with the usual configuration that the developer uses outside of the sandbox. Cached build artifacts on the host system should be immediately available in the sandbox under the same path.
- **Fast start/stop**, minimal friction; all flows automated by project tooling.
- **Interactive approvals** for first‑time resource access, with optional **persisted policy** for later sessions.

### 3) File-system semantics

- **Read‑only baseline** of the host/system image.
- **Writable working copy** and **writable package manager caches** which will be discarded when the session ends.
- **Sensitive areas shielded** by default (e.g., credentials); access only on explicit approval.
- **Dynamic read allow‑list (default)**: first access to a non‑allowed path **blocks** until the develop interactively approves or denies the access; Access can be granted without restarting the sandbox session. The developer choice can be saved in a user, project or company configuration file. `🚧`: not implemented on Linux and Windows, where the dynamic mode asks for nothing; on Linux it also leaves the host writable as the user's permissions allow ([Local Sandboxing on Linux §5.4.1](Local-Sandboxing-on-Linux.md)).
- **Relaxed model with blacklists (opt-in):** read‑only view with a configurable **blacklist** for sensitive directories and a configurable set of writable overlays; no interactive gating. We provide reasonable defaults for both lists.

`[status:approved]` The "read‑only baseline" and "read‑only view" above
are superseded by §3.1: a path the launching user can write stays writable
in the sandbox, and only where its writes land changes.

### 3.1) The sandbox never blocks development progress `[status:approved]`

> Approved, 2026-12-06, by the operator, Zahary Karadjov (relayed by
> rq-reform-mgr). Proposed 2026-12-04. Realizes the principle
> [The sandbox never blocks development progress](#the-sandbox-never-blocks-development-progress),
> which holds the operator's words; this section is its detailed design.

**The rule.** Inside the sandbox, a write to a path succeeds exactly when the
launching user could write that path on the host, with the exceptions listed
below. Where the write lands depends on the path:

| Path                                                                                                                                                        | A write lands in                                                     | Kept after the sandbox ends? |
| ----------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------- | ---------------------------- |
| The workspace                                                                                                                                               | the workspace, or its snapshot branch when one is active             | yes, as today                |
| A **designated writable host directory**: one the launching user configures (`--mount-rw`, `rw-paths`) or one Agent Harbor designates for its own operation | the host directory                                                   | yes                          |
| Any other path the launching user can write                                                                                                                 | a **discard branch** created at startup                              | no                           |
| A path the launching user cannot write on the host                                                                                                          | nowhere: the write fails as it would on the host (`EACCES`, `EROFS`) | —                            |

A tool therefore never fails in the sandbox for a write that would have
succeeded on the host. A build that writes a cache in `$HOME`, a test that
writes under `/var/tmp`, an installer that writes `~/.local` all proceed, and
none of their writes reach the host.

**Exceptions: the security floor.** The rule does not reopen what the
sandbox hides or seals for security. These stay as specified for each
platform, whatever the user can write on the host:

- hidden paths: credentials and other sensitive paths, Agent Harbor's own
  sensitive state, the host's session IPC and root‑run daemons
  ([Local Sandboxing on Linux §5.2, §5.4.1](Local-Sandboxing-on-Linux.md));
- Agent Harbor's protected configuration, which stays read‑only (§5.2 there):
  a write to it fails, so a session cannot believe it changed a policy that
  the next launch will not see;
- the directories of the Agent Harbor endpoints a workload is handed, which
  stay sealed read‑only;
- `/sys`, including cgroupfs, and `/proc`, which keep their own rules.

A hidden directory whose cover is a private tmpfs is writable in every
posture, so a tool that keeps state in, for example, `$XDG_RUNTIME_DIR` gets a
private one that is discarded with the sandbox.

**What "discarded" means.**

- A REST sandbox job: the discard branches are created when the job starts
  and destroyed by the job's teardown (`DELETE`, or the cleanup a daemon
  restart performs), with the job's other resources. Nothing in them is ever
  read back.
- An interactive or agent session: the discard branches live as long as the
  session's sandbox. A session that is paused and resumed in the same sandbox
  keeps them. They are destroyed when the session ends or is deleted, and
  never merged into the host. Session snapshots and forks cover the workspace
  only; whether they should also capture the discard branches is an open
  question below.
- A crash leaves discard branches owned by a sandbox that no longer exists;
  the next start of the owning daemon, or of the next sandbox of that user,
  reclaims them as it reclaims other orphaned sandbox resources.

`[status:approved]` For an interactive or agent session, §3.2 adds a review
of the Git repositories on the discard branches before they are destroyed.
Nothing in them is merged into the host; push and export are the only ways
out.

**Discard branches are per platform.** Each platform realizes them with what
it has, and states it in its own document:

- With ZFS or Btrfs branching in use, every mounted dataset or subvolume that
  the launching user can write is snapshotted and branched at startup, and
  the branch is bound over the original mount point.
- Elsewhere, and for filesystems that cannot be branched, a copy‑on‑write
  overlay or an AgentHarborFS branch gives the same result.
- When no mechanism can make a user‑writable path copy‑on‑write, the path
  stays read‑only and the launch reports it. This is the only case in which
  the sandbox blocks a write the host would allow, and it is never silent.

**Open questions.**

- **Decision needed (operator).** When no copy‑on‑write mechanism covers a
  user‑writable path: (a) keep it read‑only and report it [recommended: the
  host is never written by surprise]; (b) refuse the launch; (c) let the
  write reach the host.
- **Decision needed (operator).** Should session snapshots and forks capture
  the discard branches too, so a resumed or forked session sees its earlier
  writes outside the workspace? (a) No, the workspace only [recommended for
  now: discard branches are scratch, and capturing them multiplies the
  datasets a snapshot holds]; (b) yes.

### 3.2) Git repositories on discard branches: review before discard `[status:approved]`

> Approved, 2026-12-10, by the operator, Zahary Karadjov (relayed by
> rq-reform-mgr), with every recommended choice: unresolved entries are
> exported automatically at session end and then discarded; the agent learns
> of the review on demand and at session end, not at its first commit; the
> S6 review's "keep" means export, and nothing is merged into the host; the
> export directory and its limits (30‑day retention, 2 GiB per session) as
> written below. Proposed 2026-12-09, at the request of the operator, Zahary
> Karadjov, on 2026-12-09 (relayed by rq-ahsbx). The operator's words: "I
> think it may be reasonable for an agent to write a git repo outside of the
> workspace, but an agent must become aware at some point that unpushed data
> may end up being discarded. We've previously decided that an agent reviews
> the workspace before it gets discarded, so perhaps this is the solution."
> The earlier decision is the operator's ruling of 2026-11-16: at the
> session's end the supervising agent reviews what changed outside the
> workspace on the session's branch/overlay filesystem
> ([Agent Safety Prompts](../Agent-Safety-Prompts.md), the write‑model
> bullet; milestone S6 of
> [`2026-10-17-Agent-Safety-Prompts`](../../milestones/2026-10-17-Agent-Safety-Prompts.milestones.org)).
> This section is the part of that review that covers Git repositories.

**The rule.** A session may write a Git repository outside the workspace.
The write is not refused: it lands on a discard branch, as §3.1 says for
every such path. Before the branch is destroyed, the session's review lists
each Git repository the session wrote to and what would be lost with it.
Each finding must be pushed, exported or acknowledged. The review never stops
the session from working. Only the destruction of the discard branch waits
for it, and only for a bounded time (below).

**Which repositories.** The sandbox reads what changed on each discard
branch. Each platform states how in its own document. On Linux:

- an overlay: the entries of its upper layer, whiteouts and opaque
  directories included;
- a ZFS branch: `zfs diff` of the clone against its snapshot;
- a Btrfs branch: `btrfs send --no-data -p <snapshot>` of a read‑only
  snapshot of the branch taken at review time, which also lists removals;
- an AgentHarborFS branch: its branch diff.

Paths on a write‑through package‑manager cache are not on a discard branch
and are not reviewed. For each changed path the sandbox walks up its parent
directories, in the sandbox's view, to the root of the discard branch's
mount. A directory is a candidate when it is one of these:

- a work tree: it holds a `.git` directory with `HEAD`, `objects/` and
  `refs/`;
- a linked work tree or a submodule: it holds a `.git` file whose first line
  is `gitdir: <path>`; the repository is that Git directory, and its common
  directory (the `commondir` file in it, if any);
- a Git directory: it holds `HEAD`, `objects/` and `refs/`. This covers a bare
  repository, a submodule's directory under `.git/modules/`, and a linked
  work tree's directory under `.git/worktrees/`, whose `commondir` names the
  repository it belongs to.

Each candidate is confirmed with `git rev-parse --git-dir --git-common-dir
--is-bare-repository`. Two candidates with the same common directory are one
repository. A repository is reviewed when a changed path lies in its Git
directory, its common directory or its work tree. This includes the case
[Local Sandboxing on Linux §5.5](Local-Sandboxing-on-Linux.md) names under
"Git metadata outside the workspace": a work tree inside the workspace whose
Git directory is outside it. There, only the Git directory's state can be
lost; the work tree's files are real.

**Where the reads run.** The repository's configuration was writable by the
session. So every command that reads it (`rev-parse`, `for-each-ref`,
`status`, `stash list`) runs inside the session's sandbox, with its rules,
before the sandbox is torn down. A hook, filter or `core.fsmonitor` program
the session configured runs no further than the session itself could. The
commands run with `GIT_OPTIONAL_LOCKS=0`, `GIT_TERMINAL_PROMPT=0` and
`GIT_NO_LAZY_FETCH=1`, and they never fetch. Only plain data (ref names,
commit ids, paths, counts) leaves the sandbox.

**What would be lost.** For each repository the review computes:

- **Commits.** The commits reachable from a local ref (`refs/heads/*`,
  `refs/tags/*`, `refs/notes/*`, any other ref outside `refs/remotes/`, and a
  detached `HEAD`) and from none of these:
  - a remote‑tracking ref (`refs/remotes/*`) of the repository, as last
    fetched;
  - a ref of the same repository on the host, read from the host's copy at
    the same path. A commit the host already has is not lost by the discard;
  - a branch tip of the remote in the
    [Repository State Fetcher](../Repository-State-Fetcher.md)'s model, when
    the fetcher models that remote.

  Reachability against the fetcher's model runs in the fetcher's mirror,
  with the repository's object directory, as the sandbox sees it, as a
  transient alternate. This is the fetcher's own way to relate a checkout's
  unpushed commits to a remote ("Where it fetches"); nothing is written to
  either repository. The review reports each local ref with its count of
  lost commits, and the newest commit's id and subject.

- **Stashes.** Each `refs/stash` entry the host's copy does not have.
- **Uncommitted changes.** From
  `git status --porcelain=v2 -z --untracked-files=all`: staged changes,
  unstaged changes and untracked files, each as a count and the first 50
  paths. Ignored files are not
  reported. For a linked work tree inside the workspace only the staged
  state is reported, since its files are real.

**Fetch at review time.** The review may ask the fetcher to refresh a remote
(`request_refresh`) before it computes reachability, so a commit the session
pushed is not reported as lost. Only a remote the fetcher already models, or
one the host's copy of the repository names with the same URL, is refreshed.
A remote the session added is never fetched with the user's credentials; its
remote‑tracking refs are used as they are, and the finding says so. The
refresh waits at most `sandbox.discard.review-fetch-timeout` (default 20 s).
When it fails or times out, the review uses the state as last fetched and
shows its age. A failure never shrinks a finding: a commit whose state is
unknown counts as lost.

**Objects partly on the host.** A repository may borrow objects from outside
the discard branch: `objects/info/alternates` pointing at a host directory
(a shared clone cache, a workspace repository), or a partial clone whose
missing objects are on its promisor remote. The review reads them where they
are and never fetches a missing object. New objects the session wrote went
to the repository's own object directory, which is on the discard branch, so
they are what the review protects. An alternate that is itself on a discard
branch is reviewed as its own repository. An export that needs an object
that is missing locally fails for that repository and says which object.

**What the review shows.** One entry per repository: its path, its remotes
(URLs without user info), and the findings above. A repository with no
finding is listed as "nothing to lose" and needs no action. The review is
part of the end‑of‑session review of out‑of‑workspace changes, so the
supervising agent sees it with the rest. The session's agent can also see it
at any time while it runs, with `ah session discard-review`, which takes no
argument inside a session. It is computed afresh at every call. The agent
is not notified while it works, for example when it first commits in a
repository outside the workspace: the review is on demand, and at the
session's end. No watcher runs during the session.

**The three outcomes.** Each entry with a finding is resolved by one of:

- **Push.** The agent pushes, from inside the session, to the real remote.
  The session's network rules apply (§5): a push the egress policy refuses
  fails as any other connection would. The review then recomputes the entry.
  A push is resolved when the entry has no lost commits left.
- **Export.** `ah session discard-review export <repo>` writes, to the
  session's export directory:
  - `<id>.bundle`: a `git bundle` of every local ref with lost commits,
    `--not` the refs that already hold the rest (above);
  - `<id>.uncommitted.patch`: `git diff --binary HEAD`, when there are
    staged or unstaged changes;
  - `<id>.untracked.tar`: the untracked files, when there are any;
  - `<id>.json`: the repository's path, remotes, refs, findings and the time.

  `<id>` is the first 16 hex digits of the SHA‑256 of the repository's
  path; the JSON file holds the path itself. The export directory is
  `<session state directory>/discard-exports/`. It is a designated writable
  host directory that Agent Harbor designates for its own operation (§3.1),
  bound at the same path in the sandbox and named by `AH_DISCARD_EXPORTS`.
  It is the only part of the session state directory the sandbox exposes.
  It outlives the sandbox and is removed with the session's record, or by
  `sandbox.discard.export-retention` (default 30 days). An export larger
  than `sandbox.discard.export-max-size` (default 2 GiB per session) fails
  and says so.

- **Acknowledge.** `ah session discard-review ack <repo> [--reason <text>]`
  records that the loss is accepted. The record holds the repository's path,
  the findings at that moment, who acknowledged (the session's agent, a
  supervising session by id, or the operator by user name), the reason and
  the time (UTC, RFC 3339). An acknowledgement covers the findings it
  records. A later write that changes them reopens the entry.

Who may resolve: the session's own agent while the session runs; after it,
the supervising agent or the operator. Push needs a running session. After
the session ends, an exported bundle can be pushed from any clone.

**When the session ends with entries unresolved.** The session ends as it
would without the review. Its agent is not kept alive and no prompt waits on
it. Then:

1. The sandbox exports every unresolved entry, as if by `export`, before it
   tears down. This takes at most `sandbox.discard.review-export-timeout`
   (default 5 min). The entries are recorded as exported automatically, and
   the supervising agent, or the operator when there is none, is notified.
   The discard branches are then destroyed.
2. When an export fails (size, space, a missing object, the timeout), the
   branch that holds the repository is kept for up to
   `sandbox.discard.review-hold` (default 24 h). The session shows "discard
   pending review" and names each entry. On Linux, an overlay's upper layer
   is in the sandbox's private memory, so keeping it keeps one process
   holding the mount namespace. A ZFS or Btrfs branch is kept as it is.
   Within the hold, the supervising agent or the operator resolves the entry
   from the kept branch. When the hold ends, the branch is destroyed and the
   loss is recorded with the findings.

Pausing a session does not trigger the review: a session paused and resumed
in the same sandbox keeps its branches (§3.1). A crash leaves no sandbox to
run the reads in. Before the orphan reclaim destroys a surviving ZFS or
Btrfs branch, it lists the repositories on it in the reclaim log. An overlay
in memory is already gone, and the log says that its contents were not
reviewed.

**REST sandbox jobs.** There is no review. §3.1 says nothing on a job's
discard branches is ever read back, and this section does not change that. A
job that needs its commits pushes them, or writes them to a designated
writable directory, before it ends. The launch log already names Git
metadata outside the workspace (Linux §5.5).

**Non‑goals.**

- Merging anything from a discard branch into the host. Push and export are
  the only ways out. When the end‑of‑session review of out‑of‑workspace
  changes ([Agent Safety Prompts](../Agent-Safety-Prompts.md), milestone S6)
  lets the supervising agent "keep" a change, keeping means exporting it as
  above; it never merges the change into the host.
- Knowing whether pushed work landed upstream (a merged pull request). The
  review knows only what Git sees, as the fetcher does.
- Pushing on the agent's behalf. The review never pushes.
- Fetching a remote the session added, or any remote with credentials the
  session was not given.
- Version control systems other than Git. A Jujutsu repository colocated
  with Git is reviewed as a Git repository only.
- Out‑of‑band object stores (Git LFS objects, annexed content). They are
  reported when present and not exported.
- Changes outside Git repositories. The end‑of‑session review covers them.

### 4) Process & debugging

- **Process isolation** so tools see only session processes in commands like `ps` and `kill`.
- **Debugging supported**: allow tracing/inspection **within the sandbox** only; This is enabled by default, but a configuration option might disable it.

### 5) Networking

- **Isolated networking** to avoid port clashes and cross‑tenant visibility.
- **Egress on in the default sandbox, off where a policy says so.** The built‑in `local` profile, which a session gets when nothing selects another, reaches the internet ([the operator's decision of 2026-12-04](../Sandbox-Profiles.md#the-default-sandbox-has-the-internet-on); ☐ the code still has it off). `--allow-network no` or `allow-network = false` turns it off. A profile of kind `local` that neither sets `network` nor inherits it has none, `default-tight` has none either, and the third‑party floor allows brokered egress only.
- **No inbound** unless explicitly configured.

### 6) Resource governance

- Enforce **CPU/memory/pids/IO** limits on a per‑session basis to contain runaway builds/tests.

### 7) Nested Virtualization

- Allow launching **containers** and **VMs** _inside_ the session without exposing host control sockets or excessive devices; We provide separate configuration options for each.

### 8) Privilege model

- Prefer **no‑sudo startup**; any privileged steps happen in a short‑lived helper that drops privileges immediately.
- Drop **capabilities**/elevations for workloads; keep the supervisor **outside** the sandboxed context.

### 9) Platform integrations

- Safe package installation mechanisms (e.g., daemon‑mediated installers such as the ones used in Nix and Spack) may be **allowed** when they do not compromise host integrity.
- Opt‑in bindings for developer agents (SSH/GPG), GUIs, or IDE integrations.
- **Deterministic teardown** that removes mounts, processes, and limits.

---

## Acceptance criteria (applies to any chosen strategy)

- Launch/teardown completes in seconds; leaves no host residue.
- Default policy prevents writes outside approved locations; **no secrets readable** without explicit approval. `[status:approved]` Under §3.1: no write outside the workspace and the designated writable host directories reaches the host, and a write the host would allow succeeds in the sandbox.
- Debugging of in‑session processes works; host processes remain invisible/inaccessible.
- The tooling documents whether a profile allows internet egress and container/VM support. Opening either in a profile that has it closed is a **conscious, explicit action**.
- Clear test matrix validating isolation (process, filesystem, network) and resource limits.
- All sandbox behaviors are configurable via user/project/org configuration files, with CLI flags providing per-session overrides (see [Configuration](../Configuration.md#sandbox-configuration) for details).

---

## Implementation

- [`crates/ah-sandbox`](../../crates/ah-sandbox): Cross-platform path classification, policy builder, and provider traits.
- [`crates/sandbox-core`](../../crates/sandbox-core): Linux sandboxing implementation (native namespaces, mounts, cgroups, seccomp), including the session sandboxes delegated agent sessions run in.
- [`crates/ah-sandbox-macos`](../../crates/ah-sandbox-macos): macOS Seatbelt sandboxing implementation.
- [`crates/ah-sandbox-windows`](../../crates/ah-sandbox-windows): Windows AppContainer, Job Object, and token sandboxing implementation.
- [`crates/ah-cli/src/sandbox.rs`](../../crates/ah-cli/src/sandbox.rs): `ah sandbox` command implementation.

## Key Integration Tests

- [`crates/ah-cli/tests/sandbox_path_classes.rs`](../../crates/ah-cli/tests/sandbox_path_classes.rs): Validates path policy classification invariants across platforms.
- [`crates/ah-sandbox-windows-e2e-tests/tests/smoke_tests.rs`](../../crates/ah-sandbox-windows-e2e-tests/tests/smoke_tests.rs): Validates Windows sandboxing execution.
- [`crates/ah-cli/tests/sandbox_workspace_agentharborfs.rs`](../../crates/ah-cli/tests/sandbox_workspace_agentharborfs.rs): Validates Linux/macOS workspace isolation.
