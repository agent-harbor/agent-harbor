# RunningAgent (SC32)

The `RunningAgent` trait is a single Rust async surface that abstracts
the three concrete agent execution backends used across Agent Harbor:

| Backend                 | Crate              | Use case                                                      |
| ----------------------- | ------------------ | ------------------------------------------------------------- |
| `AcpRunningAgent`       | `ah-agents`        | ACP-speaking subprocess (mock-agent, claude-agent-acp, etc.). |
| `PtyRunningAgent`       | `ah-agents`        | PTY-recorded TUI agent (claude, codex, goose).                |
| `RemoteRunningAgent`    | `ah-running-agent` | Agent owned by another process and addressed over REST/QUIC.  |
| `AcpBridgeRunningAgent` | `ah-rest-server`   | Adapter over the hybrid-ACP server's `AcpAgentHandle`.        |
| `MockRunningAgent`      | `ah-running-agent` | In-memory test double.                                        |

It supersedes the per-backend hand-rolled APIs in `AcpAgentSession`,
`TuiAcpSession`, and `AcpAgentHandle` for new call sites; legacy
direct-call paths remain in place until the call-site migration in
SC32 follow-ups completes.

## Trait surface

```rust
#[async_trait]
pub trait RunningAgent: Send + Sync {
    fn session_id(&self) -> &str;
    fn capabilities(&self) -> AgentCapabilities;
    async fn send_input(&self, input: AgentInput) -> RunningAgentResult<()>;
    fn subscribe_events(&self) -> broadcast::Receiver<SessionEvent>;
    async fn set_model(&self, model_id: &str) -> RunningAgentResult<()>;
    async fn respond_to_permission(&self, req_id: &str, allow: bool) -> RunningAgentResult<()>;
    async fn stop(&self) -> RunningAgentResult<()>;
    async fn wait_for_exit(&self) -> RunningAgentResult<i32>;
    async fn is_running(&self) -> bool;
}
```

`SessionEvent` is the canonical `ah_core::task_manager::SessionEvent`
enum — _not_ the REST `ah_rest_api_contract::SessionEvent` and _not_
the legacy `ah_agents::traits::AgentEvent`. The Remote backend
translates SSE-delivered REST events into the canonical form before
forwarding.

### `AgentInput`

```rust
pub enum AgentInput {
    Prompt(String),                  // typed; impls choose the encoding
    Keystrokes(Vec<u8>),             // raw PTY bytes
    AcpRequest(serde_json::Value),   // escape hatch for ACP-native methods
}
```

The variants serialize as `{ "kind": "...", "payload": ... }` so REST
endpoints can carry them in JSON request bodies without parsing tricks.

### `AgentCapabilities`

```rust
pub struct AgentCapabilities {
    pub structured_prompt:    bool,  // accepts AgentInput::Prompt
    pub set_model:            bool,  // honors set_model
    pub permission_callbacks: bool,  // honors respond_to_permission
    pub raw_terminal_input:   bool,  // accepts AgentInput::Keystrokes
    pub remote:               bool,  // true for network-backed handles
}
```

The struct doubles as a negotiation handshake: clients consult
`capabilities()` once and dispatch accordingly. There is no separate
on-wire negotiation; the **server is the source of truth** and the
`RemoteAgentTransport` echoes back the backend's capability set.

Preset constants `AgentCapabilities::{ACP, PTY, MOCK}` cover the
concrete backends; the remote adapter takes whatever the transport
reports.

## Capability matrix

|        | `structured_prompt` | `set_model` | `permission_callbacks` | `raw_terminal_input` | `remote` |
| ------ | ------------------- | ----------- | ---------------------- | -------------------- | -------- |
| ACP    | ✅                  | ✅          | ✅                     | ❌                   | ❌       |
| PTY    | ✅                  | ❌ (TODO)   | ❌ (TODO)              | ✅                   | ❌       |
| Remote | depends on backend  | depends     | depends                | depends              | ✅       |
| Mock   | ✅                  | ✅          | ✅                     | ✅                   | ❌       |

`PtyRunningAgent::set_model` and `::respond_to_permission` currently
return `NotSupported`. The hooks exist; the missing piece is per-agent
keystroke macros in `output_matchers/` that recognize the TUI's
model-selection and permission-prompt sub-UIs and synthesize the right
input. Tracked as a SC32 follow-up.

## How the hybrid ACP server consumes the trait

The hybrid ACP server (the one in `ah-rest-server`) now expresses each
running session in terms of `RunningAgent`:

1. `POST /api/v1/sessions` creates the session and spawns the backend
   via the existing `AcpBridge` (additive: legacy path still works).
2. `AcpBridgeRunningAgent::new(handle)` wraps the spawned handle for
   new callers — the legacy `AcpAgentHandle::send` API also remains
   live until every consumer has migrated.
3. `POST /api/v1/sessions/{id}/input` (new in SC32) accepts the typed
   `AgentInput` envelope and routes it to the active running-agent
   handle. For local sessions it dispatches in-process; for
   executor-resident sessions it forwards as a `SendInput` PullRpc
   over the executor QUIC channel.
4. SSE `GET /api/v1/sessions/{id}/events` continues to drive the
   stream the `RemoteRunningAgent`'s SSE forwarder consumes.

The result: from the client's perspective, **the local daemon, an
in-VM dispatcher, and a devcontainer all look the same**. There is no
separate `VmRunningAgent` type; the VM/devcontainer case is the same
REST endpoint plus the same QUIC dispatch.

See:

- SC7 (`ExecuteAgent` in `ah-executor-control-proto`)
- SC10 (devcontainer dispatch)
- SC13 (Cloud-VM-Adapters) — same `RemoteAgentTransport` against a
  cloud-VM control plane.

## Errors

`RunningAgentError` distinguishes:

- `NotSupported(op)` — pure capability mismatch (no I/O). Callers
  should consult `capabilities()` first.
- `NotRunning(reason)` — the backend is alive but cannot accept this
  call right now (PTY agent mid-tool-execution, ACP session ended,
  etc.).
- `SendFailed(detail)` — accepted at the API but the transport
  rejected delivery.
- `Transport(detail)` — network / IPC / process layer error.

## Wire schema for the new REST endpoints

```http
POST /api/v1/sessions/{id}/input
Content-Type: application/json

{ "kind": "prompt",     "payload": "..." }
{ "kind": "keystrokes", "payload": [0x1b, 0x5b, 0x41] }
{ "kind": "acp_request","payload": { "jsonrpc": "2.0", ... } }

200 { "session_id": "...", "accepted": true }
```

```http
POST /api/v1/sessions/{id}/model
{ "modelId": "..." }
200 { "session_id": "...", "modelId": "...", "accepted": true }
```

```http
POST /api/v1/sessions/{id}/permissions/{req_id}
{ "allow": true }
200 { "session_id": "...", "req_id": "...", "allow": true, "accepted": true }
```

The pre-existing `POST /api/v1/sessions/{id}/stop` and
`POST /api/v1/sessions/{id}/prompt` continue to work; `prompt` is the
unstructured legacy convenience that maps to `AgentInput::Prompt`.

## Dependency / layering

```
ah-running-agent  (trait + types + Mock + Remote)
   └── ah-core
   └── ah-domain-types

ah-agents          ── adds AcpRunningAgent, PtyRunningAgent
   └── ah-running-agent
   └── ah-core, ah-acp-bridge, ah-recorder, ...

ah-rest-server     ── adds AcpBridgeRunningAgent + REST handlers
   └── ah-running-agent
   └── ah-agents (already)

ah-rest-client     ── adds running_agent_* helper methods
   (uses serde_json::Value as body type to avoid a cycle through
    ah-core which already depends on ah-rest-client)
```

The cycle constraint is the reason the trait + Remote impl live in
`ah-running-agent` rather than `ah-agents`: pulling the trait into
`ah-agents` would make every crate that depends on `ah-core` also
indirectly depend on every agent backend.

## Status

| Component                           | Lands in | State                                                                   |
| ----------------------------------- | -------- | ----------------------------------------------------------------------- |
| Trait + types + Mock                | commit 1 | ✅                                                                      |
| AcpRunningAgent                     | commit 2 | ✅ (AcpRequest passthrough pending acp_session::send_raw)               |
| PtyRunningAgent                     | commit 3 | ✅ (set_model / respond_to_permission pending matcher macros)           |
| RemoteRunningAgent + REST endpoints | commit 4 | ✅ (server-side dispatch into a Box<dyn RunningAgent> registry pending) |
| AcpBridgeRunningAgent adapter       | commit 5 | ✅ (additive; full AcpBridge swap pending)                              |
| Docs                                | commit 6 | ✅                                                                      |

The remaining migrations (TUI submit, AcpBridge internal swap,
`ah <agent> --sandbox`) are tracked as follow-ups so this work lands
without churning the broader server graph.
