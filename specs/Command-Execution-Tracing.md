---
title: Command Execution Tracing Design Rationale
status: Draft
last_updated: 2026-12-24
---

<!-- cspell:ignore libah conhost ptrauth tclsh SHSIZE sugid imgact putenv clearenv replacee replacees execl execle execlp fexecve wordexp spawni WRDE NOCMD addchdir addfchdir zmodload toybox ISFIFO pipefs vmsplice PIPESTATUS ahsbx memcheck callgrind helgrind cachegrind -->

# Command Execution Tracing Design Rationale

## Overview

The command-execution tracing subsystem provides end-to-end visibility into every process launched within an Agent Harbor session. It consists of a pre-loadable shim (`ah-command-trace-shim`), a lightweight IPC protocol (`ah-command-trace-proto`), and a recorder service (`ah-command-trace-server`). The shim is injected via `LD_PRELOAD`/`DYLD_INSERT_LIBRARIES`, instruments process creation, streams stdout/stderr in real time, and reports lifecycle events back to the recorder.

This document captures the design motivations and key implementation decisions that emerged while stabilizing milestone **R9 / M2**. It explains why the shim is structured the way it is, the trade-offs we accepted, and the operational constraints that shaped the final behaviour.

## Requirements

### CET-REQ1: SIP-protected shells are handled by stackable-hooks' drop-in replacement binaries `[status:approved]`

Operator requirement (2026-11-11), verbatim: "This is already a known problem and one addressed
at the stackable hooks level through a set of binaries that are shipped by stackable hooks which
act as drop in replacement for the SIP-protected system binaries".

Stated as an outcome: on macOS, a protected system binary an agent's processes execute
(`/bin/sh`, `/bin/bash`, the coreutils, …), and one a launcher starts as the recorded command or
the agent, is executed as the plain-`arm64` drop-in replacement Agent Harbor ships for it, so the
command-trace shim stays loaded through it and what it runs is traced, whatever the host's SIP
state and whichever pointer-authentication decision the kernel makes for Apple's image. A
protected binary with no replacement is withheld the shim and observed from its parent.
Rationale: the live Anti-Halting Monitor, request capture and the exec-time veto all depend on
the shim reaching what an agent runs, and agents and their wrappers run almost everything through
`/bin/sh` and `/bin/bash`. Observed: `crates/ah-cli/tests/live_anti_halting_record.rs` passes on
macOS 26.5.1 with SIP enabled, including the REST executor's launch shape (an MCP server started
with `/bin/bash -c 'exec …'` is released at its first JSON-RPC message) and the ACP agent the
REST shape launches through `/bin/sh -c 'exec "$0" "$@"'`. Mechanism: § 7, "Drop-in replacements
for the protected system binaries".

<a id="pipeline-byte-counts"></a>

### Pipeline byte counts (CET-REQ2 – CET-REQ7): the gap

Operator requirement (2026-11-24), verbatim: "You should build the gaps that were identified."

The gap these six requirements close: the WebUI draws a shell pipeline's stages with each
stage's exit status and the bytes on each pipe
([Activity-Feed-Presentation.md AFP-REQ7](Activity-Feed-Presentation.md#afp-req7-a-pipeline-reads-as-a-shell-line-its-stages-and-pipes-expand);
`webui/shared/src/lib/activity-feed/feed-items.ts` `pipelineOf`), read from the
`pipeline_stages` field of the command's `tool_result` event
(`SessionToolResultEvent.pipeline_stages_json` in `crates/ah-rest-api-contract/src/types.rs`).
Nothing in production fills that field. Observed (2026-11-24, from the code): the only
constructor that sets it, `SessionEvent::tool_result_with_metrics`, is called by contract and
e2e tests only; every production `tool_result` (`ah-agents` `recorder_ingest.rs`,
`ah-tui` `record.rs`, `ah-rest-server` `acp_bridge.rs`, `executor.rs`) is built with
`SessionEvent::tool_result`, which leaves it `None`. The tracer reports process starts
(`CommandStart`), process ends (`CommandEnd`: exit code and signal), every write a process makes
to its stdout or stderr (`CommandChunk`, sent from the `write`, `writev` and `sendmsg` hooks for
descriptors the shim's fd table maps to stdout/stderr) and file writes (`FileWrite`). It does not
say which pipe a descriptor is, does not count reads, and does not group processes into a
pipeline. The `REC_PIPELINE_*` records [ah-agent-record.md](ah-agent-record.md) § "Pipeline
capture" describes do not exist in the code. So the feed falls back to the stages it parses
from the command text, with no byte counts and only the last stage's exit code (FST-28).

The six requirements are owned here because the counts can only be taken by the tracer (the
shim inside each stage's process); the consumers are named in each. They apply on Linux and
macOS. On Windows the shim (`crates/ah-command-trace-shim/src/platform/windows.rs`) hooks
`CreateProcessW` and the write paths but not the pipe handles a shell hands its children, so a
Windows command carries no `pipeline_stages` (CET-REQ7) until a Windows requirement is added.

<a id="cet-req2"></a>

### CET-REQ2: The tracer counts the bytes through each pipe of a shell pipeline, and each stage's exit `[status:proposed]`

Stated as an outcome: for a command an agent runs whose shell script is one pipeline of two or
more stages (`a | b | c`), the recorder knows, for each stage in pipeline order: the bytes the
stage wrote to its stdout (for every stage but the last, the bytes written into the pipe after
it), the bytes it read from its stdin pipe (every stage but the first), and how it ended (its
exit code, or the signal that killed it).

- **Stages.** The _pipeline's shell_ is the shell process the command's script runs in (the
  tool call's `bash -c …` / `sh -c …`, or the shell an agent's wrapper `exec`s or `eval`s the
  script in). Its stages are its direct children whose stdout and stdin are linked by pipes: the
  stdout pipe of stage _k_ is the stdin pipe of stage _k + 1_. The chain is ordered by those
  links, first stage being the one whose stdin is not a pipe of the chain. Children of the shell
  that are not on the chain (a `$(…)` substitution, a command before `&&`) are not stages. A
  process a stage starts (`xargs grep …`, `sh -c` inside a stage) is not a stage; what it writes
  into the stage's pipe counts for the stage (counts are per pipe, see below). A script that
  runs no chain of two or more stages, or more than one chain (`a | b && c | d`, `a | b; c | d`),
  produces no stages in this requirement (CET-REQ7).
- **Pipe identity.** Each shim, when it self-reports (§ 1, after exec, outside the fork-to-exec
  window), `fstat`s descriptors 0 and 1 and, for each that is a FIFO (`S_ISFIFO`), reports the
  pipe's identity `(st_dev, st_ino)` in a new message `CommandStdio { command_id, stdin_pipe:
Option<PipeId>, stdout_pipe: Option<PipeId> }`, appended last to the `Request` union of
  `crates/ah-command-trace-proto/src/messages.rs` so every existing selector keeps its index.
  - Linux: an anonymous pipe is an inode of `pipefs`; both ends `fstat` to the same
    `(st_dev, st_ino)` for the pipe's lifetime.
  - macOS: both ends of a `pipe(2)` pipe `fstat` to the same `st_ino`. This is relied on only
    once `pipe_ends_share_an_identity` (below) passes on the macOS CI host; if it does not, the
    pipeline's shell is the source instead: a new `pipe`/`pipe2` hook in it records each pipe's
    two descriptors, and the `posix_spawn_file_actions_adddup2` and `dup2` hooks it already has
    record which child got which end on 0 and 1 (a fork child's `dup2` record is a fixed-size
    write on the connection the `fork` hook opened, as § 1 requires).
  - The shim's fd table keeps each descriptor's pipe identity, cached at first use and updated
    by the `dup*`, `close`, `close_range`, `closefrom` and `fcntl(F_DUPFD*)` hooks it already has,
    so a `2>&1 |` stage's stderr writes into the pipe count as the pipe's.
- **Bytes written** into a pipe are the sum of the successful writes any traced process makes to
  a descriptor of that pipe: `write`, `writev`, `sendmsg` (hooked today), and on Linux `splice`,
  `vmsplice`, `tee` and `sendfile` whose destination is the pipe (new hooks that count the
  returned length only). Writes to fd 1 and 2 already travel as `CommandChunk`, one per write;
  a write to a pipe on any other descriptor, and a Linux zero-copy write, is counted in the
  `PipeIo` message below. The last stage's stdout is usually not a pipe of the chain (it is the
  tool's capture); its count is the stdout writes of its process and the processes it starts,
  from their `CommandChunk`s.
- **Bytes read** out of a pipe are the sum of the successful reads any traced process makes from
  a descriptor of that pipe: `read`, `readv`, `recvmsg`, and on Linux `splice` and `tee` whose
  source is the pipe (new hooks).
- **`PipeIo`.** The shim sends counts that do not travel as `CommandChunk` in a new message
  `PipeIo { command_id, pipe: PipeId, direction: Read | Write, bytes, last: bool, timestamp_ns }`
  (appended last to `Request`), a fixed-size frame built on the stack like `CommandEnd`'s
  (§ 9: a read may happen in a signal handler). `bytes` is the delta since the previous frame for
  that descriptor. Frames are coalesced to at most one per 50 ms per descriptor while I/O keeps
  arriving; the `close`, `close_range`, `closefrom`, `exit` and `_exit` hooks flush them with
  `last: true`. A process that ends without a `last` frame for a pipe it used (killed by a
  signal) may have lost up to 50 ms of counts, so the recorder reports the counts that needed it
  as unknown (CET-REQ7); it never guesses.
- **Exit.** A stage's exit is the `CommandEnd` of its process (the stage's pid; a stage that
  `exec`s keeps its pid). A stage killed by a signal has `exit_code` `128 + signal` (what the
  shell's `$PIPESTATUS` holds, so SIGPIPE under `| head` reads `141`) and `signal` set.
- **Unobservable stages.** A stage whose image did not load the shim (a statically linked
  binary, a protected binary with no drop-in replacement, § 7), or that the image judge
  (`crates/ah-command-trace-shim/src/image_judge.rs`) finds makes its own system calls (a Go
  binary), cannot be counted. Its pipe's counts from the other end still are (the writer's
  count of pipe _k_ does not need the reader). A count that needed the unobservable process is
  unknown.

Observed by: `crates/ah-command-trace-e2e-tests` tests, each run on Linux and macOS:
`pipeline_counts_bytes_on_each_pipe` (`head -c 10 /dev/zero | tr '\0' a | wc -c`: stage 1
writes 10, stage 2 reads 10 and writes 10, stage 3 reads 10 and writes 3 (`10` and a newline); all
exit 0); `pipeline_stage_killed_by_sigpipe` (`yes | head -c 5`: stage 2 writes 5 and
reads at least 5, stage 1 has `exit_code` 141 and `signal` 13 and an `output_bytes` of at least
stage 2's `input_bytes`); `pipeline_counts_a_stages_children_and_2_to_1`
(`(echo a; sh -c 'echo b' >&2) 2>&1 | cat`: the pipe carries 4 bytes); and
`pipe_ends_share_an_identity` (the two ends of one `pipe(2)` report one `PipeId`, two pipes report
two).

<a id="cet-req3"></a>

### CET-REQ3: The command's result event carries the counts as `pipeline_stages` `[status:proposed]`

Stated as an outcome: the `tool_result` session event of an agent's shell tool call whose
command ran a pipeline (CET-REQ2) carries `pipeline_stages`, one element per stage in pipeline
order, in the shape of the contract type `PipelineStage`
(`crates/ah-rest-api-contract/src/types.rs`, mirrored in `js-libs/rest-client/src/types.ts`):

| Field          | Type                  | Meaning                                                                                                                                              |
| -------------- | --------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------- |
| `command`      | string                | The basename of the program the stage's process last `exec`ed (`grep`); for a stage that ran in a forked shell without `exec`, the shell's (`bash`). |
| `exit_code`    | integer, omitted      | The stage's exit code (`128 + signal` when killed). Omitted (Rust `None`, TS `null`/absent) while the stage has not ended, or when `skipped`.        |
| `output_bytes` | integer (bytes)       | Bytes the stage wrote to its stdout: for every stage but the last, the bytes written into the pipe after it (CET-REQ2).                              |
| `skipped`      | boolean               | `false` for every stage of a pipeline (every stage of `a \| b` runs). Kept for the `&&`/`\|\|` chains a later requirement may cover.                 |
| `input_bytes`  | integer (bytes), opt. | **New, optional.** Bytes the stage read from its stdin pipe. Omitted for the first stage and when unknown.                                           |
| `signal`       | integer, opt.         | **New, optional.** The signal number that killed the stage. Omitted when it exited.                                                                  |

`command`, `exit_code`, `output_bytes` and `skipped` are the existing fields, unchanged in name,
type and unit. `input_bytes` and `signal` are approved by the operator (2026-11-25, verbatim: "Add
both"); the producer that fills them is not built yet. They are additive: added to the Rust `PipelineStage` with
`#[serde(default, skip_serializing_if = "Option::is_none")]` and to the TS interface as optional
fields; a reader that does not know them ignores them (neither type denies unknown fields, and
`feed-items.ts` reads only the fields it knows). The element is carried as the event's
`pipeline_stages_json` bytes, built by `SessionEvent::tool_result_with_metrics`. The event's own
`exit_code` stays the command's exit (the shell's), as today.

- **Who joins them.** The recorder (`ah agent record`, `crates/ah-tui/src/record.rs`, which runs
  the `CommandTraceBridge`) matches the tool call to its pipeline's shell by the tool call's
  `command` argument, as Proxy-Driven-Command-Routing's allowlist does
  (`ah_cmdtrace_allowlist::Allowlist::take_match`: the normalized command is a substring of the
  shell's normalized argv), taking the first unmatched shell started after the `tool_use`. It
  builds the `tool_result` with `tool_result_with_metrics` when the stages are known. The join is
  one more correlation of the event-fusion buffer ([AHR-Event-Fusion.md](AHR-Event-Fusion.md),
  `crates/ah-recorder/src/event_fusion.rs`, keyed by `tool_use_id`): a `tool_result` waits for its
  pipeline's last `CommandEnd` at most 500 ms, then is written without the field (CET-REQ7).
  It is written once; no later event amends it.

Observed by: `pipeline_tool_result_carries_pipeline_stages` in
`tests/e2e-tests/acp-client-runs-scenario` (a scenario whose agent runs the first command of
CET-REQ2's test: the `tool_result` in the recording's AHR has three `pipeline_stages` with the
counts and exit codes above, `command`s `head`/`tr`/`wc`), and a contract round-trip test
`pipeline_stage_optional_fields_round_trip` (an element without `input_bytes`/`signal`
serializes without them and parses back equal; one with them keeps them).

<a id="cet-req4"></a>

### CET-REQ4: The ACP bridge forwards `pipeline_stages` unchanged `[status:proposed]`

Stated as an outcome: a tool result that crosses ACP keeps its `pipeline_stages` byte for byte.

- When Harbor is the ACP agent (§ "ACP server mode"), the `tool_call_update` that completes a
  shell tool call carries the stages as `_meta["agent.harbor"].pipelineStages`: the same JSON
  array as the session event's `pipeline_stages`, its elements' field names unchanged
  (snake_case, as the contract type serializes them; not re-cased into the camelCase of the
  `pipelineStep` structure of [ACP.extensions.md](ACP.extensions.md)).
- The REST server's ACP bridge (`crates/ah-rest-server/src/acp_bridge.rs`: the JSON
  `tool_call_update` arm and the typed `acp::ToolCallUpdate` arm, both of which call
  `SessionEvent::tool_result` today) builds the `tool_result` with
  `tool_result_with_metrics`, passing that array through as `pipeline_stages` without parsing it
  into fewer fields; an update without it gives an event without the field.

Observed by: `acp_bridge_forwards_pipeline_stages` (an update with a two-stage
`_meta["agent.harbor"].pipelineStages`, including an unknown extra field, becomes a `tool_result`
whose `pipeline_stages` JSON equals the input array; an update without it has no
`pipeline_stages` key).

<a id="cet-req5"></a>

### CET-REQ5: REST serves `pipeline_stages` on the live event and in the session's history `[status:proposed]`

Stated as an outcome: the `tool_result` event carries `pipeline_stages` on the session's SSE
stream (`GET /api/v1/sessions/{id}/events`), in its filtered history
(`…/events?type=tool_result`), and in the paginated history
(`GET /api/v1/sessions/{id}/events/history`), the same array in each, including after a server
restart (the event is stored with the field and replayed from the store). See
[REST-Service/API.md § Logs and Events](REST-Service/API.md#logs-and-events).

Observed by: `session_history_keeps_pipeline_stages` in `crates/ah-rest-server/tests` (an event
added with two stages is returned with them by the SSE stream and both history endpoints, before
and after the server is restarted on the same store).

<a id="cet-req6"></a>

### CET-REQ6: The fixture converter carries `pipeline_stages` from a recording into the WebUI fixtures `[status:proposed]`

Stated as an outcome: `scripts/ahr-to-webui-fixtures.py`'s `feed_events` copies the
`tool_result`'s `pipeline_stages`, when it is a non-empty list, onto the `tool_execution` it
builds from the `tool_use` + `tool_result` pair, every element and field as recorded; only the
`command` strings go through the `Scrubber`. It never makes stages up: a result without the field
gives a `tool_execution` without it. The docstring's mapping table says so.

Observed by: a recorded fixture run (`scripts/record-webui-fixtures.sh`) whose scenario runs a
pipeline yields a `tool_execution` with `pipeline_stages` in the generated feed, and the feed
story of that recording shows the byte counters (AFP-REQ7's component test, on recorded data);
a unit test of `feed_events` over a hand-written wire (one result with stages, one without)
checks both cases.

<a id="cet-req7"></a>

### CET-REQ7: Counts that are not known are absent, never zeros `[status:proposed]`

Stated as an outcome: a reader can tell "not measured" from "nothing flowed".

- A `tool_result` has no `pipeline_stages` key at all when: the command was not a pipeline of
  two or more stages (CET-REQ2 "Stages"); the session ran without the shim, or with a tracer
  older than CET-REQ2 (no `CommandStdio`); the platform is Windows; the join timed out
  (CET-REQ3); or any stage's `output_bytes` is unknown (an unobservable writer,
  CET-REQ2). `output_bytes` is a required field, so a stage whose count is unknown cannot be
  sent as `0`; the whole field is left out and the WebUI shows its parsed stages with `stage
results not recorded` (AFP-REQ7).
- Within a sent element, an unknown `input_bytes` is omitted, not `0`; `exit_code` is omitted
  only for a stage that has not ended.
- An empty array is never sent.

Observed by: `pipeline_stages_absent_without_counts` (a non-pipeline command, a session without
the shim, and a pipeline whose middle stage is a statically linked binary each give a
`tool_result` with no `pipeline_stages` key, and no element anywhere has `output_bytes: 0`
unless the stage wrote nothing: `true | cat` has stage 1 `output_bytes: 0` with stage 2
`input_bytes: 0`).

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
- **Propagation adds the shim to a child's preload list; it never replaces the list.** The `stackable-hooks` propagation hooks that take an environment (`execve`, `execveat`, `execvpe`, `posix_spawn`, `posix_spawnp`) give the child an `LD_PRELOAD` (`DYLD_INSERT_LIBRARIES` on macOS) that keeps every entry of the value in the environment it is started with, unchanged and in their order, and appends the shim only when no entry names it already (by the same path, or by another path to the same file; glibc's loader splits the variable on colons and spaces, dyld on colons). A tool that preloads its own library into the processes it starts — a filesystem monitor, a sanitizer runtime, rr's preload library, a second tracer — therefore works the same inside a session as outside it, and its library keeps the place the tool gave it (ahead of the shim, unless the tool put it after an entry naming the shim). A child whose environment has no `LD_PRELOAD` gets one naming the shim alone, as before this rule: that is the propagation this mode guarantees, and it is what keeps a command traced when its parent built a fresh environment for it. The exec calls that take the environment from `environ` (`execv`, `execvp`, which `env -u LD_PRELOAD` uses) pass it on unchanged, so there a removed `LD_PRELOAD` stays removed. Whether an explicit removal should opt a child out of tracing for every exec call is not decided here (it is an open question in the 2026-11-04 issue about the shim replacing a child's `LD_PRELOAD`); `AH_CMDTRACE_DISABLE_AUTO_PROPAGATION` and `AH_CMDTRACE_HIDE_PRELOAD_ENV` are the opt-outs the shim reads.
- **A child can leave the session by saying so.** A hooked `execve`, `execveat`, `execvpe`, `posix_spawn` or `posix_spawnp` whose environment carries `AH_CMDTRACE_DISABLE_AUTO_PROPAGATION` (any value) starts the child without the shim: on Linux only this shim's own preload entries are removed while every other library (including co-loaded isolation shims) is kept in its place and other enabled libraries continue to propagate (on macOS and iOS, own-library-only stripping is gated behind `cfg(ah_shim_own_strip_macos)`; default builds keep standard macOS behavior). The variable is the one that already turns propagation off in a process that carries it, so the whole subtree below the marked child stays outside the session. It is for children that must not run under the shim and cannot be given a clean environment any other way, because `env -u LD_PRELOAD` and `env -i` do not help (the shim puts itself back): the private `sshd` of a test fixture, the hook harness that checks what a command receives. **It is honoured only where the shim opts in, and the shim opts in only when no exec veto is configured** (`stackable_hooks::auto_propagation::honour_leave_marker`, called from the Linux and macOS initializers; a process that never opts in, and an armed one, `latched_env::armed`, ignores it): in a veto session a child that could name its way out of the hooks would meet no veto. Windows (Detours) does not read the marker. On Linux (and on macOS/iOS when `cfg(ah_shim_own_strip_macos)` is enabled), the rebuild for a marked child uses a mapped environment block without heap allocation or large stack buffers; default macOS/iOS builds keep the standard rebuild path. Hooks and tests that run in such a session still see the shim and must tolerate it. Tests: `stackable-hooks` `auto_propagation::tests::a_marked_child_is_started_without_the_registered_library`, `an_unmarked_child_still_gets_the_registered_library`, `an_armed_process_ignores_the_marker`; `ah-command-trace-shim` `tests/child_preload_preservation.rs::a_marked_child_gets_no_shim_and_keeps_its_other_preloads`.
- A guard `AH_CMDTRACE_SKIP_REWRITE=1` prevents recursion if a process is already wrapped. Secure binaries (`AT_SECURE`) and setuid paths are skipped automatically. The guard is read from the environment of the launch itself, not only from the calling process's: a `posix_spawn*` hook runs in the parent, so a launch whose own environment carries the guard (Agent Harbor's launches of the capture wrapper and of `ah tui acp-client`, which must run locally) is started as given whether it is made with `execve` after `fork` or with `posix_spawn`. In allowlist mode a guard in a child's environment is instead a leak from a denied helper and is removed (Proxy-Driven-Command-Routing.md).

### Several copies of the shim

A process can be given two copies of the shim: two files of one build (cargo's `deps/` artifact and the copy it places one level up), or two builds (an installed shim and a development one). This happens when a launcher inside a traced process gives its child a shim of its own while the process's own shim propagates itself onto the same spawn, which is what `ah tui acp-client` under a recorder did with its ACP agent, and `llm-api-proxy raw-tls-mitm-launch` under a session with its child.

- **A launcher reuses the shim it runs under.** Every launcher that injects the shim into a child first looks for a command-trace shim loaded into its own process (among every image the loader lists, one whose file is named as the shim's artifact; not the first image exporting the stackable-hooks registry, which may be another library built on stackable-hooks) and gives the child that file. Propagation then finds the file already named and adds nothing, so the child loads one copy. The order is the same in each: the launcher's explicit setting (`--shim`, `AH_COMMAND_TRACE_SHIM`, `AH_CMDTRACE_SHIM_PATH`, whichever it reads), then the loaded shim, then its search of the build and install paths. An explicit setting still wins even when it names another file than the loaded shim: it is used as given, with no warning and no deduplication, and the child then loads both copies (on Linux each hook runs twice); a test that names its own shim and is run from a session does this. The lookup is one function, `ah_command_trace_proto::shim_artifact::loaded_in_process` (dyld's image list on macOS, `dl_iterate_phdr` on Linux, nothing elsewhere), used by `llm-api-proxy raw-tls-mitm-launch`, `ah`'s MITM wrapper (its `--shim`), `ah agent start`, the macOS sandbox, `ah agent record`, `ah tui acp-client` and the PTY agent runner (`ah-agents`). This is the operator's 2026-11-05 decision: the child runs the outer session's shim version. Test: `crates/ah-command-trace-e2e-tests/tests/launcher_reuses_loaded_shim.rs`.
- **macOS: exactly one copy is active.** dyld chains the interposers of one function in load order: every image's calls reach the copy loaded last, and each copy's own calls reach another copy (a copy is not interposed by itself). With both copies running hooks, a hook's own libc call — the spawn hook's probe of an `arm64e` target, a `posix_spawn` — ran the other copy's hooks, which called back into the first, until the stack overflowed (`SIGSEGV`). Each copy therefore decides at load, from the images dyld loaded, whether it is alone, the **active** copy (the last loaded copy of the same library, identified by the file name of its install name, `LC_ID_DYLIB`) or **inactive**. An inactive copy registers no hooks and no propagation entry, its dispatchers pass every call straight to the real function, and the shim does not initialise in it (no recorder connection, no self-report, no preload hiding). The active copy finds the real function by following the copies' `__interpose` tuples (each later copy's replacee is the previous copy's dispatcher). A process with two copies is therefore traced and reported exactly as with one; children still inherit both entries of `DYLD_INSERT_LIBRARIES` (the caller's value is kept as given, above), and the same copy is active in them. Two different libraries built on stackable-hooks (the command-trace shim and the AgentHarborFS interpose shim) are not copies of each other and both stay active. A copy loaded later with `dlopen` finds the copy already active (each copy keeps its decision in a section of its own, `__DATA,__stk_copy_role`, which the others read) and is inactive beside it, so the process is still traced once. A copy deciding while another is loaded cannot leave both active: a copy that would run its hooks beside others first claims each earlier copy that is still undecided as inactive, and each copy sets its own role only if no claim got there first, both with compare-and-swap on that copy's one cell, so exactly one wins and no copy waits for another (which, under dyld's loader lock, could deadlock). In that race the copy loaded later can win: the launch copy then passes calls through, and only the calls dyld routes to the later copy are traced. The race needs a thread that loads a copy with `dlopen` before the launch copy has decided in its constructor, a thread started by an earlier initializer: code of the process's own running before `main`, which the trust argument below already covers. A copy built before the role section cannot be seen as active or claimed, and a current copy loaded beside it with `dlopen` is elected by load order as before (`crates/stackable-hooks/DESIGN.md`, macOS, "Several copies"). The election trusts the images in the process: a library inserted after the shim under the shim's install name, exporting the registry, makes the real shim inactive. That gives a process nothing it lacks already — such a library is code of its own running before `main`, which can make its system calls directly — and is weaker than the documented ways out of an exec check (a shell started with a scrubbed environment, a program that makes its own system calls; `specs/Agent-Safety-Prompts.md`, "Coverage gaps the implementation must close or document"), so command tracing stays observability and the exec-time veto defence in depth behind the sandbox, as before.
- **Linux** keeps both copies' hooks: ELF interposition binds every copy's calls, a hook's own libc calls included, to the first copy's dispatcher, so one reentrancy guard sees them all; the real function is found past every copy (`DESIGN.md`, Linux). Each hook then runs once per copy (a command is reported twice), which the launcher rule above avoids for the launches Agent Harbor makes unless an explicit setting names a second file.

### Build-tool monitors beside the shim `[status:approved]`

> Approved, 2026-12-04, by the operator, Zahary Karadjov (relayed by
> rq-reform-mgr). Proposed 2026-12-01, following the operator's decision of
> the same day on coordinating Agent Harbor's shim with a build tool's
> filesystem monitor.
>
> Amended 2026-12-04 by rq-ahsbx during implementation: a launch that
> withholds the blessing marks the child, and the shim does not restore a
> blessing into a marked child; a socket not yet bound, in a directory the
> launching account owns, counts as served by that account; a daemon started
> from a session is marked withheld, while the shim still restores the trace
> socket and the shim into it; whitespace in a path is refused; the shim
> restores a blessing only when it names the socket the process inherited and
> the child is given the libraries. The list of launchers follows the
> implementation. After a second review the same day: `ah server
drop-privs-exec` decides again as the account it drops to; a socket not yet
> bound counts as served only when no other account can write its directory;
> a relative client path is refused, not made absolute; a preload is split
> exactly as the platform's loader splits it, and a command-trace shim named
> by a shim-path setting is a client under any file name; a value that is
> not valid Unicode is withheld and marked; the PTY spawn decides for every
> recorder path. Reported to the operator.
>
> Decided 2026-12-06: the re-injection of a dropped blessing (Propagation)
> was confirmed by the operator, Zahary Karadjov (relayed by rq-reform-mgr).

**Why Agent Harbor sets a reprobuild variable.** Agent Harbor requires no
particular build system or development tool. It does know the quirks of
popular ones, and it makes sure the sandbox does not interfere with them.
Reprobuild is such a build system. In the operator's words: "it can
definitely set a reprobuild-specific ENV variable that tells reprobuild to
treat the daemon connection properly. This variable is enabled by default and
it's harmless for users that are not using reprobuild." The variable below is
therefore set by default in every launch that preloads the shim. A process
that runs no such monitor ignores it.

A build tool can preload its own filesystem monitor into the commands it
runs, to record what each command reads and writes. reprobuild's monitor is
one such tool. The command-trace shim is then loaded beside the monitor in
every traced process. The two coordinate in two ways:

- **Shared hooks.** Both hook through one registry
  ([Stackable-Hooks-Coordination-ABI.md](Stackable-Hooks-Coordination-ABI.md)).
- **A blessed endpoint.** The monitor still observes what the shim does from
  inside its own hooks (that document, § 3). This includes connecting to the
  command-trace server and reading its configuration variables. The monitor
  must therefore be told which daemon connection and which libraries belong
  to Agent Harbor, so it can attribute those operations to them instead of
  counting them as the command's own inputs or entropy.

**The variable.** Every launcher that gives a process the command-trace shim
also gives it:

```
REPRO_MONITOR_BLESSED_DAEMON=endpoint=unix:<AH_CMDTRACE_SOCKET's absolute path>;client=<absolute path of each library Agent Harbor preloads>[;client=…]
```

- **One endpoint:** the command-trace socket the same launch sets as
  `AH_CMDTRACE_SOCKET`.
- **The clients:** one `client` entry for each distinct library Agent Harbor
  puts in `LD_PRELOAD` or `DYLD_INSERT_LIBRARIES` for that launch, in preload
  order and without repeats. Agent Harbor injects at most three: the
  command-trace shim, the sandbox interpose shim and the AgentHarborFS
  interpose shim where a branch is bound. The paths are the files as
  preloaded. A relative path is refused, never made absolute: the loader
  resolves it against each process's own working directory, which the
  launcher cannot know. The monitor refuses a value with more than three
  clients, so a launch that would name more, for example because a process
  carries two files of the command-trace shim, does not set the variable and
  logs why.
- **The endpoint's identity:** the command-trace socket is created by, owned
  by and served by the account that the traced command runs as. In a sandbox
  that maps user namespaces, the socket's owner and the server's credentials
  map to the command's own uid inside the namespace. The monitor checks both
  at connect time against the command's `getuid()`. A launch whose socket is
  served by another account does not set the variable. Agent Harbor checks
  this where it decides the value: the socket must be a socket, not a
  symbolic link to one, owned by the launching account. A socket not yet
  bound counts as served by that account when its directory is a directory
  that account owns and no other account can write (no group or other write
  permission), since only that account can bind there.
- **What Agent Harbor guarantees:** no path in the value contains `;`, `=`
  or whitespace (glibc's loader splits a preload value on spaces as well as
  colons, so such a path is not the file preloaded), and there are no
  patterns. A socket or a client path that is not valid Unicode cannot be
  written byte for byte, and is refused the same way. A launch whose paths
  would break this does not set the variable, and logs why. It never sets a
  malformed value.
- **The monitor's side:** the grammar's other rules, and the checks the
  monitor makes at connect time, are the monitor's own specification.
  Examples are refusing an unknown key or a second endpoint, and checking the
  socket's owner and the peer's credentials.

**One function builds the value, and one decides it.**
`ah_command_trace_proto::monitor_blessing::value(endpoint, clients)` spells
the value. `monitor_blessing::decide` decides it from a launch's final
environment: its `AH_CMDTRACE_SOCKET`, and every Agent Harbor library its
final preload names, inherited ones included. The preload is split exactly
as the platform's loader splits it: at colons and spaces on Linux
([ld.so(8)](https://man7.org/linux/man-pages/man8/ld.so.8.html), `LD_PRELOAD`),
at colons only on macOS (dyld, `DYLD_INSERT_LIBRARIES`). A library is
recognised by its file name, or because the launcher put it there itself, or
because a shim-path setting names it (`AH_CMDTRACE_SHIM_PATH`,
`AH_COMMAND_TRACE_SHIM`, `AH_CMDTRACE_CONNECT_REDIRECT_SHIM`;
`monitor_blessing::SHIM_PATH_ENVS`), so a command-trace shim under another
file name is still a client. All variables are read as raw bytes. Every place
that rewrites the preload variable or the trace socket calls it, so the value
is never spelled by hand and never describes another launch's preload. Those
places are:

- the recorder's PTY spawn, which decides for every command a recorder
  starts: `ah tui record`, the passthrough recorder
  (`compose_recorder_env`, which the in-VM local services use) and the remote
  session daemon's routed commands. A recorder names the libraries it put in
  the preload (`PtyRecorderConfig::blessing_known_libraries`). The REST
  executor's launches are blessed there too: the executor passes its socket
  to the recorder it starts, which relays to it and gives the agent its own;
- `ah server drop-privs-exec`, which the in-VM recorder runs the agent
  through: after dropping to the agent's account it decides again, as that
  account, so a socket the recorder's account serves is not blessed;
- the command-trace bridge of the ACP agents;
- an agent's launch and exec, including `ah agent start` inside a recorder,
  the PTY agent runner and the remote LLM proxy's launch;
- the sandbox launcher, and its setup helper, which starts without the
  AgentHarborFS interpose shim and decides its own blessing for what it
  still loads; the workload gets the caller's preload, blessing and marker
  back, absences included;
- `llm-api-proxy`'s shim injection;
- `ah branch exec` and the AgentHarborFS interpose mode.

A launch that cannot be blessed (no trace socket, a socket not served by the
launching account, a path the value cannot carry, more than three clients)
gets no value. When it preloads an Agent Harbor library, it also sets
`AH_CMDTRACE_MONITOR_BLESSING_WITHHELD=1`, which marks the blessing withheld
on purpose (`monitor_blessing::WITHHELD_ENV`); a launch that sets a blessing
removes the marker.

**Propagation.** The variable propagates like the shim.

- It is a session variable (`ah_core::session_shim_environment`): a daemon
  started from a session is spawned without it and marked withheld. An `ah`
  running under the session's shim still has the shim restore the trace
  socket and the shim into that daemon (§ 8), but not the blessing.
- The shim declares it **overridable** in `latched_env` (§ 8), following the
  trace socket. A child whose caller removed or emptied it gets the value
  back, as it gets the shim back, but only when all of these hold: the value
  names the socket the process inherited (a blessing of another socket is
  passed on as the caller leaves it, never restored); that socket was present
  when the shim loaded; the child's socket is still that one; the child is
  given the libraries (the shim's strip path restores no blessing); and the
  child is not marked withheld.
  This re-injection is decided: confirmed by the operator, Zahary Karadjov,
  2026-12-06 (relayed by rq-reform-mgr). Without it, a child whose caller
  dropped the variable would lose the blessing its action's root has.
- A caller's own non-empty value stands, and Agent Harbor does not rewrite it.

**Who decides whether the blessing holds.** Agent Harbor only sets the
variable. The monitor decides whether to honour it, and it fails closed:

- The monitor's host writes a pin from the value in the environment it
  starts an action with, before that action's root runs. Agent Harbor
  writes no pin and reads none.
- A process whose own value differs from its action's pin is not blessed,
  and the monitor records the difference. A pin the monitor cannot verify
  blesses nothing.
- The override above therefore serves the monitor's rule: a child whose
  caller dropped the variable gets back the launch's value, which is the
  value its action's root started with, so it still matches the pin. A
  caller that changes the value diverges from the pin, and the monitor
  refuses it. An Agent Harbor session started inside a monitored action
  sets a new value, and the monitor refuses that value too. Agent Harbor
  does not work around either refusal: both are the outcome the monitor's
  rules require.
- Nothing in Agent Harbor depends on the blessing. Without it the shim's
  connection is counted as the command's own, which costs the build tool a
  cache entry and nothing else.

**Tests:**

- `monitor_blessing::tests::value_names_the_endpoint_and_every_client`;
- `…::tests::a_path_with_a_separator_sets_no_value`;
- `…::tests::more_than_three_clients_set_no_value` (and its control,
  `…::tests::three_clients_set_a_value`);
- `crates/ah-command-trace-e2e-tests/tests/monitor_blessing.rs`: a traced
  `sh -c 'env -i sh -c "printenv REPRO_MONITOR_BLESSED_DAEMON"'` prints the
  launch's value, on Linux and macOS;
- `session_shim_environment` tests: a daemon spawned from a session does not
  carry the variable and is marked withheld;
- `monitor_blessing::tests::decide_blesses_an_own_socket_and_every_agent_harbor_library_preloaded`,
  `…::decide_withholds_an_endpoint_not_served_by_this_account`,
  `…::decide_without_a_library_or_a_socket`, `…::apply_to_env_list_sets_or_marks`,
  `…::names_endpoint_compares_the_endpoint_bytes`,
  `…::a_path_with_whitespace_sets_no_value`,
  `…::a_non_unicode_socket_or_client_is_withheld_and_marked`,
  `…::preload_entries_split_as_the_loader_does`,
  `…::a_shim_named_by_a_setting_is_a_client_whatever_its_file_name`;
- `latched_env::tests::a_follower_whose_anchor_was_absent_at_load_is_not_restored`,
  `…::a_follower_is_not_restored_where_the_launcher_withheld_it`,
  `…::the_strip_path_restores_no_follower`;
- e2e `a_withheld_blessing_stays_withdrawn_in_children` and
  `a_blessing_of_another_socket_is_not_restored`, against the real shim and
  trace server;
- end to end, each failing when its launcher's decision is deleted: the PTY
  spawn (`crates/ah-recorder/tests/pty_monitor_blessing.rs`), the remote
  session daemon's routed commands (`m3_command_exec.rs`), the setup
  helper's restore for the workload
  (`crates/sandbox-core/tests/monitor_blessing_e2e.rs`), `ah branch exec`
  and `ah sandbox --fs-snapshots agentharborfs-interpose`
  (`branch_exec_interpose.rs`), the interpose mode (`shared_fs_tests.rs`),
  `llm-api-proxy`'s injection, an agent's launch (`ah-agents` `traits.rs`),
  and `drop-privs-exec` (`drop_privs_exec_blessing.rs`, run as uid 0).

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
- This approach means a process's own start never has to be reported from inside `exec*`, `clone` or `vfork`. The `exec*` hooks that exist (the exec-time veto, the passthrough and relay rewrites, the start of an image that cannot load the shim) run in the fork-to-exec window under the rule below.
- Self-reporting is idempotent; the recorder deduplicates `CommandStart` messages with identical PID/executable pairs. We kept parent-side `posix_spawn*` hooks so crashes that occur before the child shim loads are still recorded.
- **Between `fork` and `exec` the shim takes no lock that another thread could hold, reads no environment through the standard library, and opens no connection.** The exec hooks (and `close`, `dup*`, `fcntl`, `_exit`) do run in that window: a fork+exec child reports its exec from the `exec*` hook (the only report of an image that cannot load the shim), and Rust's `Command` forks instead of using `posix_spawn` whenever a `pre_exec` closure is set, which the `jobserver` crate does for every rustc and clippy-driver cargo starts. A child forked from a multithreaded process has only the forking thread, so a lock another thread held at the fork stays held in it forever, and the child keeps every descriptor it inherited, close-on-exec ones included, until it execs: a cargo child that waited on the shim's state mutex in its `close` hook kept the flock'd `target/debug/.cargo-lock` and the write ends of its siblings' output pipes, so cargo never saw those pipes close, never reaped the exited rustc and clippy-driver processes, and the build hung. Therefore:
  - the `fork` hook holds the shim's state mutex (the stdout/stderr map) across the real `fork` and releases it on both sides, as a `pthread_atfork` prepare/parent/child triple would, so a child inherits it unlocked. It never waits on it without bound, because the forking thread may hold it itself (a `fork` from a signal handler that interrupted a hook): it tries it for at most 100 ms, sleeping between tries (from 10 µs, doubling to 1 ms) rather than yielding, only once when re-entered from inside the shim, and forks without it if it could not take it. A `fork` of a large multithreaded process holds the mutex for as long as the kernel takes to copy its address space, and a waiter that kept yielding stayed runnable and took CPU time from the forking thread on a host with no idle CPU, so every `fork` grew slower. A hook re-entered from inside the shim (another library's fork handler, the client closing its own descriptor), and any hook on the forking thread of a child, only tries that lock; every other update of the map tries it for the same bounded time and in the same way, never with a blocking wait (§ 9). Nothing else waits on that mutex: the recorder's socket path, fixed once the shim is Ready, is read without it, so a thread connecting while another thread forks is neither delayed nor, after the bound, left without a connection. The spawned-child table and the queue of undelivered ends have no lock to inherit (§ 9); the child clears its copies;
  - for a parent with more than one thread (`num_threads` in `/proc/self/stat` on Linux, `pthread_is_threaded_np` on macOS), the `fork` hook opens, before the fork, the recorder connection the child will report its exec on; the child adopts it and is marked as already self-reported, so it never connects, builds a client configuration or collects its own environment. If that connection cannot be opened the child reports nothing and its start is seen only if the image it execs loads the shim. A thread such a child starts later has left the window (a fork+exec child starts none) and connects as in any other process; the forking thread of a child that never execs keeps only the adopted connection. A child of a single-threaded parent (a shell) connects as before;
  - in any forked child the hooks read the environment with the C library's `getenv` instead of Rust's `std::env`, whose lock `std::process::Command` leaves read-held in its children (a queued writer then blocks every reader, and a removal blocks outright), and, while the child still has only the thread that forked it, remove a variable (the consumed passthrough marker, a cleared skip guard) by editing `environ` in place: every entry for the name is dropped by moving the later pointers down over it, NULL terminator included, with no allocation and no lock (a child that never exec'd and has started threads of its own has left the window and uses `unsetenv`, whose lock its other threads take too). They never call the C library's environment setters (`setenv`, `unsetenv`, `putenv`, `clearenv`) in the window, because those are not fork-safe: glibc guards them with a private lock that `fork` does not reset in the child, so a child forked while another thread was inside one of them — the shim's own exec hook consuming the marker in the parent among them — waited in `unsetenv` for ever. `getenv` takes no lock;
  - configuration the exec hooks would otherwise initialise lazily (the exec-time veto's) is latched by the shim's constructor;
  - the `stackable-hooks` propagation registry is read without its lock (it only grows, at its head, with release/acquire publication), and its address is resolved once.

  Allocation is not on that list: glibc's `fork` takes every `malloc` arena lock before it forks and resets them in the child, and macOS's libmalloc does the same, so `malloc` cannot wait on another thread there (the propagation hooks must build the child's environment array in any case). Two exec-time exchanges remain by design, both only when their feature is on and both bounded by a socket timeout rather than a lock: the exec-time veto's verdict for a destructive-class command (`specs/Agent-Safety-Prompts.md` § "Exec-time veto") and the passthrough allowlist's per-exec match. Regression tests: `crates/ah-command-trace-shim/tests/fork_exec_window.rs` and, for the environment, `crates/ah-command-trace-shim/tests/fork_exec_environment.rs`.

### 2. Fail-Open Connection Strategy

- The shim lazily connects the first time it needs to emit data (`initialize_client()` is called from both `send_command_start` and `send_command_chunk`). We attempt a single handshake; if it fails, we log (when logging is enabled), the event is not reported, and the next event tries again.
- We removed the previous “retry 5 times” loop, because queued `UnixStream::connect` calls inside `#[ctor]` caused a thundering-herd stall across shells and interpreters.
- **A connection asks for a send buffer that holds one frame, so reporting never waits on the recorder.** A `CommandStart` carries the traced process's whole environment, which in a Nix development shell is about 190 KB, and macOS gives a unix stream socket an 8 KiB send buffer (`net.local.stream.sendspace`). On a unix socket it is the sender's buffer, not the reader's, that bounds a write: at the default one `CommandStart` becomes dozens of partial writes, each waiting for the recorder to drain the one before, and every traced process start pays that wait. Measured on macOS 15.5 against a reader that delays 1.5 s, a 187 KB write waits for all of it with the default buffer and returns in 0.0 ms with 1 MiB; loading the shim and binding its interposed symbols, by contrast, cost nothing measurable. This sizing is what keeps a client from waiting on a recorder that has stalled; it is **not** a per-`exec` speedup. While the recorder drains promptly it never stalls at all: 187 KB through the default buffer is about 23 sequential writes that together take about 2 ms, some 95 µs each, and sizing the buffer up does not measurably change that distribution (mean 5.5 ms against 5.0 ms, median 2.3 ms against 2.1 ms, n=40 interleaved). The 24 blocking waits per `exec` that the issue first attributed to tracing are the kernel's own cost of `exec`ing with a large environment: they are unchanged with no shim loaded, and fall to 4 for a 27 KB environment in every arm (`issues/2026-11-22-the-command-trace-shim-costs-130ms-per-exec-sending-the-environment-through-an-8kb-socket-buffer.org`). So `CommandTraceClient::connect` asks for `DEFAULT_SEND_BUFFER_BYTES` (1 MiB, well under the 8 MiB `kern.ipc.maxsockbuf` a larger request is clamped to) and sends each message as one length-prefixed frame in one `write_all`. It is a high-water mark, not an allocation: the kernel commits only what is queued. A kernel that refuses the size leaves the connection usable, with the partial writes it would have avoided — fail-open, like every other step here. Regression tests: `a_large_command_start_does_not_wait_for_the_recorder` and `a_message_is_written_as_one_frame` in `ah-command-trace-client`.
- **A recorder that hangs costs a traced process bounded waits, not its progress.** The shim waits at most 10 s for each thing a recorder may fail to do: to take the connection (on Linux `connect` waits while the listener's queue is full), to answer the handshake, and to take one report. Without that bound a recorder that is stopped, or only stops accepting, stops every program it traces. 10 s, because a recorder on an overloaded host answers slowly and a report given up on is a gap in the recording. When a wait runs out, the connection is dropped and no thread of the process connects for ten times as long, then for twice the pause before, at most 5 minutes; an answered handshake ends the pause. What would have been reported meanwhile is lost, except the ends of child processes, which stay queued. A thread that already has a connection of its own finds out for itself, once. The connection opened for a child about to be forked waits 2 s and has a pause of its own, so that the shorter wait does not silence the threads.
- **Signals neither end nor extend these waits.** A read or write on a blocking socket starts its timeout anew after each signal, so a program with an interval timer would wait for ever. The shim's sockets are therefore non-blocking, and it waits with `poll` against one deadline for each message. Because the program can close the descriptor and reuse its number during a wait, the shim checks after each wait that it still names the connection, and otherwise leaves it alone. The exec-time veto and the passthrough allowlist wait in the same way, each step within their own timeouts, which cover the `connect` too.
- **The pause belongs to one process image.** A forked child inherits it, a program started with `exec` does not: under a recorder that hangs, each such program waits once more, up to 10 s when it starts.
- **`errno` is the program's.** A report that fails after the program's own call succeeded leaves `errno` as that call left it.
- Regression tests: `crates/ah-command-trace-shim/tests/recorder_never_answers.rs`, and next to the code in `io_trait.rs`, `signal_safe.rs` and `recorder_pause.rs`.
- **A recorder that ends first does not end the traced program.** A write to a socket whose reader is gone raises `SIGPIPE`, whose default action ends the process. The shim therefore sends every frame so that such a write only fails (`MSG_NOSIGNAL` on Linux, `SO_NOSIGPIPE` on the socket on macOS), and leaves the program's own handling of `SIGPIPE` as it is. Regression test: `crates/ah-command-trace-shim/tests/recorder_ends_first.rs`.
- **The shim never writes to, reads from or closes a descriptor it no longer owns.** The recorder connection is a descriptor inside the traced program, which may close it behind the shim's back — `closefrom`/`close_range` (OpenSSH's `ssh` calls `closefrom(STDERR_FILENO + 1)` at the top of `main`, as do `sudo` and most daemons), a raw syscall, a `dup2` over it — and reuse the number for its own socket or file. The client records the connection's identity (`st_dev`, `st_ino` from `fstat`) when it connects and checks it before every write, read and close; on a mismatch it forgets the descriptor without touching it, and the next event goes out on a fresh connection (the process's self-reported `CommandStart` is not repeated). Nothing is written to the program's stdout or stderr when this happens. The `close`, `dup2`, `dup3`, `close_range` and `closefrom` hooks forget the calling thread's connection as soon as the program closes it, and the connection is moved to a descriptor at or above 1000 (`F_DUPFD_CLOEXEC`) so that a program's own descriptors rarely collide with it (it stays where it was opened when the descriptor limit is lower); the identity check is what makes it correct for every other thread and for closes no hook sees. A connection lost this way is reopened at most once per later event, exactly like a first connection that fails: there is no retry loop, and a recorder that has gone away costs one refused `connect` per event. A hook running in a child forked or vforked from the connection's process before that child connected (CPython's `subprocess` calls `close_range` in a `vfork` child) leaves the connection and the stdout/stderr map alone, since after `vfork` they are the parent's; it only makes system calls. The shim exports `close_range` and `closefrom`, so a program that probes for them at run time finds them even on a glibc older than 2.34, which defines neither. Whether a next definition exists is looked up once, in a constructor (a hook never calls `dlsym`, whose loader lock a forked child can find held forever); where there is none, or before the constructor ran, the hooks do not forward but make the `close_range` system call, and `closefrom` falls back to closing what `/proc/self/fd` lists, then every number below `RLIMIT_NOFILE`. `close_range` on a kernel without it fails with `ENOSYS`, as glibc's own does.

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
  ("incompatible architecture (have 'arm64', need 'arm64e')"). Which tools run with it disabled is
  Apple's choice and changes between macOS releases. Before macOS 26.5.1 the shells and plugin
  hosts (`/bin/sh`, `/bin/bash`, `/bin/zsh`, `/bin/ksh`, `perl`, `ruby`, `tclsh`, …) ran with it
  disabled; `env`, `ls`, `cat`, `date`, `git`, `security`, `/bin/dash`, … did not, and propagating
  the shim into them aborted them (exit 134) — including an agent's `#!/usr/bin/env node`
  launcher. Mach-O headers, CPU subtypes, code-signature flags and entitlements are identical
  across the two groups. On macOS 26.5.1 the kernel runs `/bin/sh`, `/bin/bash`, `/bin/zsh` and
  `perl` with pointer authentication **enabled** as well, as it does every one of the ten Apple
  tools `exec_image_compat`'s system-tools test measures. So there the shim is withheld from
  Apple's shells too, and the shells are kept traced by executing their drop-in replacements
  instead (below). Nothing here is keyed on the macOS version: the verdict is the kernel's
  decision, observed per image (below). A Node.js single executable application
  (`NODE_SEA` segment, e.g. GitHub Copilot CLI) aborts as well when a library is inserted ahead of
  it.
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
- **Drop-in replacements for the protected system binaries** (CET-REQ1). Neither SIP nor the
  kernel's pointer-authentication decision can be changed by Agent Harbor, so `stackable-hooks`
  ships plain-`arm64` builds of the protected binaries and executes them in their place: the
  `sandbox-tools` package (`nix/packages.nix`: `bash` with its `sh`, coreutils, findutils, grep,
  sed, gawk, tar, gzip, xz, which, git; relocatable as `sandbox-tools-portable` in the macOS app
  bundle, `Contents/Resources/sandbox-tools`). When a hooked process executes a binary directly
  under `/bin/`, `/usr/bin/`, `/sbin/` or `/usr/sbin/` while propagating the shim, and
  `$AH_SANDBOX_TOOLS_DIR/bin` holds a file of that name, the propagation hooks (`execve`,
  `posix_spawn`, `posix_spawnp`, …; `stackable_hooks::sip_rewrite`) execute that file instead,
  with the same `argv` (so `argv[0]` is still `/bin/bash`) and the shim kept. What a system
  shell runs is then traced: an MCP server an agent starts with `/bin/bash -c 'exec node …'`
  reports its output, and an agent a distribution wrapper starts with
  `/bin/sh -c 'exec "$0" "$@"' agent` is traced with everything it runs. A protected binary
  without a replacement (`/bin/zsh`, `/bin/dash`, `/bin/ps`, `/usr/bin/perl`, …) is executed as
  it is, withheld the shim, and is seen only by its parent's hooks, as above.
  - Every launcher that injects the shim hands the directory to what it starts
    (`AH_SANDBOX_TOOLS_DIR`: the recorder's shim environment, `ah_agents::shim_environment_vars`),
    found by `exec_image_compat::sandbox_tools_dir`: the variable in the launcher's own
    environment (the Nix package's wrapped `ah` sets it), else an app bundle's own directory
    beside the CLI's (`../sandbox-tools`), else the directory compiled into the build (the Nix
    package's `AH_SANDBOX_TOOLS_DIR_DEFAULT`, or the dev shell's `AH_SANDBOX_TOOLS_DIR` for a
    development `cargo` build; a `release` build compiles in nothing the dev shell names). A
    directory without a `bin/` is passed over.
  - A launcher that starts a protected binary itself, before any hook runs — the passthrough and
    foreground recorders starting the recorded command, the ACP client starting its agent —
    starts the replacement by the same rule (`ah_agents::sip_replacement_launch`), and only when
    the replacement takes the shim (`injection_verdict` is `Compatible`). Unlike the hooks it
    gives it the replacement's path as `argv[0]`; the basename, which is what a shell's
    behaviour depends on (`bash` named `sh` runs in POSIX mode), is the same. With no replacement
    directory, or none for that binary, the binary is started as it is, without the shim, and
    the launcher warns as for any image that cannot take it.
  - Off macOS nothing is replaced: nothing is protected there.
  - No launcher scopes propagation to the agent alone any more. The request-capture launch
    (`ah agent start`'s connect-redirect environment and `llm-api-proxy raw-tls-mitm-launch`) once
    set `AH_CMDTRACE_DISABLE_AUTO_PROPAGATION` and `AH_CMDTRACE_HIDE_PRELOAD_ENV` on macOS to keep
    the shim out of Apple's `arm64e` tools; that left everything below the agent's own children
    untraced (an MCP server a shell `exec`s), and the withholding above and the replacements make
    it unnecessary.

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

**This repository's own clippy pre-commit hook is not an exception either, and that is measured
rather than argued.** `.pre-commit-config.yaml`'s clippy entry drops the shim before it starts
cargo — a stopgap its own comment explains, against a cargo whose forked child could block on a
0.6.16 shim mutex before it exec-ed and hold the build directory lock — and it does so with
**both** mechanisms this section pins: it scrubs the preload
(`env -u LD_PRELOAD`, keeping every entry except the shim's own) and sets
`AH_CMDTRACE_DISABLE_AUTO_PROPAGATION` before the `exec`. In a session that only **traces** that
works, and § 1's "A child can leave the session by saying so" is what permits it: a hook that must
not run under the shim is exactly what the marker is for. In a **veto-armed** session it does
nothing at all. The marker is honoured only where the hooks opted in, and they opt in only when no
enforcement is configured (`stackable_hooks::auto_propagation::honour_leave_marker`), so an armed
process ignores it and rebuilds the child's environment from the latched table, preload included.
The hook's shape is its own case — the scrub, the switch, an `exec` that replaces the shell and a
`bash -c` string, in one line — so it is a **row of the matrix** below rather than a deduction from
the rows that resemble it: `this_repos_clippy_hook_cannot_drop_the_shim_from_an_armed_session` runs
that exact line from a traced, veto-armed parent and requires the child's removal to be refused by
the session's own policy, with `the_leave_marker_is_inert_in_an_armed_session` as the switch's own
row beside it. Both pass, which is what makes the hook permitted rather than tolerated. Were either
to fail, the fix would belong in the hook: this section would not be relaxed to accommodate a
commit path.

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
- the leave marker (`AH_CMDTRACE_DISABLE_AUTO_PROPAGATION`) set by a caller, and this repository's
  own clippy pre-commit hook in its exact shape — the scrub and the marker together, through an
  `exec env` and a `bash -c` string (above);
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

### 9. Signal-context safety

- **A hook on an async-signal-safe function does only async-signal-safe work on any path a signal
  handler can reach**: no heap allocation, no blocking lock, no lazy connection to the recorder and
  no environment read
  ([signal-safety(7)](https://man7.org/linux/man-pages/man7/signal-safety.7.html)). A program may
  call such a function from a signal handler that interrupted it anywhere — inside `malloc` or
  `free`, or holding one of the shim's own locks — and bash does: it reaps its children from its
  `SIGCHLD` handler, which calls `waitpid`. A wait hook that allocated there
  corrupted bash's heap, and bash aborted with glibc's heap-corruption checks
  (`corrupted double-linked list`, `malloc_consolidate(): invalid chunk size`, …), sometimes
  much later in a plain allocation. Tracing must never crash or corrupt the traced process.
- **The wait family (`waitpid`, `wait`, `wait4`, `waitid`) and `_exit`** report an end without
  leaving that bar. The children a process starts (`fork`, `posix_spawn`, `posix_spawnp`) are kept
  in a fixed table of atomics, not a locked map; a reaped child's `CommandEnd` is queued in a fixed,
  lock-free set of slots, and then sent only over the connection the calling thread already has, as
  a frame built on the stack (`CommandEnd::encode_request_frame`, byte-for-byte the SSZ encoding)
  and written with a system call of the shim's own, never through a `write` symbol: on Linux
  `syscall(SYS_sendto, …)` with `MSG_NOSIGNAL`, on macOS the `write` trap issued inline (`svc #0x80` / `syscall`). The `write`
  symbol would reach the hooks of any other library that interposes it (dyld applies every other
  image's `__interpose` tuples to the shim's calls), and those hooks promise nothing about signal
  context: reprobuild's monitor shim takes a non-recursive lock in its, and bash deadlocked when its
  `SIGCHLD` interrupted that shim's `read` or `close` hook holding the lock
  (`issues/2026-11-28-on-macos-the-command-trace-shims-signal-context-write-reaches-other-libraries-write-hooks-and-deadlocks-them.org`).
  On macOS the rest of the signal path makes no libc call either: `getpid`, the `fstat` that
  checks the connection is still the shim's (`fstat64`) and the end time (`gettimeofday`, so
  start and end times have microsecond resolution there) are traps too, as is the `poll` by which a
  full connection is waited for (Linux: `syscall(SYS_ppoll, …)`; § 2 bounds the wait), a failure comes back as
  the trap's return value, and `errno` is neither read nor written (reading it is a call to
  `__error`). On Linux those three stay libc calls, which `LD_PRELOAD` can interpose. That
  connection is used only when no trace operation is
  in progress on the thread (the per-thread `IN_TRACE` guard), so the frame never lands inside one
  the signal interrupted. Where the end cannot be sent — the thread has no connection of its own, a
  forked child has not connected yet, or the signal interrupted the thread's own trace traffic — it
  stays queued, and the next trace event of the process, on any thread, sends it before its own (the
  `exit` hook is one, so a process's queued ends are sent before it exits through `exit`). An end is
  lost only when the queue (256 entries) or the child table (4096 children not yet reaped) is full,
  or when `_exit` is called on a thread with no connection; a child's end is then still reported by
  its own exit hook when it carries the shim. `_exit` sends its own end at once or not at all, never
  queuing it: nothing would drain it in an ending process, and in a `vfork` child the queue is the
  parent's memory. These hooks leave `errno` as they found it. A frame cut short by a write error ends that
  connection: the next event reconnects and the end is sent again. A forked child forgets its copy
  of its parent's table and queue. `exit` is not async-signal-safe and keeps reporting the
  process's own end on an ordinary, lazily connected path.
- **`close` and the `dup` family** update the stdout/stderr table without a blocking wait: once
  when re-entered or in a fork window (§ 1), otherwise for at most 100 ms, sleeping between tries
  with `nanosleep`, which is async-signal-safe (a handler waiting on a mutex its own thread holds
  would never return), and add an entry only while the table,
  created with room for 64, needs no allocation. A skipped update leaves one descriptor's output
  attributed as before the call.
- Known gaps, tracked in
  [the issue](../issues/2026-11-04-the-command-trace-shim-allocates-in-sigchld-context-and-aborts-bash.org):
  the `write`/`writev`/`sendmsg` hooks still build their `CommandChunk` on the heap when the
  program writes to a traced stdout or stderr from a signal handler, and the `exec` family's hooks
  still allocate (they rewrite the argument vector and environment) when called from one. With
  several copies of the shim loaded, a later copy still resolves the real function behind its
  exported hook with `dlsym` on that hook's first call (`crates/stackable-hooks/DESIGN.md`, Linux,
  item 3); with one copy the real function is resolved in the hooks' registration constructors
  (next item), so bash's first `waitpid`, often the one in its `SIGCHLD` handler, no longer calls
  `dlsym`.
- **A hook does not take the dynamic loader's lock on a thread that has nothing to report.** glibc's
  `dlopen` holds `GL(dl_load_lock)` for the whole of a library's constructors, and a constructor
  may start threads and wait for them: LTTng-UST's, which CoreCLR loads, so every `dotnet` SDK
  command, starts listener threads whose first act is to `close` a socket. A hook on such a thread
  that took the lock deadlocked the process (the closed issue
  `issues/2026-11-06-the-dotnet-sdk-hangs-at-startup-under-the-command-trace-shim.org`, whose cause
  section the fixing commit added).
  Two things in a hook take it: `dlsym`, and the first access on a thread to a thread-local with a
  destructor, which glibc registers with `__cxa_thread_atexit_impl` under that lock
  ([`stdlib/cxa_thread_atexit_impl.c`](https://sourceware.org/git/?p=glibc.git;a=blob;f=stdlib/cxa_thread_atexit_impl.c)).
  So the hook layer resolves each real function when the hooks register, in the shim's
  constructors, not on the first call; and the per-thread recorder connection's slot (a
  thread-local with a destructor) is first accessed only by a thread that connects, to report
  something. The `close`, `dup2`, `dup3`, `close_range` and `closefrom` hooks on a thread that never
  accessed it know it holds no connection and leave it alone, as does a trace operation on such a
  thread when there is no recorder to connect to or it is the child of a multithreaded `fork`. A
  thread that does report (a spawn, an exit, output to a traced stdout or stderr) still registers
  the slot on its first report; a constructor that waits for a thread doing that would still
  deadlock, which no known program does.

### 10. Images that run under a seccomp filter (Linux)

The shim makes syscalls the traced program never asked for: `getpid` and `fstat` to check its
recorder connection, `sendto` for each report, `poll` or `ppoll` and `getsockopt` when the recorder is slow to take one, and
`getppid`, `socket`, `connect`, `setsockopt`, `fcntl` and `read` to report the program's `exit`. In a process
that has installed a seccomp filter which kills on an unlisted syscall, any of them is SIGSYS.
OpenSSH's pre-authentication child (`sshd-auth`) and `pasta` run under such filters.

- **Silence.** One in-memory flag says that the shim must make no syscall of its own. Every recording
  hook reads it first: a silent process reports no command, output, child or end. Its parent's wait
  hook still reports its end, as for any child.
- **When it is set.** In the hook on the C library's `prctl`, just before `PR_SET_SECCOMP` is passed
  on: the shim reports `ReportsEnd` (below), sends what is queued and closes the calling thread's recorder connection, whose
  destructor would otherwise make syscalls inside `exit`. If the kernel refuses the filter, the
  process is recorded again.
- **The last report.** `ReportsEnd { command_id, pid, ppid, executable, cause, timestamp_ns }`, appended last
  to the `Request` union, says that the process goes on and its reports stop. A reader takes what
  follows as unknown, never as idle or ended, until the process reports again (after an exec, or
  because the kernel refused the filter). "Again" goes by the messages' timestamps, not by their
  arrival: the shim stops reporting, reads the clock, and then sends. The session's bridge logs it and relays it upstream; it is no
  output of the program and does not appear as such. It goes over a connection of its own, which waits
  at most 2 s for the recorder; if it cannot be sent, the filter is installed all the same. An image
  silent from load sends none. A reader older than the message cannot decode it: it logs an error and
  closes that connection, and no other report is on it. A relay to an older upstream bridge may lose
  the one message after it.
- **Images known by name.** A filter installed by a raw syscall is not seen, and the shim cannot ask:
  `prctl(PR_GET_SECCOMP)` and `seccomp(2)` are syscalls the same filter kills. Such an image is
  silent from load, recognised by the exact basename of `/proc/self/exe`. The list holds `sshd-auth`
  only; `sshd` and `sshd-session` stay traced. Adding a name needs a measured kill that names the
  syscall (`journalctl -k`, `type=1326`), evidence that the image does not install its filter through
  `prctl`, and a test.
- **Scope.** The flag is the process's, although a filter may apply to one thread: recording less is
  preferred to killing the program. Forked children inherit it, as they inherit the filter. After
  `vfork` parent and child share memory, so a filter installed there silences the parent too. An
  exec ends it: the new image loads its own shim, which does not know of a filter it inherited. A
  filter that allows `exec` but kills on the shim's syscalls therefore still ends the new image.
- **What silence leaves as it is.** The exec veto (§ 8) never reads the flag: an armed process under a
  filter is asked about and refused as any other, and where the filter keeps it from reaching the
  policy server, the exec does not happen (it is refused, or the kernel ends the process). Propagation
  into children, connect redirection and the exec rewrites are not recording and go on as well.

### 10a. Ptrace and binary-instrumentation debuggers on Linux `☐ Proposed 2026-12-22`

Preloading `libah_command_trace_shim.so` into `rr` interferes with recordings when shim hooks run
recorder I/O or `getcwd` in `rr`'s pre-`execve` child, and preloading it into `strace`, `gdb`,
`lldb`, or `valgrind` introduces extra recorder syscalls into traced targets.

- **Trace-only sessions (no exec-time veto armed):**
  - At load time (`#[ctor]`), when the session's recorded policy has no exec-time veto armed and
    `/proc/self/exe` names a recognised ptrace or binary-instrumentation debugger (`rr`,
    `.rr-wrapped`, `strace`, `gdb`, `.gdb-wrapped`, `lldb`, `.lldb-wrapped`, `valgrind`,
    `memcheck-*`, `callgrind-*`, `helgrind-*`, `drd-*`, `massif-*`, `cachegrind-*`), the
    command-trace shim removes only its own entry from `LD_PRELOAD` (preserving every other
    preloaded library, including co-loaded isolation shims), latches pass-through mode so
    its `exec*`, `fork`, `posix_spawn*`, `pidfd_spawn*`, `write`/`writev`, `prctl(PR_SET_SECCOMP)`
    (§ 10; `rr` installs a filter itself) and `exit`/`_exit` trace hooks forward directly to `call_next!` without recorder I/O, `getcwd`, locks, or allocations,
    installs `ShimState::Disabled`, disables its own auto-propagation, and bypasses its own
    `stackable-hooks` propagation hooks in-process.
  - When a traced parent process (with no exec-time veto armed and whose child environment does not
    arm `AH_SAFETY_EXEC_VETO`) spawns a recognised debugger target path, `stackable-hooks` strips
    only the command-trace shim's own entry from the child's `LD_PRELOAD` while preserving and
    continuing to propagate all other enabled shims (including isolation shims). The
    parent's own exec/wait hooks continue to trace the debugger invocation's `CommandStart` and
    `CommandEnd`.
  - Pass-through and preload removal follow recorded session policy only; untrusted child
    environment variables (such as `RUNNING_UNDER_RR`) are never consulted.
  - A program can leave the recording this way through its own file name: an executable called `rr`
    counts as a debugger, whatever it does. A recording is evidence of what a session ran, not a
    control over it. Refusing a command is the exec-time veto's task (§ 8), and pass-through is never
    active in a process whose veto is armed.
- **Veto-armed sessions (`AH_SAFETY_EXEC_VETO` armed in parent or child environment):**
  - § 8 remains strictly fail-closed: debugger target paths and child environment variables never
    suppress propagation or the exec-time veto.
- **Disabled-state `getcwd` avoidance (all modes):**
  - `emit_exec_command_start` short-circuits before calling `extract_command_info` / `getcwd`
    whenever pass-through mode is active or no recorder socket is configured.
- **Verification:** `crates/ah-command-trace-shim/tests/rr_debugger_compat.rs` and
  `crates/ah-command-trace-e2e-tests/tests/shim_propagation_cannot_be_escaped.rs` verify direct and
  shell-launched `rr record` + `rr replay -a` (in-session and out-of-session portability plus
  `rr dump -p`), `strace` cleanliness, co-loaded isolation shim preservation across both
  `LD_PRELOAD` orders and symlinked paths, child-armed veto preservation, small-stack
  (`PTHREAD_STACK_MIN`) thread execution, untrusted `RUNNING_UNDER_RR=1` non-interference, and § 8
  veto-armed controls. Because `rr` is not in the default devshell or CI image, real-`rr` and
  real-`strace` verification runs as a per-landing gate with `AH_REQUIRE_REAL_DEBUGGER_TESTS=1`
  (which fails loudly instead of skipping if either binary or hardware PMU support is unavailable).

## Verification Strategy

- **Unit tests**: `ah-command-trace-client` exercises handshake and SSZ serialization, and that a reused descriptor is never written to or closed. `ah-command-trace-proto` covers message encoding/decoding.
- **Shim crate integration (`ah-command-trace-shim/tests/fork_exec_window.rs`)**: a multithreaded program under the shim, with a live recorder and an exclusive `flock` on a close-on-exec file, starts thousands of children through `Command` with a `pre_exec` closure and piped output while other threads change the environment, write, `dup` and close descriptors and `posix_spawn`; it must keep finishing children until it is done (a hang is no child finished for 10 s, so a run slowed by a busy host is told from one with a stalled child, and the whole run is bounded at 300 s, below the nextest kill configured for it), and the recorder, serving without a break for the whole run, must see the start of every fork+exec child from its exec hook. A hang is reported with the program's process tree (state, wait channel, blocked system call and the loaded object a `futex` word lies in) and whether a child still holds the lock once the program itself is killed.
- **Shim crate integration (`ah-command-trace-shim/tests/fork_exec_environment.rs`)**: a multithreaded program under the shim starts children through `Command` with a `pre_exec` closure, with the passthrough marker set or with a stale skip guard in allowlist mode. A test-only library preloaded in front of the shim ends the child with a distinct status if it calls `setenv`, `unsetenv`, `putenv` or `clearenv` between the multithreaded `fork` and its `exec`; the child must exec cleanly, and the image it execs must not have the removed variable. Sanity cases show the tripwire fires on a deliberate `unsetenv` in the window and not on setters the parent calls outside it. A stress case keeps another thread inside the shim's exec hook, re-arming the marker with `setenv` in a 4000-variable environment, while the main thread starts 60 fork + exec children; it must finish within 60 s (its process group is killed at the deadline), and a control runs it without the shim.
- **Signal-context safety (`ah-command-trace-shim/tests/signal_context_wait.rs`)**: a program under the shim, with a live recorder, reaps its children with `waitpid(-1, WNOHANG)` from a `SIGCHLD` handler while its main loop only allocates, grows and frees heap blocks, and forks 3000 children that exit at once, each with its own code; it exits cleanly, and the recorder receives every child's `CommandEnd` with that child's exit code. Before the fix it aborted with heap corruption in every run. The same file runs the issue's bash reproduction (3000 process substitutions, each read into an array). The shim's unit tests cover the child table and the end queue (collisions, holes, a full table, an owner other than the draining process), and `ah-command-trace-proto` checks that the stack-built `CommandEnd` frame equals the SSZ encoding.
- **Signal-context write past other interposers (`ah-command-trace-shim/tests/signal_write_interposers_macos.rs`, macOS)**: a program run with `DYLD_INSERT_LIBRARIES` naming the shim and a C library that interposes `write` and counts the calls reaching it, in either order, with a live recorder, reaps a child through the hooked `waitpid` from its `SIGCHLD` handler; no write other than the program's own control write reaches the library while the handler runs, and the recorder receives the child's `CommandEnd` from the handler as well as from the child. Before the fix, with the library inserted before the shim, the shim's `CommandEnd` write entered the library's hook. The library also interposes `getpid`, `fstat`, `clock_gettime` and `gettimeofday`, and none of those reaches it from the handler either; before the macOS signal path became all traps, with the library inserted after the shim, `getpid`, `fstat` and `clock_gettime` did.
- **Shim crate integration (`ah-command-trace-shim/tests/recorder_fd_ownership.rs`)**: a program under the shim closes the recorder connection (the `close_range(3, ~0)` system call or C library wrapper, `closefrom(3)`, `close`, or a `dup2` over it), puts its own TCP socket at that number and writes to stdout; the socket's peer receives exactly the program's bytes, and the stdout still reaches the recorder. The shim's unit tests run the `closefrom` fallbacks for a C library without one in a forked child and check that exactly the range is closed.
- **Shim crate integration (`ah-command-trace-shim/tests/child_preload_preservation.rs`)**: a program under the shim, with a recorder listening, starts a child with `execve` and with `posix_spawn`, passing it an `LD_PRELOAD` with other libraries (the C library and its math library) before, around or without the shim, or no `LD_PRELOAD` at all; the child's `/proc/self/environ` holds those libraries in their order with the shim once, and its loader mapped each of them. `stackable-hooks`' unit tests cover the merge rule itself (order, a shim already named, space separators, an absent variable).
- **Loader-lock safety (`ah-command-trace-shim/tests/dlopen_constructor_thread.rs`, Linux)**: a program under the shim `dlopen`s a library whose constructor starts a thread whose first act is to `close` a socket, and joins it; the program exits 0, with and without a recorder named, both when the main thread has closed a descriptor before and when the thread's `close` is the first of the process. The program checks that the shim is loaded, and a run is killed at 10 s. Before the fix every run deadlocked on `GL(dl_load_lock)` (§ 9).
- **Shim crate integration (`ah-command-trace-shim/tests/stacked_shim_copies_macos.rs`, macOS)**: a program run with `DYLD_INSERT_LIBRARIES` naming the shim and a second file of it, in either order, with a recorder listening, spawns `/bin/zsh -c 'exit 0'` (a SIP-protected image, which the spawn hook probes) and a traced child that loads both copies itself; it exits 0 (it died with `SIGSEGV` before the copies were guarded), and the recorder receives the same number of `CommandStart` and `CommandEnd` events for each process as with one copy. The same holds for a program given one copy that loads the second with `dlopen` before it spawns (it died with `SIGSEGV` while a late copy considered itself active). A stand-in for a copy built before the role section (a C library with the shim's install name, the propagation registry and a forwarding `posix_spawn` interposer, without the section) is elected by load order: inserted before the shim, the shim is active and the counts equal one copy's; inserted after it, the spawns reach the stand-in and the shim, inactive, reports nothing. `stackable-hooks`' unit tests (`copy_election.rs`) play the orderings of a copy deciding while another is loaded, and four copies deciding at once on threads of their own, and check that exactly one runs its hooks.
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

- **MacOS parity**: The self-reporting + chunk-capture stack now runs on macOS via `__interpose` hooks, so Linux/macOS have feature parity through M2. Remaining mac gaps (e.g., safe `fcntl` interception for variadic commands) are tracked in `docs/archive/milestone-status/R9.md`.
- **Command deduplication**: The server currently treats every `CommandStart` as authoritative. Long term we should merge parent- and child-reported metadata (e.g., keep parent-supplied argv when the child fails before self-reporting).
- **Backpressure-aware streaming**: The shim sends `CommandChunk` messages synchronously. Introducing bounded buffers or batching could reduce syscall overhead without sacrificing attribution fidelity.

## References

- `crates/ah-command-trace-shim/src/posix.rs`
- `crates/ah-command-trace-shim/src/platform/linux.rs`
- `crates/ah-command-trace-client/src/lib.rs`
- `crates/ah-command-trace-e2e-tests/tests/shim_injection_smoke.rs`
- `docs/archive/milestone-status/R9.md`
- [SC8-In-VM-Recording.md](SC8-In-VM-Recording.md) — the milestone that wires the shim into the in-VM `PassthroughRecorder`; SC17 ships the image bake (`/usr/local/lib/ah-trace-shim.{so,dylib}`) + `LD_PRELOAD`/`DYLD_INSERT_LIBRARIES` env injection
- [AHR-Event-Fusion.md](AHR-Event-Fusion.md) — the fusion layer that consumes the shim's `CommandStart`/`CommandExecuted` events as the primary snapshot trigger
