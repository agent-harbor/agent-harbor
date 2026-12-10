# Agent Messaging and Presence Adapters (AMPA) — Protocol Specification v1.1

**Status:** Draft v1.1
**Editor:** Agent Harbor Team
**Last updated:** 2026-06-07
**Versioning:** v1.1 is an additive extension of v1; v1 adapters and hosts interoperate with v1.1 peers without modification. New capability fields, the `ui_automation` adapter class, and the `inbound/human_attention` notification are all optional. Hosts and adapters declare `protocol_versions: [1, 1.1]` to indicate v1.1 support; the handshake (§4.1) picks the highest mutually-supported version.
**Related specs:**

- [External-Conversation-Routing.md](External-Conversation-Routing.md) — the in-tree `ConversationalChannel` trait this protocol externalizes.
- [Notification-Routing.md](Notification-Routing.md) — the host's notification router that `inbound/human_attention` events surface through.
- [Executor-Enrollment.md](Executor-Enrollment.md) — §6.8 Capability Advertisement, which AMPA `required_executor_features` references.
- [UI-Automation-Adapter-Authoring.md](UI-Automation-Adapter-Authoring.md) — patterns for authoring adapters with `adapter_class: ui_automation`.
- [Telegram-Chat.milestones.org](../milestones/Telegram-Chat.milestones.org), [Slack-Chat.milestones.org](../milestones/Slack-Chat.milestones.org), [GitHub-Channel.milestones.org](../milestones/GitHub-Channel.milestones.org), [GitLab-Channel.milestones.org](../milestones/GitLab-Channel.milestones.org), [Linear-Channel.milestones.org](../milestones/Linear-Channel.milestones.org), [Email-Channel.milestones.org](../milestones/Email-Channel.milestones.org), [WhatsApp-Channel.milestones.org](../milestones/WhatsApp-Channel.milestones.org), [IRC-Channel.milestones.org](../milestones/IRC-Channel.milestones.org), [Zulip-Channel.milestones.org](../milestones/Zulip-Channel.milestones.org), [Matrix-Channel.milestones.org](../milestones/Matrix-Channel.milestones.org) — the ten reference adapters.

---

## 1. Purpose and Scope

### 1.1 What AMPA is

The **Agent Messaging and Presence Adapter (AMPA) Protocol** is a vendor-neutral contract between an _Agent Harbor host_ and an _adapter_ that bridges to an external messaging or presence network (chat platforms, issue trackers, email, IRC, Matrix, voice services, custom enterprise systems, etc.). The protocol carries inbound events, outbound sends, context-fetch requests, binding lookups, credential mediation, agent tool invocations, and lifecycle control between the two peers.

AMPA is defined as a **typed message schema with documented stream semantics** (§3-§4). Concrete transports — JSON-RPC over stdio, JSON-RPC over WebSocket, SSZ over WebSocket, etc. — are _bindings_ of the schema to specific wire encodings (§9). Adapters and hosts that implement different bindings of the same schema version remain interoperable up to the bindings they share.

### 1.2 What AMPA is NOT

- AMPA is **not** an end-user protocol. It does not define how end users authenticate to messaging networks, nor how organizations register OAuth applications. Those are operator/admin concerns documented per network in the cutover runbooks.
- AMPA is **not** a federation protocol. Each adapter mediates exactly one tenant×install relationship with the external network. Federation (Matrix, fediverse, etc.) is handled inside the adapter; the host sees a single logical install.
- AMPA does not prescribe an LLM tool calling convention. AMPA carries tool _invocations_; the LLM's calling convention is the host's concern (MCP, OpenAI tool-calling, Anthropic's tool-use, etc.).
- AMPA does not standardize the _network-side_ protocols (Telegram Bot API, Matrix Client-Server API, etc.). Each adapter speaks whatever the network requires. AMPA only standardizes the _host↔adapter_ boundary.

### 1.3 Goals

1. **One contract; many networks.** The same message types and semantics serve chat platforms (sliding-window), issue trackers (bounded-thread), email (long-poll mailbox), real-time protocols (IRC gateway), federated networks (Matrix), and async queues (Twilio).
2. **One contract; many wires.** The abstract schema admits multiple transport bindings without semantic drift.
3. **Per-adapter extensibility.** Adapters declare _custom agentic tools_ that surface to the agent's LLM when an install is bound, expanding the network-agnostic tool set with network-specific capabilities (Slack Block Kit pickers, GitHub PR review-resolve flows, Linear agent-session activities, etc.).
4. **Tenant-safe.** Adapters never see plaintext credentials at rest, never touch the host's database, and have a scoped permission surface. The reference SDK enforces this by construction.
5. **Operationally clean.** Adapters run as separate OS processes. Host restarts respawn adapters; adapter crashes restart with backoff; the protocol's state model permits resume-from-checkpoint without event loss.
6. **Forward-compatible.** A v1 adapter must still work when the host upgrades to v1.x; an adapter that does not implement an optional method must be ignored cleanly. Major version bumps require explicit negotiation.

---

## 2. Terminology

- **Adapter** — A process external to the host that implements the AMPA protocol and bridges a single network kind (e.g., `telegram`, `slack`, `discord`, `custom-foo`).
- **Host** — The Agent Harbor process that spawns adapters, manages bindings + agents, and presents the network-agnostic API surface (REST, WebUI, ACP).
- **Install** — A row in the host's `chat_org_installs` table representing one tenant's account with one external network (e.g., one Slack workspace install). Every adapter session is associated with exactly one install row.
- **Channel type** — The string identifier of an adapter (`telegram` | `slack` | `github` | …). Stored on the install row; AMPA adapters declare which channel type they handle in their manifest.
- **Binding** — A `chat_user_bindings` / `chat_room_bindings` / `chat_project_bindings` row that resolves an external identity to an Agent Harbor user/workspace.
- **Session** — One live duplex stream between a host and an adapter, associated with one install row. The session's lifetime is bounded by `initialize` and graceful or abrupt termination.
- **Message** — A discrete, typed unit of protocol traffic. AMPA messages are _requests_, _responses_, or _notifications_ (§3.4).
- **Method** — The string identifier of a request or notification (e.g., `outbound/send`, `notifications/inbound_message`).
- **Capability descriptor** — A handshake-declared value describing how the adapter behaves on one axis (conversation unit, body format, auth model, etc.) — see §7.
- **Custom tool** — An adapter-declared agentic capability the LLM can invoke when an install of that channel type is in scope (§6).
- **Stream** — The underlying ordered, reliable, bidirectional channel a transport binding provides. AMPA presumes specific properties of the stream (§3.2).
- **Binding** (in the protocol sense) — A concrete realization of the abstract message schema on a specific transport (§9). Distinct from the routing-table sense above; context disambiguates.

The key words **MUST**, **MUST NOT**, **SHOULD**, **SHOULD NOT**, and **MAY** in this document are to be interpreted as described in RFC 2119/RFC 8174 when, and only when, they appear in all capitals.

---

## 3. Abstract Model

AMPA is layered:

```
+--------------------------------------------------+
|  Application semantics — methods, lifecycle      |  §4-§7
|  (initialize, inbound, outbound, fetch, tools…)  |
+--------------------------------------------------+
|  Message schema — Request / Response /           |  §3.3-§3.4
|  Notification + typed parameter payloads         |
+--------------------------------------------------+
|  Stream contract — properties presumed of the    |  §3.2
|  underlying ordered duplex stream                |
+--------------------------------------------------+
|  Transport binding — concrete wire encoding      |  §9
|  (JSON-RPC/stdio, SSZ/WebSocket, gRPC/UDS, …)    |
+--------------------------------------------------+
```

The application layer is transport-agnostic. The same adapter logic ports across bindings by changing only the bottom layer.

### 3.1 Peers and roles

A session has two peers:

- The **host** (Agent Harbor).
- The **adapter** (the external binary or service).

Both peers MAY initiate requests and emit notifications after the handshake completes (§4.1). The protocol is **fully duplex and symmetric** at the schema layer; specific methods may be defined as host-initiated or adapter-initiated only.

### 3.2 Stream Contract

AMPA presumes the underlying transport provides a **duplex stream** with the following properties. Bindings (§9) MUST realize all of these. Transports that cannot honor a property cannot bind AMPA.

| #   | Property                                                  | Statement                                                                                                                                                                                                                                                                                               |
| --- | --------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| S1  | **Reliable**                                              | Every message either arrives at the peer in full or the stream is reported as failed to both peers. No silent truncation.                                                                                                                                                                               |
| S2  | **In-order per direction**                                | Messages sent in order A → B → C from one peer arrive at the other peer in the order A, B, C.                                                                                                                                                                                                           |
| S3  | **Framed**                                                | Discrete message boundaries are preserved; the recipient receives a sequence of whole messages, not a byte stream.                                                                                                                                                                                      |
| S4  | **Bidirectional**                                         | Either peer can send a message at any time after the handshake completes. There is no "client speaks, server responds" asymmetry.                                                                                                                                                                       |
| S5  | **Half-closeable**                                        | Either peer can signal "no further messages from this side" while still accepting messages from the other side, enabling graceful shutdown.                                                                                                                                                             |
| S6  | **Backpressured**                                         | The receiver can signal "slow down" to the sender. The mechanism is transport-specific; the schema-level effect is that a sender MUST NOT silently drop messages because of pressure.                                                                                                                   |
| S7  | **Authenticated and confidential at the transport layer** | The transport binding MUST specify how the peers establish each other's identity and how the channel is protected from eavesdropping/tampering. For stdio bindings this is implicit (the host spawned the adapter). For network bindings (WebSocket, TCP), TLS + mutual auth or equivalent is REQUIRED. |
| S8  | **Errored cleanly**                                       | If the stream fails, both peers MUST observe a definitive failure event. The protocol does not require explicit retry; reconnection is a session-level concern (§4.5).                                                                                                                                  |

A binding MAY also provide:

- S9 **Stream-level priority / channel multiplexing.** Some bindings (gRPC, HTTP/2-based transports) can interleave high-priority control frames with bulk traffic. AMPA does not require this; it can be useful for adapters that handle firehose events.

### 3.3 Message Taxonomy

Every AMPA message is exactly one of:

- **Request** — a typed call from one peer to the other, expecting exactly one **Response**. Carries a `request_id` unique within the originator's send sequence.
- **Response** — the typed result of an earlier Request. Carries the same `request_id` as its Request. Either contains a **Result** payload or an **Error** payload (§14).
- **Notification** — a typed message expecting no acknowledgement. Carries no `request_id`. Used for inbound event push, health beats, and best-effort signals.

There is no "response with no result" or "request that may or may not be answered" — Requests and Responses are 1:1, Notifications are 1:0.

### 3.4 Message Envelope

Every message carries:

- `kind`: one of `"request"`, `"response"`, `"notification"`.
- `method`: a slash-separated string identifying the method (e.g., `outbound/send`, `notifications/inbound_message`). Present on `request` and `notification` messages. Optional on `response` (the method is implicit from the matching request).
- `request_id`: a request identifier unique within the originator's send sequence on this session. Present on `request` and `response` messages. Absent on `notification`.
- `params`: a typed payload object. The payload schema is defined per method (§5). For `response`, this slot carries the Result OR the Error.
- `version`: the protocol version negotiated at handshake (§4.1). Bindings MAY omit per-message version when the value is invariant for the session; presence is a binding-level choice.

How these fields are encoded on the wire is binding-specific. The semantics are not.

### 3.5 Ordering and Causality

AMPA defines the following ordering rules. Bindings MUST preserve them.

**O1. Same-direction in-order.** Messages from peer A to peer B arrive at B in the order A sent them. Compound consequence: if A sends Request R1, then Notification N, then Request R2, peer B sees R1, then N, then R2.

**O2. Response after Request.** A Response with `request_id = X` MUST be sent strictly after the corresponding Request with `request_id = X` was sent by the requesting peer. (Trivially true given S2.) However, Responses to different Requests MAY be sent in any order:

> Example: Host sends R1, R2, R3 in that order. Adapter may respond R3, R1, R2. This is permitted.

**O3. Initialize is first.** The first message either peer sends in any session is part of the `init/initialize` handshake exchange (§4.1). No other method may be issued until the handshake completes.

**O4. Same-install notification ordering.** Notifications referring to the same `install_id` AND the same `binding_id` (or the same `platform_user_id`, or the same `platform_chat_id`) MUST be delivered in causal order from the originating peer. Cross-resource notifications MAY interleave freely.

> Example: an adapter that observes a user say two things in a chat MUST send the two `notifications/inbound_message` events in the order the user said them. An adapter that observes a user in _room A_ and another user in _room B_ MAY send those notifications in either order, as long as each per-room sequence is preserved.

**O5. Shutdown is last.** Notification `lifecycle/shutdown_intent`, when used, MUST be the last message a peer sends before half-closing its send side (§4.4).

**O6. No request-response within a request payload.** A request payload MUST NOT inline a nested response. To request "send this and tell me the message id", the host issues a Request `outbound/send` and reads the message id from the Response.

### 3.6 What AMPA does not specify at this layer

- _Encoding of identifiers._ `request_id` is a binding-typed value (e.g., 64-bit integer for SSZ, string-or-integer for JSON-RPC).
- _Maximum message size._ Bindings document their limits and how oversized messages are handled. Schema MAY indicate when a payload is expected to be large (e.g., `fetch/thread`); the adapter MAY paginate at the application layer.
- _Concurrency limits._ The host MAY have multiple Requests in flight simultaneously; the adapter MAY too. The application-layer methods document whether they are safe to interleave (§5.4).
- _Idle behavior._ Bindings document keepalive expectations; the application layer's `notifications/heartbeat` (§5.3) is the schema-level expectation.

---

## 4. Session Lifecycle

A session is one duplex stream. Every session passes through the states:

```
                    +------------------+
                    |   Connecting     |  (binding-specific)
                    +--------+---------+
                             |
                             v
                    +------------------+
                    |   Handshaking    |  init/initialize round-trip
                    +--------+---------+
                             |
                             v
                    +------------------+
                    |     Active       |  normal operation
                    +--------+---------+
                             |
                +----------+ +----------+
                v                       v
       +-----------------+    +-----------------+
       | Draining        |    | Errored         |
       | (graceful)      |    | (abrupt)        |
       +--------+--------+    +--------+--------+
                |                       |
                +-----------+-----------+
                            v
                    +------------------+
                    |     Closed       |
                    +------------------+
```

### 4.1 Handshake — `init/initialize`

The host SHALL be the first peer to send a Request after the stream becomes Connected. The Request is:

- **Method:** `init/initialize`
- **Direction:** Host → Adapter
- **Params** (schema, see §11):
  - `protocol_versions`: `[1]` (the list of host-supported protocol major versions, in preference order).
  - `host_info`: `{ name, version, instance_id }` — the host's identity.
  - `install_descriptor`: a transport-opaque pointer that the adapter uses in subsequent credential/state requests. See §8 for how this maps to actual credentials.
  - `requested_capabilities`: free-form bag the host may use to negotiate optional features.
- **Result** (schema):
  - `protocol_version`: the chosen major version (one of the offered).
  - `adapter_info`: `{ name, version, build_id }`.
  - `capabilities`: the adapter's declared capability descriptors (§7), a superset of the manifest. Runtime values may refine manifest defaults (e.g., a feature-flagged adapter declares fewer methods than its manifest).
  - `custom_tools`: the agentic tools (§6) the adapter exposes for this install.

If the host and adapter share no compatible protocol version, the adapter MUST respond with an Error and the session terminates.

The handshake completes when the host receives the Response. From that moment, either peer MAY issue any method permitted by the agreed capabilities.

> _Note._ AMPA versioning is per-session: each session begins with a fresh negotiation. An adapter that adds a method at v1.4 can be ignored by a v1.0 host; the host simply doesn't call it.

### 4.2 Active state

Any method permitted by the negotiated capabilities and the adapter's declared `custom_tools` may be issued. Methods are classified into namespaces (§5):

- `inbound/*` — adapter pushes events into the host.
- `outbound/*` — host asks adapter to send.
- `fetch/*` — host asks adapter for read-only context.
- `binding/*` — both directions; binding lookups.
- `credential/*` — adapter requests credentials from the host.
- `tool/*` — host invokes a custom tool on the adapter.
- `lifecycle/*` — session control.
- `health/*` — heartbeats + metric updates.
- `state/*` — opaque-state checkpoint/resume.

### 4.3 Backpressure and flow control

A peer experiencing pressure MAY signal it via the binding's transport-layer mechanism (TCP window, HTTP/2 flow control, WebSocket buffering, etc.). The sender MUST respect the signal — i.e., slow its send rate or wait for capacity — and MUST NOT discard messages it has already enqueued.

For long-running adapters that buffer in-process (e.g., Matrix `/sync`, IRC channel firehose), the adapter MUST also implement application-layer rate limiting: do not send `notifications/inbound_message` faster than the host can consume. Hosts MAY indicate per-method rate budgets via `health/budget_update` notifications (§5.3).

### 4.4 Graceful shutdown — `lifecycle/shutdown_intent`

Either peer MAY initiate graceful shutdown by sending:

- **Method:** `lifecycle/shutdown_intent` (Notification)
- **Direction:** Either
- **Params:** `{ reason: "host_restart" | "adapter_restart" | "credentials_revoked" | "stream_idle_timeout" | string, drain_deadline_ms: u64 }`

After sending `shutdown_intent`, the sender:

1. MUST half-close its send side after `drain_deadline_ms` elapses (or sooner if it has nothing more to send).
2. MUST continue to read from the stream until the other peer half-closes its send side.
3. MUST NOT send new Requests after `shutdown_intent`; it MAY still respond to in-flight Requests.

The recipient SHOULD complete in-flight Requests, stop initiating new ones, and follow the same drain pattern.

### 4.5 Abrupt termination and reconnect

If the stream fails (S8) without a `shutdown_intent`, both peers SHALL treat the session as Errored and discard all in-flight Requests as failed.

**Reconnection** is the host's prerogative: the host MAY spawn a fresh adapter session for the same install. The adapter is stateless across sessions by default — the host owns durable state (in `chat_org_installs.install_metadata`). On reconnect, the adapter MAY:

1. Issue `state/load` (§5.6) to retrieve its last persisted opaque state (e.g., Matrix since-token, Zulip queue cursor, IMAP UID-NEXT) and resume from it.
2. Continue without state if not applicable.

The host SHALL ignore duplicate inbound events whose `delivery_id` is already in `chat_webhook_deliveries`. Adapters SHOULD attach a `delivery_id` to every inbound event when the network provides a stable id; otherwise the host's idempotency layer is a best-effort.

---

## 5. Methods

This section enumerates the v1 methods. Each entry gives method name, direction, kind, schema reference (§11), and semantics.

> Notation: **H → A** = host calls adapter. **A → H** = adapter calls host. **Req** = Request. **Notif** = Notification.

### 5.1 init/\* — handshake

| Method                      | Dir   | Kind | Purpose                                                                                                                                    |
| --------------------------- | ----- | ---- | ------------------------------------------------------------------------------------------------------------------------------------------ |
| `init/initialize`           | H → A | Req  | Negotiate version, exchange capabilities, register custom tools. §4.1. MUST be first.                                                      |
| `init/refresh_capabilities` | H → A | Req  | Renegotiate capabilities mid-session (rare — adapter feature-flag flip). Adapter SHOULD support if its capabilities can change at runtime. |

### 5.2 inbound/\* — adapter pushes events to host

| Method                      | Dir   | Kind  | Purpose                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| --------------------------- | ----- | ----- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `inbound/message`           | A → H | Notif | An end-user message arrived from the network. Payload includes the network-agnostic `InboundMessage` (§11). The host's dispatcher applies attention model + binding lookup + agent dispatch.                                                                                                                                                                                                                                                                                                                                     |
| `inbound/thread_event`      | A → H | Notif | A thread-level event in a BoundedThread adapter (issue opened, PR closed, etc.). Distinct from `inbound/message` so hosts can route differently.                                                                                                                                                                                                                                                                                                                                                                                 |
| `inbound/presence`          | A → H | Notif | A user came online / went offline (where the network exposes presence). Optional.                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| `inbound/membership_change` | A → H | Notif | A room/channel membership changed (user joined, left, was kicked). Used for room-binding lifecycle.                                                                                                                                                                                                                                                                                                                                                                                                                              |
| `inbound/auth_event`        | A → H | Notif | The network signaled an auth lifecycle event (token expired, install revoked, OAuth refresh required). Triggers host-side reauth flow.                                                                                                                                                                                                                                                                                                                                                                                           |
| `inbound/relay_payload`     | A → H | Notif | The adapter received a relay-mode webhook the host should index in `chat_webhook_deliveries`. Used by SendGrid/Mailgun/Postmark email relays and similar.                                                                                                                                                                                                                                                                                                                                                                        |
| `inbound/human_attention`   | A → H | Notif | **v1.1.** The adapter needs human attention (login expired, CAPTCHA, ToS prompt, 2FA, account flagged, ambiguous UI state). The host publishes a `Notification` via [Notification Routing](Notification-Routing.md) and awaits a response. Adapter sets `correlation_id` so the host's reply (delivered as a `tool/event` or as a follow-up `inbound/human_attention_response` notification per the negotiated `attention_response_mode`) can be matched. Only adapters declaring `may_request_human_attention = true` may emit. |

All inbound notifications carry `delivery_id` when available, `install_id` (always), and a per-event causal timestamp.

#### `inbound/human_attention` payload (v1.1)

```json
{
  "correlation_id": "ulid-here",
  "kind": "two_factor | captcha | login_expired | tos_prompt | account_flagged | attention",
  "title": "Short summary surfaced to user",
  "body": "Optional longer description",
  "body_format": "text | markdown | html",
  "expect_response": true,
  "response_schema": {
    /* JSON Schema */
  },
  "urgency": "low | medium | high | critical",
  "expires_in_secs": 300,
  "visual_handoff_url": "https://...optional",
  "extras": {
    /* adapter-specific */
  }
}
```

`visual_handoff_url` is the adapter's view URL: the live view of the session its primitive drives, signed in as the bot's account, so whoever opens it drives that account. _Proposed (§10.7):_ it is a bearer secret; the host keeps it from every sink, read and log, and gives the addressed person, signed in, a handoff link instead, which is single-use, bound to that person's identity, and refused 60 seconds after it is minted. This holds for every `kind`, `account_flagged` included. Until the host can attest an adapter's view it keeps none: it drops the URL, and every delivery says that take-over is unavailable (§10.7, HS10).

When `expect_response = true`, the host responds via the same correlation through:

- `tool/event` notification carrying `{ correlation_id, response: ResponsePayload }`, if the adapter declared `attention_response_mode = "tool_event"` in `init/initialize`; or
- `outbound/send`-style `attention_response` request, if `attention_response_mode = "request"`.

The adapter unblocks its in-progress operation upon receipt.

### 5.3 outbound/_, health/_, lifecycle/\*

| Method                      | Dir   | Kind  | Purpose                                                                                                                                                                                                                                                             |
| --------------------------- | ----- | ----- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `outbound/send`             | H → A | Req   | Send a message to the network. Payload is an `OutboundMessage` (§11) with target reference (room/channel/user/thread), body, optional thread context, optional rendering hints. Result carries the platform-side message id and any platform-specific receipt data. |
| `outbound/edit`             | H → A | Req   | Edit a previously sent message (networks that support edits). Optional capability.                                                                                                                                                                                  |
| `outbound/delete`           | H → A | Req   | Delete a previously sent message. Optional.                                                                                                                                                                                                                         |
| `outbound/reaction`         | H → A | Req   | Add/remove a reaction. Optional.                                                                                                                                                                                                                                    |
| `health/heartbeat`          | both  | Notif | Periodic liveness. Default cadence 30s; bindings MAY override. Carries cumulative metric counters in the payload.                                                                                                                                                   |
| `health/budget_update`      | H → A | Notif | Host advises adapter of remaining per-method quota (e.g., "you have 100 outbound/send budgets remaining this minute"). Optional.                                                                                                                                    |
| `health/alert`              | A → H | Notif | Adapter signals a degraded condition (rate-limited, mailbox unreachable, peer-server quit IRC) the host should reflect in `install.last_error`.                                                                                                                     |
| `lifecycle/shutdown_intent` | both  | Notif | Graceful shutdown signal. §4.4.                                                                                                                                                                                                                                     |
| `lifecycle/pause`           | H → A | Req   | Pause inbound delivery without tearing down the session. Useful for tenant suspend, maintenance windows. The adapter MUST stop emitting `inbound/*` until `lifecycle/resume`.                                                                                       |
| `lifecycle/resume`          | H → A | Req   | Resume after pause.                                                                                                                                                                                                                                                 |

### 5.4 fetch/\* — host reads context from adapter

The fetch methods are the agent's read-side surface for context the host's local cache does not have.

| Method                  | Dir   | Kind | Purpose                                                                                                                                                                                                                          |
| ----------------------- | ----- | ---- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `fetch/thread`          | H → A | Req  | BoundedThread adapters: return the full thread body + comments. The agent's invocation-context builder calls this on the addressed thread.                                                                                       |
| `fetch/recent_history`  | H → A | Req  | SlidingWindow adapters: return the last N messages in a room/conversation. Falls back to the host's buffered `channel_messages` for adapters that don't expose history.                                                          |
| `fetch/user_profile`    | H → A | Req  | Return the user record (display name, email-when-permitted, network-role-when-permitted) for a platform_user_id. Backs the agent's `chat_get_user` tool.                                                                         |
| `fetch/room_members`    | H → A | Req  | Return the current members of a room. Backs `chat_list_room_members`.                                                                                                                                                            |
| `fetch/search_messages` | H → A | Req  | Optional. When the network has a native message-search API (Slack, Zulip, Teams, JIRA), the adapter exposes it here. Adapters that lack native search MAY return `unsupported` (§14); the host falls back to its buffered index. |

These methods are _idempotent and safe to interleave_. A host may have multiple `fetch/*` requests outstanding simultaneously.

### 5.5 binding/\* and credential/\* — host services exposed to adapter

These methods are A → H. The host is the keymaster and the source of truth for bindings.

| Method                         | Dir   | Kind | Purpose                                                                                                                                                                                                                                                                                     |
| ------------------------------ | ----- | ---- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `binding/lookup_user`          | A → H | Req  | "Is `platform_user_id=X` bound to an AH user?" Adapter calls when it needs the allowlist check; the host's reply is `bound \| unbound \| revoked`.                                                                                                                                          |
| `binding/lookup_room`          | A → H | Req  | "Is `platform_chat_id=X` bound to an AH workspace?"                                                                                                                                                                                                                                         |
| `binding/lookup_project`       | A → H | Req  | "Is `platform_project_id=X` bound?"                                                                                                                                                                                                                                                         |
| `binding/list_user_workspaces` | A → H | Req  | "What workspaces can `platform_user_id=X` reach?" Backs the Flow-B picker rendering.                                                                                                                                                                                                        |
| `credential/fetch_install`     | A → H | Req  | Adapter requests its install's decrypted credentials (network bot tokens, OAuth tokens, IMAP/SMTP passwords, etc.). The host releases only the credentials of any install in this session's install scope (see §10.2). Adapters SHOULD cache results in memory only and NEVER persist them. |
| `credential/rotate_oauth`      | A → H | Req  | Adapter completed an OAuth token refresh; new tokens persisted in `install_metadata`.                                                                                                                                                                                                       |
| `idempotency/check_delivery`   | A → H | Req  | Adapter asks "have you already processed `delivery_id=X`?" Host returns `seen \| unseen`. Adapter SHOULD pre-flight every inbound event before dispatching to the agent.                                                                                                                    |

Hosts MUST authorize every adapter request against the session's install scope. An adapter MUST NOT be able to read another install's credentials, even if it tries.

### 5.6 state/\* — opaque-state checkpoint and resume

| Method        | Dir   | Kind | Purpose                                                                                                                                                                                                |
| ------------- | ----- | ---- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `state/save`  | A → H | Req  | Adapter checkpoints opaque state (Matrix since-token, Zulip queue cursor, IMAP UID-NEXT, etc.). Host persists in `install_metadata.adapter_state`. Payload is a byte-string; host treats it as opaque. |
| `state/load`  | A → H | Req  | Adapter retrieves the last persisted state at session start. Returns the bytes and a `saved_at` timestamp.                                                                                             |
| `state/clear` | A → H | Req  | Adapter requests the host discard persisted state (post-reset, after re-auth).                                                                                                                         |

Per §3.5 O4, `state/save` for the same install MUST be ordered: a later `state/save` overwrites the earlier. The adapter SHOULD include a monotonic `epoch` to detect out-of-order persistence.

A checkpoint covers the inbound events the adapter emitted before it. The adapter MUST emit every event a cursor passes before the `state/save` that stores that cursor, and the host MUST answer a `state/save` only after it has durably accepted every inbound event of that install it received before the save (by O1, all of those events). A crash on either side then never loses an event the saved cursor has passed; it can only replay events after the last saved cursor, which `delivery_id` deduplicates (§10.5).

### 5.7 tool/\* — agentic-tool invocation

| Method        | Dir   | Kind  | Purpose                                                                                                                                                                                                |
| ------------- | ----- | ----- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `tool/invoke` | H → A | Req   | Host invokes a custom tool (§6) declared by the adapter. Payload carries tool name + JSON-Schema-validated args. Result carries the tool's typed return value.                                         |
| `tool/event`  | A → H | Notif | The adapter pushes an asynchronous tool-event back to the host (e.g., the user clicked an interactive button the adapter posted via a tool earlier). The host routes to the agent's tool-event stream. |
| `tool/cancel` | H → A | Req   | Cancel an in-flight long-running tool invocation. Adapter SHOULD honor by aborting and returning a `cancelled` error.                                                                                  |

---

## 6. Custom Agentic Tools (Extension Mechanism)

The agent's LLM-facing tool surface is the **union** of network-agnostic AH tools (`chat_search_messages`, `chat_get_user`, etc.) and per-network tools the bound adapter declares. This is AMPA's primary extensibility mechanism.

### 6.1 Tool declaration

A custom tool is declared in the adapter's manifest (§8) and re-confirmed in the `init/initialize` Response. Declaration is JSON-Schema-based:

```json
{
  "name": "slack_post_block_kit_picker",
  "namespace": "slack",
  "description": "Post an ephemeral message containing a Block Kit picker. Useful when the agent needs the user to pick from a set of options interactively.",
  "input_schema": {
    "type": "object",
    "required": ["channel_id", "user_id", "title", "options"],
    "properties": {
      "channel_id": { "type": "string" },
      "user_id": { "type": "string" },
      "title": { "type": "string" },
      "options": {
        "type": "array",
        "items": {
          "type": "object",
          "properties": { "id": { "type": "string" }, "label": { "type": "string" } },
          "required": ["id", "label"]
        }
      }
    }
  },
  "output_schema": {
    "type": "object",
    "required": ["picker_id"],
    "properties": { "picker_id": { "type": "string" } }
  },
  "side_effects": ["sends_message", "schedules_tool_event"],
  "estimated_cost_class": "network_io"
}
```

`namespace` is the channel type. The host MUST prefix the tool when registering with the LLM (e.g., `slack__slack_post_block_kit_picker`) to prevent name collisions with other adapters' tools. Adapters MAY follow the convention internally too.

### 6.2 Tool invocation

When the LLM (during agent dispatch on an install of channel type `slack`) calls `slack__slack_post_block_kit_picker`, the host:

1. Validates args against `input_schema`.
2. Issues `tool/invoke` to the Slack adapter session.
3. Awaits the Response; validates its payload against `output_schema`.
4. Returns the result to the LLM.

The host MUST NOT expose a tool to the LLM if no install of the tool's `namespace` is currently in scope for the agent invocation.

### 6.3 Asynchronous tool events

Some custom tools have long-tail side effects (a posted picker waits for a user click). The adapter MAY emit `tool/event` notifications later. The host correlates the event to the original invocation via an opaque `correlation_id` the adapter returned in the tool's output.

The host's runtime is responsible for routing these events to the agent — either delivering them via the agent's event stream (matching ACP) or buffering them for the next agent turn. Specifics are out of scope for AMPA.

### 6.4 Tool budgets and rate limits

The host MAY attach `budget_hint` fields when invoking long-running tools to suggest deadlines. The adapter MAY enforce per-tool concurrency caps and surface "tool would exceed quota" as an Error. Detailed budget semantics are policy decisions left to the host.

### 6.5 Common-tool re-publishing

To avoid every adapter re-declaring the same tools, AMPA defines a small set of **common tools** the adapter MAY simply opt into (`opt_in: ["search_messages", "user_lookup", "room_member_list", "recent_history", "thread_fetch"]`) instead of redeclaring. The host registers these as network-agnostic tools that route into `fetch/*` methods of the relevant adapter.

---

## 7. Capability Descriptors

The host renders network-agnostic UX and routing based on capability values the adapter declares. v1 capabilities (matches the in-tree `ConversationalChannel` trait):

| Capability                      | Type                | Examples                                                                                                                                                                       |
| ------------------------------- | ------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `channel_type`                  | string              | `"telegram"`, `"slack"`, `"github"`, `"custom-foo"`                                                                                                                            |
| `conversation_unit`             | enum                | `sliding_window` \| `bounded_thread` \| `hybrid` (per-context, see below)                                                                                                      |
| `body_format`                   | enum                | `plain_text` \| `markdown` \| `gfm_markdown` \| `slack_mrkdwn` \| `slack_block_kit` \| `matrix_message` \| `adaptive_card` \| `email_multipart` \| `whatsapp_template`         |
| `mention_resolution`            | discriminated union | `addressed` \| `event_driven` \| `string_match { bot_handle }` \| `structured_field { field_path }`                                                                            |
| `auth_model`                    | discriminated union | `bot_token` \| `oauth_with_refresh { scopes }` \| `github_app_like { app_pem_path, installation_id_field }` \| `email_mailbox` \| `credentials` \| `api_key` \| `access_token` |
| `webhook_signature_scheme`      | discriminated union | `none` \| `hmac_sha256 { header, secret_source }` \| `ed25519 { header }` \| `shared_secret { header }`                                                                        |
| `recommended_inbound_transport` | enum                | `webhook` \| `long_poll` \| `gateway_ws` \| `mailbox_poll` \| `irc_gateway`                                                                                                    |
| `attention_capability`          | enum                | `full_read_act_on_mention` \| `mention_only_backfill_on_invoke` \| `per_room { lookup }`                                                                                       |
| `supports_threading`            | enum                | `none` \| `flat_replies` \| `bounded_threads` \| `topic_scoped`                                                                                                                |
| `supports_attachments`          | bool                | true / false                                                                                                                                                                   |
| `supports_voice`                | bool                | (forward-looking)                                                                                                                                                              |
| `delivery_id_header`            | optional string     | `"X-GitHub-Delivery"`, `"webhook-id"`, `"Linear-Delivery"`, `"Message-ID"`                                                                                                     |

### 7.1 v1.1 capability additions

The following capability fields are additive in v1.1. Hosts that do not understand them treat them as defaults (`adapter_class = api_native`, `requires_*` = false, `may_request_human_attention = false`).

| Capability                    | Type                       | Examples                                                                                                                                            |
| ----------------------------- | -------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------- |
| `adapter_class`               | enum                       | `api_native` \| `ui_automation`                                                                                                                     |
| `required_executor_features`  | array of `RequiredFeature` | `[{ name: "browser.automation", version_req: ">=1.0" }, { name: "messaging.imessage", version_req: ">=1.0", scope_required: "PerSessionAccount" }]` |
| `requires_browser_profile`    | bool                       | `true` for adapters that drive `ah browser`                                                                                                         |
| `requires_desktop_session`    | bool                       | `true` for adapters that drive `ah desktop`                                                                                                         |
| `requires_human_bootstrap`    | bool                       | `true` for adapters whose first session needs a one-time human login                                                                                |
| `may_request_human_attention` | bool                       | `true` if the adapter emits `inbound/human_attention` notifications                                                                                 |
| `session_persistence`         | enum                       | `cookies_in_profile` \| `passwordstore_with_unlock` \| `tokens_in_install`                                                                          |
| `expected_volume`             | enum                       | `low_marketing` \| `moderate_support` \| `high_throughput` — sizing hint for placement and rate-limit defaults                                      |
| `terms_of_service_url`        | optional string            | URL to the platform's ToS; surfaced in install UI for `ui_automation` adapters as a compliance prompt                                               |

`RequiredFeature` follows the schema declared in [Executor-Enrollment.md § 6.8 Capability Advertisement](Executor-Enrollment.md#68-capability-advertisement):

```json
{
  "name": "browser.automation",
  "version_req": ">=1.0",
  "attribute_constraints": [{ "kind": "Contains", "key": "engines", "value": "chromium" }],
  "scope_required": null
}
```

When a session is launched for an install whose adapter declares non-empty `required_executor_features`, the host scheduler uses these constraints as inputs to the placement algorithm (§6.8). A session for which no executor advertises the required features fails with `NoMatchingExecutor` and surfaces the unmet constraint to the operator.

### 7.2 `adapter_class` semantics

`api_native`: the adapter speaks the network's official API (Bot API, REST, WebSocket gateway, IMAP/SMTP, etc.). No browser or desktop session is required. The default for all v1 reference adapters.

`ui_automation`: the adapter drives a real client UI as if it were a human user — `ah browser` for web clients (Mastodon, Bluesky, Threads, Reddit, Twitter/X, LinkedIn, etc.), `ah desktop` for native clients (iMessage on macOS, Signal Desktop, WeChat/KakaoTalk Desktop). The host MUST:

1. Render a compliance prompt on install referencing the `terms_of_service_url` and requiring explicit operator acknowledgement.
2. Default sandbox profile to VM-class for the adapter's session (§10).
3. Default network egress allowlist to the platform's domains plus the adapter's LLM/API endpoints.
4. Apply tighter rate-limit defaults (`expected_volume` adjusts these downward for `low_marketing`).
5. Bind the adapter to a specific `agent_browser_profile_id` or `desktop_session_id` per install.

See [UI-Automation-Adapter-Authoring.md](UI-Automation-Adapter-Authoring.md) for the patterns adapters of this class follow.

---

The `hybrid` value for `conversation_unit` instructs the host that the adapter additionally implements `init/conversation_unit_for_context` to resolve the unit per inbound. Zulip is the reference example (stream-level sliding window + topic-level bounded thread).

New capability values are added by minor protocol revisions. Adapters declaring an enum value the host does not recognize cause the host to log a warning and proceed treating the value as the namespace's default; this is the forward-compatibility lever.

---

## 8. Adapter Manifest

The manifest is a JSON document (`<adapter-name>.json`) that:

1. Tells the host where to find and how to launch the adapter binary.
2. Declares capabilities (the same values the adapter will return at `init/initialize`, plus deployment-level overrides).
3. Declares install-time configuration (the form schema the host's WebUI renders for tenant admins).
4. Declares custom tools.
5. Declares the trust/sandbox model.

### 8.1 Schema

```json
{
  "schema_version": "ampa-manifest/v1",
  "name": "ah-adapter-slack",
  "channel_type": "slack",
  "version": "1.0.0",
  "protocol_versions": [1],
  "binary": "/usr/local/lib/ah-adapters/slack/ah-adapter-slack",
  "args": ["serve", "--stdio"],
  "transport": {
    "kind": "stdio_json_rpc",
    "framing": "newline_delimited"
  },
  "capabilities": {
    "conversation_unit": "sliding_window",
    "body_format": "slack_block_kit",
    "mention_resolution": { "kind": "structured_field", "field_path": "authorizations.0.user_id" },
    "auth_model": {
      "kind": "oauth_with_refresh",
      "scopes": ["chat:write", "channels:history", "..."]
    },
    "webhook_signature_scheme": {
      "kind": "hmac_sha256",
      "header": "X-Slack-Signature",
      "secret_source": "OrgInstall"
    },
    "recommended_inbound_transport": "webhook",
    "attention_capability": "full_read_act_on_mention",
    "supports_threading": "flat_replies",
    "supports_attachments": true,

    "adapter_class": "api_native",
    "required_executor_features": [],
    "requires_browser_profile": false,
    "requires_desktop_session": false,
    "requires_human_bootstrap": false,
    "may_request_human_attention": false,
    "session_persistence": "tokens_in_install",
    "expected_volume": "moderate_support"
  },
  "install_form_schema": {
    "fields": [
      { "name": "team_id", "label": "Slack Workspace ID", "type": "string", "required": true },
      { "name": "bot_token", "label": "Bot User OAuth Token", "type": "secret", "required": true },
      { "name": "signing_secret", "label": "Signing Secret", "type": "secret", "required": true },
      { "name": "app_id", "label": "App ID", "type": "string", "required": false }
    ]
  },
  "custom_tools": [
    {
      "name": "slack_post_block_kit_picker",
      "namespace": "slack",
      "description": "...",
      "input_schema": { "...": "..." },
      "output_schema": { "...": "..." }
    }
  ],
  "common_tools_opt_in": ["search_messages", "user_lookup", "room_member_list", "recent_history"],
  "security": {
    "sandbox": "none | seccomp | landlock | wasmtime",
    "filesystem_access": "none | scratch_tmpdir | configured_paths",
    "network_access": "outbound_only | none",
    "syscalls": ["..."]
  },
  "process_lifecycle": {
    "per_install_session": true,
    "max_concurrent_sessions": 100,
    "respawn_policy": "on_exit | on_crash | never"
  },
  "minimum_host_version": "0.x.y"
}
```

### 8.2 Discovery

The host scans on boot:

- `/etc/ah/adapters/*.json` — system-wide.
- `$XDG_CONFIG_HOME/ah/adapters/*.json` — per-user.
- `$AH_ADAPTER_PATH` — colon-separated extra search paths (testing, dev environments).

Discovery is hot-reloadable on `SIGHUP` to the host.

### 8.3 Install-time configuration

When a tenant admin installs an adapter via the host's WebUI:

1. Host reads the manifest's `install_form_schema`.
2. Renders the form. Submission goes to a generic REST endpoint that takes `channel_type` + the form fields.
3. Host stores the form values as `chat_org_installs.install_metadata` (secrets envelope-encrypted).
4. Host spawns a session and `init/initialize` runs.

No per-adapter REST handler is needed. The form schema is the contract.

### 8.4 Per-install vs. shared sessions

Some adapters (Slack, GitHub) hold one connection per install and benefit from a per-install process. Others (a stateless REST-only adapter) can multiplex many installs through one process, within the tenant bound of §10.4. The manifest's `process_lifecycle` declares which mode the adapter prefers. The host MAY override based on operational policy (e.g., always isolate untrusted adapters one-per-install).

### 8.5 UI-automation manifest example (v1.1)

Adapters with `adapter_class: ui_automation` declare browser/desktop binding requirements, executor feature requirements, and `may_request_human_attention: true`. Example for a Mastodon UI-automation adapter:

```json
{
  "schema_version": "ampa-manifest/v1.1",
  "name": "ah-adapter-mastodon-ui",
  "channel_type": "mastodon",
  "version": "1.0.0",
  "protocol_versions": [1, 1.1],
  "binary": "/usr/local/lib/ah-adapters/mastodon-ui/ah-adapter-mastodon-ui",
  "args": ["serve", "--stdio"],
  "transport": { "kind": "stdio_json_rpc", "framing": "newline_delimited" },
  "capabilities": {
    "conversation_unit": "sliding_window",
    "body_format": "markdown",
    "mention_resolution": { "kind": "string_match", "bot_handle": "@bot" },
    "auth_model": { "kind": "credentials" },
    "webhook_signature_scheme": { "kind": "none" },
    "recommended_inbound_transport": "gateway_ws",
    "attention_capability": "full_read_act_on_mention",
    "supports_threading": "flat_replies",
    "supports_attachments": true,

    "adapter_class": "ui_automation",
    "required_executor_features": [
      {
        "name": "browser.automation",
        "version_req": ">=1.0",
        "attribute_constraints": [{ "kind": "Contains", "key": "engines", "value": "chromium" }]
      }
    ],
    "requires_browser_profile": true,
    "requires_desktop_session": false,
    "requires_human_bootstrap": true,
    "may_request_human_attention": true,
    "session_persistence": "cookies_in_profile",
    "expected_volume": "low_marketing",
    "terms_of_service_url": "https://docs.joinmastodon.org/user/acceptable-use/"
  },
  "install_form_schema": {
    "fields": [
      { "name": "instance_url", "label": "Mastodon Instance", "type": "string", "required": true },
      {
        "name": "bot_handle",
        "label": "Bot Account Handle (@user)",
        "type": "string",
        "required": true
      },
      {
        "name": "agent_browser_profile_id",
        "label": "Agent Browser Profile",
        "type": "agent_browser_profile_ref",
        "required": true
      }
    ]
  },
  "custom_tools": [],
  "common_tools_opt_in": ["search_messages", "user_lookup", "recent_history"],
  "security": {
    "sandbox": "vm_required",
    "filesystem_access": "configured_paths",
    "network_access": "outbound_only"
  },
  "process_lifecycle": {
    "per_install_session": true,
    "max_concurrent_sessions": 1,
    "respawn_policy": "on_crash"
  },
  "minimum_host_version": "0.x.y"
}
```

The `agent_browser_profile_ref` form field type is rendered as a dropdown of existing profiles in the host's WebUI (created via `ah browser-profiles add` or the WebUI's profile manager). Selecting one binds the install to that profile for life. UI-automation adapters MUST validate at session start that the bound profile exists and is healthy.

---

## 9. Transport Bindings

A binding documents how the abstract message envelope, message kinds, and stream contract realize on a specific wire.

### 9.1 Binding: JSON-RPC 2.0 over stdio (REQUIRED for v1 reference implementations)

**Wire encoding:** JSON-RPC 2.0 (RFC: jsonrpc.org spec). Messages framed by Content-Length + double-CRLF headers (LSP convention) **or** by single-newline delimiters (manifest's `framing: "newline_delimited"`).

**Message mapping:**

| AMPA         | JSON-RPC                                                                   |
| ------------ | -------------------------------------------------------------------------- |
| Request      | JSON-RPC Request object with `id`                                          |
| Response     | JSON-RPC Response object with matching `id` and either `result` or `error` |
| Notification | JSON-RPC Notification (no `id`)                                            |
| `method`     | `method`                                                                   |
| `params`     | `params`                                                                   |
| `request_id` | `id`                                                                       |

**Stream contract realization:**

- S1-S5 — implicit in pipes; the OS guarantees byte ordering and EOF.
- S6 — relies on pipe buffer; adapters SHOULD batch writes and respect the OS-level backpressure (`write()` blocks).
- S7 — implicit: the host spawned the adapter as a child process; environment + arg passing is the auth.
- S8 — adapter exit (EOF on stdout or unexpected stdin close) signals stream failure.

**Limits:** Bindings default to a 4 MiB max message size. Adapters that need larger SHOULD paginate (`fetch/recent_history` with cursor pagination, etc.) or stream via a side channel the host advertises.

### 9.2 Binding: JSON-RPC 2.0 over WebSocket (RECOMMENDED for long-lived adapters)

**Wire encoding:** JSON-RPC 2.0 over WebSocket frames. One AMPA message per WS frame (or per JSON-RPC batch within one frame).

**Authentication:** TLS + client certificate, OR a host-issued bearer token in the WebSocket subprotocol header, OR equivalent.

**Stream contract:** WebSocket's ordered + reliable delivery satisfies S1-S4. Close frames realize S5/S8. WS application-level keepalives realize S6 indirectly.

**Use cases:** Adapters that survive host restarts; adapter processes that handle many installs concurrently (of one tenant unless first-party, §10.4); remote adapter deployments (the adapter runs on a separate host).

### 9.3 Binding: SSZ over WebSocket (OPTIONAL, for typed-binary high-throughput)

**Wire encoding:** Simple Serialize (Ethereum consensus-spec serialization). Each message is an SSZ-encoded `AMPAMessage` container with discriminator + per-method payload schemas registered via SSZ type-registry. WebSocket binary frames carry one SSZ message each.

**Schema generation:** The protocol's reference schema (§11) is published as a `.ssz` / Python+TypeScript bindings package. Adapters compile against the schema.

**Stream contract:** Same as 9.2; binary framing replaces JSON parsing for performance-critical adapters (high-volume Discord guilds, dense IRC networks).

### 9.4 Binding: gRPC over Unix Domain Socket (OPTIONAL)

**Wire encoding:** gRPC. Each AMPA method maps to one gRPC unary or server-streaming RPC. Notifications map to server-streaming RPCs the receiver subscribes to.

**Trade-offs:** gRPC's HTTP/2 framing satisfies all stream-contract properties cleanly, including S9 priority via HTTP/2 streams. The cost is the gRPC dependency; this binding is appropriate for ecosystems already using gRPC.

### 9.5 Custom bindings

Operators MAY define additional bindings (e.g., AMQP-mediated for queue-buffered adapters, libp2p for decentralized deployments). A custom binding's specification MUST document:

1. The wire encoding of `{kind, method, request_id, params}`.
2. How stream-contract properties S1-S8 are realized.
3. The authentication + confidentiality story.
4. The framing and size limits.

Adapters and hosts MAY use any binding both sides implement; cross-binding compatibility is not required.

---

## 10. Security Model

### 10.1 Trust boundaries

The host is the **trusted root**: it owns the database, the tenant data keys, the binding state, and the authorization policy. The adapter is **trusted by configuration**: an operator chose to install it. The adapter's effective permissions are:

- Network access (to talk to its target platform).
- Filesystem access per the manifest's `security.filesystem_access` declaration.
- Through-the-protocol access to its install's credentials, bindings, and idempotency state.

Adapters MUST NOT have:

- Direct database access.
- Access to other installs' data.
- Persistent credential storage. The adapter MAY cache credentials in memory; it MUST NOT write them to disk.
- Any system capability the manifest does not declare.

### 10.2 Credential mediation

Plaintext credentials (bot tokens, OAuth refresh tokens, IMAP passwords, etc.) live in `chat_org_installs.install_metadata` envelope-encrypted under the tenant's DEK. The adapter NEVER sees them at rest. To use them, the adapter issues `credential/fetch_install`; the host:

1. Verifies that the requested `install_id` is in the session's install scope: the install or installs the host bound to this session (the `install_descriptor` of §4.1). A request naming any other install is refused and recorded in the audit log, whatever its channel type.
2. Decrypts the credential under the tenant DEK.
3. Returns the plaintext in the Response.
4. Records the access in an audit log.

The adapter SHOULD cache the result in memory only for the lifetime of the session (or until the host signals `inbound/auth_event` indicating the credentials changed).

### 10.3 Sandboxing options

The manifest declares one of:

| Sandbox    | Description                                                                                                                                     |
| ---------- | ----------------------------------------------------------------------------------------------------------------------------------------------- |
| `none`     | Adapter runs as the host's UID. Acceptable for first-party in-tree adapters; the operator is trusting Agent Harbor itself.                      |
| `seccomp`  | Adapter runs under a seccomp-bpf filter the host generates from the manifest's declared `syscalls`. Linux-only.                                 |
| `landlock` | Adapter runs under Linux LSM Landlock with file system access restricted to the declared `filesystem_access` paths.                             |
| `wasmtime` | Adapter is a WebAssembly component the host runs in an in-process Wasmtime sandbox. Most isolated; requires the adapter to be compiled to WASI. |

The wasmtime mode is the recommended trust posture for _untrusted third-party adapters_ a future ecosystem marketplace would distribute. v1 hosts MUST implement at least `none`; they SHOULD implement `seccomp` or `landlock`; they MAY implement `wasmtime`. A host runs an adapter under `none` only when it is a first-party in-tree adapter, and refuses to start any other adapter whose manifest declares `none`.

### 10.4 Per-tenant isolation

An adapter process holds the plaintext credentials of every install it serves (§10.2), and nothing inside the process keeps one install's memory from another's. A process that is not a first-party in-tree adapter therefore serves the installs of one tenant only: the host never binds installs of two tenants to it, whatever the manifest's `process_lifecycle` or the operator's policy says.

Within one tenant, the host MAY require per-install adapter processes (one OS process per install) to bound the blast radius of a compromised adapter further. The manifest's `per_install_session: true` requests this; operators MAY override.

### 10.5 Replay and idempotency

Adapters SHOULD attach a stable `delivery_id` to every inbound event. The host's `chat_webhook_deliveries` table dedupes. Adapters MAY pre-flight via `idempotency/check_delivery` to avoid invoking the agent twice when the network's at-least-once delivery semantics fire a retry.

For relay-mode payloads (SendGrid, Mailgun, Postmark), the adapter SHOULD verify the relay's signature scheme before delivering `inbound/relay_payload`.

### 10.6 Resource limits

Hosts SHOULD impose:

- Per-adapter CPU + RSS limits (cgroups on Linux).
- Per-adapter open-FD limit (especially relevant for adapters opening many TCP streams: IRC, Matrix).
- Per-adapter outbound network rate limits where the manifest declares the adapter's expected rate.

Limits are operator policy; AMPA does not standardize specific numbers.

### 10.7 Handoff URLs are bearer secrets `[status:proposed]`

**Status: proposed, not approved.** Nothing in this section is implemented. Approval is by the operator; the approver is named here when it is given. Once approved, this section governs every sentence of this spec, of [Notification Routing](Notification-Routing.md), of [UI-Automation Adapter Authoring](UI-Automation-Adapter-Authoring.md) and of [Computer Use](Computer-Use/Computer-Use.md) that hands the `visual_handoff_url` of an `inbound/human_attention` request to a sink or to a person. Until it is implemented, the notification bridge publishes that URL as the adapter sent it: `build_ampa_new_notification` (`ah-notification-routing`) copies it into `payload.extras.visual_handoff_url` of a notification that is not person-answered, so every sink and every read shows it. [The issue record](../issues/2026-12-10-ampa-attention-requests-publish-the-handoff-url-to-every-sink-security.org) tracks that leak; a host that starts handling `inbound/human_attention` before it implements this section ships it.

The `visual_handoff_url` of an `inbound/human_attention` request, of any `kind`, is the adapter's **view URL**: the live view (CDP screencast, RustDesk or VNC) of the browser or desktop session the adapter's primitive drives, signed in as the bot's account. Its **token** is its secret part: the remote view's path token, or a RustDesk or VNC password. Whoever holds the view URL drives the bot's account, so it is a bearer secret: besides the adapter and the primitive that serves the view, only the host ever holds it. The person receives a **handoff link** instead: a random ticket the host mints, which the person's client redeems on the host's own origin, in the body of a `POST`, for one connection to the view through the host's own proxy; no URL carries the ticket. The **person's credential** is the one [Notification Routing § Person-answered notifications](Notification-Routing.md#requesthumanattention-js-api-automation-sources) names: the desktop app's `AhUiToken`, or the WebUI's session cookie on a same-origin request. The **addressed person** is the person it authenticates; the host addresses the request to the `operator` role, as a browser handoff is addressed. A deployment that defines no person credential for handoffs (a multi-tenant one, [Browser-Command § Handing the page to a person](Browser-Automation/Browser-Command.md#handing-the-page-to-a-person)) keeps no view, so its requests carry no handoff. A request is **open** while its notification is `pending`, `routing`, `delivering` or `awaiting_response`, and **ends** when it reaches `completed`, `failed`, `expired` or `retracted`. Notification Routing publishes an `account_flagged` request as `AmpaAccountFlagged`, a kind operators route to escalated sinks (a pager, an SMS), and every other kind as `AmpaAttention`; this section treats the two alike.

- **HS1 — The host keeps the view URL.** The host takes the view URL out of the request before it publishes it: the URL is in no field of the notification. In every string the adapter supplies (`title`, `body`, `response_schema`, `correlation_id`, `extras`), the host replaces the URL and its token, matched after HTML, URL and JSON unescaping, with the placeholder (HS7), and it drops the `extras` keys the host writes itself (`answer_by`, `person_answer`, `visual_handoff_url`). The host keeps a view only for a request with `expect_response = true`, only while the request is open, and only in memory or encrypted at rest as §10.2 keeps install credentials, in a field no read returns. It keeps only a view it can gate: the remote view of the primitive session bound to the install, which that primitive's host registers with the host under an attestation the adapter cannot forge (as `raised_by_host` attests a daemon browser helper's view in [Browser-Command § Handing the page to a person](Browser-Automation/Browser-Command.md#handing-the-page-to-a-person)), and which the host reaches through its own connection to the machine that runs it. It drops any other URL the adapter names, loopback included (one of the host's own ports, a DevTools port, another install's view, a public screencast or a third-party live-view link): the URL is never stored or forwarded, the drop is audited (`ampa_handoff_url_refused`, with the URL's SHA-256 prefix), and the request is published without a handoff. No such attestation exists yet for an AMPA adapter's primitive, so until one does the host keeps no view at all (HS10).
- **HS2 — Person-answered.** A request whose view the host keeps is published person-answered (`payload.extras.answer_by = "person"`): only the addressed person's answer resumes the adapter, and `/respond`, `/acknowledge` and `/reassign` of the request need the person's credential. The person's answer is bound to the host's own copy of the view URL, not to a field of the notification: the host computes the answer proof from that copy and checks it before it answers the adapter. The rules of Notification Routing that give a person-answered notification's URL to the WebUI inbox's delivery or to a read with the person's credential do not apply (HS7). The person answers in the signed-in inbox or in the view; an answer from a sink (a chat reply or an email reply, a 2FA code typed into either included) is refused, as for every person-answered request.
- **HS3 — Delivered only to the addressed person, over an authenticated channel.** A handoff link exists only in the response to the addressed person's own request, `POST /api/v1/notifications/{id}/handoff-links`, which the inbox's take-over action makes with the person's credential, over TLS or on loopback; the host mints over no other channel. The response (`Cache-Control: no-store`) carries the ticket, the redemption route on the origin the call was made to, and the link's expiry. Nothing else ever carries a link: no sink, no read, no stream event, no message to the adapter. The route decides in this order: a call without the person's credential, with an agent's session or SDK token, or over a channel that is neither TLS nor loopback is refused (`403`, audited as `handoff_link_refused`); an unknown notification answers `404`; a request that has ended answers `409`, although HS9 has deleted its view by then; a request whose view the host does not keep answers `404`. Each mint is audited (`handoff_link_minted`, with the ticket's SHA-256 prefix) and revokes the request's earlier link if that link is unused (`handoff_link_revoked`), so a request has at most one live link.
- **HS4 — Single-use, and the only way to the view.** A link's ticket is 256 random bits; the host stores only its SHA-256 and looks a ticket up by that digest. The inbox's take-over action redeems the link at once, with a top-level form submission that opens the view in the person's window: `POST /api/v1/handoff-links/redeem` on the origin that minted it, with the ticket in the request body. No URL ever carries a ticket, so no browser history, prefetch, speculative page load, `Referer` header or access-log line holds one; the route answers every other method with `405` and never reads a ticket from a path or a query string. A redemption is decided in this order. An unknown ticket is `404`. Otherwise the host consumes the ticket atomically, so that every later attempt finds it spent, and then refuses: a ticket already spent or revoked (`410`, audited as `handoff_link_spent`); a ticket past its TTL or whose request has ended (`410`, `handoff_link_expired`, HS5); a redemption over a channel that is neither TLS nor loopback, or with an `Origin` other than the host's (`403`, `handoff_link_refused`); a redemption without the credential the link was minted with (`403`, `handoff_link_identity_refused`, HS6). Otherwise it serves the view (audited as `handoff_link_redeemed`) as the daemon's proxy serves a browser handoff's view: an opaque origin under the daemon's Content-Security-Policy, a one-time socket ticket, and the view's own token never reaching the person's browser, with `Cache-Control: no-store` and `Referrer-Policy: no-referrer`. The served page opens its one socket on the same origin and over the same kind of channel, TLS or loopback, as the redemption. One redemption opens one view connection; a reload, a second tab or a dropped connection needs a new link. No other route reaches a view the host keeps: `GET /api/v1/notifications/{id}/remote-view` and its socket answer `404` for such a request, and an AMPA adapter's primitive session raises no handoff of its own (its scripts' `requestHumanAttention` rejects with `HANDOFF_UNAVAILABLE`), since the adapter raises `inbound/human_attention` instead.
- **HS5 — Short-lived: the TTL is 60 seconds.** A link is refused (`410`, audited as `handoff_link_expired`) once 60 seconds have passed since it was minted, or once its request has ended, whichever comes first. The TTL bounds redemption only: a view connection opened in time lasts until it closes or the request ends.
- **HS6 — Bound to the person's identity, checked at redemption.** A link is bound to the identity it was minted for, as the credential it was minted with proves it: the host records that credential's digest with the ticket, and the redemption must present the same credential. The host compares the two digests in constant time, as `constant_time_eq` in the `person_answer` module of `ah-notification-routing` compares an answer proof. The link therefore opens only for the addressed person, and only in the client that minted it; the desktop app opens a link in its own window, with its own credential. Any other credential (the person's other UI credential included), an agent's session or SDK token, or none is refused (`403`, audited as `handoff_link_identity_refused`). Because the ticket is consumed first, the attempt spends the link: a leaked link is dead, and the person mints another.
- **HS7 — Every sink gets a placeholder.** No sink ever receives the view URL, its token or a link. Every delivery, the WebUI inbox's included, carries the placeholder `<redacted: sign in to the inbox to open the live page>` in the URL's place and, where the sink renders text, a pointer to the signed-in inbox; no sink renders a button or a link to the session. This holds for every sink kind, which is every variant of `SinkKind`: `CommunicationChannel(*)`, `WebUiInbox`, `ChatSession`, `Email`, `AgentSession`, `Webhook`, `Mqtt`, `Push`, `Screen`, `Sms` and `Custom(*)`, whichever of them the `PresenceAware` resolver picks, and any variant added later. It holds for every target that a failover, a route or a reassignment reaches, whatever the routes select, and for an `account_flagged` request that its routes escalate to a pager or an SMS as for any other. No notification read (`GET /api/v1/notifications[/{id}]`, the notification stream, `ah inbox`, `ah notify`) returns the view URL, its token or a link, to any caller, the addressed person included. The response the host sends the adapter (§5.2) carries the person's answer, never the view URL or a link.
- **HS8 — Logs never contain it.** No log line, trace event, span attribute, metric label, audit record, error or panic message carries the view URL, its token or a link, at any level, `trace` included. This covers the host, the notification router, every sink, the adapter SDK, and the primitive that serves the view (`ah browser`, `ah desktop` and their hosts, a RustDesk or VNC server). A line that must name one carries the placeholder or the first 12 hex digits of its SHA-256. A ticket never appears in a URL (HS4), so the host's HTTP access log, like a reverse proxy's, records a redemption as `POST /api/v1/handoff-links/redeem`; the host never logs the bodies of the mint and redemption routes, and a reverse proxy that a deployment puts in front of the host must not log them either. The host redacts the view's token from any adapter or primitive output it captures, and a binding's wire trace replaces `visual_handoff_url` with the placeholder. An adapter MUST NOT log or persist the view URL, or send it anywhere but in `visual_handoff_url`.
- **HS9 — The request's end.** The host retracts an open request when the adapter's session ends (§4.4, §4.5) or when the install is disabled or removed. When a request ends, the host deletes its view URL, revokes its unused link (`handoff_link_revoked`) and closes its open view connections.
- **HS10 — Until a view can be attested, the host keeps none.** HS1 keeps only a view whose primitive registers it under an attestation the adapter cannot forge, and no such mechanism exists yet for an AMPA adapter: the adapter launches its own primitive ([UI-Automation Adapter Authoring § Process model](UI-Automation-Adapter-Authoring.md#process-model)), while `raised_by_host` attests only a browser helper that the daemon starts and a person's own sign-in at a terminal. Until a mechanism is specified and approved, the host keeps no AMPA view. It drops every `visual_handoff_url` as HS1 drops an unattested one (never stored or forwarded, audited as `ampa_handoff_url_refused` with the reason `unattested`) and publishes the request without a handoff, so no link is ever minted and the mint route answers `404`. Such a request has no view, so it is not person-answered (HS2). The drop is never silent: every delivery and every read of such a request carries the **unavailable notice** `<take-over unavailable: the host cannot yet verify this adapter's live view>` where HS7 puts the placeholder, and `ah adapter list` and `ah adapter inspect` (§13.3) show the install's take-over as unavailable, with that reason. No setting publishes the view URL instead. The human bootstrap of a UI-automation install therefore cannot hand the view to the operator ([UI-Automation Adapter Authoring § 2](UI-Automation-Adapter-Authoring.md#2-first-time-login-human-bootstrap), steps 3 and 4). Before the bootstrap, the operator signs the install's browser profile in at the host's own desktop, in a `--headed` instance of that profile ([Browser-Command § The durable host and its page](Browser-Automation/Browser-Command.md#the-durable-host-and-its-page)), and closes the instance; the adapter checks step 5's "logged in" indicators before step 3, finds them, and skips steps 3 and 4. A desktop install's app is signed in at its desktop session's own screen. For a login-expired request, the operator disables the install, signs in the same way and enables the install again. A request that needs the view for anything else, a CAPTCHA for one, expires unless someone resolves it at the session's own screen. The mechanism, and how the host would reach a view that runs on another executor or in a VM, is an open decision that the issue record above lists.

**Threat model.** The threat is anyone other than the addressed person who comes to hold the handoff, and through it drives the bot's signed-in account.

| Threat                                                                                                                                                                                                                                                                                                                        | Defense                                                                                                                                                                                 |
| ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| A reader of any notification sink takes over the bot's signed-in session with the handoff URL: a chat channel or room the request reaches, an agent's chat session, an email inbox, a webhook receiver or its logs, an MQTT topic, a push, paging or SMS provider an `account_flagged` request is escalated to, a custom sink | The delivery carries the placeholder and a pointer to the signed-in inbox, never the view URL, its token or a link (HS7)                                                                |
| A reader of a log: the host's, the router's, a sink's, the adapter SDK's, the primitive's, the HTTP access log or a reverse proxy's, an exported trace, the audit log                                                                                                                                                         | No line carries the view URL, its token or a link, at any level; a SHA-256 prefix where one must be named (HS8)                                                                         |
| A caller of the notification reads or stream, an agent's session or SDK token included                                                                                                                                                                                                                                        | No read returns the view URL, its token or a link, to any caller (HS7)                                                                                                                  |
| A holder of a used or revoked link: a copied or forwarded ticket, a logged mint response                                                                                                                                                                                                                                      | Refused (`410`) and audited; nothing is served (HS4)                                                                                                                                    |
| A holder of an unused link without the credential it was minted with: no credential, an agent's token, another client of the person                                                                                                                                                                                           | Refused (`403`) and audited; the attempt spends the link (HS6)                                                                                                                          |
| A network observer between the person's client and the host; a browser history entry, a prefetch, a speculative page load or a `Referer` header                                                                                                                                                                               | The mint, the redemption, the served page and its socket go over TLS or loopback, on one origin; a ticket travels only in a `POST` body or the mint response, never in a URL (HS3, HS4) |
| A timing probe of the redemption's credential check                                                                                                                                                                                                                                                                           | The credential digests are compared in constant time, and a ticket is looked up by its SHA-256 (HS4, HS6)                                                                               |
| A holder of a link past its TTL, or after its request ended                                                                                                                                                                                                                                                                   | Refused (`410`) 60 seconds after minting, or at the request's end (HS5, HS9)                                                                                                            |
| A way to the view other than a link: the daemon's view proxy, a handoff the primitive raises itself                                                                                                                                                                                                                           | `/remote-view` answers `404` for a kept view; the primitive's own `requestHumanAttention` rejects with `HANDOFF_UNAVAILABLE` (HS4)                                                      |
| An answer from a sink: a chat reply, an email reply, an inline button                                                                                                                                                                                                                                                         | Refused: the request is person-answered, answered only in the signed-in inbox or the view (HS2)                                                                                         |
| The adapter puts the view URL or its token into `title`, `body`, `response_schema`, `correlation_id` or `extras`, escaped or not                                                                                                                                                                                              | Replaced with the placeholder before the request is published (HS1)                                                                                                                     |
| The adapter names a URL that is not its install's view: one of the host's own ports, a DevTools port, another install's view, a public screencast link                                                                                                                                                                        | Dropped, never stored or forwarded, and audited; the host forwards only to the view its install's primitive attested (HS1)                                                              |
| A reader of the store: a database dump or a backup                                                                                                                                                                                                                                                                            | The view URL is in no notification field, is encrypted at rest while the request is open and is deleted at its end; tickets are stored as SHA-256 only (HS1, HS4, HS9)                  |
| A view URL the host cannot attest, while no attestation mechanism exists                                                                                                                                                                                                                                                      | Dropped and audited; every delivery and read carries the unavailable notice, and the install's status says why (HS10)                                                                   |

Not defended: the adapter process and its primitive, which hold the view (the adapter is trusted by configuration, §10.1); a process that can read the host's memory while the request is open; a process of the same OS user outside a sandbox, which can read whatever the user can, a UI credential included, and so mint links as the person, as [Browser-Command § Handing the page to a person](Browser-Automation/Browser-Command.md#handing-the-page-to-a-person) states for browser handoffs; a reverse proxy that a deployment configures, against HS8, to log the mint route's response bodies, whose reader can spend a logged ticket but cannot open the view without the person's credential; and the person's own device or signed-in session when it is compromised. The served view page carries a one-time socket ticket (one socket, 60 seconds), so the credential is checked when the redemption is made, not again when the page's socket opens. Every mint, redemption and refusal is audited.

**Acceptance criteria.** The conformance suite (§15) and the host's integration tests prove each:

1. **HS-AC1 — A sink message holds no usable URL.** An `inbound/human_attention` with a view URL, once with `kind = account_flagged` (`AmpaAccountFlagged`) and once with another kind (`AmpaAttention`), is routed to every `SinkKind`, `ChatSession` and `Email` included, and to the targets that a `PresenceAware` walk, a failover and a route reach. Each delivery's rendered message (the chat channel's text, the chat-session message, the email, the webhook and MQTT bodies, the push payload, the SMS, the agent-session and screen events, the inbox row) contains neither the view URL, nor its token, nor a link, and contains the placeholder, or the unavailable notice while HS10 holds.
2. **HS-AC2 — A log line holds no usable URL.** The same request goes through its whole life (raised, delivered, link minted, redeemed, answered, ended) with every logger at `trace`. No line of the host, the router, the sinks, the adapter SDK, the primitive or the HTTP access log, no audit record, exported span or metric label, no line of the wire trace and none of the captured adapter output contains the view URL, its token or a ticket.
3. **HS-AC3 — A second use is refused.** The addressed person redeems a link (a `POST` of its ticket) within 60 seconds and is served the view. A second redemption of the same link is refused (`410`) and audited, and serves nothing.
4. **HS-AC4 — Another identity is refused.** A fresh link redeemed without the credential it was minted with (with the person's other UI credential, with an agent's session or SDK token, or with no credential) is refused (`403`) and audited, and the addressed person's later redemption of the same link is refused (`410`).
5. **HS-AC5 — The TTL holds.** A link redeemed 60 seconds or more after minting, or after its request ended, is refused (`410`) and audited.
6. **HS-AC6 — No read returns it.** No notification read or stream event, for any caller, carries the view URL, its token or a link; only the mint route's response carries a link.
7. **HS-AC7 — Only an attested view is kept.** A request whose view URL is not its install's attested view (a loopback port of the host's, a public screencast link) is published without a handoff, and the drop is audited with the URL's SHA-256 prefix, never the URL.
8. **HS-AC8 — The store holds no usable URL.** A dump of the store taken while the request is open, and again after it ends, holds neither the view URL in plaintext, nor its token, nor a ticket.
9. **HS-AC9 — Only the addressed person mints, and a link is the only way in.** The mint route refuses (`403`) a call without the person's credential or with an agent's token, answers `409` after the request ended, before it looks for the view, and `404` for a notification without a kept view; `/remote-view` answers `404` for a request whose view the host keeps; the redemption route answers `405` to a `GET`; an answer from a sink is refused.
10. **HS-AC10 — Every step is on an authenticated channel.** A mint or a redemption made over plain HTTP from an address that is not loopback, and a redemption with another `Origin`, is refused (`403`) and audited, and the refused redemption spends its ticket. No URL that the host serves, returns, redirects to or logs contains a ticket. The redemption compares the credential digests with a constant-time comparison.
11. **HS-AC11 — Until a view can be attested, none is kept.** With no attestation mechanism, a request with a view URL is published without a handoff: every delivery and read carries the unavailable notice, the drop is audited (`ampa_handoff_url_refused`, reason `unattested`, the URL's SHA-256 prefix, never the URL), `ah adapter inspect` shows the install's take-over as unavailable with that reason, and the mint route answers `404`.

While HS10 holds, the host keeps no view and mints no link, so what needs one waits for an approved attestation mechanism: HS-AC3, HS-AC4 and HS-AC5, the minting and redemption in HS-AC2, the clauses of HS-AC9 on `/remote-view` and on an answer from a sink, and the redemption half of HS-AC10. Every other criterion applies from the start.

---

## 11. Schema

This section enumerates the v1 message-payload schemas in a transport-neutral type system. The reference encoding is JSON Schema; SSZ schemas are derived mechanically from the JSON Schema by the SSZ binding's code generator.

> _In the interest of length, this section sketches the structures; the full machine-readable schemas live alongside the spec at `specs/Agent-Messaging-and-Presence-Adapters/schema/v1/`. Sections below describe the core types._

### 11.1 Common types

```
InstallId        = string                // host-issued opaque
PlatformUserId   = string                // platform's user id (chat_user_bindings.platform_user_id)
PlatformChatId   = string                // platform's room/channel id
PlatformProjectId= string                // for project-binding adapters (GitHub repos, etc.)
ThreadRef        = { kind, id, parent?: ThreadRef }
DeliveryId       = string                // stable per-message idempotency key
UnixSecs         = i64
UnixMillis       = i64
JsonValue        = arbitrary             // JSON-encoded value, schema declared per use
```

### 11.2 Capabilities

The capability descriptors of §7 are encoded as discriminated unions:

```
Capability = oneof:
  conversation_unit:        SlidingWindow | BoundedThread | Hybrid
  body_format:              PlainText | Markdown | GfmMarkdown | SlackMrkdwn | SlackBlockKit | MatrixMessage | AdaptiveCard | EmailMultipart | WhatsAppTemplate | …
  mention_resolution:       Addressed | EventDriven | StringMatch{bot_handle} | StructuredField{field_path}
  auth_model:               BotToken | OAuthWithRefresh{scopes} | GitHubAppLike{app_pem_path, installation_id_field} | EmailMailbox | Credentials | ApiKey | AccessToken
  webhook_signature_scheme: None | HmacSha256{header,secret_source} | Ed25519{header} | SharedSecret{header}
  recommended_inbound_transport: Webhook | LongPoll | GatewayWs | MailboxPoll | IrcGateway
  attention_capability:     FullReadActOnMention | MentionOnlyBackfillOnInvoke | PerRoom{lookup}
  supports_threading:       None | FlatReplies | BoundedThreads | TopicScoped
```

Adapters may declare additional capability values (forward compat: hosts that don't recognize a value treat it as the namespace's default).

### 11.3 `InboundMessage`

```
InboundMessage:
  install_id:        InstallId
  delivery_id:       DeliveryId?         // optional but recommended
  platform_user_id:  PlatformUserId
  platform_chat_id:  PlatformChatId
  thread_ref:        ThreadRef?           // BoundedThread adapters set this
  timestamp:         UnixMillis
  body:              BodyContent          // see below
  sender_display:    string?              // free-form display name
  mentions:          [PlatformUserId]
  reply_to:          MessageReplyContext?
  raw_envelope:      JsonValue?           // the network's original payload, for adapter debug + audit
```

```
BodyContent:
  text:     string?            // canonical plain text
  rich:     RichContent?        // adapter-specific rich representation
  attachments: [Attachment]
```

```
RichContent (one of, depending on body_format):
  markdown_source: string
  blocks:          JsonValue         // Slack Block Kit
  adaptive_card:   JsonValue         // Teams
  matrix_event:    JsonValue         // raw Matrix event
  email_multipart: { html?, text?, headers: map<string,string> }
  …
```

```
Attachment:
  kind:        "image" | "file" | "audio" | "video" | "location" | "card" | "other"
  mime:        string?
  url:         string?            // platform-served URL
  bytes:       bytes?              // small inline (manifest declares size cap)
  metadata:    JsonValue?
```

### 11.4 `OutboundMessage`

```
OutboundMessage:
  install_id:        InstallId
  target:            OutboundTarget
  body:              BodyContent
  thread_ref:        ThreadRef?
  reply_to:          MessageReplyContext?
  rendering_hints:   RenderingHints?
  agent_session_id:  string?         // for AgentSessionLifecycle adapters (Linear)
```

```
OutboundTarget = oneof:
  room    { platform_chat_id }
  user    { platform_user_id }
  thread  { ThreadRef }
  topic   { stream_id, topic } // Zulip
  email   { recipients: [Email] }
  custom  { channel_type, params: JsonValue } // for adapter-specific addressing
```

```
RenderingHints:
  fallback_text:   string?
  importance:      "low" | "normal" | "high"
  silent:          bool
  expects_reply:   bool
```

### 11.5 `BoundedThread` (for `fetch/thread` result)

```
BoundedThread:
  thread_ref:     ThreadRef
  body:           BodyContent
  comments:       [InboundMessage]
  participants:   [PlatformUserId]
  metadata:       JsonValue?       // adapter-specific (Linear cycle info, Github labels, etc.)
  latest_message_id: string?
```

### 11.6 Errors

```
Error:
  code:    integer            // see §14
  message: string
  data:    JsonValue?
  retryable: bool             // hint: the request can be retried later
```

### 11.7 Per-method payloads

Each method's request/response/notification payload is a typed struct. The full set is sketched here; full schemas live in the `schema/v1/` directory:

- `init/initialize` → §4.1.
- `inbound/message` → `{ message: InboundMessage }`.
- `inbound/thread_event` → `{ event_kind: string, thread_ref: ThreadRef, payload: JsonValue }`.
- `outbound/send` request → `OutboundMessage`; response → `{ platform_message_id: string, sent_at: UnixMillis, … }`.
- `fetch/thread` request → `{ install_id, thread_ref, budget?: { max_comments } }`; response → `BoundedThread`.
- `fetch/recent_history` request → `{ install_id, platform_chat_id, n: u32, before?: timestamp }`; response → `{ messages: [InboundMessage], has_more: bool, cursor?: string }`.
- `binding/lookup_user` request → `{ install_id, platform_user_id }`; response → `{ status: "bound"|"unbound"|"revoked", ah_user_id?, workspaces?: [WorkspaceId] }`.
- `credential/fetch_install` request → `{ install_id, requested_fields?: [string] }`; response → `{ fields: map<string, secret_string> }`.
- `tool/invoke` request → `{ tool_name, args: JsonValue, correlation_id?, budget?: { deadline_ms } }`; response → `{ result: JsonValue }`.
- `tool/event` notification → `{ correlation_id, event: JsonValue }`.
- `state/save` request → `{ install_id, state: bytes, epoch: u64 }`; response → `{ saved_at: UnixMillis }`.
- `state/load` request → `{ install_id }`; response → `{ state: bytes?, epoch: u64?, saved_at: UnixMillis? }`.

A complete machine-readable schema document (JSON Schema + a derived SSZ schema) accompanies this spec.

---

## 12. Versioning

### 12.1 Protocol version

`init/initialize` carries `protocol_versions: [u32]` (host) and `protocol_version: u32` (adapter chooses one). Major version bump (v2) is a breaking-change boundary; minor revisions of v1 add methods/capabilities/fields backward-compatibly.

Adapters and hosts MUST:

- Treat unknown methods as errors (Error code `-32601 method_not_found`, §14) — the requesting peer SHOULD NOT have called it.
- Treat unknown notification methods as no-ops (the receiving peer logs and drops).
- Treat unknown enum variants as namespace defaults.
- Treat unknown fields in payload objects as ignored (forward compat).

### 12.2 Schema evolution rules

Within v1.x:

- New methods are additive.
- New optional fields are additive.
- New capability variants are additive (consumers that don't recognize them apply defaults).
- Renames, removals, or type changes are v2-only.

### 12.3 Manifest version

The manifest's `schema_version` field versions the manifest format itself. v1 manifests are `ampa-manifest/v1`. v2 manifests would carry `ampa-manifest/v2` and the host's discovery code handles both.

---

## 13. Discovery and Operations

### 13.1 Adapter discovery

See §8.2.

### 13.2 Installation workflow (operator perspective)

1. Operator downloads adapter binary + manifest from the adapter author's distribution.
2. Operator places the binary at the manifest's declared path (or wherever; the manifest can use environment variables).
3. Operator places the manifest at `/etc/ah/adapters/<name>.json`.
4. Operator runs `ah adapter validate <name>` to lint manifest + dry-run handshake.
5. Operator runs `ah adapter test-install <name> --tenant=<id>` to walk through the install form against a test tenant.
6. After acceptance: the manifest is live; tenant admins can install via the WebUI.

### 13.3 Operator-facing CLI

The host provides:

- `ah adapter list` — list discovered adapters and per-install session status.
- `ah adapter logs <channel_type> <install_id>` — tail the adapter's stderr.
- `ah adapter restart <channel_type> <install_id>` — kill + respawn the session.
- `ah adapter inspect <channel_type>` — show manifest + capabilities + recent session health.
- `ah adapter scaffold --channel-type <name>` — generate a starter adapter package (Rust by default; `--lang python|typescript` for the other SDKs).

### 13.4 Health and observability

- Adapter `health/heartbeat` notifications populate per-install gauges.
- Adapter `health/alert` notifications set `chat_org_installs.last_error`.
- Host's `health/budget_update` lets adapters self-regulate.
- Per-session protocol-level metrics (messages-in, messages-out, p99 RTT) are exposed via the host's existing Prometheus surface.

---

## 14. Error Model

AMPA reuses JSON-RPC 2.0 error codes for bindings that derive from JSON-RPC, plus a registered range `-32000..=-32099` for AMPA-specific errors. SSZ and other bindings carry the integer code in their typed `Error` struct.

### 14.1 Standard codes (JSON-RPC inherited)

| Code     | Name               | Meaning                                    |
| -------- | ------------------ | ------------------------------------------ |
| `-32700` | `parse_error`      | Bad framing or syntax.                     |
| `-32600` | `invalid_request`  | Schema-invalid envelope.                   |
| `-32601` | `method_not_found` | Method not implemented by the recipient.   |
| `-32602` | `invalid_params`   | Schema-invalid params.                     |
| `-32603` | `internal_error`   | Receiver encountered an unspecified error. |

### 14.2 AMPA-specific codes

| Code     | Name                     | Meaning                                                                                      |
| -------- | ------------------------ | -------------------------------------------------------------------------------------------- |
| `-32000` | `unsupported_capability` | A method requires a capability the adapter did not declare.                                  |
| `-32001` | `auth_required`          | The adapter's credentials are missing or rejected. Host should refresh.                      |
| `-32002` | `rate_limited`           | The adapter (or its target network) is rate-limited; retry-after in `data.retry_after_secs`. |
| `-32003` | `idempotency_conflict`   | `delivery_id` already processed.                                                             |
| `-32004` | `not_in_session`         | The referenced install is not associated with this session.                                  |
| `-32005` | `tool_validation_failed` | Tool args/output didn't match declared schema.                                               |
| `-32006` | `cancelled`              | The Request was cancelled (`tool/cancel` or `lifecycle/shutdown_intent`).                    |
| `-32007` | `state_epoch_conflict`   | `state/save` arrived with a stale epoch; resaving is required.                               |
| `-32008` | `binding_revoked`        | A binding the call referenced has been revoked.                                              |
| `-32009` | `degraded`               | Adapter is functional but degraded (e.g., webhook auto-disable warning).                     |

`retryable: bool` on Errors tells the caller whether to retry; default false. Hosts and adapters SHOULD use `retryable` to drive their automatic retry policies.

---

## 15. Conformance

A conformant AMPA v1 implementation:

1. Implements at least the JSON-RPC over stdio binding (§9.1).
2. Implements the handshake (§4.1) with `protocol_versions = [1]`.
3. For an adapter: declares every capability of §7; implements all methods whose semantics match its declared capabilities.
4. For a host: routes all methods of §5; persists state; gates credentials; runs the discovery loop.
5. Passes the AMPA Conformance Test Suite published alongside this spec at `specs/Agent-Messaging-and-Presence-Adapters/conformance/v1/`.
6. _Proposed (§10.7):_ for a host that accepts `inbound/human_attention`, meets acceptance criteria HS-AC1 to HS-AC11 of §10.7; for an adapter, never logs or persists its view URL, and sends it nowhere but in `visual_handoff_url`.

The conformance suite ships as a host-side test harness (`ah adapter conformance <channel_type>`) that exercises every method's happy path, error paths, ordering invariants (S2, O1-O6), and shutdown behavior. Adapter authors run it during development; ecosystem registries SHOULD require it for listings.

---

## 16. Reference SDKs

Three SDKs ship alongside the v1 spec:

- **`ah-adapter-sdk` (Rust)** — async trait the adapter author implements; the SDK provides the stdio JSON-RPC loop, the message envelope, credential caching, and the conformance harness. Recommended for performance-sensitive adapters.
- **`ah_adapter_sdk` (Python)** — `asyncio`-based; same shape. Recommended for adapters that wrap Python-rich SDKs (e.g., a YouTube live-chat adapter that uses `google-api-python-client`).
- **`@ah/adapter-sdk` (TypeScript)** — `Node.js`-based; same shape. Recommended for adapters wrapping JavaScript ecosystems (Discord.js, Twilio Node SDK, etc.).

Each SDK exposes the same conceptual API:

```
class Adapter:
  manifest:    Manifest        // static; declares capabilities + tools
  on_outbound_send(msg) → result
  on_fetch_thread(thread_ref) → BoundedThread
  on_tool_invoke(name, args) → result
  on_lifecycle_shutdown(reason)
  push_inbound(message)        // adapter calls into the SDK to emit a notification

class SdkRuntime:
  serve_stdio()       // entry point
```

The SDK takes care of:

- Stream framing.
- Request/response correlation.
- Credential request caching.
- Heartbeat cadence.
- Conformance harness integration.
- The state checkpoint/load round-trip.

Adapter authors write the on-method handlers and the network glue.

---

## 17. Worked Example: Sketch of a Discord Adapter Session

This non-normative section illustrates a typical session flow.

```
1. Operator drops manifest /etc/ah/adapters/discord.json.
2. Tenant admin installs via WebUI; provides bot token.
3. Host inserts chat_org_installs row (channel_type=discord).
4. Host spawns ah-adapter-discord with stdio.
5. Host → Adapter:
   Request init/initialize {
     protocol_versions: [1],
     install_descriptor: { install_id: "i-123" },
     host_info: { name: "agent-harbor", version: "..." }
   }
6. Adapter → Host:
   Response init/initialize {
     protocol_version: 1,
     adapter_info: { name: "ah-adapter-discord", version: "1.0.0" },
     capabilities: { conversation_unit: "sliding_window", body_format: "markdown",
                     mention_resolution: { kind: "structured_field", field_path: "..." },
                     auth_model: { kind: "oauth_with_refresh", scopes: [...] },
                     recommended_inbound_transport: "gateway_ws",
                     attention_capability: "full_read_act_on_mention", ... },
     custom_tools: [{ name: "discord_post_dropdown", ... }]
   }
7. Adapter → Host:
   Request credential/fetch_install { install_id: "i-123" }
8. Host → Adapter:
   Response { fields: { bot_token: "secret-..." } }
9. Adapter connects to Discord Gateway over WebSocket.
10. User sends "@bot help" in a Discord channel.
11. Adapter parses event, mentions detection fires.
12. Adapter → Host:
    Request idempotency/check_delivery { install_id, delivery_id: "msg-abc" }
13. Host → Adapter: Response { status: "unseen" }
14. Adapter → Host:
    Notification inbound/message { message: { ..., body: { text: "@bot help" }, ... } }
15. Host's dispatcher binds, classifies as Invoke, fires the agent.
16. LLM emits a response message.
17. Host → Adapter:
    Request outbound/send { install_id, target: { room: {...} },
                            body: { text: "Here's how I can help…" } }
18. Adapter posts to Discord, gets message id, responds.
19. Adapter → Host: Response { platform_message_id: "..." }
20. ... session continues until shutdown.
```

---

## 18. Future Work and Open Questions

- **Voice + presence semantics.** The protocol leaves voice presence as a forward-looking capability (`supports_voice`); a v1.x extension may define the methods.
- **End-to-end encryption pass-through.** Matrix E2EE adapters need to handle ciphertext-side messages; AMPA would need to formalize how an adapter exposes ciphertext blobs the host knows it cannot inspect.
- **Cross-adapter coordination.** Some workflows want one adapter's tool to fire another (e.g., agent posts a GitHub comment THEN notifies via Slack). The host's dispatch logic handles this today; AMPA may grow a multi-adapter saga primitive.
- **Adapter marketplace.** Once `wasmtime` sandboxing matures, an ecosystem registry of third-party adapters becomes possible. Distribution, signing, capability auditing, and dispute resolution are out of scope here but become real concerns.
- **Standardized observability schemas.** `health/heartbeat` and `health/alert` payloads are open-shaped today; a v1.x revision may converge them on OpenTelemetry semantic conventions.

---

## 19. Acknowledgments

The protocol draws on the conceptual shapes of:

- **MCP** (Model Context Protocol) — host/adapter handshake, capability negotiation, stdio JSON-RPC binding.
- **LSP** (Language Server Protocol) — manifest-driven discovery, language-agnostic SDK strategy.
- **ACP** (Agent Client Protocol) — already in use within Agent Harbor for agent integrations; AMPA reuses ACP's stdio JSON-RPC scaffolding to keep one transport library in the codebase.
- **gRPC** — the trade-off framing for typed-binary alternatives.
- **SSZ** — the typed-binary serialization for the high-throughput binding.

It is informed by the operational experience of building the ten reference adapters (Telegram, Slack, GitHub, GitLab, Linear, Email, WhatsApp, IRC, Zulip, Matrix) under the in-process `ConversationalChannel` trait. Each of those becomes an exemplar of the protocol's expressive scope, and each will be reframed as an AMPA-conformant binary during the rollout.
