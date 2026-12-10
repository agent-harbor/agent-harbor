---
title: Configurable Sudo Broker
status: draft
last_updated: 2026-06-26
---

<!-- cspell:words initgroups runelevated -->

# Configurable Sudo Broker

## Implementation Status

- Status: Implemented (`✓`)
- Core Sudo Broker engine: `✓` ([`crates/ah-sudo-broker`](../../crates/ah-sudo-broker))
- Privileged execution integration: `✓` ([`crates/ah-fs-snapshots-daemon`](../../crates/ah-fs-snapshots-daemon))
- Reconciliation with the privileged-session prerequisites: `☐ Proposed, 2026-12-10`,
  awaiting the owner's approval
  ([Reconciliation](#reconciliation-with-the-privileged-session-prerequisites)).
  The recommended option withdraws the snapshot-daemon backend.

---

## Overview

The **Sudo Broker** lets an Agent Harbor session grant an agent _scoped,
auditable, on-the-fly_ access to privileged commands. Instead of either
forbidding `sudo` entirely (the safe-but-limiting default) or handing the
agent unrestricted root (dangerous), the broker interposes on every privileged
invocation the agent makes, checks it against policy, and — for anything not
pre-approved — surfaces a human approval request that reuses the **same
approval UX as the sandbox's dynamic filesystem-access requests**.

Two launch flags turn the broker on:

- `--allowed-sudo-commands <patterns>` — a static allowlist of privileged
  commands that may run without prompting (still audited).
- `--allow-dynamic-sudo` — the agent may _request_ additional privileged
  commands at runtime via `ah agent request-sudo`; each request blocks until a
  human approves or denies it.

Either flag (or the equivalent config keys) **arms the broker**. When armed,
the agent's environment is set up so that every `sudo` / `runas` / elevated
invocation is routed to the broker, and the agent's prompt is augmented to tell
it how to request privileges it does not yet have.

This document is the design spec. Implementation progress is tracked in
[Sudo-Broker.milestones.org](../../milestones/Sandboxing/Sudo-Broker.milestones.org).

## Goals

- Allow agents to run _specific_ privileged commands without granting blanket
  root.
- Make every privileged invocation **explicit, policy-checked, and audited**.
- Reuse the existing dynamic-access **approval plumbing** (request bus +
  notification routing + TUI/WebUI/REST surfaces) rather than building a second
  approval system.
- Reuse the existing **privileged-execution substrate**
  ([`ah-fs-snapshots-daemon`](Privileged-Daemon.md)) so that approved commands
  run from a privileged context while preserving the _illusion that the user is
  interacting with the process normally in the terminal where the agent
  launched it_ (stdio/PTY, signals, window-resize, exit status).
- Cover **all operating systems** and **all elevation mechanisms** an agent
  might reach for: POSIX `sudo`, macOS privileged execution, Windows 11
  `sudo`, `runas`, and `ShellExecute("runas")` UAC elevation.
- Be **bypass-resistant**: a primary PATH-based interception plus an
  interpose/preload fallback that catches absolute-path and API-level
  invocations.

## Non-Goals

- Replacing the host's authentication. The broker rides on the operating
  system's own credential model (sudoers / UAC); it never stores or transmits a
  reusable secret of its own.
- Sandboxing the _effects_ of an approved command. Once a privileged command is
  approved and runs, it runs with real privileges. The broker decides
  **whether** a command runs, not what it may touch afterward.
- Per-syscall mediation of a privileged process (that is the sandbox's job; the
  broker operates at the command-invocation boundary).

## Terminology

| Term                | Meaning                                                                                                                                      |
| ------------------- | -------------------------------------------------------------------------------------------------------------------------------------------- |
| **Broker**          | The per-session policy engine + transport that mediates privileged invocations.                                                              |
| **Arm / Armed**     | The broker holds (or can obtain via a privileged daemon) the credential needed to run approved commands without re-prompting for a password. |
| **Disarm**          | Drop the held credential (`sudo -k` / forget UAC consent) and stop accepting invocations.                                                    |
| **Allowlist**       | Static set of command patterns pre-approved at launch.                                                                                       |
| **Dynamic request** | A runtime request from the agent (`ah agent request-sudo`) for a command not on the allowlist.                                               |
| **Approval bus**    | The existing request/decision channel used for dynamic filesystem-access approvals.                                                          |
| **Shim**            | A `sudo`/`runas` stand-in placed early in the agent's `PATH` that forwards to the broker.                                                    |

## User Stories

### US-001: Pre-approved build dependency [status:proposed]

**As a** developer launching an agent to fix a build
**I want to** allow exactly `apt-get` and `npm` to run with sudo
**So that** the agent can install dependencies without me babysitting, and
cannot run any other privileged command.

```
ah claude --allowed-sudo-commands 'apt-get *, npm i -g *' "fix the build"
```

### US-002: On-the-fly privilege request [status:proposed]

**As a** developer who can't predict what the agent will need
**I want** the agent to _ask_ for privileged commands as it discovers it needs
them, and to approve them one at a time with full context (command + reason)
**So that** I stay in control while the agent stays unblocked.

```
ah claude --allow-dynamic-sudo "diagnose why docker won't start"
# → agent runs:  ah agent request-sudo --command 'systemctl restart docker' \
#                   --reason 'docker daemon is dead; restart to collect logs'
# → I see an approval dialog and click Approve (or Deny).
```

### US-003: Arm once, approve fast [status:proposed]

**As a** developer approving several requests in a session
**I want to** enter my password once, then approve subsequent requests with a
single click
**So that** repeated approvals aren't slowed by repeated password entry.

## Architecture

### Component map

```
                          ┌──────────────────────────────────────────┐
   agent process          │            Agent Harbor session          │
  ┌───────────────┐       │                                          │
  │ sudo / runas  │       │   ┌──────────────────────────────────┐   │
  │  (PATH shim)  │──────────▶│        Sudo Broker (ah-sudo-     │   │
  └───────────────┘  unix  │   │        broker)                   │   │
  ┌───────────────┐  socket │   │  ┌────────────────────────────┐ │   │
  │ /usr/bin/sudo │  + FDs  │   │  │  policy engine             │ │   │
  │  (interpose   │──────────▶│  │  - allowlist match         │ │   │
  │   fallback)   │       │   │  │  - dynamic-request gate    │ │   │
  └───────────────┘       │   │  │  - audit log               │ │   │
  ┌───────────────┐       │   │  └────────────┬───────────────┘ │   │
  │ ah agent      │       │   │               │ (not allowlisted)│   │
  │ request-sudo  │──────────▶│               ▼                  │   │
  └───────────────┘       │   │     ┌───────────────────┐        │   │
                          │   │     │  approval bus     │────────────────▶ TUI dialog
                          │   │     │ (SudoApprovalReq) │        │   │   WebUI inbox
                          │   │     └─────────┬─────────┘        │   │   REST endpoints
                          │   │               │ Decision         │   │
                          │   │               ▼                  │   │
                          │   │     ┌───────────────────┐        │   │
                          │   │     │ privileged exec   │        │   │
                          │   │     │ - root daemon, or │        │   │
                          │   │     │ - session sudo -v │        │   │
                          │   │     └───────────────────┘        │   │
                          │   └──────────────────────────────────┘   │
                          └──────────────────────────────────────────┘
```

### Trust boundary

The agent is **untrusted**. The broker, the approval surfaces, and the
privileged-execution backend are **trusted**. The broker never trusts the
agent's claim about _what_ a command is; it parses the actual argv it receives
over the socket (with peer-credential verification) and matches that against
policy. The PATH shim and interpose fallback exist precisely because an
untrusted agent could otherwise reach a different `sudo` than the one policy
expects.

### Reused subsystems

| Need                       | Reused component                                                                                                                                                                                         |
| -------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Approval request/decision  | `ah-sandbox-supervisor-proto`: `Decision`, `PolicyScope` (extended for sudo).                                                                                                                            |
| Surfacing approvals        | `ah-notification-routing` (TUI dialog, WebUI inbox, REST), same path as FS access.                                                                                                                       |
| Privileged execution + TTY | [`ah-fs-snapshots-daemon`](Privileged-Daemon.md) `LaunchAgentHarborFsSandbox` pattern: SCM_RIGHTS FD passing, PTY modes 1/2/3, session-socket signal/resize/exit relay, `SO_PEERCRED`/`getpeereid` auth. |
| Interception fallback      | `ah-command-trace-shim` passthrough exec-rewrite (`AH_CMDTRACE_*`).                                                                                                                                      |
| CLI flags + config         | `AgentStartArgs` / `CommonAgentFlags`, `ah-config-types::SandboxConfig`, the config precedence loader.                                                                                                   |
| Prompt augmentation        | The agent system-prompt/preamble assembly used for other feature toggles.                                                                                                                                |

## Enforcement model

The chosen model is **PATH shim primary + interception hardening** (see
milestone M1 and M7).

### Primary: PATH shim

At launch, when armed, the broker creates a private bin directory and writes
stand-ins named `sudo` (and on Windows `sudo.exe` / a `runas` shim), then
prepends that directory to the agent's `PATH`. Each stand-in forwards its argv,
cwd, and stdio file descriptors to the broker over a Unix domain socket
(named pipe on Windows). This is a faithful Rust port of the
operator's script prototype of the broker, generalized with real policy and
approval.

This is agent-agnostic (works regardless of how the agent shells out) and is
the same mechanism already used for the recorder passthrough shim.

### Hardening: interpose fallback

A PATH shim is defeated by an agent that invokes `/usr/bin/sudo` by absolute
path, or calls `ShellExecute(.., "runas", ..)` directly. The broker therefore
_also_ registers with the `ah-command-trace-shim` interpose layer
(`LD_PRELOAD` / `DYLD_INSERT_LIBRARIES` / Detours) so that `exec*` of a
known elevation binary — at any path — and direct UAC-elevation API calls are
rewritten to the broker client. Both paths converge on the same policy engine.

> Note: `LD_PRELOAD` is dropped by the loader for `AT_SECURE` (setuid)
> binaries, so the interpose layer cannot hook _inside_ the real `sudo`. That
> is fine: we intercept the `exec` of `sudo` in the **agent** process (which is
> not `AT_SECURE`), before the setuid transition happens.

### What "deny" looks like

A denied invocation exits non-zero (POSIX `126`, "command found but not
executable as requested") with a one-line explanation on stderr, e.g.
`ah: sudo denied by policy: 'rm' is not in the allowed command list. Use 'ah
agent request-sudo' to request it.` When `--allow-dynamic-sudo` is off, the
message omits the request hint.

## Policy engine

### Inputs

The policy engine receives a normalized `SudoInvocation`:

```rust
pub struct SudoInvocation {
    /// The elevation front-end used (Sudo | Runas | WindowsSudo | RequestSudo).
    pub front_end: ElevationKind,
    /// Resolved absolute path of the *target* program to be run as root,
    /// after stripping front-end flags (e.g. `-u`, `/user:`).
    pub program: PathBuf,
    /// Full argv of the target program (argv[0] = program).
    pub argv: Vec<String>,
    /// Target user/identity requested (default root/Administrator).
    pub run_as: RunAsIdentity,
    /// Working directory of the requesting process.
    pub cwd: PathBuf,
    /// Verified peer credentials of the requester (uid/gid or SID).
    pub peer: PeerIdentity,
}
```

The engine **parses** front-end flags itself rather than trusting argv shape;
unknown or dangerous front-end flags (e.g. `sudo -E`, `sudo bash -c`, shell
expansion) are denied unless the allowlist pattern explicitly permits them.

### Allowlist matching [status:proposed]

Allowlist entries are matched against the **reconstructed target command
string** (`program` + `argv[1..]`, shell-quoted canonically). Matching rules:

1. Entries are comma-separated patterns. Whitespace around entries is trimmed.
2. A pattern is a shell-style glob over the canonical command string. `*`
   matches within a single argument boundary by default; `**` matches across
   argument boundaries. (Implementation: `globset`.)
3. The `program` is canonicalized (symlinks resolved, `$PATH` lookup performed
   by the broker, not the agent) before matching, so `apt-get`,
   `/usr/bin/apt-get`, and a symlinked alias all compare equal.
4. Shell metacharacters in the _target_ argv (`;`, `|`, backticks, `$(...)`)
   cause a deny unless the matched pattern literally contains them — this stops
   `sudo sh -c 'allowed; rm -rf /'`.
5. Matching is **deny-by-default**: no matching entry ⇒ not allowlisted.

A not-allowlisted command is denied outright when dynamic requests are off, or
escalated to the approval bus when `--allow-dynamic-sudo` is on.

### Decision values

The engine yields a `SudoDecision` mapped onto the shared `Decision` /
`PolicyScope` vocabulary so the same UI can render it:

| Decision                | Meaning                                                                  |
| ----------------------- | ------------------------------------------------------------------------ |
| `Allow`                 | Run this exact invocation once; do not persist.                          |
| `AllowPersist{Session}` | Run, and auto-approve identical invocations for the rest of the session. |
| `AllowPersist{User}`    | Run, and add to the user-scoped persistent allowlist.                    |
| `Deny`                  | Refuse this invocation once.                                             |
| `DenyPersist{Session}`  | Refuse, and auto-deny identical invocations this session.                |

`Project`/`Organization` scopes are accepted by the type but initially surface
only `Session` and `User` in the UI.

### Audit log [status:proposed]

Every invocation (allowed, denied, or escalated) is appended to the session
audit log via the existing `ah agent audit` infrastructure, recording: verified
requester identity, front-end, canonical command, decision, scope, reason
(for dynamic requests), and timestamp. The privileged backend additionally logs
the actual exit status.

## Credential / arming model

Selected model: **broker holds the credential; arm once, then one-click
approve.**

### POSIX (Linux / macOS)

Two execution backends, chosen at runtime:

1. **Privileged daemon available** (preferred): the approved command is sent to
   [`ah-fs-snapshots-daemon`](Privileged-Daemon.md) — which already runs as
   `root` — via a new `RunElevated` request (see below). The daemon verifies
   peer credentials, applies the broker's decision token, and runs the command
   as root with full terminal forwarding. No user password is needed because
   the daemon is already privileged; "arming" here means the **user has
   consented** in the session, recorded as a session capability.
2. **No privileged daemon** (fallback): the broker maintains a session sudo
   timestamp. On first approval the user enters their password into the
   approval dialog; the broker runs `sudo -v` to validate and cache the
   timestamp, then a keepalive task runs `sudo -n -v` every 60s. Subsequent
   approvals reuse the timestamp (one click). Each approved command runs via
   `sudo -n <argv>`. On disarm / session end the broker runs `sudo -k`.

> ☐ Proposed, 2026-12-10: backend 1 sends `RunElevated` to a daemon that
> [Privileged-Session-Prerequisites.md](../Privileged-Session-Prerequisites.md#bp-6-bootstrap-privileged-then-drop-immediately)
> forbids to serve it, and as built it cannot reach root: the broker runs as the
> session's user, and the daemon lets a non-root peer name only its own uid. The
> [reconciliation](#reconciliation-with-the-privileged-session-prerequisites)
> recommends withdrawing backend 1, which leaves backend 2 as the only POSIX
> backend.

The timestamp is scoped to the broker process (the prototype relies on sudoers
`timestamp_type=ppid`); the broker is the stable parent so all approved
commands share one credential cache without widening it to the agent.

The path to the real `sudo` binary the broker execs is resolved from the
`AH_SUDO_REAL_SUDO` environment variable first (falling back to
`/run/wrappers/bin/sudo`, `/usr/bin/sudo`, then a `$PATH` lookup). This mirrors
the prototype's override variable for the real `sudo` and is the seam the test suite uses to inject a
fake `sudo` (one that simply `exec`s its target), so the full shim → socket →
policy → "sudo" → command round-trip — including `sudo -v` arming and the
`sudo -n -v` keepalive — is exercised in CI with real FD passing and real exit
codes but no privilege.

### Windows

Windows has no ambient credential cache equivalent. Arming maps to obtaining an
**elevated token** once via UAC and keeping a privileged helper alive for the
session:

1. A per-session **elevated broker helper** is launched once via
   `ShellExecute(.., "runas", ..)` (triggers a single UAC consent prompt). The
   helper runs with the elevated token for the session lifetime.
2. Approved commands are sent to the helper over a named pipe; the helper runs
   them with the elevated token and forwards stdio. Because Windows `sudo`'s
   own modes (`forceNewWindow` / `disableInput` / `inline`) and `runas` would
   each trigger their own UAC prompt and break the terminal illusion, the
   broker **replaces** them: the shim does not call the real `sudo.exe`; it
   forwards to the elevated helper, which reproduces inline behavior with the
   process attached to the agent's console.
3. Disarm terminates the helper, dropping the elevated token.

> **Native "Sudo for Windows" (Win11 24H2) — why the broker intercepts rather
> than delegates.** As of Windows 11 24H2 Microsoft ships a native, open-source
> `sudo` ([microsoft/sudo](https://github.com/microsoft/sudo)), off by default,
> enabled via _Settings → System → Advanced_ or `sudo config --enable <mode>`.
> It elevates **only via UAC** and has **no policy/authorization layer** (no
> `sudoers`, no per-command rules) — so it cannot replace this broker's policy
> engine; it is just one more elevation _front-end_ the broker must intercept.
> Its in-session `normal`/`disableInput` modes are, by Microsoft's own
> documentation, "a potential escalation-of-privilege vector" (an unelevated
> process can drive the elevated one over the sudo.exe↔sudo.exe channel), which
> is exactly why the broker **replaces** the real `sudo.exe`/`runas` with its
> own vetted elevated helper rather than shelling out to them. Native `sudo`
> does not yet support `runas`-style run-as-another-user. For richer
> third-party behavior see [gsudo](https://github.com/gerardog/gsudo).

If launched from a non-interactive service context (no window station), the
helper is started with `CreateProcessAsUser` into the interactive session per
the documented session-0 break-in pattern.

## Privileged execution & the terminal illusion

Approved commands must feel exactly like the agent ran them itself: interactive
TTY, working `Ctrl-C`, correct window size, and a faithful exit code. We reuse
the `ah-fs-snapshots-daemon` launch mechanism, which already solves this for the
macOS sandbox.

A new daemon request is added:

```rust
// ah-fs-snapshots-daemon protocol (extends Request/Response unions)
Request::RunElevated(RunElevatedRequest)
Response::ElevatedResult(ElevatedResult)

pub struct RunElevatedRequest {
    pub argv: Vec<Vec<u8>>,
    pub env: Vec<(Vec<u8>, Vec<u8>)>,
    pub workdir: Vec<u8>,
    pub run_as_uid: u32,          // target identity (0 = root)
    pub run_as_gid: u32,
    /// Opaque, single-use decision token minted by the broker after policy +
    /// approval. The daemon validates it against its capability table.
    pub decision_token: Vec<u8>,
    /// Canonical command the token authorizes; must match the registered
    /// binding (defends against a stray token reuse for a different command).
    pub canonical_command: Vec<u8>,
    pub stdio_mode: u8,           // 1=FDs via SCM_RIGHTS, 2=daemon PTY, 3=client PTY (preferred)
    pub fd_count: u8,
    pub session_socket: Vec<u8>,  // control plane for signals/resize/exit
}

// The broker first binds the token via a companion request, then sends the run:
Request::RegisterDecisionToken(DecisionTokenRegistration)  // mint/bind (broker → daemon)
```

The broker mints a random `decision_token`, `RegisterDecisionToken`s it (binding
it to the canonical command + identity), and only then sends `RunElevated`. The
daemon validates **and consumes** the token (single-use; see Open Question 2).

Behavior mirrors `LaunchAgentHarborFsSandbox` **without the privilege-drop step**:
the daemon does _not_ `setuid` away from root when the target identity is root;
it runs the command elevated, with the same PTY mode handling (mode 3 preferred:
the agent-side shim owns the PTY master, the daemon gets the slave FD), the same
`session_socket` relay for `Signal` / `PtyResize` / `ExitStatus`
(`TaskManagerMessage`), and the same `SO_PEERCRED` / `getpeereid` authorization.
Critically, the daemon authorizes the run via the broker's `decision_token`, not
merely the peer uid — the broker, not the daemon, owns sudo policy.

When no privileged daemon is present, the per-session broker runs the command
itself under `sudo -n`, reusing the identical PTY/FD/signal forwarding code path
(factored into a shared `ah-pty-exec` helper) so the terminal illusion is
identical in both backends.

> ☐ Proposed, 2026-12-10: the recommended
> [reconciliation](#reconciliation-with-the-privileged-session-prerequisites)
> withdraws `RunElevated` and `RegisterDecisionToken` from the snapshot daemon.
> The PTY, FD and signal forwarding stays, and serves the `sudo -n` backend.

## Agent-facing interface

### Launch flags

Added to `AgentStartArgs` and `CommonAgentFlags` (so they work for
`ah agent start` and the direct launchers `ah claude`, `ah codex`, …):

| Flag                             | Config key                | Env var                    | Meaning                                                          |
| -------------------------------- | ------------------------- | -------------------------- | ---------------------------------------------------------------- |
| `--allowed-sudo-commands <pats>` | `sudo.allowed-commands`   | `AH_SUDO_ALLOWED_COMMANDS` | Comma-separated allowlist; arms the broker.                      |
| `--allow-dynamic-sudo`           | `sudo.allow-dynamic`      | `AH_SUDO_ALLOW_DYNAMIC`    | Permit runtime `request-sudo`; arms the broker.                  |
| `--sudo-run-as <user>`           | `sudo.run-as`             | `AH_SUDO_RUN_AS`           | Default elevation identity (default `root`/`Administrator`).     |
| `--no-sudo-daemon`               | `sudo.use-daemon` = false | `AH_SUDO_USE_DAEMON`       | Force the per-session `sudo -v` backend even if a daemon exists. |

Both `--allowed-sudo-commands` and `--allow-dynamic-sudo` independently arm the
broker; supplying neither leaves `sudo` unavailable (the default, unchanged
behavior). These keys live under a new `[sudo]` section (see
[Configuration](#configuration)).

### `ah agent request-sudo`

A new `AgentCommands::RequestSudo` subcommand (in `crates/ah-cli/src/agent/`):

```
ah agent request-sudo --command <cmd> --reason <text> [--cwd <dir>] [--json]
```

- Resolves the broker socket from `AH_SUDO_SOCKET` (set in the agent env when
  armed). If unset/disabled, exits non-zero with a clear message.
- Sends the request to the broker, which runs the **policy engine** and, if the
  command is not allowlisted and dynamic requests are enabled, raises a
  `SudoApprovalRequest` on the approval bus and **blocks**.
- Returns when the user decides:
  - Approved → exit `0`, prints the approval scope; the command is now allowed
    to run via the shim. (The request itself does _not_ run the command — it
    grants permission; the agent then runs `sudo <cmd>` normally.)
  - Denied → exit non-zero with the denial reason.
- `--json` emits a structured result for programmatic agent parsing.

> Design choice: `request-sudo` grants permission rather than executing, so the
> agent's own `sudo <cmd>` produces output in the agent's stream as usual. An
> allowlisted command needs no `request-sudo` call at all — the shim runs it
> directly. This keeps the agent's mental model simple: "run `sudo X`; if it's
> blocked, call `request-sudo` for X, then run `sudo X` again."

### Prompt augmentation [status:proposed]

When the broker is armed, the agent's system preamble gains a section
(assembled by the same mechanism that injects other feature toggles):

```
Privileged commands:
- This environment has a sudo broker. Some privileged commands may run
  directly with `sudo`; others require approval.
- If `sudo <cmd>` is refused with a policy message, you may request it:
    ah agent request-sudo --command '<cmd>' --reason '<why you need it>'
  This blocks until a human approves or denies. If approved, run `sudo <cmd>`.
- Only request commands you actually need, and give a specific reason.
{{#if allowlist}}
- These are pre-approved and need no request: {{allowlist}}
{{/if}}
```

The preamble is cached per session and re-emitted when the toggle changes.

## Approval bus integration

A sudo approval reuses the dynamic-access request/decision channel. The request
payload:

```rust
pub struct SudoApprovalRequest {
    pub id: u64,
    pub session_id: String,
    pub requester: PeerIdentity,      // verified
    pub command: String,              // canonical target command
    pub reason: Option<String>,       // from request-sudo --reason
    pub cwd: String,
    pub run_as: String,               // "root" / user
    pub armed: bool,                  // whether a password is still needed
}
```

It is routed exactly like a filesystem `AccessRequest`:

- **TUI**: rendered in the existing approval modal (M4). Layout:
  _"The agent requested to run `systemctl restart docker` as root in order to:
  'docker daemon is dead; restart to collect logs'."_ with
  `[ Approve ] [ Approve for session ] [ Deny ]` and, when `armed == false`, a
  password field whose entry arms the broker.
- **WebUI**: rendered in the notification inbox / approval dialog (M5) with the
  same actions; password entry uses a secure field and is sent over the
  authenticated channel, never persisted.
- **REST**: surfaced through the session-scoped sudo-approval endpoints (M6):
  `GET /api/v1/sessions/{id}/sudo-approvals` lists the pending requests and
  `POST /api/v1/sessions/{id}/sudo-approvals/{rid}/decision` resolves one.
  The request reaches these surfaces, and the decision reaches the broker, as
  [§ Approval transport](#approval-transport) describes. The decision body
  carries a `Decision` plus an optional transient credential for the fallback
  backend.

The response carries a `Decision` and, when arming, the (transient) credential
material needed by the fallback backend. With a privileged root daemon, no
credential is transmitted — approval alone authorizes the daemon run.

## CLI integration

- New subcommand `ah agent request-sudo` (above).
- New flags on `AgentStartArgs` and `CommonAgentFlags` (above).
- `ah agent audit list` gains a `--sudo` filter to show only privileged-command
  decisions (read from the broker's per-session JSONL audit sink). It composes
  with `--session`, `--denied-only`, `--limit`, and `--format`.
- Existing `ah sandbox` run path sets up the broker env (socket path,
  shim dir on `PATH`, preload registration) when armed.

## REST integration

- `CreateTaskRequest` / `SandboxConfig` (`ah-config-types`) gain an optional
  `sudo: Option<SudoConfig>` field mirroring the flags (`allowed_commands`,
  `allow_dynamic`, `run_as`, `use_daemon`, `keepalive_secs`). This lets a task
  be launched with the broker armed via the REST API, same as a CLI flag. The
  field is accepted both at the top level of `CreateTaskRequest` and embedded
  under `sandbox.sudo`; the top-level value wins when both are supplied, and the
  resolved config is folded into the session's `sandbox.sudo` so it flows to the
  session record and the launch path. When the launched agent process starts,
  the server exports the effective config as `AH_SUDO_CONFIG_JSON` so the agent
  launcher arms the per-session broker (the same path the CLI flags drive).
- The interactive approval flow is surfaced through a pair of session-scoped
  endpoints, which the broker reaches as
  [§ Approval transport](#approval-transport) describes:
  - `GET  /api/v1/sessions/{id}/sudo-approvals` — lists the session's pending
    `SudoApprovalRequest`s (`SudoApproval` items: id, command, reason, cwd,
    run-as, verified requester, and the `armed` flag).
  - `POST /api/v1/sessions/{id}/sudo-approvals/{rid}/decision` — resolves a
    pending approval; the body carries a `SudoDecision`
    (`{"action":"allow"}` / `{"action":"deny"}` /
    `{"action":"allow-persist","scope":"session|user|project|organization"}` / `deny-persist`) plus an
    OPTIONAL transient `credential` for the fallback backend. The credential is
    moved out-of-band straight into the broker outcome and is never persisted,
    logged, or audited. With a privileged root daemon, no credential is sent —
    approval alone authorizes the daemon run.
    Both endpoints are tenant-scoped (the caller must own the session). When no
    broker is armed for the session, the list endpoint returns an empty list.
    The decision endpoint returns `404` for a request that is not parked
    (unknown, already decided, or its session's execution ended), `503` when
    the session's recorder cannot be reached, and `200` once the decision is
    handed on toward the broker.
- All new fields are optional and default to "sudo disabled", preserving
  current behavior (no `[sudo]` config ⇒ no env/PATH/prompt change and no
  approval endpoints active for the session).

## Approval transport

_Approved 2026-12-05 by ZK (sudo and egress approval transport)._

> **Operator decision, 2026-12-05** (relayed by fm-mgr): _"The broker
> definitely needs to run on the same host where the agent session is
> running. It also needs to execute the sudo commands within the same
> session file-system branch. The approval surface the operator would use
> may be on another computer, so the approval request must travel like any
> other approval to the UX surfaces. Once approved, the acknowledgement
> travels back to the broker and the agent requesting the approval can
> proceed."_

The broker runs in the agent's launcher (`ah agent start`), on the agent's
host. The server that lists and decides a request is the session's daemon or
the fleet hub, which may be on another machine. A request reaches them, and
the decision reaches the broker, as follows; the egress broker's domain
requests take the same path
([Egress-Broker.md § UI routing (EG1)](Egress-Broker.md#ui-routing-eg1)).

- **Where the broker runs.** In the agent's launcher, on the agent's host. It
  runs an approved command inside the session's file-system branch.
- **A parked request is a session event.** When the policy engine escalates a
  request (dynamic enabled), the broker parks it on its `PendingRegistry` and
  then reports it to the session's recorder over a channel only the launcher
  and the recorder hold. That channel is never `AH_SUDO_SOCKET`, which the agent
  reaches: the agent is the party asking for privilege and cannot answer its
  own request.
- **The launcher's channel.** The gate link: a private socket (abstract on
  Linux, in an owner-only directory elsewhere) that the recorder serves
  once, and whose address it hands only its PTY child, and only when that
  child is a launcher of the same build (this `ah`, named by its absolute
  path, run as `agent start` or as a direct launcher such as `ah claude`,
  or a direct launcher recording its own re-run unwrapped), in
  `AH_GATE_LINK_SOCKET`. The launcher's `main` connects first thing, while
  it is the only thread and has started nothing, and removes the variable,
  so nothing it starts (the agent, its tools, a nested launch) inherits the
  address or the connection, whose descriptor is close-on-exec. The address
  is not secret from this user's other processes (Linux lists abstract
  socket names), so the recorder admits only the launcher: a peer the kernel
  names at the launcher's place under the PTY child (the child itself for
  the passthrough recorder, the command supervisor's child for the full
  one). It looks at no connection before the child is spawned (they wait in
  order), refuses every other one, keeps waiting, and admits the launcher
  with one byte, then closes the socket, so a later connection finds nothing
  to connect to. A launch handed a link it is not admitted to does not start
  its agent. The launcher writes each report as a frame and never waits for
  an answer; a write that fails or times out closes the link, and later
  requests reach only that host's surfaces. The recorder's IPC socket
  (`AH_RECORDER_IPC_SOCKET`), which the agent reaches, refuses every gate
  report. After a runner handover the successor serves the fresh launcher
  it starts a link of its own; a limit rollover's re-made launch is handed
  On Windows no recorder serves a link. A person's decision travels the
  other way on the same connection: the recorder writes it to the launcher
  (the request id, the decision and its scope, and the fallback backend's
  transient credential when there is one), and the launcher resolves the
  parked request on its broker. The recorder takes a decision only from its
  attested control link to the daemon (never its session socket, which
  followers reach), refuses (denies) one it cannot read for certain, and
  waits at most 5 s to write it; a decision that cannot reach the launcher
  is dropped and logged, and the request waits on, or expires.
- **What the recorder appends.** For a park, an `approval_required` event:
  `category` `sudo` (or `egress`), `request` the broker's request id
  (`sudo:<id>`, `egress:<id>`), `summary` the command and the user it runs
  as (or the domain) on one line, its control and invisible characters
  (newlines, tabs, escape sequences, bidirectional overrides, zero-width and
  tag characters) and backslashes shown escaped, cut at 4 KiB with the bytes
  not shown counted. The recorder applies this to every summary it records,
  whoever sent it. The broker reports
  a request once it is pending, so a decision that answers the event finds
  it. It travels as every
  session event does: over the recorder's task-manager socket to the session's
  daemon, and in the daemon's fleet feed to the hub. It carries no credential
  and no environment.
- **Listed everywhere the session is.** Every server that holds the session's
  timeline lists the request as a `security_approval` inbox item
  (`security {gate: 'sudo', requestId, summary}`), not as an
  `approval_request`: an `approval_required` event of category `sudo` or
  `egress` is a gate (Inbox-Prioritization.md § Inbox Items). The WebUI, the
  TUI and every other surface show it from there.
- **Decided on any of those servers.** A person posts
  `POST /api/v1/sessions/{id}/sudo-approvals/{requestId}/decision` to the
  server they are looking at. A server that does not run the session (the hub,
  for a session a daemon runs) relays the decision to the session's daemon
  over the daemon's reverse stream (`GET /api/v1/daemon-channel`). The daemon
  sends it to the recorder over the task-manager socket, and the recorder hands
  it to the broker over the launcher's channel. The broker resolves the parked
  request: an approved command runs, a denied one is refused (126). The
  fallback backend's transient credential travels only along this path, held
  in memory, never in a session event, a log or a store.
- **An answered request leaves.** Once the broker resolves the request, or its
  timeout fails it closed, the recorder appends an activity observation
  (`session_activity_observation`, name `ah.gate.decided`, payload
  `{"request":"sudo:<id>","outcome":"approved"}`, the `request` as the park
  named it and the `outcome` `approved`, `denied` or `expired`), and every
  server takes the item out. A decision for a request that is no longer
  parked (decided elsewhere, expired) answers `404`.
- **A request lives as long as its launcher.** When the launcher's execution
  ends (the session stops, is interrupted or ends) or a later execution
  starts (`queued`, `provisioning`), its broker and every request it parked
  are gone, and every server takes their items out without a decision. A
  pause and its resume (`paused`, `resuming`) keep the execution, and so does
  a `session_resumed` event within it (an answered question): they leave
  them.
- **Inside one process.** The TUI decider decides in the launcher's process. A
  broker that runs in the server's own process (an in-process launch, tests)
  is reached through the server's `SudoApprovalBridge` directly.

## Configuration

A new `[sudo]` section, following the standard precedence (CLI > `--config` >
env > repo-user > repo > user > system) and dash/`AH_`-underscore mapping:

```toml
[sudo]
allow-dynamic   = false                 # AH_SUDO_ALLOW_DYNAMIC
allowed-commands = "apt-get *, npm *"   # AH_SUDO_ALLOWED_COMMANDS
run-as          = "root"                # AH_SUDO_RUN_AS
use-daemon      = true                  # AH_SUDO_USE_DAEMON
keepalive-secs  = 60                    # AH_SUDO_KEEPALIVE_SECS
```

These are added to `configuration-keys-inventory.md` and the config JSON schema.

## Security considerations

- **Bypass resistance**: PATH shim + interpose fallback close the
  absolute-path and direct-API gaps. The policy engine canonicalizes the
  program path itself.
- **Argv injection**: front-end flags are parsed by the broker; shell wrappers
  and metacharacters are denied unless the allowlist explicitly permits them,
  preventing `sudo sh -c '<allowed>; <evil>'`.
- **Peer verification**: every socket/pipe request is checked with
  `SO_PEERCRED` / `getpeereid` / Windows token SID; the daemon additionally
  requires a broker-minted single-use `decision_token`, so a stray client that
  can reach the socket still cannot run privileged commands.
- **Credential handling**: the broker never persists a password; the fallback
  backend holds only an OS sudo timestamp, dropped on disarm. With a root
  daemon, no credential is transmitted at all.
- **Least privilege of the daemon path**: the daemon runs the command as the
  requested identity only after validating the broker token; it does not honor
  arbitrary uids from arbitrary peers (reuses the existing
  `authorize_sandbox_launch` checks, extended for elevation).
- **Audit completeness**: allow, deny, and escalate are all logged with the
  verified requester identity; silent privilege use is not possible.
- **Fail-closed**: any broker/daemon/transport error denies the invocation.

> ☐ Proposed, 2026-12-10: the peer-verification, credential-handling and
> least-privilege items above describe backend 1 as designed, not as built
> ([What the code does today](#what-the-code-does-today)). Under the
> recommended [reconciliation](#reconciliation-with-the-privileged-session-prerequisites)
> they reduce to this: the broker verifies the peer of its shim socket, holds
> only the OS sudo timestamp the user armed, and sends nothing to the
> filesystem snapshot daemon.

## Reconciliation with the privileged-session prerequisites

> ☐ Proposed, 2026-12-10, awaiting the owner's approval. Security finding
> `issues/2026-12-10-privileged-session-prerequisites-forbids-runelevated-on-the-snapshot-daemon-while-the-sudo-broker-is-built-on-it.org`,
> together with the record on gating the per-worktree test daemon. Nothing in
> this section is implemented yet; the sections above still describe the code
> as built.

### The conflict

[Privileged-Session-Prerequisites.md → BP-6](../Privileged-Session-Prerequisites.md#bp-6-bootstrap-privileged-then-drop-immediately)
says the filesystem snapshot daemon MUST NOT expose `RunElevated`,
`RegisterDecisionToken` or another generic command-execution request. This
spec's preferred POSIX backend ([backend 1](#posix-linux--macos)) is built on
exactly those two requests
([Privileged execution](#privileged-execution--the-terminal-illusion)), and the
daemon serves them today. The two specs cannot both hold, so one side changes.

### What the code does today

1. **Backend 1 cannot reach root.** `ah agent start` runs the broker in its own
   process, as the session's user. The daemon lets a non-root peer register a
   token only for its own uid and a gid it holds
   (`authorize_requested_identity`,
   `crates/ah-fs-snapshots-daemon/src/server.rs`), so the registration for
   uid 0 is refused. The broker picks the daemon whenever its socket exists
   (`Backend::select`, `crates/ah-sudo-broker/src/pty_exec.rs`) and does not
   fall back to `sudo -n`, so an approved root command fails on every host
   where the daemon runs. `--no-sudo-daemon` does not reach this broker:
   `ah agent start` builds the broker's configuration without it
   (`crates/ah-cli/src/agent/sudo.rs`).
2. **Any peer of the socket can run a command outside its sandbox.** A peer
   registers a token for its own uid, and the root daemon spawns the argv it
   names, with an environment and a working directory it chooses, in the
   daemon's namespaces and cgroup instead of the peer's sandbox. The child
   switches gid and uid but never resets its supplementary groups, so it keeps
   the daemon's groups (root's, for a daemon started through `sudo`).
3. **A token works for whoever presents it.** `RunElevated` checks the token's
   command and identity, and whether the daemon can take that identity, but
   not which peer registered the token, and the token binds neither the
   environment nor the working directory. The daemon logs every request in its
   `Debug` form at `info`, token and environment included. Tokens never expire,
   and an unconsumed token keeps the daemon from exiting when idle.
4. **A run-as user that does not resolve becomes uid 0.** For `sudo -u <user>`
   the broker asks for uid and gid 0 when the user is not in the password
   database (`target_identity`, `crates/ah-sudo-broker/src/pty_exec.rs`).
   Point 1 refuses that registration today; a change that let the broker
   register uid 0 would run the command as root.
5. **The per-worktree test daemon serves both requests.** It runs as root from
   the worktree's own build (`scripts/start-ah-fs-snapshots-daemon.sh`), every
   process of the developer's uid can reach its socket, and dev mode gates
   neither request.

### Options

**Option A (recommended): keep BP-6 and withdraw backend 1.**

- No build of `ah-fs-snapshots-daemon` serves `RegisterDecisionToken` or
  `RunElevated`. Their wire selectors stay reserved, and every build, the
  per-worktree test daemon included, answers them with an `Error` before it
  stores a token or spawns anything. No mode, socket or test flag changes
  that.
- The broker elevates only through backend 2: the user arms the session once
  with their password, and each approved command runs through `sudo -n` under
  that session's timestamp. The OS sudo policy decides which identities the
  user may take, so the broker grants no more than the user's own `sudo`.
- The terminal illusion is unchanged: backend 2 already uses the shared PTY,
  FD and signal forwarding.
- `--no-sudo-daemon` and `sudo.use-daemon` are retired: accepted, with a
  warning, and without effect.
- Cost: no password-less elevation. Nothing that works today is lost, because
  backend 1 cannot reach root (point 1). A user without `sudo` rights gets no
  elevation, which is the intended answer.

**Option B: a dedicated elevation executor.** A separate root component, not
the snapshot daemon, enrolled by the administrator like the
privileged-prerequisite executor, serves password-less elevation. It is worth
its cost only if password-less elevation is a requirement. It needs at least:

- registration only from the broker, which then runs under an identity of its
  own instead of the session's user, so that the agent's processes cannot
  register;
- tokens that bind argv, environment, working directory, target identity and
  the registering peer, that only that peer redeems, and that expire;
- the target user's own groups (`initgroups`), never the executor's;
- an enrollment that names the identities it may take, refusing the rest;
- no developer-writable build running as host root: its tests use an
  unprivileged instance or a disposable guest
  ([Privileged-Session-Prerequisites.md → 7.1](../Privileged-Session-Prerequisites.md#71-layered-boot-and-privilege-evidence));
- no token or environment in its logs.

**Option C (not recommended): amend BP-6 and keep both requests on the
snapshot daemon.** BP-6 would change, and so would the rule that the host
test-substrate broker MUST NOT recreate `RunElevated`. The daemon that every
session reaches, and that each Agent Harbor worktree rebuilds and runs as root,
would hold generic root command execution. It would also need every Option B
requirement, a broker identity it trusts to name uid 0, and a refusal on every
dev-mode and per-worktree build: most of Option B, inside a component whose
duty is snapshots.

**Recommendation: Option A.** It keeps privilege separation where BP-6 draws
it, removes a code path that does not work today, and leaves Option B open as a
later, separately approved component if password-less elevation is wanted.

### Privilege separation

Under Option A each component keeps one duty, and only the two whose duty is
running approved commands run any, each under an authority granted for that
duty alone:

| Component                                                                       | Runs as                                     | Reached by                                                                          | Commands it runs                                                                                                                                                                               |
| ------------------------------------------------------------------------------- | ------------------------------------------- | ----------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Filesystem snapshot daemon, every build (the per-worktree test daemon included) | root                                        | the `agent-harbor` group (system socket); the developer's uid (per-worktree socket) | No generic command: its only launch is the macOS sandbox launch, as the peer's own identity ([Privileged-Daemon.md](Privileged-Daemon.md#sandbox-launch-flow-macos)); it refuses both requests |
| Sudo broker                                                                     | the session's user, inside `ah agent start` | the agent's processes, through the shim socket                                      | An approved command only, through `sudo -n` under the timestamp the user armed                                                                                                                 |
| Privileged-prerequisite executor                                                | its enrolled bootstrap authority            | the session supervisor                                                              | Only the sealed entry an approval record names; no replacement argv, environment, working directory or identity                                                                                |
| Host test-substrate broker                                                      | its enrolled authority                      | the test harness                                                                    | None: operation-specific schemas only                                                                                                                                                          |

### Threats

| ID      | Threat                                                                                                                                               | Today                                                                                                                                                 | Under Option A                                              | Acceptance                   |
| ------- | ---------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------- | ---------------------------- |
| ELEV-T1 | A process that reaches the daemon socket has the root daemon run its argv outside its sandbox, keeping the daemon's supplementary groups             | Possible: registration needs only the peer's own uid                                                                                                  | Refused: no build serves either request                     | ELEV-AC1                     |
| ELEV-T2 | A reader of the daemon's log redeems a logged token with its own environment and working directory                                                   | Possible for a peer that also reaches the socket: tokens and environments are logged, and redemption does not check the registering peer              | No token exists                                             | ELEV-AC1                     |
| ELEV-T3 | A process of the developer's uid drives the per-worktree test daemon, root and built from a writable worktree, to run a command                      | Possible                                                                                                                                              | Refused on every build; no mode or flag re-enables it       | ELEV-AC1                     |
| ELEV-T4 | An approved root command fails on a host where the daemon runs                                                                                       | Fails: the broker picks the daemon whenever its socket exists, the uid 0 registration is refused, nothing falls back, `--no-sudo-daemon` is not wired | The broker never selects the daemon                         | ELEV-AC2                     |
| ELEV-T5 | `sudo -u <user>` with a user that does not resolve runs as root                                                                                      | Masked: the broker asks for uid 0, and the registration refuses it                                                                                    | The broker refuses the unresolved user before anything runs | ELEV-AC3                     |
| ELEV-T6 | A later change brings a generic command-execution request back to the snapshot daemon, or backend 1 back to the broker, without the owner's decision | Nothing checks it                                                                                                                                     | The tests of ELEV-AC1 and ELEV-AC2 and the docs check fail  | ELEV-AC1, ELEV-AC2, ELEV-AC4 |

### Acceptance criteria

Each criterion names its test and a mutation that the test must catch.

- **ELEV-AC1.** Every build of `ah-fs-snapshots-daemon`, the per-worktree test
  daemon included, answers `RegisterDecisionToken` and `RunElevated` with an
  `Error`, stores no token and spawns nothing, whatever the peer, the mode or
  the socket. Test: a daemon in dev mode, and a peer of its own uid that sends
  both requests for an argv that would create a marker file; both are refused,
  and the marker file does not exist. Mutation: restore the `RunElevated`
  dispatch arm; the test fails.
- **ELEV-AC2.** The broker never sends an approved command to the snapshot
  daemon. Test: with a daemon socket present and `AH_SUDO_REAL_SUDO` naming a
  recording fake `sudo`, an approved command runs through the fake `sudo -n`,
  and the socket receives no connection. Mutation: make `Backend::select`
  return the daemon backend when the socket exists; the test fails.
- **ELEV-AC3.** An approved `sudo -u <user>` whose user does not resolve is
  refused before anything runs, on every backend, and never runs as uid 0.
  Test: `sudo -u ah-no-such-user true` through the broker exits non-zero, and
  the fake `sudo` records no run. Mutation: map an unresolved user to uid and
  gid 0 again; the test fails.
- **ELEV-AC4.** The specs keep this decision. Test:
  `tests/security_spec_amendments_test.py` checks the BP-6 prohibition, this
  section and the notes that link to it. Mutation: restore the wording these
  amendments replaced; the check fails.

## Platform matrix

| Concern                | Linux                             | macOS                                   | Windows                                                |
| ---------------------- | --------------------------------- | --------------------------------------- | ------------------------------------------------------ |
| Front-ends intercepted | `sudo`, `pkexec`\*                | `sudo`                                  | `sudo` (24H2), `runas`, `ShellExecute("runas")`        |
| Primary interception   | PATH shim                         | PATH shim                               | PATH shim (`sudo.exe`/`runas.exe` stand-ins)           |
| Hardening interception | `LD_PRELOAD` exec-rewrite         | `DYLD_INSERT_LIBRARIES` exec-rewrite    | Detours hook of `CreateProcess`/`ShellExecuteEx`       |
| Privileged backend     | root daemon, or session `sudo -v` | root LaunchDaemon, or session `sudo -v` | per-session elevated helper (UAC once) over named pipe |
| Terminal illusion      | PTY mode 3 + session-socket relay | PTY mode 3 + session-socket relay       | ConPTY + pipe relay                                    |
| Credential drop        | `sudo -k` / daemon consent revoke | `sudo -k` / daemon consent revoke       | terminate elevated helper                              |

\* `pkexec` interception is a follow-up; the same canonicalization applies.

## Open questions

1. **Persistent allowlist scope storage** — `AllowPersist{User}` needs a
   user-scoped store. Reuse the sandbox `PolicyStore` JSON, or a dedicated
   `~/.config/agent-harbor/sudo-allowlist.toml`? (Leaning: reuse PolicyStore.)
2. **`decision_token` format** — RESOLVED (M7): an **in-daemon capability
   table** keyed by token, with no shared secret. After policy + approval the
   broker mints a 32-byte random token and sends a `RegisterDecisionToken`
   request that binds the token to the canonical command and the requested
   identity; the daemon stores it in `DecisionTokenTable` and, on the matching
   `RunElevated`, `validate_and_consume`s it — removing the entry on any lookup
   so it is strictly single-use and replay-proof, and refusing a command or
   identity that does not match the binding. Registration is itself authorized
   (root or own-uid only, mirroring `authorize_sandbox_launch`), and the daemon
   additionally refuses to assume an identity it cannot reach (a non-root daemon
   may only run as its own euid). The HMAC-with-shared-key alternative was
   rejected: the capability table needs no key distribution and makes
   single-use/binding enforcement a local, auditable property of the daemon.
   ☐ Proposed, 2026-12-10: the recommended
   [reconciliation](#reconciliation-with-the-privileged-session-prerequisites)
   withdraws this table with backend 1. Option B would replace it with tokens
   that also bind the environment, the working directory and the registering
   peer, and that expire.
3. **Windows `runas` semantics** — `runas /user:` switches identity (not just
   elevates). Do we treat non-Administrator `runas` targets as in-scope for the
   broker, or only elevation? (Leaning: in-scope; `run_as` already models it.)

## References

- [Privileged Daemon](Privileged-Daemon.md) — the reused privileged-execution substrate.
- [Local Sandboxing on Linux](Local-Sandboxing-on-Linux.md) — dynamic access-request flow this mirrors.
- [Local Sandboxing on Windows](Local-Sandboxing-on-Windows.md) — supervisor proto / interpose model.
- [Sandbox Profiles](../Sandbox-Profiles.md) — sandbox capability flags this sits beside.
- [Configuration](../Configuration.md) — config precedence and key mapping.
- [Command Execution Tracing](../Command-Execution-Tracing.md) — interpose shim reused for hardening.
- [Prompt Engineering](../Prompt-Engineering.md) — preamble injection point.
- Prototype: the operator's script prototype of the broker and of a launch that arms it, outside this repository.
- [Sudo for Windows](https://learn.microsoft.com/en-us/windows/advanced-settings/sudo/) — Win11 24H2 sudo modes.

---

## Implementation

- [`crates/ah-sudo-broker`](../../crates/ah-sudo-broker): Privileged command allowlisting, request-sudo interposition, and human approval verification.
- [`crates/ah-fs-snapshots-daemon`](../../crates/ah-fs-snapshots-daemon): Elevation daemon executing validated and authorized decision tokens.

## Key Integration Tests

- [`crates/ah-sudo-broker/tests`](../../crates/ah-sudo-broker): Evaluates command allowlists, wildcard patterns, dynamic request interception, and token replay prevention.
