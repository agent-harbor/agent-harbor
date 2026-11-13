# Local Sandboxing on macOS

<!-- cspell:ignore MACSB -->

## Implementation Status

- Status: Implemented (`✓`)
- Seatbelt SBPL Profile Generator: `✓` ([`crates/ah-sandbox-macos/src/lib.rs`](../../crates/ah-sandbox-macos/src/lib.rs))
- Path Policy Compiler: `✓` ([`crates/ah-sandbox/src/path_policy_builder.rs`](../../crates/ah-sandbox/src/path_policy_builder.rs))
- CLI Interface (`ah sandbox`): `✓` ([`crates/ah-cli/src/sandbox.rs`](../../crates/ah-cli/src/sandbox.rs), [`specs/CLI/sandbox.md`](../CLI/sandbox.md))
- AgentHarborFS FSKit / Interpose Mounts: `✓` ([`crates/agentharborfs-fskit-host`](../../crates/agentharborfs-fskit-host))
- Private temporary directory per launch (MACSB-AREQ1): `☐` not implemented yet

---

## Authoritative Requirements

Namespace `MACSB`.

### MACSB-AREQ1: Each sandboxed launch has a private temporary directory `[status:approved]`

☐ Not implemented yet. Operator decision of 2026-11-11, taking option (b) of
"Decision needed (2026-11-08)", item 2, in
`issues/2026-10-22-on-macos-a-default-sandboxed-ah-claude-fails-with-eperm-and-the-event-monitor-cannot-read-its-session.org`.

Under the macOS default sandbox (`ah <agent>` and `ah sandbox`, Seatbelt
approach 2 and the chroot approach alike), every launch gets a temporary
directory of its own, and `TMPDIR`, `TMP` and `TEMP` in the workload's
environment name it. The sandbox profile grants the workload writes there.
No other launch, sandboxed or not, sees the directory or its entries, and the
workload's temporary files do not depend on the temporary directory of the
process that launched it. The directory goes away with the launch.

Rationale: the launching process's `$TMPDIR` is arbitrary (the test suite on
macOS uses `/Users/Shared/.aht-<hash>/run-<pid>`), so a profile that granted it
would grant whatever a user's `TMPDIR` happens to be, and one that did not
left the workload unable to write its temporary files. A private directory
per launch is what the Linux sandbox (private `/tmp`,
[Local-Sandboxing-on-Linux.md](Local-Sandboxing-on-Linux.md)) and the Windows
sandbox (the session's temporary directory,
[Local-Sandboxing-on-Windows.md](Local-Sandboxing-on-Windows.md)) already
give, and it is where the request capture wrapper keeps its own files
([LLM-Request-Capture.md](../LLM-Request-Capture.md), LRC-AREQ6).

Observed when it holds: two concurrent sandboxed launches each report a
different `TMPDIR`; a file one creates there is absent from the other's and
from the host's view while both run; a default sandboxed `ah claude` launch
whose parent `TMPDIR` lies outside `/tmp`, `/private/tmp` and `/var/folders`
writes its temporary files without a Seatbelt `deny(1) file-write*`; and
nothing of the directory remains after the launch exits.

Today (read from `crates/ah-cli/src/sandbox.rs`, `SandboxCommand::run`, macOS
arm) the launch creates `.ah-tmp-<pid>` in the working directory, or in the
AgentHarborFS backstore under the interpose transport, and points the three
variables at it. Under an in-place working copy that directory is in the
host workspace, visible to every host process, and the profile also grants
writes to the shared system temporary roots (`/tmp`, `/private/tmp`,
`/var/folders`).

---

## 1) Scope & goals (macOS‑specific)

- Provide a developer‑illusion environment on macOS: familiar paths, tools, and configs; host build caches usable in place.

- Maintain a hardened posture with no publicly known escape paths (defense‑in‑depth across AgentHarborFS, chroot, Seatbelt, and Endpoint Security).

- Default to a dynamic read allow‑list for filesystem access (block‑until‑approved); offer a static RO/overlay mode for trusted sessions.

- Debugging enabled for in‑sandbox processes; configurable to disable.

- Internet egress disabled by default; opt‑in enablement; no inbound unless explicitly configured.

— macOS mechanisms —

- Filesystem isolation: FSKit‑backed AgentHarborFS overlay with per‑process branch binding, chroot into the AgentHarborFS root, and Seatbelt (SBPL) profile applied.

- Dynamic policy: Endpoint Security (ES) authorization for filesystem opens/execs, signals/trace (debug), and outbound network connects.

- Networking isolation options for localhost semantics (see section 7): fail with error, rewrite to alternative loopback device, or rewrite to alternative port.

---

## 2) Security & threat model

- Threat: potentially hostile tooling/code (from an AI agent or dependencies) attempting to exfiltrate secrets, modify the host, or interfere with other tenants.

- Objective: prevent writes outside approved locations; prevent reads of sensitive data without explicit approval; prevent process and network visibility/collision with the host.

- Defense‑in‑depth: AgentHarborFS (view and write policy), chroot (path confinement), Seatbelt (deny‑by‑default capability surface), and ES (dynamic gating + auditing).

---

## 3) macOS prerequisites

- macOS 12+ recommended (Big Sur+ supported) with current security patches.

- Endpoint Security client entitlement (system extension) approved on the machine; extension runs as root and is enabled by the user.

- Container/host app for system extension activation; Full Disk Access granted to enable comprehensive file event visibility.

- Code signing and hardened runtime as required by Apple for system extensions; development provisioning profiles during development.

- FSKit host app + filesystem extension installed (for AgentHarborFS mount control), or equivalent mechanism to mount AgentHarborFS.

---

## 4) Isolation requirements (process view)

macOS has no PID namespaces; unlike Linux, there is no kernel primitive that makes host processes invisible to a sandboxed process. Process isolation is therefore achieved through a combination of three layers:

### 4.1 Interpose library for process APIs (primary isolation mechanism)

The same `DYLD_INSERT_LIBRARIES` injection used for filesystem and network hooks also interposes process enumeration and manipulation APIs. This is the primary mechanism that gives sandboxed processes a Linux‑like view where only same‑session processes are visible.

The interpose shim maintains the session's **cohort PID set** (received from the supervisor and kept current via a shared‑memory region or Unix socket updates). Interposed APIs:

- **Process enumeration**: `sysctl(CTL_KERN, KERN_PROC, ...)`, `proc_listpids`, `proc_listallpids`, `proc_pidinfo` — results are filtered to return only PIDs in the session cohort. Host processes are invisible.
- **Signal delivery**: `kill`, `killpg` — signals targeting PIDs outside the cohort are denied with `ESRCH` (as if the process does not exist), matching Linux PID namespace semantics.
- **Process inspection**: `proc_pidpath`, `proc_name`, `proc_pidfdinfo` — return results only for cohort PIDs; non‑cohort lookups return `ESRCH`.
- **Wait/reap**: `waitpid`, `wait4` — naturally scoped to child processes; no interposition needed.
- **Task ports**: `task_for_pid`, `task_name_for_pid` — denied for non‑cohort targets (complementing ES enforcement below).

The shim follows the same critical invariant as the filesystem hooks: **never fall back to unhooked syscalls**. If the cohort set is unavailable, interposed calls fail with an error rather than returning unfiltered results.

### 4.2 EndpointSecurity authorization (enforcement backstop)

ES provides a kernel‑level backstop that cannot be bypassed even if the interpose library is circumvented (e.g., by statically linked binaries or direct syscall invocation):

- `AUTH_SIGNAL`: signals from inside→outside are denied; same‑cohort signals are allowed.
- `AUTH_TRACE` / `AUTH_GET_TASK`: debug/trace attach is denied for cross‑boundary targets; same‑cohort allowed when debug mode is enabled.

The supervisor maintains a cohort/session registry to classify processes (inside vs outside) for ES policy decisions.

### 4.3 Seatbelt profile (defense‑in‑depth)

The Seatbelt (SBPL) profile restricts `process‑info*` and task access operations as an additional layer. This provides coarse‑grained restriction even before ES or the interpose library act.

---

## 5) Filesystem policy requirements

### 5.1 Baseline

- Present the host filesystem at its usual locations to preserve developer muscle memory, overlaid by AgentHarborFS.

- Flip the majority of the tree to read‑only within the AgentHarborFS/seatbelt view; writable carve‑outs provided explicitly.

- Writable areas:
  - Project working directory/ies.
  - Language/tool caches (e.g., `$CARGO_HOME`, `$GOCACHE`, `$PIP_CACHE_DIR`, `$HOME/.cache/sandbox/*`).
  - Additional team/project‑specific paths as required.

### 5.2 Secrets & sensitive paths

- Default‑deny access to sensitive locations (e.g., `$HOME/.ssh`, `$HOME/.gnupg`, cloud credential dirs, keychains). Access only via explicit approval.
- Agent Harbor's own sensitive state is hidden in every profile and cannot be un-hidden: the daemon and CLI databases (`daemon.sqlite`, `state.db` and their `-wal`/`-shm`/`-journal` files), the key files (`chat-history.master.key`, `sandbox-capability.key`), `recordings/`, the credential `vault/` and the connector proposal directory `connector-proposals/` (the approver credential) ([Sensitive-Data-Sources.md § Session availability](../Sensitive-Data-Sources.md#session-availability-three-conditions-all-required); the path set is [`ah_domain_types::agent_harbor_state`](../../crates/ah-domain-types/src/agent_harbor_state.rs)). The set names entries, not Agent Harbor's directories, so the daemon socket under `$AH_HOME` stays reachable. A read-write carve-out nested strictly inside a hidden path (the session's own `recordings/<session>/artifacts`) stays reachable. On macOS (Seatbelt, approach 2) each path becomes a `(deny file-read* (subpath …))` rule, which also covers entries created after launch; the profile builder re-allows a write subpath nested inside a denied path after the denies (`ah_sandbox_macos::write_subpaths_reopened_after_denies`).
- The local stores of the mail and chat clients (the Slack, Discord, Telegram Desktop, Signal and WhatsApp desktop apps, Apple Messages and Apple Mail, Outlook, Thunderbird, Evolution and the other clients [`ah_domain_types::client_stores`](../../crates/ah-domain-types/src/client_stores.rs) lists) belong to the same set since SDS9 and are hidden the same way, so the history those clients hold reaches a session only through the daemon's history adapters ([Sensitive-Data-Sources.md § History adapters as implemented (SDS9)](../Sensitive-Data-Sources.md#history-adapters-as-implemented-sds9)).

- **Sensitive Path Blacklist Floor**: Even when relaxed read access is configured (e.g. `sandbox.mode = "static"`, where non-blacklisted files are readable without interactive gating), sensitive credential directories remain blocked by default via `sandbox.blacklist-paths`. This includes `~/.ssh`, `~/.gnupg`, `~/.aws`, `~/Library/Keychains`, and cloud credential caches, matching the cross-platform path classification standard ([`Agent-Harbor-Sandboxing-Strategies.md`](Agent-Harbor-Sandboxing-Strategies.md) §5.2) and [`crates/ah-sandbox/src/path_policy_builder.rs`](../../crates/ah-sandbox/src/path_policy_builder.rs).

### 5.3 Dynamic read allow‑list (default mode)

- First access to a non‑allowed path blocks via ES AUTH_OPEN/AUTH_EXEC; supervisor prompts the human to approve/deny.

- Approval takes effect without restarting the target process; denial returns `EACCES/EPERM`.

- Approvals can persist at user / project / organization scopes with TTL and deterministic precedence per the unified configuration model in [Configuration.md](../Configuration.md).

### 5.4 Static RO/overlay mode (opt‑in)

- Provide a read‑only view with a configurable blacklist of sensitive directories and a configurable set of writable overlays.

- No interactive gating; intended for trusted or non‑interactive sessions.

---

## 6) Process & debugging requirements

- Debugging enabled by default, confined to in‑sandbox processes only (same cohort). Optional `--no-debug` disables it.

- Process isolation enforcement is layered as described in section 4: interpose library filters process enumeration and signals, ES provides a kernel‑level backstop for signals and debug attach, and Seatbelt adds defense‑in‑depth.

- The interpose library ensures `ps`, `top`, and similar tools see only in‑session processes; `kill` of out‑of‑session PIDs fails with `ESRCH`. ES ensures that even processes bypassing the interpose library cannot send signals or attach debuggers across the boundary.

---

## 7) Networking requirements and localhost strategies

### 7.1 Baseline networking policy

- Default: loopback only; no egress and no inbound.

- Opt‑in egress: allow outbound network (still default‑deny via ES with approvals and caching). No inbound unless explicitly configured.

- ES subscriptions: AUTH_SOCKET_CONNECT (outbound) and AUTH_SOCKET_BIND (listening/bind).

### 7.2 Localhost isolation strategies

- Strategy A — Fail with error (policy‑enforced):
  - Each sandbox session is assigned a listening port range on startup.
  - Environment exposes `LISTENING_BASE_PORT` (and optionally `LISTENING_PORT_COUNT`).
  - Optionally restrict listening to a specific loopback device exposed via `LISTENING_LOOPBACK_DEVICE` (e.g., `127.0.0.2`).
  - On `bind(2)` events outside the allowed port window or on disallowed loopback devices, ES denies the operation and the supervisor surfaces a concise error to the agent (and audit log). No rewrite occurs.

- Strategy B — Rewrite to alternative loopback device (dynamic loader injection via environment):
  - The launcher sets an environment variable to preload a small interpose library for `bind()` and `connect()`.
  - When programs attempt to listen on or connect to localhost, the interposed library rewrites the destination to the configured device (e.g., `127.0.0.2`).
  - The target device is provided via `LISTENING_LOOPBACK_DEVICE`; the library reads this on process start.
  - ES remains subscribed for defense‑in‑depth and auditing; localhost rewrites continue to satisfy policy without prompting.

- Strategy C — Rewrite to alternative port (dynamic port mapping):
  - The same injected library interposes `bind()`/`connect()` and consults a sandbox‑managed port map to rewrite to an alternative port.
  - The sandbox runtime maintains a shared memory file with `{original_port → mapped_port}` entries; the interposed library reads this mapping on demand.
  - The supervisor/launcher assigns and manages the port map per session (aligned with the session’s allocated port window). ES audits outcomes.

Notes:

- Strategies B/C are mutually exclusive with A; they can be toggled via CLI/config.
- Loopback device aliases (e.g., `lo0` alias `127.0.0.2`) must be preconfigured by the launcher when device‑based isolation is enabled.
- For outbound non‑localhost traffic, ES default‑deny with user approvals (domain/IP caching) still applies when egress is enabled.

---

## 8) Package manager integration (Nix and others)

- For multi‑user Nix setups, bind `/nix/store` read‑only and the nix‑daemon socket into the sandbox; allow egress to substituters only when egress is enabled.

- Installing additional packages during a session must not risk store integrity; prefer daemon‑mediated, content‑addressed stores.

---

## 9) Nested virtualization (optional capability)

- Containers inside the sandbox: allowed via explicit toggle; never expose host control sockets; pre‑allow storage directories.

- VMs inside the sandbox: allowed via explicit toggle; prefer user‑mode networking; exposing hardware acceleration is opt‑in and called out explicitly.

---

## 10) Privilege model & hardening

### 10.0 Privilege requirements and daemon architecture

#### Chroot privilege requirements

- The `chroot(2)` system call requires `root` privileges on macOS. This affects both the AgentHarborFS interpose and FSKit-based isolation strategies.

- **AgentHarborFS interpose**: Does not strictly require chroot because the interpose library can rewrite all file accesses of the sandboxed process via DYLD injection. However, chroot provides defense-in-depth by ensuring path namespace isolation even if the interpose library is bypassed.

- **FSKit-based isolation**: Requires chroot because the overlay filesystem must be mounted in a directory different from the original paths. The FSKit mount presents the overlaid view at a specific mount point, and chroot is necessary to make this view appear at `/` for the sandboxed process.

#### Privileged daemon approach

To avoid requiring `sudo` for every sandbox invocation, Agent Harbor uses a privileged daemon architecture:

- **Daemon lifecycle**: A long-lived daemon (`ah-fs-snapshots-daemon`) runs as `root` and listens on a Unix domain socket (typically `~/Library/Caches/agent-harbor/run/ah-fs-snapshots-daemon.sock`).

- **Developer setup**: One-time passwordless `sudo` configuration via `/etc/sudoers.d/agent-harbor-dev` grants permission to start/stop the daemon and kill its processes. This enables rapid iteration without password prompts during development.

- **Session creation flow**:
  1. User's CLI process (non-privileged) sends a launch request to the daemon via the Unix socket.
  2. Daemon (running as `root`) performs privileged operations:
     - Creates the chroot environment (mirrors workspace paths, sandbox-tools binaries, interpose socket).
     - Calls `chroot(2)` to enter the isolated namespace.
     - Drops privileges via `setuid(2)`/`setgid(2)` to the requesting user's UID/GID.
     - Applies the Seatbelt SBPL profile.
     - Executes the workload via `exec(2)`.
  3. Daemon manages PTY forwarding, session socket multiplexing, and cleanup.

- **PTY forwarding**: The CLI creates a PTY pair and sends the slave file descriptor to the daemon via `SCM_RIGHTS` ancillary data over the Unix socket. The daemon uses the slave FD as the workload's stdio, while the CLI retains the master FD for terminal I/O forwarding.

- **Session isolation**: Each sandbox session operates in its own chroot environment with isolated filesystem view, process tree, and resource limits. The daemon tracks active sessions for cleanup and graceful shutdown.

#### FSKit mount privilege considerations

- **Mount creation responsibility**: FSKit filesystem creation and branch binding do **not** require `root` privileges. The **user-space CLI process** creates the FSKit volume and binds a per-process branch via the FSKit host app and XPC control plane. This minimizes privileged operations in the daemon.

- **Daemon handoff flow**: The CLI creates the FSKit branch, then passes the mount point path to the daemon via the launch request. The daemon receives the mount point path, chroots to it, drops privileges via `setuid(2)`/`setgid(2)`, applies Seatbelt, and execs the workload.

- **File ownership**: Files created within the FSKit overlay are automatically owned by the user because the workload runs with the user's UID/GID after privilege drop. The daemon never creates files as `root` within the overlay—only the workload (running as the user) creates files.

- **Chroot + FSKit integration summary**: CLI creates FSKit branch → CLI sends mount point path to daemon → Daemon chroots to mount point → Daemon drops privileges → Daemon applies Seatbelt → Daemon execs workload. This ensures the workload runs as the user while benefiting from the isolated filesystem view, and the daemon performs minimal work (chroot + privilege drop + Seatbelt + exec).

#### Privilege separation summary

- Prefer no‑sudo startup for the developer workflow; privileged steps are performed by the daemon which drops privileges immediately after chroot and before workload execution.

- Seatbelt profile is applied after chroot and privilege drop, before `exec(2)` of the workload.

- ES extension (when deployed) enforces dynamic policy and is resilient to supervisor faults (failsafe default‑deny with audit).

### 10.1 Executable mmap policy

- Default: `file-map-executable` is allowed for all processes to maximize compatibility with common developer tools that rely on `mmap` for I/O (e.g., `cat`, language runtimes, debuggers). This keeps the current mac sandbox behavior unchanged.

- Configurable policy flag (CLI and config file): `--mmap-exec-policy <mode>` with modes:
  - `allow` (default) — allow executable mmaps globally.
  - `deny-with-allowlist` — deny by default and permit only executables on the allowlist to request executable mmaps.
  - `deny` — deny executable mmaps entirely (fails fast with `EPERM/EACCES`).

- Allowlist model (used when policy is `deny-with-allowlist`):
  - List entries are paths to executables or code-signed identifiers. The launcher resolves the running binary and matches it against the list before inserting `file-map-executable` rules.
  - Separate lists may be provided per organization/project/user scope, following the existing policy precedence; effective list is the union of active scopes.
  - Seatbelt rules remain narrow even in allowlist mode: only the matched executable’s location (and its adjacent `.dylib` directory) is granted `file-map-executable`; no blanket write+exec is implied.

- Non-executable mmaps (`file-map` / data pages) continue to follow the filesystem read/write policy; this section governs only executable mappings.

- Rationale: keeping `allow` as the default avoids breaking standard UNIX tools on macOS, while `deny-with-allowlist` and `deny` give teams a hardened posture when running untrusted agent workloads or CI jobs.

---

## 11) Resource governance & quotas (macOS)

- Apply per‑session governance using a combination of:
  - POSIX resource limits for file descriptors, core size, and address space.
  - CPU throttling via process priority/QoS adjustments and periodic supervision.
  - Memory pressure monitoring with soft/hard thresholds; supervisor can terminate on breach.
  - Optional I/O throttling via controlled access to heavy I/O paths (AgentHarborFS policy) and back‑pressure in the supervisor.

- Expose live metrics to the supervisor for observability.

---

## 12) Policy, supervisor & audit

- Supervisor mediates approvals, maintains policy stores (org → project → user → session) with deterministic precedence, and writes an append‑only audit log.

- Directory‑granularity prompt coalescing; LRU caches with TTL to minimize prompt noise.

- Non‑interactive mode defaults to deny.

---

## 13) CLI & configuration defaults (macOS)

```
ah sandbox [OPTIONS] -- CMD [ARGS...]

DESCRIPTION: Launch a macOS sandboxed session (AgentHarborFS + chroot + Seatbelt + ES) and run CMD.

OPTIONS:
  --mode <dynamic|static>          Dynamic approvals (default) or static RO/overlay mode
  --no-debug                       Disable in‑sandbox debugging/attach
  --allow-network                  Enable outbound network (still policy‑gated)
  --network-strategy <strategy>    Localhost strategy: fail|rewire-device|rewire-port
  --listening-base-port <port>     Start of the allowed listening port window
  --listening-port-count <n>       Size of the listening port window (optional)
  --listening-loopback <ip>        Allowed loopback device (e.g., 127.0.0.2)
  --rw <PATH>...                   Additional read‑write paths
  --overlay <PATH>...              Paths made writable via overlay
  --blacklist <PATH>...            Sensitive directories hidden in static mode

ARGUMENTS:
  -- CMD [ARGS...]                 Command and arguments to run in the sandbox
```

Environment exposed to the workload:

- `LISTENING_BASE_PORT` and optional `LISTENING_PORT_COUNT` (when a port window is configured).

- `LISTENING_LOOPBACK_DEVICE` (when device‑based isolation is active).

Lifecycle of the launching process: without the daemon, `ah sandbox` applies
the Seatbelt profile and `exec`s the workload over its own process. When the
workspace it prepared is a Git worktree the launch owns (`--fs-snapshots git`),
that process is the worktree's only owner, so it does not `exec`: it runs the
workload as a child under the same profile (`sandbox-exec -p`, the same SBPL
the in-process launcher applies), forwards `SIGHUP`/`SIGTERM` to it, waits
for it, removes the worktree, and reports a failed workload in its own exit
status (non-zero, as the Linux launch reports it). `ah sandbox` removes a
launch-owned Git worktree on every exit of the command, a failure after the
preparation included
([FS-Snapshots-Overview.md § Operational Notes](../FS-Snapshots/FS-Snapshots-Overview.md),
[Git-Based-Snapshots.md § Launch-owned worktrees](../FS-Snapshots/Git-Based-Snapshots.md)).

---

## 14) Acceptance criteria (macOS)

- Filesystem policy verified: writes outside approved areas fail; secrets unreadable without approval; dynamic gating blocks/unblocks correctly; static mode honors blacklists/overlays.

- Process isolation verified: inside→outside signals denied; same‑cohort signals allowed; debug attach limited to in‑sandbox when enabled.

- Networking isolation verified:
  - Default: no egress; localhost only.
  - Strategy A: `bind()` outside the assigned port window or on disallowed device is denied with a clear error; audit recorded.
  - Strategy B: localhost binds/connects are rewritten to the configured loopback device; applications operate normally; audit records the rewritten destination.
  - Strategy C: binds/connects are rewritten per port map; connections succeed on remapped ports; audit records mapping.

- CLI E2E: run, approve, deny, persist; teardown leaves no residue (mounts, processes, and limits removed deterministically).

---

## 15) Design & mechanics — architecture

Components

- CLI (Rust, user process): Parses configuration, creates PTY pair for interactive sessions, sends launch requests to the privileged daemon, and forwards terminal I/O via the PTY master FD and session socket.

- Privileged daemon (`ah-fs-snapshots-daemon`, runs as `root`): Receives launch requests via Unix domain socket; performs chroot, privilege drop (`setuid`/`setgid`), Seatbelt application, and workload execution. Manages PTY slave FD forwarding (received via `SCM_RIGHTS`), session socket multiplexing, and cleanup of chroot environments.

- FSKit host app + filesystem extension: Provides AgentHarborFS overlay with per‑process branch binding and XPC control. (Future milestone: not yet integrated with daemon.)

- Endpoint Security system extension: Subscribes to AUTH_OPEN, AUTH_EXEC, AUTH_SIGNAL, AUTH_TRACE/GET_TASK, AUTH_SOCKET_CONNECT, and AUTH_SOCKET_BIND; enforces policy and communicates with supervisor for approvals. (Future milestone: not yet implemented.)

- Supervisor (UI/daemon): Prompts the human, merges policy stores, maintains caches and audit logs, and manages the port mapping shared memory file for Strategy C. (Future milestone: basic functionality exists; ES integration pending.)

High‑level flow (current implementation with chroot + Seatbelt)

1. CLI parses config (defaults + project overrides), determines localhost strategy, and creates a PTY pair for interactive sessions.

2. CLI sends a launch request to the privileged daemon via Unix socket, including the PTY slave FD via `SCM_RIGHTS` ancillary data.

3. Daemon (as `root`) prepares the chroot environment: mirrors workspace paths, copies sandbox-tools binaries to `/bin` and `/usr/bin` within chroot, and mirrors the AgentHarborFS interpose socket.

4. Daemon calls `chroot(2)`, then drops privileges to the user's UID/GID via `setuid(2)`/`setgid(2)`.

5. Daemon applies the Seatbelt SBPL profile (deny by default, with explicit read/write/exec allowances and optional network restrictions).

6. Daemon execs the workload with the PTY slave FD as stdio.

7. CLI forwards terminal I/O: PTY master → session socket for output relay; stdin → PTY master for input forwarding. Session socket supports multiple followers for live monitoring.

8. On exit, the daemon sends the exit status via the session socket and cleans up the chroot environment in the background.

High‑level flow (future with FSKit + ES)

1. CLI parses config and determines localhost strategy.

2. CLI creates FSKit branch and binds it to a per-process mount via the FSKit host app and XPC control plane. This operation does not require `root` privileges.

3. CLI sends launch request to daemon, including the FSKit mount point path.

4. Daemon chroots to the FSKit mount point, drops privileges to user UID/GID via `setuid(2)`/`setgid(2)`, applies Seatbelt, sets env (including `LISTENING_*`), configures dynamic loader injection if needed, and execs the workload.

5. ES mediates gated operations; supervisor prompts and records decisions; caches reduce prompt volume.

6. Teardown: CLI unmounts FSKit volume, daemon cleans up chroot environment, processes terminated; audit preserved.

---

## 16) AgentHarborFS + Seatbelt integration

- AgentHarborFS presents a mostly read‑only view with explicit writable carve‑outs; per‑process branches ensure isolation across concurrent sessions.

- Launcher applies a minimal SBPL profile (deny by default) with filesystem allowances for AgentHarborFS paths and essential system operations; optional loopback‑only network when egress is disabled.

---

## 17) Dynamic read allow‑list — implementation (macOS)

- ES blocks the calling thread for AUTH_OPEN/EXEC.

- Path canonicalization is performed relative to the AgentHarborFS root to defeat symlink/`..` tricks.

- Supervisor consults merged policy and LRU caches; unknown paths prompt the user; allow/deny decisions unblock the thread.

- Directory‑granularity approvals coalesce prompts; kernel caching flags remain off in favor of user‑space caches.

---

## 18) Networking mechanics — ES + rewrite library

- ES enforcement:
  - Outbound: AUTH_SOCKET_CONNECT default‑deny (except loopback); approvals can persist by domain/IP with TTL; loopback auto‑allow.
  - Listening: AUTH_SOCKET_BIND policy enforces the session’s port window and (optionally) allowed loopback device.

- Rewrite library (when enabled):
  - Injected via the dynamic loader into all workload processes launched by the sandbox.
  - Interposes `bind()` and `connect()` to apply either device rewrites (Strategy B) or port rewrites (Strategy C).
  - Reads `LISTENING_LOOPBACK_DEVICE` and the session port map shared memory file; fails closed if the map is unavailable.
  - Ad‑hoc code signing acceptable for development; production uses hardened signing aligned with the launcher.

---

## 19) Port management

- The supervisor allocates a non‑overlapping port window per session; conflicts are prevented across concurrent sessions.

- For Strategy C, a per‑session port map is created and kept in shared memory backed by a file under the session state directory; updates are atomic.

- Collisions with host daemons are avoided by assigning windows from a reserved high‑port pool.

---

## 20) Supervisor protocol (events relevant to macOS)

Transport: UNIX domain socket; newline‑delimited JSON.

Messages (additions):

- `event.net_request { id, pid, exe, op: "connect|bind", addr, port, is_loopback }`

- `cmd.approve { id, scope: "once|project|user|org", persist: bool }`

- `cmd.deny { id }`

- `event.audit { id, decision, scope, ts }`

- `event.net_rewrite { pid, op, from: {addr,port}, to: {addr,port} }` (when B/C are enabled)

Timeouts yield default‑deny with a clear UI message; all decisions are audited.

---

## 21) Logging & telemetry

- Structured logs (JSON) for launcher, ES extension, and supervisor including session id, pid, op, path/addr, decision, latency.

- Metrics: ES decision rates, cache hit rates, prompt counts, resource usage; exposed to the CLI and UI.

---

## Implementation

- [`crates/ah-sandbox`](../../crates/ah-sandbox): Cross-platform path classification, policy builder, and provider traits.
- [`crates/ah-sandbox-macos`](../../crates/ah-sandbox-macos): macOS Seatbelt sandbox profile generation (`SbplBuilder`) and sandbox initialization FFI.
- [`crates/ah-cli/src/sandbox.rs`](../../crates/ah-cli/src/sandbox.rs): CLI entry point for `ah sandbox` on macOS.
- [`crates/agentharborfs-fskit-host`](../../crates/agentharborfs-fskit-host): Apple FSKit filesystem host provider on macOS 15.4+.

## Key Integration Tests

- [`crates/ah-cli/tests/sandbox_path_classes.rs`](../../crates/ah-cli/tests/sandbox_path_classes.rs): Asserts §5.2 path classification invariants (workspace CoW, overlay caches, read-only passthrough, blacklisted paths, drive-wide default-deny).
- [`crates/ah-cli/tests/sandbox_workspace_agentharborfs.rs`](../../crates/ah-cli/tests/sandbox_workspace_agentharborfs.rs): Tests macOS sandbox workspace isolation with AgentHarborFS and disable fallback.
