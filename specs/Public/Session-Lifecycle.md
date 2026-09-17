---
title: Session Lifecycle and the Session Abstraction
status: Draft
last_updated: 2026-09-11
---

# Session Lifecycle and the Session Abstraction

## Summary

Agent Harbor's core promise is that **a session keeps making progress** — the user starts a
task once and the system continues it across as many agent processes, restarts, and even
machines as needed. Today the codebase has no abstraction that expresses this directly:
[`RunningAgent`](RunningAgent.md) is purely a handle to a _live agent process_, and a session's
_persisted_ state (the AHR recording and the agent's native session file) is handled by a
separate set of types (`AgentExecutor`, `AgentSessionWriter`, `SessionForker`). Message
delivery is split across two unmerged paths (push to a live recorder vs. an append-only
instructions inbox read on the next iteration), and there is no state that says "this session
has no live process; deliver by resuming it."

This spec introduces the **`Session`** abstraction: the durable identity of a unit of agent
work that is _aware of whether a live agent process currently backs it_, and that exposes a
single way to deliver a message and continue — whether by pushing to the live process or by
restoring the session and resuming. It is the foundation for two capabilities specified
elsewhere: the Manager Agent replying to an agent's question
([`Manager-Agent.md`](Manager-Agent.md) §Manager Decision-Making and Autonomy) and migrating a
session's leadership to another executor
([`Session-Leadership-Migration.md`](Session-Leadership-Migration.md)).

## Goals

- Define a `Session` abstraction layered above `RunningAgent` that owns the session's durable
  identity and history and knows whether a live agent backs it (`Live` / `Dormant` /
  `Resuming`).
- Define a single `deliver(message)` entry point that routes to the live process when one
  exists and otherwise restores the session and resumes it — unifying the two delivery paths
  that exist today.
- Define the canonical **session lifecycle transition events** (started, awaiting-input /
  became-dormant, resumed, ended) that other subsystems (analytics, the Manager, the UI)
  consume.
- Make "continue a session" a first-class operation that does not depend on the original
  agent process still being alive.

## Non-Goals

- The live-process handle itself — see [`RunningAgent.md`](RunningAgent.md).
- The per-agent resume mechanics (native session-file regeneration, `--resume`/`--session`
  flags) — those exist in `SessionForker` and the `AgentSessionWriter` impls and are reused,
  not redefined, here.
- Cross-executor migration — see [`Session-Leadership-Migration.md`](Session-Leadership-Migration.md).
- Analytics interpretation of the lifecycle events (idle/non-idle/turn) — see
  [`Session-Analytics.md`](Session-Analytics.md).

## Current Architecture (what exists today)

| Layer           | Type                                                          | What it abstracts                                                                                                   |
| --------------- | ------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------- |
| Live process    | `RunningAgent` (`crates/ah-running-agent/src/lib.rs`)         | A running agent process (ACP / PTY / Remote). `is_running()` is a probe, not a state.                               |
| Launch/state    | `AgentExecutor` (`crates/ah-agents/src/traits.rs`)            | Spawning a binary; `export_session` / `import_session`.                                                             |
| Dormant history | `AgentSessionWriter` (`crates/ah-core/src/session_writer.rs`) | The agent's persisted conversation file; `inject_message` appends a user message for continuation.                  |
| Resume recipe   | `SessionForker` (`crates/ah-core/src/session_forker.rs`)      | Restores FS snapshot, regenerates the session file, injects a message, emits per-agent `--resume`/`--session` args. |

**Two unmerged delivery paths exist:**

- **Live push** — `POST /api/v1/sessions/{id}/prompt` → `TaskController::inject_message` →
  recorder socket (`InjectInput`). Best-effort: silently dropped if no live recorder is
  attached.
- **Dormant queue** — the `.ah/instructions.md` inbox written via the Context Files API and
  read by the dispatcher at the _start of the next iteration_.

Before the Session abstraction, the unified `POST /api/v1/sessions/{id}/input` route was a
stub that only logged, and `respond_to_feedback` only wrote the DB row for later polling. No
session-state type distinguished "live process exists" from "must be resumed." The contract
below closes that gap and is implemented by the current delivery boundary.

## The `Session` Abstraction

A `Session` wraps:

1. **Durable identity & history** — the session id plus its persisted state: the AHR recording
   and the agent's native session file (via `AgentSessionWriter`). This survives process death.
2. **An optional live handle** — `Option<RunningAgent>`. Present iff an agent process is
   currently backing the session.
3. **A liveness/restore state** (below).
4. **A resume recipe** — how to materialize a live handle from durable state, reusing
   `SessionForker` / `AgentExecutor::import_session` and the per-agent resume flags.
5. **A unified `deliver(message)`** — the single entry point that routes push-vs-resume.

### Session State

```
                 deliver() / start
   Dormant ───────────────────────────▶ Resuming ───────────▶ Live
      ▲                                                          │
      │  agent exits / process lost / explicit park              │
      └──────────────────────────────────────────────────────────┘
                          (history is always durable)
```

| State      | Meaning                                                                                                                                                                                                   |
| ---------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `Live`     | An agent process currently backs the session (`RunningAgent` present and running).                                                                                                                        |
| `Dormant`  | No live process. The session's history is persisted and complete; it can be resumed at any time. A session is `Dormant` after the agent exits, after it parks awaiting input, or after a controlled stop. |
| `Resuming` | A live process is being materialized from durable state (snapshot restore + session-file regeneration + agent launch). Transient.                                                                         |

`Live` vs `Dormant` is **authoritative state**, not a probe: the daemon records it, the REST
surface exposes it, and `deliver()` branches on it. (This replaces today's behavior where
`prompt_session` simply errors on a `Paused` session.)

### Unified Delivery

`Session::deliver(message)` is the single way any producer (a human via the WebUI/TUI, the
Manager Agent, a channel adapter) sends a message into a session:

- **If `Live`** -- append the message to the durable inbox before pushing it through a
  registered structured-prompt consumer. The committed input therefore survives server or
  launcher process death before consumption. Canonical delivered history is projected only
  after the consumer acknowledges the structured turn.
- **If `Dormant`** -- append the message to the durable inbox and atomically transition to
  `Resuming`: restore the session (snapshot + session file), launch the agent with its resume
  flag, and have the resumed process consume the queued messages in order.
- **If `Resuming`** -- append durably to that same ordered inbox; the already-running
  projection worker consumes it. `Provisioning` uses the same durable queue and its registered
  structured consumer drains it when the launcher becomes ready.

Failed or unavailable transport attempts are not durable user-history events. A recorder or
raw terminal connection is not a structured-prompt consumer; live capability exists only while
an explicitly registered consumer can acknowledge a complete structured frame.

This makes delivery **liveness-agnostic to the caller**. The caller does not need to know
whether an agent process is alive; the `Session` decides whether to push or resume.

Delivery is also **participant-aware**: `deliver` carries the sender as a
`Participant`, and the injection step renders the message to the agent with an
attribution header (or an untrusted-input envelope) rather than as an anonymous user
message. The `SessionResumed` deliverer field below is the coarse `kind` projection of
that participant. See [Multi-Participant Sessions](Multi-Participant-Sessions.md).

### Resume / Continuation

Resuming a dormant session reuses existing machinery: `SessionForker` restores the filesystem
snapshot, regenerates the agent's native session file from the canonical AHR history, injects
any queued inbox messages, and produces the per-agent launch (`claude --resume`,
`codex --session`, …). The resumed process is a new `RunningAgent` adopted by the same
`Session` (same session id, continuous history). Whether a turn is served by the original
process or a freshly resumed one is invisible above the `Session` boundary.

## Session Lifecycle Events

The `Session` emits canonical, timestamped transition events into the recorded session stream
(extending the `SessionEvent` model, which today has no such variants). These are the source
of truth other subsystems consume:

| Event                  | Emitted when                                                                                                                                             |
| ---------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `SessionStarted`       | The session's first live process starts.                                                                                                                 |
| `SessionAwaitingInput` | The session requests input and parks (goes `Dormant` waiting on a human/Manager reply). Carries the request that opened it (e.g. a feedback-request id). |
| `SessionResumed`       | A queued/delivered message causes the session to leave `Dormant` (carries the deliverer: human, Manager, or system).                                     |
| `SessionEnded`         | The session terminates (completed / failed / cancelled).                                                                                                 |

These events let the UI show live-vs-dormant accurately, let the analytics
[Session Activity Model](Session-Analytics.md#session-activity-model-idle-non-idle-turn)
reconstruct idle/non-idle/turn intervals precisely (rather than inferring them only from the
feedback table), and let the Manager know when a session is parked and resumable. The
`SessionResumed` deliverer field is what lets analytics distinguish a human-resolved wait from
a Manager-resolved one.

## Relationship to Other Specs

- [`RunningAgent.md`](RunningAgent.md) — the live handle a `Session` optionally holds.
- [`Manager-Agent.md`](Manager-Agent.md) §Manager Decision-Making and Autonomy — the Manager
  delivers a reply through `Session::deliver`, resuming the session if dormant; this is the
  `manager_reply` prevented-halting in [`Prevented-Halts-Metric.md`](Prevented-Halts-Metric.md).
- [`Session-Leadership-Migration.md`](Session-Leadership-Migration.md) — `switch-os` relies on
  the `Session` surviving a change of backing executor.
- [`Session-Analytics.md`](Session-Analytics.md) — consumes the lifecycle events for the
  activity model.
- [`Long-Horizon-Task-Execution.md`](Long-Horizon-Task-Execution.md) — the loop driver's
  restart-from-persisted-state pattern is a `Session` continuation.
- [`Session-Events.md`](Session-Events.md) — the event stream the lifecycle events extend.
- [`Multi-Participant-Sessions.md`](Multi-Participant-Sessions.md) — the participant
  identity `deliver` carries and the attribution the injection step applies.
- [`Session-Sharing.md`](Session-Sharing.md) — invited co-drivers deliver through this
  path as attributed participants.
