---
title: Prevented Halts Metric
status: Draft
last_updated: 2026-11-25
---

# Prevented Halts Metric

## Summary

Agent Harbor exists to keep agent sessions making progress without a human having to
"kick them off again". A large amount of machinery — process-level anti-halting diagnostics,
the LLM API proxy, the long-horizon loop driver, and (under long-horizon execution) the
Manager Agent — works continuously to prevent a session from stalling or being interrupted.
The **prevented halts** metric counts how many times that machinery kept a session alive.

This spec defines the metric as a **derivation over objectively-recorded events**, not as a
new event type. The subsystems above already record (or, where noted, will record for their
own reasons) the _objective_ thing that happened — a credential was rotated and the retry
succeeded, a throttle was absorbed, a dispatcher was restarted, a Manager reply resumed a
session, an anti-halting intervention resumed progress. The prevented-halts metric is a
**processor** that selects which of those events qualify and counts them, with dedup. There is
deliberately **no** `HaltingPreventionEvent`: the count is a _projection_ of the real event
stream.

The count is the primary session-health indicator surfaced in the session viewer status bar
and the WebUI Task Details page (see [`Session-Viewer-Status-Bar.md`](Session-Viewer-Status-Bar.md)
and [`WebUI-PRD.md`](WebUI-PRD.md)),
and it is one of the metrics rolled up by [`Session-Analytics.md`](Session-Analytics.md).
Both of those surfaces only _display_ it: the count is computed once, where the
session lives, and published to them
([PHM-AREQ1](#phm-areq1-one-computation-in-the-daemon-or-the-sessions-host-the-uis-only-display-it-statusapproved)).

## Goals

- Define, precisely, **which objectively-recorded events count** toward "prevented halts", so
  the number means the same thing everywhere it is displayed.
- Define the **counting processor**: selection, dedup (episode-not-retry), and attribution —
  computed over the existing event stream.
- Keep the metric a thin projection: do not introduce a parallel event type or stream.

## Non-Goals

- This spec does not define the source subsystems or their events — those live in their own
  specs ([`Agent-Anti-Halting.md`](Agent-Anti-Halting.md),
  [`LLM-API-Proxy-MITM.status.md`](../milestones/LLM-API-Proxy-MITM.status.md),
  [`Credentials-Management.md`](Credentials-Management.md),
  [`Long-Horizon-Task-Execution.md`](Long-Horizon-Task-Execution.md),
  [`Manager-Agent.md`](Manager-Agent.md), [`Session-Lifecycle.md`](Session-Lifecycle.md)). It
  only defines which of their events the metric counts.
- It does not define analytics storage, rollup, or UI layout beyond the counting rule; see
  [`Session-Analytics.md`](Session-Analytics.md) and the PRDs.

## Authoritative requirements

Namespace `PHM`. PHM-AREQ1 records the operator's requirement of 2026-11-25
that the count is computed once, by this spec's derivation, in the daemon or in
the process that hosts the session, and that every UI only displays what that
process publishes.

<a id="phm-areq1"></a>

### PHM-AREQ1: One computation, in the daemon or the session's host; the UIs only display it `[status:approved]`

Approved by the operator, 2026-11-25.

The prevented-halts count a surface shows is computed **once**, by
`PreventedHaltsDerivation` (`crates/ah-analytics/src/prevented_halts.rs`, the
selection + dedup rule of [Counted Events](#counted-events)), in the Agent
Harbor daemon or in the process that hosts the session. That process publishes
the value, and it reaches a surface **live**, over the session channel or API
that surface already consumes — not as a number a page computes for itself from
the events it happens to have loaded.

The TUI and the WebUI are display layers for this metric: each holds the count
it was given and renders it. Neither re-implements the selection or the dedup
rule, and no second implementation of that rule exists in any UI language. In
particular the WebUI's client-side `countPreventedHaltEvents` over the
initially-loaded activity events is **removed**, not kept as a fallback, and
the TUI likewise does not count the events it renders.

_Why:_ the operator, 2026-11-25: "the UI layers must be thin. The
prevented-halts count is computed once, by PreventedHaltsDerivation, in the
Agent Harbor daemon or in the process that hosts the session. The TUI and the
WebUI both only display the value it publishes, live, over the existing session
channel or API. Remove the WebUI's client-side countPreventedHaltEvents rather
than keeping a second rule, and don't compute it in the TUI either." A second
rule written in another language drifts from this one, and a rule applied to
whichever events a page loaded cannot agree with it even while the two rules
match: the WebUI chip counted `initialActivityEvents` only, so it missed every
qualifying event that arrived afterwards.

_Observed_ (2026-11-25, `agents` at `e3549fff25`): both surfaces were wrong in
opposite ways. The TUI's `N halts prevented` indicator was always `0` — nothing
outside tests called either view model's `set_halts_prevented` — and the WebUI
chip showed its own client-side count over one page of events. Recorded in
`issues/2026-11-25-nothing-publishes-the-prevented-halts-count-so-the-tui-shows-zero-and-the-webui-counts-its-own.org`.

_Consequence for the display layers_: a surface that has not yet been told the
count has no count to show, and shows it the way it shows any other
not-yet-known fact; it does not substitute a locally-derived number.

## Definition

A **prevented halt** is an occurrence in which Agent Harbor's machinery kept a session
progressing that would otherwise have stalled, blocked, or been interrupted, **without**
surfacing the underlying fault to the agent or requiring human intervention. Two properties
define it:

1. **Counterfactual stall.** The session would have stopped making progress (hung, errored
   out, blocked on input, or been throttled to a halt) absent the intervention.
2. **Transparent recovery.** The recovery is handled by Agent Harbor; the agent either never
   observes the fault or observes only the recovered (successful) outcome.

The metric counts the distinct objective events (below) that satisfy this definition. It never
changes behavior — counting a prevented halt does not deliver an error to the agent or pause
the loop.

## Counted Events

The processor counts the following **objectively-recorded events**. Each row is a real event
recorded by the named subsystem for its own purposes; the metric simply selects it. The
"qualifying condition" is what makes a given occurrence a prevented halt; the "dedup key" is
the natural identity over which repeated/retried records fold into one count.

| Source event                               | Recorded by                                                         | Qualifying condition                                                                                                                                                                                                                                                                                                                                                                    | Dedup key (one count per…)                                                                                                     |
| ------------------------------------------ | ------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------ |
| Credential rotation succeeded              | LLM API proxy (`CredentialSwitchEvent`)                             | the proxy rotated/refreshed credentials and the retried upstream call succeeded **without** forwarding the fault/429 to the agent                                                                                                                                                                                                                                                       | `(session_id, upstream_request_id, account_rotated_to)`                                                                        |
| Rate-limit absorbed                        | LLM API proxy                                                       | the proxy held a 429/529 and retried transparently until success, never delivering the throttle to the agent                                                                                                                                                                                                                                                                            | `(session_id, upstream_request_id)` — all retries of one request fold into one                                                 |
| Dispatcher restarted                       | Long-horizon loop driver (outer restart)                            | a fresh dispatcher was respawned to continue a campaign that would otherwise have ended; **excludes** a controlled `# Stop` halt                                                                                                                                                                                                                                                        | `(session_id, campaign_id, restart_seq)`                                                                                       |
| Session continued by the Manager           | Session lifecycle (`SessionResumed`, deliverer = Manager)           | the Manager kept the session progressing when it would otherwise have **required user action** to proceed — either by answering a question it was blocked on, **or by continuing/steering it after it ended its turn awaiting direction** (it would otherwise just sit there until the user acted, which is a halt)                                                                     | `(session_id, resume_seq)` — one per Manager-driven continuation                                                               |
| Anti-halting intervention resumed progress | Anti-halting subsystem (resume-confirmed)                           | a stall was detected and the intervention (diagnostic feedback, interactive-prompt unblock, deadlock/network/busy-loop recovery, progress-aware timeout) **resumed forward progress**                                                                                                                                                                                                   | `(session_id, intervention_id)` — one count per stall incident, not per retry                                                  |
| Safety prompt accepted behind the gate     | Safety-prompt gate (resume-confirmed, `stall_type = safety_prompt`) | a third-party agent stopped on its own destructive-command confirmation and Agent Harbor answered it, having established that its exec-time veto is live and its sandbox keeps the host's root and home read-only ([`Agent-Safety-Prompts.md`](Agent-Safety-Prompts.md)); a prompt the gate **refused** is a halt that was made visible, not one that was prevented, and is not counted | `(session_id, intervention_id)` — the prompt's own request id, so one count per prompt however many settles it took to confirm |

The "Safety prompt accepted behind the gate" row is likewise not a new event: it is the same
`AntiHaltingResumeConfirmed` the anti-halting subsystem emits, with its `stall_type` naming the
safety prompt instead of a diagnosed stall category. It belongs in the anti-halting source
because the halt it prevents is the same kind of halt — a session that has stopped and will not
restart itself — and because the gate's own measurements are the detection, so nothing had to be
diagnosed. The accompanying `SessionResumed` carries `deliverer = System` rather than `Manager`,
which is both accurate (the decision came from measurements, not from a Manager reading a
question) and what keeps one accepted prompt from being counted twice.

Notably, the "Session continued by the Manager" row is **not a new event** — it is the
existing `SessionResumed` lifecycle event from [`Session-Lifecycle.md`](Session-Lifecycle.md)
with its `deliverer` field set to the Manager. The metric reads the deliverer; it does not
need a separate signal. Both forms of Manager continuation count: answering a blocked question
**and** a turn-end "continue"/steer — because in both cases the session would otherwise have
sat awaiting user action, which is a halt. (A continuation the loop driver would have made
automatically without any user action is not a Manager-driven continuation and is not counted
here — it is the `dispatcher_restart` row when applicable.)

## Counting Methodology

- **Per-session count.** A session's prevented-halts count is the number of distinct counted
  events attributed to that `session_id`, deduped by the keys above. This is the value shown
  in the status-bar / Task-Details indicator.
- **Episode, not retry.** The unit is the _episode_ of prevented halt, not the internal
  retries inside it (the dedup keys enforce this), so the count stays meaningful to a human:
  "Agent Harbor kept this session going N times."
- **Attribution.** Events emitted by the orchestration layer (dispatcher restart, Manager
  resume) are attributed to the session that was kept alive (the continued dispatcher session,
  or the agent that was unblocked), so the per-session indicator reflects help that session
  received. A per-`kind` breakdown is available for the Analytics views.
- **Tiers.** Project and global rollups are sums of the per-session counts, computed by the
  analytics rollup layer ([`Session-Analytics.md`](Session-Analytics.md)). This spec defines
  only the selection + dedup rule; the store and rollups are part of the analytics substrate.

## Implementation Status

A codebase review (2026-06-30) confirmed there is **no** `HaltingPreventionEvent` today — and
under this design there should not be one. The metric is built by (a) making each source
record its objective event, and (b) a small processor that selects + dedups them. Per source:

- **Credential rotation** — _closest to ready._ The proxy already constructs a
  `CredentialSwitchEvent { provider, from_account, to_account, trigger_status, … }` at the
  moment of a successful silent rotation, but only `warn!`-logs it. Work: emit it as a typed,
  recorded event the processor can read.
- **Rate-limit absorbed** — _plumbing._ The proxy holds a 429/529 and retries transparently,
  tracking attempts/cumulative wait, but only logs it. Work: record a typed event per absorbed
  episode.
- **Dispatcher restart** — _plumbing._ Observable today as a `phase_change` whose reason names
  the restart; needs a recorded event with a `campaign_id` and `restart_seq`.
- **Anti-halting** — _new instrumentation._ The subsystem emits _detections_ (`StallDetected`,
  `TimeoutExtended`, …) with only `pid` + timestamp. The metric needs an **incident identity**
  (`intervention_id` + `session_id`) opened at stall-detection and a **resume-confirmed** event
  closing it; the metric counts the resume-confirmed event, not the detection.
- **Manager resume** — _new behavior, scoped._ Built by the Manager Decision-Making initiative (see
  [`Manager-Agent.md`](Manager-Agent.md) §Manager Decision-Making and Autonomy); the metric
  reads the existing `SessionResumed` event with `deliverer = Manager`.

These source events are also useful on their own (audit, the agent-wait-time and credential
analytics), which is the point: the prevented-halts number is a _view_ over events that earn
their keep independently. Storage/rollup is the (greenfield) analytics substrate — see
[`Session-Analytics.md`](Session-Analytics.md) §Current Reality and Feasibility.

## Cross-References

- [`Agent-Anti-Halting.md`](Agent-Anti-Halting.md) — the detection/mitigation mechanisms whose
  resume-confirmed interventions are counted.
- [`LLM-API-Proxy-MITM.status.md`](../milestones/LLM-API-Proxy-MITM.status.md) and
  [`Credentials-Management.md`](Credentials-Management.md) — the proxy/credential events
  (rotation, rate-limit absorb).
- [`Long-Horizon-Task-Execution.md`](Long-Horizon-Task-Execution.md) — the dispatcher restart.
- [`Manager-Agent.md`](Manager-Agent.md) and [`Session-Lifecycle.md`](Session-Lifecycle.md) —
  the Manager reply and the `SessionResumed` event (deliverer = Manager) the metric reads.
- [`Session-Analytics.md`](Session-Analytics.md) — the rollup store and Analytics screen that
  aggregate prevented-halts counts across sessions, projects, and globally.
- [`ah-agent-record.md`](ah-agent-record.md), [`Agent-Activity-TUI-PRD.md`](Agent-Activity-TUI-PRD.md),
  [`WebUI-PRD.md`](WebUI-PRD.md) — where the per-session count is displayed.
