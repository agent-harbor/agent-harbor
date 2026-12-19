<!-- cspell:words ppid getppid kvm getproc sysctl toolhelp PROCNT linenoise userdatadir reaper attaches PROCFS XDG runtimedir starttime TEMPFAIL NOFOLLOW EXCL CREAT PEERCRED getpeereid -->

## Automation Session Lifecycle

### Scope

This spec defines the lifecycle mechanism shared by Agent Harbor's two long-lived process-driving CLIs:

- [`ah browser`](Browser-Automation/Browser-Command.md) drives a profile-bound Electron + Chromium process. Each running instance is called an **instance** in that command's vocabulary. The env var is `AH_BROWSER_INSTANCE`.
- [`ah desktop`](Computer-Use/Computer-Use.md) drives a platform-specific desktop session (nested Wayland compositor on Linux, account-bound desktop on macOS/Windows). Each running session is called a **session** in that command's vocabulary. The env var is `AH_DESKTOP_SESSION`.

Both commands use the same default-resolution algorithm, the same explicit-handoff mechanism (`attach`), the same shell-integration helpers (env var, `--start-shell`, `shell <ID>`), the same idle-reaping behavior, and the same on-disk discovery format. This document is the single source of truth for those mechanics. Each command's own spec adds only its vocabulary, its subcommand surface, and its concurrency rule.

For the rest of this spec, **"the entity"** means either an instance or a session depending on which command is being driven. **"`<kind>`"** is `browser` or `desktop`. **`AH_<KIND>`** stands for `AH_BROWSER_INSTANCE` or `AH_DESKTOP_SESSION`. **`<ENTITY>`** stands for `instance` or `session`.

This mechanism is independent of the [`ah session`](CLI.md) task-session machinery; the entities defined here are CLI-level automation processes, not user task records.

### Default-resolution algorithm

When a per-target command runs (`screenshot`, `tree`, `run-script`, etc.) without an explicit `--<entity> ID|NAME`, the CLI resolves the implicit target in this order:

1. **`AH_<KIND>` environment variable.** If set and non-empty, its value is used as if `--<entity> $AH_<KIND>` had been passed. If the named entity does not exist or is no longer alive, the CLI errors with `EX_UNAVAILABLE` (exit code 69) and lists the alive candidates. The env var is never silently overridden.
2. **Ancestor process walk.** The CLI walks its own process tree from `getpid()` upward (`getppid()` on POSIX; `Process32Next` walking `th32ParentProcessID` on Windows), collecting `(pid, start_time)` pairs for each ancestor up to PID 1. For each ancestor _nearest first_, the registry is queried for alive entities whose stored `owner_pid` and `owner_start_time` match that ancestor and (when a profile filter is supplied) whose profile matches. The first ancestor with a hit wins; among that ancestor's hits, the entity with the latest `last_active_at` wins. The walk stops at the first hit — siblings, cousins, and ancestors farther up the tree are not consulted.
3. **Unique-alive fallback.** If no ancestor matched and the registry contains exactly one alive entity matching the optional profile filter, that entity is targeted. This makes one-off shell sessions ergonomic without forcing the user to set env vars when they obviously only have one entity alive.
4. **Auto-create or error.** What happens when steps 1–3 all return nothing depends on the subcommand. Per-target commands that operate on a page or screen (`screenshot`, `dom`, `eval`, `network`, `run-script`, `tree`, `find`, etc.) auto-create a fresh entity and re-target. Lifecycle and introspection commands (`info`, `attach`, `kill`) error out with `EX_UNAVAILABLE`. One exception: a desktop session that would drive the operator's own login session (the `local` backend, the only one on macOS) is never auto-created; the command fails and names `ah desktop session new` ([Computer-Use.md § Session Management](Computer-Use/Computer-Use.md#session-management)).

The owner tracking uses `(pid, start_time)` rather than `pid` alone because PIDs are reused, especially in short-lived shells. `start_time` is the kernel-relative process start time (`/proc/<pid>/stat` field 22 on Linux, `kp_proc.p_starttime` from `sysctl KERN_PROC_PID` on macOS, the high-precision `CreationTime` from `GetProcessTimes` on Windows). Comparing the pair is sufficient to reject any reused PID; the rare host-reboot case is handled by the discovery files living on tmpfs/per-boot storage (see [On-disk Discovery](#on-disk-discovery)).

#### Why a process-tree walk

The walk encodes one rule that maps cleanly to user intuition: "the entity I created in this shell is the one this shell talks to next." A `new` invocation records `owner_pid = getppid()` (the shell PID). Subsequent commands from the same shell have `getppid() = the shell`, so the walk finds the right entity on the first ancestor it inspects. Commands from a sibling shell walk past the sibling, past the user's outer shell, and out — they see nothing and either fall back to env-var/unique-alive or spawn their own. No coordination, no global default state, no race on "who attached last."

#### Order of precedence summary

| Precedence  | Source                     | When to use                                                                                          |
| ----------- | -------------------------- | ---------------------------------------------------------------------------------------------------- |
| 1 (highest) | `--<entity> ID\|NAME`      | Scripts that juggle multiple named entities.                                                         |
| 2           | `--new`                    | One-shot isolation, or kicking off a fresh entity inside a shell that already owns one.              |
| 3           | `AH_<KIND>` env var        | Multi-step scripts whose parent shell did not create the entity. The `--start-shell` flow uses this. |
| 4           | Process-tree ancestor walk | The implicit default — covers virtually all interactive use.                                         |
| 5           | Unique-alive fallback      | "I only have one alive; obviously use that one."                                                     |
| 6 (lowest)  | Auto-create                | Per-target commands only; lifecycle commands error.                                                  |

### Explicit handoff with `attach`

`<kind> <entity> attach <ID|NAME>` updates the entity's `owner_pid` and `owner_start_time` to the calling shell (the `getppid()` of the `ah` invocation). After `attach`, the ancestor walk from any process under that shell finds the entity at the first hop. The previous owner shell loses its ancestor-walk match: from then on it is a shell like any other, which reaches the entity implicitly only through the unique-alive fallback while that entity is the only one alive. It can re-attach to take it back, or use `--<entity>` / env var explicitly. There is no co-ownership in v1 — `attach` replaces, it does not append.

`attach` is a **compare-and-swap over the registry record**, not a blind write. The record carries a monotonic `generation` counter; `attach` reads the current `(generation, owner_pid, owner_pid_start_time)`, and writes the new owner only if the record's `generation` still matches the value it read, incrementing `generation` in the same atomic replace (`O_EXCL` temp + rename, under the entity's advisory lock). If two shells race to `attach` the same entity, exactly one CAS succeeds; the loser observes the bumped `generation`, is told the entity was concurrently re-owned, and can retry. This makes "who owns it now" deterministic — the last successful CAS wins, and there is no lost-update window where both shells believe they own the entity.

`attach` is the mechanism by which a session created in one terminal can be picked up from another. It is the moral equivalent of `tmux attach`. Compare to the env-var flow: `attach` permanently retargets the implicit default; the env var only affects the current process.

### Environment variables

`AH_BROWSER_INSTANCE` and `AH_DESKTOP_SESSION` carry either the ID or the friendly name of the target entity. The CLI consults the appropriate one for the command at hand and silently ignores the other.

The `new` subcommand never sets these in its own environment (it cannot affect its parent shell). Without `--json`, `new` prints exactly the entity ID and a newline on stdout and nothing else, so shells can capture it:

```bash
# POSIX shells
export AH_BROWSER_INSTANCE=$(ah browser instance new --profile claude)
ah browser screenshot --url https://claude.ai/settings/usage --output usage.png

# Fish
set -x AH_BROWSER_INSTANCE (ah browser instance new --profile claude)

# PowerShell
$env:AH_BROWSER_INSTANCE = (ah browser instance new --profile claude)
```

`new --json` instead emits the full registration record on stdout; the bare-ID stream is reserved for command substitution.

### Shell integration: `--start-shell` and `<entity> shell`

`new --start-shell` and `<entity> shell <ID|NAME>` are convenience wrappers around the env-var pattern. Both spawn an interactive subshell with `AH_<KIND>` exported, print a one-line banner (e.g. `Active ah browser instance: b-7k2 (profile: claude)`), and `exec` the user's `$SHELL` with `-i`. When the subshell exits, the calling `ah` process exits with the same status. The reaper does not run while the user is in the subshell as long as any command in the subshell touches the entity within the idle window — the banner explicitly notes the idle timeout.

The CLI does not modify `PS1` or `PROMPT_COMMAND`. Users who want their prompt to reflect the active entity are expected to read `$AH_<KIND>` themselves. This avoids fighting with starship/powerline/oh-my-zsh setups.

Implementation note: `--start-shell` does not need a TTY-multiplexer dependency; a plain `posix_spawn` of `$SHELL` with the env var added to the spawned environment is sufficient. The original `ah` process stays in the foreground until the subshell exits so Ctrl-C semantics remain intuitive.

### Idle reaping

Every RPC call from `ah` to a running entity resets that entity's `last_active_at` clock. The entity's host process runs an internal timer; when the timer exceeds the configured idle window with no traffic, the host:

1. Closes the page / desktop session and any child resources it owns.
2. Removes its discovery file (see [On-disk Discovery](#on-disk-discovery)).
3. Releases any concurrency locks it holds.
4. Exits with status 0.

A reaped entity is **not** a crash. Commands that subsequently target a reaped ID receive the same `EX_UNAVAILABLE` (exit 69) as commands targeting an ID that never existed.

#### Defaults and overrides

The default idle window is **30 minutes**. Both `ah browser instance new` and `ah desktop session new` accept `--idle-timeout <SECS>`:

- `30m` (default): suitable for interactive exploration and most agent steps.
- `0`: disables the reaper entirely. The entity lives until explicit `kill` or until the discovery directory disappears (logout / reboot, since the directory is on tmpfs or per-boot storage). Long agent-owned sessions should use this; in particular, `ah agent start --with-desktop` defaults its spawned session to `--idle-timeout 0` because the agent's lifetime is the right bound there.
- Any value up to 24 h is accepted. Larger windows are rejected to prevent runaway leaks.

`<kind> <entity> info <ID>` returns the configured timeout and the time remaining before the next reap-check fires. `--idle-timeout` cannot be changed after `new`; create a new entity if you need a different window.

#### Pausing the reaper

A command that waits on a person — `ah browser run-script` blocked in
`ah.requestHumanAttention` ([Browser-Command § Handing the page to a person](Browser-Automation/Browser-Command.md#handing-the-page-to-a-person))
— pauses the entity's reaper for as long as it waits, since the person may
take longer than the idle window. A pause is a marker file beside the
discovery file, `<id>.idle-pause.<pid>-<pid_start_time>`, holding a count:
pauses by the same process stack, and each resume undoes one. The host skips
the idle check while any marker's process is alive; a marker whose process
has exited is ignored and removed, so a crashed waiter never keeps an entity
alive. Resuming the last pause bumps `last_active_at`, so the idle window
restarts when the wait ends. Markers are files of their own, not fields of the
discovery file, so a concurrent `touch` (a read-modify-write of that file by
another `ah`) cannot drop a pause. Removing the entity removes its markers.
For a durable browser instance the holder is the `ah browser` that sent the
script, not the instance's host: the host only forwards the handoff to it,
and checks the same markers in its own idle loop.
(`ah desktop` sessions do not pause yet.)

#### Reaper trade-offs by kind

- **Browser** is cheap to recreate (a few seconds of Electron startup) and pricey to keep alive (200–400 MiB per Chromium tab). The 30 min default is aggressive on purpose.
- **Desktop** is expensive to recreate (a Wayland compositor or RDP session takes 10–60 s to come up) and similarly pricey to keep alive. The 30 min default is generous; for steady-state agent work `--idle-timeout 0` is the right call, and that's exactly what `ah agent start --with-desktop` selects.

The reaper runs in-process inside the entity's host. No daemon and no separate watchdog process is required. This is deliberately separate from the [`ah-background-proc`](../crates/ah-background-proc) auto-daemonization machinery, which assumes a single anchor process — the two lifecycle models did not share enough to justify a common implementation.

### On-disk discovery

Each entity writes a registration file at:

| OS      | Path                                                      |
| ------- | --------------------------------------------------------- |
| Linux   | `$XDG_RUNTIME_DIR/agent-harbor/<kind>-entities/<id>.json` |
| macOS   | `~/Library/Caches/agent-harbor/<kind>-entities/<id>.json` |
| Windows | `%LOCALAPPDATA%\agent-harbor\<kind>-entities\<id>.json`   |

`$XDG_RUNTIME_DIR` on Linux is tmpfs and cleaned at logout, so stale Linux files cannot survive a session. Other platforms reap by checking PID liveness on every `list` / `--new`.

The file is JSON, written atomically (write-to-tmp + rename):

```json
{
  "id": "b-7k2",
  "name": "claude-usage",
  "kind": "browser",
  "profile": "claude",
  "pid": 24913,
  "started_at": "2026-06-01T10:05:00Z",
  "started_at_monotonic": 12345678,
  "owner_pid": 24800,
  "owner_pid_start_time": 1234560,
  "rpc_endpoint": "unix:/run/user/1000/agent-harbor/browser-entities/b-7k2.sock",
  "capability_token": "cap_9f3a…",
  "generation": 1,
  "idle_timeout_seconds": 1800,
  "last_active_at": "2026-06-01T10:11:18Z",
  "schema_version": 1
}
```

Listing the directory and deserializing each file is the canonical way to enumerate alive entities. Files whose `pid` is not alive (or whose `started_at_monotonic` does not match the running PID's start time) are stale and reaped lazily by any `list` / `--new`. The CLI never relies on the file's mtime — only on the embedded `last_active_at` field, which the host updates on every RPC.

#### Discovery-file and RPC-endpoint hardening

The discovery directory carries an `rpc_endpoint`, owner PIDs, and a capability
token, so its integrity is a security boundary, not just a convenience index:

- **Restrictive permissions.** The `<kind>-entities/` directory is created `0700`
  (owner-only) and each `<id>.json` is written `0600`. The Unix-domain
  `rpc_endpoint` socket is created `0600` in that `0700` directory. On Windows the
  equivalent is an owner-only ACL on the directory and named pipe.
- **No-clobber, no-symlink creation.** The atomic write creates the temp file and
  the final file with `O_CREAT | O_EXCL | O_NOFOLLOW` (no-clobber, refuse to follow a
  symlink), so a pre-planted symlink or a squatted filename cannot redirect the write
  or trick a reader into opening an attacker-controlled path. The rename target is
  likewise validated to be a regular file, not a symlink.
- **Owner and canonical-path checks on read.** Before trusting a registration, a
  reader verifies the file is owned by the current uid, resides on the canonical
  per-user discovery path (resolved with no symlink components), and has the expected
  `0600`/`0700` mode. A file failing any check is ignored (treated as stale/foreign),
  never acted on.
- **Per-entity capability token.** Each entity mints a random, unguessable
  `capability_token` at `new` and stores it in the `0600` registration file. Every
  RPC to the entity MUST present the matching token; a caller that cannot read the
  `0600` file (i.e. is not the owning user) cannot obtain it. This binds RPC
  authority to filesystem ownership rather than to mere knowledge of the socket path.
- **Peer-credential validation on the RPC endpoint.** The host validates the
  connecting peer's Unix credentials (`SO_PEERCRED` on Linux, `LOCAL_PEERCRED` /
  `getpeereid` on macOS/BSD, the named-pipe client token on Windows) and accepts only
  a peer whose uid matches the entity owner, in addition to the capability token.
- **Trusted-launcher registration only.** A registration is honored only if it was
  created by the trusted launcher for this user (owner uid + canonical path + a
  launcher-signed/owned token). A registration file that appears without having been
  created through the launcher — wrong owner, off-path, missing/mismatched token — is
  rejected and reaped rather than adopted.

### Vocabulary across commands

| Concept              | `ah browser`                                                  | `ah desktop`                                                                                                                              |
| -------------------- | ------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------- |
| Entity noun          | instance                                                      | session                                                                                                                                   |
| Subcommand group     | `ah browser instance ...`                                     | `ah desktop session ...`                                                                                                                  |
| Targeting flag       | `--instance ID\|NAME`                                         | `--session ID\|NAME`                                                                                                                      |
| Fresh-spawn shortcut | `--new` (on per-target commands)                              | `--new` (on per-target commands)                                                                                                          |
| Env var              | `AH_BROWSER_INSTANCE`                                         | `AH_DESKTOP_SESSION`                                                                                                                      |
| Concurrency rule     | One alive instance per profile (Chromium user-data-dir lock). | Linux: unlimited (nested compositors); macOS/Windows: capped by the count of pre-provisioned executor accounts (one session per account). |

Beyond these differences each command provides its own subcommand surface. The set of lifecycle subcommands is identical:

```
ah <kind> <entity> new      [--name NAME] [--idle-timeout SECS]
                            [--start-shell] [--<kind>-specific options]
                            [--json]
ah <kind> <entity> list     [--json]
ah <kind> <entity> info     <ID|NAME> [--json]
ah <kind> <entity> attach   <ID|NAME>
ah <kind> <entity> shell    <ID|NAME>
ah <kind> <entity> kill     <ID|NAME>... | --all
```

Per-target commands (browser: `doctor`/`run-script`/`screenshot`/`dom`/`eval`/`network`; desktop: `tree`/`find`/`click`/`type`/`screenshot`/`launch`/...) all accept the same set of resolution flags: `--<entity> ID|NAME`, `--new`, and (where it makes sense) the profile/service filters that flow into the auto-create path.

### Auto-creation rules for per-target commands

When the default-resolution algorithm returns nothing for a per-target command, the CLI auto-creates an entity using the command-line arguments as the new-entity seed:

- `ah browser screenshot --profile claude --url X --output Y` → if no alive instance is reachable, create one for profile `claude`, run the screenshot, leave the instance alive for the idle window.
- `ah desktop screenshot --output Y` → if no alive session is reachable, create one using the platform default (Linux nested compositor; Windows first available executor account), run the screenshot, leave the session alive for the idle window. Where the default is the operator's own login session (macOS, or `AH_DESKTOP_SESSION_BACKEND=local`), nothing is created: the command fails and asks for `ah desktop session new` or `--new`, because such a session runs an automation server in the operator's real desktop.

Auto-created entities print their ID only when `--json` is set (the envelope's `<entity>_id` field) or when the user passes `--verbose`. Silent auto-creation is the default to keep one-shot invocations feeling one-shot.

`--new` skips the resolution algorithm entirely and always spawns; in that case the ID is printed to stderr (`Created browser instance: b-7k2` / `Created desktop session: sess-abc123`) before the command runs.

### Concurrency, locking, and stale cleanup

- The `--new` path acquires a kind-specific advisory lock before writing the registration file. For browser, the lock is at `<profile-root>/.ah-browser.lock`. For desktop, the lock is at the OS resource the session will own (the compositor socket name on Linux, the executor account record on macOS/Windows).
- If the lock is held by an alive process, `--new` fails with `EX_TEMPFAIL` (exit 75) and prints the existing entity's ID. The caller can target that one with `--<entity>` instead.
- If the lock is held by a dead process, the CLI cleans up the orphan, acquires the lock, and proceeds.
- `list` reaps stale registration files inline. A `<kind>-entities/*.json` whose `pid` is dead, or whose `started_at_monotonic` does not match the running PID's start time, is unlinked before the listing is returned.

#### Unique names and deterministic operation ordering

- **Unique names per kind/profile.** A friendly `name` is unique within its
  `(kind, profile)` scope. `new --name NAME` (and `attach`/rename targets) acquire the
  entity advisory lock, scan alive registrations, and fail with an
  **ambiguous/duplicate-name error** (`EX_TEMPFAIL`, exit 75) if the name is already
  live for that `(kind, profile)`, rather than creating a second entity that a
  `--<entity> NAME` lookup could resolve non-deterministically. A name lookup that
  nonetheless finds more than one match (e.g. across differing profiles when no
  profile filter is supplied) is an **ambiguous-name error** that lists the
  candidates, never an arbitrary pick.
- **Deterministic concurrent-op ordering.** Registry mutations (`new`, `attach`,
  rename, reap, `last_active_at` update) are serialized through the entity advisory
  lock and applied as `O_EXCL` temp + rename `generation`-CAS replaces (see
  [`attach`](#explicit-handoff-with-attach)). Concurrent operations therefore apply in
  a single well-defined order — each sees a consistent `generation` and either
  succeeds or is told to retry against the newer record — so there is no interleaving
  in which two writers both believe they won.

### Exit codes

Across both commands, these exit codes carry the same meaning:

| Code | Meaning                                                                    |
| ---- | -------------------------------------------------------------------------- |
| 0    | Success.                                                                   |
| 1    | Generic failure (script errored, command failed, etc.).                    |
| 2    | Health-check failure (`doctor`, `info` on a missing entity, etc.).         |
| 69   | `EX_UNAVAILABLE` — explicit target does not exist or is reaped.            |
| 75   | `EX_TEMPFAIL` — concurrency lock held by another alive entity.             |
| 124  | Per-command timeout (the RPC was abandoned; the entity remains alive).     |
| 137  | Entity OOM-killed (SIGKILL from kernel or from the host's own memory cap). |

### Future expansion (out of scope here)

- **Cross-reboot persistence.** Both kinds would need a stable discovery root (not `XDG_RUNTIME_DIR` for browser) plus a supervisor that can restart entities. Likely substrate: the Electron automation host for browser, the executor server for desktop.
- **Co-ownership.** A multi-shell / multi-agent attach model with reference counting instead of single-owner replacement.
- **Pinning to a service.** Today the ancestor walk treats all of a shell's entities equally. A future refinement could prefer entities whose bound profile/service matches the current command's intent.
- **MCP exposure.** A `<kind>_session_*` tool family on the MCP surface, with the entity ID as a session-like parameter so multi-step agent flows reuse one entity.

Updates to any of the above should land here first; the per-command specs should keep importing the same mechanism.
