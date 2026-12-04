<!-- cspell:words runquota -->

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

Each consequence below is a requirement. The detailed designs are proposed
separately, and change the documents linked here when approved.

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
- **Dynamic read allow‑list (default)**: first access to a non‑allowed path **blocks** until the develop interactively approves or denies the access; Access can be granted without restarting the sandbox session. The developer choice can be saved in a user, project or company configuration file.
- **Relaxed model with blacklists (opt-in):** read‑only view with a configurable **blacklist** for sensitive directories and a configurable set of writable overlays; no interactive gating. We provide reasonable defaults for both lists.

`[status:proposed]` The "read‑only baseline" and "read‑only view" above
change under §3.1 when it is approved: a path the launching user can write
stays writable in the sandbox, and only where its writes land changes.

### 3.1) The sandbox never blocks development progress `[status:proposed]`

> Proposed 2026-12-04, from the operator's direction of the same day. Not yet
> approved.

The operator's words: "The agent harbor sandbox is designed to never block
development progress. This is achieved by creating the illusion that the
development session can write everywhere where the user launching the
sandbox can write. For the paths outside of the workspace and the explicitly
designated writable host directories (configured by the user launching the
sandbox or by agent harbor itself), writes go to a created file system branch
that will be discarded. This requires all datasets currently mounted within
the filesystem and writable to the user to be snapshotted and branched on
startup if zfs or btrfs branches are being used."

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

### 4) Process & debugging

- **Process isolation** so tools see only session processes in commands like `ps` and `kill`.
- **Debugging supported**: allow tracing/inspection **within the sandbox** only; This is enabled by default, but a configuration option might disable it.

### 5) Networking

- **Isolated networking** to avoid port clashes and cross‑tenant visibility.
- **Egress off by default** (policy‑controlled) with simple **opt‑in** to enable; **no inbound** unless explicitly configured.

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
- Default policy prevents writes outside approved locations; **no secrets readable** without explicit approval. `[status:proposed]` Under §3.1: no write outside the workspace and the designated writable host directories reaches the host, and a write the host would allow succeeds in the sandbox.
- Debugging of in‑session processes works; host processes remain invisible/inaccessible.
- Enabling internet egress or container/VM support is a **conscious, explicit action** documented by the tooling.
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
