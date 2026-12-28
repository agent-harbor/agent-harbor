# RunningAgent (SC32)

## Implementation Status

- Status: Implemented (`✓`)
- Core RunningAgent Trait & Remote Adapter: `✓` ([`crates/ah-running-agent`](../crates/ah-running-agent))
- Subprocess Agents (`AcpRunningAgent`, `PtyRunningAgent`): `✓` ([`crates/ah-agents`](../crates/ah-agents))
- REST Handlers & Adapters: `✓` ([`crates/ah-rest-server`](../crates/ah-rest-server))

---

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
    async fn send_input(&self, input: AgentInput, idem: InputIdempotency) -> RunningAgentResult<InputAck>;
    /// Sequence-numbered, replayable event subscription. `from` is a cursor:
    /// `Cursor::Latest` for live-only, or `Cursor::After(seq)` to replay every
    /// event after `seq` before joining the live tail.
    fn subscribe_events(&self, from: Cursor) -> RunningAgentResult<EventSubscription>;
    async fn set_model(&self, model_id: &str, idem: InputIdempotency) -> RunningAgentResult<InputAck>;
    async fn respond_to_permission(&self, req_id: &str, allow: bool, idem: InputIdempotency) -> RunningAgentResult<InputAck>;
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

## Durable event stream

`subscribe_events` is a **sequence-numbered, replayable** stream, not a raw
best-effort broadcast, so a recorder or UI that reconnects can prove it has a
complete prefix of the session's events rather than silently losing the events
that arrived while it was disconnected.

- **Per-session monotonic sequence.** Every `SessionEvent` carries a monotonic,
  gap-free `seq` assigned by the session (the **server is the source of truth**;
  the Remote backend preserves the origin `seq` rather than reassigning). Readers
  order and dedupe by `seq`.
- **Cursor replay.** A subscriber passes `Cursor::After(seq)` to replay every event
  after its last durably-processed `seq` before joining the live tail, or
  `Cursor::Latest` for live-only. The session retains a bounded replay buffer;
  `Cursor::After(seq)` for a `seq` older than the retained window returns a
  `CursorExpired` error so the caller re-syncs from a snapshot instead of assuming
  continuity.
- **Backpressure and overflow.** A slow subscriber applies backpressure up to a
  bounded per-subscriber buffer. When the buffer would overflow, the session does
  **not** silently drop events into the void: it emits an explicit
  `SessionEvent::GapDetected { after_seq, next_seq }` marking the range that was
  skipped, so the reader knows precisely where continuity was lost.
- **Complete-prefix requirement.** A recorder MUST observe an unbroken
  `seq`-contiguous prefix (no `GapDetected`, no `CursorExpired`) before it may report
  `event_fusion: "full"` / full monitoring for the session. Any gap downgrades the
  session's monitoring capability to `degraded`, and — consistent with
  [AHR-Event-Fusion → Monitoring Modes and Capabilities](AHR-Event-Fusion.md#monitoring-modes-and-capabilities)
  — fails closed for a `third_party_no_store` grant rather than claiming full
  coverage over a gap.

## Input idempotency and ordering

`send_input`, `set_model`, and `respond_to_permission` are **idempotent under a
client-supplied key** so a retried or duplicated call (client reconnect, proxy
retry, at-least-once transport) applies at most once:

```rust
pub struct InputIdempotency {
    pub idempotency_key: String, // client-generated, stable across retries of the SAME logical call
    pub client_id: String,       // client-generated, one per client instance; names the sequence below
    pub client_seq: u64,         // monotonic within (session, client_id)
}

pub struct InputAck {
    pub accepted: bool,
    pub input_seq: u64,          // session-assigned monotonic input sequence
    pub duplicate: bool,         // true when this key was already applied
}
```

- **At-most-once application.** The session records each accepted
  `idempotency_key` with a digest of its payload and the `InputAck` it returned,
  for the session lifetime. A repeated key with the same payload is **not
  re-applied**; the original `InputAck` (same `input_seq`) is returned with
  `duplicate: true`, so a retry is safe and observably a no-op rather than, e.g.,
  sending a prompt twice or toggling a permission back. A repeated key with a
  different payload is rejected. The `InputAck` says the input was accepted, not
  that it was applied: what became of it is the state of its delivery operation
  ([Session-Lifecycle.md § Unified Delivery](Session-Lifecycle.md#unified-delivery)),
  which a duplicate is answered with as it stands.
- **Per-client sequences.** `client_seq` is scoped to `(session, client_id)`.
  Each client instance (a WebUI tab, a TUI, an SDK process, one participant's
  connection in a [multi-participant session](Multi-Participant-Sessions.md))
  generates its own `client_id` and starts its sequence where it likes; two
  clients' sequences never compare. A client that restarts without its state
  takes a new `client_id`. The session assigns a monotonic `input_seq` across all
  clients and applies inputs in `input_seq` order. A `client_seq` that regresses
  within its `client_id` (arrives after a higher one already applied) is rejected
  as a stale/duplicate rather than reordered.
- **Durability.** The idempotency ledger (accepted keys with their digests and
  acks, and the last accepted `client_seq` of each `client_id`) is written with the
  input's delivery operation in one durable write, before the input is dispatched,
  and survives a process restart, a dormant/resume cycle and an executor
  replacement: it lives with the session, not with the process serving it. A
  crash between that write and the dispatch leaves the operation `pending`, and
  it is dispatched once; a crash after the dispatch leaves it `uncertain`, and it
  is reconciled, never dispatched again.
- **Concurrent calls.** Concurrent `input`/`model`/`permissions` calls on one session
  are **serialized by `input_seq`** into a single deterministic order; the
  `respond_to_permission` for a given `req_id` is idempotent on `req_id` as well, so a
  duplicated approval does not double-resolve the prompt. A `req_id` is the agent
  process's own and starts again in a resumed execution, so the ledger keys it with
  the session's execution epoch
  ([Agent-Session-Supervision.md § 3](Agent-Session-Supervision.md#3-durable-supervision-record)):
  a response that names an earlier epoch's `req_id` is refused, never matched to the
  current execution's prompt of the same id.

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

All three mutating endpoints carry the idempotency envelope
(`Idempotency-Key` header + `clientId` and `clientSeq` body fields) and echo the session-assigned
`inputSeq` and a `duplicate` flag (see
[Input idempotency and ordering](#input-idempotency-and-ordering)):

```http
POST /api/v1/sessions/{id}/input
Content-Type: application/json
Idempotency-Key: 5f2c…

{ "kind": "prompt",     "payload": "...", "clientId": "c-3e1a", "clientSeq": 7 }
{ "kind": "keystrokes", "payload": [0x1b, 0x5b, 0x41], "clientId": "c-3e1a", "clientSeq": 8 }
{ "kind": "acp_request","payload": { "jsonrpc": "2.0", ... }, "clientId": "c-3e1a", "clientSeq": 9 }

200 { "session_id": "...", "accepted": true, "inputSeq": 42, "duplicate": false }
```

☐ `keystrokes` and `acp_request` are **raw control**. When they are wired, the server
accepts them only from the session's owner, or from its Manager within the
owner's consent, and records the caller as it does for a prompt. A participant
who holds `drive` sends prompts, not raw control. An `acp_request` is refused when its
method answers a permission or feedback request, which have routes of their own, or
when it names a session other than the addressed one. _Design choice, 2026-12-27._

```http
POST /api/v1/sessions/{id}/model
Idempotency-Key: 91ab…
{ "modelId": "...", "clientId": "c-3e1a", "clientSeq": 10 }
200 { "session_id": "...", "modelId": "...", "accepted": true, "inputSeq": 43, "duplicate": false }
```

```http
POST /api/v1/sessions/{id}/permissions/{req_id}
Idempotency-Key: c07d…
{ "allow": true, "clientId": "c-3e1a", "clientSeq": 11 }
200 { "session_id": "...", "req_id": "...", "allow": true, "accepted": true, "inputSeq": 44, "duplicate": false }
```

A replayed request with a previously-seen `Idempotency-Key` returns the original
`inputSeq` with `"duplicate": true` and does **not** re-apply the effect; one that
reuses a key with a different body is rejected. A request whose `clientSeq`
regresses below one already applied for its `clientId` is rejected as stale. The
`GET /api/v1/sessions/{id}/events` SSE stream carries the per-session `seq` and
supports cursor replay via `Last-Event-ID` / a `from` query parameter, matching the
[durable event stream](#durable-event-stream) contract.

The pre-existing `POST /api/v1/sessions/{id}/stop` and
`POST /api/v1/sessions/{id}/prompt` continue to work; `prompt` is the
unstructured legacy convenience that maps to `AgentInput::Prompt` (a `prompt` call
without an `Idempotency-Key` is treated as a unique one-shot input).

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

## Implementation

- [`crates/ah-running-agent`](../crates/ah-running-agent): Authoritative `RunningAgent` trait, event replay cursors, idempotency tracking, `MockRunningAgent`, and `RemoteRunningAgent`.
- [`crates/ah-agents`](../crates/ah-agents): `AcpRunningAgent` and `PtyRunningAgent` backend adapters.
- [`crates/ah-rest-server`](../crates/ah-rest-server): REST server handlers and `AcpBridgeRunningAgent` adapter.

## Key Integration Tests

- [`crates/ah-running-agent/tests/session_lifecycle_events.rs`](../crates/ah-running-agent/tests/session_lifecycle_events.rs): Verifies sequence-numbered, replayable event streaming subscriptions.
- [`crates/ah-running-agent/tests/cross_agent_messaging.rs`](../crates/ah-running-agent/tests/cross_agent_messaging.rs): Validates multi-agent input routing and response deliveries.
- [`crates/ah-running-agent/tests/login_required_park_release.rs`](../crates/ah-running-agent/tests/login_required_park_release.rs): Tests session parking and resumption during interactive authentication prompts.
- [`crates/ah-agents/tests/sandbox_integration_tests.rs`](../crates/ah-agents/tests/sandbox_integration_tests.rs): Tests running agent execution under sandboxed conditions.
