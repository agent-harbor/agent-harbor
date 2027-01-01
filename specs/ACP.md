# Agent Harbor ACP Behavior (Authoritative Reference)

This document captures how Agent Harbor implements the Agent Client Protocol (ACP) when acting as a **server** or as an **ACP-aware client**. It consolidates requirements from `ACP.server.status.md`, `ACP.client.status.md`, `ACP.extensions.md`, and the sandbox / FS snapshot specs to describe the expected end-to-end behavior going forward.

> **SC32 note**: as of the SC32 _Unified-RunningAgent-Trait_ campaign, the hybrid ACP server is being expressed in terms of the [`RunningAgent`](RunningAgent.md) trait. The legacy `AcpAgentHandle` API is still live and the contracts in this document are unchanged; the trait is an additive layer that lets clients address ACP sessions, PTY sessions, and remote-VM sessions through one Rust surface. See `RunningAgent.md` for the trait, the capability matrix, and the new `POST /sessions/{id}/input | /model | /permissions/{req_id}` endpoints.

---

## Roles and Transports

- **Server:** `ah server` (launched directly or via `ah acp --daemonize auto`) exposes ACP over Unix domain socket and stdio. It routes sessions to downstream ACP agents (`--acp-agent-cmd` / standard agents) and rewrites model lists with per-agent prefixes.
- **Client tunnel:** `ah acp` is a thin stdio ↔ UDS/WebSocket tunnel used by IDEs/CLIs; it must keep stdout JSON-only and log to files.
- **TCP listener:** the standalone `ah-rest-server` opens a WebSocket ACP listener at `[acp] bind_addr` (default `127.0.0.1:3031`) when its `--config` file sets `[acp] enabled = true`. The server does not start with this listener unless every connection must sign in, on loopback too: a key or JWT secret of the server is set, with an auth policy other than anonymous ([REST-Service/API.md § Security, "Listener"](REST-Service/API.md)).
- **Provider sessions as ACP agents:** `ah acp agent <provider>` is an ACP **agent** on stdio that drives a provider's cloud or web session underneath ([§ Provider sessions as ACP agents](#provider-sessions-as-acp-agents)).

### Provider sessions as ACP agents

Agent Harbor wraps each provider's cloud or web session as an ACP agent ([Claude-Code-Web.md](3rd-Party-Agents/Claude-Code-Web.md) CLD-REQ20): `session/new` prepares a provider session, `session/prompt` sends a user message, the provider's events stream back as `session/update`, and a pending provider approval becomes `session/request_permission`. Every ACP client (Agent Harbor's sessions, TUI and WebUI, `ah acp client`, an access point's `--acp-agent-cmd`, editors, scripts) then drives a cloud session as it drives a local agent.

- **The adapters** are `ah acp agent claude-web` (Claude Code for web through the cloud-session API, [§ Design: cloud sessions as an ACP agent (CLD-M13)](3rd-Party-Agents/Claude-Code-Web.md#design-cloud-sessions-as-an-acp-agent-cld-m13)) and `ah acp agent chat --service <service>` (the WebUI chat providers of `ah ask`, [§ Design: WebUI chat providers as ACP agents (CLD-M14)](3rd-Party-Agents/Claude-Code-Web.md#design-webui-chat-providers-as-acp-agents-cld-m14)). Their stdout is JSON-RPC only and they log to files, as `ah acp client` does.
- **Parameters** a client may pass are under `_meta["agent.harbor"]` ([ACP.extensions.md § Provider sessions](ACP.extensions.md#provider-sessions-_metaagentharborcloud)); state and usage-limit changes arrive as `session_info_update`s with `_meta["agent.harbor"]`.
- **Credentials.** An adapter is Agent Harbor's own program, not a third-party agent: it starts no agent process and holds no login of its own. The provider account is chosen by the provider's own policy when the session is prepared (for Claude Code web, the account depletion policy and preflight gate of CLD-REQ5 and CLD-REQ10 at `session/new`), so [§ Credentials](#credentials)'s rule that selection precedes the work holds: nothing reaches the provider on an account that selection did not choose. An ACP client or access point that starts the adapter selects no account for it, as for any adapter that names no agent Agent Harbor knows.
- **Lifetime.** An access point pools and retires an adapter as any other ([§ Adapter Process Lifetime](#adapter-process-lifetime)); the provider session outlives the adapter and is attached to again with `session/load` where the provider supports it.
- **Live event capture & attach across all cloud and web providers:** [Cloud-Session-Event-Capture.md](Cloud-Session-Event-Capture.md) (`CACP-REQ1..6`) specifies how cloud coding sessions and `ah ask` web-chat sessions support both `session/new` and `session/load` attach/replay while normalizing events into `events.ahr` and WebUI SSE.

> **Daemon lifecycle (spawn / idle shutdown / discovery)** is shared with the
> rest of the CLI under [Auto-Daemonization](Auto-Daemonization.md). The ACP
> server reuses the same per-user daemon, sockets, and idle-timer logic
> described there; this document only specifies ACP protocol-level behavior.

---

## Session Creation & Workspace Preparation

1. **When `session/new` arrives** (from an ACP client):
   - The server selects the downstream agent (by model prefix or default).
   - It selects the session's account before any adapter process starts ([§ Credentials](#credentials)).
   - It **prepares a writable workspace** for the session using `prepare_workspace_with_fallback` (FS snapshots spec):
     - Provider chosen automatically (ZFS/Btrfs/AgentHarborFS/Git; falls back to in-place only if explicitly configured).
     - The working copy is mounted so the agent **sees the original repo path** (Cow overlay) whenever supported; otherwise a worktree path is used.
     - A `cleanup_token` is recorded to allow deterministic teardown.
   - Session state stores: snapshot provider, working copy mode, exec path, cleanup token, sandbox policy.
2. **No workspace?** If snapshotting is disabled (`fs-snapshots=disable`) and working copy is in-place, the server still records that choice but does not copy the FS.

### Session ids

ACP lets the agent choose a session's id: the `sessionId` of the
`session/new` response is the agent's
([Session Setup](https://agentclientprotocol.com/protocol/session-setup#creating-a-session),
`NewSessionResponse` in the [schema](https://agentclientprotocol.com/protocol/schema#newsessionresponse)).
An ACP server pools adapter processes and serves several clients' sessions
from one adapter, so it gives each client a session id of its own, unique
across the server, and keeps the adapter's id behind it:

- The server answers the client's `session/new` with its own id, and offers
  that id to the adapter in `params._meta.sessionId`. An adapter may adopt it
  (Agent Harbor's `mock-agent` does) or choose its own (`claude-agent-acp`
  ignores `_meta.sessionId`); both are served.
- The server keeps, per adapter process, a two-way map from each client-facing
  id to the id the adapter's `session/new` response returned. It learns the
  adapter's id while reading that response, before any later message of the
  adapter, so an update the adapter sends right after it is delivered.
- Every message forwarded to the adapter carries the adapter's id in
  `params.sessionId` (`session/prompt`, `session/cancel`, `session/set_mode`,
  `session/set_model`, `session/set_config_option`, and any other
  session-scoped method), and every message forwarded to the client carries
  the client-facing id in `params.sessionId` or `result.sessionId`
  (`session/update`, `session/request_permission`, `fs/*`, `terminal/*` and
  responses). When the adapter adopted the offered id the two are equal.
- A message the adapter sends for an id no session of that adapter maps to is
  dropped and logged ("message for unknown session").

### Credentials

Approved 2026-11-12 by Zahary Karadjov (the operator's answer to VMP-M5 Q11:
"the account selection should kick in before the third-party agent is
launched, regardless of the mode").

**Selection runs before any third-party agent process starts, in every
mode.** The TUI and CLI launchers (`ah <agent>`, `ah agent start`), the ACP
client (`ah acp client`), an ACP server and a REST or daemon task all run the
same account selection before they start the agent, and none of them starts
it on credentials that selection did not choose or explicitly leave to the
agent's own login:

- **Remote mode.** When `[llm-proxy]` applies to the served agent
  ([Remote-LLM-Proxy-Launch.md](Remote-LLM-Proxy-Launch.md)), a capture
  session is opened first and the proxy host chooses the account; the agent
  process is wrapped in the device relay (`HTTPS_PROXY` to the loopback relay,
  the placeholder credential, the device token in the relay only). For an ACP
  adapter the served agent is the one the adapter bridges to (the table of
  [§ The ACP client](Remote-LLM-Proxy-Launch.md#the-acp-client-decision-q96)),
  and an adapter remote mode cannot serve is refused rather than started
  without the proxy.
- **Otherwise the local policy.** The account is chosen from this host's
  registry by the launch's local policy
  ([Account Selection in `ah agent start`](Credentials-Management.md#account-selection-in-ah-agent-start),
  the [Multi-Account Selection Policy](Credentials-Management.md#multi-account-selection-policy))
  and projected into the agent's environment. An agent with no active
  account, or none Agent Harbor can project, keeps its own login, as it would
  without Agent Harbor.

The launched agent is the agent whose accounts are chosen among. For an ACP
adapter it is the agent the adapter bridges to, as remote mode serves it:

- **The ACP client** (`ah acp client`, `ah agent start --agent acp`) bridged
  to Claude's adapter selects among Claude's accounts, as its own launch
  selects (its `--account`, its home isolation). Its bridged adapter is
  handed the selected claude.ai login as an ACP server's adapter is (below);
  the other Anthropic credential variables are blanked in its environment,
  since the launch environment cannot remove a variable.
- **An ACP server's adapter** is chosen for exactly as an unsandboxed,
  non-interactive `--home-isolation host` launch without `--account`
  ([Stored accounts with the host HOME](Credentials-Management.md#stored-accounts-with-the-host-home)):
  never by prompting. An ACP server takes no account or strategy of its own,
  except an explicit operator pin
  ([§ An operator's account pin](#an-operators-account-pin)).
  For Claude the adapter gets the account's access token in
  `ANTHROPIC_AUTH_TOKEN` (or a setup-token account's `CLAUDE_CODE_OAUTH_TOKEN`),
  and every other Anthropic credential variable is removed from, or blanked
  in, its environment.

**The choice is recorded on the session.** Where the session has a row in the
daemon's session registry, the account is bound to it as for any launch
(`RAR4`). An ACP server session of the access-point loop has no such row; its
account is recorded in the server's log, one line per adapter process, naming
the ACP session, the agent, the account and the mode (`remote`, `local` or
`agent login`), never a credential.

**An ACP server keys its adapter processes by (agent, account).** Sessions on
different accounts never share one adapter process; sessions on the same
account share one. Selection runs for every `session/new`: a session whose
choice names an account that already has an adapter joins it, otherwise a new
adapter is started with that account's credentials. Because one adapter
process carries one account, two adapters of one server never hold the same
login, so they never race to refresh it. A claude.ai login is refreshed by
Agent Harbor, once, when the adapter is started, and the adapter is handed the
access token only, never the refresh token; an agent whose carrier is a
projection home (`CODEX_HOME`, `GROK_HOME`) shares that home with every other
launch of the account on the host, so a token one of them refreshes is the
token the next reads, as for host-home launches. In remote mode the relay is the
adapter's wrapper process, so it lives exactly as long as the pooled adapter. How long a pooled
adapter lives is specified in [§ Adapter Process Lifetime](#adapter-process-lifetime).

**Approved 2026-11-13 by Zahary Karadjov:** a server's startup model
probe (`initialize` and `session/new` only, no prompt) consumes no quota and
runs its adapter without an account, with the server's own environment. This
is the one exception to the rule above that selection runs before any
third-party agent process starts.

#### An operator's account pin

Approved 2026-11-17 by Zahary Karadjov (the operator's answer to the Voice
Mode Prototypes' Q6: "Allow `--account` on `ah agent access-point` … as an
approved amendment to specs/ACP.md "Credentials"").

`ah agent access-point` takes `--account <NAME>`, refused with
`--no-access-point-loop`, which starts no adapter. A server (`ah server`,
`ah server start`, `ah server executor-gateway`) has no `--account` and
refuses it as a usage error (scope approved 2026-11-17 by Zahary Karadjov:
"A server has the potential to start many sessions with different accounts,
so the --account flag is inappropriate there"). The value is what
`ah agent start --account` takes: an account's name or alias, or the
`<agent>:<name>` label `ah accounts list` prints; a malformed value stops the
access point before it listens. With a pin, every session's adapter is
chosen for as the same host-home, unsandboxed, non-interactive launch
**with** that `--account`, by the same selection code as without it. The
access point still takes no strategy.

- **It names one agent's account.** The served agent is the agent the
  adapter bridges to, so a bare name is looked up among that agent's
  accounts only, and a label of another agent's account is refused, naming
  both agents, as for `ah agent start --agent <agent> --account <label>`.
- **It is used as a named account.** In local mode it is projected as an
  explicit `--account` is
  ([Stored accounts with the host HOME](Credentials-Management.md#stored-accounts-with-the-host-home)).
  In remote mode it is the capture session's named account
  ([Remote proxy accounts](Credentials-Management.md#remote-proxy-accounts)),
  which the proxy host never moves to another account.
- **It never falls back to another account.** Every session of a pinned
  access point runs on the pinned account or is not started. If the account is
  not found, cannot be read or projected, or is outside the session's
  repository LLM policy, the `session/new` fails with that error and no
  adapter is started ([Selection failure](#selection-failure) below). An
  adapter that names no agent Agent Harbor knows cannot carry the pin, so
  its session fails too. In no case is another stored account tried or the
  adapter left to its own login. An account known to be at a usage limit is
  used with a warning, as any named account is
  ([Accounts known to be at a limit](Credentials-Management.md#accounts-known-to-be-at-a-limit),
  rule 3). The access point never moves the account's adapter to another
  account.
  A refusal by the provider during a session, such as an organization that
  refuses the account or a limit reached, reaches the client as that turn's
  error. The access point does not retry the session on another account.
- **Keying is unchanged.** All sessions of a pinned access point select the
  same account, so each agent has one adapter for them all.
- **Sessions only.** The startup model probe still runs without an account
  (above).
- **The relay takes no pin.** `ah acp server` relays a client's standard
  input and output to an access point (`--endpoint`) or to the daemon, and
  starts no adapter, so it has no `--account`. The pin is given to the access
  point the relay reaches.

#### Selection failure

A selection that fails (a refused capture session, a policy that leaves no
permitted account, an unreadable named account, a pinned account that is
missing or another agent's) fails the `session/new` with the selection's
error, and no adapter is started.

---

## Sandboxing & the “Illusion”

- Commands initiated by downstream agents **run inside Harbor’s sandbox**, mirroring `ah agent start` defaults:
  - Process isolation, PID limits, network on by default (☐ the code still has it off) and switched off with `allow-network = false`, optional container/VM/KVM allowances per config.
  - Filesystem illusion: paths inside the sandbox match the user’s repo path; build caches are mounted read-only unless explicitly allowed.
  - Interactive read allow-list (dynamic mode) is enforced when configured; approvals flow through ACP permission requests.
- ☐ Terminal commands of an access point session do not run in the sandbox yet. Until they do, the access point says so when the session starts, in an agent message that is also part of the session's history: “Terminal commands of this session run without a sandbox, with your rights.”
- Sandbox configuration derives from Harbor policy (config/env/CLI flags) rather than from the downstream ACP agent.

---

## Command Execution & Terminals

1. **terminal/create from the downstream agent** is intercepted by the server and executed **inside the session sandbox**:
   - The command is launched via the **Passthrough recorder**, so recorder captures PTY output and metadata.
   - The passthrough recorder exposes a session socket that preserves output backlog (default 5 seconds after command completion), allowing late-joining followers to retrieve complete output and exit codes.
   - Immediately after launch, the server sends the ACP client a `terminal/create` response whose command is:
     - `ah show-sandbox-execution "<original command>" --id <execution_id> --session-socket <path>`
     - This is the follower command the ACP client runs locally; it connects to the session socket and replays the live sandbox PTY stream (including backlog if joining late).
   - Multiple followers can attach to the same session socket simultaneously, each receiving backlog + live output; keystrokes from any follower are forwarded to the running process.
2. **terminal/output / wait_for_exit / kill / release** are served from the recorder's live PTY; exit codes come from the sandboxed process.
3. **session/update** events include recorder-driven tool/terminal updates so ACP clients see real-time progress without trusting downstream agent stdout.
4. **Implementation details** are documented in `specs/Command-Execution-Tracing.md`, including the passthrough recorder's session socket protocol, backlog preservation semantics, and follower attachment lifecycle.

---

## File System Operations

- **Edits are applied by the server**, not by the downstream agent process:
  - ACP `fs/*` requests are fulfilled directly against the session’s workspace branch.
  - Writes respect the sandboxed working copy (snapshot provider) and are captured in the recorder / change tracker.
  - Unless `workingCopy=in-place` is explicitly selected, the session works in a working copy of its own: a CoW overlay or a worktree. A worktree is a separate checkout of the same repository; it shares the repository’s Git data.

---

## Model Discovery & Routing

- On startup the server probes each downstream agent (`initialize` + `session/new` probe) and collects their `availableModels`.
- It advertises a combined list where **each modelId is prefixed with the agent name** (from `agentInfo.name`, or executable basename if absent), e.g. `opencode/grok-code-fast-1`.
- Building the dashboard's agent list starts no program, neither an agent nor its `--version`, when the dashboard opens and at each refresh; it lists each installed agent with its own default model and with the models stored as the person's choice. First-use onboarding and a daemon that starts, which looks for its Manager agent, find agents the same way (proposed, approval pending).
- When an ACP client requests `session/new` with a prefixed modelId, the server routes to that agent and strips the prefix before forwarding.

---

## Logging & Clean Shutdown

- Server and daemon log to the standard Harbor log location (file) by default; stdout is reserved for JSON-RPC only.
- Daemon spawn, idle timeout, PID file, and socket cleanup are specified by
  [Auto-Daemonization](Auto-Daemonization.md). On idle timeout or graceful
  shutdown, the daemon also performs the ACP-specific teardown below.
- On client disconnect or idle timeout:
  - All sandboxed terminals/processes for the session are terminated. The
    session's adapter process is shared and is not ended with one session;
    it is retired when it has had no session for its idle timeout, and on
    every stop of the server
    ([§ Adapter Process Lifetime](#adapter-process-lifetime)).
  - `cleanup_prepared_workspace` is called with the stored `cleanup_token`.
  - UDS/WebSocket listeners are closed; stale sockets are removed on next launch.

---

## Adapter Process Lifetime

**Approved 2026-11-15 by Zahary Karadjov.** The operator's decision, quoted:

> Adapter-lifetime rule: approved, including idle retire ('approved
> 2026-11-15 by Zahary Karadjov'):
>
> 1. an access point stops its adapters' process groups on any orderly stop;
> 2. adapters end within bounded time if the access point is killed;
> 3. an idle adapter with no sessions is retired.

The values, the one scope limit and the self-exit rule marked _Approved
2026-11-15 by Zahary Karadjov_ below were this section's own choices,
confirmed by the operator separately; everything else is the approved rule
made precise.

An **access point** is the ACP server loop of `ah agent access-point` and of
`ah server start` (which runs the same loop beside the unified runtime, with
`--fleet-listen`). It owns the lifetime of every **adapter** it starts: the
pooled agent process of [§ Credentials](#credentials) (`claude-agent-acp`,
`codex-acp`, an ACP-capable agent named by `--acp-agent-cmd`). No adapter
outlives its access point, and none is kept running for nothing.

**The adapter's process group.** Each adapter is started as the leader of a
process group of its own, because adapters are frequently distribution
wrappers whose payload (Claude Code under `claude-agent-acp`) reparents away
from the direct child. The access point keeps the group's registration with
the adapter for the adapter's whole life. "Retiring an adapter" always means
retiring that group, in this order: the escalation an ACP client applies to
its agent ([REST-Service/API.md § Task-level Pause / Resume / Stop](REST-Service/API.md#task-level-pause--resume--stop),
steps 3–4), preceded by the closing of the adapter's input and a grace for it
(steps 1–2), because an adapter that ends on end of input disposes of its
sessions cleanly and needs no signal:

1. close the adapter's standard input (the client's goodbye);
2. up to **2 s** (_Approved 2026-11-15 by Zahary Karadjov_) for the leader to exit on its own. An adapter
   that ends its sessions on end of input, as `claude-agent-acp` 0.52.0 does
   (0.5 s, measured), is not signalled at all;
3. `SIGTERM` to the group, then up to **1 s** for the leader to exit;
4. `SIGKILL` to the group, unconditionally, since a leader that exited may
   have left a payload behind.

A retirement therefore ends within about 3 s of its start, whether the
adapter is busy in a tool call or a streaming response, never reads its
closed input, or ignores `SIGTERM`. A process that leaves the adapter's group
(`setsid`, `setpgid`) is outside this guarantee, as for an ACP client
([Agent-Anti-Halting.md § Platform Capability Tiers](Agent-Anti-Halting.md)).
The access point signals only groups it started: never anything found by
name or pattern.

**1. Orderly stop.** On every orderly stop the access point retires all its
adapters, concurrently, and exits only once they are gone:

- `ah agent access-point` (without `--fleet-listen`) handles `SIGTERM`,
  `SIGINT` and `SIGHUP` (Ctrl-C on Windows): it stops accepting ACP
  connections, retires its adapters, releases their credential projections
  ([§ Credentials](#credentials)) and exits with status 0. A signal the
  process inherited as ignored (`nohup`'s `SIGHUP`, a background job's
  `SIGINT`) stays ignored.
- `ah server start` retires its adapters as soon as `SIGTERM`, `SIGINT` or
  `SIGHUP` arrives, while its unified runtime performs the
  [graceful shutdown](Auto-Daemonization.md#graceful-shutdown), and again
  (finding nothing left) after any other end of that runtime. `SIGHUP` stops
  the server exactly as `SIGTERM` does.
- The stop also waits for retirements that began before it outside the
  stop (an idle retirement, the retirement of an adapter whose process
  exited).
- No adapter is started once the stop has begun; a session whose adapter
  was still starting is refused and its adapter retired. That retirement
  may finish after the access point has exited, by the adapter's group
  watchdog (part 2), within the same bound.

**2. Killed access point.** An access point killed by `SIGKILL` or a crash
runs no code, so each adapter's group carries its own **group watchdog**: a
small process the access point starts right after the adapter, from its own
executable (a private re-exec, as the plugin host's reaper is), which joins
the adapter's group. Its standard input is a pipe whose write end only the
access point holds. When the access point dies the kernel closes that end,
and on end of file the watchdog retires its own group (steps 2–4 above,
signalling only its own group); it also checks once a second that its parent
is still the access point, which bounds the detection if a copy of the pipe
leaked into another child. Every adapter of a killed access point therefore
ends within **4 s** of the kill (about 3 s of retirement and at most 1 s of
detection), whether or not it reads its closed input.

The watchdog is armed before the session that started the adapter is
answered; an adapter whose watchdog cannot be started or armed is retired at
once and its session fails. A watchdog keeps the group's ID reserved while it
lives, so the group is signalled safely even after the leader has been
reaped. An orderly retirement goes through the watchdog too (the access point
closes the pipe and waits); if the watchdog does not finish within the
bound, the access point signals the group itself.

**The ACP stdio bridge.** `ah tui acp-client --stdio-bridge` (which
`ah agent start --acp-stdio` runs, [CLI/server.md](CLI/server.md), "ACP
stdio") owns its one agent as an access point owns an adapter, for parts 1
and 2: the agent leads its own process group, the bridge starts the group's
watchdog right after it and waits for the watchdog to be armed before it
waits for the agent, and once the agent exits the bridge retires the group.
The bridge's caller (the Manager's long-lived host) may end it with `SIGKILL`
to the launch's process group, which does not reach the agent's group; the
watchdog then ends the agent and every helper still in its group within the
same **4 s**. An agent whose watchdog cannot be started or armed is retired
at once and the bridge fails. In the local sandbox the bridge is PID 1 of
the sandbox's PID namespace; it starts no watchdog there, since the kernel
kills every process of a PID namespace when its init exits
([pid_namespaces(7)](https://man7.org/linux/man-pages/man7/pid_namespaces.7.html)),
which ends the agent's group with the bridge.

Rejected mechanisms, for the record: Linux's `PR_SET_PDEATHSIG` fires on the
death of the _thread_ that started the child and reaches one process, not the
group, and macOS has no equivalent; a supervisor (systemd
`KillMode=control-group`, launchd) contains only installs that run under one,
and an ad-hoc `ah agent access-point` has none; a ledger cleaned at the next
start bounds the leak by the next start, not in time; and the adapter's own
reaction to end of input is adapter-dependent, which is what this rule
removes.

**3. Idle retire.** An adapter is **idle** while it serves no session: the
last of its sessions left (it was cleaned up as stale, or rolled back) and
none joined since. A session counts from the moment it is assigned to the
adapter in `session/new`. When the last session leaves, a timer starts; if
it expires with the adapter still idle, the adapter is removed from the pool
and retired. A session that joins during that window cancels it, and the
window starts in full when that session leaves in turn. The decision and
every join are serialized (the pool's spawn lock), so a session joins either
before the decision, and keeps the adapter, or after it, and starts a fresh
adapter for its account. The timeout is **600 s** (_Approved 2026-11-15 by Zahary Karadjov_: the value the
pool has carried, unused, since it was written), overridable per process with
`AH_ACCESS_POINT_ADAPTER_IDLE_TIMEOUT_SECS` (whole seconds; tests use short
windows). A session is stale after **300 s** without client activity (the
value it has always had); stale sessions are looked for every minute, or as
often as that timeout when it is shorter.
`AH_ACCESS_POINT_SESSION_IDLE_TIMEOUT_SECS` overrides it as a test hook only,
so a test can make a session leave its adapter in seconds; it is not an
operator setting.

_Approved 2026-11-15 by Zahary Karadjov:_ an adapter whose process exits on
its own is removed from the pool, so the next session of its account starts a fresh one, and its group is retired,
which ends whatever its exited leader left behind.

**Hot upgrade.** A hot upgrade of `ah server start`
([Auto-Daemonization.md](Auto-Daemonization.md), `--upgrade-from`) hands the
successor the listening sockets and the PID file, not the adapters: an
adapter's only connection is a pair of pipes to the predecessor process, which
cannot be transferred, and its sessions end with the predecessor's ACP
connections. The predecessor is asked to drain with `SIGTERM`, so it retires
its adapters (an orderly stop) concurrently with its drain; the successor
starts fresh adapters on demand. Retiring them takes at most about 3 s, well
inside the predecessor's 15 s shutdown deadline, and if that deadline cuts the
predecessor short its adapters' watchdogs retire them as for a killed access
point. The successor's adapters are its own children in groups it started,
which the predecessor never signals.

**Platform scope.** The rule holds on Linux and macOS. _Approved 2026-11-15 by Zahary
Karadjov: Windows is deferred._ Windows has no process groups and the process-group module does
not support it: there an orderly stop or idle retirement closes the adapter's
input only, and a killed access point's adapters are not ended. The Windows
equivalent (a kill-on-close Job object per adapter, which would cover all
three parts) needs the operator's decision before it is specified.

---

## Behavioral Guarantees (What to Test)

- `session/new` creates a sandboxed, path-preserving workspace when CoW is available; falls back to worktree or in-place per config.
- `terminal/create` returns a `show-sandbox-execution` follower command and the sandboxed process is recorded via passthrough recorder.
- `fs/*` methods mutate only the session workspace branch; snapshots remain isolated from the user’s original tree.
- Model list is aggregated and prefixed; routing honors the prefix.
- Daemonize auto: if the UDS is missing/stale, `ah acp` respawns the server daemon and retries.

---

## Shared Infrastructure

The ACP implementation uses unified shared infrastructure across all integration paths (Server, ACP Pool/Session, TUI). For detailed architecture documentation, component reference, and usage examples, see:

- **[crates/ah-agents/README.md](../crates/ah-agents/README.md)** - Comprehensive guide to the shared ACP infrastructure including:
  - Architecture diagrams and decision trees
  - Component reference (UnifiedSessionEntry, MessageRoutingContext, AgentInit, TerminalExecutor, etc.)
  - Usage examples for each integration path
  - Migration guides

---

## TaskManager Event Pipeline

When running ACP agents in the context of Harbor's TaskManager infrastructure (LocalTaskManager, RestTaskManager), events can flow through a **direct semantic path** that bypasses PTY output parsing entirely:

### Direct ACP Event Path

```
ACP Agent stdout (JSON-RPC)
    │
    ▼
AcpAgentSession (ah-agents crate)
    │ Parses JSON-RPC directly from stdout
    ▼
ah-acp-bridge::acp_message_to_task_events()
    │ Converts ACP messages to TaskEvents:
    │   SessionUpdate::AgentThoughtChunk → TaskEvent::Thought
    │   SessionUpdate::ToolCall → TaskEvent::ToolUse
    │   SessionUpdate::ToolCallUpdate → TaskEvent::ToolResult
    │   etc.
    ▼
task_event_to_session_event()
    │ Converts to wire format
    ▼
TaskManagerMessage::SessionEvent
    │ Unix socket (config.task_manager_socket)
    ▼
LocalTaskManager / RestTaskManager
```

### Enabling Direct Event Forwarding

The direct path is enabled by passing the `--task-manager-socket <path>` CLI parameter to `ah agent start` (or setting the `AH_TASK_MANAGER_SOCKET` environment variable as a fallback). The socket path flows through the configuration chain:

1. **CLI Layer** (`ah agent start --task-manager-socket /path/to/socket`):
   - Parameter captured in `AgentStartArgs::task_manager_socket`
   - Passed to `AgentLaunchConfig::task_manager_socket`

2. **Agent Executor Layer** (`ah-agents/src/acp.rs`):
   - `AcpAgent::prepare_launch()` passes socket to `ah tui acp-client --task-manager-socket`

3. **TUI Client Layer** (`ah-tui/src/acp_client.rs`):
   - `AcpClientConfig::task_manager_socket` field holds the path
   - `spawn_task_event_forwarder()` creates a forwarder that:
     - Subscribes to TaskEvents from the AcpAgentSession
     - Converts each TaskEvent to SessionEvent format
     - Sends as `TaskManagerMessage::SessionEvent` over the socket

**Configuration flows through Rust types**, not environment variable checks in library code. The `AH_TASK_MANAGER_SOCKET` environment variable is only handled by clap at the CLI boundary.

This is **preferred over PTY parsing** for ACP-compliant agents because:

- Semantic events are extracted directly from the JSON-RPC protocol
- No heuristic screen parsing is required
- All ACP message types are preserved
- Event ordering is guaranteed

### Which daemon a recorded launch reports to

A recorded ACP launch (`ah agent record … -- ah agent start --agent acp …`,
or `ah acp client …` in a local task window) has two producers of session
events: the recorder, and the Harbor ACP wrapper (`ah tui acp-client`) below
`ah agent start`. Both must reach the **same** daemon: the one the recorder
reports to, which the launch's environment names (`AH_DAEMON_PID_FILE`,
`AH_DAEMON_CONTROL_SOCK`, else the platform defaults of its `AH_HOME` or
`HOME`). And only the recorder may be a **sequenced** producer of the
session: the daemon numbers a session's frames per producer connection, so a
second sequenced producer's frames are dropped as replays of the recorder's
("Dropping duplicate SessionEventSeq frame"), and its re-registration can
leave the session's status where the wrapper last put it. The wrapper's
events therefore go to the daemon's task-manager socket as frames without a
sequence number, which join the recorder's recording.

`ah agent start` decides the wrapper's route before it removes `AH_HOME` and
the `AH_DAEMON_*` coordinates from its environment (`INTERNAL_ENV_VARS`), and
hands the wrapper what the route needs:

| Route                             | When                                                                                                                                                          | What the wrapper is handed                                                                                                                                                                                                                                                                          |
| --------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Direct, as requested              | The caller set `AH_TASK_MANAGER_DIRECT_SOCKET=1` (the REST executor, a harness that owns the socket)                                                          | Nothing more; the caller owns the socket                                                                                                                                                                                                                                                            |
| Direct to the daemon              | The recorder's task-manager socket is the daemon's own                                                                                                        | `AH_TASK_MANAGER_DIRECT_SOCKET=1` and the daemon's PID file (`AH_TASK_MANAGER_DIRECT_SOCKET_DAEMON_PID_FILE`), so it waits for a socket the daemon is still binding, and `AH_TASK_MANAGER_DIRECT_SOCKET_DAEMON_OBSERVED=1` when the launch could observe that daemon's state                        |
| Direct to the daemon's own socket | The recorder's socket is another one, e.g. the short-lived one of a local `ah task create`, and a daemon is running or being started at the launch's PID file | The same variables, and the daemon's own socket as its `--task-manager-socket` in place of the recorder's: the one the daemon's PID file publishes (`task_manager_run_sock` first, then `task_manager_sock`), or, while the daemon has not published one, the one the recorder's daemon start binds |
| Daemon-client                     | The daemon runs and publishes no task-manager socket, or the recorder's socket is not the daemon's and no daemon is running or being started                  | The daemon's PID file and control socket (`AH_ACP_CLIENT_DAEMON_PID_FILE`, `AH_ACP_CLIENT_DAEMON_CONTROL_SOCK`), which the wrapper's daemon discovery uses instead of its own environment                                                                                                           |

Requirements:

- **The scrub stays.** `AH_HOME`, `AH_DAEMON_PID_FILE`,
  `AH_DAEMON_CONTROL_SOCK`, `AH_DAEMON_DB_PATH` and `AH_SOCKET_DIR` are not
  restored for the wrapper. Only what the route needs is passed, in
  variables of its own or as the wrapper's `--task-manager-socket`.
- **Never the agent's.** All of the variables in the table are listed in
  `ACP_AGENT_FORBIDDEN_ENV_KEYS`, which the wrapper strips from the vendor
  agent's environment twice (its override filter and the vendor spawn).
  `ah agent start` removes inherited values before it decides, so a nested
  launch never forwards its enclosing session's daemon, and
  `AcpAgent::prepare_launch` takes them only from `ah agent start`'s own
  environment, never from generic agent environment overrides.
- **The wrapper never starts a daemon on a direct route.** It waits for the
  daemon's socket only while the named daemon is running or being started,
  and fails promptly, naming the daemon, once it is gone.
- **Running or being started is observed, not assumed.** A daemon is
  running when it holds its instance lock (or, predating the lock, its PID
  file's process is alive), and being started when a client holds the spawn
  lock beside its PID file (`ah_server::client::observe_daemon_start`).
  `ah agent start` hands the daemon's own socket in place of another
  recorder socket only on that evidence; whether a socket exists is not
  consulted, since a daemon being started has not bound it yet. Neither lock
  file beside the PID file means no daemon has run or been started there:
  the wrapper treats that as no daemon running or being started, waiting
  only the short absence grace in which a recorder takes the spawn lock,
  unless the launch observed the daemon's state
  (`AH_TASK_MANAGER_DIRECT_SOCKET_DAEMON_OBSERVED`). Then the wrapper's own
  view is one its sandbox hides, and it waits as for a daemon being started.
- **A sandboxed wrapper can reach the socket it is handed.** On the direct
  routes the wrapper is handed the daemon's own socket, and a sandbox carries
  the directory of each task-manager socket the workload is handed (on Linux
  read-only, [Local-Sandboxing-on-Linux.md §5.4.1](Sandboxing/Local-Sandboxing-on-Linux.md);
  on macOS each socket by its exact path). For a daemon under `AH_HOME` that
  socket is `$AH_HOME/run/task-manager/task-manager.sock`, the one its PID
  file names in `task_manager_run_sock` (or that a daemon being started
  binds), so the Linux sandbox carries `$AH_HOME/run/task-manager/`, an
  owner-only leaf that holds that socket only, never `$AH_HOME/run/` (which
  holds other runtime state) or `$AH_HOME` (which holds the agents' writable
  managed homes and which the sandbox refuses to carry), and the macOS
  sandbox admits that socket by its exact path
  ([Auto-Daemonization.md](Auto-Daemonization.md) AD-REQ10). Under an
  `AH_HOME` too deep for that path to fit `sun_path`, the daemon serves the
  transition path alone, and that is the socket handed. Before
  2026-11-25 the socket was `$AH_HOME/task-manager.sock`, and a sandboxed
  wrapper waited its whole connect budget for it and failed. A recorder
  handed either of that daemon's sockets (the `run/task-manager/` one or the
  transition path an older build computes) is reporting over the daemon's
  own. Tests:
  `an_ah_home_daemons_direct_route_hands_run_and_the_sandbox_carries_only_run`
  (`crates/ah-cli/src/agent/start_tests.rs`) and, end to end on Linux,
  `test_a_sandboxed_recorded_acp_launch_reaches_an_ah_home_daemons_own_socket`
  (`tests/e2e-tests/launcher-commands/tests/launcher_acp_recorded_route.rs`).
- **Daemon-client: both or neither.** A wrapper given one coordinate without
  the other uses its own discovery, which is what an unrecorded wrapper
  does. If the launch's daemon is not running when the wrapper's first event
  is sent, the wrapper's discovery asks the session's recorder to start it,
  over the spawn route the recorder advertised for that same PID file
  ([Live-Upgrades.md § OD-6](Live-Upgrades.md#od-6-daemon-spawn-from-inside-an-agent-tree)),
  so the daemon runs with the recorder's environment (its `AH_HOME`) and
  outside the supervised tree. Windows has no spawn route yet (LU-W1); there
  the wrapper starts the daemon itself, at the launch's PID file and control
  socket, with its own environment.

Why. Before 2026-11-20 a recorder socket that was not the daemon's left the
wrapper on the daemon-client route with nothing handed to it: it resolved a
daemon from the environment left after the scrub, the platform default of
its `HOME`. A launch under an isolated `AH_HOME` had the wrapper report to,
and start, a second daemon at that default. In a local task window, whose
`HOME` is the user's real one outside the test harness
(`GenericLocalTaskManager::build_pane_env_vars` resolves it past `HOME`; under
the harness it is the test's own, see
[Auto-Daemonization.md § Test-run binding](Auto-Daemonization.md#test-run-binding)),
that daemon ran in the user's own state root with
the user's configuration, its sync servers included; started from inside the
agent's supervised tree, it was retired with the session only when the tree
walk found it. A launch without `AH_HOME` resolved the same default as its
recorder, and there the wrapper was the second sequenced producer described
above. From 2026-11-22 to 2026-11-24 the direct route to the daemon's own
socket was chosen whenever no daemon had published a socket, whether or not
one was running or being started: a launch whose recorder reports to no
daemon (the real-agent cells of `remote_agent_matrix`, whose harness owns the
recorder's socket) had its wrapper wait for a socket nothing would bind, and
since no lock file was visible it waited until the ACP client's watchdog.
Tests: `recorded_acp_event_route_reports_an_explicit_direct_route_as_direct`
and `recorded_acp_launch_takes_the_daemons_own_socket_only_while_a_daemon_serves_it`
(`crates/ah-cli/src/agent/start_tests.rs`),
`direct_socket_wait_gives_up_on_a_daemon_nobody_ever_started` and
`direct_socket_forwarder_fails_promptly_for_a_daemon_nobody_started`
(`crates/ah-tui/src/acp_client.rs`),
`acp_wrapper_is_handed_the_daemon_of_its_launch_on_the_daemon_client_route`
(`crates/ah-agents/src/acp.rs`),
`the_daemon_client_route_reports_to_the_daemon_its_launch_named`
(`crates/ah-tui/src/acp_client.rs`), and end to end
`e2e_cli_local_task_priority_is_stored_and_changeable`
(`tests/e2e-tests/launcher-commands/tests/launcher_session_priority.rs`).

---

<a id="the-managers-conversations-as-acp-sessions"></a>

## The Manager's conversations as ACP sessions

_Approved 2026-12-11 by ZK (FM27 Manager conversations)._ The daemon's ACP host serves the conversations
of every agent operated in the `journal` context-management strategy as ACP
sessions, so any ACP client can talk to such an agent. _Approved 2026-12-18 by ZK (journaled sessions)._ Such an agent is a
[journaled session](Journaled-Sessions.md#how-users-reach-a-journaled-session), and
the host offers each journaled session the caller can see, an ad-hoc one included,
as an agent named by its handle
([Manager-Agent.md → A conversation is a session](Manager-Agent.md#a-conversation-is-a-session),
[the strategy](Manager-Agent.md#the-conversation-model-is-a-context-management-strategy)).
The Manager is one of these agents. A voice app in `journal` mode is another.
Each is offered as its own agent and selected by its name, as any downstream
agent is (§ Session Creation & Workspace Preparation). Below, "the Manager"
stands for any of them.

**Two modes.** _Approved 2026-12-18 by ZK (journaled sessions)._ `ah manager acp` runs in one of two
modes, as the TUI has a pinned window and a manager window
([TUI-PRD.md → Window Kinds](TUI-PRD.md#window-kinds-pinned-and-manager)):

```text
ah manager acp [--session <HANDLE>]
```

- **Pinned** (`--session <HANDLE>`): the command serves that one journaled
  session. `session/list` lists its conversations, `session/new` starts one of
  them, and the client's agent list shows that session alone.
- **Manager** (no `--session`, the default): a control center. The command
  serves every journaled session the caller may prompt. Each is selected as any
  downstream agent is, by model prefix (§ Session Creation & Workspace
  Preparation): its model is offered as `<handle>/<model>`, the Manager first
  (`manager/<model>`), and `session/new` with a model starts a conversation of
  that session. `session/list` lists the conversations of all of them, each
  title prefixed with `@<handle>`.

A `--session` naming a handle that is not a journaled session, or one the caller
may not prompt, fails before the command speaks ACP, naming the reason.

**Version.** _Approved 2026-12-11 by ZK (FM27 Manager conversations)._
`ah manager acp` speaks ACP v1 at the schema version pinned in the workspace's
`Cargo.toml`, and is tested against it. It sends `subagent_update` only to a
client that advertised the `subagents` client capability
([Subagents](https://agentclientprotocol.com/protocol/v1/subagents)). A client
without that capability gets each announcement as text followed by an `https`
link. ACP v2 is not served. The facade's core (conversations as sessions, the
turn router, the fused stream) does not depend on the protocol version, and
the v1 mapping is a thin adapter over it.

| ACP                                                | The Manager's conversation                                                                                                                                                                                                                                                                                   |
| -------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `session/new`                                      | Starts a conversation of operator origin. `cwd` is the Manager's workspace.                                                                                                                                                                                                                                  |
| `session/list`, `session_info_update`              | The Manager's conversations that are active, or settled and not yet hidden. Each has its title and last activity.                                                                                                                                                                                            |
| `session/load`                                     | Replays the conversation's fused stream.                                                                                                                                                                                                                                                                     |
| `session/resume`                                   | Attaches to the live conversation without replaying it.                                                                                                                                                                                                                                                      |
| `session/prompt`                                   | An operator turn, routed by the [turn router](Manager-Agent.md#the-turn-router). The serving session's events stream back as the conversation's `session/update`, and the turn ends with `end_turn` when that session's reply ends. The client never chooses or sees the fork, except as lineage in `_meta`. |
| `session/cancel`                                   | Cancels the serving session's current reply. The conversation stays open.                                                                                                                                                                                                                                    |
| `session/request_permission`, `elicitation/create` | A serving session's request, sent with the conversation's `sessionId`. A distillation session's request carries its child id when the client advertised `subagents`, and otherwise the conversation's id.                                                                                                    |
| `session/close`                                    | Settles the conversation (FM-REQ46). It is refused, naming them, while a proposed requirement or an open feedback request belongs to it.                                                                                                                                                                     |
| `session/set_title`                                | Renames the conversation.                                                                                                                                                                                                                                                                                    |
| Models                                             | `manager.model` is the only model offered, and `session/set_model` is refused. A conversation runs on the Manager's launch configuration and account (FM-REQ51, FM-REQ52).                                                                                                                                   |

**Distillation.** For a client with `subagents`, the FM-REQ28 distillation
session of each operator turn is a `subagent_update` child of the conversation.
It offers `cancel` and nothing else. For any other client, its events are
omitted from the conversation's updates.

**The main conversation.** The Manager's
[main conversation](Manager-Agent.md#the-main-conversation) is listed first and
is never closed. It is the client's "Manager" thread, the same one the external
channels reach. When the Manager starts a conversation (FM-REQ45), the main
conversation announces it in two ways:

- to a client with `subagents`: as a `subagent_update` child, with `title`,
  `description` (the Manager's reason), `state`, and
  `_meta["agent.harbor"].conversationId`;
- to every client: as an `agent_message_chunk` whose text names the
  conversation and the reason, followed by a `resource_link` with the
  conversation's `https` WebUI address. A link that opens the conversation in
  the client is not portable, so none is sent.

The conversation is also an ordinary top-level session in `session/list`. ACP
forbids `session/prompt` to a child, so the operator replies in one of two ways:

- in the main conversation, with the available command
  `/reply <conversation> <text>`, which reaches the agent as plain prompt text
  in every client. Our own clients may instead set
  `_meta["agent.harbor"].conversationId` on `session/prompt`
  ([ACP.extensions.md](ACP.extensions.md#manager-conversation-replies));
- by opening the conversation as its own session.

Either way the turn goes through the turn router and the reply streams in the
conversation.

---

## Open Items / Future Work

- Formalize policy mapping (allow-network/containers/KVM) from Harbor config into ACP capability advertisement.
- Expose snapshot metadata (`provider`, `workingCopy`) in ACP `_meta` fields of `session/new` responses.
- Add GC for leaked workspaces using `cleanup_token` telemetry.
