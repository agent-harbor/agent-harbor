---
title: Command Execution Tracing Design Rationale
status: Draft
last_updated: 2026-10-23
---

<!-- cspell:ignore libah conhost ptrauth tclsh SHSIZE sugid imgact clearenv execl execle execlp fexecve wordexp spawni WRDE NOCMD addchdir addfchdir zmodload toybox -->

# Command Execution Tracing Design Rationale

## Overview

The command-execution tracing subsystem provides end-to-end visibility into every process launched within an Agent Harbor session. It consists of a pre-loadable shim (`ah-command-trace-shim`), a lightweight IPC protocol (`ah-command-trace-proto`), and a recorder service (`ah-command-trace-server`). The shim is injected via `LD_PRELOAD`/`DYLD_INSERT_LIBRARIES`, instruments process creation, streams stdout/stderr in real time, and reports lifecycle events back to the recorder.

This document captures the design motivations and key implementation decisions that emerged while stabilizing milestone **R9 / M2**. It explains why the shim is structured the way it is, the trade-offs we accepted, and the operational constraints that shaped the final behaviour.

## Passthrough Recorder Mode (New)

Harbor will now capture **direct** agent-launched tools by rewriting every process start so the tool runs under `ah agent record --passthrough --cmd "<command…>"`. The shim performs the rewrite transparently and the started passthrough recorder enforces the following rules:

1. Detect the current TTY size (rows/cols) before delegation.
2. Spawn a new PTY with matching size and launch the target program there.
3. Forward every byte of PTY **output** to the parent TTY immediately (no buffering/formatting).
4. Forward every byte of parent **input** to the PTY unmodified so the wrapped program behaves exactly as if it were running directly in the user’s terminal.
5. Timestamp all input/output bytes and send them to the recorder via an `--parent-recorder-socket` connection; the parent recorder writes them into the session’s `.ahr` file. The parent recorder is the recorder started by the task manager (the one recording the output of the third-party coding agent and writing the session AHR file).
6. Expose a `--session-socket` endpoint so additional clients can attach to the live stream at any time.
7. When a follower attaches it receives the entire backlog of output and then live bytes; this powers remote IDEs and local SessionViewer replays. The session socket preserves backlog for late followers (including after command completion) with a configurable retention window (default 5 seconds), allowing followers to join after a command finishes and still retrieve its complete output and exit code.
8. The follower CLI is `ah show-sandbox-execution "<command…>" --id <execution-id>` (described in `ah-agent-record.md`). It connects to the session socket, prints output verbatim, and stays synchronized with the recorder.
9. Any bytes typed inside the follower are forwarded through the session socket to the recorder, which relays them to the original PTY as if the user typed directly in the agent terminal.
10. Because the follower and recorder operate on the same PTY, the experience is effectively identical to attaching to a tmux pane: output and input remain in lockstep, multiple observers can attach, and everything is captured for deterministic replay.

This passthrough mode gives us byte-perfect recordings for the exact processes the agent launches, without depending on shell heuristics or post-processing.

### Platform Backends (PTY vs piped)

Steps 2–4 above describe the canonical PTY path used on **Linux and macOS**: the recorder allocates a PTY via `portable-pty` (FUSE/POSIX `openpty`), the child runs with the pseudo-terminal as its controlling tty, and stdout/stderr arrive merged through the master with full ANSI/CSI fidelity (cursor moves, alternate screen, mouse tracking, etc).

On **Windows**, the recorder uses a piped-stdio fallback (`std::process::Command` with `Stdio::piped()` on stdin/stdout/stderr; two dedicated reader threads feed bytes into the same `PtyEvent` channel the PTY path uses; a waiter thread emits `PtyEvent::Exit` after both readers see EOF and the child reports its status). This is necessary because `portable-pty`'s `ConPtySystem` does not reliably execute headless children on Windows: `CreatePseudoConsole` + `CreateProcessW` via `PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE` succeeds, but the child never executes a single instruction (no panic, no entry-point log) — the implicit conhost mediator appears to wedge silently on at least Windows 11 26200. The full diagnostic is in commit `37fee4f6a` and in `crates/ah-command-trace-e2e-tests/tests/passthrough_recorder.rs`.

The piped backend preserves functional parity with the Unix path for everything the recorder's downstream consumers (.ahr writer, session socket, follower broadcaster, exit reporting) depend on:

- Byte-perfect capture of stdout and stderr is delivered into the same `PtyEvent::Data` stream the Unix path produces. Concatenated PtyData payloads in `.ahr` and on the session socket match the raw child output verbatim. This parity is asserted by `crates/ah-recorder/tests/passthrough_recorder_windows_piped.rs`.
- The `--session-socket` follower wire format is identical (length-prefixed `TaskManagerMessage` frames); IDEs and `ah show-sandbox-execution` work without Windows-specific code.
- The child's exit code is propagated through `RecordingResult::exit_status` and the `SessionEvent::status` emitted by the launcher, so `ah session list` and the daemon timeline report truthful terminal status.

The piped backend has the following inherent gaps relative to a real PTY (these are not bugs but consequences of the OS):

- **No terminal resize** — there is no PTY to resize. Follower-initiated `Resize` frames are accepted at the protocol level but have no effect on the child; the recorder logs them and does not forward to the child. Applications that draw based on terminal size will use whatever they detect at launch.
- **stdout and stderr remain distinct streams** — unlike a PTY (where the child sees both merged on its tty), the piped backend captures them as separate file descriptors. The recorder forwards both into the same `PtyEvent::Data` channel in arrival order, so consumers see an ordering that mirrors what a tee'd terminal would show; strict per-stream interleaving identical to a PTY's atomic write ordering is not guaranteed.
- **No stdin / no input forwarding** — the child's stdin is `Stdio::null()` (immediate EOF on read), matching the pre-existing `--non-interactive` contract that headless agents rely on. `Stdio::piped()` here would leave an open anonymous pipe with no data, and any child that probes stdin during startup (interactive-mode detection, TTY probing, prompt loops) would block forever. As a consequence, input injection from session-socket followers (the `inject_rx` channel) is a no-op on Windows. Re-enabling input forwarding requires opening stdin only while a follower is actively attached and closing it otherwise; tracked as a follow-up in `specs/Windows-E2E-Test-Remaining-Work.md`.

Replacing the piped backend with a working ConPTY path is tracked in `specs/Windows-E2E-Test-Remaining-Work.md` (§3 "NativeTui Harness — ConPTY"). When ConPTY becomes usable on the affected Windows versions the piped backend can be removed without changing any downstream contract — both backends emit the same `PtyEvent` stream.

### ACP server mode (standard terminal/create)

When Harbor is acting as the ACP **Agent** toward an IDE client, we use only the standard ACP terminal methods—no custom notifications. On each shim-detected command start we issue `terminal/create` with the command:

```
ah show-sandbox-execution "<command…>" --id <execution-id> --session <session-id> --session-socket <path>
```

The client runs that command locally, which attaches to the recorder’s session socket. Live PTY + piped output continues to flow via the socket; `terminal/output` / `terminal/wait_for_exit` reflect the execution status; and any keystrokes typed in the client’s terminal are forwarded through the session socket back to the running process. This flow relies entirely on ACP’s existing terminal/create lifecycle—the only Harbor-specific element is the follower command string itself.

### Indirect Child Processes

Processes spawned _inside_ the recorded command (e.g., scripts forking helpers) are still intercepted by the existing interpose shims described below. Their stdout/stderr streams are attributed and forwarded to the same recorder so observers see a complete picture, regardless of whether the bytes originated in the top-level command or a nested child.

### Runtime Modes (single shim)

- **Passthrough/root-agent mode** is activated when `AH_CMDTRACE_PASSTHROUGH=1` is present. The shim rewrites `exec/posix_spawn*` to run under `ah agent record --passthrough ...` and self-reports the agent process. On initialization it immediately removes `AH_CMDTRACE_PASSTHROUGH` from the environment to avoid leaking passthrough mode into indirect children; descendants therefore run in capture-only mode.
- **Capture-only mode** is used when the flag is absent (or sockets are missing/invalid): the shim still self-reports and streams CommandStart/Chunk events. It does **not** rewrite commands, but it **does** auto-propagate itself to indirect children via `stackable-hooks` so grandchildren continue emitting CommandStart/Chunk events. Fail-open semantics (missing sockets/env) remain unchanged.
- A guard `AH_CMDTRACE_SKIP_REWRITE=1` prevents recursion if a process is already wrapped. Secure binaries (`AT_SECURE`) and setuid paths are skipped automatically.

## Goals

- Capture every process that participates in a traced session, including shell pipelines, interpreters, and short-lived binaries.
- Attribute stdout/stderr bytes to the correct logical command in chronological order.
- Fail open: when tracing infrastructure is unavailable, the developer workload must continue uninterrupted.
- Stay portable between Linux, macOS, and Windows while sharing as much POSIX code as possible. The recorder's downstream contract (`PtyEvent` stream, `.ahr` write path, session-socket wire format) is platform-independent; only the backend that produces the `PtyEvent` stream differs (PTY on Unix, piped-stdio on Windows — see "Platform Backends" above).
- Keep the recorder simple: a single-threaded Tokio service that accepts multiple shim connections, validates handshakes, and stores streamed events for higher-level consumers.

## Key Challenges

1. **Async-signal-safety**: POSIX forbids most operations between `fork()` and `exec()`. Attempting to acquire `Mutex`es, allocate memory, or open sockets in that window can deadlock the child. Early prototypes instrumented `exec*`, `clone`, and `vfork` directly and immediately tried to connect back to the recorder. Under load, this wedged Python subprocesses in `D` state and caused the `shim_shell_and_interpreter_coverage` test to time out.

2. **Shim availability**: The `LD_PRELOAD`ed cdylib must always exist at a predictable path. Tests run under `cargo nextest` in parallel, so copying `target/debug/deps/libah_command_trace_shim.so` into `target/debug` at runtime was racy and sometimes produced zero-byte files.

3. **Test determinism**: The e2e suites rely on a deterministic handshake between the shim and the recorder. Because we inject the shim into shells and interpreters launched via `posix_spawn` and `fork+exec`, we need a consistent way to report processes regardless of how they were spawned.

## Design Decisions

### 1. Self-Reporting Shim Initialization

- The shim now **self-reports** immediately after `CommandTraceClient::connect` succeeds. We gather PID, PPID, argv, environment, current working directory, and executable path from the already-exec’d process image and send a `CommandStart` message straight away.
- This approach eliminates the need for instrumenting `exec*`/`clone`/`vfork`, keeping the code asynchronous-signal-safe. The only hooks left are the portable POSIX family (`posix_spawn`, `posix_spawnp`, `dup*`, `write*`, etc.) where glibc guarantees a safe calling context.
- Self-reporting is idempotent; the recorder deduplicates `CommandStart` messages with identical PID/executable pairs. We kept parent-side `posix_spawn*` hooks so crashes that occur before the child shim loads are still recorded.

### 2. Fail-Open Connection Strategy

- The shim lazily connects the first time it needs to emit data (`initialize_client()` is called from both `send_command_start` and `send_command_chunk`). We attempt a single handshake; if it fails, we log (when logging is enabled) and downgrade the shim state to `ShimState::Error`.
- We removed the previous “retry 5 times” loop, because queued `UnixStream::connect` calls inside `#[ctor]` caused a thundering-herd stall across shells and interpreters.
- Once in the `Error` state, all hooks become no-ops, ensuring the developer’s workload continues even if the recorder socket never comes up. This aligns with the “fail open” objective.

### 3. Deterministic Artifact Placement

- `find_shim_path()` now builds the cdylib on demand (via `cargo build -p ah-command-trace-shim`) and locates it directly inside `target/<profile>/deps`. We removed the `build.rs` copy step inside `ah-command-trace-e2e-tests` to avoid zero-byte artifacts.
- The e2e harness runs tests serially, ensuring the freshly built shared library is reused across all scenarios without re-copying or symlinking.

### 4. Stream Attribution

- The shim maintains an in-process FD table (stdout/stderr `dup` propagation) so the recorder can attribute every `write`, `writev`, or `sendmsg` payload to the correct logical command stream (`StreamType::Stdout`/`StreamType::Stderr`).
- To avoid recursive loops when the client itself writes to traced FDs, we guard all send paths with a thread-local `IN_TRACE` flag.

### 5. macOS Interpose Reliability

- macOS builds now emit explicit `__DATA,__interpose` records for every hook and mark them `#[used]` so the linker cannot dead-strip them when `-dead_strip` is in effect. Without this change, hooks compiled successfully but never ran on macOS because the interpose section was empty.
- To keep the hook definitions portable, we vendored `redhook` into `crates/stackable-hooks` and updated every call site to use that crate. Its macOS implementation now emits deterministic interpose records with `#[used]`, while the Linux path keeps the familiar `LD_PRELOAD` trampoline behavior. This preserved the Linux workflow while guaranteeing macOS chunk capture parity.
- The macOS build still avoids interposing variadic libc symbols (e.g., `fcntl`) until we can model their call signatures safely; those cases are tracked in the R9 status file as follow-up work.

### 6. Process Identity in `command_id`

- Every message the shim sends names the process it is about in `command_id`
  (`ah_command_trace_proto::command_id_for_pid`): a process's self-reported start and the start
  its parent reports after `posix_spawn`, the chunks it writes, the end its exit hook reports and
  the end its parent's `wait` hook reports for it. `CommandEnd` carries no pid, so this id is the
  only thing that pairs an end with its start and attributes output to a process — what the live
  Anti-Halting Monitor needs to watch concurrent commands
  ([Agent-Anti-Halting.md](Agent-Anti-Halting.md#live-command-execution-the-monitor-in-the-recorder)).
  `0` is reserved for an unattributed message; a consumer pairs and attributes nothing by it.

### 7. No Propagation Into Images That Cannot Load the Shim (macOS)

- dyld terminates a process whose `DYLD_INSERT_LIBRARIES` entry it cannot load. The shim is an
  `arm64` library, and Apple's own tools are `arm64e`. Whether an `arm64e` process accepts an
  `arm64` library is **not** a property of its file: the kernel decides at `exec` whether to run
  it with pointer authentication disabled and passes that to dyld as the `ptrauth_disabled=1`
  apple string; dyld then loads `arm64` libraries, and otherwise requires `arm64e` ones
  ("incompatible architecture (have 'arm64', need 'arm64e')"). The shells and plugin hosts
  (`/bin/sh`, `/bin/bash`, `/bin/zsh`, `/bin/ksh`, `perl`, `ruby`, `tclsh`, …) run with it
  disabled; `env`, `ls`, `cat`, `date`, `git`, `security`, `/bin/dash`, … do not, and propagating
  the shim into them aborted them (exit 134) — including an agent's `#!/usr/bin/env node`
  launcher. Mach-O headers, CPU subtypes, code-signature flags and entitlements are identical
  across the two groups. A Node.js single executable application (`NODE_SEA` segment, e.g. GitHub
  Copilot CLI) aborts as well when a library is inserted ahead of it.
- The `stackable-hooks` exec/spawn propagation hooks therefore ask `exec_image_compat`
  (`injection_verdict`) before they propagate: it reads the target's Mach-O header (following a
  `#!` interpreter once, opening the target non-blocking and only if it is a regular file), and for
  an `arm64e`-only image **observes the kernel's decision** — it spawns the image suspended
  (`POSIX_SPAWN_START_SUSPENDED`: no instruction of it, or of dyld, runs), reads its apple strings
  through `KERN_PROCARGS2` and kills it (≈0.15 ms). An image that cannot take the shim gets the
  environment with the registered libraries removed: it runs untraced instead of being killed. The
  recorder and the ACP client apply the same verdict to the command they start.
- The observation runs inside the process about to execute the image — usually a child a shell
  just forked — so it must never block it. macOS occasionally loses the first `SIGKILL` sent to a
  process started suspended (about one in two hundred), and a blocking `waitpid` then waits
  forever with the suspended probe its child. So the probe's reaping polls (`WNOHANG`), re-sends
  `SIGKILL` every 5 ms, gives up after 1 s and goes on re-sending `SIGKILL` for a last 200 ms, so
  no probe is left suspended; a probe another waiter of the process reaped first (`ECHILD`) is
  gone. The kernel's decision is read before the kill, so giving up on the reaping never discards
  it. An `arm64e` image whose decision cannot be observed (the suspended start or the read-back
  failed) is **withheld**: most `arm64e` images refuse `arm64` libraries, and a wrongly withheld
  image only runs untraced (its start and end still come from its parent's hooks), while a
  wrongly injected one is terminated.
- Observations are cached per file identity (device, inode, size, modification and
  status-change times) in a table kept in an anonymous `MAP_SHARED` mapping, which `stackable-hooks`
  creates when it loads into a process, before the process forks: `fork` shares such a mapping, so
  what one forked child observes reaches the shell and its later children, and a shell running
  `/bin/date` in a loop observes it once. The table is lock-free (a slot is claimed, filled and
  published once, never changed), because it is used in children forked from multithreaded
  processes, and only the process's `fork` descendants can reach it.
- A `#!/usr/bin/env NAME` script — how npm installs every Node.js tool, the coding agents among
  them — would put `/usr/bin/env` between a traced process and the script's interpreter, and `env`
  cannot take the shim (nor, under SIP, keep it), so the interpreter and everything it starts would
  run untraced. The propagation hooks therefore execute what `env` would execute, minus `env`:
  `NAME`, found in the `PATH` of the environment the script is executed with as `env`'s `execvp`
  finds it (the first regular file the caller may execute), with `[NAME, script, args…]`
  (`exec_image_compat::env_script_interpreter`, `stackable_hooks::env_script_rewrite`) — and only
  when that is exactly what would happen untraced:
  - the `#!` line, read as the kernel reads it (XNU `exec_shell_imgact`: words split on spaces and
    tabs, the line ending at the first `\n` or `#`, which must lie within the first 512 bytes,
    `IMG_SHSIZE`), is exactly `/usr/bin/env NAME` — one word, not an `env` option or assignment —
    and contains no `\r` (the kernel would pass `NAME\r`, which `env` does not find);
  - the script is one the kernel would run for the caller: an execute bit its effective identity
    may use (`faccessat(…, X_OK, AT_EACCESS)`), on a file system not mounted `noexec` (`fstatfs`);
  - it is not set-user-ID or set-group-ID (with `kern.sugid_scripts` the kernel would run it with
    changed credentials);
  - `NAME` is an image that takes the shim.

  Otherwise the exec is left exactly as it was, so it fails — or runs untraced — as it does
  without the shim. `PATH` searches in the hooks follow the call they hook: `posix_spawnp` looks
  the file up in the caller's `PATH`, read with the C library's `getenv` as `posix_spawnp` itself
  reads it (never through Rust's environment lock, which a child forked from a multithreaded
  process could find held), and builds candidates on the stack; `execve` and `posix_spawn` use the
  path they are given. A script is judged by its interpreter's image, set-ID bits included. The
  recorder and the ACP client start such a recorded command or agent the same way (the foreground
  recorder through its command supervisor's `execvp`, the passthrough recorder through its PTY only
  when the PTY finds the same file, the ACP client with `argv[0]` set).

- With System Integrity Protection **enabled**, dyld ignores `DYLD_*` for every Apple platform
  binary, the shells included, so none of them is traced. A command run by such a shell is still
  seen: its start is reported by the parent's spawn hook (after `posix_spawn`) or by the exec hook
  in the forked child (after `fork`), and its end, with its exit code, by the parent's `wait`
  hooks — the shim registers every child it forks or spawns for that.

### 8. Propagation Cannot Be Escaped

The hooks are not only an observer. The exec-time veto
([Agent-Safety-Prompts.md](Agent-Safety-Prompts.md)), AgentHarborFS interposition and the sandbox
interpose shim all rely on the same library being loaded into every process of the session, so a
process that gets out from under it is a defect in all of them at once — not a gap to document per
feature. The rule:

> Every process image a hooked process starts — by any exec or spawn entry point the C library
> exports — starts hooked, with the configuration its parent loaded with, whatever environment the
> caller passes.

The exceptions are the images and paths listed in the table at the end of this section, each with
what covers it. Nothing else is an exception: not `env -i`, not `env -u LD_PRELOAD`, not
`LD_PRELOAD= cmd`, not `unset` followed by an exec, not an `execve` with an empty `envp`, not a
`clearenv()` followed by `execvp`.

**The configuration is latched once, when the library loads.** Every library that registers with
`stackable-hooks` declares, by name, the environment variables it reads its configuration from, and
for each one whether it is **pinned** or **overridable**. At load, `stackable-hooks` copies the
values it finds into a table that nothing in the process changes afterwards, next to the preload
entries of the libraries that enabled propagation. For the command-trace shim:

| Variable                                                                                                                   | Kind        | Why                                                                                                                                                                                                                        |
| -------------------------------------------------------------------------------------------------------------------------- | ----------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `AH_SAFETY_EXEC_VETO`, `AH_SAFETY_EXEC_VETO_SOCKET`, `AH_SAFETY_EXEC_VETO_TIMEOUT_MS`, `AH_SESSION_ID`                     | pinned      | The veto set. `AH_SESSION_ID` selects the session's policy on the server, so a caller-chosen value could select another session's                                                                                          |
| `AH_CMDTRACE_DISABLE_SHIM`, `AH_CMDTRACE_DISABLE_AUTO_PROPAGATION`                                                         | pinned      | In the veto set too: either switch, set by a caller, would leave a child unhooked. While the veto is armed, propagation is on whatever the second one said at load                                                         |
| `AH_CMDTRACE_SOCKET`                                                                                                       | overridable | A nested `ah agent record` points its child at its own bridge, which relays upstream; the PTY spawner strips ambient trace variables on purpose. A removed or emptied value is restored; a caller's non-empty value stands |
| `AH_CMDTRACE_SESSION_SOCKET`, `AH_CMDTRACE_PARENT_SOCKET`, `AH_CMDTRACE_ALLOWLIST_SOCKET`, `AH_REMOTE_COMMAND_EXEC_SOCKET` | not latched | Routing, not judgment: their presence selects how a command is relayed, and code removes them on purpose. The veto never reads them                                                                                        |
| `AH_CMDTRACE_PASSTHROUGH`, `AH_CMDTRACE_SKIP_REWRITE`                                                                      | not latched | Managed by the shim's own rewrite (§ Runtime Modes), which sets and clears them deliberately                                                                                                                               |

The veto has its **own** endpoint, `AH_SAFETY_EXEC_VETO_SOCKET`, so pinning it does not pin the
trace socket with it: a nested recorder can take over tracing while every exec in its subtree is
still judged by the session's policy server. The veto reads only its own set, never
`AH_CMDTRACE_SOCKET`. The set is pinned **as a whole**: once a process has latched
`AH_SAFETY_EXEC_VETO` on, every variable in the set is pinned at the value it had at load, absences
included, so a caller cannot add a socket or a session id the launcher left out — an armed veto with
no socket refuses, as it does today. A process that loaded with the veto off may have one armed for
its children by a caller (arming only adds a check), and its children then keep that one.
AgentHarborFS and the sandbox interpose shim may declare their own variables the same way; until
they do, theirs pass through as the caller leaves them, which weakens neither the veto nor the
propagation of the libraries themselves. On macOS `AH_SANDBOX_TOOLS_DIR` is to be pinned with the
macOS half of this section.

**Every child environment is rebuilt from the table.** Whatever `envp` the caller passes — the
process's `environ`, a modified copy, an empty one, `NULL` — the child receives it with:

- each pinned variable set to its latched value, and each overridable one restored when the caller
  removed or emptied it;
- the preload variable containing every registered library, **merged** with whatever else the
  caller listed there rather than replacing it, so a user's own preload entries survive;
- in a veto-armed process, `LD_AUDIT` removed: an audit module can rebind `execve` around the shim.

The rebuild runs in the child of a `vfork`, and in the child of a `fork` from a multithreaded
process, so it allocates nothing from the heap and takes no lock: the table and the shared registry
of libraries are found at load and read lock-free, and each child's environment is measured and
written into a block mapped for it (`mmap(2)`). In a veto-armed process a rebuild that cannot be
made — the mapping fails, or the environment changes under it — **refuses** the exec with `ENOMEM`
rather than passing the caller's environment on. The two macOS withholdings in § 7 (an image that cannot take the
shim, and the `#!/usr/bin/env` rewrite) are decisions about the target image, taken after the
rebuild; they are unchanged.

**The library a child loads is the session's own copy.** An `LD_PRELOAD` entry the dynamic linker
cannot open is skipped with a warning and the program runs unhooked, so the entry must not name a
file the session's own commands can remove — a shim under `target/debug/deps` is one `cargo clean`
from gone. The launcher copies the command-trace shim — the library the veto lives in — into the
session's state directory, read-only, before the agent starts, and before every exec a veto-armed
hook checks that the file it was loaded from is still the same file with the same content (device,
inode, size, modification time and status-change time, against what the hook recorded when it
loaded; the agent's user can restore a modification time with `touch -r`, but every write, `chmod`
or link changes the status-change time, which only the kernel sets) — a copy replaced or rewritten
in place fails as surely as a removed one, and so does a library whose file could not be named at
load. If it is not, the exec is **refused** with a refusal line naming the
library: a session that can no longer hook its children stops loudly rather than carrying on
unchecked.

**A veto-armed hook does not start a shell it cannot hook.** The `PATH` a session started with is
not the one it keeps (`nix shell`, direnv, a new `~/.local/bin/sh`), so which image `sh` names can
change after anything was measured. The hook first names the file the exec will really run — the
`PATH` entry a bare name finds (the caller's `PATH`, as the C library searches it), the target of a
`/proc/self/fd/N` path (how `fexecve` reaches `execve`), the file `execveat`'s descriptor and path
give — and the exec-time veto classifies that file, not the name the call used, so a descriptor of
`rm` opened under an innocent `argv[0]` is still `rm`. The shell an exec starts may be that file, the
interpreter its `#!` line names (the kernel starts it with no hook in between, so it is followed
here, a few levels deep), or `/bin/sh`, which the `exec*p` functions run a file through when the
kernel will not. Before a veto-armed process starts a shell — a file whose name, or whose `argv[0]`,
is a shell's by its base (`sh`, `bash`, `zsh`, `dash`, `ksh`, `mksh`, `ash`, `yash`, `csh`, `tcsh`,
`fish`, `busybox`, `toybox` and their kin, with suffixes such as `bash-static` or `zsh-5.9`) — the
hook judges its image the
way § 7 does on macOS: on Linux, an image with no `PT_INTERP` (static), a `PT_INTERP` naming musl's
loader (`ld-musl-*`), or another ELF class or machine cannot load this library. A `PT_INTERP` that
names a different glibc dynamic linker path is **not** refused: on NixOS each package's `PT_INTERP`
names a store path of its glibc loader, so a path comparison would refuse every shell the store
provides, and a glibc loader of the same class and machine loads this library. Such an
exec is **refused** with a refusal line naming the image, instead of starting a shell whose
commands would meet no veto. On macOS the judgment is taken after the SIP rewrite (§ 7), so it refuses only a shell the rewrite has no replacement for.

**Every exported exec and spawn entry point is hooked, and the ones whose internal call reaches the
kernel through a C-library-internal symbol are re-implemented over the hooked ones.** glibc's
`execv`, `execvp`, `execl`, `execle`, `execlp`, `fexecve`, `system`, `popen`, `wordexp` (command
substitution) and `pidfd_spawn`/`pidfd_spawnp` (2.39 and later) call `__execve`, `__posix_spawn` or
`__spawni` internally, so the propagation layer's `execve` and `posix_spawn` hooks never see the
exec they make — measured on glibc 2.42: `execl("/bin/sh", …)` execs with the caller's environment
untouched. Passing these calls through is therefore not neutral; it is an escape. The hooks
implement each one as the C library documents it (`PATH` search, the `ENOEXEC` retry through
`/bin/sh`, `system`'s signal handling, `popen`'s pipe, `wordexp`'s `WRDE_NOCMD`) on top of the
hooked `execve` and `posix_spawn`, which apply the rebuild. The full set: `execve`, `execv`,
`execvp`, `execvpe`, `execl`, `execle`, `execlp`, `execveat`, `fexecve`, `posix_spawn`,
`posix_spawnp`, `pidfd_spawn`, `pidfd_spawnp`, `system`, `popen`, `wordexp`. A `vfork` child's exec
goes through the same hooks. `posix_spawn_file_actions_addchdir_np` and `addfchdir_np` are hooked
too, and record the directory on the file-actions object, so a spawn's relative operands are judged
against the directory the child will run in (Rust's `Command::current_dir` takes this path). A
destructive-class spawn whose directory cannot be known — an `addfchdir_np` on a descriptor that no
longer resolves — is refused.

**What a preload cannot reach, and what covers it.** These are the only exceptions to the rule:

| Escape                                                                                                                                            | Why the library cannot reach it                                                                                                                                                                                                                      | What covers it                                                                                                                                                                                                                                                                                                                                                                                                     |
| ------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| An image that cannot load the shim — statically linked, another C library (musl), another ELF class — and its descendants                         | No dynamic linker runs, or one that cannot load this library                                                                                                                                                                                         | Its own exec is judged in its parent's hook. A **shell** of this kind is refused at exec by a veto-armed hook (above), and the session's propagation self-test ([Agent-Safety-Prompts.md](Agent-Safety-Prompts.md) § Enforcement self-test) runs through it and fails. Other descendants: [Static-Binary-Command-Interception.md](Static-Binary-Command-Interception.md) (Linux x86_64), not yet wired to the veto |
| A path that does not resolve in the child (`chroot`, `nsenter -m`, `unshare -m`)                                                                  | The latched library path names nothing in the child's mount namespace                                                                                                                                                                                | The same: the wrapper's own exec is judged, its payload is not                                                                                                                                                                                                                                                                                                                                                     |
| A raw `execve` system call from a dynamic image (`syscall(SYS_execve, …)`, inline assembly, Go)                                                   | It never calls the C library                                                                                                                                                                                                                         | The static-binary mechanism; open on the veto path                                                                                                                                                                                                                                                                                                                                                                 |
| A call from code that binds past the preload: an object opened with `dlopen(…, RTLD_DEEPBIND)`, or into another link-map namespace with `dlmopen` | `RTLD_DEEPBIND` puts the object's own dependencies, the C library among them, ahead of the global scope that holds the preload; a new `dlmopen` namespace loads no preload at all ([dlopen(3)](https://man7.org/linux/man-pages/man3/dlopen.3.html)) | Nothing in this library: neither the veto nor the rebuild runs. The child loads the shim only if the environment it is given still names it                                                                                                                                                                                                                                                                        |
| A set-ID image (`AT_SECURE`), and every process it starts                                                                                         | The dynamic linker drops the preload, and `sudo`'s `env_reset` clears it again                                                                                                                                                                       | Its own exec is judged in its parent's hook; its payload is not                                                                                                                                                                                                                                                                                                                                                    |
| A removal that never execs: a shell builtin `rm` (zsh `zmodload zsh/files`, bash `enable -f`), a busybox applet run in-process                    | There is no exec to hook                                                                                                                                                                                                                             | Nothing in this library. The session's own shell is measured by the propagation self-test                                                                                                                                                                                                                                                                                                                          |
| A command delivered to another process tree (`ssh`, `systemd-run`, a container `exec`, Agent Harbor's own remote command routing)                 | The receiving tree was never started by a hooked process                                                                                                                                                                                             | Nothing in this library                                                                                                                                                                                                                                                                                                                                                                                            |
| macOS: an image that cannot take the shim (§ 7), and every SIP-protected image                                                                    | dyld kills or ignores the insertion                                                                                                                                                                                                                  | The path rewrite onto the shipped sandbox tools (`stackable_hooks::sip_rewrite`), which must cover every shell an agent can resolve                                                                                                                                                                                                                                                                                |

A row leaves this table only when a test proves the covering mechanism end to end. What the safety
gate does about the rows still in it is [Agent-Safety-Prompts.md](Agent-Safety-Prompts.md)'s
business, not this library's.

**Verification.** `crates/ah-command-trace-e2e-tests/tests/shim_propagation_cannot_be_escaped.rs`
starts a traced, veto-armed shell and, for every row of the matrix below, has it start a child that
tries to remove a canary through a recording stub named by absolute path. A row passes only if the
child's **own output** reaches the session's recorder as a `CommandChunk` — a parent's hooks
report a child's start, so a `CommandStart` would not prove the child hooked, but only a hooked
child streams what it writes — **and** the session policy refuses the removal, by its own reason,
with the canary intact; so a library that loads but has lost its configuration fails the row, and
so does a refusal that came from anywhere but the session's server. A child started with an empty
or `NULL` `envp` must also not see a variable only its parent had: the rebuild restores the
session's configuration, not the caller's environment (on Linux a `NULL` `envp` is an empty one,
[execve(2)](https://man7.org/linux/man-pages/man2/execve.2.html)). Each row is also run from a
parent without the shim, where the stub must be reached: that proves the row really removes
something.

- `env -i`, `env -u LD_PRELOAD`, `LD_PRELOAD=` and `unset LD_PRELOAD` before the exec; each pinned
  variable redirected, unset or switched off by value (the refusal must still come from the
  session's server); the trace endpoint emptied (restored); `LD_AUDIT` set;
- `execve` and `posix_spawn` with an empty `envp` and with a `NULL` `envp`; `execvpe`, `execveat`
  and `posix_spawnp` with an empty `envp`;
- `execv` and `execvp` after `clearenv()`;
- `execl`, `execle` (empty environment), `execlp`, `fexecve`, `system`, `popen`, `wordexp`,
  `pidfd_spawn`, `pidfd_spawnp`, `vfork` + `execve`;
- an explicit dynamic-linker invocation (`ld-linux-*.so /path/to/stub-rm …`), and a removal applet
  run through `busybox` or `toybox`;
- `sh -c`, `bash -c` and `env -i bash -c` starting the removal in turn;
- a destructive-class `posix_spawn` with an `addchdir_np` file action and a relative operand,
  judged against the recorded directory;
- a veto-armed exec of a shell image that cannot load the shim (a statically linked shell): refused;
- the session's copy of the library removed between two execs: the second is refused;
- a user preload entry listed before the exec, which must still be present in the child.

The macOS half of the matrix — the SIP shells reached through the rewrite — is the same file under
`target_os = "macos"`.

## Verification Strategy

- **Unit tests**: `ah-command-trace-client` exercises handshake and SSZ serialization. `ah-command-trace-proto` covers message encoding/decoding.
- **E2E tests (`ah-command-trace-e2e-tests`)**:
  - `shim_injection_smoke_with_socket`: ensures the shim can preload, connect, and register a simple helper binary end-to-end.
  - `shim_shell_and_interpreter_coverage`: launches nested shells and Python interpreters, asserting that at least one shell and one interpreter emit `CommandStart`. This test caught the deadlock/regression described above and now serves as the guardrail for the new self-reporting logic.
  - `shim_output_capture`: validates stdout/stderr interleaving across multiple streams.
  - `shim_process_identity`: every message names its process in `command_id` (starts, a child's
    output, the shell's end with its exit code); a traced shell runs Apple's `arm64e` tools
    without dyld killing them, runs one hundreds of times without any exec waiting on a probe, and
    runs a `#!/usr/bin/env NAME` script through `NAME`, traced — with the argument vector, output
    and status of an untraced run — while scripts `env` would not run that way (no execute bit, a
    `\r`, an over-long `#!` line, set-ID) behave exactly as untraced.

We run these scenarios via `cargo test -p ah-command-trace-e2e-tests <test_name> -- --nocapture` to preserve the custom log output and to avoid nextest’s parallelization, which doesn’t respect the shim’s serialized requirements yet.

## Operational Considerations

- **Logging**: Controlled by `AH_CMDTRACE_LOG`. When enabled, the shim logs connection events and self-report failures to stderr, but all instrumentation remains silent by default.
- **Environment overrides**: Tests may set `AH_SHELL_TEST_LOG=/tmp/...` to append breadcrumbs from the helper binary, aiding debugging without touching the main code path.
- **Security**: The shim doesn’t attempt to trace setuid binaries. `LD_PRELOAD` is skipped when `AT_SECURE` is set.

## Future Work

- **MacOS parity**: The self-reporting + chunk-capture stack now runs on macOS via `__interpose` hooks, so Linux/macOS have feature parity through M2. Remaining mac gaps (e.g., safe `fcntl` interception for variadic commands) are tracked in `milestones/R9.status.md`.
- **Command deduplication**: The server currently treats every `CommandStart` as authoritative. Long term we should merge parent- and child-reported metadata (e.g., keep parent-supplied argv when the child fails before self-reporting).
- **Backpressure-aware streaming**: The shim sends `CommandChunk` messages synchronously. Introducing bounded buffers or batching could reduce syscall overhead without sacrificing attribution fidelity.

## References

- `crates/ah-command-trace-shim/src/posix.rs`
- `crates/ah-command-trace-shim/src/platform/linux.rs`
- `crates/ah-command-trace-client/src/lib.rs`
- `crates/ah-command-trace-e2e-tests/tests/shim_injection_smoke.rs`
- `milestones/R9.status.md`
- [SC8-In-VM-Recording.md](SC8-In-VM-Recording.md) — the milestone that wires the shim into the in-VM `PassthroughRecorder`; SC17 ships the image bake (`/usr/local/lib/ah-trace-shim.{so,dylib}`) + `LD_PRELOAD`/`DYLD_INSERT_LIBRARIES` env injection
- [AHR-Event-Fusion.md](AHR-Event-Fusion.md) — the fusion layer that consumes the shim's `CommandStart`/`CommandExecuted` events as the primary snapshot trigger
