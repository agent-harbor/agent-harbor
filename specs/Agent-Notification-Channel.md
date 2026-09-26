<!--
SPDX-FileCopyrightText: 2026 Schelling Point Labs Inc
SPDX-License-Identifier: AGPL-3.0-only
-->

# Agent Notification Channel (`ah agent monitor`)

[status:proposed]

## Summary

`ah agent monitor` is a long-running command that streams Agent Harbor
notifications to the coding agent running in the current session, as
newline-delimited events on stdout. It is the substrate's channel for telling an
agent something it could not have learned by polling: a sibling session failed, a
fleet executor went unreachable, a resource lease is about to expire, a human
answered a blocking question.

It is **not a new notification system**. It is one more `Sink` in
[Notification-Routing.md](Notification-Routing.md) — alongside `WebUiInbox`,
`Webhook`, `Mqtt`, `Push` and `Sms` — so every subsystem that already publishes
through the router reaches agents with no further work, and routing, inbox state,
retraction and escalation semantics are inherited rather than reinvented.

## Motivation

An agent supervising Agent Harbor work has no push channel today. It polls: list
the run directory, tail a pane, re-read a status file, compare CPU time. Polling
is both expensive in context and unreliable in a specific way — the cheap signals
report _absence of teardown_, not progress. A multiplexer pane and a process tree
outlive the work they were doing, so a dead worker looks exactly like a busy one.
A supervising agent has spent most of a working day on a run that produced nothing
after its first minute, because nothing told it otherwise and every signal it
could cheaply read looked healthy.

The events that matter most are also the ones polling cannot see at all: anything
happening on another executor.

## Scope

In scope: delivering notifications the router already produces to an agent
session, and the lifecycle that keeps one monitor per session.

Out of scope: defining new notification types (they are declared by their
publishing subsystems), and the agent-facing observation commands
(`ah session logs|show`, `ah branch resources`), which remain the way an agent
_pulls_ detail after an event tells it where to look.

## The sink

A new `SinkKind::AgentSession` delivers to a live agent session.

| Capability                      | Value                                                                        |
| ------------------------------- | ---------------------------------------------------------------------------- |
| `supports_rich_content`         | `false` — one line per event, so a stream reader can frame it                |
| `supports_attachments`          | `false` — events carry references, not payloads                              |
| `supports_interactive_response` | `false` — an agent responds by running a command, not by replying in-channel |
| `supports_retraction`           | `true` — a retraction is itself an event, carrying the superseded event's id |
| `content_formats`               | JSON                                                                         |

Delivery writes one JSON object per line to the session's monitor. Availability is
whether a monitor is currently attached to that session; when none is, the sink
reports unavailable and the router's normal failover applies, so an unattended
session degrades to the operator's usual channels rather than dropping events.

Retraction matters more here than for a human sink: the router already emits
level-triggered notifications that mirror a current condition (see
`ResourceCleanupSuggested` in
[Task-Resource-Management.md](Task-Resource-Management.md) §6), and an agent that
acts on a stale "clean up X" wastes a turn discovering X is gone.

## The command

```text
ah agent monitor [--session <id>] [--since <event-id>] [--format json]
```

- Streams events for the current session (resolved from the session environment)
  or an explicit `--session`.
- `--since` replays from a known event id, so a reader that restarts does not
  miss the gap. Events carry monotonic ids per session for exactly this.
- Exits when the session ends, so a supervising reader sees termination as
  end-of-stream rather than silence.
- Writes **only** events to stdout. Diagnostics go to the log file per
  [Logging-Guidelines.md](Logging-Guidelines.md); a stray log line on stdout would
  be parsed as an event.

### Event shape

```json
{
  "id": 41,
  "ts": "2026-09-26T11:03:22Z",
  "kind": "session.failed",
  "severity": "warning",
  "source": "executor:builder-02",
  "summary": "reviewer session ses_01JD8Z exited 1 after 12s",
  "follow_up": "ah session logs ses_01JD8Z --tail 50",
  "trust": "substrate"
}
```

`follow_up` is the single most useful field: it names the command that turns the
event into detail, so a reader does not have to know the observation surface.

## Lifecycle

One monitor per agent session, started when the session starts so no early event
is missed. The session bootstrap owns this — the same component that projects
credentials and injects `IN_AGENT_SHELL` into the agent's environment (see
[Auto-Daemonization.md](Auto-Daemonization.md) §_Detached agent launches for agent
callers_). The monitor's presence is advertised to the agent through the
environment, so the guide can tell an agent how to attach without the agent having
to discover a path.

A session whose monitor dies is not an error: the sink becomes unavailable, the
router fails over, and a replacement monitor may attach later with `--since`.

## Consuming it from a coding agent

The channel is deliberately a line-oriented stream because that is what coding
agents can consume without bespoke integration. Claude Code arms its background
monitor on the process and each stdout line becomes a notification in the
conversation while the agent keeps working; other agents can read the stream
directly or tail the same events from the inbox.

The agent-facing guide
([`ah-lib/guides/Driving-The-AH-CLI.md`](../ah-lib/guides/Driving-The-AH-CLI.md))
documents this as the channel for **system messages from the Agent Harbor
substrate**, explicitly including events from across the fleet of executors — the
class of information an agent cannot obtain by looking at its own machine.

## Security

This channel writes text into an agent's context, which makes it a
prompt-injection surface. Two rules follow, and neither is optional:

1. **Events are data, never instructions.** An agent treats `summary` and
   `source` as reported facts. The guide states this, and the framing carries a
   `trust` field so the distinction is machine-visible rather than a matter of
   prose.
2. **Content from outside the substrate is labelled.** `trust: "substrate"` marks
   an event whose text Agent Harbor generated. Anything quoting an external
   source — a PR title, a webhook body, a chat message, another tenant's
   session — is `trust: "external"` and must be treated as hostile input. A
   notification router that already accepts webhook and chat sources is a direct
   path from an attacker-controlled string into an agent's context if this is
   skipped.

Delivery is scoped to the session's own tenant. The sink resolves its target from
the session record rather than from anything in the notification, so a
notification cannot name another tenant's session as its destination — the same
failure this campaign found in nine chat-install endpoints, where the target
organization was read from the request instead of the authenticated context.

## Implementation gap

- `SinkKind::AgentSession`, its capabilities, and registration in the
  `SinkRegistry`.
- The `ah agent monitor` command and its event framing.
- Per-session monotonic event ids and `--since` replay.
- The session-bootstrap hook that starts one monitor per session and advertises
  it in the agent environment.
- The `trust` field on `Notification`, and labelling at every existing source
  that quotes external content.

## Cross-links

- [Notification-Routing.md](Notification-Routing.md) — the router, sinks, routes,
  inbox state machine and escalation this builds on.
- [Communication-Channels.md](Communication-Channels.md) — the channel
  abstraction beneath the router.
- [Auto-Daemonization.md](Auto-Daemonization.md) — session lifecycle and the
  `IN_AGENT_SHELL` marker.
- [Task-Resource-Management.md](Task-Resource-Management.md) §6 — level-triggered
  cleanup notifications, the first producer that benefits from retraction here.
