---
title: Auto-Daemonization — Unified Per-User Daemon for the AH CLI
status: Implemented, Production
last_updated: 2026-11-04
---

## Summary

The `ah` CLI grows a single, unified per-user daemon that hosts the
TaskManager, the REST/SSE surface (today served by `ah webui`), the ACP
gateway (today served by `ah acp server`), session-recording aggregation,
and the data feed for the GUI tray icon. CLI commands always talk to this
daemon. The daemon is **spawned on demand** by the first `ah` invocation
that needs it, and **shuts down after an inactivity timeout** when no
client (CLI, WebUI, GUI tray, ACP client) has been connected for a while.

The lifecycle (on-demand spawn, idle shutdown, socket discovery, stale-
socket recovery) reuses the mechanism already implemented for
`ah acp --daemonize=auto` — see
[`crates/ah-cli/src/acp.rs`](../crates/ah-cli/src/acp.rs).
Locally launched agent processes continue to run **in the foreground of
the user's terminal** and inherit its environment, but they **report**
session events to the local daemon through the existing
`TaskManagerMessage` IPC protocol — exactly the same protocol shape that
remote executors use to report to a remote `ah serve` (see
[Executor Enrollment](Executor-Enrollment.md) and
[Multi-OS Testing](Multi-OS-Testing.md)).

## Motivation

Agent Harbor today exposes several largely-independent execution and
service surfaces:

- **Local mode** ([Local-Mode.md](Local-Mode.md)): the CLI mutates a
  per-user SQLite database directly
  ([State-Persistence.md](State-Persistence.md)) and spawns agents inline
  via `LocalTaskManager`
  ([`crates/ah-core/src/local_task_manager.rs`](../crates/ah-core/src/local_task_manager.rs)).
- **Remote mode** ([Remote-Mode.md](Remote-Mode.md)): the CLI talks to a
  remote `ah serve` over REST via `GenericRestTaskManager`
  ([`crates/ah-core/src/rest_task_manager.rs`](../crates/ah-core/src/rest_task_manager.rs)).
- **`ah webui`** ([Agent-Harbor-GUI.md](Agent-Harbor-GUI.md)): runs in
  the foreground, writes a PID file, allocates a port, hosts the REST API
  and WebUI assets — but has no idle-shutdown story
  ([`crates/ah-cli/src/webui.rs`](../crates/ah-cli/src/webui.rs)).
- **`ah acp server`** ([ACP.md](ACP.md)): auto-detaches via
  `setsid()`, listens on a Unix-domain socket, idles out after 24 h,
  forwards JSON-RPC to a downstream agent or remote server.

Three problems follow:

1. **Surface duplication.** Both `ah webui` and `ah acp server` are
   long-lived per-user services that hold session state. Their PID files,
   discovery logic, and shutdown handling have diverged.
2. **No central place for cross-session bookkeeping.** The newly-added
   tray icon ([Agent-Harbor-GUI.md](Agent-Harbor-GUI.md) §
   _Animated Tray Icon_) needs aggregate active-agent and token-rate
   data. Today this can only come from the REST server, which means the
   GUI must keep `ah webui` alive at all times. CLI-only users who never
   open the GUI have no equivalent aggregator.
3. **State-persistence design drift.** [State-Persistence.md](State-Persistence.md)
   §_Relationship to Prior Drafts_ explicitly disclaims a local daemon
   ("These are no longer part of the design"), but ACP already
   reintroduced one for its own purposes, and the tray-icon work needs
   another. Each addition makes the architecture harder to reason about.

The proposal here removes the duplication: **one daemon, spawned on
demand, with the same lifecycle that `ah acp` already proves out**.

## Goals

- **Single per-user daemon** that hosts the REST API, the ACP gateway,
  the TaskManager, and the recording-event aggregator.
- **On-demand spawn**: any `ah` invocation that needs the daemon spawns
  it transparently if the existing PID file/socket is missing or stale.
  No service supervisor (systemd / launchd) is required.
- **REST-backed session inspection**: observer commands such as `ah session`
  use an explicitly configured remote REST target when one is present. Without
  a remote target, they follow the same local daemon discovery sequence as
  task-starting commands and spawn the per-user daemon when the PID file/socket
  is missing or stale. This keeps session inspection usable after daemon idle
  shutdown while preserving remote-first behavior for enrolled environments.
- **Idle shutdown**: daemon exits after a configurable inactivity window
  (`daemon.idle-timeout-secs`, default 24 h), and never while it holds an
  active fleet enrollment (_Activity and idle shutdown_).
- **Foreground agents**: agent processes (`ah claude`, `ah codex`,
  `ah agent start`, `ah acp client`, …) continue to run in the user's
  terminal, inherit its environment, and attach to the user's
  multiplexer pane. They **report** to the daemon via UDS using the
  existing `TaskManagerMessage` framing
  ([`crates/ah-core/src/task_manager_wire.rs`](../crates/ah-core/src/task_manager_wire.rs)).
- **Streaming AHR upstream**: when a remote server is configured, the
  daemon streams recording events to the server as they are produced,
  rather than batching them at session end.
- **Single source of truth for liveness**: one PID file, one health
  endpoint; the GUI's existing process-discovery logic
  ([Agent-Harbor-GUI.md](Agent-Harbor-GUI.md) §_PID File and Port
  Discovery_) extends naturally.
- **Zero-ceremony fleet membership**: whenever the daemon is running and the
  user holds a platform session, the daemon enrolls this host with that server
  automatically — no unattended `ah login`, no pasted bootstrap token. See
  _Automatic fleet enrollment_ below and
  [Executor-Enrollment.md §2.4](Executor-Enrollment.md#24-automatic-enrollment--the-default-path-for-a-users-own-machine).
- **Modes, not installs**: the service artifacts are laid down once by the
  installer/OS package; what the user chooses afterwards is which modes are
  live. The two that onboarding asks about — "start at startup" and "accept
  remote tasks" — are a setting read by the always-installed startup service
  and a data row respectively, so neither costs a privilege prompt. See
  _Resident modes_ below.

## Non-goals

- **Replacing remote mode.** When `remote-server` is configured, the
  local daemon still runs; it forwards CLI/agent traffic upstream
  through `GenericRestTaskManager`. Remote-mode behavior is preserved.
- **Multi-user / shared daemons.** One daemon per OS user. Permissions
  on the UDS remain `0o600` as in
  [`acp.rs:1161`](../crates/ah-cli/src/acp.rs).
- **Installing services from the CLI or the onboarding wizard.** System-scope
  services are the installer's and the OS package's job, and they are already
  handled there ([Packaging.md](Packaging.md)). On-demand spawn remains the
  floor: a fresh install with every mode off still works the first time any
  `ah` command runs. What this spec adds is the **activation** of modes on
  already-installed software — the run-at-startup setting the per-user
  startup service reads (registering that service where no installer did) and
  a data row, none of which is a system-wide LaunchDaemon, a root systemd
  unit, or a privileged operation. See _Resident modes_ below.
- **Changing the REST contract.** This spec adds endpoints (AHR
  streaming) and clarifies who hosts them; it does not redesign
  [REST-Service/API.md](REST-Service/API.md).

## Requirements

Decisions of the operator, 2026-10-27, on how sessions that run on this
machine reach the servers it is connected to. They change only by the
operator's decision
([Spec-Driven-Development.md § Requirements vs. Design](../ah-lib/guides/Spec-Driven-Development.md#requirements-vs-design)).
The operator's words:

> build something that resembles a federated model where the local instances
> talk to the automatically launched local daemon which maintain a single
> connection to the upstream daemons (which is typically just one, but there
> could be more) and this connection is not required to be live at all times.
> Sporadic disconnects should be handled gracefully.

The design that serves these requirements is
[§ Daemon as local proxy and fleet connection broker](#daemon-as-local-proxy-and-fleet-connection-broker-for-connected-servers)
(items 1 and 5) and [§ AHR streaming upstream](#ahr-streaming-upstream).

### AD-REQ1: Local sessions reach the upstream servers through the local daemon

✗ Not met (issue `2026-10-27-a-session-launched-directly-on-a-fleet-host-never-reaches-the-fleet-hub`).

Every session that runs on this machine — including one launched directly
from a terminal (`ah claude`, …) — reports only to this machine's
automatically launched daemon. The daemon makes the session known to the
upstream server the session is routed to and streams its events there, over
the daemon's one connection per server. Which server that is, is
[Session-Routing.md](Session-Routing.md)'s (☐ planned; today the daemon
registers each session with every connected server). No session process opens a
connection of its own to an upstream server, and none needs the user to have
run an interactive `ah login`.

- _Rationale:_ one connection per server, owned by one long-lived process,
  is the federated model the operator chose; it is what lets another machine
  list, inspect and attach to a session that was started directly on this one.
- _Observed:_ from another machine, `ah session list` and `ah session show`
  against the server list and show a session launched directly on this
  machine, and its events reach the server while it runs.

### AD-REQ2: A session created while an upstream is unreachable is registered once it is back

✗ Not met.

A session that starts, or ends, while the daemon has no live connection to
an upstream server is registered with that server once the connection comes
back, without any action by the user and without the session having to be
running still.

- _Rationale:_ a disconnect is ordinary (sleep, network change, server
  restart); a session must not be missing from the server forever because it
  started at the wrong moment.
- _Observed:_ a session launched while the server is down appears on the
  server, with its events, after the server is back.

### AD-REQ3: Events buffered during a disconnect are delivered in order, without loss or duplication

✗ Not met.

The events a session produced while the upstream connection was down reach
the server after the connection is back, in the order they were produced,
each exactly once in the server's copy of the session. This holds across a
restart of the daemon or of the server in between.

- _Rationale:_ the server's copy of a session is what other machines read;
  a gap or a repeated event there is a wrong record of what the agent did.
- _Observed:_ after the server is stopped and restarted in the middle of a
  session, the server's recording of the session equals the local one.

### AD-REQ4: The upstream need not be live; local work never waits for it

✗ Not met.

No upstream server has to be reachable for anything on this machine to work.
Launching, running, attaching to, inspecting and stopping sessions on this
machine never block on, wait for, or fail because of an upstream connection
that is down, slow or refusing; the daemon reconnects in the background.

- _Rationale:_ a machine with no network is a fully functional Agent Harbor
  install (§ Automatic fleet enrollment, step 3); the upstream is an addition,
  never a dependency.
- _Observed:_ with the server unreachable, a direct launch starts, runs and
  ends with the same latency and outcome as on a machine with no server
  configured.

### AD-REQ5: Several upstream servers are served alike

✗ Not met. ☐ The routing sentence below is a planned change
([Session-Routing.md](Session-Routing.md)).

When this machine is connected to more than one upstream server, AD-REQ1 to
AD-REQ4 hold for each of them independently: one server being down, slow or
refusing delays nothing that goes to another. Within one server, likewise,
a session the server keeps answering `5xx` about (any `5xx` but `502`, `503`
and `504`) is retried after a backoff of its own, doubling up to the
upstream's maximum, and delays nothing else that goes to that server: the
daemon goes on to its other sessions. A server that cannot be reached, does
not answer in time, or answers `502`, `503` or `504` stops the pass and is
tried again after the server's backoff, since every session would fail the
same way. An overloaded server fails some requests that way and not others
(a long upload times out while a registration goes through), so that rule
must starve no session. Each pass first registers every live session that
the server has not accepted on the current connection, and only then
uploads. A pass that stopped at a session starts the next one after it, so
every session is tried in turn (amended 2026-11-26, issue
`2026-11-26-live-sessions-sorted-after-a-timed-out-upload-are-never-registered-with-the-hub`).
Each session goes to the one
server it is routed to ([Session-Routing.md](Session-Routing.md)), and the
daemon shows the sessions of every server (SR-REQ3).

- _Rationale:_ the operator expects one upstream typically, but more are
  allowed ("there could be more").
- _Observed:_ with two servers configured and one of them stopped, a session
  routed to the live one reaches it at once, and one routed to the stopped
  one reaches it after it is back.

### AD-REQ6: The server's record of a session identifies it without its working directory

✓ Met (issue `2026-10-31-the-hubs-record-of-a-direct-session-does-not-identify-it`;
`direct_launch_is_identified_on_the_hub_by_host_agent_and_description`).

Decision of the operator, 2026-10-31. The server's record of a session that
runs on this machine names the machine it runs on (its device name), the
agent with its version and model when this machine knows them, and the label
the operator chose to disclose for it — the launch's `--description` — which
identifies the session in place of the working directory the server never
learns. A field the server does not know is shown as not reported or
withheld, never as a placeholder value. With no `--description`, the session
has no label on the server: none is derived from the working directory.

Decision of the operator, 2026-11-04
([Fleet-Observability.md D6](Fleet-Observability.md#d6-the-daemons-version-in-a-registration)):
the record also names the daemon that registers the session. That is its
version and, when the build embeds one, its commit. It is also its instance:
`primary`, `isolated` (another daemon of the machine), or the `<dirname>-<hash>` suffix of a daemon a dev shell
started for an agent-harbor checkout, never the checkout's path. A server can
then tell a session recorded by an old or isolated daemon from one recorded by
the primary daemon.

Decision of the `agent-upgrades` manager, 2026-11-06, under the operator's
request R32 ([Session-Handles.md](Session-Handles.md)): the record also
carries the session's name, and the launch's `--replace` when it was given.
The server stores the name in its own scope, the host the registration
names, and answers with the name it gave the session (SH-REQ5). The name is
the identifier people quote. The description stays the free-text label.

Decision of the operator, 2026-11-10: the record may also carry the
authentication mode of the credentials the session's launch picked:
`subscription` or `api_key`. Agent Harbor's surface catalog keys every
Claude Code cache surface on that mode. Without it the server cannot
estimate the cache warmth of a direct session ([Inbox-Prioritization.md](Inbox-Prioritization.md)
§ Surface identification). The record carries no plan and no plan state; the
server takes those from its account-limits ledger. A launch that picked no
account reports no mode, and the server does not infer one, so that
session's estimate stays unknown.

- _Rationale:_ with several sessions running, a manager on another machine
  must tell them apart without opening each one's logs, and the working
  directory, prompt and repository stay on this machine (§ Daemon as local
  proxy, item 6).
- _Observed:_ from another machine, `ah session show` and `ah session list`
  against the server name the session's host, its agent's version and model
  and its description, and print no working directory, prompt or placeholder
  for them.

### AD-REQ7: The on-demand spawn runs the hidden `ah daemon serve`, which prints no deprecation banner

✓ Met (`an_on_demand_spawn_runs_daemon_serve_and_writes_no_deprecation_banner`
and `a_person_who_runs_daemon_serve_is_told_it_is_deprecated` in
`crates/ah-cli/tests/daemon_on_demand_spawn.rs`;
`the_daemon_client_route_spawns_daemon_serve_not_a_bare_ah` in
`crates/ah-tui/src/acp_client.rs` for the ACP client's forwarders, which
until 2026-11-18 spawned a bare `ah`: the interactive dashboard).

Decision of the operator, 2026-11-17, settling the two argv this spec and
[CLI/server.md § Planned Changes](CLI/server.md#planned-changes) named for
the spawn: CLI/server.md, the later decision, is followed. Every on-demand
spawner of the per-user daemon — an `ah` command that finds no daemon
(`ah session …`, `ah acp`, `ah tui`, `ah webui`, `ah health`, `ah task
--execution server`), the recorder, the ACP client's session-event and
command-trace forwarders (which take the recorder's discovery), the
background service, the daemon port helper, the footprint measurement — runs
the hidden `ah daemon serve --daemon-child`, never `ah server start
--no-access-point-loop`. The deprecation banner of `ah daemon serve` is
addressed to a person who runs it; a spawn writes none, to its stderr or to
the daemon's log. The spawner marks itself with `--daemon-child`
([CLI/server.md § Planned Changes](CLI/server.md#planned-changes) says how).
A spawned `ah daemon serve` serves as `ah server start --no-access-point-loop`
does with the same environment, including the persistent token-signing key of
an API-key daemon.

Not covered: the per-user startup service and a hot upgrade's successor are
not on-demand spawns. They still start `ah server start --no-access-point-loop`
(§ Toggling afterwards, [Daemon-Hot-Upgrades.md](Daemon-Hot-Upgrades.md)),
until the `ah daemon start` of [CLI/server.md § Planned Changes](CLI/server.md#planned-changes)
replaces it. The startup service's registration takes the on-demand spawn's
executable, log file, sockets and environment, so the daemon it starts has
the same payload identity, but keeps its own command, because
`--at-startup` is a flag of `ah server start` alone. The per-user daemon a
VM or devcontainer session starts also keeps `ah server start
--no-access-point-loop --fleet-listen …`: it needs the fleet listener, which
`ah daemon serve` does not host.

- _Rationale:_ one argv for the spawn, named the same in both specs; a notice
  nobody can act on, written into every spawned daemon's log, only hides the
  lines that matter there.
- _Observed:_ a daemon an `ah` command started lists as
  `ah … daemon serve --daemon-child …`, and its `daemon.log` has no line
  saying `ah daemon serve` is deprecated.

### AD-REQ8: An upstream server of another build is served within the window, refused outside it, and never spun on

☐ Not met. Decided by the operator on 2026-11-18, after pin 21's recorder
wrappers on m4 spun reconnecting to pin 22's hub (6 to 7 cores):

> ah in general should note have high CPU usage. [...] we need to be smart
> about hub/client compatibility anyway because we cannot guarantees that
> agent harbor users in the wild will use the latest agent harbor version

The daemon, and every process of this machine that reaches an upstream server
through it or beside it (session recorders and followers, the in-tree LLM
proxy relay), follows the hub/client compatibility rules of
[REST-Service/API.md § Hub/client version compatibility](REST-Service/API.md#hubclient-version-compatibility):

- It reads each upstream server's version and capabilities when its link to
  that server opens and when the server's `AH-Api-Revision` header changes
  (HCC-REQ2), and uses a feature only on a server that lists it.
- Against a server inside the window it degrades the features that server
  lacks; against one outside the window it marks the link `incompatible`,
  logs one WARN naming both versions, keeps serving local work (AD-REQ4) and
  keeps the session's events for the server as for an unreachable one
  (AD-REQ3) (HCC-REQ4).
- Every reconnect and every repeated upload backs off by HCC-REQ4's policy;
  none retries at once after a refusal, a decode failure, a timeout or a
  `5xx`.

Each upstream server is judged on its own (AD-REQ5): one incompatible
server does not affect the others.

What is decided is the rule: serve a server of another build, and never spin
on one. The window, the `incompatible` state and the back-off bounds are
HCC-REQ1 and HCC-REQ4's, decided by the operator on 2026-11-18 (the
window's length in the operator's own words, the rest adopting the
recommendation).

- _Rationale:_ the operator's decision; a client in the wild meets servers it
  was not built with.
- _Observed:_ against a fake server that refuses with `426`, one that answers
  `5xx`, and one that closes every stream at once, the daemon's link reads
  `incompatible` or `reconnecting` in `ah hubs status`, local sessions keep
  working, and the daemon's CPU stays under HCC-REQ4's bound.

### AD-REQ9: Work every concurrent `ah` process would repeat is done once, by the daemon

☐ Not met. Decided by the operator on 2026-11-25. Pin 25 had made every
`ah` wrapper watch the whole `~/.claude/projects` tree, and on m4, with about
116 wrappers, `fseventsd` ran at 137–196 % CPU and the load went from 17–36 to
100–150. The operator's words:

> We should work on a quick fix and land it through the fast lane. I think we
> can land the latest agents in the process. The correct solution here seems
> to be to move the monitoring to the single instance of the daemon. An audit
> of the codebase can also look for other things that are potentially being
> done redundantly by concurrent instances where the single daemon instance
> can handle them.

What is decided is the principle. When state is the same for every session of
the user on this host, the per-user daemon observes or computes it once and
the sessions subscribe to it or ask for it over the daemon's socket. Each
session does not watch, walk, poll or cache it for itself. This covers file
watches of shared roots, process-table snapshots, polls of the hub and the
proxy, account and credential state, and caches and baselines derived from a
shared workspace. A session's own work stays in the session: its terminal,
its child's liveness and its own transcript. That work runs on events, not on
timers.

Two things are design, recorded in
[§ Work that runs once per host](#work-that-runs-once-per-host):

- **The fallback.** A session that cannot reach the daemon (a sandbox without
  its socket, or no daemon running) does the work itself, as it does today.
- **The order of work.** The daemon is made able to carry the load before
  load moves to it.

- _Rationale:_ the operator's decision. With N sessions, per-session
  observation of shared state costs N times the work. When what is observed
  is other sessions' writes, it costs N × M.
- _Observed:_ the idle-session bench (`bench/idle-sessions/`) at 1, 10 and 50
  sessions. An idle session's own cost does not grow with N, the daemon's
  grows at most linearly, and the hub sees one connection per daemon, not
  one per wrapper.

### AD-REQ10: An `AH_HOME` daemon's task-manager socket is in its own directory in `$AH_HOME/run/`, and older clients keep working during the transition

☐ Not met. Decided by the operator on 2026-11-25, on the issue
`2026-11-24-a-sandboxed-acp-wrapper-cannot-reach-the-daemons-own-socket-it-is-handed` (resolved by this requirement and removed with its implementation):

> Move it to AH_HOME/run. Amend Auto-Daemonization.md, move the socket into
> its own subdirectory and keep older clients working (look in both places
> during a transition). Fixes both direct routes without loosening the
> sandbox.

The manager's rulings of 2026-11-25 settle the directory, the length rule, the
creation rule, what a refused directory does and what a leaving daemon
removes, below. `$AH_HOME/run/` itself is
`ah_domain_types::ah_run_dir()` and already holds other runtime state (the
crash-recovery leases `run/leases/` and the recorders' background-process
control sockets `run/background/`), so the socket gets a leaf of its own in
it.

- A daemon with its own `AH_HOME` (and no `AH_SOCKET_DIR`) binds its
  task-manager socket at `$AH_HOME/run/task-manager/task-manager.sock`.
  `run/task-manager/` is an owner-only (`0700`) leaf that holds the
  task-manager socket and nothing else: the control socket (`daemon.sock`),
  the ACP socket (`acp.sock`) and the PID file (`server.pid`) stay where they
  are and are never placed in it.
- The daemon creates `run/task-manager/` with mode `0700` before it binds the
  socket in it, whenever no `run/task-manager/` listener was passed to it:
  on a fresh start, in an overlapping hand-over's successor, and in an image
  an in-place exec started (none of which runs another step that creates the
  directory when its predecessor never did). An existing entry is accepted
  only as a real directory this user owns with mode exactly `0700`; anything
  else (another user's directory, a wider mode, a symbolic link) is refused
  and never tightened.
- A refused directory does not fail the start, on a fresh start and in a
  hand-over alike: the daemon binds nothing in it, serves the transition path
  alone, and reports why. It logs a warning naming the path and the reason,
  publishes the reason in its PID file's `task_manager_run_sock_problem`
  (with no `task_manager_run_sock`), `ah daemon status` prints it
  (`task_manager_run_sock_problem=`), and the `daemon` health check reports
  it as the warning `daemon.task-manager-run-socket-refused`. Until the
  directory is fixed and the daemon restarted, sandboxed launches on a direct
  route cannot reach it.
- A leaving daemon (one that stops, or a predecessor that hands over) never
  removes `run/task-manager/`: it unlinks only its own socket, and only while
  the path is still the inode it bound
  ([Daemon-Hot-Upgrades.md § Phase 6](Daemon-Hot-Upgrades.md#phase-6-commit)),
  so a successor's socket in the directory stays.
- A Unix socket path must be shorter than `sun_path`: 104 bytes on macOS, 108
  on Linux. Every socket the daemon binds is checked first, and one that does
  not fit fails with an error naming the path and the limit; it is never
  truncated. When `$AH_HOME/run/task-manager/task-manager.sock` does not fit
  (a deep `AH_HOME`), there is no `run/` socket: the daemon serves the
  transition path alone, as a daemon that predates the move does (or the
  socket in `AH_SOCKET_DIR`, when that is set). A client applies the same
  rule to the same `AH_HOME`, so it looks where the daemon bound.
- During the transition the daemon also serves `$AH_HOME/task-manager.sock`,
  the path older daemons bound and older clients compute, with a second
  listener of its own. Its PID file keeps that path in `task_manager_sock`,
  the field older readers read, and names the `run/task-manager/` socket in
  a new field, `task_manager_run_sock` ([§ PID file](#pid-file)).
- A current client tries the `run/task-manager/` socket first and then the
  transition path, so it reaches a daemon that predates the move, which
  serves only the transition path ([§ Sockets and ports](#sockets-and-ports)).
- A hot-upgrade successor serves every task-manager path its predecessor
  names, and adds the `run/task-manager/` socket; an in-place exec passes
  both sockets, and each image adopts a passed socket only where the socket
  itself says it is bound ([Daemon-Hot-Upgrades.md](Daemon-Hot-Upgrades.md)).
  The check reads `getsockname(2)`, which for every daemon socket reports
  the staging path it was bound at (`ah_ipc::IpcListener::bind_owner_only`
  binds at `<dir>/.<random>/s`, then links the socket to its final path in
  `<dir>`), not the final path. So the check matches the directory the socket
  was bound in. That still tells the two task-manager sockets apart, since
  they are in different directories, and no two sockets of one role share a
  directory. Comparing the full path made every image adopt nothing and
  refuse its own passed sockets as served by another process.
- A sandboxed workload on a direct route is handed the `run/task-manager/`
  socket, so the Linux sandbox carries `$AH_HOME/run/task-manager/`
  read-only, never `$AH_HOME/run/` or `$AH_HOME` (which holds the agents'
  writable managed homes), and the macOS sandbox admits that socket by its
  exact path
  ([ACP.md § Which daemon a recorded launch reports to](ACP.md#which-daemon-a-recorded-launch-reports-to);
  [Local-Sandboxing-on-Linux.md §5.4.1](Sandboxing/Local-Sandboxing-on-Linux.md);
  [Local-Sandboxing-on-macOS.md](Sandboxing/Local-Sandboxing-on-macOS.md)).

What is decided is the location, the transition, the length rule, the
creation and refusal rules and what a leaving daemon removes. When the
transition path is retired is not decided here. A known limit: a rollback to a
build that predates the move serves only the transition path, so sandboxed
launches on a direct route fail again until the next upgrade. Another: while
a daemon that will refuse its leaf is still starting, a sandboxed launch can be
handed the `run/task-manager/` socket that is never bound; it fails as soon as
the PID file appears, rather than waiting out its connect budget.

- _Rationale:_ the operator's decision. The Linux sandbox carries the
  directory of each Agent Harbor socket the workload is handed, and refuses
  to carry `$AH_HOME` because it contains the agent's writable home, so a
  sandboxed Harbor ACP wrapper handed `$AH_HOME/task-manager.sock` waited its
  whole connect budget and failed. A socket bound by its exact path was
  considered and rejected: such a bind pins the inode at launch, so a
  restarted or late daemon leaves the sandbox a dead socket, whereas a
  carried directory shows the new socket. A leaf of its own keeps the carried
  directory free of the other runtime state in `run/`.
- _Observed:_ a sandboxed recorded ACP launch on Linux beside an `AH_HOME`
  daemon completes and its model reaches the session over the direct route
  (5.5 s on nixos-ci-bare-001, 2026-11-25, with the socket in
  `run/task-manager/`), where the build before the move failed after 125.1 s.
- _Verification:_
  - the reproduction, end to end on Linux:
    `test_a_sandboxed_recorded_acp_launch_reaches_an_ah_home_daemons_own_socket`
    (`tests/e2e-tests/launcher-commands/tests/launcher_acp_recorded_route.rs`);
  - the paths and the fallback order:
    `ah_home_task_manager_sockets_put_run_first_then_the_transition_path`,
    `a_daemon_given_either_ah_home_socket_binds_both`,
    `a_client_falls_back_from_run_to_the_transition_path` (a client of a
    daemon serving only the transition path, and a `run/` socket nobody
    accepts on, skipped within the probe budget),
    `task_manager_socket_path_follows_ah_home_unless_a_socket_dir_is_given`
    and `only_the_run_socket_falls_back_to_the_transition_path`
    (`crates/ah-core/src/task_manager_wire.rs`), and
    `a_recorder_handed_run_registers_on_the_transition_path_of_an_older_daemon`
    (`crates/ah-tui/src/recorder_control_link.rs`: the recorder's control
    link, against a daemon without `run/` and an unaccepted `run/`);
  - the length rule (AQ7 (a)):
    `a_run_socket_path_too_long_for_sun_path_falls_back_to_the_transition_path`
    (`crates/ah-core/src/task_manager_wire.rs`),
    `a_socket_path_too_long_for_sun_path_is_refused_by_name`
    (`crates/ah-server/src/lifecycle.rs`), and with the real daemon under a
    deep "Library/Application Support"-like `AH_HOME`,
    `an_ah_home_too_deep_for_the_run_socket_serves_the_transition_path_alone`
    (`crates/ah-cli/tests/daemon_exec_in_place.rs`);
  - the length rule with a macOS temporary `AH_HOME`
    (`/var/folders/<xx>/<yy>/T/<random>/ah-home`; the real per-user
    temporary directory on macOS, a scratch directory of the same depth
    elsewhere): `a_var_folders_temporary_ah_home_binds_where_the_rule_says`
    (`crates/ah-core/src/task_manager_wire.rs`: the rule's path really binds
    and accepts a connection);
  - the creation rule (AQ7 (b)):
    `the_task_manager_socket_directory_is_created_private_and_a_loose_one_is_refused`
    (`crates/ah-core/src/task_manager_wire.rs`: created `0700`; a `0755`
    directory, a symbolic link and another user's directory refused); the
    leaf created `0700` where the predecessor never made it, in an image an
    in-place exec started,
    `an_exec_of_a_build_that_predates_run_serves_both_paths_after`
    (`crates/ah-server/tests/exec_handover.rs`), and in an overlapping
    hand-over's successor,
    `a_successor_handed_the_transition_path_serves_it_and_binds_run`
    (`crates/ah-cli/tests/daemon_live_upgrade_m2.rs`);
  - a refused directory serves the transition path and reports, on a fresh
    start,
    `an_ah_home_daemon_with_a_loose_run_directory_serves_the_transition_path_and_reports`
    (`crates/ah-cli/tests/daemon_exec_in_place.rs`: the PID file,
    `ah daemon status` and the log), in an in-place exec,
    `an_exec_refuses_a_run_directory_that_is_not_private_and_serves_the_transition_path`
    (`crates/ah-server/tests/exec_handover.rs`), and in an overlapping
    hand-over's successor,
    `a_successor_that_finds_a_loose_run_directory_serves_the_transition_path_and_reports`
    (`crates/ah-cli/tests/daemon_live_upgrade_m2.rs`); the report in
    `ah daemon status`, `status_reports_why_a_daemon_serves_no_run_socket`
    (`crates/ah-cli/src/daemon/status.rs`), and in the health check,
    `the_daemon_check_reports_a_refused_run_socket_directory`
    (`crates/ah-cli/src/health/daemon_check.rs`);
  - a leaving daemon keeps the directory:
    `a_leaving_daemon_removes_its_socket_but_never_the_run_directory`
    (`crates/ah-cli/tests/daemon_live_upgrade_m2.rs`: across an overlapping
    hand-over and the successor's own exit);
  - `ah daemon status` prints the run socket:
    `status_running_payload_for_self_pid` and
    `status_of_a_daemon_without_a_run_socket_leaves_the_field_empty`
    (`crates/ah-cli/src/daemon/status.rs`);
  - the PID file: `the_run_socket_is_a_new_field_and_older_readers_keep_the_transition_path`
    (`crates/ah-server/src/pidfile.rs`);
  - the direct route and the sandbox carry:
    `an_ah_home_daemons_direct_route_hands_run_and_the_sandbox_carries_only_run`
    (`crates/ah-cli/src/agent/start_tests.rs`);
  - (a) the Linux overlapping hand-over, a successor given the transition
    path serves both: `a_successor_handed_the_transition_path_serves_it_and_binds_run`
    (`crates/ah-cli/tests/daemon_live_upgrade_m2.rs`);
  - the in-place exec, keyed by role and bound directory:
    `two_task_manager_sockets_are_both_kept_and_both_stop_accepting` (both
    registered and both quiesced before the exec),
    (b) `a_passed_listener_bound_elsewhere_is_not_adopted`,
    `no_passed_listener_nothing_took_remains_after_ready`,
    `a_socket_bound_through_a_staging_directory_is_adopted_at_its_final_path`,
    and
    `a_build_that_predates_run_decodes_the_state_and_finds_the_transition_path_first`
    (`crates/ah-server/src/exec_handover.rs`);
  - across an exec, with the `exec_handover_probe` daemon
    (`crates/ah-server/tests/exec_handover.rs`):
    `both_task_manager_sockets_cross_an_exec_and_both_answer` (both
    descriptors adopted, both paths answer),
    `an_exec_of_a_build_that_predates_run_serves_both_paths_after`,
    (c) `a_fallback_with_two_task_manager_sockets_answers_on_both`, and
    `a_fallback_to_a_build_that_predates_run_still_answers_within_the_bound`;
  - with the real daemon (`crates/ah-cli/tests/daemon_exec_in_place.rs`):
    `an_ah_home_daemon_keeps_both_task_manager_sockets_across_an_in_place_exec`
    (also: `run/task-manager/` is `0700` and holds only the task-manager
    socket) and `an_ah_home_daemons_fallback_keeps_both_task_manager_sockets`.

## Architecture

### Components

```
┌──────────────────────────────────────────────────────────────────────┐
│ User terminal                                                        │
│                                                                      │
│  ┌─────────────────┐   stdin/stdout   ┌──────────────────────────┐   │
│  │ ah CLI command  │ ◄──────────────► │ Foreground agent process │   │
│  │ (ah task, …)    │                  │ (ah claude / ah codex /  │   │
│  └────────┬────────┘                  │  ah acp client / …)      │   │
│           │ thin RPC                  └──────────┬───────────────┘   │
│           │ (UDS, JSON/SSZ)                      │ TaskManagerMessage│
│           │                                      │ (UDS, SSZ)        │
└───────────┼──────────────────────────────────────┼───────────────────┘
            ▼                                      ▼
┌──────────────────────────────────────────────────────────────────────┐
│ ah server (one per user, detached)                                   │
│                                                                      │
│  ┌─────────────────────────────────────────────────────────────┐     │
│  │ TaskManager (LocalTaskManager OR GenericRestTaskManager)    │     │
│  └─────────────────┬───────────────────────────────────────────┘     │
│                    │                                                 │
│  ┌─────────────────▼─────────┐  ┌────────────────────────────────┐   │
│  │ Recording aggregator      │  │ REST + SSE + ACP gateway       │   │
│  │ (events.ahr, fusion)      │  │ (Axum server on localhost:TCP) │   │
│  └─────────────┬─────────────┘  └───────────┬────────────────────┘   │
│                │                            │                        │
│  ┌─────────────▼────────────────────────────▼──────────────────┐     │
│  │ Local SQLite (state.db)                                     │     │
│  └─────────────────────────────────────────────────────────────┘     │
│                                                                      │
└─────────┬─────────────────────────────────────────────┬──────────────┘
          │ HTTPS/SSE                                   │ HTTPS/QUIC
          ▼                                             ▼
   ┌────────────────────┐                    ┌──────────────────────┐
   │ Electron GUI /     │                    │ Remote ah serve      │
   │ tray icon / WebUI  │                    │ (when remote-server  │
   │ (browser tab)      │                    │  is configured)      │
   └────────────────────┘                    └──────────────────────┘
```

### What the daemon owns

| Responsibility           | Today                                                                                                                             | Under auto-daemonization                                                   |
| ------------------------ | --------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------- |
| TaskManager hosting      | CLI/TUI process owns it directly (`tui.rs:2475–2607`)                                                                             | Daemon owns it; CLI talks to it via thin RPC                               |
| REST + SSE               | `ah webui` foreground process                                                                                                     | Daemon process                                                             |
| ACP gateway (UDS bridge) | `ah acp server` daemon (separate process)                                                                                         | Same daemon process                                                        |
| Recording event sink     | Recorder writes to recorder-owned `events.ahr`; REST server keeps a parallel registry (`crates/ah-rest-server/src/ahr_events.rs`) | Daemon is the single sink; recorder streams to it via `TaskManagerMessage` |
| Tray data aggregation    | Not implemented (today the tray spec assumes a future `/api/v1/metrics/tokens` endpoint)                                          | Daemon owns the aggregation                                                |
| Local DB writes          | CLI writes directly                                                                                                               | Daemon writes; CLI requests are RPCs                                       |

### What the daemon does _not_ own

- **Foreground agent execution.** Agents continue to run as child
  processes of the user's terminal (or its multiplexer). They are
  spawned by the CLI (or by the daemon on the CLI's behalf using the
  user's tty/env, see _Spawning model_ below) and inherit the active
  environment. The daemon never adopts orphaned agent stdio — the
  same way an `ah serve` server never adopts an enrolled executor's
  local processes.

## Daemon identity, sockets, and discovery

### PID file

A single PID file replaces today's `webui.pid` for unified discovery:

| Platform | Path                                                        |
| -------- | ----------------------------------------------------------- |
| Linux    | `${XDG_STATE_HOME:-~/.local/state}/agent-harbor/server.pid` |
| macOS    | `~/Library/Application Support/agent-harbor/server.pid`     |
| Windows  | `%LOCALAPPDATA%\agent-harbor\server.pid`                    |

The path is overridden by `AH_HOME` analogous to the local DB
([State-Persistence.md](State-Persistence.md) §_DB Locations_).

JSON contents extend the structure already used for `webui.pid`
([Agent-Harbor-GUI.md](Agent-Harbor-GUI.md) §_PID File Format_):

```json
{
  "pid": 12345,
  "version": "1.4.0",
  "started_at": "2026-05-01T10:30:00Z",
  "rest": { "host": "127.0.0.1", "port": 3001 },
  "control_sock": "/run/user/1000/agentharbor/daemon.sock",
  "task_manager_sock": "/run/user/1000/ah/task-manager.sock",
  "acp_sock": "/run/user/1000/agentharbor/acp.sock",
  "executable": { "device": 2049, "inode": 1234567 },
  "runtime_root": "/nix/store/…-agent-harbor",
  "activation_store": "/home/user/.local/state/agent-harbor/activation",
  "path_env": "/home/user/.nix-profile/bin:/usr/bin"
}
```

An `AH_HOME` daemon (AD-REQ10) also names its `run/task-manager/` socket,
and keeps the transition path in `task_manager_sock`, the field every build
reads:

```json
{
  "task_manager_sock": "/home/user/ah-home/task-manager.sock",
  "task_manager_run_sock": "/home/user/ah-home/run/task-manager/task-manager.sock"
}
```

A current client tries `task_manager_run_sock` first and then
`task_manager_sock` (`DaemonPidFile::task_manager_socks`); a file without
`task_manager_run_sock` (any other daemon, or one that predates AD-REQ10)
names one socket. An `AH_HOME` daemon whose `run/task-manager/`
directory was refused publishes no `task_manager_run_sock` and says why in
`task_manager_run_sock_problem` (AD-REQ10). `ah daemon status` prints both
fields after `task_manager_sock`, as `task_manager_run_sock=` and
`task_manager_run_sock_problem=` lines (empty when absent) and as JSON keys
(`null` when absent).

`executable` is the device and inode of the file the daemon runs
(`/proc/self/exe` on Linux, `current_exe()` on other Unix systems; absent on
Windows). `runtime_root`, `activation_store` and `path_env` are its
`AH_RUNTIME_ROOT`, `AH_ACTIVATION_STORE` and `PATH` at startup, each absent
when it has none (`path_env` also when it is not UTF-8). Clients read these
from `/proc/<pid>/{exe,environ}`: to tell whether the daemon runs its own
package (§ _One package, whichever side of the wrapper_ in
[Live-Upgrades.md](Live-Upgrades.md)), whether it already runs the installed
version (§ activation keep rule in [Daemon-Hot-Upgrades.md](Daemon-Hot-Upgrades.md)),
and which `PATH` a hand-over successor inherits (OD-18 in Live-Upgrades.md).
The kernel refuses those entries for a non-dumpable daemon (APR-REQ6), even
to the same user, and the PID file's values stand in for a refused entry, and
only for one: a readable `/proc` entry always decides. A file written before
the fields existed has none of them, and a reader tells it apart from a daemon
without a runtime root by whether `executable` is present.

Trusting these values trusts the PID file. It lives in the user's own runtime
directory, so only that user can write it, and whoever can forge it can
already run that user's binaries as that user; the client still keeps a daemon
only while one holds the instance lock. A refusal is the kernel's answer for
another user's process too, so the fallback applies only to a process whose
real uid (`/proc/<pid>/status`, readable for any process) is the client's: a
stale PID file whose pid another user's process reused does not speak for it.

On macOS (and other Unix systems) the fields are written but not read: there is
no `/proc` to be refused and no non-dumpable state (`PR_SET_DUMPABLE` is Linux
only), and the comparisons that read `/proc` are Linux-only by design — the
same-package rule does not apply there, the keep rule decides by the identity
executable alone, and the hand-over successor's `PATH` comes from the Home
Manager activation (Live-Upgrades.md OD-18). Reading the published values there
would extend those rules on the PID file's word alone, which no refusal calls
for.

Atomic write, stale-detection, and cleanup-on-shutdown follow
`webui.rs:211–238` and `acp.rs:1190–1197` (`SocketCleanup` Drop impl).

#### The instance lock: one daemon per PID file

The PID file says _where_ the daemon is; it cannot by itself say _whether_ one is
running. `kill(pid, 0)` answers that only within one PID namespace: from an agent
sandbox the host daemon's pid does not exist. A daemon therefore holds an exclusive
advisory lock on `<pid file>.instance-lock` (`server.pid.instance-lock`) for its whole
life, taking it before it touches the PID file or any socket, and refuses to start
("another daemon is already running") while another process holds it. A hot-upgrade
successor takes it after its predecessor drains (bounded, see
[Daemon-Hot-Upgrades.md](Daemon-Hot-Upgrades.md) § _Current implementation: signal-based hand-over_).

Clients treat a held instance lock as a running daemon whatever the pid probe says:
they never delete the PID file or sockets of a daemon holding it, never spawn a second
one beside it, and after asking an unreachable daemon to stop they confirm it is gone
(lock released, pid exited) before replacing it — or fail, naming the PID file.

A client never replaces a running daemon because it is slow. After discovery, a
command that reaches the local daemon over REST (`ah session list` and the other
`ah session` commands among them) probes `/api/v1/healthz` and `/api/v1/readyz`, 5 s
per request (`AH_DAEMON_PROBE_TIMEOUT_SECS` sets it, below). A running daemon that has not answered is probed again every 0.5 s until
the discovery timeout runs out, and the wait is announced once on stderr, so a slow
daemon (a loaded host, a recorder) is used as soon as it answers. Between attempts the
client re-reads the PID file, so it follows a hot upgrade to the successor's port; the
window in which a daemon holds the instance lock but no PID file exists yet (the
predecessor removed its file, the successor has not written one) is waited out within
the same budget. Each attempt is two requests of at most the probe timeout, so the
probing phase ends within the budget plus two probe timeouts; a wedged daemon therefore holds a command for
the whole budget before it reports. When the probe still fails, the client:

- replaces the daemon only when the process the PID file records is gone (its PID
  file is stale; nothing is killed), or when the daemon is running, answered
  `/readyz` with HTTP 503 (its session schema is not ready), does not run this
  client's own binary, and the command is about to create work. A running daemon
  that runs the client's own binary (the same executable file, by device and inode:
  `/proc/<pid>/exe`, else the PID file's `executable`) is never stopped by a
  client, whatever it answers: `/readyz` answers 503 whenever its query of the
  session database fails, which a daemon whose database is busy (write-locked by
  its own startup passes, a pool waiting under a recorder) does as well as one whose
  schema is missing, and a replacement from the same binary would run the same
  migrations. Its 503 is probed again like a timeout until the discovery timeout
  runs out. There is no flag or environment variable that lets a client stop such
  a daemon: whoever wants it replaced stops it (`kill <pid>`), and the next command
  starts a new one. A read-only observer such as `ah session list` or
  `ah session traffic` never replaces a running daemon. Before it replaces one, the
  client prints the reason on stderr whatever the log level, because replacing a
  daemon ends the sessions it runs. It stops only the daemon it judged: when the PID
  file names another daemon by then (another client replaced it already, or a
  hot-upgrade successor took over), that daemon is left alone. With no PID file, a
  daemon that holds the instance lock counts as running, not gone;
- otherwise (a timeout, a refused or reset connection, any other answer) leaves the
  daemon running and fails with an error that names its pid and PID file, says it
  was left running and how long the client waited, and suggests raising
  `AH_DAEMON_DISCOVERY_TIMEOUT`, `ah daemon status`, or `kill <pid>` for a wedged
  daemon. A daemon that misses a probe on a loaded host, or under a recorder or
  tracer, is slow, not dead; clients used to send it SIGTERM and then SIGKILL after a
  single 5 s probe, which ended every session it served, and later, while its
  database was busy, after one 503 from `/readyz` (`ah session start` against a
  recorded daemon, 2026-11-26).

#### Startup: what the PID file waits for

The PID file is the daemon's readiness signal: clients that find the instance lock
held but no PID file wait for one (up to the discovery timeout, 120 s) rather than
start a second daemon. So the daemon awaits, between taking the lock and writing
the PID file, only what accepting connections needs: opening (and migrating) its
database, building the REST stack, constructing the task manager, binding the
sockets. Work that scales with the host's history — per-session, per-recording or
per-ledger-row passes such as the local resource reconciler's startup passes
([Task-Resource-Management.md](Task-Resource-Management.md) § 7) and the
recordings-index backfill — runs in background tasks started at the same point and
is not awaited. On a busy host those passes issue several substrate commands per
ledger row and took longer than ten minutes, during which the daemon was
unreachable (issue
[2026-10-29-hot-upgrade-successor-stuck-starting](../issues/2026-10-29-hot-upgrade-successor-stuck-starting.org)).

The **discovery timeout** bounds the waits for a daemon to become reachable that go
through `ah_server::client::daemon_discovery_timeout()`: a client's discovery and
auto-spawn readiness wait, the REST readiness probe of the commands that reach the
local daemon over REST (above), the recorder's and the TUI's waits for the daemon's
sockets, `ah webui`/`ah acp`/`ah tui` attaching to the daemon, a daemon waiting for the
instance lock its predecessor holds, and the hot-upgrade coordinator's default budget
for its successor ([Daemon-Hot-Upgrades.md](Daemon-Hot-Upgrades.md)). It defaults to
120 s. A few waits keep their own fixed budgets, for example the Tier-1 launcher's
10 s daemon check. The hot-upgrade salvage-window extension is not a wait and
stays at 120 s: raising it would keep leases and executors that really died from being
reaped for as long.

The environment variable `AH_DAEMON_DISCOVERY_TIMEOUT` overrides the discovery timeout
for every one of those waits at once, in the configuration duration syntax (`45s`,
`30m`, `2h`, `1d`, or a bare number of seconds; [Configuration.md](Configuration.md)),
up to one year. It is read once per process. Unset or empty means the default. A value
that is set but unusable (malformed, zero, or longer than a year) is an error: the
process prints it on stderr, naming the variable and the value, logs it, and uses the
120 s default. A harness that runs `ah` under a recorder or tracer, which slows a
daemon's cold start by an order of magnitude (a hub recorded under MCR took about 20
minutes to listen), sets it in the environment of both the daemon and its clients,
for example `AH_DAEMON_DISCOVERY_TIMEOUT=2h`. A spawned daemon inherits it.

A launch (`ah <agent>`, `ah review`, a detached start) waits for the local daemon to
start or accept it before it registers its session, and goes on without the daemon
when that wait runs out. The wait is 30 s while `AH_DAEMON_DISCOVERY_TIMEOUT` is
unset, so a daemon stuck on its own database does not hold the user at a blank
terminal for the full discovery timeout. While the variable is set, the wait is the
discovery timeout, and its parsing and limits apply (an unusable value means the
120 s default). A harness that raised the variable for a recorded daemon had its
launches give up after 30 s, and those launches then opened the daemon's database
themselves. When the wait runs out, the launch says on stderr and in the log only
what it saw: which wait ran out and after how long, the pid the PID file records (or
that there was no PID file), and the last readiness-probe error of the process, if
one failed. It no longer guesses a cause; it used to print "the daemon is probably
busy on its own database (daemon.sqlite is write-locked)" whatever the daemon was
doing.

Each readiness-probe request (`/api/v1/healthz`, then `/api/v1/readyz`) has its own
budget, 5 s by default. The environment variable `AH_DAEMON_PROBE_TIMEOUT_SECS`
sets it for every readiness probe a client makes of the local daemon, as a whole
number of seconds from 1 to 31536000 (one year), with the rules of
`AH_DB_ACQUIRE_TIMEOUT_SECS`: it is read once per process; unset or empty keeps
5 s; a value that is set but unusable (zero, `2h`, `1.5`, `+5`, more than a year) is
an error printed on stderr, naming the variable and the value, and logged, and 5 s
applies. A daemon recorded under a tracer answers `/healthz` in tens of seconds, so
with 5 s every attempt timed out, and `ah session list` gave up after the whole
discovery timeout (about an hour) although the daemon was answering. A harness that
records the daemon sets it beside the discovery timeout, for example
`AH_DAEMON_PROBE_TIMEOUT_SECS=300`. The discovery timeout still bounds the whole
wait, so it should be several probe timeouts long.

The same slowdown also reaches the daemon's database pools. A pool waits a bounded time
for a free connection (sqlx's acquire timeout): 30 s for every pool built from the
default pool configuration (the daemon's own database, which it opens about ten times
during startup with four connections each, and the REST server's), and 10 s for the
read pools of a SQLite database, the read-only reader and the notification store.
Under a recorder those waits run out during startup ("pool timed out while waiting for
an open connection"), and the daemon exits before it writes its PID file. The
environment variable `AH_DB_ACQUIRE_TIMEOUT_SECS` sets the acquire timeout of all of
these pools at once, as a whole number of seconds from 1 to 31536000 (one year). It
is read once per process. Unset or empty keeps each pool's default. A value that is
set but unusable (zero, anything but a whole number of seconds such as `2h` or `1.5`,
or more than a year) is an error: the process prints it on stderr, naming the
variable and the value, logs it, and keeps the defaults. Pools that choose their own
timeout explicitly (an explicit PostgreSQL pool configuration, the chat-history
database) are not affected. A harness that records the
daemon sets it beside the discovery timeout, for example
`AH_DB_ACQUIRE_TIMEOUT_SECS=7200`; a spawned daemon and every `ah` it starts inherit it.

A wait inside the daemon process for something the same process does is not a
discovery wait and has no deadline. `ah server start` (the hub) runs its fleet QUIC
listener beside the unified server, and the listener adds its bound endpoint
(`"fleet": {"host", "port"}`) to the PID file the unified server writes at the end of
its startup. The listener waits for the unified server's in-process notice that the
PID file (and the legacy `daemon.pid` shim) has been written, however long startup
takes, then publishes once. If the unified server ends before it writes the PID file,
its own result ends the hub; the listener reports nothing of its own. (It used to poll
the PID file under the 120 s discovery timeout and ended a slow-starting hub with
"failed to publish fleet QUIC endpoint ... PID file is not ready".)

Every startup step is named in the daemon log as it finishes, with its duration
(`daemon startup step finished step=...`), and a step that takes 5 s or more is
logged as a warning. A hot-upgrade successor also writes the step it is in as the
`detail` of its `starting` hand-over record, so the coordinator's progress lines
and its reports name it
([Daemon-Hot-Upgrades.md](Daemon-Hot-Upgrades.md) § _Current implementation: signal-based hand-over_).

### Clients and the daemon's database

The daemon's database (`daemon.sqlite`) is the daemon's. A second process that
opens it maps its WAL index (`daemon.sqlite-shm`) too, read-only opens included, and
a daemon recorded under a tracer (CodeTracer's MCR keeps a private copy of that
mapping) has its whole recording refused when another process does. Until every
client reaches the daemon's data through its API, a client that would open the
database itself first asks whether a daemon holds the instance lock:

- a fallback, taken only because the daemon did not answer (the account limits a
  `ah credentials status` reads when no daemon answers), is refused whenever a daemon
  holds the lock: the daemon is running, so the database is its;
- a primary path (a launch writing its session rows itself, which it does only when
  the daemon does not perform the session writes for it, `ah session cost` and the
  `ah review` account pick reading plan usage) is refused only when the environment
  variable `AH_DAEMON_DB_DIRECT_OPEN` is `refuse`. Refused always, a launch whose
  daemon predates the session writes would register no session row. A harness that
  records the daemon sets it, beside `AH_DAEMON_DISCOVERY_TIMEOUT`; a launch still
  registers its session through the daemon, goes on without its row when the daemon
  does not perform the write, and the plan-usage reads report the refusal.

A launch's optional opens are skipped under `refuse` with a warning, the way each
already degrades when the database cannot be opened: the run's notification channel
(queue and workspace feed: the run publishes no notifications), the write probe for the
agent's own monitor (the Active Proxy note is withheld), account affinity (the launch
scores accounts without live counts, and a resumed session re-runs selection), the
prompt snapshot (not recorded), sub-session reporting (no report file), and the check
of the session record before the monitor bootstrap (it cannot tell, so the bootstrap
stays armed). Reading the affinity and recording the rest through the daemon are the
later fix.

A refusal says what was not opened and why, naming the daemon's pid and PID file (or
its instance lock, before it has written a PID file). Without a daemon holding the
lock nothing is refused, so a host that never started a daemon still registers its
sessions.

### Sockets and ports

- **Control socket** (`control_sock`): a per-user UDS dedicated to
  CLI-initiated RPC. The CLI's `TaskManager` client connects here.
  Path follows `ah_acp_bridge::default_uds_path()` conventions
  ([`crates/ah-acp-bridge/src/lib.rs:1041–1066`](../crates/ah-acp-bridge/src/lib.rs))
  but uses filename `daemon.sock`. When `AH_HOME` is set and
  `AH_DAEMON_CONTROL_SOCK` is not set, the default control socket is
  `$AH_HOME/daemon.sock`, matching the AH_HOME-scoped PID file and
  preventing isolated daemons from sharing the normal per-user socket.
- **Task-manager socket** (`task_manager_sock`): the existing
  recorder-IPC UDS (`task_manager_socket_path()` in
  [`task_manager_wire.rs:156`](../crates/ah-core/src/task_manager_wire.rs)).
  Foreground agent processes (recorders) write
  `TaskManagerMessage::SessionEvent`/`PtyData`/… here. When `AH_HOME` is
  set and `AH_SOCKET_DIR` is not, the default task-manager socket is
  `$AH_HOME/run/task-manager/task-manager.sock` (AD-REQ10), below the
  AH_HOME-scoped PID file and control socket, so an AH_HOME-scoped daemon
  and the recorders started in its environment never use the normal
  per-user daemon's socket. `run/task-manager/` is the socket's own leaf in
  `$AH_HOME/run/` (`ah_run_dir`, which holds other runtime state): created
  owner-only (`0700`) before the socket is bound in it, or refused when it
  exists and is not a `0700` directory this user owns (the daemon then
  serves the transition path alone and reports why), never removed by a
  leaving daemon, and holding the task-manager socket only, so a sandbox can carry it without carrying
  `$AH_HOME` or `run/`; the control socket, the ACP socket and the PID file
  are never placed in it. When that path does not fit `sun_path` (shorter
  than 104 bytes on macOS, 108 on Linux), the default is the transition path
  below and there is no `run/` socket; every socket path the daemon binds is
  checked, and one that does not fit fails naming the path and the limit,
  never truncated. `AH_SOCKET_DIR`, when set, still names the directory, and a
  daemon without `AH_HOME` is unchanged: its socket directory holds no
  agent's home. (Until 2026-11-17 the default ignored `AH_HOME`; a
  recorder's auto-spawned daemon then took over the per-user socket, issue
  [2026-11-17-a-daemon-started-under-another-ah-home-takes-over-the-per-user-task-manager-socket-so-new-sessions-never-reach-the-hub](../issues/2026-11-17-a-daemon-started-under-another-ah-home-takes-over-the-per-user-task-manager-socket-so-new-sessions-never-reach-the-hub.org).
  From then until AD-REQ10 it was `$AH_HOME/task-manager.sock`.)

  _The transition (AD-REQ10)._ An `AH_HOME` daemon configured with either
  `$AH_HOME/run/task-manager/task-manager.sock` or the transition path
  `$AH_HOME/task-manager.sock` (the path an older recorder spawns it with,
  and the one a hot-upgrade successor inherits from a predecessor's PID file)
  serves both, each with a listener of its own, and the same recording
  aggregator behind both. It binds and registers the transition path first.
  Both follow every rule below: each is checked for another process serving
  it before the daemon unlinks it, and each is unlinked at shutdown only if
  it is still the socket the daemon bound. A second listener was chosen over a
  link in the file system: a symbolic link left by a daemon that crashed
  blocks an older build's bind (it checks whether the path exists through
  the link), and a hard link to the socket file cannot cross an in-place
  exec from a build that bound the transition path, while a second listener
  is a socket file every build already handles.

  A client connects to the first of the daemon's task-manager sockets that
  answers: the `run/task-manager/` socket first, then the transition path
  (the PID file's
  `task_manager_run_sock` then `task_manager_sock`, or, computing the path
  without a PID file, `task_manager_socket_candidates()`). Each but the last
  is probed before it is used: the client sends a `PassthroughPing` as the
  opening frame and waits up to 1.5 s for any answer (a current daemon
  answers with a pong, an older one closes the connection on a frame it does
  not expect). A connect alone does not tell: a socket an in-place exec
  passed to an image that did not take it completes the connect into its
  listen queue and then never answers, until that image is ready and closes
  it.

- **ACP socket** (`acp_sock`): the existing
  `ah_acp_bridge::default_uds_path()` path. Reserved for ACP-aware
  IDEs/CLIs; behavior is unchanged from today's
  [ACP.md](ACP.md). AH-managed auto-spawn paths that use an AH_HOME-
  scoped daemon must pass an explicit ACP socket path in the same
  private namespace as the control socket.
- **REST + SSE TCP port**: the existing `ah webui` port-discovery
  algorithm (default 3001, sequential probe up to +99) is reused
  ([`webui.rs:95–174`](../crates/ah-cli/src/webui.rs)).

> **Why three UDSs and one TCP port?** Each protocol family already has
> a stable path/port and well-tested clients. Consolidating them into
> a single transport would require non-trivial protocol multiplexing.
> Keeping them separate lets the new daemon be implemented as a thin
> recomposition of code that already exists.

### Discovery sequence (CLI side)

```
1. Read PID file. If missing → spawn (see Spawning).
2. kill(pid, 0) — verify process is alive.
   If not alive → unlink PID file → spawn.
3. Connect to control_sock.
   If the PID is live but the socket returns ECONNREFUSED or ENOENT,
   send SIGTERM to that daemon PID, wait briefly, unlink the stale PID
   file/socket, then spawn → retry. A live process with an unreachable
   advertised control socket is not manageable by clients and must not
   be left accumulating alongside the replacement daemon.
4. (Optional) GET /api/v1/healthz on rest.{host,port} for paranoid
   clients such as the Electron GUI. That is the spelling the REST router
   actually serves — `/healthz` nested under `/api/v1`; there is no
   `/api/health` outside `webui/mock-server`.
5. A recorder connects to the task-manager socket the PID file names:
   task_manager_run_sock first, then task_manager_sock, each but the last
   probed (AD-REQ10, § Sockets and ports).
```

This is the same probe→spawn→retry pattern implemented by
`forward_uds()` in
[`acp.rs:1015–1130`](../crates/ah-cli/src/acp.rs); we generalize it
into a daemon-discovery helper.

The missing/stale probe and spawn step are serialized with a local advisory
lock derived from the PID-file path. This is required because multiple
foreground agent launchers may start simultaneously (for example, concurrent
review panes); they must converge on one per-user daemon instead of racing to
create duplicate REST and control endpoints.

Socket cleanup is ownership-aware: a daemon records the device/inode of each
Unix-domain socket path it binds and unlinks the path on shutdown only if that
path still points at the same socket entry. This prevents an older daemon's
drop guard from unlinking a newer daemon's replacement socket after a stale
PID/socket recovery.

A daemon with a state root of its own (a non-empty `AH_HOME` or
`AH_SOCKET_DIR`, or a dev-mode worktree of a `dev` build) unlinks an existing socket path before binding it only when nothing
serves it: the path is missing or not a socket, or the connection is refused.
A path another process accepts a connection on, or keeps one pending on for
2 s, is not stale: the daemon refuses to start, naming the path and the
serving process's pid, rather than taking it over. The instance lock keeps the
daemons of one PID file apart, but not a daemon of another PID file that names
the same socket. The user's own daemon still reclaims its default paths from
whatever serves them (a stray daemon an older build left there), and a
hot-upgrade successor rebinds the sockets its drained predecessor hands over.
The check runs before the startup work that precedes binding; a daemon that
binds the path in between is not detected. A dev-mode worktree's
task-manager socket is its own, under `ah-dev/<checkout>/`
([Local-State-Channels.md](Local-State-Channels.md) § State roots), unless
`AH_SOCKET_DIR` or `AH_HOME` places it; outside a git checkout dev mode has
no `<checkout>` and uses the per-user path. A hot-upgrade successor keeps
the task-manager socket its predecessor names, so a dev daemon of an older
build keeps a per-user socket it holds until it is restarted; an `AH_HOME`
successor handed the transition path also binds `run/task-manager/`
(AD-REQ10). A `release`
build ignores `AH_DEV_MODE`, so a release daemon started from a dev shell is
the user's own daemon and still reclaims its default paths.

## Daemon lifecycle

### On-demand spawn

The `ah acp` implementation already specifies and tests the spawn
mechanism that this design adopts wholesale
([`acp.rs:1199–1249`](../crates/ah-cli/src/acp.rs)):

```rust
unsafe { cmd.pre_exec(|| { libc::setsid(); Ok(()) }); }
cmd.envs(std::env::vars())     // forward env so PATH / agent
                               // discovery / proxies work
   .stdin(Stdio::null())
   .stdout(Stdio::null())
   .stderr(Stdio::null());
```

The new spawn path uses the same primitives. Differences:

- Subcommand becomes the hidden `ah daemon serve --daemon-child`, with
  `--pid-file <path> --control-sock <path> --task-manager-sock <path>
--acp-sock <path> --rest-port <port> --idle-timeout <secs>` as a spawner
  needs them (a single internal subcommand replaces both
  `ah acp server --daemon-child` and the foreground `ah webui`). It is the
  argv of every internal spawner, and `--daemon-child` keeps the deprecation
  banner a person running `ah daemon serve` is shown out of the daemon's log
  (AD-REQ7, operator decision of 2026-11-17).
- A daemon-mode log file (`ah_logging::get_standard_log_path_for_component("daemon")`)
  receives stderr.
- The CLI waits up to `wait_secs` (default 5s) for the PID file to
  appear and the control socket to accept a connection, then proceeds.
- A daemon that exits during initialisation, before it signals readiness,
  is respawned a bounded number of times (5), because under load that is
  usually transient. It is not respawned when the directory of its PID
  file, its home, existed when it was spawned and is gone when it has
  exited: the home was removed under it (a test ended and dropped its
  temporary home, § Test-run binding; or a person deleted it), and a
  respawn would only recreate it for a daemon nobody runs there any more.
  The discovery then fails, naming the directory
  (`ensure_daemon_does_not_respawn_into_a_removed_home` in
  `crates/ah-server/tests/readiness_handshake.rs`). The same holds when the
  home existed when the discovery began and is gone before a later attempt,
  removed between one daemon's death and the next start, in the backoff
  (AH-MEM-CAP MEM8: on nixos-ci-bare-003, 2026-11-26, such a respawn 0.3 s
  after its test removed its root rebuilt it and came up on the test's
  database path; `crates/ah-server/tests/daemon_placement.rs`).
- On Windows, `setsid()` is not available; we use the same fallback
  used today by ACP — return a clear error and require manual
  start, until a `CREATE_NEW_PROCESS_GROUP`-based equivalent lands.

#### Reaping the spawned daemon

`setsid()` gives the daemon its own session, so the launcher's terminal and
process group can no longer signal it, but it does not change the daemon's
parent: the daemon stays a child of the process that spawned it until that
process exits. On Unix a child that exits stays a zombie until its parent
waits for it. A launcher is often long-lived — an `ah claude` recorder runs
for the whole agent session and retries discovery while the daemon is
unreachable — so the rule is:

- **A process that spawns the daemon reaps it.** No start-up attempt leaves a
  zombie behind: an attempt that exits during initialisation is reaped before
  or while the launcher retries, and a daemon that starts and exits later is
  reaped when it exits. The number of unreaped children a launcher holds does
  not grow with the number of attempts it makes.
- **Reaping never ties the daemon to the launcher.** The launcher waits on a
  thread of its own, so the spawn returns at once; it never kills the daemon
  to reap it, and the launcher's own exit does not take the daemon down (the
  daemon is re-parented and keeps serving its other clients).

The detached-spawn primitive (`ah_server::spawn::spawn_detached`) enforces
both: dropping the handle it returns hands a child that is still running to
a reaper thread instead of forgetting it. A caller that needs the exit status
(a detached `ah review` checking that its run started) keeps the handle and
waits on it itself; once the handle is dropped, the reaper owns the pid and
nothing else in the process may wait for it. On Windows there is no zombie
state; dropping the handle only closes it.

This is one instance of the rule below, which holds for every helper a
long-lived `ah` process starts.

#### Reaping what a long-lived process spawns

The daemon is not the only helper an `ah` process starts and lets go. Others
outlive the call that started them by design: the session viewer runs
`sh -c <tmux switch-client …>` for the FocusDashboard key without waiting for
it, so the viewer never blocks on tmux; a VM session launcher starts an
`ah vm cleanup-watchdog` that must outlive the launch and exits once teardown
writes its cancel file; `ah desktop session remote-view start` starts a
remote-view host that a later `stop` — possibly from another process — ends
through the pids in the session's registry entry. The processes that start
them are long-lived too: the daemon, a session viewer, the desktop MCP
server, an `ah claude` recorder. Each helper such a process started and
dropped used to stay its zombie from the helper's exit until its own exit:
one per key press, per VM session, per stopped remote-view host. The rule,
for every `ah` process:

- **A process reaps every child it spawns.** A child whose exit status the
  caller needs is waited for through its handle. A child that is let go is
  spawned into, or wrapped right after the spawn in, the shared reap-on-drop
  handle (`ah_proc_contain::ReapOnDrop`; `ah_server::spawn::DetachedChild` is
  the same type); dropping that handle is how it is let go. A bare
  `std::process::Child` is never dropped unreaped, and a spawn never keeps
  only the pid.
- **Letting a child go changes nothing else about it.** Dropping the handle
  neither kills the child nor blocks the caller: a child that is still
  running is handed to a small reaper thread that waits for it. A helper
  designed to outlive its caller still does, and the caller's exit still
  re-parents it.
- **Once the handle is dropped, the reaper owns the pid.** Nothing else in the
  process may `waitpid` it, since that races the reaper and may find it
  already reaped (`ECHILD`). Code that knows the child only by pid — a
  registry entry, a pid file, a cancel sentinel — may signal it and probe it
  with `kill(pid, 0)`, never wait for it. A remote-view teardown therefore
  signals the host's recorded pids (SIGTERM, then SIGKILL) and leaves the
  reaping to the reaper of the process that started it, or to `init` once
  that process has exited; a provider that still holds its handle reaps
  through it (`stop()`).

A test proves the rule for a spawn site by starting the child through the
real code path, letting it go or tearing it down, and checking that its pid
is no longer listed as a child of the test process
(`/proc/self/task/*/children`, `ah_test_process_tree::children`) — a check
that never itself waits for the child.

### Activity and idle shutdown

The per-user daemon — `ah daemon serve --daemon-child`, the argv of the
on-demand spawn (AD-REQ7), and `ah server start --no-access-point-loop`, the
one the resident registration starts — shuts itself down
once it has been idle for `daemon.idle-timeout-secs`. That includes the
per-user daemon the VM-session path starts with `--fleet-listen`: its fleet
listener holds it up only while an executor is connected (below). Only the
full `ah server start` (without `--no-access-point-loop`), the access point a
self-hosted fleet's executors connect to, never idles out; an `--idle-timeout`
given to it is ignored with a warning.

**An enrolled daemon stays up.** While the daemon holds an **active fleet
enrollment** — at least one `source = "auto"` row in its enrollment pool
(_Automatic fleet enrollment_ below) whose connection loop is running and not
paused; connecting, connected and reconnecting all count — it never idles out.
A loop that has ended for good does not count, although its row stays: an
identity the server refused with no recovery left, or a self-enrollment the
tenant's policy withholds. Otherwise one refusal would keep the daemon up for
ever.
A **declared** enrollment (`[servers.<name>] enroll = true`,
[Self-Hosted-Fleet.md §3.2.1](Self-Hosted-Fleet.md#321-headless-enrollment-through-the-per-user-daemon))
holds the daemon up too, connected or not, while
`daemon.accept-remote-tasks` is true: this daemon is what retries it, and an
idle exit is a successful one the service manager does not restart.
That enrollment is the user's statement that work may be placed on this
machine (the "Accept remote tasks" mode, _The mode matrix_), and a daemon that
idled out would take the machine out of the user's fleet without anyone asking.
When the last active enrollment ends (`ah logout`, `ah server remote-tasks
disable`, a refusal the daemon cannot recover from), the
daemon is subject to the timer again, and the window starts in full at that
moment. _Approved by the product owner on 2026-11-04 ("Enrolled stays up"),
replacing the earlier rule that the daemon idled out after 24 h even while
enrolled._

**What counts as activity.** The daemon is idle only while **none** of the
following holds, and the timer restarts a full `daemon.idle-timeout-secs`
window when the last of them ends:

- An open connection on any of its IPC endpoints (control, task-manager, ACP),
  from accept until it closes. This covers a foreground agent reporting via
  `task_manager_sock` and the recording writes it makes.
- A REST request, from its arrival until its response body has been sent or
  dropped. A long-lived SSE subscription (the WebUI's) therefore counts for as
  long as it is open. The tray's own feed and polls do not count: the Background
  Process marks its requests as tray traffic and the daemon excludes them
  (operator, 2026-11-18). The 24 h default stays until a separate decision. A request upgraded to a WebSocket (an ACP
  connection, a session terminal, a fleet terminal relay, a noVNC view) counts
  until the WebSocket closes, not only until its `101` response.
- A session the daemon's own REST executor launched whose agent process is
  still running. A session whose process has exited, or whose owner task
  failed, does not count while it waits to be cleaned up. Those sessions end
  with the daemon (_Graceful shutdown_), so idling out under them would end
  them.
- An executor its fleet listener tracks short of `Reaped`: connected, or
  `Lost` and inside its reattach window (Executor-Enrollment.md §6.7.1). A VM
  session's in-VM executor is one, so a live VM session holds the daemon up.
  Fleet traffic never touches the IPC sockets or the REST middleware, so it
  needs this hold of its own.
- An active fleet enrollment (above).

**Tray traffic (mechanism, 2026-11-19).** The Background Process marks its
requests with the header `X-AH-Client: tray`: the activity stream
`GET /api/v1/metrics/tokens`, the feedback poll
`GET /api/v1/feedback-deliveries?channel=tray`, and the fleet popup's reads,
`GET /api/v1/fleet/balance` and its stream `GET /api/v1/fleet/events`
(_amended 2026-12-07 by agent-upgrades for FBAL-M3; the operator may
overrule_). The REST middleware that counts requests honours the tag only when
**all** of these hold: the method is `GET`, the path is exactly one of those
four (the poll only with `channel=tray`), the request is not a WebSocket
upgrade, and the value is exactly `tray`. Anything
else carrying the header, a task creation, any other read, a `POST` to a feed
path, a WebSocket, counts as an ordinary request. A header is a plain claim any
local process can make, and the design accepts that: a process that spoofs it
gets only the freedom to hold one of these read-only feeds open without keeping
the daemon awake, which is the very privilege the tray has. It cannot hide a
mutation, a session read, a launch, or a socket from the idle timer, so it
cannot make the daemon exit under work. The tag is not authentication and
grants no access. The Background Process also never starts the daemon for these
requests: it reads the PID file, connects only to a daemon that is running, and
waits when there is none (_Tier 1_); a daemon that idled out stays stopped until
something that needs it starts it.

REST counts in its own right because REST traffic never touches the IPC
sockets. A daemon that timed only its IPC accepts once removed its PID file
while a review's observers were polling its sessions over REST, so for a time a
REST-enabled daemon did not idle out at all; the rule above restores idle
shutdown without losing that guarantee.

**Timeout.** `daemon.idle-timeout-secs` ([Configuration.md](Configuration.md)),
read when the daemon starts from the host's own configuration layers (system,
user, environment), never from a workspace or repository the daemon's working
directory is in: the daemon is shared by every client on the host. Default
86 400 s (24 h), matching ACP ([`acp.rs`](../crates/ah-cli/src/acp.rs)); `0`
disables idle shutdown. The hidden `--idle-timeout <SECS>` flag of
`ah server start` overrides it for one process (`ah acp --idle-timeout`
forwards it when given; tests use it for short windows). The right _policy_
default (short timeout, infinite, or split-tier) depends on the daemon's
measured resident-set size — see _Memory footprint and idle strategy_ below.

**GUI behavior**: the Electron tray (
[Agent-Harbor-GUI.md](Agent-Harbor-GUI.md) §_Data source_) holds a
long-lived SSE subscription to the daemon. That open subscription is
activity, so the daemon stays warm as long as the GUI is open. This is the
desired interaction.

### Graceful shutdown

On `SIGTERM` / `SIGINT` (or idle-timeout expiry):

1. Stop accepting new connections.
2. Drain in-flight RPCs / SSE flushes for up to 5 seconds, mirroring
   `ah webui`'s connection-draining policy
   ([Agent-Harbor-GUI.md](Agent-Harbor-GUI.md) §_Server-side shutdown_).
3. Close active recordings cleanly: the daemon flushes any pending
   `events.ahr` blocks (the recorder format already flushes per record;
   this is belt-and-suspenders) and persists final session status to
   SQLite.
4. Unlink PID file and all owned UDSs (the existing `SocketCleanup`
   Drop guard, [`acp.rs:1190–1197`](../crates/ah-cli/src/acp.rs)).
5. Foreground agent processes are **not killed**. They keep running
   attached to the user's terminal; they will reconnect to the next
   daemon spawned for them. (See _Foreground reconnection_ below.)

The whole sequence, including the process's runtime teardown, is bounded by
a watchdog on its own OS thread (`crates/ah-cli/src/daemon/shutdown.rs`):
`AH_DAEMON_SHUTDOWN_DEADLINE_SECS`, default 15 s (the 5 s drain, the
recording uploader's 5 s flush, and slack). Each phase (`stop-accepting`,
`fleet-goodbye`, `upstream-shutdown`, `background-workers-stop`,
`recording-upload-flush`, `otel-flush` (the daemon's OpenTelemetry exporter,
bounded at 2 s; see
[OpenTelemetry-Observability-Export.md](OpenTelemetry-Observability-Export.md)),
`rest-stop`, `release-pid-file`,
`runtime-teardown`) is logged with its duration. Past the deadline the
watchdog logs the phase that stalled, removes the PID files and sockets the
daemon still owns (sockets only while the PID file still names it, since a
hot-upgrade successor may already be bound at the same paths), and exits
with status 0 when the shutdown was requested (a signal), so a restarting
supervisor does not start a second daemon, and with status 1 when a failure
caused it. The
PID file is removed before the instance lock is released, and both before
runtime teardown, so a hot-upgrade successor is never held up by a daemon
that has finished draining but not yet exited. Step 5 concerns agents launched
from a terminal; sessions the daemon launched itself through its REST
executor end with any daemon exit, graceful, watchdog-cut or forced, while
their runner is the daemon's child. On Linux with a systemd user manager the
daemon starts each runner as a transient unit of its own
([Live-Upgrades.md § Who starts the runner](Live-Upgrades.md#who-starts-the-runner)),
whose parent is the user manager, so it outlives the daemon as a terminal
launch's runner does; the next daemon does not adopt it as its own yet.
_Amendment (Agent Session Supervision M4, 2026-12-03)._ The ACP adapters an access point started
(`ah server start` without `--no-access-point-loop`) end with it too: their
process groups are retired as soon as the stop is requested, concurrently with
the steps above, and a group watchdog retires them if the process is killed or
cut short ([ACP.md § Adapter Process Lifetime](ACP.md#adapter-process-lifetime)).
A hot upgrade hands the successor no adapter; the predecessor retires its own.

### Descriptor limit at startup

The daemon holds a descriptor for each SQLite connection (two while the WAL is
open) and for each socket, so a low open-file limit ends it. A macOS login
starts it with a soft `RLIMIT_NOFILE` of 256, and on 2026-11-08 a daemon at
that limit stopped accepting IPC connections with `Too many open files` and
could not write its own log.

- At startup, before it opens any descriptor, the daemon raises the soft limit
  to the hard limit, capped at `OPEN_MAX` (10240) on macOS and at 2^20 elsewhere
  so an unlimited hard limit does not become an unlimited soft limit inherited by
  its children, and logs the limit before and after. A failed raise is logged and the daemon runs at the limit
  it was given.
- The ten opens of the daemon's own database inside `run_unified_server_inner`
  use a bounded pool (four connections), not the library default of ten. The
  daemon's other opens of the same file, in the account-limits workers, keep
  the default and are a known gap. Sharing one pool across all the opens is the
  further step.

Implemented in `crates/ah-cli/src/daemon/nofile.rs` and the daemon's database
opens in `crates/ah-cli/src/daemon/runtime.rs`. Issue
`2026-11-07-a-launch-waits-on-daemon-sqlite-for-the-notification-store` records
the evidence.

### Test-run binding

A daemon started on demand is detached and, by default, effectively never
idles out, so a daemon a **test** caused outlives the test unless something
stops it. Harness `Drop`s and watchdogs stop some of them; none of them runs
when the test run itself is killed (a session's command timeout, the OOM
killer), and a test whose harness has no such hook stops nothing. On
2026-11-05 a shared host had 133 debug daemons, each hours older than its
test, polling the host's ZFS until it melted
(`issues/2026-11-05-leaked-test-daemons-poll-host-zfs-and-melt-the-host.org`).
So the daemon binds itself to its test run
(`crates/ah-cli/src/daemon/test_run_binding.rs`), independent of any harness:

- **Owner.** `scripts/run-test-suite.sh` exports its own identity:
  `AH_TEST_SUITE_RUN_ID`, `AH_TEST_SUITE_OWNER_PID` and
  `AH_TEST_SUITE_OWNER_START_TIME` (on Linux the kernel start time in clock
  ticks, field 22 of `/proc/<pid>/stat`; without `/proc`, as on macOS, the
  start second as `LC_ALL=C TZ=UTC0 ps -o lstart=` prints it followed by a
  space and `UTC`, e.g. `Tue Nov  3 09:14:05 2026 UTC`). Every test
  process inherits it, and the spawner passes it on to the daemon (its
  environment sanitization strips only recorder-scoped variables). A daemon
  whose environment holds a well-formed owner pid and start time polls that
  process once a second and shuts down once it is gone, is a zombie, or its
  pid names a process with another start time. Nothing in the suite has to run
  for this, so it holds when the suite is `SIGKILL`ed. Without `/proc` the
  daemon parses the recorded value into seconds since the epoch and compares
  it with the owner's kernel start second (`proc_pidinfo`'s
  `pbi_start_tvsec`, the value `ps` formats). The C locale and UTC make the
  spelling independent of the locale and time zone of whichever process reads
  it, and the trailing `UTC` marker tells it from the local-time `lstart` that suites
  recorded before 2026-11-05. Both sides are whole seconds, so only a pid
  reused within the second the suite started goes unnoticed. A value without
  the marker, or a start the daemon cannot read, falls back to the pid's
  existence alone: a reused pid then keeps a daemon alive longer, never ends
  one wrongly.
- **Home.** Under the test harness only (`NEXTEST` or `AH_TEST_HARNESS` in
  the environment, `ah_domain_types::test_harness::under_test_harness`), the
  daemon also polls its `AH_HOME` and the directory holding its PID file, and
  shuts down once one of them, having existed, is removed. A test that ends
  normally drops its temporary home, and its daemon goes with it while the
  suite runs on. A directory is watched only from the first poll that finds
  it, so a daemon that creates its home is not taken for one whose home went
  away. A directory found again with another identity (device and inode, on
  Unix) was removed and created again between two polls, and counts as
  removed: a daemon that keeps writing into its home re-creates it within the
  poll interval, and on 2026-12-03 ten test daemons outlived their tests by
  17 hours that way
  (`issues/2026-12-03-test-daemons-signed-in-to-the-production-hub-through-the-hosts-managed-config-security.org`).

The shutdown is the graceful one above, entered as if a signal had arrived
(its reason is logged as `test-run owner gone` or `test home removed`). The
watch is armed at the start of the daemon's run, before its slow startup steps;
a daemon that has still not shut down 30 seconds after the release (one stuck
in its startup, before it awaits its shutdown arm) ends with `_exit`. Without
the owner variables and outside the test harness nothing is watched: a
production daemon's lifetime is unchanged.

**Never the primary's state or log.** A daemon under the test harness
(`NEXTEST`, `AH_TEST_HARNESS`, or a non-empty `AH_TEST_SUITE_RUN_ID`)
refuses to start, with an error that names the path and this rule, when one
of its state directories (the state base `ah_state_base_dir`, the directory
of `Database::default_daemon_path`, the PID file's directory) is the user's
own state directory or lies inside it other than in a dev-mode worktree
namespace (`{dirname}-{8 hex}`), or when its log file lies directly in the
user's own log directory, where the user's daemon writes `daemon.log`
(`ah_server::primary_state_guard`). The user's locations are the product's
own resolvers asked with the process's `HOME` (`APPDATA`/`LOCALAPPDATA` on
Windows) and without the `XDG_*` variables, which `run-test-suite.sh` points
at its run's own directories: Linux `~/.local/state/agent-harbor` and
`~/.local/share/agent-harbor` (also the log directory), macOS
`~/Library/Application Support/agent-harbor` and `~/Library/Logs`. The check
runs in `ah server start` / `ah daemon serve` before the log or the database
is opened, and in the spawner before it opens a `--log-file` as the
daemon's stderr. Outside the test harness an explicit `--log-file` or
`AH_HOME` is honoured as before. A test daemon given only an `AH_HOME` of its
own passes: the daemon an `ah` command auto-starts logs to
`$AH_HOME/daemon.log`
([Logging-Guidelines.md § Daemon log location](Logging-Guidelines.md#daemon-log-location)).

**Never the real user's locations, namespaced or not.** The worktree-namespace
exemption above holds only for a `HOME` that is not the real user's. Under the
test harness a daemon also refuses to start when one of its state directories,
its log file or the directory of the user configuration file it reads lies at
or below one of the **real user's** own locations: the same resolvers asked
with the real user's home instead of `HOME` (Linux also
`~/.config/agent-harbor`, the default configuration directory), in a
`{dirname}-{8 hex}` namespace or not. A namespace of the user's state root is
not isolation from the user: the daemon reads the user's configuration beside
it and connects to the `[servers.*]` it names, and on 2026-11-19 a test daemon
in one replicated test sessions to the developer's hub (issue of
2026-11-20, resolved).
A test process gets no default state root at all
([Local-State-Channels.md § Test processes](Local-State-Channels.md#test-processes),
DBISO-REQ4). The real user is never `HOME`, which a test may point anywhere:
it is `ah_core::resolve_real_user_home` (the passwd entry, or the
`_AH_TEST_HOME` stand-in a test supplies) and always the OS account's own home,
which no variable moves. Outside the test harness the dev-mode namespace works
as before.

**A task window under the test harness gets the test's `HOME`.** A local
task manager sets the `HOME` of each task window it opens
(`GenericLocalTaskManager::build_pane_env_vars`). Outside the test harness
that is the real user's home (the passwd entry, or `HOME` when there is
none), so an agent launched from a sandboxed dashboard still finds the
user's credentials. Under the test harness (the same markers as above,
`ah_domain_types::test_harness::under_test_run_with`) it is the task
manager's own `HOME`, and when that is unset or empty the window is not
opened. The window runs `ah agent start`, which drops `AH_HOME` and
`AH_DAEMON_*`, so a daemon started from it resolves its state from the
window's `HOME`. With the real home that daemon ran in the developer's state
root with the developer's configuration (issue of 2026-11-20, resolved), and
the rule above now refuses it. The window is refused rather than opened
without `HOME`, because it would then inherit the multiplexer server's
`HOME`, which may be the real user's.

Three rules keep the binding effective. A test that scrubs its child's
environment of `AH_*` variables keeps `AH_TEST_SUITE_*`. And a daemon of the
run that is still running when the suite command ends outlived its test while
its home stayed: `scripts/check-test-daemons.sh`, run by `run-test-suite.sh`
before its process cleanup, finds such daemons by this run's
`AH_TEST_SUITE_RUN_ID` (never by path) in `/proc/<pid>/environ`, or, without
`/proc` (macOS), as a whole `AH_TEST_SUITE_RUN_ID=<id>` token of the
environment `ps -E -ww -o command=` prints (`AH_TEST_DAEMON_GUARD_FORCE_PS=1`
selects that path where `/proc` exists, for its tests). It waits a
grace period (`AH_TEST_DAEMON_GRACE_SECONDS`, default 35: long enough for a daemon
released just before the suite ended to finish its shutdown or `_exit`), prints each
survivor (pid, start, test, `AH_HOME`, command line), stops it, and fails the
run even when every test passed. A daemon of the run found on the user's own
state or log (its `AH_HOME`; without `AH_HOME` outside dev mode, the default
its own `HOME`, `XDG_STATE_HOME`, `XDG_DATA_HOME` and `AH_DAEMON_DB_PATH`
resolve; or a log file in the user's log directory) fails the run too, even if it has ended by the end
of the grace period: the check that the daemon's own refusal held. So does
one on the real user's locations, namespaced or not (its `AH_HOME` or log
file in one of them, or, without `AH_HOME` in dev mode or not, its default
state, data or configuration directory), the real homes being the guard's
`_AH_TEST_HOME` and the account's own home from the user database. Before
2026-11-05 the guard read `/proc` only and passed silently on macOS.
Separately, a daemon under the test harness
runs no host-wide ZFS pass unless its test asks for one
([FS-Snapshots-Overview.md § Tests never reach a real dataset](FS-Snapshots/FS-Snapshots-Overview.md#tests-never-reach-a-real-dataset)).

## Foreground agents and the executor-enrollment analogy

### The two-process model

The central architectural insight: a foreground agent is to the local
daemon what an enrolled executor is to a remote server.

| Concept                                    | Remote (`ah executor enroll`)                                                | Local (under auto-daemonization)                                                                                                       |
| ------------------------------------------ | ---------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------- |
| Long-lived coordinator                     | `ah serve` on a remote host                                                  | `ah server` on the user's machine                                                                                                      |
| Foreground worker                          | Executor process; runs jobs the server dispatches                            | Foreground agent (`ah claude`, `ah codex`, …) running in the user's terminal                                                           |
| Coordinator → worker control               | QUIC streams ([Multi-OS Testing](Multi-OS-Testing.md) §_Connectivity Layer_) | `TaskManagerMessage::InjectInput`, `Signal`, … (already in [`task_manager_wire.rs:23–47`](../crates/ah-core/src/task_manager_wire.rs)) |
| Worker → coordinator events                | Heartbeats + RPC ([Executor-Enrollment.md](Executor-Enrollment.md))          | `TaskManagerMessage::SessionEvent` / `PtyData` / `PtyResize` / `ExitStatus`                                                            |
| Worker keeps host's environment            | Yes, the executor inherits the host's PATH/env                               | Yes, the agent inherits the terminal's PATH/env                                                                                        |
| Coordinator is short-lived without workers | Server stays up serving REST                                                 | Daemon stays up; idles out after timeout unless enrolled                                                                               |

The coordinator → worker direction is a session's interactive input, so only
the session's own recorder may carry it. No socket a recorder registers on is
proof of that: every agent is handed one (the daemon's `task_manager_sock`, the
REST executor's private `tm-*.sock`, or the local task manager's socket — it
streams its own events and subscribes to prompts through it). Nor is anything
on disk: a dynamic-posture Linux sandbox may write wherever the user may
([Local-Sandboxing-on-Linux.md](Sandboxing/Local-Sandboxing-on-Linux.md)
§5.4.1). Every listener therefore applies one rule to a recorder's control
connection (`RegisterRecorderControl`) and answers with `RecorderControlVerdict`
before any other frame:

- **Only an unsandboxed process may register.** The listener asks the kernel
  who connected, never the peer. On Linux the peer must run as the listener's
  user in the listener's own PID namespace: every Agent Harbor sandbox runs its
  workload in a new user and PID namespace, which a process cannot leave. The
  peer's pid comes from `SO_PEERCRED` and its namespace nesting from
  `/proc/<pid>/status` (`NSpid`), read through a pidfd taken at accept and
  counted only if that process is still alive afterwards. On macOS the peer
  must run as the listener's user under no Seatbelt profile. A recorder always
  runs outside its agent's sandbox (it starts the sandbox), so it qualifies; a
  sandboxed agent never does, whatever session it names or bytes it presents.
- **A live registration is replaced only by itself.** The registration carries
  a capability — 256 random bits minted inside the recorder process — which the
  listener keeps only as a digest, in memory. While a session's recorder is
  connected, a registration with another capability is refused; the same
  capability reconnecting replaces it. A refused recorder retries with backoff.
- **A raw session-id opener is an event producer**, never a recorder.

The rule runs the other way too. A sandboxed agent can bind a socket wherever
its sandbox lets it write, so a client that sends a listener secrets or output,
or acts on its answers, first asks the kernel who is listening: for a connected
socket `SO_PEERCRED` and `SO_PEERPIDFD` name the process that called
`listen(2)`. The recorder's control connection, the structured-prompt
subscription, the CLI's daemon control connection and `ah session
attach`/`view` connect only to a listener that runs as their user and in no
sandbox nested below them (on Linux: the same test as above when the
listener's pid is visible; a listener whose pid is not visible runs in an
enclosing PID namespace, which is how a sandboxed client sees the daemon that
runs its sandbox). Anything else gets a closed connection and nothing more. On
top of that, the directory of every Agent Harbor socket an agent is handed is
read-only inside its sandbox, in every posture, so it cannot bind a listener in
the socket's place
([Local-Sandboxing-on-Linux.md](Sandboxing/Local-Sandboxing-on-Linux.md)
§5.4.1).

A recorder's follower socket (the session socket, `AH_CMDTRACE_SESSION_SOCKET`)
applies the first rule to every connection: only one the kernel attests
unsandboxed may follow the output or send `InjectInput`, `Signal`, `PtyResize`
and `DeliverQuestionAnswer`; any other is closed when it is accepted, before a
frame. A recording nested in a sandboxed session only probes that the socket
is served, which such a connection still answers.
On macOS the kernel answers for the last process that used the peer's end of
a connection, so Agent Harbor's clients open these sockets close-on-exec and
never pass a connection on to another process.

The recorder attests a connection when it accepts it, and on macOS the kernel
reports a peer's pid only while the peer is connected (`LOCAL_PEEREPID` fails
with `ENOTCONN` once it has closed). So a command-only client, one that
connects to send such frames and go, keeps the connection until the recorder
has answered for them: after its frames it sends `SessionControlAckRequest(id)`
and reads, discarding any output, until `SessionControlAck` with that id. The
answer is _applied_ (every frame since its previous request reached the
session) or _not applied_ (a frame was not, with the reason); a recorder that
predates the rule above for following also answers _refused_ (the connection
may not steer; its frames were dropped). A connection that cannot be attested
is closed at accept, so its client reads the end of the connection without an
answer: holding the connection is what lets an unsandboxed client be attested,
not a way around the attestation. The recorder sends the answer only to the connection that asked,
and only when asked, so a follower that predates it never receives it.
A recorder that predates the request cannot decode it. The PTY recorder then
closes the connection, having obeyed the frames, and the passthrough recorder
ignores it; the client sends a `PassthroughPing` just
before the request, so that recorder's pong without an answer ends the wait.
Every wait is bounded (5 s); a command nothing answered for (a connection
closed at accept among them) is reported as unconfirmed, a refused one as an
error.

Terminal frames (`PtyData`, `PtyResize`, `PtyExit`) reach a session's followers
only from its authorised control connection, never from an event producer's
connection. After a daemon restart the recorder reconnects, announces with
`BacklogFloor` the PTY byte offset its stream resumes at, resends its most
recent output so followers lose nothing between the recording and the live
stream, and delivers an `ExitStatus` it could not send while disconnected.

What the rule does not cover: processes running unsandboxed as the same user —
an agent launched with `--no-sandbox`, or one started on the host by some
service a sandbox can still reach (every posture hides the host's session bus
and runtime directory, §5.4.1) — hold the user's own authority. They can
already `ah session prompt` any session, read every recording and debug the
recorder; the rule does not separate them from the user. On Windows a
named-pipe peer cannot be attested yet, so the listener accepts it there.

The wire format already exists. ACP's "TaskManager Event Pipeline"
([ACP.md](ACP.md):101–148) describes exactly this flow for ACP-aware
agents: `--task-manager-socket <path>` plumbs a UDS through to the
agent, and the recorder/agent emits `TaskManagerMessage::SessionEvent`
records. The new design generalizes this from "ACP agents only" to
**"every foreground agent reports this way"**.

### Spawning model

Two valid topologies; both supported.

**(a) CLI-spawned, daemon-attached (recommended for terminal use):**

1. User types `ah claude "fix the failing test"` in their shell.
2. The CLI ensures the daemon is up (discovery + on-demand spawn).
3. The CLI registers a new session with the daemon over
   `control_sock` and receives a `task_manager_sock` path + session
   ID.
4. The CLI execs the agent in-process (multiplexer pane in the
   user's tty), passing `--task-manager-socket <path>
--session-id <id>`. The agent inherits the terminal env.
5. The agent's recorder streams events to the daemon over the
   task-manager socket as they happen.
6. The daemon writes `events.ahr`, updates SQLite, and (for each
   connected server) registers the session there and streams its events
   upstream, whenever that server's connection is live
   (AD-REQ1, AD-REQ4; § AHR streaming upstream).
7. When the agent exits, the recorder closes its socket; the daemon
   marks the session `succeeded`/`failed` and (if applicable) flushes
   the upstream stream.

This preserves the "agents run in the foreground of the terminal that
launched them" expectation. The daemon is **invisible** to the user
during normal terminal use; it is just where bookkeeping happens.

A **supervised** launch does not take steps 3 and 4: the CLI asks the daemon
to launch the session, and the daemon commits the launch obligation, starts
and owns the session's runner, and answers once the agent is live; the CLI
then becomes the session's viewer through the handle in the daemon's reply
(`ah session attach --launched <id>`). The request is the control RPC's
`LaunchSupervisedSession`; any process of the user may send it, and a
sub-session's agent under its parent's authority. A daemon too old to serve
it is replaced through the discovery and on-demand spawn below; when it
cannot be, the CLI refuses the supervised launch and never falls back to an
unsupervised one
([Agent-Session-Supervision.md §3.2](Agent-Session-Supervision.md#32-the-daemon-launches-supervised-sessions),
operator decisions 2026-11-25 and 2026-11-26;
[Live-Upgrades.md § Who starts the runner](Live-Upgrades.md#who-starts-the-runner)).
The discovery and on-demand spawn below are how it reaches the daemon.
_Amendment (Agent Session Supervision M4 P3, 2026-11-25; the request,
callers, handle and older-daemon behaviour recorded from the operator
decision of 2026-11-26, M4 P3b)._

**(b) Daemon-spawned (for WebUI/GUI-initiated tasks):**

When the user creates a task from the WebUI, there is no inheriting
terminal. The daemon spawns the agent itself using the same
recording infrastructure as `ah agent record`: the recorder
allocates a PTY pair via `portable_pty::native_pty_system().openpty(...)`
([`crates/ah-recorder/src/pty.rs:116–126`](../crates/ah-recorder/src/pty.rs))
and runs the agent attached to the slave side. The agent therefore
has a real TTY, isatty() returns true, line discipline and signal
delivery work normally — it runs "as if" in a terminal even though
no user terminal is involved. The daemon owns the master fd and
streams output through the same `TaskManagerMessage::PtyData` /
`PtyResize` path that recorders use in case (a). No multiplexer is
needed in this mode; followers (e.g. the WebUI's terminal panel,
later attachments via `ah show-sandbox-execution`) connect to the
daemon's session socket and replay the live stream + backlog as
described in [ACP.md](ACP.md) §_Command Execution & Terminals_ and
[Command-Execution-Tracing.md](Command-Execution-Tracing.md).

### Foreground reconnection (daemon restart)

If the daemon idle-times-out or is killed while a foreground agent is
still running, the recorder's UDS connection closes. The recorder
falls back to writing the AHR file locally (it already opens a local
file per its existing contract — see
[ah-agent-record.md](ah-agent-record.md)), and on its next event
attempts to reconnect to `task_manager_sock`. The act of reconnecting
spawns a fresh daemon (per _Discovery sequence_), which adopts the
session by reading SQLite + the partial `events.ahr` and resumes
event aggregation. No agent state is lost: the new daemon accepts the
recorder's events after the `last_event_seq` its registration claims,
not after the number of records in `events.ahr`, which also holds
records the daemon wrote itself. (Implementation: extend
the recorder's existing socket-write code with a connect-retry loop
and an idempotent `RegisterSession` opening message.)

**Delivery acknowledgements.** The claim is only as good as what the
recorder knows was written. A recorder that counted an event as
delivered once it was flushed into the socket lost every event the
daemon had read but not yet written when it died; on 2026-12-03 that
was tens of millions of events per long session on five hosts (issue
`2026-12-03-live-sessions-lose-structured-events-while-the-daemon-rebuilds-their-index-data-loss`).
So the daemon acknowledges what it wrote:

1. Right after registering, the recorder's event producer
   (`DaemonSessionClient`) sends a request: a `SessionEventSeq` frame
   numbered 0 whose body is a marker no `SessionEvent` decodes as. A
   daemon that predates acknowledgements drops it, as it drops every
   frame numbered 0, and never answers.
2. A daemon that serves acknowledgements answers on that connection
   only, with `EventsAcknowledged { last_written_seq }`: at once with its
   cursor for the session, and then whenever the highest number it has
   written rises. "Written" means appended to the session's `events.ahr`
   and flushed to the file (`AhrEventWriterRegistry::append_event`
   returned). An acknowledgement covers every number at or below it, so
   when a write fails the daemon closes that producer's connection and
   moves the session's cursor back to the last number written, and the
   producer sends the rest again.
3. The producer keeps every frame it wrote until an acknowledgement
   covers it, and after a reconnect sends the kept frames again, first,
   with a registration that claims the last acknowledged number. It
   keeps at most 64 MiB of encoded frames, written or still queued;
   past that it gives the oldest up, counts them (written and not
   acknowledged, or never written), says so, and claims past them. A
   slow daemon delays delivery; only the bound loses events, and every
   loss is counted.
4. No frame counts as delivered without an acknowledgement, however
   long the daemon takes to answer. A daemon too busy to answer within
   seconds cannot be told from one that predates acknowledgements, and
   counting a flushed frame as delivered after 2 s of silence lost every
   event such a daemon read and never wrote (hub-perf, 2026-12-06: a
   recorder claimed 58.3M events whose recording held 19.1M). Against a
   daemon that never answers, the kept frames are given up only by the
   bound. Closing, the producer waits for acknowledgements within its
   close budget only on a connection that has answered or is within 2 s
   of registering; a connection silent for longer is closed with its
   frames written and unconfirmed, and the count of them is logged. A
   producer that predates acknowledgements never sends the request and
   receives nothing.
5. A registration that claims more events than the recording holds is
   warned once, naming what tells the lost frames' cause apart: the
   handshake (`RegisterRunner` with its protocol version, or the older
   `RegisterSession`), whether the connection's first frame asks for
   acknowledgements (`unknown` when none comes within 5 s or the
   connection ends first), and the producer's executable when it is a Nix
   store path.

**At least once.** With acknowledgements, an event reaches
`events.ahr` at least once. An event written and not yet acknowledged
when the daemon died is written again by the daemon that takes over, so
the recording can hold such an event twice, never more than that per
death, and the repeat stays within the frames written after the last
acknowledgement (in practice the few written in the last milliseconds).
Readers of `events.ahr` take a repeated event as they take any other.
The upload to a hub is numbered by the producer's sequence, and a number
the hub already acknowledged is not uploaded again. Exactly once would
need the producer's number in the AHR record itself, which is a format
change left for later. Durability is the file's: an event in
`events.ahr` survives the daemon's death, and a host crash is out of
scope, as it was before.

**Registration does not stall the daemon.** The first registration of a
session in a daemon's life counts the agent events of its `events.ahr`
to seed the recordings index. That reads the whole file (about a minute
for a recording of a few GB), so it runs on the blocking pool, without
the cursor lock every session's frames take; so does every event write,
which takes the session's `events.ahr.lock` and may wait on a rebuild or
an upload route that holds it.

**Adoption.** A starting daemon cannot tell a session whose recorder
died with its predecessor from one whose recorder is alive and about to
reconnect, so it decides in this order:

1. Before it publishes its REST endpoint it stops the persisted
   `running` rows a previous daemon left, except those whose local
   `events.ahr` still awaits its recorder: its latest status is not
   terminal and no agent exit (`ExitStatus`, `PtyExit`) is recorded
   after it. Those are left to step 2. A direct session (another
   machine registered it and uploads its recording) is never stopped by
   the start: its row stays `running`, with no end. It has no recorder
   here, and steps 2 and 3 never decide it. Its origin decides how it
   stands: the origin's daemon registers it again on its new connection
   (§ AHR streaming upstream, step 0), with the status it has there, so a
   session that ended while this server was down reads as ended from
   that registration on. A session whose origin never comes back stays
   `running` here, as it does when its origin goes away while this
   server runs.

   Step 1 reads each recording from its end, newest block first
   (`specs/ah-agent-record.md` § 5.1.4). It stops at the first status it
   finds, noting any agent exit recorded after it: an exit alone settles
   that the recording does not await its recorder, and the status before
   it says whether step 2 interrupts the session. The start reads at most 4 MiB of each recording
   and decodes at most 16 MiB of it, so the time to its REST endpoint does
   not grow with the size of the recordings it judges. A recording whose
   latest status or exit lies further back than that, or whose blocks it
   cannot walk back, is left undecided: its row stays `running`, as one
   that awaits its recorder does, and step 2 decides it after its grace
   from the whole recording. If the whole recording shows that it does not
   await its recorder, step 2 does what step 1 would have done: it
   interrupts the row and, unless the recording records its agent's exit
   or a terminal status, marks the interruption in the recording as the
   start's own. Otherwise step 2 treats the session as it treats every
   session that awaits its recorder.

   _Approved 2026-12-16 by ZK (daemon start reads recordings from the end)._

   Step 1 judges only what a previous run left (G7, 2026-12-04):
   - A row that started after this start's reconciliation began is left
     `running`. It is a session launched while the daemon was starting,
     not one a previous daemon left.
   - A row whose agent process lives (`pid_agent` names a live process
     that started no earlier than 120 s before the row) is left
     `running`, as one whose runner lives is.
   - No end it writes precedes the row's start. The store writes the
     row's start in place of any earlier end, whoever publishes it.
   - Before judging, it undoes what an earlier start got wrong. An
     `interrupted` row whose end precedes its start becomes `running` with
     no end, and is judged again. An `interrupted` row whose runner or
     agent lives becomes `running` with no end.
   - The sessions it interrupts are marked in their recordings as the
     start's own interruption, before the daemon accepts a recorder: the
     `daemon_restart_stopped` orchestration event, then `interrupted`. A
     session with no recording yet gets one holding these two events.
     A session whose recording records its agent's exit or a terminal
     status is left unmarked, and so is one whose recording already ends
     in `interrupted`: it keeps the mark it has, or its lack of one. So a recorder that registers later for any
     session step 1 interrupted adopts it by step 3.

   _Amended 2026-12-04 (G7, issue
   `2026-12-04-the-start-up-reconciliation-interrupts-a-session-started-after-it-began`):
   on high-mem-server the reconciliation began at 09:19:19Z and
   interrupted a session started at 09:19:57Z, writing an end before its
   start. The session had no runner reference, recording or agent pid
   yet, so nothing spared it. Step 1 wrote no mark, so its returning
   recorder could not revive it, and it read `interrupted` while its
   agent ran on._

   _Amended 2026-11-27 (operator decision of 2026-11-26, relayed by
   agent-upgrades: "KEEP live direct sessions running across a hub
   restart ('Keep them running'). A hub restart no longer stops them;
   they keep working, reconnect and re-register when the hub is back.";
   issue
   `2026-11-27-a-hub-restart-interrupts-every-live-direct-session-until-its-origin-registers-it-again`):
   until then the start stopped (from NI-OD5, interrupted) every direct
   session and relied on its origin to register it `running` again. A
   live session read `interrupted` on the hub until its origin got
   through, which on a slow hub took hours (issue
   `2026-11-26-live-sessions-sorted-after-a-timed-out-upload-are-never-registered-with-the-hub`),
   and work placed on it in that time failed._

2. The recording aggregator waits a startup grace of 12 s, which covers
   the recorder control link's reconnect backoff (at most 5 s) twice.
   A session with a connected recorder at the end of the grace is
   spared. Its recorder's event producer counts as connected, and so
   does its control link (`RegisterRecorderControl`). An idle session's
   event producer reconnects only with its next event, but its control
   link reconnects within seconds. Every other session awaiting its
   recorder is stopped, in its row (`ended_at` set) and in its
   recording. Before the `stopped` status event the daemon writes an
   orchestration event of kind `daemon_restart_stopped`, which marks
   the stop as the start's own. A session whose agent's exit is
   recorded is stopped without the mark. A session whose recording
   already ends in `interrupted` (an earlier start's, step 1's, or the
   disconnect marker's) is not interrupted again: nothing is written to
   its recording, and only a row of it that still reads `running` is
   interrupted.

   _Approved 2026-12-16 by ZK (daemon start reads recordings from the end)._

   _Proposed amendment 2026-11-30 (issue
   `2026-11-29-a-session-launched-while-the-daemon-starts-is-marked-interrupted-by-the-startup-grace-even-after-it-failed`):
   the sessions "awaiting their recorder" are those whose recordings
   the start found before it served anything: before its REST API
   answers and before it accepts a recorder. The REST API answers
   seconds before the recording aggregator is built on a slow host, and
   a session launched in between (a task posted as soon as `/healthz`
   answers) is not left over from a previous run: the grace does not
   judge it._

3. A recorder that registers later (either connection) for a session
   whose latest status is such a marked stop adopts it. The daemon
   records a `running` status event and sets the row `running` with no
   `ended_at`. A session the disconnect marker interrupted while the
   daemon ran is adopted the same way when its recorder registers
   again: the recorder's return shows that its execution was not lost.
   It stays as it ended when its agent's exit is recorded or its row
   holds an operator's stop. A session that ended any other way stays
   as it ended: by its own terminal status or by its agent's exit. A
   recording written before the mark existed reads as ended by its
   `stopped`.

   _Amended 2026-12-08 (agent-upgrades' G7, with hub-perf's f1; red test
   by needs-input): a recorder whose connections closed for longer than
   the marker's grace while its process lived left its session
   `interrupted` for good when it came back, and its daemon registered
   it with the hub as interrupted and ended, so the hub's running list
   dropped a live session (home-pc, llm-ha, 2026-12-07)._

A session whose own runner lives is spared by steps 1 and 2. The
activation store's `Runner` live reference
(`live-references/runner-<session-id>-<pid>.json`) names the runner's
pid and, in its `session_id` metadata, its session. Step 1 leaves the
row of such a session `running`. Step 2 leaves the session running past
the grace, as it does one whose recorded recorder process lives
(`recorder-process.json`), and stops it once that process is gone
without a recorder having reconnected. A reference whose runner is gone
spares nothing: its pid is dead or a zombie, or the pid belongs to a process
whose start time differs from the one the reference records
(Live-Upgrades.md § Defects, "Stale runner references"). A live runner
spares only its own session; a runner reference that names no session
spares none. The
sessions step 2 leaves running count as live for the task manager's
removal of the worktrees a previous daemon owed
(Git-Based-Snapshots.md § Cleanup). A hot-upgrade successor
(`--upgrade-from`) runs neither step: the hand-over adopts its
predecessor's sessions.

_Amended 2026-11-05 (issue
`2026-11-05-a-daemon-started-while-any-runner-lives-never-stops-the-sessions-its-predecessor-left-so-the-hub-keeps-them-running`):
a start skipped steps 1 and 2 for every session while any runner lived.
After a crash the relaunched runners start the daemon, so the sessions
that died stayed `running`, in the daemon and on the hub._

The disconnect marker is owed when the session's _last_ recorder
connection closes, whichever of the two registered last. A daemon whose
shutdown has begun owes none, unless the session's agent exit is recorded.
A session with a recorded exit has ended, so its marker is still written:
a hot-upgrade successor runs no startup reconciliation and would leave it
`running`. Any other recorder that loses its connection then loses it
because the daemon goes away, not because its session ended.

The next daemon decides about such a session. A daemon starting outside a
hand-over decides by steps 1 to 3, which mark its stop so the returning
recorder adopts it. A hot-upgrade successor leaves it `running` until its
recorder registers again or a later daemon start reconciles it.

The daemon flags its aggregator when the shutdown sequence starts, and
also when an embedding process drops the daemon without running the
sequence. A marker scheduled before that point and due after it follows
the same rule.

_Amended 2026-11-05 (issue
`2026-11-04-a-returning-recorder-no-longer-gets-its-session-adopted-back-to-running`):
a daemon whose shutdown ran longer than the 2 s marker grace stopped its
own live sessions on the way out, and the successor then could not adopt
them._

### Event writer lifetime

The daemon's recording aggregator and the REST server write a session's
`events.ahr` through a per-process registry of open writers
(`AhrEventWriterRegistry`, `crates/ah-rest-server/src/ahr_events.rs`). A
cached writer holds one open descriptor on the session's `events.ahr`, so the
registry bounds how many it keeps — a daemon or hub runs for weeks and serves
thousands of sessions:

- **Finalized at the end of a session.** A session's writer is flushed and
  closed when its recording is finalized
  (`POST /api/v1/sessions/{id}/recording/finalize`), when the session records
  a terminal status (`SessionStatus::is_terminal`: `stopped`, `completed`,
  `failed`, `cancelled`, `finished`, `reclaimed`), when a
  direct session is re-registered with a terminal status, and when a
  recorder's `task_manager_sock` connection closes (and again after the
  disconnect marker of a recorder that left without a terminal status).
- **Bounded.** A registry keeps at most **64** writers open
  (`MAX_CACHED_WRITERS`). Opening one more first evicts the least recently
  used writers until the cache is under the cap, so a session that never
  reaches any of the ends above (abandoned, or its terminal status lost)
  still releases its descriptor. A writer is evicted only while its session's
  events lock can be taken without waiting, and it is flushed under that lock
  before it is closed, so eviction loses no record and never interleaves with
  another writer's append; a writer whose session is mid-write is skipped,
  and the cache may exceed the cap briefly only when every older writer is
  busy.
- **Reopened on demand.** Closing a writer seals nothing. A later event for
  the session — a post-completion status transition, a recorder reconnecting
  (§ Foreground reconnection), an upload after an eviction — reopens
  `events.ahr` in append mode, which recovers the block tail and appends
  after the records already there. Recovering the tail reads the whole
  recording, minutes for one of hundreds of MB, so it runs outside the
  registry's lock, under its session's events lock alone: a reopen delays
  only its own session's writes. An upload's writes, the events-lock wait
  included, run on the blocking pool, never on the server's async workers.

  Why: on the fleet hub a reopen of a 480 MB recording ran under the
  registry's one lock on an async worker, every other upload then blocked
  another worker on that lock, and with all four workers blocked the hub
  answered nothing, registration and authentication included, for 85-98 s
  every few minutes (2026-11-20).

### Terminal backlog

The daemon keeps each live session's recent terminal frames in memory
(`TaskSocketHub`, `crates/ah-rest-server/src/task_socket.rs`) so a follower
that attaches late is served them before the live stream: at most 1,024
frames and 4 MiB per session, oldest evicted first. Once a session fills
the backlog, every new frame evicts one: that is the backlog's steady state,
not a fault. The hub counts every evicted frame (`evicted_frames`) and every
session that has ever evicted (`sessions_with_eviction`, once per session),
and logs a session's first eviction once at `DEBUG`; it never logs per
evicted frame.

## Detached agent launches for agent callers

[status:proposed]

Every command that launches an agent — `ah claude`, `ah codex`, `ah goose`,
`ah grok`, `ah opencode`, `ah agy`, plus `ah task`, `ah implement`, `ah spec`,
`ah plan`, `ah research` and `ah review` — runs that agent in the foreground of
the invoking process and returns when it exits. That is right for a person at a
terminal and wrong for an agent caller, which wants to start work, receive
coordinates, and keep its own turn free.

**Most of this already exists.** The REST API has the endpoints to power these
commands — `POST /api/v1/sessions` creates one, and `GET /api/v1/sessions/{id}`
plus `logs`, `prompt`, `stop`, `files`, `diff` drive it afterwards — and the
CLI→REST translation layer is implemented and in use
([`crates/ah-cli/src/rest_cli.rs`](../crates/ah-cli/src/rest_cli.rs), whose
`RestClient` already backs commands such as `ah branch diff` and every
`ah session` subcommand).

The new case is narrow: translate the **session-spawning** commands to REST calls
against the **local, auto-spawned daemon**. The translation machinery, the
endpoints, and the follow-up commands are all present; what is missing is routing
a launch through them when the caller has no terminal.

This is distinct from `--api-base-url`, which targets a _truly remote_ server:
that flag bypasses auto-daemonization entirely — no local daemon is spawned,
checked, or registered (see [Remote-Mode.md](Remote-Mode.md) §_Direct API Base
URL_) — and the CLI is a thin client that "does not touch local daemon, tray feed,
or local multiplexer". Here the base URL instead points at the local daemon, which
hosts the same REST surface (see _What the daemon owns_ above). Same client, same
endpoints, different target:

| Caller                     | Base URL     | Local daemon  |
| -------------------------- | ------------ | ------------- |
| Person at a terminal       | local daemon | auto-spawned  |
| Agent caller (no terminal) | local daemon | auto-spawned  |
| `--api-base-url <url>`     | that URL     | never spawned |

### What changes for the caller

A detached launch prints coordinates and exits, leaving the session running:

```console
$ ah claude --detach "fix the failing auth test"
session   ses_01JD8Z…
logs      ah session logs ses_01JD8Z… --tail 50
prompt    ah session prompt ses_01JD8Z… --message "also update the changelog"
stop      ah session stop ses_01JD8Z…
detached: pid 48213, output …/detached-runs/ses_01JD8Z…/detached-run.log
```

The prompt line carries `--message` because `ah session prompt` takes the
session id as its only positional and refuses a second one. A coordinate that
does not run is worse than no coordinate: a caller pastes it and reads the
refusal as "the id is wrong".

The last line is not part of the advertised interface — `ah session report` and
the three commands above it are — but a detached run's own output has to be
findable, because it is where an infrastructure failure says why.

Every follow-up is an existing command backed by an existing endpoint, so the
interaction surface does not grow. The exit code reports whether the session was
_started_, not whether the agent succeeded; the outcome is read with
`ah session show`.

#### The same coordinates for a machine caller

`--json` is a global flag, and the caller this whole mechanism exists for — an
agent with no terminal to hand the foreground to — is the one that passes it. A
detached launch under `--json` therefore prints **one JSON document and nothing
else**, carrying the same advertised facts:

```json
{
  "detached": true,
  "session_id": "ses_01JD8Z…",
  "follow_up": {
    "logs": "ah session logs ses_01JD8Z… --tail 50",
    "prompt": "ah session prompt ses_01JD8Z… --message \"<your next instruction>\"",
    "stop": "ah session stop ses_01JD8Z…"
  }
}
```

This is a declared contract, not an artefact of the implementation, because a
shape invented in code becomes a contract on first use and a second shape later
is worse than a late first one. The three fields:

| Field        | Why it is there                                                                                                                                                                                                                                                                                                                                                    |
| ------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `detached`   | Always `true` here, and the one fact a machine caller cannot otherwise recover: without it, a payload naming a session cannot be told apart from a foreground run's, and a caller handed the human block instead could not tell a detached launch from a crash at all.                                                                                             |
| `session_id` | The launched session, carried verbatim. Named for the sibling convention rather than invented: `ah branch create --json` returns its id as `branch_id`, which is `<noun>_id` for the id a creating command hands back, and [Agentic-Development-With-Agent-Harbor](../ah-lib/skills/Agentic-Development-With-Agent-Harbor.md) already teaches reading it that way. |
| `follow_up`  | The same three follow-ups the block prints, as runnable command lines, keyed by the block's own labels. Keyed rather than an array because a caller wants _the_ `stop` command and not the third element — the same reason [CLI/session.md](CLI/session.md)'s `ah session children --json` names its fields.                                                       |

Both renderings are built from one list of follow-ups, so a follow-up added to
the block and forgotten in the payload — a person and an agent told different
things about how to reach the same run — is not expressible.

A launching command may add fields of its own to the payload, beside the three
above and never replacing them, so that its `--json` caller still reads one
document. A seeded `ah session new --seed-from` adds `seededFrom` (the import
record) and `coverage` (the import's coverage)
([Persistent Agents → Seeding a session](Persistent-Agents.md#seeding-a-session)).
_Approved 2026-12-01 by ZK (where --json reports a seed's coverage)._

The diagnostic line is deliberately **absent** from the payload. It is not part
of the advertised interface, as above, and the detached log it names is listed as
an artifact of `ah session report <id>`, which _is_ — so a machine caller loses
nothing and gains no field it would later be held to.

A launch that fails before it has coordinates to print — a child that dies inside
the liveness grace — still reports that as an error on stderr with a non-zero
exit, under `--json` as without it, because that is not a payload a caller
consumes but a failure a caller distinguishes by exit code.

`ah review` is the one exception, and deliberately: it prints its **own** spawn
announcement (the run id, the report command, and a conditional monitor line)
rather than the coordinate block, and it has no `--json` of its own — the global
flag reaches `ah review`'s help but not its body, as it did before this payload
existed. Nothing here changes that. `ah review`'s announcement is a different
output with a different set of facts, and giving it a second machine shape is a
decision about `ah review`'s surface rather than about the shared mechanism.

### Choosing foreground or detached

Resolved through the standard chain in
[Configuration.md](Configuration.md) §"Configuration Layers and Precedence" —
CLI flags > `--config` > `AH_*` env > repo-user > repo > user > system — so a flag
always wins:

| Layer              | Key / flag                                      | Effect                                   |
| ------------------ | ----------------------------------------------- | ---------------------------------------- |
| CLI                | `--detach` / `--no-detach`                      | Forces the mode for one invocation       |
| ENV                | `AH_DETACH_AGENTS`                              | Truthy detaches, falsy forces foreground |
| Config (any scope) | `agents.detach = "auto" \| "always" \| "never"` | Default policy                           |

`--api-base-url` **should be** always detached: a thin client against a truly
remote server has no local process to foreground, and no local daemon is
involved at all. _This rule is not implemented._ The resolver reads the three
layers in the table and nothing else, so an `--api-base-url` invocation
currently resolves exactly as a local one would.

`auto`, the default, is **a parameter of each command** rather than one
predicate, because the clauses below are not uniformly right. The generic
definition is:

1. `IN_AGENT_SHELL` is set — Agent Harbor spawned this shell for an agent, so
   there is no human to hand the foreground to. Modelled on `IN_NIX_SHELL`.
2. stdout is not a terminal — a pipe, a file, or CI.
3. Otherwise foreground, which is what a person invoking the command wants.

Every command's choice is declared, with its argument, in
`LAUNCHING_COMMANDS` in
[`crates/ah-cli/src/common_agent_flags.rs`](../crates/ah-cli/src/common_agent_flags.rs).
Three policies exist and two are selected:

- **`IN_AGENT_SHELL` only** — `ah review` and the five workflow commands. Clause
  2 is deliberately not adopted: these commands' exit codes carry an outcome a
  scripted caller, a CI job or a `just` recipe reads, and detaching on a pipe
  would silently turn that code into "the work was started".
- **Explicit only** (`auto` keeps the foreground) — the six per-agent launchers.
  Clause 1 cannot be used for them, because **Agent Harbor launches agents by
  invoking those commands**: the daemon's executor runs `ah <agent>` for every
  session it starts — each reviewer of an `ah review` run among them — in the
  daemon's own environment, which carries `IN_AGENT_SHELL` whenever the daemon
  was started from an agent's shell. An `ah claude` that detached on that
  signal would detach those agents out from under the executor that owns their
  lifetime. Detaching one of these is therefore `--detach`,
  `AH_DETACH_AGENTS`, or `agents.detach = "always"`.
- **Both clauses**, the generic definition, is implemented and selected by no
  command, because each of the twelve exits with something a scripted caller
  reads. It exists so that a command whose exit code genuinely carries no
  verdict states that choice in that table rather than inheriting one.

A person's experience is therefore unchanged unless they opt in.

A detached child is marked with `AH_DETACHED_CHILD`, which sits above the whole
chain: the child must do the work rather than spawn a third process. One
consequence is deliberate — a detached child's own sub-launches inherit the
marker and stay in that child's foreground, so the detach chain is one level
deep and a supervisor's `ah session stop <id>` reaches the whole of the work it
started. A grandchild that genuinely wants its own detached run asks for it with
`--detach`, which is above the marker's layer for exactly that reason.

### Why this belongs to the daemon locally

Pointing every command at a REST base URL answers "who supervises the agent"
only when that URL is remote. Locally the daemon must be the one, because it is
the only component that already has the parts:

- **Supervision that outlives the caller.** An agent forked by a CLI that then
  exits is reparented to init with nothing collecting its status. The daemon
  already owns session state, SQLite writes and the recording sink.
- **A real TTY without a terminal.** The PTY path in
  [`crates/ah-recorder/src/pty.rs`](../crates/ah-recorder/src/pty.rs) gives a
  daemon-spawned agent a tty, which agents that probe `isatty()` need. This is
  topology **(b) Daemon-spawned** above, generalised from "WebUI/GUI-initiated"
  to "any caller with no terminal to inherit".
- **Honest liveness.** The daemon knows whether a session is running, which a
  supervising agent cannot reliably infer from outside: a multiplexer pane and a
  process tree both outlive the work they were doing, so a dead agent looks
  identical to a working one.

### Implementation gap

The endpoints exist, the REST translation layer exists, and the remote path
exercises both. What is missing is local:

1. **The local daemon answering session creation by launching an agent.**
   `ah daemon serve` is still an M2 skeleton. `TaskManagerMessage` is the recorder→daemon _reporting_ channel
   (`SessionEvent`, `PtyData`, `InjectInput`, `Signal`) and carries no launch
   request, so nothing local turns
   `POST /api/v1/sessions` into a running agent.
2. **Daemon-side launch** reusing `ah agent record`'s PTY allocation, with the
   caller's cwd, resolved configuration and credential projection passed
   explicitly rather than inherited — a daemon started earlier, or by another
   workspace, has the wrong environment.
3. ~~**One resolution helper plus its flags**, shared by every launching command
   so their behaviour cannot drift apart.~~ **Implemented.**
4. ~~**Coordinate output**, one line per follow-up command.~~ **Implemented.**

Until (1) lands, an agent caller gets the intended shape from the daemon only
against a real remote server (`--api-base-url`).

(3) and (4) are now shared rather than `ah review`'s own. The decision — the
flags, the precedence chain and each command's `auto` — is
`crates/ah-cli/src/common_agent_flags.rs`; the mechanism — the re-exec, the
owner marker with its start-time guard, the settlement and the coordinate block
— is `crates/ah-cli/src/detach.rs`, whose module documentation carries
the whole argument, including what keeps a detached run from becoming an orphan.
All twelve commands resolve through the one helper, and all twelve carry
`--detach` / `--no-detach` from the one `clap` struct.

Still by re-exec rather than through the daemon, because (1) has not landed: the
launcher fixes a run directory, hands the same argv to a `setsid` child with the
identity it has already registered and printed pinned in the child's
environment, and returns as soon as it has seen the child survive a liveness
grace. The run id **is** the session id for every detached launch — the
launcher registers the session and writes its stored report before it prints, so
`ah session show|report|timeline` resolve the printed coordinate from the moment
it is printed — and the child settles that same session when it finishes,
whichever way it finishes.

What a launching command keeps for itself is only its own identity: `ah review`
registers a run whose children are its reviewers and prints its own
announcement, and every other command registers one session with no fan-out of
its own and prints the coordinate block above.

Two things are _not_ implemented and are recorded rather than implied: the
"`--api-base-url` is always detached" rule above, and the lifecycle
subcommands `ah spec|plan|research refine|consolidate`, which reach the shared
refinement runtime through a wrapper that does not yet carry the flags. The
bare and `new` forms of those three commands — which are the spellings the list
above names — do carry them.

## Remote-mode integration

### Distinction: Connected Server(s) vs. Direct Server URL

To eliminate ambiguity across commands and daemon behavior, the system discriminates between two distinct concepts (see [`Remote-Mode.md`](Remote-Mode.md)):

1. **Connected Server(s)** (`[servers.<name>]` in `config.toml`): One or more remote servers (OSS, Commercial Platform, or mixed) that the **local daemon** connects to as part of a fleet. The daemon auto-spawns locally, establishes persistent channels, registers as an executor, forwards telemetry, and aggregates multi-server metrics for the desktop tray icon.
2. **Direct API Base URL** (`--api-base-url <url>`): Replaces the local daemon entirely for the scope of a single command. It signifies that the command communicates directly with that particular Agent Harbor REST API server base URL (env: `AH_API_BASE_URL`). Auto-daemonization is bypassed, no local daemon is spawned, and the CLI acts as an ephemeral thin client.

### Daemon as local proxy and fleet connection broker for Connected Server(s)

When the user has one or more remote servers configured under `[servers]`:

1. **Single Persistent Upstream Connection Per Server**: The daemon constructs and manages exactly **one persistent authenticated connection** for each enabled server (using `RestClient::from_url`, persistent SSE, or QUIC). Implemented by Federated-Remote-Daemon M1 as the daemon's upstream connection pool (`ah_server::server_pool`): one HTTP/2 connection per server carrying its requests and one long-lived event stream (the tray feed), health probes, jittered exponential-backoff reconnects, presence notifications, and a `GetServerConnections` control-socket RPC (`ah servers status`); see [`Remote-Mode.md`](Remote-Mode.md) §3.1. The connection is not required to be live: everything the daemon owes a server while it is down (session registrations, buffered events) is delivered when it comes back, and nothing local waits for it (AD-REQ2 to AD-REQ5). A connection can stay alive and answer nothing (its HTTP/2 PINGs are answered, so no keep-alive closes it, while every request multiplexed on it waits): a health probe that times out, or a request that cannot reach the server, makes the next attempt dial a fresh connection instead of reusing that one, keeping the credential and its renewal, so such a connection costs one probe timeout and a reconnect, not the outage until the server closes it (issue `2026-12-09-the-pool-keeps-reusing-a-connection-that-answers-nothing-so-the-server-stays-offline`).
2. **Adaptive Traffic Throttling (Smart Subscriptions)**:
   - **Coarse baseline**: In the ambient state, the daemon subscribes only to high-level lifecycle events (`SessionCreated`, `SessionStatusChanged`, `SessionCompleted`, token rates).
   - **Dynamic elevation**: When a local UI surface (TUI dashboard, WebUI tab, or `ah session attach` CLI process) focuses or inspects a remote session, the daemon dynamically elevates the subscription for that session to receive fine-grained PTY frames and telemetry.
   - **Automatic downgrade**: As soon as the last local viewer detaches, the daemon drops the granular stream, reducing network traffic and remote egress overhead to the absolute minimum.
3. **Transparent CLI Brokering**: CLI commands for inspecting or manipulating sessions (`ah session list`, `ah session view`, `ah session attach`, `ah session stop`, `ah session prompt`, `ah tasks`) talk strictly to the local daemon over `control_sock`. The daemon checks its session routing table and transparently brokers operations to the appropriate upstream server.
4. **Multi-Dashboard Coordination**: Multiple local dashboards (`ah tui`) or WebUI clients can run concurrently on the workstation. All connect to the single local daemon, which serves a unified federated task feed and manages subscription fan-out without duplicate remote network requests.
5. **Still hosts the local task-manager socket.** Foreground agents continue to report locally; the daemon then registers each of their sessions with, and re-emits their events to, every connected server, over that server's connection of item 1 (AD-REQ1, AD-REQ5). This is critical because:
   - The local terminal/multiplexer is the right place for the foreground agent regardless of remote/local mode.
   - The daemon's local recording aggregator can buffer events during transient network or server outages.
6. **Serves its sessions to the server over a reverse stream** (Serves: AD-REQ1, AD-REQ4). A session registered with a server (§ AHR streaming upstream, step 0) is attached to and diffed _through that server_ from another machine, and the machine running it holds no inbound port. So the daemon keeps one more long-lived stream open on each server's connection of item 1, `GET /api/v1/daemon-channel` ([REST-Service/API.md](REST-Service/API.md)), on which the server sends it requests for those sessions: an attach (the enrollment channel's `AttachSessionTerminal`, with its mode, backlog and viewport, and its `AttachOk`/`AttachErr` answers), the attached client's input, a diff, the session's logs, and its files (the changed-file list, one file's metadata, raw content or diff — the `ah session files/file/diff` family). The daemon serves each from its own copy of the session — the terminal it already relays to local followers; the diff, the logs and the files its own `GET /api/v1/sessions/{id}/diff`, `…/logs`, `…/files`, `…/files/{path}`, `…/files/content/{path}` and `…/diff/{path}` answer (for an interactive agent, its terminal output; for an in-place session, its changes measured from the Git launch baseline only that machine records) — and answers on `POST /api/v1/daemon-channel/{requestId}`, the attach as a stream of follower-protocol frames. It enforces a read-only attachment itself. The stream is reopened with the connection; while it is down the server answers attach, diff, logs and files for the session `503 origin_unreachable`, and nothing local waits for it. On a hub that runs as several replicas the stream ends on one of them, which records it in a presence row; a request on another replica is forwarded to that one, and the daemon's answer reaches the request whichever replica it is posted to. When that replica stops, the daemon's reopened stream lands on a survivor, which takes the row over ([Durable-Execution-State-and-HA.md § 4](Durable-Execution-State-and-HA.md), "Requests for a connection another hub replica holds"; amended 2026-12-05 for FHA-M9). What the server learns of a session is only what step 0 and the upload send it — the agent with its version and model, the name of the machine it runs on, the operator's description of it, the times, the status and the session's events; never its working directory or prompt — plus the diffs, logs, files and terminal output a user on that server asks for. A message sent to the session through the server (`ah session prompt --server`) passes through it on the same stream (`prompt`): the daemon delivers it as its own `POST /api/v1/sessions/{id}/prompt` would, and the server keeps no copy beyond what the upload then carries. The session's participants and filesystem snapshots are asked the same way (`participants`, `fsSnapshots`), and answered `503 origin_unreachable` the same way: the daemon serves every attachment of the session — the terminal it was launched from, local attaches and the ones relayed through any server — so it alone knows who is attached, and counts each one while it is connected. The same stream tells it of a session the server deleted (`sessionDeleted`): the daemon deletes its own copy, as a local deletion would, and acknowledges once it holds none, and the server repeats an unacknowledged one on every later stream. The daemon deletes only a session it uploads to that server (under any catalog entry of the same address), and acknowledges a request naming any other with nothing deleted, so a server can delete only what it was given (amended 2026-11-14 when building it) (operator decision, 2026-11-12, [Session-Activity-States.md § How an execution ends](Session-Activity-States.md#how-an-execution-ends-operator-decisions-2026-11-12), decision 6).

The reverse stream of item 6 has three rules that settle how it is held:

- **Only the primary daemon holds it.** Every session of the machine registers under one device id, and a server keeps one reverse stream per device, a newer one replacing the older. So only the user's primary daemon, the one listening on the default ACP socket in an environment that gives it no state of its own (no `AH_HOME`, no `AH_SOCKET_DIR`, no dev-mode worktree of a `dev` build; a `release` build never takes one, [Local-State-Channels.md § Build channels](Local-State-Channels.md#build-channels)), opens the stream. A secondary daemon, on a custom `--acp-uds` or an isolated state root, does not claim the machine's device id on `/api/v1/daemon-channel`: its sessions are still registered and uploaded, but the server reaches them only through the primary's stream, which does not know them, and a secondary daemon never evicts it.
- **One stream per server.** Catalog entries whose URLs name the same server share its one stream, held by the first name in name order. Two URLs name the same server when their parsed forms agree: scheme and host in lower case, the default port dropped, `/` for an empty path. The server reports no identity, so two URLs that reach one server by different addresses (a LAN name and a VPN name, say) are not detected.
- **Reopening backs off unless the stream was healthy.** A stream that ends within a third of `channel_idle_timeout` (15 s by default) of opening, or whose open fails, is retried after a delay that starts at the poll interval (at least 100 ms) and doubles up to `max_backoff`. A stream that lived longer than that is reopened at once. The first open, and the open after a healthy stream ended or an open failed, are logged at `info`; other reopenings at `debug`.

### AHR streaming upstream

The current branch (`smart-daemonize`) finalized local AHR persistence
via the recorder's `events.ahr` and the REST server's
`AhrEventWriterRegistry`
([`crates/ah-rest-server/src/ahr_events.rs`](../crates/ah-rest-server/src/ahr_events.rs)).
Upstream streaming is the next gap.

**Required REST contract additions** (to be specified in
[REST-Service/API.md](REST-Service/API.md), out of scope here):

- `POST /api/v1/sessions/{id}/recording/append` — append a batch of
  AHR records (length-prefixed SSZ frames matching the on-disk AHR
  block format documented in
  [ah-agent-record.md](ah-agent-record.md)).
- `POST /api/v1/sessions/{id}/recording/finalize` — mark a recording
  complete; server may run integrity verification and indexing.
- (Alternative, preferred for high-throughput SSE-friendly clients:
  bidirectional WebSocket at
  `WS /api/v1/sessions/{id}/recording`. Same framing.)

> Note on wire transport for enrolled executors. The two endpoints
> above describe the HTTP contract for the leader-agent → server
> upload case. When the _uploader_ is the in-executor `ah-agent`
> daemon for a session whose executor is enrolled per
> [Executor-Enrollment.md](Executor-Enrollment.md), the frames
> ride an executor → server QUIC stream on the long-lived
> enrollment connection, not a fresh HTTPS POST. Same on-the-wire
> framing, same server-side ingest handler (`AhrEventWriterRegistry`),
> same `acknowledgedSeq` semantics — only the transport differs.
> See [REST-Service/API.md §"The enrollment channel"](REST-Service/API.md#the-enrollment-channel-server--executor)
> for which transport applies when.

**Daemon behavior for each connected server** (Serves: AD-REQ1 to
AD-REQ5):

0. When a session registers on `task_manager_sock`, the daemon records
   that it owes each connected server a registration of that session, and
   registers it over that server's connection (§ Daemon as local proxy,
   item 1) when the connection is live — at once, or when it comes back.
   A server added to the catalog while the session runs is owed it from
   then on, as if it had been connected when the session registered.
   ☐ Planned change ([Session-Routing.md](Session-Routing.md)): the session
   is owed to the one server it is routed to, from the moment it is routed;
   a server added later is not owed sessions routed elsewhere.
   The registration precedes the session's first upload to that server.
   A server that answers an upload for the session as unknown gets the
   registration again rather than ending the session's upload. The
   registration names the session's agent with its version and model, this
   machine's device name and the launch's `--description` (AD-REQ6) — each
   only when known, never a launch-time stand-in such as `latest` or
   `default` — the authentication mode of the credentials account the
   launch picked, when it picked one (`subscription` or `api_key`,
   operator decision of 2026-11-10), with its status and times; the daemon
   registers it again
   whenever any of these changes (a model the agent selected after launch,
   say), not only its status. The model has two sources. The launch's is
   the one the agent CLI is given: a model chosen in the arguments after
   `--` (which suppresses `ah`'s own `--model`,
   [CLI/direct-launchers.md](CLI/direct-launchers.md) § "Arguments after
   `--`"), else `ah`'s `--model`. The agent's report is the session's
   `model_selected` event: an ACP agent's acknowledged selection, or, for a
   native Claude Code session that names no model at launch, the
   `message.model` of its transcript's first main-thread assistant record,
   and again whenever that model changes (for a launch that resumes a
   session in place, `-- --resume <id>`, the first such record it appends
   to that session's transcript: [AHR-Event-Fusion.md](AHR-Event-Fusion.md)
   § "Native Session Ownership Invariant"); a sub-agent's model and Claude
   Code's `<synthetic>` stand-in are never reported.
   The registration is built without reading the session's history: from
   the session's stored row, reconciled with its recording's folded summary
   ([Session-Activity-States.md](Session-Activity-States.md) § "Recording
   summaries are kept as recordings are written") by the rule the session
   list applies, so it shows what the list shows. A session whose recording
   has no summary yet is registered as stored, and again once the summary
   changes what it shows. The daemon builds registrations on every upload
   pass and after every reconnect, and a recording can be gigabytes:
   decoding the whole history there grew daemons by gigabytes on each
   reconnect, until the memory guard stopped them (gpu-server-002 and arch,
   2026-12-09). A history read that its reader stops awaiting (a step's
   timeout, an aborted task) also stops decoding, at its next block.
1. As `TaskManagerMessage::SessionEvent` / `PtyData` / `PtyResize`
   records arrive on `task_manager_sock`, the daemon writes them
   locally (to its own `recordings_dir/{session_id}/events.ahr`)
   **and** appends them to an in-memory upstream buffer per server.
   The local write never waits for any upstream.
2. A background uploader flushes the buffer to the remote server
   every N records or T milliseconds (whichever first), over that
   server's connection, using exponential-backoff retry on network
   errors. While the connection is down it holds the records, and it
   resumes from the server's last acknowledged offset when the
   connection is back. One server's outage never delays another's
   uploads. Records are sent as recorded, numbered by their position in
   the session's recording, except that the launch's metadata event
   (`session_metadata`) keeps only the agent and the kind of workspace:
   its working directory, prompt, starting point and LLM proxy stay on
   this machine.
3. Upon remote acknowledgement, records are marked uploaded (per
   server); the local file is kept until session finalization for
   diff-recovery. After finalization + ack by every connected server,
   the daemon deletes the local file unless
   `daemon.recordings.keepLocalCopy` is true. A session's server recording
   is an ordered sequence of **segments** under the session's id. Every
   run of the session writes one segment: the first launch opens segment
   1, and every resume of the same session id (a `switch-os` migration,
   [Session-Leadership-Migration.md](Session-Leadership-Migration.md); a
   live-upgrade hand-off, [Live-Upgrades.md § Stop and resume](Live-Upgrades.md#stop-and-resume);
   an adoption, below) opens the next one. A resume that starts a new
   session (a continuation, `continues_from`) starts that session's
   segment 1. Event sequence numbers run on across segments, so the
   segments in order are one recording. A finalized segment is complete,
   and the server takes no more of it; a run that ended without
   finalizing its segment (a crash before a recovery relaunch) leaves it
   open, and the run that resumes the session first finalizes that
   segment at the server's acknowledged sequence, then opens the next;
   the session's recording is complete when its last segment is
   finalized at session end. The wire
   form (the segment header and the finalize's `end`) is in
   [REST-Service/API.md](REST-Service/API.md) under `recording/append`. So a
   session that only a daemon's start stopped (§ Foreground reconnection,
   "Adoption") ends its segment with that stop, and the session is not
   finalized during an adoption window of 10 minutes after it. Its stop is
   registered, and if its recorder returns within the window the session
   is registered `running` again and its records upload into the next
   segment. Past the window the session is finalized like any ended
   session.
4. On daemon restart, and on every reconnect, any unfinalized
   session's local `events.ahr` is replayed to the upstream from the
   last acknowledged offset, after any registration still owed
   (step 0).

**A server's slow answers and refusals.** Every request to a server has a
timeout. A request of one session that times out defers that session alone,
with a backoff of its own, and the uploader goes on with the other sessions;
a second session timing out in the same pass means the server is slow for
every session, and the pass stops and backs off. A bulk registration whose
request times out is not sent whole again on that connection: its chunk is
halved, down to one registration per session. The uploader's own steps for
a session (reading the daemon's description of it, adopting the name a
server gave it, deleting the copy a server deleted) have the same bound: one
that runs out is logged at WARN with the session and the step, and defers
that session alone, like a request that timed out, so no session's local
state can hold back another's registration (issue
`2026-12-08-the-daemons-upload-worker-stops-registering-owed-sessions-without-a-log-line`).
An uploader that ended while its server is still configured is started again,
and that is logged at WARN. A refusal (`4xx`) is one of three classes:

- _Permanent_: the upload of the session to that server is given up, and the
  reason is kept with it. A `403` to any request (the server does not take
  this machine's upload of the session); a `410` with the code
  `session_deleted` (the session was deleted there); a registration's `409`
  (the session is another device's); a registration's `400` whose detail is
  one of the server's own registration rules
  (`ah_rest_api_contract::direct_sessions::DIRECT_REGISTRATION_REFUSALS`),
  which this daemon's registrations pass, so such a refusal is a rule the two
  disagree on and is logged as an error.
- _Transient_: `408`, `425`, `429` (after the wait its `retryAfterSeconds`
  asks for, when it names one) and `413`: retried for that session, never
  given up.
- _Bounded_: every other refusal (a `400` with another detail, such as a
  proxy's or a body-parser's rejection or a server of another version's
  wording): retried up to 3 times per session and connection, then given up
  with its reason.

A `401` is no refusal of the session: the uploader stops the pass and backs
off while the credential is renewed. A finalize the server refuses for
holding another number of records than it names (`409`,
`final_event_seq does not match server acknowledged_seq`) resumes the upload
from the server's acknowledged number and finalizes again when the server
holds fewer records; when it holds more, the upload is given up, naming both.
An upload given up on that refusal is taken up again once at a daemon start,
and its outbox records that it was, so it is never taken up twice.

**Logged events of the daemon's startup and connections.** Why a server
lists fewer sessions than its machines run must be answerable from the
logs alone ([Logging-Guidelines.md](Logging-Guidelines.md)). Each event
carries a stable `event` field; none names a session's working directory,
prompt, repository or environment, and a server's error text passes
through `redact_secrets`.

- `daemon_startup_session_marked_stale` (INFO), one per session either
  startup pass marks stopped, besides the pass's count: `session_id`,
  `pass` (`persisted_rows` for the persisted `running` rows,
  `recordings` for the recordings with no recorder after the reconnect
  grace) and `reason`.
- `local_session_registered` (INFO), once per connection that registers
  on `task_manager_sock`, a recorder's or its control link's:
  `session_id`, `kind` (`event_producer`, `runner`, `control_link`),
  `reconnect=false`. A connection to a session this daemon already knows
  (one of the same kind connected earlier, or a previous daemon left its
  recording) is `recorder_reconnected` instead, with `reconnect=true` and
  `previous_daemon`.
- `daemon_restart_session_adopted` (INFO) when a returning recorder makes
  a session the start stopped run again (§ Foreground reconnection,
  Adoption): `session_id`, `stopped_ms_ago`.
- `upstream_server_reconnect_failed` (WARN) once per failure streak, when
  a server's connection goes down or its first attempt fails: `server`,
  `failures`, `error`; its repeats at DEBUG, except that while the server
  stays offline it is warned again at the first failed attempt at least
  10 minutes (`offline_report_interval`) after the last WARN, with
  `outage_ms` ([Fleet-Observability.md](Fleet-Observability.md) FOBS-REQ14). `upstream_server_online` (INFO) when it
  connects: `server`, `protocol`, `recovered` (whether it ends a streak),
  `outage_ms` and `failures`.

This mirrors the executor-enrollment streaming model: a worker
produces events locally; a long-lived coordinator forwards them
reliably to the central authority.

## Automatic fleet enrollment

The daemon is already the process that holds this machine's long-lived state and
outlives any single `ah` command. That makes it the right — and the only
sensible — owner of the machine's membership in the user's fleet.

**Rule:** while the daemon is running and a platform session exists for a server
(established by `ah login`), the daemon keeps this host enrolled as an executor
of that server. The enrollment comes up with the daemon and goes away with it,
and while it is active the daemon does not idle out (_Activity and idle
shutdown_).
The full mechanism — self-minted bootstrap token, stable device identity,
`source = "auto"` rows, the `executor.self_enroll` permission, and the presence
semantics for a machine that sleeps — is normative in
[Executor-Enrollment.md §2.4](Executor-Enrollment.md#24-automatic-enrollment--the-default-path-for-a-users-own-machine).
A host's configuration may also **declare** the enrollment instead of a person
signing in: a `[servers.<name>]` entry with `enroll = true` and an
`api_key_file`. The daemon then signs in itself by exchanging the key, at the
start of a pass, and keeps the session and the enrollment for as long as the
declaration stands
([Self-Hosted-Fleet.md §3.2.1](Self-Hosted-Fleet.md#321-headless-enrollment-through-the-per-user-daemon)).
This is how a headless host stays enrolled with the one standard service and
no unit of its own.
What belongs here is the daemon-side lifecycle:

1. **On start**, after the REST/control/task-manager listeners are bound, the
   daemon runs a **fleet-reconciliation pass** on a background task: for each
   declared enrollment with no session in the login store, sign in with its
   API key; for each platform session in the login store, ensure an `auto`
   enrollment row exists and its connection loop is up; for each `auto` row
   with no matching session and no declaration (the user logged out),
   disconnect it and wipe its identity material. Two sessions that reach one
   hub under two URLs hold one executor; only one of their rows is run, and
   the other is parked with a diagnostic
   ([Executor-Enrollment.md §2.4.4](Executor-Enrollment.md#244-source--auto-rows-are-daemon-owned)).
   A daemon that started with a
   declared enrollment also retries the pass on its own, with back-off, while
   that enrollment is not established.
2. **On `ah login` / `ah logout`**, the CLI pokes the daemon's control socket
   with a `ReconcileFleet` RPC so the change takes effect immediately instead of
   at the next daemon start. If no daemon is running, `ah login` spawns one —
   logging in is precisely the moment the user asked to be reachable. A
   running daemon of another build is poked as it is and never replaced:
   replacing it would end the sessions it runs (_Graceful shutdown_), and the
   reconcile reads the shared login store, which any compatible daemon serves.
3. **Failures never escalate.** A reconciliation error (offline, expired
   session, `executor.self_enroll` denied by tenant policy) is recorded on the
   row, logged, and surfaced by `ah login status` and in the GUI's connection
   indicator. It does **not** fail the command that spawned the daemon and does
   **not** stop the daemon from serving local work. A machine with no network
   is a fully functional Agent Harbor install.
4. **On shutdown** (idle timeout, SIGTERM, or host shutdown), the daemon sends
   `Goodbye` on each `auto` enrollment so the server can mark the executor
   offline promptly rather than waiting out the heartbeat timeout. Foreground
   agents are still not killed (see _Graceful shutdown_); a session that
   outlives the daemon is re-adopted, and its executor re-enrolled, when the
   next daemon starts.

   **A daemon drained for a hand-over says nothing**
   ([Daemon-Hot-Upgrades.md § Current implementation: signal-based hand-over](Daemon-Hot-Upgrades.md#current-implementation-signal-based-hand-over)).
   It sends no `Goodbye`, and it does not close its enrollment connections
   either: a server releases an executor on any closed enrollment connection,
   `Goodbye` or not, and drops the routes of the sessions it runs. The
   connections stay open until the process exits. The successor's enrollment
   reuses the executor's identity and claims it meanwhile, so a successful
   hand-over never drops the executor, or its sessions, from a server. If the
   successor fails, the server times the old connection out, as it would a
   crashed daemon's. The daemon knows the shutdown is a hand-over drain from
   the hand-over record, which names it as the predecessor (`signalling` or a
   committed phase) before the drain signal arrives.

   _Amended 2026-12-08 (approved by the operator, 2026-12-08, relayed by
   agent-upgrades; issue
   `2026-12-08-a-hand-over-drain-announces-goodbye-so-the-hub-drops-the-executor-even-when-a-successor-takes-over`):
   every shutdown sent `Goodbye`, a hand-over drain included, so each
   hand-over took the executor off its servers until the successor enrolled,
   and a hand-over whose successor failed left it off with nothing to bring
   it back._

The local executor role itself is unchanged in kind — the daemon multiplexes N
connection loops in one process, exactly as the per-host enrollment daemon of
[Executor-Enrollment.md §2.2](Executor-Enrollment.md#22-multi-server-enrollment-per-executor-multiplexed-inside-one-daemon)
does. What automatic enrollment adds is a **second owner**, not a second unit.
Automatic enrollment installs no service, adds no unit, and requires no
operator step: the rows live in the pool of a daemon the user's own `ah`
commands already start. On a workstation with no enrollment daemon installed —
the case §2.4 exists for — the per-user daemon is the only process involved and
there is nothing else on the host to add.

On a host that _also_ runs an operator-installed enrollment daemon, there are
consequently two processes holding two QUIC transports to (potentially) the
same server. That is intended. The two own **disjoint** sets of rows out of one
`enrollments.toml`, split by provenance: `auto` rows belong to the per-user
daemon that holds the login session, `operator` rows to the daemon the operator
installed, and exactly one process ever dials for a given `executor_id`. The
alternative — one process running every row — would either make automatic
enrollment depend on an operator having installed a service (which defeats the
feature on a personal machine), or let `ah logout` tear down a row an operator
asserted. A second transport is the cheaper of those costs, and it is only paid
on hosts that already run a system enrollment service. Both processes resolve
the same state directory, so `ah login list` and `ah login status` still show
one row per enrollment across both owners.

## Resident modes — what the user actually chooses

Agent Harbor's background process is **not** something onboarding installs. The
service artifacts are laid down once, by the installer or the OS package, using
the privileges that step already has; that includes the per-user startup
service, which installing Agent Harbor always registers
([Packaging.md](Packaging.md) § _Installed Services vs. Activated Modes_). What
onboarding (and the GUI settings, and the CLI) toggles afterwards is **which
modes of that already-installed software are live**. Every toggle below is a
data change plus, at most, a per-user registration; none of them prompts for a
password, and none of them re-runs an installer.

Three scopes, with different owners:

| Scope                                                                                                   | Installed by                                                                                                                                                                                      | Activated by                                                         | Needs privilege?                 |
| ------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------- | -------------------------------- |
| **System services** (`ah-fs-snapshots-daemon`; on VM images `ah-bootstrap`, the enrollment-daemon unit) | Installer / OS package, shipped **inactive** where activation is a policy choice ([Packaging.md](Packaging.md), [Executor-Enrollment.md §2.3.2](Executor-Enrollment.md#232-nixos-specific-notes)) | `systemctl enable`, `launchctl bootstrap`, `ah login service enable` | Yes — paid once, at install time |
| **Per-user startup service** (LaunchAgent / `systemd --user` unit / `HKCU\…\Run` entry)                 | The installer (Nix modules, packages), or AH itself where no installer did, because writing into the user's own login items needs no privilege                                                    | `daemon.autostart` (`ah server autostart enable`)                    | **No**                           |
| **Data-only modes** (fleet enrollment rows, hotkey bindings, always-on voice)                           | Nothing — these are rows in `enrollments.toml` and config keys                                                                                                                                    | `ah server remote-tasks`, Tier-1 settings                            | **No**                           |

That split is why onboarding can offer meaningful switches without ever showing
an admin prompt: the privileged step already happened, and the remaining choices
are per-user registrations and configuration.

### The mode matrix

| Mode                       | What it means                                                                                                                                                               | Default                                                        | Off behavior                                                                                       |
| -------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------- | -------------------------------------------------------------------------------------------------- |
| **On-demand**              | Any `ah` command spawns the daemon if it is not up                                                                                                                          | Always on; not a toggle                                        | n/a — this is the floor, and it is why a fresh install works with nothing enabled                  |
| **Start at startup**       | `daemon.autostart` is on, so the startup services bring the daemon and the Tier-1 launcher / tray up without the user asking. One toggle covers both (operator, 2026-11-18) | **On** after onboarding                                        | No login registrations; on demand: appears when used; idles out unless enrolled                    |
| **Accept remote tasks**    | The daemon keeps an automatic enrollment live with the server the user is signed in to, so work can be placed here                                                          | **On** after onboarding, when signed in                        | Signed in, fleet visible and reachable, but this machine contributes no capacity                   |
| **Quick-launch shortcuts** | Global hotkeys for the coding-task and web-chat launchers                                                                                                                   | Per [Slint-Tier1-Launcher-PRD.md](Slint-Tier1-Launcher-PRD.md) | No global shortcuts are registered; launcher reachable from the tray and `ah server show-launcher` |
| **Always-on voice**        | Leader-keyword listening                                                                                                                                                    | **Off** (explicit opt-in, with its own footprint gate)         | Hold-to-talk still available                                                                       |

The first four rows are genuinely independent, and the interesting combinations
are real:

- _Start at startup on, accept remote tasks off_ — a laptop that is always
  ready for local work and shows its own sessions in the dashboard, but that
  nobody's scheduler may place work on. A common preference for a personal
  machine on a metered connection or a battery.
- _Start at startup off, accept remote tasks on_ — the machine joins the
  fleet the first time the user runs `ah` after signing in to the computer,
  and stays in it until the daemon stops (a reboot, signing out of the
  computer, `ah logout`): an enrolled daemon does not idle out (_Activity and
  idle shutdown_). Honest, and occasionally exactly what someone wants on a
  shared desk.

### The two choices onboarding presents

Onboarding does not enumerate the matrix. It asks two questions, both
pre-checked, on one screen ([User-Onboarding.md](User-Onboarding.md)):

> ☑ **Start Agent Harbor automatically when this computer starts**
> Keeps your shortcuts, the menu-bar icon, and your running sessions available
> without opening a terminal first.
>
> ☑ **Let me start tasks on this computer from anywhere**
> Adds this computer to your fleet on agent-harbor.com, so you can start and
> attach to agent sessions here from the web dashboard or from another machine.
> Only you can do this, until you choose to share the computer with a team.

☐ Planned (MN-Q13, approved 2026-11-03 by Zahary Karadjov): a later onboarding
step, the one that names the Manager, also offers always-on voice, unchecked
([User-Onboarding.md → Manager Name and Voice Setup](User-Onboarding.md#manager-name-and-voice-setup)).
It is not part of this screen, and the two questions above are unchanged.

The second checkbox is the fleet-enrollment mode. Its wording is deliberate and
worth stating as a requirement rather than leaving to whoever writes the string:

- **The user is the actor, not the product.** "Allow Agent Harbor to control
  this computer" describes the same bytes and reads like spyware. The truthful
  framing is that _you_ gain the ability to reach _your own_ machine — the
  capability is the user's, exercised by the user.
- **Name the scope in the same breath.** A self-enrolled executor is
  owner-scoped ([Executor-Enrollment.md §2.4.5](Executor-Enrollment.md#245-authorization-self-enrolling-your-own-machine-is-not-an-admin-action)),
  so "only you, until you share it" is not reassurance — it is the actual
  authorization rule, and saying it here is what makes the default defensible.
- **Do not name the mechanism.** No "executor", no "enrollment", no "QUIC".
  Those are real and specified, and they belong in `ah login status` and the
  fleet view, not in a consent checkbox.

When the user is not signed in, the second checkbox is shown **disabled** with
"Sign in to enable" rather than hidden, so the capability is discoverable and
the reason it is unavailable is visible.

### Toggling afterwards

Both modes are switchable at any time from the GUI settings, the TUI, or the
CLI — the CLI being the contract the other two call:

```
ah server autostart enable|disable|status        # start at startup
ah server remote-tasks enable|disable|status     # accept remote tasks
```

**Run at startup is a setting, not a registration** (product-owner decision of
2026-11-04). The per-user startup service is always registered: by the
installer ([Packaging.md](Packaging.md) § _Installed Services vs. Activated
Modes_), or, where no installer did, by the first `ah server autostart enable`
or `disable`. One user setting, `daemon.autostart`
([Configuration.md](Configuration.md)), decides what the service does when it
starts. The service runs `ah server start --no-access-point-loop --at-startup`,
and `--at-startup` reads the setting before anything else:

- **Off** (the default on a machine that never ran onboarding): the service
  exits with status 0 at once. It takes no instance lock, binds nothing and
  enrolls nothing. The supervisor counts the exit as a success and does not
  restart it; on Linux the unit ends `inactive`. Nothing runs until the user
  launches the app or an `ah` command, which spawns a daemon on demand as it
  always does.
- **On**: the service starts the daemon, which enrolls the machine
  (_Automatic fleet enrollment_) when a platform session exists, or the
  configuration declares the enrollment, and `daemon.accept-remote-tasks`
  allows it.
- **A hand-over in progress**: when the hand-over record of the PID file
  names a successor that is alive, in a phase before `serving`
  ([Daemon-Hot-Upgrades.md](Daemon-Hot-Upgrades.md) § _Current
  implementation: signal-based hand-over_), the service exits with status 0
  at once, as it does beside a daemon that is already serving. It takes no
  instance lock and does not wait for one. Nor does the startup service ever
  wait on the instance lock: when a daemon holds it (serving, starting, or
  draining for a hand-over), the service exits with status 0 at once, and a
  lock it took while a hand-over began is let go the same way. The hand-over
  decides which daemon serves. A startup service queued behind the lock would
  take it from a predecessor draining for the hand-over, ahead of the
  successor, or the moment a failing successor let go of it, and become a
  second candidate daemon in the middle of the hand-over. Recovering from a
  failed hand-over is the activation's job (Daemon-Hot-Upgrades.md § _Nix_,
  NixOS).

  _Amended 2026-12-08 (agent-upgrades' G7 item (A), the infra CD race on
  gpu-server-002, 2026-12-07; issue
  `2026-12-06-a-hand-overs-successor-exits-1-after-commit-and-leaves-no-trace-of-why`):
  a NixOS switch started this service while its activation handed the
  running daemon over. The service waited on the instance lock and took it
  when the successor died, so two daemons were candidates for one hand-over._

`ah login` does not change the setting: signing in is a separate gesture from
choosing to run at startup. Neither does a declared enrollment: a headless
host's configuration sets `daemon.autostart = true` beside the declaration (a
deployment module writes both into the managed file, [Configuration.md
§ The managed layer](Configuration.md#the-managed-layer)). The startup service
of a host that declares an enrollment with the setting off still exits, and
says on standard error that the declaration needs it.

The user changes the setting at any time, from the GUI or TUI settings or the
CLI, and the change takes effect without reinstalling anything:

- `ah server autostart enable` sets `daemon.autostart = true`, registers the
  startup service if no registration exists yet (or rewrites a stale one that
  AH registered), and starts the service now **unless a daemon is already
  running**, in which case that daemon keeps serving and the service starts
  at the next login.
- `ah server autostart disable` sets `daemon.autostart = false` and removes the
  login registrations, the daemon's and the Background Process's with it (the
  one "Start at startup" toggle, operator, 2026-11-18, replacing the earlier
  rule that the daemon's service stays registered and exits at login). It does
  not stop a running daemon, which idles out as any on-demand daemon does, or
  a running tray. `enable` writes both registrations again. The service still
  reads the setting at start (`--at-startup`), which covers a registration an
  installer owns and `disable` leaves in place.

A registration whose environment names an installer
(`AH_STARTUP_SERVICE_MANAGER`, [Packaging.md](Packaging.md)) belongs to that
installer: `enable` and `disable` change only the setting, and neither they
nor the daemon's self-heal rewrite or remove it.

Per-platform registration, one identity on every channel and reusing the
backends `crates/ah-background/src/autostart.rs` already implements for the
Tier-1 launcher rather than growing a fourth:

| Platform | Mechanism                                                                                                                                                                                                                                                                                                                                                                                         |
| -------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| macOS    | LaunchAgent `com.agent-harbor.daemon` in `~/Library/LaunchAgents` + `launchctl bootstrap gui/<uid>`, `RunAtLoad`, `KeepAlive = { SuccessfulExit = false; }`, `ThrottleInterval` 300 s                                                                                                                                                                                                             |
| Linux    | `systemd --user` unit `agent-harbor-daemon.service` (under `$XDG_CONFIG_HOME/systemd/user/`, or a system-wide user-unit directory when the NixOS module installs it), `WantedBy=default.target`, `Restart=on-failure`, `SuccessExitStatus=3`, `StartLimitIntervalSec=300`, `StartLimitBurst=5`; `loginctl enable-linger` is _explained_, never applied, since lingering is a system policy change |
| Windows  | `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` value `Agent Harbor` (no UAC prompt, unlike an SCM service)                                                                                                                                                                                                                                                                                  |

At every login the service starts whether or not an on-demand daemon is
already running. Beside a running daemon, with the setting on, its daemon finds
the instance lock held and, being the startup service, exits with status 0
rather than the 3 an on-demand start reports ([CLI/server.md](CLI/server.md)
§ `ah server start`). Every deliberate end of the service is thus a success:
the unit's `Restart=on-failure` and the LaunchAgent's
`KeepAlive = { SuccessfulExit = false; }` restart it only after a failure,
and Tier 1 gets the same treatment on every platform, with the same throttle
(operator, 2026-11-18),
and the running daemon keeps serving. A configuration that cannot be loaded
counts as the setting off, so it exits 0 too. A start that fails for any
other reason is retried within bounds: at most five starts in five minutes on
systemd, and no more often than every five minutes on launchd, which has no
start limit. The unit also lists 3 in
`SuccessExitStatus=`, for registrations an earlier release wrote. When that daemon later idles out
or stops, the service is not started again until the next login; the next
`ah` command spawns a daemon on demand. A registration AH wrote without that
status, or without `--at-startup`, reads stale, so the next `enable`,
`disable` or daemon self-heal rewrites it. The self-heal registers the
rewritten service for the next login without starting it: the daemon running
the heal is the one serving, and a start would only put the service beside
it.

Four properties are non-negotiable:

- **No privilege escalation, ever.** Neither toggle prompts for a password. A
  convenience that costs an admin prompt is not a convenience, and the
  privileged work was already done at install time. A platform that cannot
  offer a per-user registration without elevation reports `unsupported`, and
  onboarding omits that checkbox rather than degrading it into a sudo prompt.
- **Idempotent and self-healing.** Enabling twice is a no-op; a registration
  pointing at a stale binary path (after an upgrade or a new Nix generation) is
  rewritten in place on the next `enable` or daemon start.
- **Honest status.** `status` reports the setting and, separately, what the
  platform supervisor actually says, not what AH last wrote — a registration
  removed behind AH's back reads `disabled`, a machine whose package never
  shipped a resident unit reads `unmanaged`, a registration an installer owns
  names that installer, and a service whose last run failed says so, with the
  supervisor's result and exit status.
- **Off is a supported configuration, not a degraded one.** With both toggles
  off, every local feature still works through on-demand spawn. Nothing in the
  product may treat "off" as an error state to nag about.

**Tests never change the real login registration or the real user
configuration.** The registration is resolved from the real OS user's home,
not `$HOME`, because the desktop session and launchd never see a process's
`$HOME`; a test that redirected only `HOME` and `AH_HOME` therefore used to
register an enabled unit whose `ExecStart` named the test executable in the
developer's own `~/.config/systemd/user`. So the engine for the real host
(`AutostartEngine::for_current_host`, `ah_core::resident::RealHostGuard`)
refuses `enable` and `disable`, before writing a file or running a supervisor
command, in a **test process** (`NEXTEST` or `AH_TEST_HARNESS` in the
environment, or an executable cargo built into a `deps` directory:
`ah_domain_types::test_harness::under_test_process`) unless `_AH_TEST_HOME`
redirects the home; reading `status` stays allowed. Likewise
`ah server autostart` and `remote-tasks`, and the onboarding wizard's
`daemon.autostart` answer, refuse, in a test process, to write their setting
into the real user's configuration directory. Both refusals
are errors naming the remedy: point `AH_HOME` (or `HOME` and
`XDG_CONFIG_HOME`) and `_AH_TEST_HOME` at a per-test directory, or drive the
engine through `AutostartPaths::for_test` with an injected command runner.
The real `ah` is not a test process and is unaffected. Two known limits
remain. `_AH_TEST_HOME` moves the files only: the per-user supervisor
commands (`systemctl --user daemon-reload`, `launchctl bootstrap`, …) still
reach the real service manager, so a test that lets them run puts
record-only stand-ins for `systemctl`, `loginctl` and `launchctl` first on
`PATH`. And on Windows the registration is a value under the real
`HKEY_CURRENT_USER` Run key, written with `reg.exe`, which `_AH_TEST_HOME`
does not redirect and a `PATH` stand-in cannot shadow; a Windows test must
drive the engine through an injected command runner.

`autostart` is orthogonal to `daemon.idle-timeout-secs`: a machine may start
the daemon at login and still let it idle out once it holds no active fleet
enrollment. While "accept remote tasks" keeps an enrollment live the daemon
does not idle out (_Activity and idle shutdown_), so the executor stays online.
A daemon that has idled out is brought back by any `ah` command (or an incoming
dispatch, per the socket-activation path in
[REST-Service/API.md](REST-Service/API.md)).

## Tray-icon data feed

The tray icon spec ([Agent-Harbor-GUI.md](Agent-Harbor-GUI.md)
§_Data source_) defines a `TrayActivity` snapshot consumer. With the
unified daemon:

- `activeAgents` and `tokensPerSec` are aggregated **inside the
  daemon** by the recording aggregator. Every
  `TaskManagerMessage::SessionEvent` carrying a token-count delta
  feeds a per-session ring buffer; the daemon exposes a fleet rollup
  at `GET /api/v1/metrics/tokens` (SSE, 2 s sample period) — the
  endpoint the GUI spec already anticipates.
- `idleSinceMs` is computed by the daemon from the timestamp at which
  `activeAgents` last fell to 0.
- Because the daemon is per-user and per-host, this is true even
  when no remote server is configured. The GUI works the same way in
  local-only and remote modes.

### Local scope vs. fleet scope (Multi-Server Aggregation)

Which sessions the tray numbers cover depends on whether this machine is connected to remote servers:

| Condition                                           | `scope` | What the tray shows                                                                                 |
| --------------------------------------------------- | ------- | --------------------------------------------------------------------------------------------------- |
| No remote servers configured                        | `local` | Sessions on **this workstation** only — today's behavior, unchanged.                                |
| One or more remote servers connected ($N \ge 1$)    | `fleet` | **Aggregate across all my sessions on all connected servers**, this workstation included.           |
| Some servers connected, but one or more unreachable | `fleet` | Aggregate of active servers + local, with `degraded: true` and offline servers marked in breakdown. |
| All remote servers unreachable                      | `local` | Falls back to local workstation sessions, with `degraded: true`.                                    |

This is the behavior the user asks for when they connect a machine to their fleet: the menu-bar icon stops being a per-laptop gauge and becomes a **fleet** gauge across all servers they participate in. A user running three agents on their workstation, four agents on an OSS team server, and five on a cloud cluster will see `12` active agents in their menu bar.

#### Multi-Server Aggregation Mechanism

Because a user can be connected to multiple independent servers simultaneously (OSS, commercial platform, or mixed):

1. **Concurrent Subscriptions**: For each enabled server in `[servers.*]` (`config.toml`), the local daemon maintains an authenticated SSE subscription to `GET /api/v1/metrics/tokens?scope=fleet`.
2. **Unified Aggregator**: The daemon's internal [`TokenRateAggregator`](../crates/ah-rest-server/src/tray_metrics.rs) continuously ingests snapshots from each remote server feed while simultaneously recording local events.
3. **Consolidated Rollup**: Every 2 seconds, the local daemon computes:
   - $\text{activeAgents} = \text{activeAgents}_{\text{local}} + \sum \text{activeAgents}_{\text{server}_i}$
   - $\text{tokensPerSec} = \text{tokensPerSec}_{\text{local}} + \sum \text{tokensPerSec}_{\text{server}_i}$
   - Re-publishes this consolidated rollup on its local loopback `GET /api/v1/metrics/tokens` SSE endpoint.
4. **Resilience & Graceful Degradation**: If a server connection drops, the local daemon does not discard the feed or fail. It marks that server as `online: false` in the breakdown, continues displaying data from all other sources, and attempts reconnection with exponential backoff.

`TrayActivity` carries `scope`, an optional `degraded` flag, and an `executors` breakdown (`[{ deviceName, activeAgents, tokensPerSec, online }]`) that the GUI uses for the tooltip and the tray menu:

- `deviceName` identifies each source (e.g. `"This Workstation (Local)"`, `"Work OSS (harbor.internal.corp)"`, `"Personal Lab"`).
- Older GUI clients reading only the top-level numbers continue to work without modification. Full shape details are in [`Agent-Harbor-GUI.md`](Agent-Harbor-GUI.md) §_Data source_.

## Memory footprint and idle strategy

> **Memory bound.** Whatever its idle strategy, the daemon may not grow
> without bound and may not take its host down
> ([Process-Memory-Bounds.md](Process-Memory-Bounds.md), PMB-REQ1 and
> PMB-REQ2, operator 2026-11-23): `ah daemon serve` runs a memory guard
> that stops it cleanly (`SIGTERM`, the shutdown phases below) when it
> stays over its cap (`AH_MEMORY_CAP`), and the next `ah` that needs a
> daemon starts a fresh one.

The 24 h idle-shutdown default above is borrowed from `ah acp` without
empirical justification. The right policy depends on the daemon's
actual resident-set size when nothing is running, which we do not yet
have numbers for. Two regimes deserve different treatment, and the
spec leaves the choice between them as an explicit
**measurement-driven decision**.

### Decision: Regime A (operator, 2026-11-18)

The operator chose Regime A, over the earlier "Regime B locked in": one
Background Process, the tray hides after 30 minutes of calm, and the daemon
keeps serving. This resolves Open question 4. The `daemon.idle-timeout-secs`
default stays 24 h for now (a separate decision; the tray's traffic does not
count as activity, see _Activity and idle shutdown_). The split-tier design in
Regime B is not built. The residency budget is checked on a release build with
the launcher hidden, the tray installed, the feeds running and always-on voice
off, after a settle period: 50 MiB on macOS and Linux, 120 MiB on Windows;
always-on voice is measured as a separate delta. If the build is over budget it
is reported and the operator chooses.

### Regime A — low resident memory (single-tier daemon)

If idle RSS is comparable to other always-on developer tools (rust-
analyzer, Dropbox client, language servers), keeping the daemon alive
indefinitely is essentially free, and idle shutdown only buys
user-visible cold-start latency on the next CLI invocation.

In this regime:

- `daemon.idle-timeout-secs` defaults to `0` (never idle-shut down)
  rather than 24 h. Users who want a hard timeout set it
  explicitly.
- The tray icon is **visually hidden** — not the daemon process —
  after a prolonged calm period (decided: 30 minutes; this matches
  the `idleCalm` decay threshold already specified in
  [Agent-Harbor-GUI.md](Agent-Harbor-GUI.md) §_Activity states_,
  where `idleCalm` is "user is away — quiet"). The daemon keeps
  serving REST/SSE so any return invocation is instantaneous.
- This is the simpler architecture: one process, one lifecycle, no
  cold-start path on the hot loop.

### Regime B — substantial resident memory (split-tier daemon)

If the daemon's idle footprint is large enough that always-on cost
outweighs the convenience (hundreds of MiB, or anything that would
register on a memory-pressure dashboard), the always-on
responsibilities are factored out into a separate, very small
process.

#### Tier 1 — the _shortcut daemon_ (always alive)

A minimal long-lived process whose only jobs are:

- Hold the global keyboard shortcut and the
  [`agent-harbor://`](Handling-AH-URL-Scheme.md) URL-scheme
  registration.
- Hold the optional global voice-entry shortcuts described in
  [Voice-Channel.md](Voice-Channel.md) and
  [Slint-Tier1-Launcher-PRD.md](Slint-Tier1-Launcher-PRD.md): a
  hold-to-talk (dictation, not a direct message to the Manager; operator,
  2026-11-18) shortcut and, only when explicitly enabled, an always-on
  leader-keyword listener.
- Own the one Agent Harbor tray / menu-bar icon. While the full daemon
  is asleep it is _static_ — the AH constellation in a fixed state,
  with no per-session aggregation. When the daemon is awake, Tier 1
  subscribes to its activity feed and renders the activity-driven icon
  described in [Agent-Harbor-GUI.md](Agent-Harbor-GUI.md)
  §_Animated Tray Icon_; it never starts the daemon just to feed the
  tray. The GUI app does not create a tray of its own, so there is
  never a second icon.
- Have no Dock or taskbar presence: on macOS Tier 1 runs as an
  accessory app (no Dock icon, app switcher entry, or app menu); the
  tray icon is its only indicator.
- On macOS, ship as its own app bundle inside the GUI's:
  `Agent Harbor.app/Contents/Library/LoginItems/Agent Harbor Background Process.app`
  (bundle id `com.agentharbor.AgentHarbor.BackgroundProcess`, a UI
  element app with no Dock icon). The bundle is Tier 1's identity for
  notifications (UNUserNotificationCenter only serves bundled
  processes) and for the microphone permission hold-to-talk needs, and
  it is signed with its own entitlements (`crates/ah-background/macos/`;
  assembled by the packager's `afterPack` hook, or `just background-app` for
  development). A bare development binary runs without notifications.
  The name is what users read in permission prompts, System Settings →
  Notifications and Login Items; it follows macOS's own "background
  item" wording rather than naming the launcher window, so a
  notification from it does not look like it came from a launcher.
- Render the _fast task-entry UI_ described below when the shortcut
  fires.
- Spawn the full daemon (per _On-demand spawn_ above) when the user
  submits a task, opens the WebUI, runs an `ah` CLI command, or
  follows an `agent-harbor://` link.

Memory budget target: **sub-50 MiB RSS** on macOS and Linux,
**sub-120 MiB RSS** on Windows (the WebView2 floor; see _Framework
selection_ below). This rules out a full Electron BrowserWindow as
the Tier-1 implementation. The remaining viable family is a system-
webview wrapper (Tauri 2, Wails 3, Dioxus desktop), a Rust-native
toolkit (Slint, iced, egui), or a per-OS native stack (SwiftUI/AppKit
on macOS, GTK4 on Linux, WinUI 3 on Windows).

The budget applies to the normal resident Tier-1 process with the
launcher hidden, no active audio capture, and always-on audio disabled.
Hold-to-talk must not keep an ASR model, TTS model, semantic index, or
large rolling audio buffer resident while idle; it may open the
microphone only for the key-down capture interval and must hand the
captured WAV/PCM payload to the same Tier-2/`ah task --voice-input`
voice-processing path used by the CLI. Always-on leader-keyword mode is
opt-in and has its own measurement gate: enabling it must report the RSS,
idle CPU, thread, and open-audio-device deltas separately. If local
keyword detection requires a model or runtime that would push Tier-1
over the baseline budget, it must run in a separately measured audio
worker or in Tier-2, not silently inflate the always-resident launcher.

#### Tier 2 — the _full daemon_ (spawned on demand)

Identical lifecycle to _Daemon lifecycle_ above: spawned on demand,
idles out unless it holds an active fleet enrollment (here a short
timeout, e.g. 5–15 minutes, makes sense because tier 1 covers the
gap). Hosts the TaskManager, REST/SSE,
ACP gateway, recording aggregator, and live tray data feed.
Foreground agents and the GUI Electron app continue to talk to
tier 2; tier 1 is invisible to them.

#### Fast task-entry UI

A Spotlight / Raycast / Alfred-style overlay invoked by the global
shortcut:

- A single text field for the task prompt. `Esc` dismisses, `Enter`
  submits.
- Inline selectors for agent, repository, and branch — prefilled
  from the user's most recent task (read from SQLite `kv` keys
  `tui.last_agents`, `tui.last_repository`, `tui.last_branch` per
  [State-Persistence.md](State-Persistence.md) §_TUI State
  Persistence_).
- Submission flow: tier 1 ensures tier 2 is running (spawning if
  necessary), forwards the task over the daemon's control RPC, and
  closes after the launch result, not before it, so a failure can
  offer Retry (operator, 2026-11-18; replaces the earlier ~50 ms
  dismiss target). The RPC carries `origin: launcher`.
- Explicitly **not** the WebUI. The full Electron WebUI remains
  for timeline browsing, diff review, multi-agent arena, and
  settings; the fast UI is a _launcher_, not a replacement.

#### Framework selection for the fast task-entry UI

The dialog above is **not** a single text field. It must reproduce
the InstructionsCard from [WebUI-PRD.md](WebUI-PRD.md) §_Task Entry
Card (InstructionsCard)_: a multi-line textarea with `@`/`/` fuzzy-
search autocomplete and inline ghost-text suggestions, a multi-agent
selector with arena modes and per-agent instance counters, repo and
branch dropdowns with live validation states, and an Advanced
Options modal — all keyboard-driven per the bindings in
[TUI-PRD.md](TUI-PRD.md) §_Agent Multi-Selector Modal_. Reimplement-
ing this in a non-webview toolkit is a large engineering investment.

Survey of viable frameworks as of 2026-05 (numbers are
reference-app-derived where indirect benchmarks exist; commit only
after the prototype work in _What to measure_ below):

| Framework                                    | TTFP (warm window-show)                    | Idle RSS                                           | Wayland global hotkey                                                                                               | Rich-input ergonomics                                                                                                 | Reuse `webui/app/` Solid components    |
| -------------------------------------------- | ------------------------------------------ | -------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------- | -------------------------------------- |
| **Tauri 2 + Solid** (system webview)         | ~10–40 ms macOS / X11; 50–150 ms Win/GNOME | 30–80 MiB mac/Linux; 80–120 MiB Windows (WebView2) | Partial: KDE & Hyprland portal works; GNOME portal not yet shipped (gnome/xdg-desktop-portal-gnome#47); X11 is fine | Excellent — native HTML controls; ghost text via overlaid spans; existing Solid code drops in unchanged               | **Yes — direct reuse**                 |
| **GTK4 + gtk4-layer-shell**                  | ~30–80 ms                                  | 50–120 MiB with libadwaita                         | Best on Linux: native layer-shell; portal hotkey works on KDE/Hyprland today                                        | Native rich textview; ghost-text + autocomplete need bespoke widgets                                                  | None — full rewrite                    |
| **GPUI (Zed)**                               | Sub-frame on Apple Silicon                 | 60–120 MiB                                         | macOS-only in production; Linux/Windows ports rough                                                                 | Best-in-class but you write text input, autocomplete, and dropdowns from scratch                                      | None — full rewrite                    |
| **Slint**                                    | ~20–60 ms                                  | 20–50 MiB (winit/Skia backend)                     | None built-in; wire `global-hotkey` yourself                                                                        | Custom DSL; rich-text exists but ghost-text + autocomplete require widget work                                        | None — full rewrite                    |
| **iced / egui**                              | ~10–30 ms                                  | 20–60 MiB                                          | None built-in                                                                                                       | Possible but awkward for autocomplete popovers + focus management; immediate-mode (egui) especially fights this model | None — full rewrite                    |
| **Electron** (baseline)                      | 50–100 ms warm; 1–3 s cold                 | 150–300 MiB minimum                                | Same Wayland gap as Tauri                                                                                           | Excellent                                                                                                             | Yes (but defeats the Tier-1 size goal) |
| **Per-OS native** (SwiftUI / WinUI 3 / GTK4) | Sub-frame on macOS; 30–80 ms elsewhere     | 30–80 MiB                                          | Native APIs per OS, no portal complexity                                                                            | Native rich-text widgets per OS                                                                                       | None — three rewrites                  |

**Recommendation: Tauri 2 with the existing Solid frontend.** The
form complexity makes any non-webview pick effectively a rewrite of
working code, and the standard Tauri "Spotlight" pattern (pre-create
a hidden window at `(-10000, -10000)` and `set_position` + `show` on
hotkey, see e.g. [`tauri-macos-spotlight-example`](https://github.com/ahkohd/tauri-macos-spotlight-example),
[`tauri-nspanel`](https://github.com/ahkohd/tauri-nspanel),
[`tauri-plugin-spotlight`](https://github.com/zzzze/tauri-plugin-spotlight))
puts warm-show TTFP in the tens of milliseconds on macOS and X11 —
within the perceived-instant target. Reference apps demonstrating
this pattern in production: [Asyar](https://github.com/Xoshbin/asyar),
[Flare](https://github.com/ByteAtATime/flare),
[hydroid7/raycast-linux](https://github.com/hydroid7/raycast-linux),
[taurishell](https://github.com/spy16/taurishell). On macOS the
overlay should use `NSWindowStyleMaskNonactivatingPanel` via
`tauri-nspanel` so it floats over fullscreen apps and does not steal
focus from the menu bar — the same primitive Spotlight, Alfred, and
Raycast use.

Two cross-platform risks the prototype must validate before this
choice is locked in:

1. **Wayland global shortcuts on GNOME.** The freedesktop
   `org.freedesktop.portal.GlobalShortcuts` portal is the standard
   API but is not shipped in `xdg-desktop-portal-gnome` as of
   2026-05 ([upstream issue #47](https://gitlab.gnome.org/GNOME/xdg-desktop-portal-gnome/-/issues/47)).
   `tauri-plugin-global-shortcut` and the underlying `global-hotkey`
   crate have a portal-based Wayland implementation in flight
   ([global-hotkey PR #162](https://github.com/tauri-apps/global-hotkey/pulls))
   that works today on KDE Plasma 6 and Hyprland. The **GNOME
   fallback plan** must be documented up front: ship the same
   binary, but instruct GNOME-Wayland users to bind
   `ah server show-launcher` (the Background Process's show-launcher
   command, which asks the running process to show its window) to a
   custom GNOME keybinding via `gsettings` until GNOME ships the portal.
   The `gsettings` commands are in [CLI/server.md](CLI/server.md)
   § `ah server show-launcher`.
   This is a worse experience than KDE/Hyprland but is the same
   compromise every other launcher (Espanso, Walker, Ulauncher)
   currently makes.
2. **Windows WebView2 idle RSS.** Published numbers consistently
   put a small WebView2 window in the 80–120 MiB range
   ([tauri/tauri#5889](https://github.com/tauri-apps/tauri/issues/5889),
   [johal.in 2026 Tauri vs Electron](https://johal.in/you-use-tauri-20-electron-300-desktop-apps/)),
   above the 50 MiB target the rest of the spec assumes. The Tier-1
   RSS budget on Windows is therefore relaxed to 120 MiB; if that
   turns out to be unacceptable, the Windows-specific fallback is to
   replace the Tier-1 binary with a WinUI 3 / WPF re-implementation
   of the InstructionsCard. That is a real engineering cost; the
   spec's recommendation is to accept the higher Windows footprint
   unless data shows it matters.

For the global-hotkey layer specifically, the implementation should
use the cross-platform [`global-hotkey`](https://crates.io/crates/global-hotkey)
crate (used by Tauri's plugin internally), which on macOS already
calls Carbon's `RegisterEventHotKey` (no Accessibility-permission
prompt; same API Raycast and Alfred use), on Windows calls
`RegisterHotKey` (no UAC), and on Linux selects between X11 grabs
and the freedesktop GlobalShortcuts portal at runtime.

### What to measure before deciding

The choice between Regime A and Regime B should be made on data, not
intuition. Required measurements, taken on a clean install on each
target platform:

1. RSS of the full daemon at three load points:
   - **Cold idle** — just spawned, no sessions ever started.
   - **Warm idle** — one session ran to completion and finalized;
     daemon is now sitting with no active work.
   - **Post-load** — after running ten substantial sessions in
     sequence, to surface retained allocations and any per-session
     leaks.
2. File-descriptor and thread counts at the same three points.
3. Idle CPU usage. The accept-vs-idle-timer `tokio::select!` should
   wake at ~0 Hz; verify there are no spurious wakeups.
4. Baseline comparison: the Electron `ah webui` foreground process
   today, since GUI users already accept its footprint.
5. Repeat (1)–(3) with the WebUI assets and ACP gateway disabled in
   turn, to apportion the budget between subsystems and identify
   the cheapest possible Tier-1 carve-out if Regime B turns out to
   be necessary.
6. **Tauri Tier-1 prototype.** Build a ~200-line Tauri 2 binary
   that pre-creates a hidden InstructionsCard window at
   `(-10000, -10000)` and on global hotkey calls `set_position` +
   `show` + `set_focus`. Measure perceived TTFP with a high-speed
   camera or `xdotool`/macOS screen-recording timestamps on:
   - macOS (Apple Silicon) — expect ≤ 30 ms.
   - Windows 11 (WebView2 warm) — expect 50–100 ms.
   - GNOME Wayland (WebKitGTK) — risky; expect 50–150 ms.
   - KDE Plasma 6 / Hyprland (WebKitGTK) — expect 30–80 ms.
     Compare against Raycast (macOS) and Walker (Linux) on the same
     hardware. Verify NSPanel behavior on macOS (over fullscreen
     apps, no menu-bar focus theft) using `tauri-nspanel`.
7. **Wayland portal verification.** With the prototype from (6),
   confirm `tauri-plugin-global-shortcut` + portal-aware
   `global-hotkey` works on KDE Plasma 6 and Hyprland; document
   the GNOME `gsettings` fallback explicitly.

If the answers come in clearly under the "tens of MiB" range, this
spec collapses to Regime A and the tier-1 work never happens. If
they don't, the tier-1/tier-2 split here is the design we adopt.
Either way, the _protocol_ surface (PID file, control socket,
TaskManagerMessage IPC, REST contract) is unchanged — the split is a
process-topology change, not an interface change.

## Work that runs once per host

This section serves [AD-REQ9](#ad-req9-work-every-concurrent-ah-process-would-repeat-is-done-once-by-the-daemon).
It records the 2026-11-25 audit of `agents` at `705a90bf24`, which looked for
work that every concurrent `ah` process does on its own. The plan that
carries out the designs below is
[`milestones/2026-11-25-Single-Instance-Work.milestones.org`](../milestones/2026-11-25-Single-Instance-Work.milestones.org).

### What runs per session

An interactive `ah claude` session is four Agent Harbor processes, besides
the agent itself:

1. **The outer `ah claude`**: the recorder and live viewer. It is in-process
   on Linux (`agent_launchers.rs:3396`, `record.rs:10975`).
2. **The `__ah-supervise-command-tree` supervisor.** On Linux it has no idle
   wakeups; it blocks up to 86 400 s per pass (`command_supervisor.rs:587`).
3. **An inner `ah claude --no-record`** that waits on its child instead of
   exec'ing it. Request capture and the remote proxy keep it alive
   (`start.rs:5855`, `:6512-6534`).
4. **One `llm-api-proxy raw-tls-mitm-launch`.**

Every hook and status-line run that Claude Code makes is a further
short-lived `ah` process. The per-user daemon is shared by all sessions.

A session's own LLM proxy stays per session. That is a decision of record:
[Active-Proxy.md § V1 subprocess model](Active-Proxy.md) says "A pooled or
shared proxy is a separate future topology decision".
[Unified-Capture-Path.md](Unified-Capture-Path.md) UCP-Q3 keeps the device
token in the capture listener's process. The isolation argument holds too: a
shared proxy at the user's UID would expose every session's credentials and
secret-shielding map to any one agent. The audit therefore makes the proxy
quiet; it does not merge it.

### Measurements

**Production, nixos-ci-bare-002, 2026-11-25.** 32 cores, load 64. The sample
covers 37 live sessions on mixed pins, many of them working, over 120 s, read
from `/proc` (per-thread `stat` and `status`, and `io`); nothing was traced
or signalled.

| Process (count)        | CPU-s/min, median (sum) | Wakeups/s, median (sum) | Notes                                                                                                                                       |
| ---------------------- | ----------------------- | ----------------------- | ------------------------------------------------------------------------------------------------------------------------------------------- |
| daemon (1)             | 73.3                    | 10 124                  | 106 threads; 41 k read+write syscalls/s; `sqlx-sqlite` worker 23 % of its CPU; pool acquire waits > 2 s; slow `UPDATE agent_session_events` |
| wrapper processes (74) | 0.08 (36.0)             | 21.6 (11 588)           | p90 0.76, max 6.4 CPU-s/min (the working sessions)                                                                                          |
| proxy (37)             | 0.075 (3.1)             | 45.5 (1 802)            | 36 threads each                                                                                                                             |
| supervisor (37)        | 0.00                    | 0.0                     |                                                                                                                                             |

The 37 wrappers also held 70 TCP connections to the hub (`:39030`), besides
the daemon's own: about two per wrapper (R4 below).

**Idle sessions, xps-nixos, pin 25.** 12 cores; other users' work kept the
load at about 1.5–2. The bench (`bench/idle-sessions/`) runs N real `ah
claude` wrappers in an isolated home. Each wraps a stand-in agent that
answers `--version` and otherwise waits on its input, so every session is
idle. Each N is sampled for 120 s after a ten-minute settle; the first ten
minutes are the start-up burst MEM3 owns. Values are per process.

| Sessions sampled | Outer wrapper, CPU-s/min · wakeups/s | Proxy        | Inner + supervisor | Daemon, total | Per session, the daemon included |
| ---------------- | ------------------------------------ | ------------ | ------------------ | ------------- | -------------------------------- |
| 2                | 0.125 · 50.8                         | 0.030 · 44.6 | 0.000 · 0.1        | 0.26 · 146    | 0.29 · 169                       |
| 11               | 0.110 · 50.5                         | 0.030 · 44.6 | 0.000 · 0.1        | 0.45 · 163    | 0.18 · 110                       |
| 51               | 0.150 · 50.4                         | 0.040 · 44.7 | 0.000 · 0.1        | 2.00 · 516    | 0.23 · 105                       |

Each N started one session more than intended: a stray first session from
the bench's own trial run. The sampled counts are the real ones.

The table reads as follows:

- **An idle session's own cost is flat in N.** It is about 0.15–0.19
  CPU-s/min and 95 wakeups/s, almost all of it in the outer wrapper (R3 and
  R6 below) and the proxy (R7).
- **The daemon's cost grows linearly with N, from a base.** From 11 to 51
  sessions it is about 0.039 CPU-s/min and 9 wakeups/s per session (R1).
- **The outer wrapper's CPU rose by a third from 11 to 51 sessions.** Its
  wakeups did not. The cause is not yet explained.
- **Scaled to 116 idle sessions,** that is about 0.45 of a core and 12 000
  wakeups/s on Linux. That is before any transcript writes, before the agents
  themselves, and before FSEvents on macOS.

With the transcript writer running, the 51 sessions stayed idle while 20
other transcripts under the shared `~/.claude/projects` were appended to:

| Appends/s to other sessions' transcripts | Outer wrapper | Proxy        | Daemon     |
| ---------------------------------------- | ------------- | ------------ | ---------- |
| 0                                        | 0.150 · 50.4  | 0.040 · 44.7 | 2.00 · 516 |
| 20                                       | 0.115 · 50.3  | 0.030 · 44.7 | 1.58 · 494 |
| 100                                      | 0.180 · 50.3  | 0.045 · 44.7 | 2.25 · 514 |

On Linux, pin 25's interest filter
([AHR-Event-Fusion.md § Discovery wakeups](AHR-Event-Fusion.md)) keeps
appends to another session's transcript from starting a pass. The wrappers'
wakeups therefore do not grow with M here. Their CPU grows a little: at
100 appends/s each wrapper still reads and matches every event, and that
adds about 0.03–0.06 CPU-s/min per wrapper. The kernel still queues every
event to every wrapper's inotify instance. On macOS that delivery is
`fseventsd`'s work, so the filter cannot remove it, and that is the trigger
this requirement answers.

**After the first milestones, xps-nixos, 2026-11-26.** The same bench, with
two fixes. First, every process of a run is now the binary under test: tmux
starts each session through a login shell, and `~/.zshenv` exported the
installed pin's `AH_BIN`, so before the fix only the outer wrapper was the
build being measured. The pin 25 tables above ran pin 25 throughout and stand
as they are. Second, each run now ends its own daemon. Three release builds
were measured at exactly 1, 10 and 50 sessions, with the load at 1.3–2.4:
`35c3558425` (before any milestone), `fe5e577700` (RA-M1a alone) and
`42c30129ed` (RA-M1a, RA-M2, RA-M5 and RA-M8).

| 50 idle sessions                     | Before       | RA-M1a       | RA-M1a + M2 + M5 + M8 |
| ------------------------------------ | ------------ | ------------ | --------------------- |
| Outer wrapper, each                  | 0.090 · 50.8 | 0.070 · 50.4 | 0.075 · 37.3          |
| Proxy, each                          | 0.040 · 44.7 | 0.030 · 44.7 | 0.000 · 0.0           |
| Daemon                               | 1.88 · 484   | 1.12 · 235   | 1.27 · 232            |
| Daemon read+write syscalls/s         | 307          | 135          | 138                   |
| All Agent Harbor processes           | 8.50 · 5 269 | —            | 4.99 · 2 104          |
| Per session, the daemon included     | 0.17 · 105   | —            | 0.10 · 42             |
| Threads per session (all four roles) | 71           | 71           | 36                    |

With the transcript writer, the daemon's cost at 50 sessions:

| Appends/s to other sessions' transcripts | Before           | RA-M1a           | RA-M1a + M2 + M5 + M8 |
| ---------------------------------------- | ---------------- | ---------------- | --------------------- |
| 0                                        | 1.61 · 504 · 310 | 0.98 · 232 · 128 | 1.09 · 234 · 136      |
| 20                                       | 1.77 · 473 · 296 | 1.06 · 206 · 98  | 1.08 · 200 · 104      |
| 100                                      | 1.88 · 490 · 306 | 1.06 · 219 · 124 | 1.29 · 218 · 131      |

Values are CPU-s/min · wakeups/s, and read+write syscalls/s for the daemon
under load. The tables read as follows:

- **RA-M1a halves the daemon's work.** At 50 sessions it does about 40 %
  less CPU, 51–56 % fewer wakeups and 56–67 % fewer read+write syscalls,
  idle or under load.
- **RA-M5 removes the proxy's idle cost entirely.** An idle proxy now makes no
  wakeups, on 5 threads instead of 15.
- **RA-M8 halves the threads per session,** from 71 to 36. It also takes a
  quarter off the wrapper's wakeups.
- **Across the host, an idle session now costs 0.10 CPU-s/min and 42
  wakeups/s, down from 0.17 and 105.** The outer wrapper's 37 wakeups/s are
  the largest remaining part (R3 and R6 below, RA-M4).
- **Since RA-M1b and RA-M7b, only the daemon writes `daemon.sqlite` while it
  answers.** Wrappers and proxies hold no writable pool, run no migration and
  hold no descriptor at idle; they write the file themselves only when no
  daemon answers, or when an older daemon declines as version skew. Not
  closed: a wrapper or a proxy still opens the file for the instant of a read
  (presence, the injection queue, the cached limit windows, the wait gate). The
  plan's RA-M7b entry
  (`milestones/2026-11-25-Single-Instance-Work.milestones.org`) names that
  residual and what closes it.

The milestones' own readings are in their entries in the plan: RA-M2 and
RA-M8 for launches, RA-M6 (a liveness check, 29.5 ms to 16 µs on a host with
1 442 processes) and RA-M10 (about 240 TLS handshakes an hour per remote-mode
session before).

### Findings, ranked by cost × N

The rank is the cost per instance times the number of instances on a host
with N sessions. Where a cost could not be measured, it is computed from the
code; the "Evidence" column says which.

| #   | What is repeated                                                                                                                                                                                                                                                                                                                                                                                                                                           | Where                                                                                                                                                                                                                                                                          | Rate at idle                                                                | Scaling                                           | Evidence                                                                    | Single-instance design                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                  |
| --- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | --------------------------------------------------------------------------- | ------------------------------------------------- | --------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| R1  | Every session writes the daemon's database itself, and every event becomes several separate durable commits: a checkpoint heartbeat every 15 s per recorder; `ensure_row` and `bump_acknowledged_seq` per append; one unbounded `tokio::spawn` per event; about 100 connections from other processes on one WAL (each wrapper's pool of up to 10, the proxy's account-limit sink, monitors), and a 1 s `data_version` watcher to notice the foreign writes | `ah-agent-activity/src/checkpoint_publisher.rs:26`; `ah-server/src/recorder.rs:257-262`, `:1776`, `:1881`, `:2213`; `ah-local-db/src/connection.rs:79-84`; `run_sessions.rs:363`; `llm-api-proxy/src/account_limits.rs:141-190`; `ah-local-db/src/account_limit_changes.rs:50` | 1/15 s per session, plus each event                                         | N × events; lock waits grow faster than N         | measured (production daemon above)                                          | The daemon is the only writer of `daemon.sqlite`. Each session's writes are batched into group commits under `synchronous=FULL`: the operator's rule for the hub, "let's try batching first and reassess", applies here too. The batching uses `ah-local-db`'s group committer from HHP-M5 (its grouped high-water-mark bump and its background WAL checkpoint). The daemon holds a session's liveness from its open link, persists a checkpoint only when it changes, and bounds its per-event work. Wrappers, monitors and the proxy send their writes to the daemon. |
| R2  | Each session hashes its whole workspace at launch, and nothing is shared with sessions on the same repositories: up to 898 421 files, 1–13 minutes and 8 threads per wrapper. The stat cache is a per-process static that expires after 60 s                                                                                                                                                                                                               | `ah-rest-server/src/session_git.rs:518`, `:1165`, `:1620`; `run_sessions.rs:1345`                                                                                                                                                                                              | once per launch, for minutes                                                | N × workspace size                                | measured (production logs)                                                  | The daemon keeps one fingerprint table per repository, keyed by HEAD and the index's stamp, and every session seeds from it. Routed to EXIT2 and MEM3, which own this code.                                                                                                                                                                                                                                                                                                                                                                                             |
| R3  | Each recorder polls each transcript it follows every 50 ms (four file operations on the blocking pool each tick), and polls a stop flag at 20 Hz                                                                                                                                                                                                                                                                                                           | `ah-agents/src/session_watchers/claude_code.rs:1240-1278`, `mod.rs:158`; `recorder_ingest.rs:6795`; the same loop for Codex, Gemini, Qwen, Grok, Copilot                                                                                                                       | 20 Hz + 20 Hz                                                               | N × followed files                                | measured (most of an idle wrapper's wakeups)                                | A change nudge on the daemon discovery channel ([AHR-Event-Fusion.md § Discovery wakeups](AHR-Event-Fusion.md)), or inotify on the one file, with a slow backstop. Owned by the discovery move (IDLE2b).                                                                                                                                                                                                                                                                                                                                                                |
| R4  | In remote-proxy mode, each foreground wrapper polls the hub's account limits every 30 s. All of them get the same answer. Each wrapper also holds its own event stream from the hub, only for usage records. That stream sends no cursor, so every reconnect replays the session's whole history, and when the hub has no live broadcaster it ends and reconnects on back-off                                                                              | `ah-tui/src/view_model/account_popup.rs:47`, `:388`; `record.rs:13479`; `ah-cli/src/agent/remote_llm_proxy/usage_feed.rs:139-185`; hub: `handlers/account_limits.rs:1421`, `handlers/sessions.rs:13873`, `:14039`, `:14171`                                                    | 1/30 s per wrapper; a held stream, with replays at 250 ms → 5 min back-off  | N × hosts at the hub                              | measured (70 hub connections from 37 wrappers); request rates from the code | Wrappers subscribe to the daemon. Account limits come from the daemon's relay, which already shares one upstream stream per query (`ah-rest-server/src/account_limits/relay.rs:28`). Usage comes from one multiplexed daemon subscription that resumes from a cursor. The hub endpoint takes a cursor and a usage-only filter for the fallback.                                                                                                                                                                                                                         |
| R5  | Each short-lived `ah` started by a Claude hook or status-line run pays a full start: a 293 MB binary through a shell wrapper, a tokio worker per CPU, config resolved twice, the config schema compiled, and `reap_orphaned_processes`, which reads every lease file (38 leases, 1.7 MB, 27 k members)                                                                                                                                                     | `ah-cli/src/main.rs:184-800`; `ah-cli/src/config.rs:698`, `:732`; `config-core/src/loader.rs:27-45`; `ah-background-proc/src/lease.rs:801`; hooks `ah-agents/src/claude.rs:1155-1180`, `:2274-2304`                                                                            | per Claude status update (≤ 1 per 300 ms) and per turn                      | N × activity × leases ≈ N²                        | code; the start floor measured (0.10–0.16 s, ≈ 60 ms CPU)                   | The daemon sweeps orphaned leases once per host, not each process at start. Commands that only talk to the recorder (`agent status-line`, `agent fs snapshot --activity/--subagent`, `agent turn-boundary`) dispatch before the runtime, the config and the sweep.                                                                                                                                                                                                                                                                                                      |
| R6  | Every idle session keeps per-session timers: two vt100 parsers rebuilt and fed up to 32 KiB, twice a second; the screen classified every second; a relay heartbeat at 4 Hz and its watchdog thread at 4 Hz; the background-control accept loop at 4 Hz; anti-halting at 2 Hz; the fusion flush at 1 Hz                                                                                                                                                     | `ah-tui/src/native_tui_question_pipe.rs:416-431` → `ah-agents/src/native_tui_question.rs:110-147`; `record.rs:12953`, `:13441`, `:13446`, `:13473`; `live_relay.rs:42`, `:452`; `ah-background-proc/src/control.rs:599-608`; `live_anti_halting.rs:1341`                       | ≈ 66 timer wakeups/s per wrapper with R3                                    | N                                                 | measured                                                                    | Not shared state, but the per-session floor × N. Each check runs on the event that can change its answer (new PTY bytes, a command starting, the next deadline), not on a timer.                                                                                                                                                                                                                                                                                                                                                                                        |
| R7  | Each proxy polls two shutdown flags (accept loop 100 ms, each client's writer 50 ms) and runs a tokio worker per CPU. In remote mode it also opens a new TCP+TLS connection to the remote proxy every 15 s to read capture records                                                                                                                                                                                                                         | `llm-api-proxy/src/notification_socket.rs:1176`, `:1218`, `:1326`; `main.rs:1615`; `remote/traffic_report.rs:51`, `:353`; `remote/relay.rs:1793`                                                                                                                               | 30 timer fires/s; 1 TLS handshake/15 s                                      | N                                                 | measured (45 wakeups/s per proxy)                                           | A cancellation token in the `select!`, so there are no idle wakeups; two workers for `raw-tls-mitm-launch`; the traffic report on a kept-alive connection, or carried by the daemon's link (R4).                                                                                                                                                                                                                                                                                                                                                                        |
| R8  | Each wrapper builds an in-memory SQLite database and runs all 98 migrations on it, plus repository and workflow enumerators that a recording never reads. Each launch also probes `claude --version` three to five times                                                                                                                                                                                                                                   | `ah-cli/src/tui.rs:3025-3105` (from `agent_launchers.rs:4513`); `start.rs:220`, `agent_launchers.rs:741`, `remote_llm_proxy.rs:1456`, `ah-agents/src/claude.rs:2182`, `:732`                                                                                                   | per launch: 0.55–0.72 s for migrations; ≈ 140 ms wall / 40 ms CPU per probe | N launches                                        | measured (logs; the probe timed)                                            | Recording builds no catalogue it does not read. The version is probed once per launch and cached host-wide, keyed by the binary's path, inode and modification time; the daemon serves the cache.                                                                                                                                                                                                                                                                                                                                                                       |
| R9  | When an agent runs `ah agent notifications`, the monitor polls the daemon's notification queue every 250 ms and sends a presence heartbeat every 5 s (two durable UPSERTs). The recorder's injection peek polls the same queue every 500 ms                                                                                                                                                                                                                | `ah-cli/src/agent/monitor.rs:142`; `ah-notification-routing/src/agent_session_presence.rs:64`; `ah-tui/src/notification_inject.rs:113-115`                                                                                                                                     | 4 Hz + 1/5 s per monitor                                                    | N                                                 | code (no long-lived monitor was running on the sampled hosts)               | The daemon writes every queue row, so it pushes "queue S changed" on the monitor's one open connection. Presence is that connection being open.                                                                                                                                                                                                                                                                                                                                                                                                                         |
| R10 | `sysinfo`'s `refresh_processes_specifics(ProcessesToUpdate::Some(&[pid]))` reads all of `/proc` and every task directory before filtering to the one pid (≈ 15 000 syscalls on a host with 1 560 processes and 9 300 threads). Callers assume it is cheap: the ZFS workspace owner heartbeat every 5 s, the ancestry checks in `detach.rs`, `rest_branch_cmd.rs`, `daemon/footprint.rs`                                                                    | `ah-cli/src/agent/workspace.rs:246-262`, `:561-575`; `detach.rs:218`, `:270-340`; `rest_branch_cmd.rs:1193-1214`; `daemon/footprint.rs:515-530`                                                                                                                                | 1/5 s per ZFS session; per call elsewhere                                   | N × (P + T): quadratic, since P and T grow with N | code (`sysinfo` 0.32.1 `unix/linux/process.rs:657`, `:722-800`)             | A pidfd and one `/proc/<pid>/stat` start-time read per check; no daemon is needed. The thread count T is itself inflated by a tokio worker per CPU in every `ah` process (R5, R7).                                                                                                                                                                                                                                                                                                                                                                                      |
| R11 | Stall diagnosis rescans the whole process table once per tree level, three reads per process; a resume by id reads every descriptor of every process of the user                                                                                                                                                                                                                                                                                           | `ah-proc-inspect/src/linux/inspector.rs:230-275`; `ah-agents/src/session_watchers/native_session_owner.rs:151-166`, `:729-785`                                                                                                                                                 | per stall diagnosis; per resumed launch                                     | N × P under load; P × descriptors per launch      | code                                                                        | A descent through `/proc/<pid>/task/<tid>/children`. The resume ownership check is asked of the daemon's registry map (see the discovery move).                                                                                                                                                                                                                                                                                                                                                                                                                         |

Not ranked, because nothing was measured and they carry risk rather than cost:

- **Claude's OAuth refresh.** Every `claude` process of one account refreshes
  the token in the shared projection home itself
  (`start_host_home_projection.rs:16-21`). If Claude Code does not lock and
  re-read the file before refreshing, refresh-token rotation can sign out its
  siblings. A daemon-held refresh needs an external refresher in Claude Code,
  or the remote proxy.
- **The 401 per process per session-token expiry.** Each hub client takes one
  401 per expiry before its locked refresh adopts the renewed token
  (`login/renewal.rs:108-150`). This costs nothing else.

### Already done once per host

The audit checked these, and they need no change:

- **Daemon background jobs:** the upgrade check (30 s), the session-list sync
  with the hub, vault sync, the reconciler (60 s), the operations,
  command-dispatch and prewarm workers, the leak sweeper and the recording
  upload.
- **On the remote proxy host, once per host:** the switch-queue poll, the
  custody and CA watch, the context-ask poller and the refused-account
  re-check (`serve-remote`).
- **The daemon's recorder process table**, cached for 2 s
  (`handlers/sessions.rs:3021`), which is the model R10 and R11 should follow.
- **Wrapper config:** there is no hot reload and no watch in the wrapper.
- **Git fetches:** none per session; the daemon's repository state fetcher
  does them.
- **No per-session work for:** model catalogues (static), Nix, repro and
  devenv evaluations (none on the launch path), and tmux (one
  `display-message` at launch).

### Owned elsewhere

These items are left out of this plan, because their owners hold them:

- **Native-session discovery watching**
  ([AHR-Event-Fusion.md § Discovery wakeups](AHR-Event-Fusion.md)), and what
  its move to the daemon must also take:
  - the full root walk on every pass;
  - the 120 s safety rescan in every wrapper;
  - the Claude registry re-read on every pass, which is O(N²) since each
    wrapper checks every session;
  - the 150 ms stop check;
  - the shared SQLite stores of OpenCode, ZCode and Cursor, which every write
    wakes in every wrapper, and whose watchers re-read the whole session
    every 50 ms;
  - R3.

  This is IDLE2b of the idle-CPU campaign, owned by `ingest-watch`.

- **R2:** owned by EXIT2 and MEM3.
- **The PTY capture loop, the `/proc` containment walk, the OSC buffer and
  the exit-path waits:** fixed. Their remainders are backlog item IDLE4(c):
  - the full-table fallback on kernels without `PROC_CHILDREN`;
  - the macOS supervisor's 250 ms tree walk;
  - the PTY loop's 100 Hz sleep after a slave hangup.

### Order of work

The daemon at nixos-ci-bare-002 already spends 1.2 cores on 37 sessions, most
of it waiting on its database (R1). Everything else this section moves to the
daemon adds load to it, so R1 comes first. Its batching shares HHP-M5's
committer in `ah-local-db`, which the hub's ingest uses, and it reaches its
gain only when the other writers stop writing the file directly: that was
HHP-M5's own measurement. The local items (R5 to R8, R10, R11) have no such
dependency and run in parallel with it. R4 and R9 wait for R1, because both
add subscriptions to the daemon.

## Effect on related specs

This spec **augments** rather than replaces existing documents.
Required updates (out of scope here, listed for traceability):

- **[Local-Mode.md](Local-Mode.md)** — short revision: "All `ah`
  commands talk to a per-user daemon (see Auto-Daemonization). The
  daemon owns SQLite writes, REST hosting, and recording aggregation;
  the CLI invokes a thin RPC client."
- **[Remote-Mode.md](Remote-Mode.md)** — short revision: "Remote
  mode does not bypass the local daemon; the daemon proxies
  TaskManager calls to the remote server and aggregates locally
  produced recording events for upstream streaming."
- **[State-Persistence.md](State-Persistence.md) §_Relationship to
  Prior Drafts_** — must be revised. The local daemon is back, but
  in a different role: SQLite remains the canonical source of truth;
  the daemon is the **sole writer** to it. CLI processes that
  previously wrote directly now do so via the daemon's RPC.
- **[ACP.md](ACP.md)** — the _Roles and Transports_ and _Logging &
  Clean Shutdown_ sections currently describe daemon spawn/idle
  behavior specific to `ah acp`. Those mechanics now live in this
  document; ACP.md should retain the protocol-level content and
  reference Auto-Daemonization for the daemon lifecycle.
- **[Agent-Harbor-GUI.md](Agent-Harbor-GUI.md) §_WebUI Process
  Management_** — `ah webui` becomes an alias / thin wrapper that
  starts the per-user daemon with the on-demand spawn
  (`ah daemon serve --daemon-child`, AD-REQ7); the PID-file path moves to
  `server.pid` (with a deprecation period accepting `webui.pid` as
  fallback for older GUI builds).
- **[REST-Service/API.md](REST-Service/API.md)** — add the AHR
  streaming endpoints described above and the
  `GET /api/v1/metrics/tokens` SSE endpoint already anticipated by
  the tray spec.

## Compatibility and migration

- **`ah acp server`** is preserved as a thin alias: it does the
  daemon discovery + spawn + bridge that today's command does, but
  the spawned process is the unified daemon. The CLI flags
  (`--daemonize`, `--idle-timeout`, `--remote-server`,
  `--endpoint`) keep their current meaning. Test fixture
  `AH_ACP_TEST_INPROC_DAEMON` ([`acp.rs:1205`](../crates/ah-cli/src/acp.rs))
  is generalized to `AH_DAEMON_INPROC` so the same in-process
  test pattern applies to all daemon-bearing tests.
- **`ah webui`** continues to work for users / GUIs that depend on
  the `webui.pid` location. The new daemon writes both
  `server.pid` and (during the deprecation window) a compatible
  `webui.pid` shim with the same JSON shape.
- **CLI behavior change**: commands that previously made direct
  SQLite writes now route through the daemon. For most users this
  is invisible; for tests and tooling that opened the SQLite file
  directly, an explicit `--no-daemon` escape hatch is provided
  (errors loudly and writes to SQLite directly, in a single-writer
  guard mode).
- **Version skew**: the PID file's `version` field lets the CLI
  detect a stale daemon spawned by an older `ah` binary. Policy: if
  CLI and daemon major versions differ, the CLI requests a graceful
  daemon shutdown (a control-socket `Shutdown` RPC) and respawns
  itself. Within a major version, forward compatibility is
  required.
- **Version skew with upstream servers** (decided by the operator,
  2026-11-18): the daemon and an upstream server of
  another build follow AD-REQ8 and
  [REST-Service/API.md § Hub/client version compatibility](REST-Service/API.md#hubclient-version-compatibility);
  the local CLI-and-daemon rule above is unchanged.

## Testing

The ACP spec already exercises the daemon-spawn pattern this design
inherits. The new spec inherits and extends those tests:

- **In-process daemon for tests**: the existing
  `AH_ACP_TEST_INPROC_DAEMON` flag becomes `AH_DAEMON_INPROC`. When
  set, the CLI launches the daemon's main loop in-process via
  `tokio::spawn` instead of `setsid()`-detaching. This makes
  end-to-end tests deterministic without requiring real subprocesses.
- **Spawn / discovery / stale-socket cases**: port the existing
  `acp.rs` test patterns to a `daemon.rs` unit-test module. Each of
  `Auto`/`Never`/`Disabled` `DaemonizeMode` variants is tested for
  the "missing socket", "stale socket (ECONNREFUSED)", and "valid
  daemon already running" cases. Regression coverage also verifies that
  a live PID with a missing control socket is terminated before respawn,
  and that socket cleanup does not remove a replacement socket file.
- **Idle-timeout integration test**: spawn the daemon with
  `--idle-timeout=2s`, send one task, verify `ah server status`
  reports `running`, idle for 2 s, verify the daemon exits and
  cleans up the PID file + sockets.
- **Foreground reconnection**: launch a long-running mock agent
  reporting `TaskManagerMessage::SessionEvent`s, kill the daemon
  mid-stream, observe the recorder retry, observe the next event
  spawn a new daemon, verify the session is adopted with no loss.
- **AHR upstream streaming**: with a mock remote server, run a
  session and verify every event reaches the remote append endpoint
  in order; kill the network mid-session and verify the daemon
  resumes from the last acknowledged offset on reconnect.
- **Tray feed**: with two simulated active sessions emitting token
  events, verify `GET /api/v1/metrics/tokens` (SSE) emits a snapshot
  matching the tray's `TrayActivity` shape every ~2 s.
- **Automatic fleet enrollment**: against a real `ah server` (no mocks below
  the LLM), start the daemon with no platform session and assert the server's
  executor list is empty; run `ah login` against that server and assert the
  executor appears, `source=auto`, without any operator enrollment (no
  unattended `ah login`, no `ah login` enrollment subcommand); stop the
  daemon and assert the executor transitions to offline; restart and assert the
  **same** executor id returns rather than a second row.
- **Reconciliation on logout**: with a live auto-enrollment, run `ah logout`
  and assert the connection loop is torn down, the identity material under
  `$STATE/.../<name>/` is wiped, and an operator-installed row on the same host
  is left untouched.
- **Offline tolerance**: with a platform session pointing at an unreachable
  server, assert `ah task` still runs a local session to completion and that
  the enrollment failure is visible in `ah login status` and nowhere else.
- **Resident modes**: `ah server autostart enable` then `status` reports
  `run_at_startup: true`, `enabled`, and names a per-user registration; the
  registration's program path is rewritten after the binary moves; `disable`
  sets `run_at_startup: false` and leaves the registration in place, and the
  service's own `ExecStart` then exits 0 without starting a daemon, while with
  the setting on it brings a daemon up and keeps it running.
  `ah server remote-tasks disable` drops the automatic
  enrollment while leaving the platform session, credential sync, and
  cross-machine attach working. No step in either command prompts for
  elevation, and with both modes off every local feature still works through
  on-demand spawn.
- **Fleet tray scope**: with one local session and one session on a second
  (container-backed) executor enrolled with the same server, assert the local
  `/api/v1/metrics/tokens` stream reports `scope: "fleet"` and `activeAgents:
2`; kill the upstream connection and assert it degrades to `scope: "local"`,
  `degraded: true`, `activeAgents: 1` without dropping the stream.
- **Cross-platform**: Linux is the reference; macOS uses the same
  paths; Windows is in scope (operator, 2026-11-18): the control channel
  is a named pipe (`\\.\pipe\agent-harbor-<user>-control`, ACL'd to the
  user), Tier 1 submits launches over it, and the tray has parity. Before
  that lands Windows is documented as "named-pipe equivalent + manual
  daemon start" until the `setsid()` equivalent lands (matching
  today's ACP coverage, [`acp.rs:1071–1079`](../crates/ah-cli/src/acp.rs)).

## Open questions

1. **Two PID files during deprecation.** Should the daemon write
   both `server.pid` and `webui.pid` (compatible-shape) or only
   `server.pid` while the GUI Electron code is updated? Lean
   toward the dual-write because the GUI's existing PID-file logic
   ([Agent-Harbor-GUI.md](Agent-Harbor-GUI.md) §_Process Discovery
   and Spawning_) is content with finding _any_ live process at
   `webui.pid`'s recorded port.
2. **Per-tenant daemons in shared environments.** On a multi-user
   workstation each user gets their own daemon, fine. On a build
   server invoked via `sudo -u ci ah …`, the CI user gets their own
   daemon. Edge case: containers where the home directory is
   ephemeral — should we prefer `/tmp/ah-<uid>/daemon.sock` in
   detected ephemeral environments? Defer to follow-up.
3. **Graceful daemon upgrade.** A new `ah` binary is installed while
   the old daemon is running. Today the CLI version-bumps cause a
   shutdown + respawn. Could we instead support hot-handoff where
   the new daemon binds replacement sockets and the old daemon
   forwards one final batch? Almost certainly out of scope until
   demand is clear.
4. **Regime A vs Regime B (memory-driven).** _Resolved 2026-11-18: operator
   chose Regime A (see "Decision: Regime A"). Original text:_ _Resolution depends on
   measurement, not design taste._ See _Memory footprint and idle
   strategy_ above. Until numbers exist for the three load points
   on Linux/macOS/Windows, the spec keeps the 24 h idle-shutdown
   default (cheap to back out of) and defers the tier-1/tier-2 work
   behind a feature flag. A short benchmarking task should be
   scheduled before any Tier-1 implementation begins.
5. **Streaming AHR through the remote-mode daemon when the
   client is also remote.** If a user runs `ah` on machine A
   pointing at `ah serve` on machine B, the local daemon on A is
   still useful for tray data and crash buffering. Confirm the
   protocol doesn't accidentally produce two recording streams (one
   from A's daemon, one from the agent on B). Resolution: in
   remote mode, foreground agents always run on B (the executor);
   A's daemon does not aggregate their events, only proxies CLI
   RPCs.

## References

- Existing implementation: ACP daemon
  [`crates/ah-cli/src/acp.rs`](../crates/ah-cli/src/acp.rs)
  (spawn, idle loop, socket cleanup).
- Existing implementation: webui PID file + port discovery
  [`crates/ah-cli/src/webui.rs`](../crates/ah-cli/src/webui.rs).
- Existing implementation: TaskManagerMessage wire format
  [`crates/ah-core/src/task_manager_wire.rs`](../crates/ah-core/src/task_manager_wire.rs).
- TaskManager trait
  [`crates/ah-core/src/task_manager.rs`](../crates/ah-core/src/task_manager.rs).
- Local vs remote construction sites in TUI
  [`crates/ah-cli/src/tui.rs`](../crates/ah-cli/src/tui.rs).
- AHR event recording
  [`crates/ah-rest-server/src/ahr_events.rs`](../crates/ah-rest-server/src/ahr_events.rs)
  and the format spec [ah-agent-record.md](ah-agent-record.md).
- Executor / coordinator analogue:
  [Executor-Enrollment.md](Executor-Enrollment.md),
  [Multi-OS-Testing.md](Multi-OS-Testing.md)
  §_Connectivity Layer — QUIC Control + SSH over CONNECT_.
- Tray icon contract: [Agent-Harbor-GUI.md](Agent-Harbor-GUI.md)
  §_Animated Tray Icon_ and §_Data source_.
- Today's ACP daemon contract: [ACP.md](ACP.md)
  §_Logging & Clean Shutdown_ and §_TaskManager Event Pipeline_.

## Implementation

- [`crates/ah-server`](../crates/ah-server): Core daemon process, PID file lifecycle, control socket, and idle shutdown
- [`crates/ah-server/src/spawn.rs`](../crates/ah-server/src/spawn.rs): Daemon spawn implementation, detachment, and readiness signaling
- [`crates/ah-server/src/client.rs`](../crates/ah-server/src/client.rs): Client discovery routines, socket probing, and auto-spawn triggers
- [`crates/ah-rest-server`](../crates/ah-rest-server): Per-user REST/SSE daemon server implementation
- [`crates/ah-local-db`](../crates/ah-local-db): Persistent SQLite storage for daemon state and session records

## Key Integration Tests

- [`crates/ah-cli/tests/daemon_lifecycle.rs`](../crates/ah-cli/tests/daemon_lifecycle.rs): Full daemon spawn, PID file management, and shutdown cycle
- [`crates/ah-cli/tests/daemon_discovery.rs`](../crates/ah-cli/tests/daemon_discovery.rs): Automatic daemon spawning upon stale or missing socket discovery
- [`crates/ah-server/tests/readiness_handshake.rs`](../crates/ah-server/tests/readiness_handshake.rs): Daemon socket readiness and startup handshake verification
- [`crates/ah-cli/tests/daemon_installed_version_activation.rs`](../crates/ah-cli/tests/daemon_installed_version_activation.rs): Package manager version activation and hot handoff
- [`crates/ah-cli/tests/daemon_test_run_binding.rs`](../crates/ah-cli/tests/daemon_test_run_binding.rs): A daemon an `ah` command auto-starts under the test harness ends when its test-run owner is `SIGKILL`ed and when its test home is removed; outside the harness it does neither (§ Test-run binding)
- [`crates/cargo-test-catalog/tests/check_test_daemons.rs`](../crates/cargo-test-catalog/tests/check_test_daemons.rs): The suite guard names and stops a daemon of its own run that outlived its test, fails, and leaves other runs' daemons alone; it names a daemon of the run on the user's own state or log; each case also through the `ps` path used without `/proc`
- [`crates/ah-cli/tests/daemon_refuses_primary_state_under_test.rs`](../crates/ah-cli/tests/daemon_refuses_primary_state_under_test.rs): Under the test harness `ah server start` refuses the user's own state directory and the user's own `daemon.log` before creating either, and starts on an isolated home (§ Test-run binding)
