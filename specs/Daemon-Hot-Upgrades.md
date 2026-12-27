---
title: Server Hot Upgrades
status: Partially implemented (signal-based hand-over); runner adoption, sequenced frames and listener hand-off planned
last_updated: 2026-11-03
---

# Server Hot Upgrades

> **Status (2026-11-03):**
>
> - ✓ `ah server activate-installed-version` and `ah server start --upgrade-from`:
>   the signal-based hand-over (§ Current implementation), exercised with live
>   `ah claude` sessions from the fleet pin `7521d7f30` to `agents` `2abe08905`.
> - ✓ Runners survive the daemon and reconnect through `DaemonSessionClient`
>   (`RegisterSession { last_event_seq }`); `RegisterRunner` exists on the wire.
> - ⚠ After a hand-over the successor published a payload identity no client
>   computed, so the next launch replaced it, and any non-hand-over restart
>   marks live sessions `stopped`
>   ([Live-Upgrades.md § Defects Found](Live-Upgrades.md#defects-found-2026-11-03)).
> - ☐ Upgrade socket and negotiation, runner control socket, `AdoptByDaemon`,
>   `frame_seq` acks, listener fd hand-off (M1 upgrade socket, M2–M5).
> - ☐ The default `ah <agent>` launch is not the § Launch Shapes → Native TUI
>   Agents shape: its recorder lives in the viewer process
>   ([Live-Upgrades.md § Process Model Today](Live-Upgrades.md#process-model-today-measured-2026-11-03)).
>
> Viewer and third-party agent upgrades, and the target process model, are
> specified in [Live-Upgrades.md](Live-Upgrades.md).

## Summary

Agent Harbor's per-user daemon must be upgradeable without interrupting
long-running third-party agent work. A package upgrade must be able to start
the new daemon binary, hand off daemon-owned listeners and adopt active
sessions, then shut down the old daemon only after the new daemon is serving.

The design is a generation-based hot upgrade protocol:

1. The installer or CLI starts the new daemon with an `--upgrade-from` target.
2. The new daemon initializes against the existing config and persistent state.
3. The new daemon connects to the old daemon's upgrade socket and negotiates a
   compatible handoff protocol.
4. The old daemon transfers listener ownership where the OS supports it, and
   publishes the new generation atomically.
5. Existing short-lived RPCs drain. Long-lived REST/SSE/WebSocket/ACP clients
   reconnect to the new generation from replayable cursors.
6. Session runner processes reconnect to the new daemon and resume event
   streaming from durable sequence numbers.
7. The old daemon exits after all adoptable sessions have been observed by the
   new daemon, or after a bounded drain timeout.

The most important architectural rule is that the daemon must not be the
irreplaceable owner of third-party agent process I/O. Each running session
needs a survivable session runner/recorder process that owns the agent
subprocess, PTY or stdio pipes, follower session socket, and replay backlog.
The daemon owns coordination, persistence, REST/ACP/control listeners, and
subscriptions. This makes daemon replacement a reconnection problem rather
than a process-transplant problem.

## Related Specs

Package payload and activation-store requirements are normative in
[Packaging.md](Packaging.md#upgrade-compatible-runtime-layout), especially the
[Packaged Component Upgrade Stance](Packaging.md#packaged-component-upgrade-stance)
table. Production-like validation requirements are specified in
[Daemon-Hot-Upgrade-Integration-Test-Design.md](Daemon-Hot-Upgrade-Integration-Test-Design.md).
Re-adoption of provisioned remote substrate (cloud VMs, pods, Nomad
allocs) across an upgrade is governed by the durable instance-lease layer
and its salvage window in
[Durable-Execution-State-and-HA.md](Durable-Execution-State-and-HA.md)
(see Phase 4b below).

## Prior Art

The design follows established hot-restart patterns, with adjustments for
Agent Harbor's local-agent workloads:

- Envoy hot restart starts the new process, fully initializes it, passes
  listener sockets from old to new, then drains old accepted connections. It
  explicitly does not move existing accepted connections to the new process
  (<https://www.envoyproxy.io/docs/envoy/latest/intro/arch_overview/operations/hot_restart.html>).
- nginx supports executable upgrades by starting a new master and workers,
  letting old and new workers coexist, then gracefully shutting down old
  workers after the upgrade is accepted
  (<https://nginx.org/en/docs/control.html>).
- HAProxy hitless reloads transfer listening sockets from the old instance to
  the new one using its Runtime API, avoiding a bind gap for new connections
  (<https://www.haproxy.com/blog/hitless-reloads-with-haproxy-howto>).
- systemd socket activation keeps sockets owned by the service manager and
  passes listening file descriptors to service processes; with `Accept=no`,
  the service receives the listening sockets, and pending buffers are normally
  preserved across service restarts
  (<https://www.freedesktop.org/software/systemd/man/247/systemd.socket.html>).
- launchd provides the corresponding macOS model: it registers sockets and
  file descriptors before launching daemons or per-user agents, and launches
  jobs on demand as requests arrive
  (<https://developer.apple.com/library/archive/documentation/MacOSX/Conceptual/BPSystemStartup/Chapters/CreatingLaunchdJobs.html>).
- On Unix, Unix-domain sockets support passing file descriptors and process
  credentials through ancillary data, which is the primitive needed for
  internal listener handoff (<https://www.man7.org/linux/man-pages/man7/unix.7.html>).
- On Windows, socket sharing across processes uses `WSADuplicateSocket` and
  requires explicit coordination between source and target processes
  (<https://learn.microsoft.com/en-us/windows/win32/api/winsock2/nf-winsock2-wsaduplicatesocketa>).
  Named pipes support multiple server instances but do not map cleanly to Unix
  listener file descriptor handoff
  (<https://learn.microsoft.com/en-us/windows/win32/ipc/named-pipe-instances>).
- Windows installers must not rely on overwriting files used by running
  processes. Windows file APIs document that files must be closed before being
  moved, and `MoveFileEx` only provides a delayed-until-reboot escape hatch
  (<https://learn.microsoft.com/en-us/windows/win32/fileio/moving-and-replacing-files>,
  <https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-movefileexa>).

## Current Architecture Constraints

The current unified daemon work is specified in
[Auto-Daemonization](Auto-Daemonization.md) and implemented across these
entry points:

- `crates/ah-cli/src/daemon.rs` starts `ah server start`, binds
  `control_sock`, `acp_sock`, and `task_manager_sock`, hosts REST, writes
  `server.pid`, and owns the accept loop.
- `crates/ah-server/src/lifecycle.rs` binds Unix-domain sockets, creates
  cleanup guards, and runs the accept-vs-idle loop.
- `crates/ah-server/src/rpc/server.rs` serves the control-plane SSZ RPC used
  by CLI/TUI clients.
- `crates/ah-server/src/recorder.rs` accepts recorder connections on
  `task_manager_sock`, writes `events.ahr`, and already has reconnect with
  `RegisterSession { last_event_seq }`.
- `crates/ah-core/src/control_plane_wire.rs` defines the control socket
  request/response envelope.
- `crates/ah-core/src/task_manager_wire.rs` defines recorder and follower
  frames such as `RegisterSession`, `SessionEventSeq`, `PtyData`,
  `PtyResize`, and `InjectInput`.
- `crates/ah-core/src/task_manager.rs` and
  `crates/ah-core/src/local_task_manager.rs` implement the prepare/register
  split: the daemon prepares a session and registers it, while the TUI or
  multiplexer launches the agent process.
- `crates/ah-tui-multiplexer/src/session_launcher.rs` creates multiplexer
  panes, starts the agent command, then calls
  `register_external_session`.

This split is valuable for upgrades. A terminal-owned or runner-owned agent
continues running when the daemon process exits. The upgrade design must
preserve that property and avoid reintroducing direct daemon ownership of
agent stdio or PTY state.

## Existing Runner-like Components

Agent Harbor already has most of the machinery a session runner needs, but it
is split across several process and socket contracts.

### `ah agent record`

The full recorder command in `crates/ah-tui/src/record.rs` is the closest
existing match for a session runner. When a dashboard launch is recorded, the
prepared command is an outer `ah agent record --session-id ... --headless ...`
process wrapping an inner agent command.

That outer recorder already owns runner-critical state:

- The third-party agent child process, through `PtyRecorder::spawn`.
- The PTY master and writer used for input injection.
- The `.ahr` writer, terminal state, snapshot records, and fusion buffer.
- The recorder IPC socket used by snapshot hooks and `ah agent fs snapshot`.
- The command-trace bridge and shim environment.
- The optional session socket and backlog used by follower terminals.
- The connection to the task-manager socket for PTY/control frames.
- A `DaemonSessionClient` for reconnecting `SessionEvent` traffic to the
  unified daemon.

This means the first implementation should not create a separate runner binary.
It should turn `ah agent record` into a formal runner by adding a manifest,
runner control socket, daemon uplink, and generation-aware reconnect.

### `PassthroughRecorder`

`crates/ah-recorder/src/passthrough_recorder.rs` is the reusable core for PTY
capture and follower sockets. It can spawn a command, accept an externally
created PTY master, broadcast PTY output, retain a bounded backlog, receive
follower keystrokes/resizes, and optionally write `.ahr` output.

It is a runner library, not a survivable runner process by itself. When
`PassthroughRecorder` runs inside `ah agent record`, it is safe for daemon hot
upgrade because the recorder process survives. When it runs in a daemon-owned
thread or an ACP process that the daemon directly owns, it is not hot-upgrade
safe. Those call sites must either be wrapped in an `ah agent record` runner or
moved behind a dedicated runner process before they can be considered
upgrade-safe.

### Daemon Recording Aggregator

`crates/ah-server/src/recorder.rs` is the daemon-side AHR aggregator. It already
has the seed of the reconnect protocol:

- Producers register with `TaskManagerMessage::RegisterSession`.
- Producers send `SessionEventSeq` frames.
- The daemon deduplicates by sequence number on reconnect.
- `DaemonSessionClient` discovers the daemon from the PID file and reconnects
  after daemon loss.

This path currently covers `SessionEvent` persistence and upload, but it does
not cover PTY bytes, resize frames, prompt delivery, stop signals, follower
socket ownership, or the ACP prompt side channel. Hot upgrade needs a broader
runner uplink that generalizes this reconnect model to every observable session
frame.

**As implemented (M5 of the status-row campaign, 2026-11-11): the
usage-timing carrier.** A usage record's first-usage time
(`SessionLlmUsageEvent::first_usage_at_ms`, LLM-Request-Capture.md LRC-AREQ2
"Spending rate") is a JSON-only field: the record's SSZ layout shipped
without it. On this connection the runner sends it in a carrier, the
`SessionEvent::LlmUsageTiming` variant (request id, time), inside a
`SessionEventSeq` frame numbered 0 (`USAGE_TIMING_CARRIER_SEQ`), written
immediately before the record's own frame and re-sent with it on a replay
(`DaemonSessionClient`, and the passthrough recorder's direct route).

- No event is numbered 0 (a producer's numbering starts at 1), and the
  aggregator drops a frame numbered at or below the last it accepted before
  decoding it (the de-duplication above). A daemon that predates the carrier
  therefore drops it unread: it is not written, not uploaded, and consumes no
  number, so the session's upload numbering, which the hub requires to run
  on within a batch, has no gap.
- This daemon takes a frame numbered 0 as a carrier: it keeps it for the
  record that follows (`UsageTimingFold`) and never writes, uploads or counts
  it. The record is stored and uploaded under its own number with
  `firstUsageAtMs` in its JSON.
- A runner that predates the carrier sends none; its records are stored
  without the time.
- The REST executor's direct socket takes the carrier the same way; one that
  predates it cannot decode the frame's event and skips it, numbering its own
  appends as before. The local task manager's socket ignores
  `SessionEventSeq` frames, so it never sees one.

No capability is negotiated: the runner reads nothing on this connection,
and a daemon frame sent to it would reach other `RegisterRunner` producers
that do read (the ACP runner waiting for `TerminalStatusPublished`), whose
older builds end their wait on a frame they cannot decode. The numbering
rule above makes the carrier safe for every combination without one.

**The runner-report carrier (Agent Session Supervision M4 P3, 2026-11-25).**
A runner's heartbeats and the end record of its execution
([Agent-Session-Supervision.md §3.3](Agent-Session-Supervision.md#33-runner-heartbeats-and-lifecycle-reports),
operator decision 2026-11-25) travel the same way: a `SessionEvent::RunnerReport`
(the report as JSON) inside a `SessionEventSeq` frame numbered 0
(`RUNNER_REPORT_CARRIER_SEQ`, the same number as the usage-timing carrier).

- It is sent on the runner's **recorder control connection**
  (`RegisterRecorderControl`), not on the event-producer connection: only that
  connection is attested by the kernel, and a report decides whether a runner
  looks alive. This daemon ignores a report that arrives on an event-producer
  connection, and drops a `RunnerReport` sent outside its carrier on any
  connection (as an event of its own, or under a sequence number of its own).
- A daemon that predates the usage-timing carrier drops the frame unread (its
  number is at or below every cursor). A daemon that has the usage-timing
  carrier and not this one decodes no `SessionEvent` from it (the variant is
  unknown to it) and drops it. Neither writes, uploads or counts it.
- This daemon never writes, uploads or publishes it either: it stores the
  report in the session's obligation (`latest_heartbeat_json`) when the
  report's epoch is the obligation's, and otherwise drops it.
- The runner keeps its latest report and resends it after every registration
  of the control connection (an `ended` report is never replaced by a
  heartbeat), so a report written to a daemon that died before storing it
  reaches the next one. The daemon stores a repeated report without change.
  _Amendment (M4 P3, 2026-11-25)._

### Local Task-Manager Socket

`GenericLocalTaskManager` in `crates/ah-core/src/local_task_manager.rs` also has
a separate per-instance socket. Its protocol is different from the daemon
aggregator:

- The opening handshake is a length-prefixed session id, not
  `RegisterSession`.
- The daemon stores an in-memory `recorder_senders` entry for the connection.
- `InjectInput`, `Signal`, and `SendPrompt` are written back on that accepted
  stream.
- `prompt:`-prefixed side connections are used by ACP clients to receive
  `SendPrompt` frames.
- PTY bytes are converted into dashboard log/status events in daemon memory.

This socket is currently baked into `PreparedSession.recorder_socket_path`.
Existing recorders will keep trying to use the old generation's socket path
after a daemon upgrade. A runner-capable design must remove that hard
dependency. The old socket can remain as a compatibility path, but new sessions
should use a runner-owned local bus plus a generation-discovered daemon uplink.

### Session Launcher and Multiplexer Ownership

`crates/ah-tui-multiplexer/src/session_launcher.rs` already implements the
prepare/spawn/register split. The daemon prepares a `PreparedSession`, the TUI
creates a multiplexer pane and spawns the prepared argv, then calls
`register_external_session`.

For hot upgrade this is the right ownership boundary. The multiplexer and
runner process keep the visible session alive while daemon generations come and
go. The daemon should treat the registered pane/window identifiers as diagnostic
metadata, not as the mechanism for controlling the agent.

### ACP Client and Terminal Commands

ACP has two relevant paths:

- `ah acp client` forwards structured ACP events through
  `DaemonSessionClient` or the direct task-manager socket, and opens a
  `prompt:` side connection for `SendPrompt`.
- `AcpAgentSession` can own a standalone ACP subprocess and can start terminal
  commands through `TerminalCommandExecutor`, which itself uses
  `PassthroughRecorder`.

When ACP is launched inside `ah agent record`, the outer recorder can become
the session runner and the ACP client becomes a child helper. When ACP is
started directly by the daemon, the daemon owns JSON-RPC process state and
subprocess handles; that path must be converted to a runner process before it
can participate in interruption-free daemon upgrades.

## Goals

- Replace the per-user daemon binary while active agent sessions continue.
- Avoid a gap for new CLI control, recorder, ACP, and REST connections where
  the operating system supports listener handoff or socket activation.
- Preserve all session events with no duplicates visible to consumers.
- End no session and no turn in progress: a session the hand-over cannot
  carry as it runs is stopped at its next safe checkpoint and resumed by the
  successor, and every restored session gets the notice of
  [Agent-Session-Supervision.md SS-22](Agent-Session-Supervision.md#ss-22-an-upgrade-or-restart-keeps-the-turn-and-says-what-it-restored)
  (operator decision 2026-12-26).
- Preserve interactive control of running sessions: prompts, PTY input,
  terminal resize, stop signals, and follower attach.
- Let UI and API clients reconnect after a bounded, explicit drain signal.
- Support Linux, macOS, Windows, Nix installs, native package managers,
  Homebrew, app-bundle installs, and the Windows MSI.
- Make rollback possible until the new daemon has committed the generation.
- Keep the protocol testable with fake listeners, fake session runners, and
  deterministic fault injection.

## Non-goals

- Moving arbitrary accepted HTTP, SSE, WebSocket, or ACP connections into the
  new process. Those connections must drain or reconnect.
- Hot-patching Rust tasks, Tokio `JoinHandle`s, `Arc` graphs, or in-process
  memory.
- Replacing session runner binaries for already-running sessions _within this
  protocol_. The daemon hand-over never touches a runner. Runners (and the
  agents they host) move to a new build only at a safe checkpoint or at a
  recovery that restarts them anyway, by the upgrade policies of [Live-Upgrades.md](Live-Upgrades.md#agent-upgrades)
  (amended 2026-11-03; previously old runners always ran until their session
  ended).
- Replacing OS service managers. When systemd or launchd socket activation is
  available, Agent Harbor should integrate with it; otherwise it uses the
  internal handoff protocol.
- Upgrading the privileged filesystem snapshot daemon in the same protocol.
  That daemon has different privilege, service-manager, and security
  constraints and needs a separate spec.

## Design Principles

### Durable State First

Any state required to adopt a session after daemon replacement must live in
durable storage or in the session runner, not only in daemon memory.

Durable or replayable state includes:

- SQLite task/session/draft metadata.
- `events.ahr` session event files.
- Per-session event sequence cursors.
- Upstream upload cursors.
- Session runner manifests.
- Follower backlog retained by the session runner.
- Session socket paths, runner process IDs, and protocol versions.

Daemon-local state that can be rebuilt includes:

- REST/SSE/WebSocket subscribers.
- Control socket pending request maps.
- Broadcast channel handles.
- In-memory token-rate windows, if enough event history exists to rebuild an
  approximate value.
- Per-connection ACP JSON-RPC dispatcher state.

Daemon-local state that must be eliminated before hot upgrades are considered
complete:

- Agent subprocess stdio pipes owned only by the daemon.
- PTY masters owned only by the daemon.
- Unpersisted `PtyData` backlog owned only by `TaskSocketHub`.
- Stop/prompt control channels that cannot be rediscovered through a runner.

### Listeners Transfer, Accepted Streams Reconnect

Listener transfer preserves availability for new connections. Accepted stream
transfer is a poor fit for Agent Harbor because each accepted stream carries
library-specific async state: HTTP body state, SSE filters, ACP request
dispatch, subscription IDs, and Tokio tasks. The upgrade protocol therefore
requires:

- Short control RPCs complete on the old daemon when already in flight.
- Long-lived streams receive a draining signal where the protocol allows it,
  then reconnect to the new generation.
- Clients include enough cursor state to replay missed updates.
- Mutating RPCs that may be retried across reconnects carry idempotency keys.

This mirrors Envoy's accepted-connection drain model while still using
HAProxy-style listener handoff where it helps.

### Session Runners Survive Daemons

Every long-running third-party agent session must have one stable process that
survives daemon restarts. The current recorder/passthrough process is the
natural base for this role. This spec calls that process the session runner.

A session runner owns:

- The third-party agent subprocess or the command that starts it.
- The agent PTY or stdio pipes.
- The per-session follower socket.
- The PTY/command backlog needed by late followers.
- Monotonic frame sequence numbers for all event and stream frames.
- Reconnect logic to the daemon's `task_manager_sock`.
- A small manifest describing how the daemon can adopt the session.

The daemon owns:

- Global listener sockets.
- Task/session metadata and indexing.
- REST, WebUI, ACP, and control-plane serving.
- Aggregation, persistence, and upload.
- Routing control frames to runners.

## Process Model

### Runner Definition

A session runner is the outermost long-lived process for one user-visible agent
session. Initially, that process is `ah agent record`. A future `ah agent
runner` subcommand can share the same library, but the first migration should
reuse the existing recorder path.

The runner owns session-local state that cannot be reconstructed from daemon
memory:

- Child process or process tree handles.
- PTY master, PTY writer, or stdio pipe handles.
- Recorder IPC socket for snapshot notifications.
- Command-trace bridge socket and shim environment.
- Session follower socket and backlog.
- ACP prompt side-channel fan-out for ACP child helpers.
- Pending input, resize, signal, prompt, and stop commands.
- Frame sequencing and replay buffers.
- `.ahr` output and snapshot sidecars when recording output locally.

The daemon owns global indexing and serving:

- Control, ACP, REST, and daemon task-manager listeners.
- Task/session/draft database rows.
- REST/SSE/WebSocket subscribers.
- Tray metrics and upstream upload.
- Routing from user-facing APIs to the active runner control socket.

The runner must never need the daemon's in-memory `recorder_senders` map to
keep the agent alive. That map can be rebuilt after adoption by connecting to
the runner control socket and by receiving a fresh runner registration.

### Runner Internal Components

The runner is a small supervisor around existing recorder components:

| Component       | Existing base                                                 | Runner responsibility                                                                       |
| --------------- | ------------------------------------------------------------- | ------------------------------------------------------------------------------------------- |
| Child owner     | `PtyRecorder`, `AcpAgentSession`, agent launcher process      | Own process handles and termination policy.                                                 |
| PTY adapter     | `RecordingSession`, `PassthroughRecorder`                     | Capture output, write input, apply resize, detect exit.                                     |
| Recorder IPC    | `ah_recorder::ipc::IpcServer`                                 | Keep snapshot hooks working across daemon generations.                                      |
| Session socket  | `SessionSocket`, `SessionHub`                                 | Serve followers and retain bounded backlog.                                                 |
| Local bus       | new wrapper around current task-manager side-channel patterns | Let child helpers publish events or subscribe to prompts without knowing daemon generation. |
| Daemon uplink   | `DaemonSessionClient` generalized beyond `SessionEventSeq`    | Discover active daemon, register runner, stream sequenced frames, receive acks.             |
| Control server  | new runner-owned socket                                       | Accept daemon adoption and control commands.                                                |
| Manifest writer | new helper in `ah-recorder` or `ah-core`                      | Publish enough state for daemon adoption and crash recovery.                                |

The local bus is intentionally runner-owned. ACP child helpers and command
trace/event forwarders should connect to the runner bus, not to the daemon's
per-generation task-manager socket. The runner then forwards durable,
sequenced frames to the active daemon. This removes the current problem where
`PreparedSession.recorder_socket_path` points at a socket owned by the old
daemon generation.

### Launch Shapes

#### Native TUI Agents

For Codex, Claude Code, Goose, OpenCode, and similar TUI agents, the prepared
argv remains:

```text
ah agent record --session-id <id> --headless \
  --runner-manifest <path> \
  --runner-control-socket <path> \
  --runner-local-bus <path> \
  -- <agent command ...>
```

The runner is started outside the pane and outside every supervised tree, in
the parenting model of
[Live-Upgrades.md § Who starts the runner](Live-Upgrades.md#who-starts-the-runner)
(amended 2026-11-03: previously "the multiplexer launches this argv", which
would make the runner the pane's descendant); the pane runs
`ah session attach` as its viewer. `ah agent record` writes the manifest,
starts the child agent in a PTY, starts its session socket, and registers with
the daemon. The inner agent never connects directly to the daemon unless it is
using a protocol that already has its own durable reconnect path.

#### ACP Agents Wrapped by Recorder

When the prepared argv launches `ah acp client` inside `ah agent record`, the
outer recorder remains the runner. The ACP client should connect to the
runner-local bus for event forwarding and `SendPrompt` delivery. The runner
then maps ACP events into sequenced daemon frames and maps daemon `SendPrompt`
control commands back to the ACP prompt subscriber.

This preserves the existing ACP side-channel behavior while making it
generation-independent.

#### Direct ACP Sessions

Direct daemon-owned `AcpAgentSession` is not hot-upgrade-safe because it owns
the ACP subprocess, stdin/stdout framing, pending JSON-RPC request state, and
terminal command executors in daemon memory. Upgrade-safe direct ACP execution
must be moved into a runner process. The daemon may still expose ACP APIs, but
the live ACP session state must be controlled through the runner control
socket.

#### Terminal Commands Spawned by ACP

`TerminalCommandExecutor` already uses `PassthroughRecorder` and session sockets
for ACP `terminal/create`. If the executor runs inside an ACP child process
that is itself under a runner, daemon upgrades do not interrupt the terminal
command. If a future daemon path owns terminal executors directly, those
executors must become child runners or be hosted by the session runner.

### Upgrade Adoptability Classification

"Direct ACP is not hot-upgrade-safe" is a rule the upgrade path must be able to
**enforce**, not merely state. Every live session therefore carries an
`upgrade_adoptability` class the daemon can enumerate before it agrees to a
handoff:

| Class                      | Meaning                                                                                                        | Upgrade behavior                                                          |
| -------------------------- | -------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------- |
| `runner_adoptable`         | owned by a survivable session runner with a control socket + sequenced frames                                  | adopted normally (Phase 4)                                                |
| `legacy_event_only`        | pre-runner recorder that only speaks `RegisterSession { last_event_seq }`                                      | events survive; interactive control may briefly drop; adopted best-effort |
| `remote_lease_salvageable` | backed by provisioned remote substrate, carried by the instance-lease salvage window (Phase 4b)                | re-adopted by reconcile, not by local handoff                             |
| `daemon_owned_unsafe`      | live agent I/O owned directly in daemon memory (direct `AcpAgentSession`, daemon-thread `PassthroughRecorder`) | **blocks a hot upgrade**                                                  |

The upgrade command **enumerates every live session's class during Phase 2**.
If any session is `daemon_owned_unsafe`, the upgrade must do one of:

- **block** the hot upgrade by default, with a diagnostic naming the offending
  sessions; or
- **downgrade to a disruptive restart** only with explicit operator consent
  (`--force` / `--allow-disruptive`), recorded as an interrupted-session event.

There is no silent path that hot-upgrades away a `daemon_owned_unsafe` session —
doing so would drop its agent I/O. To keep that set empty by construction, the
daemon **refuses new direct-ACP launches (and any new direct daemon-owned
agent-I/O launch) unless they are runner-wrapped** (`ah agent record` or a
runner process); a direct launch request returns a structured error pointing at
the runner-wrapped form. `daemon_owned_unsafe` is thus reachable only for legacy
in-flight sessions, never for newly started ones, and every green-field
deployment upgrades cleanly.

### Session Runner Manifest

Each runner writes a manifest before it starts the third-party agent:

```json
{
  "schema": 1,
  "session_id": "01JZ...",
  "runner_pid": 12345,
  "runner_generation": 7,
  "runner_version": "1.4.0",
  "daemon_generation": 12,
  "started_at": "2026-05-22T12:00:00Z",
  "agent": {
    "software": "claude-code",
    "display_name": "Claude Code",
    "argv": ["claude", "..."]
  },
  "workspace_path": "/path/to/workspace",
  "recording_path": "/path/to/events.ahr",
  "session_socket": "/run/user/1000/ah/sessions/01JZ.sock",
  "runner_control_socket": "/run/user/1000/ah/runners/01JZ.sock",
  "runner_local_bus_socket": "/run/user/1000/ah/runners/01JZ.bus.sock",
  "last_emitted_frame_seq": 1842,
  "last_daemon_ack_frame_seq": 1839,
  "protocol": {
    "runner_control": 1,
    "runner_local_bus": 1,
    "task_manager_wire": 2
  }
}
```

Default path:

- Linux: `${XDG_RUNTIME_DIR}/ah/runners/{session_id}.json`
- macOS: `${TMPDIR}/ah/runners/{session_id}.json`
- Windows: `%LOCALAPPDATA%\AgentHarbor\run\runners\{session_id}.json`
- `AH_SOCKET_DIR` overrides the runtime directory for tests.

The manifest is advisory and recoverable. The daemon validates runner liveness
by connecting to `runner_control_socket` and checking the process ID.

In the default directory, wherever the manifest is,
`{session_id}.agent.json` records what the agent runs and how a new launch
would resolve it: `software`, `executable`,
`canonical_executable`, `identity`, `version` and `resolution`, as the
process that launched the agent resolved them
([Live-Upgrades.md § Detecting a pending upgrade](Live-Upgrades.md#detecting-a-pending-upgrade)).
There `software` is the agent's command name (`claude`), not the
`claude-code` spelling above. The runner the recorder implements today
writes the schema `agent-harbor.runner-manifest.v1`
(`crates/ah-tui/src/record.rs`), only when `--runner-manifest` names a path;
LU-M6 writes it, and the agent file, for every recorded session at the
default path above.

On Linux the manifest also carries `containment`, written by the runner
(`crates/ah-tui/src/record/session_containment.rs`): `status` `unavailable`
with the `reason` when the runner has no session cgroup; `prepared`, written
before the agent starts, with the session `cgroup` and the OOM baseline of its
`memory.events` (`oom_baseline`); `running`, once the agent's process is
adopted, with its `execution` (session cgroup, root PID and start time, boot
id, baseline); and `ended`, with the classified `end` of the execution. It
holds no secret. It is what a supervisor that lost its memory reads to tell
the execution, fence it, and collect its OOM evidence
([Agent-Session-Supervision.md §5](Agent-Session-Supervision.md#5-recovery-classification-and-continuation-input)).
_Amendment (Agent Session Supervision M4 P2, 2026-11-24), approved by the operator on 2026-11-25._

The manifest also names the execution the runner serves and the boot it
counts in, written before the agent starts: `host_boot_id`, and, for a
runner of a supervised launch, `execution_epoch` and `execution_id` (from
the runner's `--execution-epoch` and `--execution-id`, which the daemon's
launch passes from the consumed launch fence and its allocation), with
`substrate` `{"kind": "local_process"}` (a runner has no native or remote
substrate identity of its own). The manifest is owner-only (`0600`, written
through a temporary file renamed into place) and secret-free: the agent's
arguments are redacted as a launch capsule's are
(`ah_local_db::redact_launch_arguments`: an inline key, token or credential
option is absent) and no environment value is written. For a supervised
launch the daemon passes the manifest's path with `--runner-manifest` and
records it as the obligation's `runner_manifest_id`: the default path
above, keyed by the session, never a directory named after a daemon's
process. The runner does not remove it when it exits; rehydration does. A
daemon that restarts finds the runner through that record and validates it
against the manifest
([Agent-Session-Supervision.md §4](Agent-Session-Supervision.md#4-reconciliation-and-exclusive-recovery),
"Validating a reconnecting runner"). _Amendment (Agent Session Supervision
M4 deliverable 4, 2026-12-06), approved by the operator on 2026-12-06._

The runner's reports
([Agent-Session-Supervision.md §3.3](Agent-Session-Supervision.md#33-runner-heartbeats-and-lifecycle-reports))
may also be spooled, in `{session_id}.reports.jsonl` beside the manifest or
in `supervision.report-spool-dir` (the id encoded as in the manifest's file
name; owner-only, one JSON report per line, capped by
`supervision.report-spool-max-bytes`), when `supervision.report-spool` is
true; it is off by default. The daemon passes these keys to the runner as its
flags ([Configuration.md § `[supervision]`](Configuration.md#supervision-section)).
The manifest's `containment` also records the execution epoch the runner
reports (`execution_epoch`), which the daemon's launch gives it as
`--execution-epoch`. _Amendment (Agent Session Supervision M4 P3,
2026-11-25; keys and flag in place of environment variables, M4 P3b,
2026-11-26)._

### Runner Registration

Runner to daemon registration should be a new opening handshake. It can live in
`TaskManagerMessage` for wire compatibility, but it must be semantically
different from the current event-only `RegisterSession`:

```rust
RegisterRunner {
    session_id: Vec<u8>,
    runner_pid: u32,
    runner_generation: u64,
    daemon_generation_seen: u64,
    manifest_path: Vec<u8>,
    runner_control_endpoint: Vec<u8>,
    session_socket_endpoint: Vec<u8>,
    runner_local_bus_endpoint: Vec<u8>,
    last_daemon_ack_frame_seq: u64,
    capabilities_json: Vec<u8>,
}
```

The existing `RegisterSession { last_event_seq }` remains supported for older
recorders, but hot upgrades require a frame sequence that covers every frame
type, not only `SessionEventSeq`.

### Frame Sequencing

All runner-to-daemon frames that affect observable session state must carry a
monotonic `frame_seq`:

- `SessionEvent`
- `PtyData`
- `PtyResize`
- `CommandChunk`
- `PtyExit`
- `ExitStatus`
- `SessionFileEvent`
- future stream frames

The daemon persists the highest acknowledged `frame_seq` per session. On
reconnect the runner starts at `last_daemon_ack_frame_seq + 1`. The daemon
deduplicates frames with sequence numbers less than or equal to its durable
cursor.

The current `SessionEventSeq` mechanism in `crates/ah-core/src/task_manager_wire.rs`
is the seed for this, but it is not sufficient because it excludes PTY and
follower stream state.

Unlike `DaemonSessionClient`'s current producer-side confirmation model
("bytes flushed = durable enough"), hot-upgrade runners need explicit daemon
acks. The daemon should acknowledge the highest frame sequence it has durably
handled. The runner updates `last_daemon_ack_frame_seq` only after receiving
that ack, then persists the manifest. If the daemon dies after reading a frame
but before acknowledging it, the runner sends the frame again and the new daemon
deduplicates by `frame_seq`.

### Runner Control

The daemon sends interactive control to a runner through the runner control
socket, not through daemon-local task handles:

- `QueryRunner`
- `AdoptByDaemon`
- `SendPrompt`
- `InjectInput`
- `PtyResize`
- `Signal`
- `Stop`
- `QueryStatus`
- `DrainForDaemonUpgrade`

The runner answers with explicit acknowledgements and includes its current
`frame_seq` cursor. This makes `stop_task`, follow-up prompt delivery, and
follower attach work after daemon adoption.

Runner control must be generation-aware. The runner tracks the controlling
daemon generation in its manifest. During upgrade, the old daemon sends
`DrainForDaemonUpgrade`, then the new daemon sends `AdoptByDaemon`. After
adoption succeeds, the runner rejects mutating control requests from the old
generation with `StaleDaemonGeneration`.

**Idempotency is mandatory for every mutating runner command.** An ack alone is
not enough: an `InjectInput` redelivered across a reconnect would double-type
into the agent. So `SendPrompt`, `InjectInput`, `PtyResize`, `Signal`, and
`Stop` each carry a `control_command_id` (stable across reconnect/retry) plus a
`payload_hash`. The runner keeps a **durable** dedupe table keyed by
`control_command_id`, retained for **at least the maximum drain + reconnect +
retry window** (not a short TTL), and applies each command **at most once**: a
redelivered command (same id) is ack'd from the dedupe record and **never
re-applied to the agent**, while a delivered-but-unacked command is safely
retried because the runner recognizes the id. Commands are applied in
**monotonic per-session order** (`control_command_seq`), so a retried older
command cannot overwrite a newer applied one. A duplicate `control_command_id`
arriving with a mismatched `payload_hash` is rejected as a client bug rather than
double-applied.

### Compatibility with the Current Local Task-Manager Socket

During migration, a runner may still open the old per-daemon
`PreparedSession.recorder_socket_path` for compatibility. That connection
should become best-effort and disposable:

- Session survival must not depend on it staying connected.
- `SendPrompt`, input injection, resize, and stop must also work through the
  runner control socket.
- Structured session events must route through the runner daemon uplink.
- PTY-derived dashboard log/status events should be produced by the daemon from
  runner frames, not only from the old local socket handler.

Once runner control and sequenced frames are implemented, new prepared sessions
should stop exposing the daemon's per-instance task-manager socket to child
helpers. They should expose the runner-local bus instead. The daemon can keep
the old local socket for tests and older recorders, but it must not be required
for hot upgrade.

## Handoff Protocol

### Current implementation: signal-based hand-over

The generation/upgrade-socket protocol in the rest of this section is the
target. What ships today on Linux and other platforms is a simpler hand-over
driven by `ah server activate-installed-version` (the _coordinator_) and the
successor it spawns with `--upgrade-from <pid file>`. On macOS an activation
hands over in place instead: no successor process is started
([In-place hand-over (macOS)](#in-place-hand-over-macos) below). The
overlapping hand-over described here
(`crates/ah-cli/src/daemon/{activate,upgrade,upgrade_overlap,handover,shutdown}.rs`)
is also how a daemon running as a CLI child on macOS is handed over to a
launchd-started one (DMI-AREQ1 decision D6). Its one
irreversible step is the successor asking the predecessor to drain (SIGTERM on
Unix, `CTRL_BREAK_EVENT` on Windows): no released predecessor can resume
serving after it. There is no hand-over when a live daemon that already runs what the activation would start is kept,
and only the current pointer is published: its identity executable is the
daemon binary the activation would hand over to and, where the process's
environment is readable (Linux), its `AH_RUNTIME_ROOT` names the installed
version and its `AH_ACTIVATION_STORE` the store. Where the kernel refuses the
environment (a non-dumpable daemon, APR-AREQ6), the `runtime_root` and
`activation_store` its PID file publishes must name them instead; a PID file
that predates those fields leaves the identity executable to decide, as an
unreadable environment does. `home-switch` activates on
every switch, so without this rule an unchanged pin restarted the daemon
every time (issue
`2026-11-04-every-home-switch-restarts-the-daemon-even-on-an-unchanged-pin`).
Otherwise the phases are ordered around that step:

1. **Prepare.** The successor validates the hand-over (runner adoption
   compatibility, from the activation store) and does nothing the predecessor
   can observe: it does not touch the PID file or the sockets, and it does not
   open the daemon database, because opening it migrates it and a migration
   the successor adds is one the predecessor's build refuses on its next start
   ([Local-State-Isolation.md](Local-State-Isolation.md), DBISO-AREQ1). The
   coordinator bounds this phase (`AH_DAEMON_ACTIVATION_PREPARE_TIMEOUT_SECS`;
   by default the daemon discovery timeout, 120 s unless
   `AH_DAEMON_DISCOVERY_TIMEOUT` raises it, see
   [Auto-Daemonization.md](Auto-Daemonization.md) § _Startup: what the PID file
   waits for_). Past it the coordinator aborts: it kills the successor, the
   predecessor was never signalled and keeps serving with its PID file intact,
   and the activation pointer is unchanged.
2. **Commit.** The successor signals the predecessor and records `committed`
   in the hand-over record, atomically with respect to a coordinator abort.
   The record is `<pid file>.handover` (JSON: `successor_pid`,
   `predecessor_pid`, `phase`, `updated_at_ms`, `detail`). Every
   read-modify-write of it holds an exclusive `flock` on
   `<pid file>.handover-lock`, so either the abort is recorded first and the
   successor never signals, or the successor signals first and the
   coordinator does not kill it. Under the lock, held throughout, the
   successor records `signalling`, sends the signal, and then records
   `committed` if the signal was delivered or `failed-before-commit` if it
   failed (`kill()` returning `EPERM`, for example). `committed` is therefore
   never visible, not even to a coordinator polling the record without the
   lock, for a predecessor that was not asked to drain. A failed signal ends
   the hand-over before commit: the predecessor keeps its PID file and keeps
   serving, the activation pointer is unchanged, and the successor exits
   without having touched the database. `signalling` is in doubt: a record
   stays there only if the successor died while signalling or could not
   record the outcome. The coordinator then neither kills the successor (the
   signal may have been delivered) nor publishes the pointer (it may not
   have been); it reports the state when the successor exits, or at the
   takeover backstop. A successor that has delivered the signal takes over
   even if it cannot record `committed`; its later phases then show the
   commit. If it cannot record those either, the predecessor letting go of
   its PID file (or exiting) while the record reads `signalling` is the
   proof: a predecessor that was not signalled keeps both, so the
   coordinator then treats the hand-over as committed and publishes the
   pointer. Phases: `preparing`, `aborted`, `failed-before-commit`,
   `signalling`, `committed`, `draining`, `starting`, `serving`,
   `failed-after-commit`. A record counts only for the hand-over whose
   successor and predecessor pids it names, so a stale record of an earlier
   attempt (a crashed successor) is ignored by both sides. A coordinator of a
   build before `signalling` existed reads that phase as a malformed record,
   which it treats as absent; the lock still keeps it from aborting while the
   successor signals. A successor of such a build records `committed` before
   signalling, so a failed signal there can still be seen as a commit
   (issue
   [2026-10-29-hot-upgrade-successor-stuck-starting](../issues/2026-10-29-hot-upgrade-successor-stuck-starting.org),
   Defect C).
3. **Bounded drain.** The successor waits until the predecessor has exited,
   or has removed its PID file and released its instance lock (it may then
   still be tearing its runtime down, which does not delay the takeover). The
   wait is bounded (`AH_DAEMON_UPGRADE_DRAIN_TIMEOUT_SECS`, default 45 s,
   longer than the predecessor's own 15 s shutdown deadline in
   [Auto-Daemonization.md](Auto-Daemonization.md) § _Graceful shutdown_). A
   predecessor that overruns it, a build whose shutdown is unbounded, is
   force-terminated (SIGKILL, `TerminateProcess`), by pid and only after its
   start time is re-checked, so a recycled pid is never signalled. Only the
   daemon process is terminated, never a process group: runners started
   outside the daemon (terminal launches) survive and reconnect to the
   successor. Sessions the predecessor launched itself through its REST
   executor are bound to its lifetime while their runner is its child
   (`ah agent record` with `--task-manager-socket` stops its tree when its
   parent exits) and end with it, as they do on a graceful exit. A runner the
   predecessor started as a transient user unit of its own (Linux with a user
   manager, [Live-Upgrades.md § Who starts the runner](Live-Upgrades.md#who-starts-the-runner))
   has the user manager as its parent and survives; carrying either kind
   across a hand-over as the successor's own needs runner adoption by the
   successor, which is not implemented.
   _Requirement (operator decision 2026-12-26)._ A planned hand-over ends no
   session with its predecessor: it stops a session whose runner is the
   predecessor's child at the session's next safe checkpoint, and the
   successor resumes it (goal "End no session and no turn in progress").
   The force-termination above re-checks the predecessor's boot and
   executable together with its start time
   ([Agent-Session-Supervision.md SS-23](Agent-Session-Supervision.md#ss-23-clean-up-after-a-crash-ends-only-processes-proved-ours)).
   _Amendment (Agent Session Supervision
   M4, 2026-12-03)._ A predecessor
   that released everything but lingers is force-terminated at the same
   deadline in the background. Progress is logged and written to the record every 5 s.
4. **Start.** The successor takes the instance lock the predecessor released
   (before anything slow, so a client that finds no PID file meanwhile sees a
   running daemon and does not start a second one), publishes the salvage-window extension (Phase 4b
   below), migrates the database, binds the advertised sockets, writes its PID
   file (recording `serving`) and signals readiness. A predecessor still
   tearing its runtime down (step 3) may still hold its REST port. A
   predecessor of this build does not: a daemon that stops without an
   in-place exec closes every listening socket when its servers stop
   (shutdown phase `rest-stop`), including the duplicates it keeps for an
   exec, before it releases its PID file and instance lock. An older
   predecessor kept those duplicates listening until its process exited. So
   the successor retries that bind while it fails with "address in use" and the
   predecessor's process still runs, for at most 30 s; a port in use with no
   live predecessor is someone else's and fails the start at once. Binding
   at once failed every hand-over of the 0.6.24 and 0.6.25 rollouts after
   commit (issue
   `2026-12-06-a-hand-overs-successor-exits-1-after-commit-and-leaves-no-trace-of-why`). Only what accepting
   connections needs is awaited before the PID file; per-session and
   per-ledger-row work (the local resource reconciler's startup passes) runs in
   the background ([Auto-Daemonization.md](Auto-Daemonization.md) § _Startup:
   what the PID file waits for_). While starting, the record's `detail` names
   the startup step the successor is in (`startup step: <step> (began <n>s into
startup)`). If it fails after commit it records `failed-after-commit`.
5. **Coordinator wait.** After commit the coordinator never kills the
   successor: the predecessor is already shutting down, so a killed successor
   would leave no daemon. It waits for the takeover or for the successor to
   exit, with a backstop (`AH_DAEMON_ACTIVATION_TAKEOVER_TIMEOUT_SECS`, default
   600 s, counted from the spawn and never shorter than the prepare budget)
   that is reported, not acted on. Every failure names the phase (and startup
   step) that stalled and who, if anyone, is serving: the predecessor (PID file
   intact), another daemon, a daemon that holds the instance lock without a PID
   file yet (`ah` commands wait for it, each up to the discovery timeout, 120 s
   unless `AH_DAEMON_DISCOVERY_TIMEOUT` raises it, and then fail rather than
   start a second one), or
   nobody (the next `ah` command starts a fresh daemon). A report never says
   that no daemon is running while one holds the instance lock. When the
   backstop expires with the successor still running, the command exits
   non-zero and says that the successor is left running, which step it is in,
   that no daemon serves yet, where its log is (the daemon log, `daemon.log` in
   the standard log directory, which the successor writes like an auto-spawned
   daemon), and that stopping it makes the next `ah` command start a fresh
   daemon.
   The drained predecessor says nothing to the fleet servers it is enrolled
   with: no `Goodbye`, and its enrollment connections stay open until it
   exits, so the successor takes the executor over without the servers
   dropping it ([Auto-Daemonization.md](Auto-Daemonization.md) § _Automatic
   fleet enrollment_, step 4).
6. **Activation pointer.** Commit makes the activation the successor's. The
   coordinator publishes the activation pointer (`current.json`) as soon as it
   sees `committed` (or a later phase), which the successor records only once
   the drain signal was delivered, or sees the predecessor let go while the
   record reads `signalling`, and not after the takeover, so a
   coordinator that stops waiting
   at its backstop, or is interrupted, cannot leave the running daemon and the
   pointer naming different versions. It publishes again after the takeover
   (idempotent); if that publication fails it restores the previous pointer and
   hands the daemon back to the previous generation, as before. A hand-over
   that ends before commit (abort, `failed-before-commit`, a failed drain
   signal included) or in doubt (`signalling`, while the predecessor still
   holds its PID file) leaves the pointer unchanged.
   After a `failed-after-commit` the pointer names the new version
   too: the predecessor is gone either way, so new processes resolve the
   version the operator activated.

A successor that predates the record never writes one. The coordinator then
treats the predecessor having released its PID file (or exited) as evidence
of commit, and otherwise falls back to killing it at the prepare deadline. A
predecessor that predates the shutdown watchdog is handled by the drain bound
and the force-termination above, so the hand-over completes against such
builds too (issue
[2026-10-28-hot-upgrade-handover-times-out-under-load](../issues/2026-10-28-hot-upgrade-handover-times-out-under-load.org)).

### In-place hand-over (macOS)

> **Decision (operator, 2026-11-20), authoritative.** On macOS, activation
> hands over by **exec in place**: the launchd-started daemon drains its
> in-flight requests and `execve(2)`s the new build under the same pid, so it
> stays launchd's job and keeps the identity its macOS grants follow
> ([Computer-Use.md](Computer-Use/Computer-Use.md), decision D6). Linux and
> other platforms keep the overlapping hand-over above, unchanged.
>
> **Decision (operator, 2026-11-23), authoritative.** This holds on fleet
> Macs too: the daemon always starts through launchd, and where the signed
> app bundle is installed, the bundle wins. The fleet's pinned build reaches a
> fleet Mac as that bundle, whose deploy installs the CI-signed full end-user
> app and activates it
> ([Packaging.md § PKG-AREQ8](Packaging.md#pkg-areq8-a-fleet-macs-deploy-installs-the-full-end-user-app-activates-every-part-of-it-and-checks-it-statusapproved);
> [Computer-Use.md](Computer-Use/Computer-Use.md) beside D6).

Why: on macOS the daemon is the job of the LaunchAgent
`com.agent-harbor.daemon` (D6), launchd runs one instance per label, and a
successor forked by the coordinator would be neither launchd's job nor the
identity the grants were given to. The activation coordinator therefore starts
no process on macOS (the overlapping fork, `upgrade_overlap.rs`, is not compiled
there, and the source guard `every_daemon_start_path_is_a_listed_site` holds
it). The mechanism is `ah_server::exec_handover`; the daemon's side is
`crates/ah-cli/src/daemon/exec_in_place.rs`.

A hub replica that shares its database with peers
(`AH_COORDINATION_MODE=db-claimed`) is not handed over in place (approved by
the operator on 2026-12-09, relayed by agent-upgrades). Its new build refuses the start before it
touches the database, so the hand-over fails and the previous build keeps
serving. Replicas upgrade by rolling restart
([Durable-Execution-State-and-HA.md § FHA-AREQ4](Durable-Execution-State-and-HA.md#fha-areq4-a-hub-upgrade-is-a-rolling-restart-statusapproved-operator-2026-12-01)).

1. **Target.** The grants survive only an in-place update of the signed app
   bundle, so a daemon that runs the bundle's own daemon binary
   (`<App>.app/Contents/Resources/cli/ah`, the program the LaunchAgent
   registration names) is handed over only to that binary, updated in place
   (the operator's decision of 2026-11-21, "never displace the bundle",
   [Computer-Use.md](Computer-Use/Computer-Use.md) beside D6). An activation
   that would hand such a daemon over to a binary in the activation store or the
   Nix store, or outside an app bundle, is refused before anything happens, with
   the operator action named: install or update the signed app bundle in place,
   then rerun the activation with
   `--daemon-bin <App>.app/Contents/Resources/cli/ah`. The daemon checks the same
   and also that the target is its own executable's path (it execs only an
   update of the bundle it runs from; a daemon running the retained copy of
   step 6 compares with the bundle path it stands in for). A daemon of another
   build (a Mac without the app bundle, where nix-darwin or Home Manager
   activations run) has no bundle to displace: it is handed over in place to
   whatever the activation names, a Nix-store or activation-store build
   included. An activation with no
   live daemon, or one that already runs the binary (same path and the same file
   identity, which an in-place update changes), only publishes the pointer.
2. **Request.** The coordinator first validates the runner live references
   of the activation store as the overlapping successor does before its drain
   ([Live-Upgrades.md](Live-Upgrades.md) § Stale runner references): a live
   runner of an unsupported protocol version refuses the hand-over before
   anything changes, and a reference whose process is gone is removed
   (test: `e2e_in_place_activation_reaps_runner_references_whose_process_is_gone`,
   `crates/ah-cli/tests/daemon_hot_upgrade_m3.rs`). It
   then publishes the pointer (the bundle is already
   updated in place), writes `<pid file>.exec-request` (target, daemon pid, a
   request id, and the installed-version directory and store it publishes,
   step 4) and sends the daemon `SIGWINCH`, whose default disposition is to
   ignore it, so a daemon of an older build is not killed by it: the
   coordinator then stops that daemon itself and continues (approved by the
   operator on 2026-12-09, relayed by agent-upgrades), but only a daemon it
   proves to be this user's Agent Harbor daemon of an older build: the PID file
   is this user's and still names the pid, a daemon holds its instance lock,
   the process is alive and this user's, and the version its PID file
   advertises is not the target's. It sends that daemon `SIGTERM`, its clean
   stop, waits up to 30 s for the process to exit and the instance lock to be
   released, and then starts the target build as a client would (the pointer
   already names it). What it cannot prove, or a daemon still running after
   the wait, ends the activation with an error that names the operator action:
   stop the daemon with `kill -TERM <pid>` (`ah` has no stop command), then
   rerun the activation.
3. **Check, then drain.** The daemon takes the request, runs the target
   (`--version` must succeed) and records `accepted` with the target's file
   identity (device, inode, size, modification time, mode and owner, the same
   before and after that run), or `refused` with the reason, and serves on. It
   refuses the build it already fell back from (step 6), and so does the
   coordinator, before it publishes the pointer. It then keeps its sockets and
   PID file, stops accepting, and lets in-flight connections and requests
   finish (bounded by `AH_DAEMON_EXEC_DRAIN_TIMEOUT_SECS`, default 8 s, well
   inside the shutdown watchdog); the shutdown sequence runs as for a stop,
   and the exec replaces its exit.
4. **Listeners across the exec.** The daemon keeps a close-on-exec duplicate of
   every listening socket it owns (control, task-manager and ACP sockets, the
   REST listener and the REST server's session listener). Right before the exec
   it marks every descriptor close-on-exec except those duplicates, whose flag
   it clears, and writes their numbers by role to `<pid file>.exec-state`. The
   new image adopts each by role instead of binding: the sockets never stop
   listening and their paths never disappear, so a client connecting across the
   exec waits in the listen queue and is never refused.
   A Unix-domain socket is keyed by its role and the path it is bound to
   (`getsockname(2)`), and the state names that path in an optional `path`
   field: an `AH_HOME` daemon has two task-manager sockets
   ([Auto-Daemonization.md](Auto-Daemonization.md) AD-AREQ10), and both are
   registered, both stop accepting before the exec, and both pass. An image
   adopts a passed socket only where the socket itself says it is bound. The
   daemon binds every socket in a private staging directory beside its final
   path (`<dir>/.<random>/s`, then linked to `<dir>/<name>`), and the kernel
   keeps reporting the staging path, so for such a socket the check is the
   directory it was bound in; no two sockets of one role share a directory.
   A socket it needs that was not passed (`$AH_HOME/run/task-manager/`'s,
   after an image that predates it) it binds afresh, creating that
   directory owner-only first. When the directory exists and is not a
   `0700` directory of this user's, it binds nothing there but still
   starts, serving the transition path alone and reporting why
   (AD-AREQ10). A passed socket it did not take is closed once it is ready,
   so nothing listens with nobody accepting. The sockets are listed in
   the order registered, the transition path `$AH_HOME/task-manager.sock`
   first, so an image that predates `path` and takes the first socket of a
   role takes the one it knows; a current client skips the other, which
   accepts nothing until that image closes it (Auto-Daemonization.md
   § Sockets and ports). There is no new role: an image that predates it
   could not decode the state and would adopt nothing. Accepted connections
   end at the exec; their clients reconnect as after any hand-over. That
   includes the session runners' established connections: a runner's control
   link and event uplink to the task-manager socket do not survive the exec;
   the runner keeps running (it is not the daemon's child) and makes them
   again to the new image, which takes them from the listen queue. Nothing of
   the session is lost: the control link re-registers and resends its output
   from the offset it announces, and the uplink resumes from the last event
   the daemon confirmed. REST/SSE and ACP clients reconnect from their
   cursors. Tests: `session_runner_survives_the_in_place_handover_and_reconnects`
   (`crates/ah-cli/tests/daemon_hot_upgrade_handover.rs`) and the
   `e2e_in_place_handover_*` scenarios
   (`crates/ah-cli/tests/daemon_hot_upgrade_m3.rs`) assert the reconnect and
   the exact events.

   **The new image's environment.** The new image runs with the old image's
   environment, the daemon's own, `PATH` included: nothing of the
   coordinator's environment reaches it (an activation hook's `PATH` differs
   from the sessions'), so the hand-over alone does not change the host-tool
   fingerprint of the daemon's identity, as the spawned successor's
   inherited `PATH` does not ([Live-Upgrades.md](Live-Upgrades.md) OD-18).
   Two values name the build the new image runs, and those are replaced:
   `AH_RUNTIME_ROOT` (the installed-version directory) and
   `AH_ACTIVATION_STORE` (its store), with the values the activation
   publishes, which it writes into the private request file of step 2, not
   into any environment. The exec does not carry the old image's payload
   stamp (`AH_DAEMON_PAYLOAD_VERSION`, so the new build publishes the
   identity it computes) or its spawner's readiness token, and `AH_BIN`, when
   set, names the program exec'd. A fallback or restart image (steps 5 and 6)
   runs with the old image's environment as it was. Test:
   `the_exec_d_image_runs_with_the_daemons_environment_and_the_published_runtime_root`
   (`crates/ah-cli/tests/daemon_exec_in_place.rs`).

   **Answering first.** The new image adopts the passed listeners and starts
   its accept loops before the slow parts of its startup: an image started by
   an exec in place (new build, fallback or restart) sets up the VM launchers
   (whose `tart --version` probe can take its full 15 s) and opens the
   sandbox-job manager (snapshot-provider probe and the R4 reconcile) in the
   background. A request that needs one of them waits for that capability
   only: a VM launch waits for the launchers, and a sandbox-job request (and
   the in-use check of a starting point's deletion) waits for the manager, so
   no sandbox job is launched before the R4 reconcile. The cloud-lease
   reconciler does not wait: while the manager is still opening, a
   sandbox-job lease counts as live (it is not reaped), and a later pass
   decides. In the image started as the new build, the background steps
   begin only at the commit point of step 6, once the held-back migrations
   are applied, so they never run against the previous build's schema;
   nothing of the start before the commit waits for them. A capability whose background setup fails answers
   as it did when it failed at startup (an unconfigured VM launcher; `501` for
   sandbox jobs); its readers are never left waiting. Everything else is
   answered at once. The order of the rest is unchanged: the PID file is
   still published before ledger reconciliation, and the identity check
   before `execve`, the descriptor hygiene of this step and the fallback of
   step 6 are untouched. A cold start keeps the old order (the PID file waits
   for both steps); the same deferral would be safe there, but is not needed
   for a hand-over.

   Bound: a client connected across the exec gets its answer within 12 s.
   Measured in two runs on a loaded Mac (load 18 to 25), with `tart
--version` forced to its 15 s timeout: drain 0.27 s, exec to the new
   image's first step 0.2 s, the new image's startup to its PID file 0.9 to
   1.2 s, slowest answer 1.3 to 1.7 s (before the change: about 80 s, of
   which the VM launchers took 13 to 20 s and the sandbox-job manager 47 to
   56 s). 12 s covers a drain that uses its
   whole 8 s budget plus that start, and stays below the 15 s the forced-slow
   probe alone costs. Test:
   `the_exec_d_image_answers_before_its_slow_startup_steps_finish`
   (`crates/ah-cli/tests/daemon_exec_in_place.rs`).

5. **Previous build, and the target checked again.** Before the exec the
   daemon copies its own running executable (opened at startup, so it is the
   build that runs even after the bundle's file was replaced; a clone on APFS)
   into the private `<pid file>.exec-previous/` (created `0700`, used only
   while it is a directory of this user with no access for others, never
   through a link) and records it, with its file identity, in the durable
   `<pid file>.exec-record` (`exec-pending`). Immediately before `execve` it
   compares the target's file identity with the one recorded at step 3
   (macOS has no `fexecve(2)`, so the path is what is exec'd). A target that
   changed in between (replaced while the daemon drained) is not exec'd: the
   record says `aborted` with both identities, nothing is recorded as known
   bad, and the daemon, already drained, execs its preserved copy of its own
   build with the listeners. It serves on under the same pid, no connection
   is refused, and the coordinator reports that nothing was handed over. A
   change in the instant between that comparison and `execve` is the one
   left; it is caught as a failed start (step 6).
6. **Failed start, no crash loop.** A new build that cannot become ready is
   replaced by the previous one, once:
   - the target not running is refused at step 3, while the daemon serves;
   - `execve` failing leaves the image intact, and it execs its preserved copy
     with the listeners;
   - the new image failing to start, or not ready within
     `AH_DAEMON_EXEC_READY_TIMEOUT_SECS` (default 120 s), execs the previous
     build with the listeners;
   - the new image dying before it is ready: launchd's `KeepAlive` restarts the
     job's registered program, whose very first step (before configuration or
     logging) finds the record still `exec-pending` and execs the previous
     build, so launchd sees a single restart and its throttle is not tripped.

   Before a fallback exec the record moves to `fallen-back` durably, so a
   fallback happens once per hand-over, and the failed build is recorded as
   known bad in `<pid file>.exec-known-bad` (private like the other files): its
   file identity at the bundle path and the preserved copy of the previous
   build, which is retained. The image that becomes ready records `serving` (or
   `fallback-serving`); the coordinator reports a fallback as a failed
   activation and restores the previous pointer. The first exec of a freshly
   copied binary can take longer on a loaded Mac than the exec state is
   honoured (60 s). The previous build then starts without it, finds itself
   to be the retained build serving in place of the failed one, and records
   `fallback-serving` all the same. It does not adopt passed listeners
   without that state: it binds its sockets afresh, so a connection waiting
   in an old listen queue at that moment is dropped and its client
   reconnects.

   The registered program is the bundle path, which after the in-place update
   holds the failed build, and launchd restarts that program after any later
   crash of the previous build, as it starts it at login or boot (`ah server
start --no-access-point-loop --at-startup`). So the first step of every
   start, before configuration or logging and before the `--at-startup`
   decision, also checks the known-bad record: a start whose own executable is
   the failed build execs the retained previous build in its place, with the
   same arguments, as the same start. That costs one exec per start; the
   retained build execs nothing at startup, so nothing ping-pongs, and a
   retained build that crashes is restarted the same way, one exec per start,
   as any crashing build is (launchd's throttle applies as usual). If the
   retained copy is missing or changed, the start says so on standard error and
   runs the failed build.

   The previous build runs from the retained copy for as long as it serves:
   the copy stays on disk, `AH_BIN` names it (so the sessions it starts run the
   build that serves), and the daemon identifies itself by it. It accepts an
   in-place update of the bundle it stands in for (step 1 compares the target
   with the bundle path, not with the copy's path). A client of the failed
   build, which identifies itself by the bundle path's file, keeps that daemon
   instead of replacing it (replacing it would only start the failed build,
   which execs the same previous build); a client of any other build follows
   the usual identity rules. The record and the retained copy are cleared when
   a different build at the bundle path serves: after an activation of it from
   this state, or at the first start that finds another file at the bundle
   path (an update installed while no activation ran). A copy preserved for a
   hand-over that then serves is removed at once, before the new image
   records `serving`, so whoever sees `serving` (the coordinator, a client)
   finds it gone. A removal that fails does not hold `serving` back (the new
   build serves either way): the image reports it on standard error, and the
   next hand-over, which removes the earlier copies before it preserves its
   own, removes it. One left by an aborted hand-over (step 5) stays until the
   next hand-over. Test:
   `serving_is_recorded_only_after_the_preserved_previous_build_is_removed`
   (`crates/ah-server/tests/exec_handover.rs`).

   **The database.** A fallback always finds the database at the previous
   build's version, because the new image migrates only after the point past
   which no fallback can happen. This is the rule the overlapping successor
   keeps in its prepare phase (§ Current implementation: signal-based
   hand-over, step 1, "Prepare", and
   [Phase 1: New Daemon Initialization](#phase-1-new-daemon-initialization):
   migrations must stay compatible with the old daemon until commit), and it
   follows from
   [DBISO-AREQ1](Local-State-Isolation.md#dbiso-areq1-a-released-build-always-opens-its-own-state-whatever-else-ran-on-the-machine):
   a released build always opens its own state, so a rollback must not leave
   the previous build a database it refuses.
   - Until it commits, the image started as the new build opens its
     databases without migrating them: it opens the file, converts a
     plaintext file under the daemon key and sets WAL (none of which the
     previous build refuses), and records the migrations it owes. Its
     startup steps before the commit run against the schema as the previous
     build left it, so none of them may read or write the rows of a table a
     migration of a later build can change: such a query fails on a column
     the previous build lacks, the start falls back, and the build can never
     be handed over in place (FES-M2's `sessions.origin_front_end`, which
     0.6.17 lacks, failed every 0.6.17 → 0.6.20 hand-over this way). The start-up
     reconciliation of the sessions the previous daemon left (settling the
     `running` rows whose event log ended, marking active VM sessions failed
     and the other running rows interrupted, and reconciling the image
     artifacts) therefore runs at the commit point, below, not where a fresh
     start runs it. The REST server does not serve and the accept loops do
     not start before the commit, so no request reaches the schema;
     connections wait in the listen queue.
   - **The commit point** is the last step of the new image's start before
     it serves: after every step that can fall back (the test fault of
     `AH_TEST_EXEC_HANDOVER_FAULT` included) and immediately before it
     spawns its accept loops and publishes its PID file. There it records
     `committed` in `<pid file>.exec-record`, disarms the readiness watchdog,
     applies the owed migrations under each database's migration lock, runs
     the start-up reconciliation of the persisted sessions against the
     migrated schema, and then serves and records `serving`. From
     `committed` on nothing runs the previous build: a failure of the image,
     the reconciliation's included, is not replaced by a fallback (as a
     fresh start's reconciliation failure is not), and a start after a crash
     finds no `exec-pending` record.
   - A fresh start, and a fallback or restart image, migrate as they open,
     and reconcile the persisted sessions right after, as before.

   Tests: `a_fallback_finds_the_database_as_the_previous_build_left_it`
   (`crates/ah-cli/tests/daemon_exec_in_place.rs`), with the test-only
   extra migration of `AH_TEST_EXEC_HANDOVER_EXTRA_MIGRATION`, which only
   the image started as the new build owes; and
   `a_new_build_that_adds_a_session_column_settles_the_previous_builds_sessions_after_its_commit`
   (same file), which hands over in place a daemon whose database has the
   schema before FES-M2 (its later migrations reverted by their own down
   migrations) and holds a `running` session whose event log ended: the new
   build serves, the column exists, and the session is settled. The previous
   build there is the test's own build, so the test-only hook
   `AH_TEST_EXEC_HANDOVER_HOLD_MIGRATIONS` (a file; while it exists, the
   daemon's opens hold pending migrations back, as a build that does not know
   them leaves them) keeps it from migrating the database before the exec.

7. **State is private.** The request, the state and the record are this user's
   private files: written atomically with mode `0600`, honoured only as a
   regular file owned by the effective user and opened with `O_NOFOLLOW`
   (`ah_server::private_request`, shared with the launchd start request); the
   request and the state count once and only while fresh, the state only for
   the same pid. Nothing of the hand-over goes through the environment; the
   exec drops the old image's payload stamp and readiness token, and the
   values the new build runs with come from the request (step 4, "The new
   image's environment").

### Persistent Daemon Identity

The daemon PID file gains generation and upgrade fields:

```json
{
  "pid": 1234,
  "version": "1.4.0",
  "generation": 12,
  "state": "active",
  "started_at": "2026-05-22T12:00:00Z",
  "control_sock": "/run/user/1000/agentharbor/daemon.sock",
  "task_manager_sock": "/run/user/1000/ah/task-manager.sock",
  "acp_sock": "/run/user/1000/agentharbor/acp.sock",
  "rest": { "host": "127.0.0.1", "port": 3001 },
  "upgrade_sock": "/run/user/1000/agentharbor/upgrade-12.sock",
  "capabilities": {
    "hot_upgrade": 1,
    "fd_passing": true,
    "runner_adoption": true
  }
}
```

`state` values:

- `starting`: listeners may be bound, but the daemon is not ready.
- `active`: clients should connect to this generation.
- `draining`: clients should reconnect to the active generation.
- `rollback_only`: the new daemon failed before commit and the old daemon is
  serving again.

PID file updates are atomic write plus rename, as in
`crates/ah-server/src/pidfile.rs`.

### Durable Upgrade Transaction

The PID file alone cannot make commit atomic across two processes. If the
successor writes `state=active` and then crashes **before** the predecessor
durably records that it has yielded, the PID file and the predecessor's on-disk
state disagree, and recovery cannot tell which generation owns the listeners.
So every hot upgrade is tracked by a **durable upgrade-transaction record**
(atomic write+rename next to the PID file; a row in the shared DB for the
multi-replica server), advanced through explicit states:

```json
{
  "upgrade_id": "01JZ...",
  "old_pid": 1234,
  "old_generation": 12,
  "new_pid": 5678,
  "new_generation": 13,
  "state": "prepared",
  "owner_pid": 1234,
  "owner_generation": 12,
  "updated_at": "2026-05-22T12:00:01Z"
}
```

`state` advances `prepared → listeners_transferred → adoption_validated →
committed | rolled_back`. Rules:

- Each transition is a **compare-and-swap on `(owner_pid, owner_generation)`**: a
  process may advance the record only while it still holds the expected owner
  tuple, so two processes can never both believe they serve.
- The successor advances to `committed` and flips `owner_*` to itself **only
  after the predecessor has durably acknowledged `CommitGeneration`** (Phase 6).
  The PID file's `state=active` at the new generation is published **after** the
  record reaches `committed`, never before — so a successor crash mid-commit
  leaves a recoverable record, not a lying PID file.
- On startup any daemon reads the upgrade-transaction record first: a record
  stuck in `prepared`/`listeners_transferred`/`adoption_validated` with a dead
  successor is **rolled back** to the predecessor's ownership; a `committed`
  record with a dead successor triggers normal rediscovery/restart of the
  committed generation. Owning the listeners and publishing `active` are gated on
  the **same** durable record, which closes the two-process window.
- **Local-file CAS primitive (normative).** In the multi-replica server the CAS is
  a conditional DB `UPDATE … WHERE owner_pid = $expected_pid AND owner_generation =
$expected_gen` (already clear). In the **local-file** mode an atomic
  write+rename is **not** a CAS — two concurrent activate hooks can each read the
  same record, each rename their new record over it, and both believe they won. So
  local mode implements the compare-and-swap explicitly:
  1. Acquire an exclusive `flock(LOCK_EX)` on a sidecar lock file (created
     `O_CREAT`) next to the record — or, for the initial create, win the record via
     `open(O_CREAT|O_EXCL)`. This serializes concurrent activators; there is no
     lock-free rename race.
  2. **Under the lock**, read the current record and verify `(owner_pid,
owner_generation)` equals the expected tuple. A mismatch means another process
     already advanced ownership → **abort** (the loser re-reads and rolls back /
     retries), never overwrite.
  3. Write the new record to a temp file in the same directory, `fsync` the temp
     file, `rename` it over the record (atomic replace), then `fsync` the parent
     directory so the rename is durable before any observer can act on it.
  4. Release the `flock`.

  The fsync-before-rename-before-dir-fsync ordering guarantees a crash mid-write
  never leaves a torn or half-durable record, and the `flock`/`O_EXCL` gate
  guarantees the compare-and-swap is atomic against a peer activator — matching the
  DB row-CAS semantics the multi-replica mode gets for free.

### Phase 0: Installer Stages the New Binary

The installer places the new version into the activation store described in
[Packaging.md](Packaging.md#upgrade-compatible-runtime-layout) and updates a
stable launcher or `current` pointer only after the new files are complete. It
does not delete the old activation payload while any daemon or runner process
from that version is still alive.

Package-manager-owned files are only a source payload unless the package
manager already provides immutable side-by-side execution paths. Session
runners should execute from the activation store or an immutable
installed-version directory, not from files that an installer may overwrite or
remove during upgrade.

The per-component policy is maintained in
[Packaging.md](Packaging.md#packaged-component-upgrade-stance). Any component
that can be loaded or executed by a long-running session must either be part of
the versioned activation payload or explicitly excluded from the uninterrupted
upgrade guarantee.

### Phase 1: New Daemon Initialization

The new daemon starts as:

```text
ah server start --upgrade-from <old-pid> --expected-generation <old-generation>
```

Before contacting the old daemon, it must:

- Load configuration.
- Open the database in a migration-safe mode.
- Validate wire protocol compatibility.
- Construct REST/ACP/control handlers.
- Bind only private upgrade bootstrap endpoints, not public endpoints, unless
  the platform requires early bind for socket activation.

Database migrations during hot upgrade must be backward compatible with the
old daemon until commit. Destructive or non-backward-compatible migrations are
blocked while an old daemon is still active.

### Phase 2: Handoff Negotiation

The new daemon connects to `upgrade_sock` and sends:

```json
{
  "type": "hello",
  "new_pid": 5678,
  "new_version": "1.5.0",
  "expected_old_generation": 12,
  "max_handoff_protocol": 1,
  "capabilities": {
    "fd_passing": true,
    "runner_adoption": true,
    "client_drain_signal": true
  }
}
```

The old daemon validates:

- Same user identity. Unix uses peer credentials on the UDS; Windows uses a
  user-scoped named pipe ACL plus a nonce from the PID file.
- Expected generation matches.
- New process executable path is under an allowed install root.
- Handoff protocol version is compatible.
- The old daemon is not already handing off to another process.
- No live session is `daemon_owned_unsafe` (see Upgrade Adoptability
  Classification). If one is, the old daemon rejects the hot handoff unless the
  request carries an explicit disruptive-restart override.

The old daemon replies with:

```json
{
  "type": "handoff_plan",
  "old_generation": 12,
  "new_generation": 13,
  "listeners": ["control", "task_manager", "acp", "rest"],
  "sessions": [
    {
      "session_id": "01JZ...",
      "runner_control_endpoint": "/run/user/1000/ah/runners/01JZ.sock",
      "last_ack_frame_seq": 1839
    }
  ],
  "drain_timeout_ms": 30000
}
```

### Phase 3: Listener Handoff

Platform behavior:

- Linux internal handoff: old daemon pauses accept, sends listener
  file descriptors over the upgrade UDS, and keeps its accepted connections
  alive for drain. New daemon wraps each received descriptor as the matching
  listener type and starts accepting only after all expected listeners arrive.
- Linux managed install: prefer systemd user socket activation when installed.
  In that mode the service manager owns `control_sock`, `task_manager_sock`,
  `acp_sock`, and optionally REST. Daemon generations receive inherited
  descriptors, so internal fd passing is unnecessary.
- macOS: the daemon passes its listeners across its own `execve` (the
  in-place hand-over, operator decision 2026-11-20, above): no second process
  and no transfer between processes. The daemon must not double-fork when
  launched by launchd.
- Windows: do not require listener handle transfer for named pipes. The new
  daemon creates a new generation of named pipe instances on the same logical
  endpoint after the old daemon enters drain, and clients use bounded retry.
  If TCP listener handoff becomes necessary, use `WSADuplicateSocket` for the
  REST socket only, guarded by a capability bit. The default Windows path is
  reconnect and retry, not handle duplication.

Listener handoff is all-or-nothing. If any required listener fails to transfer
or bind, the new daemon aborts and the old daemon resumes accepting.

### Phase 4: Session Adoption

After listeners are ready, the new daemon adopts runners:

1. Load active sessions from SQLite and runner manifests.
2. Connect to each runner control socket.
3. Send `AdoptByDaemon { generation, last_ack_frame_seq }`.
4. Runner starts or continues streaming to the new `task_manager_sock`.
5. New daemon persists each runner's ack cursor.
6. New daemon rebuilds session socket resolver entries from runner manifests.

The old daemon remains in drain until the new daemon has either adopted every
active runner or marked a runner as unreachable. Unreachable runners are not
killed during daemon upgrade. They remain visible as `reconnecting` until they
return or their normal session timeout policy applies.

### Phase 4b: Instance-lease re-adoption (remote / cloud executors)

Local session runners survive as their own processes (above). Sessions
backed by **provisioned remote substrate** — ephemeral cloud VMs,
devcontainers, pods, Nomad allocs — are instead carried by the **durable
instance-lease** layer
([Durable-Execution-State-and-HA.md](Durable-Execution-State-and-HA.md)).
A hot upgrade is the cooperative case of crash recovery: the new daemon
runs the same reconcile pass and adopts these leases rather than rebuilding
from memory.

The critical rule is **salvage vs. reap**: a `running` lease must **not**
be reaped merely because the daemon bounced and dropped the in-memory
control connection. "Salvageable" is defined by the executor **re-
heartbeating / reconnecting within a grace window** (`salvage_window`),
not by the presence of an in-memory handle. During a coordinated upgrade
the new daemon publishes its version in `server_nodes` and **extends the
salvage window** for the drain interval so in-flight agent sessions ride
through the restart untouched; the enrolled executor reconnects (fleet
QUIC) to the new generation, the lease is re-adopted, and its fence is
bumped to the new owner. Only executors that never return within the
window are presumed dead and reaped. This is exactly the unplanned-crash
path with a longer, operator-chosen window.

This is implemented as
[Durable-Execution-State-and-HA.milestones.org](../milestones/Durable-Execution-State-and-HA.milestones.org)
M6: the daemon's `--upgrade-from` path (which drains the predecessor) calls
`publish_upgrade_salvage_extension` as soon as the predecessor has drained and
before its own reconciler starts (not before the drain: that would open, and so
migrate, the database before commit; see _Current implementation_ above) — it registers the successor version
in `server_nodes` and writes a **durable** salvage-window extension for the
drain interval (a fixed 120 s; it does not follow `AH_DAEMON_DISCOVERY_TIMEOUT`,
which would keep really dead leases unreaped for as long), so the
freshly-started successor's reconciler startup pass honours the longer window
before it admits new launches. The base
`salvage_window` is the `AH_SALVAGE_WINDOW_SECS` knob (default = the canonical
`reattach_window`, clamped `>= reattach_window`). See
[Durable-Execution-State-and-HA.md](Durable-Execution-State-and-HA.md) §6.

### Phase 5: Client Drain

The old daemon handles existing accepted streams by protocol:

| Protocol                | Old daemon behavior                                                                                                         |
| ----------------------- | --------------------------------------------------------------------------------------------------------------------------- |
| Control RPC             | Finish requests already executing. Reject new requests with `DaemonDraining { generation, retry_after_ms }`.                |
| Recorder/task manager   | Send `DrainForDaemonUpgrade` if the runner supports it, otherwise close after flushing. Runner reconnects with `frame_seq`. |
| REST one-shot           | Finish in-flight handlers when cheap; otherwise return `503` with retry metadata.                                           |
| SSE                     | Emit a drain event containing the new generation and last event cursor, then close.                                         |
| WebSocket ACP           | Send a protocol-level drain notification when possible, then close. Client reconnects and reattaches by session id.         |
| Follower session socket | Owned by runner, not daemon, so it is not interrupted.                                                                      |

New clients discover the active generation through the PID file and connect to
the new daemon.

### Phase 6: Commit

Commit is ordered so the PID file never advertises a generation the predecessor
has not durably yielded:

1. The new daemon sends `CommitGeneration` to the old daemon and **waits for a
   durable ack**.
2. The old daemon durably records its yield — fsyncs final drain markers,
   advances the upgrade-transaction record (CAS from the old owner tuple toward
   `committed`), stops accepting — and only then replies `CommitAck`.
3. The new daemon completes the record to `committed` (CAS to its own `owner_*`)
   and **only then** atomically writes the PID file `state=active` at the new
   generation.

If the old daemon dies before `CommitAck`, the successor does **not** publish
`active`; recovery reads the durable record and either re-drives commit (the old
owner is already gone, so the CAS advances) or rolls back. Publishing `active`
and owning the listeners are thus gated on the same durable record.

The old daemon:

- Writes no further durable session state except final drain markers.
- Stops accepting.
- Closes or drains accepted client connections.
- Removes only generation-specific upgrade sockets. It must not unlink
  listener paths now owned by the new daemon.
- Never removes a socket's directory. It unlinks only a socket path that is
  still the inode it bound itself, and leaves `$AH_HOME/run/task-manager/`
  (and every other socket directory) in place for the new daemon, whose own
  socket stays ([Auto-Daemonization.md](Auto-Daemonization.md) AD-AREQ10).
- Exits before the drain deadline.

### Phase 7: Rollback

Rollback is allowed until `CommitGeneration`.

Rollback cases:

- New daemon initialization fails: old daemon never entered drain.
- Listener handoff fails: old daemon resumes accept and leaves PID file
  `active` at the old generation.
- Session adoption fails for some runners: new daemon may still commit if
  listener handoff succeeded and unreachable runners are marked
  `reconnecting`.
- New daemon exits before commit: the upgrade-transaction record is still
  `prepared`/`listeners_transferred`/`adoption_validated` with `owner_*` at the
  old generation, so the old daemon rolls the record back and marks itself
  `active` again.
- New daemon exits after commit: the record is `committed` with `owner_*` at the
  new (now-dead) generation, so the predecessor does **not** falsely resume as
  `active`; normal daemon discovery restarts the committed generation and runners
  reconnect through their retry loop.

The installer must report rollback status but should not kill active runners
unless explicitly uninstalling Agent Harbor.

## Client Reconnect Contracts

### Control RPC

Control requests that mutate state need stable idempotency keys. The existing
connection-local `request_id` is not enough for retry after reconnect because
it is scoped to one stream.

Every mutating client→daemon request carries a **mandatory** `control_command_id`
(stable across reconnect/retry) plus a `payload_hash` — not an optional field on
a hand-picked subset. `control_command_id` is the daemon-hop form of the one
canonical mutation identity defined in
[Durable-Execution-State-and-HA.md §4](Durable-Execution-State-and-HA.md#4-ha-team-sharded-ownership--executor-gateways):
a mutating REST request supplies it as the `Idempotency-Key` header (below), and
the daemon derives the downstream HA `command_id`/`operation_id` and executor
`rpc_id` from it, so a retry across an upgrade drain maps to the same downstream
identity rather than a fresh command. This covers at least:

- `SaveDraft`
- `PrepareSession`
- `RegisterExternalSession`
- `LaunchCommands`
- `PrepareWorkspace`
- `CleanupWorkspace`
- `StopTask`
- `SendPrompt`
- `InjectInput`
- `Signal`
- `PtyResize`
- `LaunchSupervisedSession`

`LaunchSupervisedSession` is the supervised launch
([Agent-Session-Supervision.md §3.2](Agent-Session-Supervision.md#32-the-daemon-launches-supervised-sessions),
operator decision 2026-11-26): a front-end asks the daemon to launch a
session, and the daemon commits the obligation, starts and owns the runner,
and answers once the agent has a verified process identity, with the session
id and an attachable handle. It is appended to the request union, so an older
daemon cannot decode it and closes the connection; the CLI then replaces that
daemon through auto-daemonization, or refuses the launch, never launching
unsupervised. While the daemon runs, its answers are kept per
`control_command_id` (the latest 4096 ids); across a restart the launch's
task carries `supervised-launch:<control_command_id>` as its idempotency key,
so a retry finds the launch the first attempt made. _Amendment (Agent Session
Supervision M4 P3b, 2026-11-26): the retention of the first form is bounded
by the daemon's life, and the second stands in for it across a restart._

The daemon stores completed `control_command_id` results with a dedupe
retention **≥ the maximum drain + reconnect + retry window** (not a short TTL)
and returns the same result if a client retries after a drain close. A duplicate
`control_command_id` presented with a mismatched `payload_hash` is rejected
rather than re-executed.

### REST and SSE

REST clients must treat daemon upgrade as a retryable local service event.
Mutating REST routes (`POST`/`DELETE` — e.g. session stop/cancel, prompt
injection, workspace prepare/cleanup) carry the same `control_command_id` (as an
`Idempotency-Key` header) plus `payload_hash`, and the daemon dedupes them
through the same store, so a client retry across an upgrade drain does not
double-apply the mutation. SSE clients must reconnect with a `since` cursor or
`Last-Event-Id` equivalent. Session event streams replay from `events.ahr` plus
runner backlog.

A reconnect is not immediate on every failure. Decided (operator, 2026-11-18, adopting the recommendation), from the operator's decision of
2026-11-18 that "ah in general should note have high CPU usage": the first
reconnect after a drain close or a generation change is immediate. After
that, every failed attempt (refused, closed before the first event, timed out,
answered `5xx` or undecodable) backs off by the policy of
[REST-Service/API.md HCC-AREQ4](REST-Service/API.md#hcc-areq4-against-a-peer-it-cannot-fully-serve-a-side-degrades-or-refuses-clearly-and-never-spins),
whether the server is this machine's daemon or an upstream hub. A successor of
another build is a server of another build like any other: the follower reads
its version again before using a capability the predecessor had
(HCC-AREQ2). _Observed 2026-11-18:_ recorder wrappers on m4 reconnected to the
hub's event stream with no pause after the hub moved to pin 22, on 6 to 7
cores.

### ACP

ACP clients reconnect to `acp_sock` and reattach to known sessions. The daemon
must not rely on a per-WebSocket in-memory ACP session object as the only
record of active work. Session identity, permissions, and terminal handles must
be reconstructible from durable state plus runner manifests.

### GUI and WebUI

The GUI reads the PID file generation. When it receives a drain event or loses
the REST connection, it re-reads the PID file and reconnects. The WebUI may show
sessions as `reconnecting` during the adoption window but must not mark them
failed solely because the daemon changed generation.

## Platform and Installer Requirements

### All Platforms

- Install or activate each version into a side-by-side runtime payload.
- Treat package-manager-owned files as package source unless the package
  manager already provides immutable installed-version directories.
- Expose `ah` through a stable launcher, symlink, shim, or package-manager
  wrapper that resolves the current version at process start.
- Keep old activation payloads until no daemon or session runner process is
  executing files from them.
- Record active process references in runner manifests and a small install
  manifest so cleanup can be retried later.
- Package activation hooks run `ah server activate-installed-version` after
  the new installed-version directory is complete.
- If the old daemon does not support hot upgrade, the installer must leave old
  runners alone and perform a regular daemon restart only when no direct
  daemon-owned sessions would be killed.
- Package pre-remove hooks must distinguish upgrade from final uninstall and
  must not stop services or runners during upgrade.
- Final uninstall leaves active activation payloads and user state behind
  when live runners still reference them, unless the user explicitly requests a
  forced destructive uninstall.
- The component inventory in
  [Packaging.md](Packaging.md#packaged-component-upgrade-stance) is normative
  for upgrade behavior. New package payloads must add their stance and tests
  before release packaging can claim hot-upgrade safety.

### Nix

Nix installs immutable side-by-side store paths. The profile switch
updates the `ah` path for new invocations while old processes continue running
from the old store path. The hot-upgrade hook is a best-effort
post-switch command.

Running processes are not sufficient Nix GC roots. Nix's collector roots are
store paths reachable from symlinks under the Nix GC roots tree, or indirect
roots registered with `nix-store --add-root --indirect` (see
<https://nix.dev/manual/nix/stable/package-management/garbage-collector-roots>).
A runner started from a Nix store path is given an indirect temporary GC root
by the Nix package wrapper, records that root in its manifest, and removes the
root on clean exit. If the root cannot be recorded, the runner still continues
but marks its manifest as
`runtime_root_pin.status = "gc_unpinned"` with a diagnostic reason so automated
cleanup and support tools can explain why manual `nix-collect-garbage` may break
late helper execution for that runner.

The activation store treats Nix as an external immutable installed-version
source rather than as a copied `versions/<id>` payload. The generic activation
command writes `current.json` with
`source = { immutable_package_root = { channel = "nix" } }`, the absolute Nix
store path, and activation metadata. New process starts can therefore resolve
the current installed version without pretending that the store path is an
activation-store version id.

The `ah` binary does not have a Nix-specific activation subcommand. The
package-manager-neutral daemon entry point is:

<!-- cspell:ignore gcroots -->

```text
ah server activate-installed-version \
  --installed-version-dir /nix/store/...-agent-harbor \
  --storage-mode external-immutable \
  --runtime-channel nix \
  --activation-store ~/.local/state/agent-harbor/activation-store \
  --runtime-pin ~/.local/state/agent-harbor/nix-gcroots/daemon-...
```

The Nix Home Manager module and Nix package wrapper are responsible for the
Nix-specific orchestration around that generic command:

- The activation script creates the daemon's indirect Nix GC root with
  `nix-store --add-root --indirect` while realizing the package before calling
  `ah server activate-installed-version`.
- The package wrapper exports `AH_RUNTIME_ROOT`, `AH_RUNTIME_ROOT_CHANNEL=nix`,
  `AH_LIB_DIR`, `AH_BIN`, `AH_NIX_STORE_BIN`, and `AH_NIX_GC_ROOTS_DIR`.
  `AH_LIB_DIR` follows the selected runtime root so prompt, skill, and workflow
  assets switch atomically with the executable; an operator-supplied value
  remains authoritative. `AH_BIN` keeps
  self re-execs going through the package entry point rather than through an
  unwrapped binary path.
- The package wrapper creates per-runner indirect GC roots for
  `ah agent record` invocations and passes them to the generic binary contract
  as `AH_RUNTIME_GC_ROOT`.

The generic command is safe for activation hooks:

- It first validates that the installed-version directory is usable, including a
  daemon binary that can answer `--version`, before attempting handoff or
  recording it as the current installed version.
- If no daemon PID file exists, or if the PID file is stale, it exits
  successfully after updating the current pointer, unless a daemon holds the
  instance lock: that daemon is running and has not published its PID file
  yet (it is starting, or an `ah` of another build started it on demand). The
  command then waits for its PID file (up to 300 s,
  `AH_DAEMON_ACTIVATION_START_WAIT_SECS`) and hands it over as below; when the
  lock is released without one, nothing runs and only the pointer is
  published; when the wait runs out, the activation fails and publishes
  nothing, since no daemon was handed over (issue
  `2026-12-08-an-activation-that-hands-nothing-over-returns-0-while-a-daemon-without-a-pid-file-runs`).
- If a live old daemon is present, it starts
  `${installedVersionDir}/bin/ah server start --upgrade-from <pid-file>` and
  passes the old advertised sockets from the PID file. The command publishes
  `current.json` once the successor has committed the hand-over (asked the old
  daemon to drain), and again after it has taken over the PID file; a hand-over
  that ends before commit leaves the previous current pointer intact.
- The successor daemon receives package-manager-neutral `AH_ACTIVATION_STORE`,
  `AH_RUNTIME_ROOT`, `AH_RUNTIME_ROOT_CHANNEL`, and optional
  `AH_RUNTIME_GC_ROOT` environment.

The Home Manager module installs the package, runs the activation command
during `home-manager switch`, and declares a systemd user service with
`X-RestartIfChanged = false` so Home Manager does not stop the old daemon merely
because the package store path changed. The NixOS system module path uses
`system.userActivationScripts` for the same per-user activation contract and
sets `restartIfChanged = false` on the systemd user service.

A system-level activation (NixOS `switch-to-configuration`, `darwin-rebuild
switch`) runs as root. A root process can neither hand over a user's daemon,
which, with its activation store and session, belongs to that user, nor start a
daemon in the user's GUI session (macOS charges a daemon's Local Network access
to the session that started it). So the per-user handoff of a system-managed
host is always run **as the user, from the user's own session**, and the system
only arranges for it to run:

- **NixOS.** `nixosModules.ah-user-daemon` puts the activation command in
  `system.userActivationScripts`. On every switch, `switch-to-configuration`
  runs, for each user logind lists (logged in or lingering), a process as that
  user that restarts `nixos-activation.service` in the user's manager, which
  runs those scripts; a user with no manager is handed over at the next login.
  The activation keeps a live daemon only when its `AH_RUNTIME_ROOT` and
  `AH_ACTIVATION_STORE` name the installed version and store being activated
  (`daemon_runs_installed_version`), so a system must export the same
  `AH_*` activation variables to login shells as the Home Manager module's
  `home.sessionVariables` do, or every switch replaces a healthy daemon.
  The same switch also starts the per-user startup service when it is wanted
  and inactive (a daemon running outside the unit leaves it inactive). That
  start never competes with the hand-over: a startup service that finds a
  hand-over in progress exits at once (Auto-Daemonization.md § _Toggling
  afterwards_). Recovery is the activation script's, and comes after the
  hand-over has ended. When `ah server activate-installed-version` fails and
  no daemon serves, the script starts the startup service once
  (`systemctl --user start agent-harbor-daemon.service`), which starts a
  daemon if run at startup is on, and waits for a daemon to publish its PID
  file. If none does, the script fails and says that the hand-over and its
  recovery both failed and no daemon serves, so `nixos-activation.service`
  fails and the switch reports it. A failed hand-over that the startup
  service recovered is logged as a warning, and the script succeeds. With run
  at startup off, the script says that no daemon serves until the next `ah`
  command, and succeeds: that is the configured behaviour.
  _Amended 2026-12-08 (agent-upgrades' G7 item (A)): the switch started the
  unit while the hand-over ran, and nothing reported a hand-over that left no
  daemon._
- **nix-darwin.** `darwinModules.ah-user-daemon`
  (`services.agent-harbor.user-daemon`) does as root only what needs root: the
  activation-store and log directories and the daemon's indirect Nix GC root,
  owned by the primary user. The handoff is a run-once LaunchAgent,
  `com.agent-harbor.activate-installed-version`, with `RunAtLoad`, the package
  root in its arguments, `AbandonProcessGroup` (launchd kills what a finished job
  leaves in its process group) and a
  `NumberOfFiles` soft limit of 4096 (the macOS default of 256 let a handed-over
  daemon die with "Too many open files"). nix-darwin installs it in the primary
  user's `~/Library/LaunchAgents` and, only when the plist changed, loads it with
  `launchctl asuser <uid> sudo --user=<user> -- launchctl load -w`, in the
  user's GUI session. A new pin changes the plist, so the handoff runs on that
  switch, as the user; a switch that changes nothing in the plist reloads
  nothing. The agent also runs at every login (`RunAtLoad`), which is how a user
  who was logged out at the switch is handed over; the activation command keeps a
  daemon that already runs the version and store it is given, so those runs do
  not replace a healthy daemon. If the user has no GUI session at the switch,
  nix-darwin's `launchctl asuser` load can fail and abort that switch (the plist
  is already installed, so the next switch succeeds); this is to be confirmed on
  a Mac. Only the primary user is served, because nix-darwin manages no other
  user's agents.
  Since the in-place hand-over (operator decision 2026-11-20), a macOS
  activation hands a running daemon over only to an in-place update of the
  signed app bundle; an activation of a Nix store path that would have to hand a
  running daemon over is refused, the daemon keeps running, and the error names
  the operator action (no live daemon, or one already on that build, only
  publishes the pointer).
  `darwinModules.agent-harbor` delegates to it and no longer runs the activation
  command from the root activation. `scripts/check-darwin-user-activation.sh`
  holds this against the real nix-darwin.

The daemon's own nix-darwin LaunchAgent starts the stable system-profile `ah`
launcher with runtime metadata. Its plist avoids concrete Nix store paths so
Darwin activation does not unload the live daemon merely because the package
store path changed; the package wrapper supplies the concrete runtime root and
daemon GC root when the daemon is launched. The module does not configure
launchd `Sockets` entries: the daemon owns its listeners and, on macOS, keeps
them across its in-place exec (operator decision 2026-11-20), so launchd socket
activation is not the macOS hand-over model.

### Linux Native Packages

Recommended layout:

```text
/usr/lib/agent-harbor/pkg/<version>/          # package-owned source
/var/lib/agent-harbor/versions/<version>/     # activation payload
  bin/ah
  bin/llm-api-proxy
  share/agent-harbor/ah-lib
/var/lib/agent-harbor/current -> versions/<version>
/var/lib/agent-harbor/users/<uid>/           # one user's live references and pins
/usr/bin/ah                                  # stable launcher
```

<!-- The users/<uid>/ line (S5), approved by Zahary Karadjov, 2026-11-25
(bpp-answers-2026-11-25.md Part 12, AS3); not implemented until BPP-M2q. The
rules are Packaging.md § Store access by other users. -->

For systemd-managed per-user daemon installs, package a user `.socket` and
`.service` pair. Use socket activation for `control_sock`, `task_manager_sock`,
and `acp_sock` where available. The `.service` `ExecStart` calls the
stable current launcher, but old processes may keep running from old version
paths until drained.

DEB/RPM/APK/Arch package hooks must activate the new package source into
`/var/lib/agent-harbor/versions/<version>` before requesting daemon handoff.
They must not stop `ah-fs-snapshots-daemon`, the user daemon, or session
runners during an upgrade. Stopping services belongs only to final removal or
an explicit service-upgrade command.

### Privileged Snapshot Daemon Replacement

<!-- Design chosen by Zahary Karadjov on 2026-11-12 ("idle exit"), over an
upgrade-time restart unit and over both combined. -->

`ah-fs-snapshots-daemon` is not part of the per-user handoff above
([Packaging.md](Packaging.md#packaged-component-upgrade-stance)). Package
upgrades never stop it, because it holds live work in memory: AgentHarborFS
FUSE mount hosts and interpose supervisors, the sandbox and elevated child
processes it spawned, and single-use elevation decision tokens. ZFS leases are
not in that list; they live in ZFS user properties and survive any restart.

The daemon is replaced by **idle exit**. When it runs under socket activation,
it exits on its own once it has been idle for a configured period. The service
manager keeps listening on the socket, and the next client connection starts
whatever `ExecStart` the unit names at that moment. An upgrade therefore swaps
the binary at the first idle period after the package switch, on every host,
without a separate restart step and without interrupting live work. Where the
init system has no socket activation (OpenRC, on Alpine), the daemon is
replaced by **idle re-exec** instead
([below](#under-openrc-idle-re-exec)).

Rules:

- **Opt-in by flag, socket activation only.** `--idle-exit-after <duration>`
  enables it. The daemon ignores the flag (and logs that it did) when it bound
  its socket itself: exiting would leave clients with nothing to connect to.
  Packaged systemd units (Nix and native Linux) pass it, with a default of 10
  minutes. The macOS LaunchDaemon gets it once launchd socket check-in exists
  (M6).
- **Idle predicate.** The daemon is idle only while all of these hold:
  - no client connection is open;
  - no sandbox or elevated child process it spawned is still registered;
  - no AgentHarborFS FUSE mount host or interpose supervisor is live;
  - no decision token is registered and unconsumed;
  - the daemon is not already shutting down.

  Any change that breaks the predicate restarts the idle clock.

- **No lost connections.** To exit, the daemon stops polling the inherited
  listener without accepting from it. It re-checks the predicate after it has
  stopped accepting, and the only path to a new in-process client is the
  accept loop it just stopped, so the predicate cannot change. It then sends
  `STOPPING=1` and exits with status 0. Connections that arrive meanwhile wait
  in the kernel backlog of the socket the service manager owns. When the
  daemon has exited, the service manager starts a new instance, which accepts
  them.
- **Exit status.** Idle exit is a clean exit. Units keep `Restart=on-failure`,
  so the service manager does not restart the daemon merely because it went
  idle; socket activation does.
- **Units still opt out of restart-on-change.** The NixOS module keeps
  `restartIfChanged = false`, and native package hooks keep not stopping the
  service. Both reload unit metadata, so the next activation uses the new
  `ExecStart`.
- **Payload retention.** A running daemon keeps its store path alive: Nix
  treats the executable and open files of a running process as runtime roots.
  On native packages the old activation payload is retained while a process
  executes from it, as for every other payload in this section.
- **Observability.** The daemon logs `operation="idle_exit"` with its version,
  the idle period and the time it ran. A successor logs its version at start,
  so an operator can see when each host converged.

Tests:

- unit-test the idle predicate, one case for each condition that keeps the
  daemon alive;
- integration-test a daemon started with an inherited listener: it exits with
  status 0 after the idle period; it does not exit while a client connection,
  a registered child, a live mount host or an unconsumed token exists; and a
  connection queued while it exits is served by the next instance;
- integration-test that a self-bound daemon ignores the flag;
- NixOS VM test: switch the package while a client holds a connection, check
  that the old binary keeps serving it, then check that after the idle period
  the next request is served by the new binary.

#### Under OpenRC: idle re-exec

<!-- Decided by Zahary Karadjov on 2026-11-21 (IS-M6 O1 (c)): a full hot
upgrade under OpenRC, as close to idle exit as OpenRC allows, over a restart
on upgrade. Text approved by Zahary Karadjov on 2026-11-23
(bpp-answers-2026-11-23.md Part 2: S1-S3; Q1, SIGHUP is the trigger; Q2, a
signal, not a timer; Q4, macOS and the development daemon out of scope). The
bound on the wait for the idle predicate (Q3) was changed by the operator to
a deadline; its value (D1: 24 hours, as `--replacement-deadline`), its
behaviour (D2) and the "Deadline" rule below were Approved by Zahary
Karadjov, 2026-11-25 (bpp-answers-2026-11-25.md, IS-M6 Q3: "D1: approve,
24 h, as --replacement-deadline. D2: approve. Text: approve, as written."),
from bpp-is-m6-q3-deadline-question.md. Amended with the implementation
(2026-11-25): how `upgrade` tells "replaced" from "deferred" (the PID file's
inode; the last two sentences of the "Upgrade request" rule) and that a
starting image removes an earlier image's state file. These implementation
amendments (QA1-QA4) were Approved by Zahary Karadjov, 2026-11-25
(bpp-answers-2026-11-25.md Part 13). -->

OpenRC has no socket activation. `supervise-daemon` starts the daemon, the
daemon binds the socket itself, and once it exits nothing accepts
connections, and `supervise-daemon` restarts it after any exit, clean or not.
So under OpenRC the daemon does not exit: at the first moment it has no live
work after an upgrade request, it replaces its own image. It `execve`s the
service's stable launcher with the arguments it was started with, keeping its
process ID and its listening socket. `supervise-daemon` sees no exit, so it
neither respawns the daemon nor counts a restart. The socket is never closed,
so no connection is refused.

Rules:

- **Opt-in by flag, own socket only.** `--replace-via <path>` enables it, and
  names the program to execute: the stable launcher, which resolves the
  activated payload when it runs. The daemon disables the feature, and logs
  that it did, when the path is not absolute, not a regular file, owned by
  neither root nor the daemon's own user, or writable by group or others. (A
  file the daemon's own user owns grants nothing that user lacks; under the
  OpenRC service the daemon runs as root, so only root's files pass.
  Amendment AM1, the daemon's own user, approved by Zahary Karadjov on 2026-11-25 (bpp-answers-2026-11-25.md).) It
  ignores the flag, and logs that it
  did, when a service manager owns its socket. There, idle exit applies. The
  OpenRC service passes `--replace-via /usr/bin/ah-fs-snapshots-daemon`; the
  systemd units do not pass the flag.
- **Upgrade request.** SIGHUP requests a replacement.
  `rc-service ah-fs-snapshots-daemon upgrade` sends it through
  `supervise-daemon --signal HUP`. The package's upgrade hook runs that
  command after it has activated the new payload, and only when the service is
  started. Requests coalesce. The launcher resolves the payload at the moment
  of replacement, so the daemon moves to the latest activated version. A
  daemon started without `--replace-via` ignores SIGHUP, as every earlier
  build does. For such a daemon, `upgrade` sends nothing and says that the
  daemon is replaced at `rc-service ah-fs-snapshots-daemon restart`. Every
  image writes its PID file beside its socket under a temporary name and
  renames it into place, so an image that an idle re-exec started gives the
  file a new inode in the same process; `upgrade` reads that change as
  "replaced", and the state file below as "deferred", "overdue" or "failed".
- **Idle predicate.** It is the predicate of idle exit, and the daemon never
  replaces its image while live work exists. There is no idle period, because
  a re-exec refuses no connection and restarts nothing. The daemon checks the
  predicate when the request arrives and then once a second. While live work
  holds the request, it logs `operation="replacement_deferred"` once, naming
  the kinds of live work.
- **Deadline.** A request that live work has held for
  `--replacement-deadline` (24 hours by default) is overdue. The daemon does
  not force the replacement: it keeps serving on the old binary, and keeps
  the request, so it still replaces itself at its first moment without live
  work. It reports the overdue request loudly:
  - it logs `operation="replacement_overdue"` at error level, with its
    version, the activated version, the time waited and the live work by kind
    and count, and repeats it every 24 hours while the request is overdue;
  - it keeps its replacement state (pending, overdue or failed, with the same
    fields) in `/run/agentharborfsd/replacement-status.json`, mode 0640,
    owned by root and the `agent-harbor` group, and removes it once
    replaced; `ah health` shows a pending replacement as information and an
    overdue or failed one as a failing check;
  - `rc-service ah-fs-snapshots-daemon upgrade` waits up to 5 seconds and
    says whether the daemon was replaced or is deferred, and by what. It
    exits 0 when replaced or deferred, and 1 when a request is overdue or has
    failed, or the daemon cannot be replaced. The package hook prints that
    outcome and never fails the package transaction for it;
  - on Alpine the installer's completion message warns when the daemon still
    runs the old version, names the live work, and names
    `rc-service ah-fs-snapshots-daemon restart` as the step that forces it,
    stopping that work.

  The state file sits in the socket's directory (the path above under the
  OpenRC service), takes that directory's owner and group, and is replaced
  atomically. Its activated version is what the launcher's `--version`
  prints. An image removes any state file an earlier image left when it
  starts, since a starting image is the activated one.

- **No lost connections.** As for idle exit, the daemon stops polling the
  listener and re-checks the predicate. Then it executes the launcher.
  Connections that arrive meanwhile wait in the kernel backlog of the
  listener, which stays open across `execve`, and the next image accepts
  them. Before executing, the daemon does three things:
  - it marks every other descriptor close-on-exec and clears close-on-exec on
    the listener;
  - it ignores SIGHUP, so that a second request during the exec cannot end
    the process;
  - it names the listener to the next image in
    `AH_FS_SNAPSHOTS_DAEMON_LISTEN_FD`, with its own process ID in
    `AH_FS_SNAPSHOTS_DAEMON_LISTEN_PID`.

  The next image adopts the descriptor only when that process ID is its own,
  the descriptor is a listening Unix stream socket, and the socket is bound to
  `--socket-path`. Otherwise it closes the descriptor and binds the socket
  itself. It marks an adopted listener close-on-exec, so no child inherits it.
  It owns the socket path as a daemon that bound it does, and it can be
  replaced again.

- **Validation and failure.** Before executing, the daemon runs the launcher
  with `--version`, bounded to 10 seconds. If that fails, or `execve`
  returns, the daemon restores the listener, logs
  `operation="idle_reexec_failed"` with the reason, clears the request, and
  resumes accepting on the same listener. The old binary keeps serving, and
  the next request retries. A new image that fails after the exec is a failed
  service: `supervise-daemon` restarts it, and that start binds the socket
  afresh.
- **Arguments.** The next image receives the arguments the running daemon was
  started with. Changes to `/etc/conf.d/ah-fs-snapshots-daemon` or to the
  init script's arguments take effect at
  `rc-service ah-fs-snapshots-daemon restart`, as for any OpenRC service. A
  release's daemon must accept the arguments the previous release's init
  script passes.
- **Stop.** `rc-service ah-fs-snapshots-daemon stop` is unchanged, before and
  after a replacement.
- **Payload retention.** As for idle exit. After the replacement, no process
  executes from the old payload.
- **Observability.** The replaced image logs `operation="idle_reexec"` with
  its version, its payload root, how long it waited for the predicate and the
  launcher it executes. It passes its version to the next image in
  `AH_FS_SNAPSHOTS_DAEMON_REPLACED_VERSION`. The next image logs that version
  beside its own at start.
- **Scope.** Idle re-exec serves the OpenRC service only. The macOS
  LaunchDaemon (until launchd socket check-in gives it idle exit) and the
  unsupervised development daemon do not use it; extending it to either is a
  separate spec change.

Tests:

- unit-test the `--replace-via` path checks; the adoption checks (process ID,
  socket kind, listening state, bound path); that only the listener stays
  inheritable; and the idle predicate's hold on a replacement, one case for
  each condition;
- integration-test the real daemon with a test launcher that pauses before it
  executes the daemon. After SIGHUP:
  - the process ID is unchanged;
  - a stream of requests sees no failure, and the requests sent during the
    pause are served by the new image;
  - it does not replace while a client connection, a live mount host or an
    unconsumed token exists, and it does once they end;
  - a launcher that fails `--version` leaves the old image serving, with the
    `failed` state kept, and a later replacement removes the state;
  - with a 2-second `--replacement-deadline`, a held request is `pending`,
    then `overdue` (logged once at error level, the state file at mode 0640
    with its fields), the old image keeps serving, and it replaces once the
    connection closes;
  - the new image holds no inherited descriptor but the listener;
  - a daemon without the flag ignores SIGHUP;
- unit-test that a request held past a short deadline logs
  `replacement_overdue`, writes the overdue state and still replaces once
  idle, and that the report repeats only after its period;
- test `upgrade` against a stand-in daemon for each outcome (replaced,
  deferred, overdue, failed, not replaceable) and its exit status, and that
  the package hook prints the outcome and still succeeds;
- test the Alpine installer's completion warning against a kept state file;
- container-test the Alpine package under OpenRC. Upgrade the `.apk` from N
  to N+1 while one client holds a connection and another sends requests
  continuously. Check:
  - the old binary keeps serving while the connection is held;
  - after it closes, the same process runs the N+1 payload;
  - `supervise-daemon` did not respawn the daemon;
  - no request failed;
  - `rc-service stop` then stops the new image.

### macOS

The per-user daemon runs from the signed app bundle's daemon binary
(`/Applications/Agent Harbor.app/Contents/Resources/cli/ah`, the program the
LaunchAgent names), because the macOS grants follow that identity. An app update
replaces the bundle in place, and activation hands the running daemon over by
exec in place ([In-place hand-over (macOS)](#in-place-hand-over-macos), operator
decision 2026-11-20); a daemon binary materialized elsewhere (a versioned
support directory, the activation store) is refused as an activation target on
macOS. Session runners and other CLI processes may still use a versioned user
support directory, and the privileged daemon payload a separate root-owned
support directory:

```text
~/Library/Application Support/Agent Harbor/versions/<version>/
  bin/ah
  bin/llm-api-proxy
  share/agent-harbor/ah-lib
~/Library/Application Support/Agent Harbor/current -> versions/<version>
/usr/local/bin/ah                            # stable launcher

/Library/Application Support/Agent Harbor/privileged/versions/<version>/
  bin/ah-fs-snapshots-daemon
/Library/Application Support/Agent Harbor/privileged/current -> versions/<version>
```

The LaunchAgent does not use double-fork daemonization or launchd `Sockets`
entries; the daemon keeps its listeners across its in-place exec. A daemon
running as a CLI child is handed over to a launchd-started one (DMI-AREQ1
decision D6).

The DMG/app bundle is the activation source. The install script must not
`rm -rf` the existing `/Applications/Agent Harbor.app` as its normal upgrade
path while active processes may still refer to files in it. It stages the new
app bundle, activates the CLI and privileged payloads, updates the stable
launcher, and defers old bundle cleanup.

### Windows

Windows versioned installs are mandatory because running executables and DLLs
cannot be assumed replaceable in place.

Recommended layout:

```text
<install dir>\resources\                       # installer-owned source

%ProgramData%\Agent Harbor\versions\<version>\ # per-machine activation
  resources\cli\ah.exe
  resources\cli\llm-api-proxy.exe
  resources\cli\agentharborfs-winfsp-host.exe
  resources\cli\ah_sandbox_interpose_shim.dll
%ProgramData%\Agent Harbor\current.json
<install dir>\ah.exe                           # stable launcher
```

For per-user installs, the activation store may live under
`%LOCALAPPDATA%\Agent Harbor\versions\<version>\` instead. The stable launcher
reads `current.json` and starts the selected version. MSI updates install
or update the package source, activate the new version directory, update
`current.json` atomically, then ask the old daemon to hot-upgrade.

Old version cleanup is deferred until no live process has an image path under
that version directory. If cleanup still fails, the uninstaller may schedule
cleanup using the Windows delayed move/delete mechanism, but normal upgrades
do not require reboot.

The hot-upgrade guarantee on Windows starts after runners are launched from the
activation store. Packages that launch `ah agent record` directly from
installer-owned `resources\cli\ah.exe` are not hot-upgrade capable because
the MSI may attempt to replace or remove that file.
Until then, the MSI refuses an install, upgrade or repair, killing nothing,
while any process runs from its installation directory, and the app's updater
defers while sessions are live
([Packaging.md § Windows Updates](Packaging.md#windows-updates)). That updater
stops an idle daemon by listing its sessions and then stopping it; the window
between the two is accepted until the daemon offers an atomic "stop if idle"
(`issues/2026-11-25-the-per-user-daemon-has-no-atomic-stop-if-idle-so-a-session-started-between-the-check-and-the-stop-is-cut-off.org`).

Named pipe reconnect is the default Windows transport strategy. TCP REST socket
sharing through `WSADuplicateSocket` is optional and must be capability-gated;
the protocol must work correctly without it.

## Security

- Handoff endpoints are per-user and mode `0600` on Unix.
- Unix handoff validates peer credentials and refuses cross-UID handoff.
- Windows named pipes use user-scoped ACLs and a high-entropy nonce published
  only in the PID file readable by the owning user.
- The old daemon validates that the new executable comes from a trusted install
  root and, where available, a signed package or code-signing identity.
- A new daemon cannot request arbitrary file descriptors. It can request only
  named listeners that the old daemon already advertises in the PID file.
- Runner adoption validates session id, runner PID, manifest path, and protocol
  compatibility.
- Backward compatibility windows must be bounded. A daemon may adopt older
  runners for active sessions, but new sessions use the new runner version.

## Observability

Daemon upgrades emit operator-visible upgrade events with stable names.
Operators can use these events to distinguish a normal handoff, a retryable
activation failure, and a case that needs manual cleanup of an old generation.

Every upgrade event includes `upgrade_id`, `old_generation`,
`new_generation`, `installed_version_id`, `runtime_channel`, `pid`, and
`result` when the result is known. Events that refer to a listener include
`listener_name` and `transport`. Events that refer to a session include
`session_id`, `runner_pid` when known, `runner_version_id`, and the last
durable sequence number observed by the daemon.

| Event                                     | Meaning                                                                                                                                            | Operator action                                                                                                                                                                    |
| ----------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `daemon.upgrade.requested`                | An activation hook or CLI requested a daemon handoff from the currently published installed version to a successor version.                        | No action by itself. Use the `upgrade_id` to follow later events.                                                                                                                  |
| `daemon.upgrade.negotiated`               | The old and new daemon completed peer validation, protocol-version negotiation, and generation checks.                                             | No action unless a later event rolls back.                                                                                                                                         |
| `daemon.upgrade.listener_handoff_started` | The old daemon started transferring or coordinating ownership of control, REST, ACP, recorder, or runner-adoption listeners.                       | Short client reconnects are expected.                                                                                                                                              |
| `daemon.upgrade.listener_handoff_failed`  | A listener could not be transferred or rebound by the successor. The event identifies the listener and whether the old daemon is still serving it. | Check the listener path or port, filesystem permissions, stale sockets, and service-manager socket state. Retry activation after fixing the listener conflict.                     |
| `daemon.upgrade.session_adopted`          | The successor daemon adopted a live runner and rebuilt the session control/subscription state from durable runner metadata.                        | No action. The session should remain visible.                                                                                                                                      |
| `daemon.upgrade.session_unreachable`      | A runner listed in live-reference metadata could not be contacted before the adoption deadline.                                                    | Inspect the runner PID and manifest. If the runner is still active, keep the old payload and retry adoption; if it is dead, run normal cleanup after stale references are cleared. |
| `daemon.upgrade.client_drain_started`     | The old daemon told clients with non-transferable REST, SSE, WebSocket, or ACP connections to reconnect to the successor generation.               | Client reconnect warnings are expected during the drain window. Investigate only if reconnects continue after commit.                                                              |
| `daemon.upgrade.committed`                | The successor daemon became the serving generation and the activation current pointer now targets the successor installed version.                 | No action. Old payloads stay on disk until live references drain.                                                                                                                  |
| `daemon.upgrade.rolled_back`              | The successor failed before commit, or validation rejected the handoff. The previous generation remains current and should continue serving.       | Review `rollback_reason`, keep the old installed version, and retry activation only after correcting the reported cause.                                                           |
| `daemon.upgrade.old_generation_exited`    | The previous daemon drained adoptable sessions and exited after commit, or exited after a rollback decision left it no longer needed.              | No action unless old-generation live references remain unexpectedly.                                                                                                               |

Common failure outcomes are reported with the event stream and with activation
command stderr:

| Outcome                                 | Events                                                                                                                                                                  | Result for operators                                                                                                                                                            |
| --------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Success                                 | `daemon.upgrade.requested`, `daemon.upgrade.negotiated`, zero or more listener/session/drain events, `daemon.upgrade.committed`, `daemon.upgrade.old_generation_exited` | New sessions use the successor installed version. Old runner payloads remain until cleanup proves they are unused.                                                              |
| Success with unreachable stale runner   | One or more `daemon.upgrade.session_unreachable` events followed by `daemon.upgrade.committed`                                                                          | The daemon upgrade can complete if the unreachable runner is not required for serving, but cleanup must keep that installed version until the stale live reference is resolved. |
| Listener handoff failure before commit  | `daemon.upgrade.listener_handoff_failed`, then `daemon.upgrade.rolled_back`                                                                                             | The old daemon remains current. New clients continue using the old generation. The package hook must not delete the old installed version.                                      |
| Successor validation or startup failure | `daemon.upgrade.requested`, then `daemon.upgrade.rolled_back` with a validation or spawn reason                                                                         | Activation fails without publishing the new current pointer. Operators should inspect package payload integrity, executable bits, code signing, and `ah --version` output.      |
| Client drain timeout after commit       | `daemon.upgrade.client_drain_started`, `daemon.upgrade.committed`, and timeout diagnostics before `daemon.upgrade.old_generation_exited`                                | Long-lived clients should reconnect. If they do not, operators may restart clients after confirming runner processes are healthy.                                               |
| Old generation exit failure             | `daemon.upgrade.committed` without `daemon.upgrade.old_generation_exited` before the timeout                                                                            | The successor is serving, but old daemon cleanup may need manual inspection. Do not remove the old payload until its live reference is gone.                                    |

Expose metrics:

- Current daemon generation.
- Handoff duration.
- Number of active runners at start and after adoption.
- Number of unreachable runners.
- Number of client drain closes by protocol.
- Last successful upgrade timestamp.
- Last rollback reason.

## Implementation Plan

### M1: Protocol Skeleton

- Extend the PID file schema with generation, state, and upgrade socket.
- Add `ah server activate-installed-version` and
  `ah server start --upgrade-from`.
- Add an upgrade socket handler with hello/version negotiation.
- Test same-user validation, generation mismatch rejection, and rollback before
  any listener transfer.

### M2: Runner Manifest and Adoption

- Formalize the session runner manifest.
- Make the recorder/session runner write the manifest before agent start.
- Add runner control socket and `AdoptByDaemon`.
- Rebuild session socket resolver entries from manifests.
- Test daemon restart with an active fake runner and no agent process kill.

### M3: Sequenced Runner Frames

- Generalize `SessionEventSeq` into a sequenced frame envelope covering PTY,
  resize, command chunk, exit, and session-file frames.
- Persist per-session `frame_seq` ack cursors.
- Add replay from runner backlog on reconnect.
- Test lossless reconnect with duplicate and missing frame injection.

### M4: Client Drain and Retry

- Add `DaemonDraining` responses to control RPC.
- Add idempotency keys for mutating control requests.
- Add SSE drain event and reconnect cursor tests.
- Add ACP reconnect and session reattach tests.

### M5: Unix Listener Handoff

- Add SCM_RIGHTS listener passing for UDS listeners.
- Support inherited listener wrapping in `ah_daemon::lifecycle`.
- Test handoff of `control_sock`, `task_manager_sock`, and `acp_sock` with
  pending connects queued before the new daemon starts accepting.

### M6: Service Manager Integration

- Add systemd user `.socket` and `.service` templates for Linux packages.
- Add LaunchAgent socket configuration for macOS.
- Ensure launchd-managed daemons do not double-fork.
- Test socket activation with fake control and task-manager sockets.

### M7: Packaging Upgrade Hooks

- Add the activation-store layout from `Packaging.md` where missing.
- Add stable launchers for `ah` and service-managed helpers.
- Add package post-install hooks that activate the payload and trigger daemon
  hot upgrade.
- Add package pre-remove scripts that distinguish upgrade from final uninstall.
- Add old-version refcount or process-path cleanup.
- Test old-to-new package upgrade while fake sessions continue running.
- Test migration from older packages that still launched runners from
  package-owned paths.

### M8: Windows Reconnect Path

- Add Windows daemon serve support over named pipes.
- Add generation-aware pipe reconnect and retry.
- Add versioned Windows install roots and deferred cleanup.
- Optional: prototype `WSADuplicateSocket` for REST listener handoff, but keep
  reconnect as the required behavior.

## Test Strategy

- Unit-test handoff protocol messages with malformed versions, wrong
  generation, wrong user, missing listener, and rollback.
- Integration-test Unix fd passing with temporary UDS listeners and queued
  clients.
- Integration-test runner adoption with a fake runner that keeps producing
  sequenced frames while the daemon changes generation.
- Integration-test REST/SSE reconnect with a stream open across upgrade.
- Integration-test ACP reconnect and `session/attach` across upgrade.
- Package-test Linux, macOS, and Windows upgrades from version N to N+1 while
  a fake session runner continues running from version N.
- Package-test DEB/RPM upgrade scripts to prove they do not stop services or
  user daemons during upgrade.
- Package-test final removal to prove active activation payloads are retained
  while live runner references exist.
- Package-test macOS install script behavior to prove it does not remove the
  existing app bundle before activation succeeds.
- Package-test Windows MSI behavior to prove runners execute from the
  activation store, not installer-owned `resources\cli`.
- Fault-inject new daemon crash before listener handoff, during listener
  handoff, during session adoption, and after commit.
- Verify old version directories are retained while old runners are alive and
  cleaned after they exit.

## Open Questions

- Should the session runner be a distinct binary, an `ah agent record` mode, or
  a library embedded in existing launch commands?
- Which REST/SSE clients need cursor support beyond session events?
- Should the daemon provide an explicit `session/attach` ACP method, or map
  reattach onto existing ACP session listing and prompt flows?
- How long should old daemon drain remain configurable before it becomes a
  support burden?
- Do we need a dedicated hot-upgrade compatibility policy for old runners, such
  as "daemon supports adopting runners from the previous two minor versions"?
