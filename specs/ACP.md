# Agent Harbor ACP Behavior (Authoritative Reference)

This document captures how Agent Harbor implements the Agent Client Protocol (ACP) when acting as a **server** or as an **ACP-aware client**. It consolidates requirements from `ACP.server.status.md`, `ACP.client.status.md`, `ACP.extensions.md`, and the sandbox / FS snapshot specs to describe the expected end-to-end behavior going forward.

> **SC32 note**: as of the SC32 _Unified-RunningAgent-Trait_ campaign, the hybrid ACP server is being expressed in terms of the [`RunningAgent`](RunningAgent.md) trait. The legacy `AcpAgentHandle` API is still live and the contracts in this document are unchanged; the trait is an additive layer that lets clients address ACP sessions, PTY sessions, and remote-VM sessions through one Rust surface. See `RunningAgent.md` for the trait, the capability matrix, and the new `POST /sessions/{id}/input | /model | /permissions/{req_id}` endpoints.

---

## Roles and Transports

- **Server:** `ah server` (launched directly or via `ah acp --daemonize auto`) exposes ACP over Unix domain socket and stdio. It routes sessions to downstream ACP agents (`--acp-agent-cmd` / standard agents) and rewrites model lists with per-agent prefixes.
- **Client tunnel:** `ah acp` is a thin stdio ↔ UDS/WebSocket tunnel used by IDEs/CLIs; it must keep stdout JSON-only and log to files.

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
  never by prompting. An ACP server takes no account or strategy of its own.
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
adapter's wrapper process, so it lives exactly as long as the pooled adapter.

**Proposed, awaiting the operator's approval:** a server's startup model
probe (`initialize` and `session/new` only, no prompt) consumes no quota and
runs its adapter without an account, with the server's own environment. The
approved text above admits no such exception; until it is decided, this is
how the access-point loop behaves today, and it is recorded as an open point
of `issues/2026-11-12-an-acp-server-launch-runs-its-agent-without-account-selection.org`.

**Selection failure.** A selection that fails (a refused capture session, a
policy that leaves no permitted account, an unreadable named account) fails
the `session/new` with the selection's error, and no adapter is started.

---

## Sandboxing & the “Illusion”

- Commands initiated by downstream agents **run inside Harbor’s sandbox**, mirroring `ah agent start` defaults:
  - Process isolation, PID limits, network off by default, opt-in `allow-network`, optional container/VM/KVM allowances per config.
  - Filesystem illusion: paths inside the sandbox match the user’s repo path; build caches are mounted read-only unless explicitly allowed.
  - Interactive read allow-list (dynamic mode) is enforced when configured; approvals flow through ACP permission requests.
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
  - Snapshot provider keeps isolation: CoW overlays or worktrees prevent mutation of the user’s original working copy unless `workingCopy=in-place` is explicitly selected.

---

## Model Discovery & Routing

- On startup the server probes each downstream agent (`initialize` + `session/new` probe) and collects their `availableModels`.
- It advertises a combined list where **each modelId is prefixed with the agent name** (from `agentInfo.name`, or executable basename if absent), e.g. `opencode/grok-code-fast-1`.
- When an ACP client requests `session/new` with a prefixed modelId, the server routes to that agent and strips the prefix before forwarding.

---

## Logging & Clean Shutdown

- Server and daemon log to the standard Harbor log location (file) by default; stdout is reserved for JSON-RPC only.
- Daemon spawn, idle timeout, PID file, and socket cleanup are specified by
  [Auto-Daemonization](Auto-Daemonization.md). On idle timeout or graceful
  shutdown, the daemon also performs the ACP-specific teardown below.
- On client disconnect or idle timeout:
  - All sandboxed terminals/processes for the session are terminated.
  - `cleanup_prepared_workspace` is called with the stored `cleanup_token`.
  - UDS/WebSocket listeners are closed; stale sockets are removed on next launch.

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

---

## Open Items / Future Work

- Formalize policy mapping (allow-network/containers/KVM) from Harbor config into ACP capability advertisement.
- Expose snapshot metadata (`provider`, `workingCopy`) in ACP `_meta` fields of `session/new` responses.
- Add GC for leaked workspaces using `cleanup_token` telemetry.
