---
title: Prevented Halts Metric
status: Draft
last_updated: 2026-12-08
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
  [`LLM-API-Proxy-MITM.status.md`](../docs/archive/milestone-status/LLM-API-Proxy-MITM.md),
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
process publishes. PHM-AREQ2 records the operator's decision of 2026-12-04 that
the count is kept per specific cause, each with a name a person can read, shown
in a popup from the halts indicator. PHM-AREQ3 records the operator's decision
of 2026-12-07 that an account switch is counted under one of two causes, a
usage limit or a sign-in failure.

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

_Consequence for the display layers_ (the manager's gloss, not the operator's
words): a surface must not substitute a locally-derived number for one it has
not been told. That part is binding and is what the implementation enforces —
neither UI counts, and the WebUI's second rule was deleted rather than kept.

An earlier wording of this clause also asked that a surface which has not yet
been told the count show it "the way it shows any other not-yet-known fact".
That stronger reading is **not implemented**, and the clause is corrected here
rather than left to read as a satisfied requirement. Both surfaces initialise
the count to `0` and render `0` until the first publication arrives. The window
is short, because the publishing side folds the session's stored history into a
single publication when the channel opens rather than waiting for the next live
event, so a viewer attaching to an existing session is told the real count
immediately. It is not empty, though: a surface shows `0` between opening and
that first publication, and a session that genuinely has zero prevented halts
is indistinguishable from one that has not reported yet.

Distinguishing the two needs a third display state across both UIs, which is a
presentation change the operator did not ask for. It is deliberately out of
scope here; do not infer it from this clause.

<a id="phm-areq2"></a>

### PHM-AREQ2: Leaf counters with readable names, shown in a popup; no event-log UI `[status:approved]`

Approved by the operator, 2026-12-04.

The prevented-halts count is kept per **leaf**: the most specific cause the
recorded event can tell apart, not an aggregate category. Leaves are grouped
only where they are very strongly related. Each leaf has one user-facing name,
used by every surface that shows it. The halts indicator in the TUI status row
and in the WebUI opens a popup that lists the session's non-zero leaves by
name with their counts. There is no new surface that shows the individual
counted events; a developer tool extracts them from the session's AHR for
diagnosis.

_Why:_ the operator, 2026-12-04: the meter "started showing data on some
hosts, but now I find it a bit confusing as I have no idea what was counted.
Shall we introduce a popup similar to the popups being displayed for the
other TUI status bar items, showing per-category counts? … I think it would be
too noisy to show them [the events] and I don't see a need for new UX surfaces
for displaying the full log, but we might have some developer tools for
extracting the data for diagnostic purposes. … the popup I described should
work both for the TUI session view and the WebUI"; "I want to count more
specific leafs and less aggregate categories in general (leafs can be grouped
when they are very strongly related)"; "Each counter should have a
user-friendly name that is used in the UI". The leaves and names in
[Leaf counters and their names](#leaf-counters-and-their-names) were proposed
by anti-halting-mgr and accepted by the operator the same day.

_Observed_ (2026-12-04, `agents` at `35759f0ccd`): the published level
`SessionEvent::PreventedHalts { count, timestamp }` carries only the total,
so neither surface can say what was counted. The derivation keys its store
counter by five `kind`s, and one of them, `anti_halting`, holds eight stall
diagnoses and the accepted safety prompts together. Clicking the halts
indicator opens the Session Analytics view in the TUI and the analytics page in
the WebUI rather than a popup.

<a id="phm-areq3"></a>

### PHM-AREQ3: An account switch is counted as a usage limit or a sign-in failure `[status:approved]`

Approved by the operator, 2026-12-07.

The leaf "Switched to another account" (`proxy.rotation`) is split into two
leaves: `proxy.rotation_limit`, named **Switched accounts after a usage
limit**, for a switch the proxy made because the account hit a usage limit
(HTTP 429), and `proxy.rotation_auth`, named **Switched accounts after a
sign-in failure**, for a switch it made because the account's credential was
refused (HTTP 401/403). Every switch is counted in exactly one of them; the
key `proxy.rotation` is retired.

_Why:_ the operator, 2026-12-07, asked whether "Switched to another account"
should split into those two counted causes, with those names: "Split, these
names". The two are different events for the person reading the popup: one
says an account ran out of usage, the other that a credential needs
attention.

_Observed_ (2026-12-07, `agents` at `96ebc1aac0`): every counted rotation
lands in `proxy.rotation`, although the counted event records
`trigger_status`, the HTTP status that made the proxy switch.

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

| Source event                               | Recorded by                                                         | Qualifying condition                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               | Dedup key (one count per…)                                                                                                     |
| ------------------------------------------ | ------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------ |
| Credential rotation succeeded              | LLM API proxy (`CredentialSwitchEvent`)                             | the proxy rotated/refreshed credentials and the retried upstream call succeeded **without** forwarding the fault/429 to the agent                                                                                                                                                                                                                                                                                                                                                                                                                                  | `(session_id, upstream_request_id, account_rotated_to)`                                                                        |
| Rate-limit absorbed                        | LLM API proxy                                                       | the proxy held a 429/529 and retried transparently until success, never delivering the throttle to the agent                                                                                                                                                                                                                                                                                                                                                                                                                                                       | `(session_id, upstream_request_id)` — all retries of one request fold into one                                                 |
| Dispatcher restarted                       | Long-horizon loop driver (outer restart)                            | a fresh dispatcher was respawned to continue a campaign that would otherwise have ended; **excludes** a controlled `# Stop` halt                                                                                                                                                                                                                                                                                                                                                                                                                                   | `(session_id, campaign_id, restart_seq)`                                                                                       |
| Session continued by the Manager           | Session lifecycle (`SessionResumed`, deliverer = Manager)           | the Manager kept the session progressing when it would otherwise have **required user action** to proceed — either by answering a question it was blocked on, **or by continuing/steering it after it ended its turn awaiting direction** (it would otherwise just sit there until the user acted, which is a halt)                                                                                                                                                                                                                                                | `(session_id, resume_seq)` — one per Manager-driven continuation                                                               |
| Anti-halting intervention resumed progress | Anti-halting subsystem (resume-confirmed)                           | a stall was detected, the intervention (diagnostic feedback, interactive-prompt unblock, deadlock/network/busy-loop recovery, progress-aware timeout) followed, and the stalled command, or a re-run of it, then exited 0: the incident was **confirmed** ([`Agent-Anti-Halting.md`](Agent-Anti-Halting.md#live-command-execution-the-monitor-in-the-recorder), Recovery)                                                                                                                                                                                          | `(session_id, intervention_id)` — one count per stall incident, not per retry                                                  |
| Safety prompt accepted behind the gate     | Safety-prompt gate (resume-confirmed, `stall_type = safety_prompt`) | a third-party agent stopped on its own destructive-command confirmation and Agent Harbor answered it, having established that its exec-time veto is live and its sandbox keeps the host's root and home read-only ([`Agent-Safety-Prompts.md`](Agent-Safety-Prompts.md)); a prompt the gate **refused** is a halt that was made visible, not one that was prevented, and is not counted                                                                                                                                                                            | `(session_id, intervention_id)` — the prompt's own request id, so one count per prompt however many settles it took to confirm |
| Resumed after an overload                  | Recorder (`OverloadResume`, HD-AREQ6)                               | a provider overload the proxy could not absorb stopped the session's turn, and the recorder resumed it: the episode closed `llm_traffic_succeeded` after one of its wakes had the recorder type the resume prompt (a `wake` with `prompted`). An episode closed `human_input`, `session_ended`, `attempts_exhausted` or `abandoned`, and one whose traffic succeeded with no prompt typed, is not counted. A `ProxyRateLimitAbsorbed` recorded between that prompt and the episode's close is the resumed turn's own answer and folds into the episode (see below) | `(session_id, episode_id)` — one per episode, however many wakes and prompts it took                                           |

Only `AntiHaltingResumeConfirmed` counts as a prevented halt. Other activity after an
intervention (a different command succeeding, a file written) leaves the stall incident open
and is not counted.

The "Safety prompt accepted behind the gate" row is likewise not a new event: it is the same
`AntiHaltingResumeConfirmed` the anti-halting subsystem emits, with its `stall_type` naming the
safety prompt instead of a diagnosed stall category. It belongs in the anti-halting source
because the halt it prevents is the same kind of halt — a session that has stopped and will not
restart itself — and because the gate's own measurements are the detection, so nothing had to be
diagnosed. The accompanying `SessionResumed` carries `deliverer = System` rather than `Manager`,
which is both accurate (the decision came from measurements, not from a Manager reading a
question) and what keeps one accepted prompt from being counted twice.

The "Resumed after an overload" row is not a new event either: it is the `closed` state of the
`OverloadResume` episode the recorder already writes
([Halt-Discovery.md § "The recorder resumes the session"](Halt-Discovery.md#the-recorder-resumes-the-session)),
read together with the episode's own `wake` events, so the derivation keeps, per session, the
episodes whose prompt has been typed and not yet closed. The `ProxyOverloadHold` hand-offs that
stopped the turn are not counted at all: the overload reached the agent. **The episode, not the
proxy's absorption, counts the resumed turn.** The resumed turn's request can itself meet an
overload the proxy retries until it succeeds; that request is the answer that ends the held
sequence and closes the episode, so its `ProxyRateLimitAbsorbed` and the episode are one halt
prevented. The derivation therefore counts no `ProxyRateLimitAbsorbed` of a session while one of
its episodes stands between its prompt and its close, and counts the episode when it closes
`llm_traffic_succeeded`. Such an absorbed overload whose episode then ends any other way is not
counted either: the session was stopped on the overload the whole time, so nothing kept it going.
Every close ends the window, `abandoned` included (an episode the recorder that took the recording
over found open, or one that outlived its schedule), so a session's absorbed overloads count again
after it.
The absorbed event carries no sequence id to match on, which is why the window is the episode's
rather than the request's. An absorbed overload before the prompt or after the close counts under
its own row as before.

Notably, the "Session continued by the Manager" row is **not a new event** — it is the
existing `SessionResumed` lifecycle event from [`Session-Lifecycle.md`](Session-Lifecycle.md)
with its `deliverer` field set to the Manager. The metric reads the deliverer; it does not
need a separate signal. Both forms of Manager continuation count: answering a blocked question
**and** a turn-end "continue"/steer — because in both cases the session would otherwise have
sat awaiting user action, which is a halt. (A continuation the loop driver would have made
automatically without any user action is not a Manager-driven continuation and is not counted
here — it is the `dispatcher_restart` row when applicable.)

## Leaf counters and their names

Serves: [PHM-AREQ2](#phm-areq2).

A leaf is identified by a stable key, `<source>.<cause>`, and has one name.
The names below are the text the TUI, the WebUI, the analytics views and the
developer tool show. They are defined once, in one table in code next to
`PreventedHaltsDerivation`, and every surface reads them from there. A UI that
cannot link Rust reads them from `GET /api/v1/analytics/prevented-halt-leaves`
([REST-Service/API.md § Prevented-Halt Leaf Names](REST-Service/API.md#prevented-halt-leaf-names)),
which the server generates from that table: every leaf's key, name and group,
and every group's name and note. The published level stays keys and counts
([Publication of the leaves](#publication-of-the-leaves)); the UI joins it to
the table by key. The popup writes a line as `<count> × <name>`.

| Leaf key                  | Name                                         | Counted event (row of [Counted Events](#counted-events))                                   |
| ------------------------- | -------------------------------------------- | ------------------------------------------------------------------------------------------ |
| `proxy.rate_limit`        | Rate limit waited out                        | Rate-limit absorbed, for a 429 or a provider's rate-limit answer                           |
| `proxy.overload`          | Provider overload waited out                 | Rate-limit absorbed, for a capacity or overload answer (529, Codex `server_is_overloaded`) |
| `proxy.rotation_limit`    | Switched accounts after a usage limit        | Credential rotation succeeded, `trigger_status = 429` ([PHM-AREQ3](#phm-areq3))            |
| `proxy.rotation_auth`     | Switched accounts after a sign-in failure    | Credential rotation succeeded, `trigger_status = 401` or `403` ([PHM-AREQ3](#phm-areq3))   |
| `proxy.overload_resume`   | Resumed after a provider outage              | Resumed after an overload ([Halt-Discovery.md HD-AREQ6](Halt-Discovery.md))                |
| `loop.dispatcher_restart` | Work loop restarted                          | Dispatcher restarted                                                                       |
| `manager.answer`          | Question answered by the Manager             | Session continued by the Manager, answering a question the session was blocked on          |
| `manager.continue`        | Continued by the Manager                     | Session continued by the Manager after the agent ended its turn                            |
| `stall.interactive`       | Command stuck on a prompt                    | Anti-halting intervention resumed progress, `stall_type = interactive`                     |
| `stall.deadlock`          | Command deadlocked                           | the same, `stall_type = deadlock`                                                          |
| `stall.network`           | Command stuck on the network                 | the same, `stall_type = network`                                                           |
| `stall.waiting_for_event` | Command waiting for an event that never came | the same, `stall_type = waiting_for_event`                                                 |
| `stall.file_io`           | Command stuck on disk I/O                    | the same, `stall_type = file_io`                                                           |
| `stall.resource_wait`     | Command waiting on a resource                | the same, `stall_type = resource_wait`                                                     |
| `stall.busy_loop`         | Command spinning in a loop                   | the same, `stall_type = busy_loop`                                                         |
| `stall.unknown`           | Command stalled (cause unknown)              | the same, `stall_type = unknown`, or a stall type this table does not name                 |
| `safety.prompt`           | Safety prompt answered                       | Safety prompt accepted behind the gate                                                     |

Rules:

- **A leaf the event cannot tell apart is a recording gap, not a merged leaf.**
  Where a source event does not yet record what its leaf needs (whether a
  proxy hold was a rate limit or an overload; whether a Manager continuation
  answered a question or followed a turn end), the source records it. Until it
  does, its episodes count under the leaf the event can prove, and the gap is
  written in [Implementation Status](#implementation-status).
- **A rotation's leaf is decided by the status that triggered it**
  ([PHM-AREQ3](#phm-areq3)). The counted `ProxyCredentialRotated` records
  `trigger_status`: `429` is `proxy.rotation_limit`; `401` and `403` are
  `proxy.rotation_auth`. These are the only statuses the proxy rotates on.
  The event has one producer, `RequestWaitTiming::add_rotation`
  (`crates/llm-api-proxy/src/proxy.rs`), called only on
  `RateLimitDecision::SwitchAccount` with the status the fault was
  classified from. `decide_rate_limit_action` returns that decision for a
  usage-limit fault, which `classify_upstream_fault`
  (`crates/ah-credentials/src/limit_reset.rs`) derives only from a `429`. It
  also returns it for an `AuthFailure`, which the classifier derives only
  from a `401` or an account-level `403`. A `5xx`, a `402` and a timeout are
  never a rotation. The remote injection path's switch
  (`crates/llm-api-proxy/src/remote/injection.rs`) records no
  `ProxyCredentialRotated` at all. A rotation recorded with any other status
  could come only from a producer outside this code. It still counts exactly
  once, so the derivation needs a leaf for it: it falls back to
  `proxy.rotation_auth`, "not a usage limit". That fallback is not a cause
  the proxy reports. If a producer starts rotating on another status, that
  status gets its own leaf, named here first (rule "A new source or cause
  adds a leaf here").
  `trigger_status` has been part of the event since it was first recorded
  (Session-Analytics M1, 2026-07-01), so no recorded rotation lacks it: a
  recording made before the split is split the same way when it is read again,
  and nothing counts under `proxy.rotation` any more. A level published by a
  host built before the split still carries `proxy.rotation`; a newer surface
  shows that key the way it shows any key its table does not hold, under the
  key itself, until the host is upgraded.
- **A new source or cause adds a leaf here, with its name,** in the same change
  that makes the derivation count it.
- **The total is the sum of the leaves.** Dedup is unchanged: one episode is one
  count in exactly one leaf.
- **Groups.** The popup heads leaves of one source with the source's name only
  when two or more of that source's leaves are non-zero: `proxy` "LLM provider",
  `loop` "Work loop", `manager` "Manager", `stall` "Stuck commands". The
  "Stuck commands" note shows whenever at least one `stall.*` leaf is
  non-zero: under the "Stuck commands" heading when two or more are, otherwise
  right under the one stall row, which has no heading to carry it. The note
  says what Agent Harbor did: it told the agent what the command was stuck on,
  and the agent got going again.

### Publication of the leaves

The published level carries the leaves:
`SessionEvent::PreventedHalts { count, leaves, timestamp }`, where `leaves` is
the non-zero `(leaf key, count)` pairs and `count` is their sum. It stays a
level (idempotent under reconnect, replay and late joiners), computed by the
same fold in the same process ([PHM-AREQ1](#phm-areq1)); the surfaces still
only render it. The store's `PreventedHalt` counter is keyed by the leaf key
in place of today's five `kind`s, and the analytics breakdown and
`ah.prevented_halts.count` use the same keys.

### The developer tool

`ah session-file inspect-ahr <AHR_FILE> --prevented-halts [--json]` lists the
counted episodes of a recording: for each, its time, its leaf key and name,
the source event it was selected from, and its dedup key; then the per-leaf
totals. It runs `PreventedHaltsDerivation` itself, so its totals equal what the
session published. It is a diagnostic tool, not a UI surface.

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
  received. The per-leaf breakdown ([Leaf counters and their names](#leaf-counters-and-their-names))
  is published with the count and used by the Analytics views.
- **Tiers.** Project and global rollups are sums of the per-session counts, computed by the
  analytics rollup layer ([`Session-Analytics.md`](Session-Analytics.md)). This spec defines
  only the selection + dedup rule; the store and rollups are part of the analytics substrate.
- **Where the fold runs, and how the number travels.** The per-session count is folded by
  `SessionPreventedHalts` (`crates/ah-analytics/src/prevented_halts.rs`), which owns no rule of
  its own and defers to `PreventedHaltsDerivation` for the selection and the dedup above. One
  instance belongs to one session stream, in the process that hosts it
  ([PHM-AREQ1](#phm-areq1-one-computation-in-the-daemon-or-the-sessions-host-the-uis-only-display-it-statusapproved)),
  and it **publishes** the count as a derived level on the session channel the surfaces already
  consume — `SessionEvent::PreventedHalts { count, timestamp }`
  (`SessionPreventedHaltsEvent`). The publication is emphatically _not_ a counted event and not
  a new source: it is the projection travelling, the way
  `SessionEvent::CostLineage` carries a cost total the viewer's host resolved. Being a level
  rather than an increment, it is idempotent under reconnects, late joiners and replay, and a
  surface simply holds the last one it was given. A host serving a session that already has
  history publishes the fold over that history before the live tail, so a surface that opens a
  running — or a finished, recorded — session starts from the right number instead of from
  zero.

## Implementation Status

A codebase review (2026-06-30) confirmed there is **no** `HaltingPreventionEvent` today — and
under this design there should not be one. The metric is built by (a) making each source
record its objective event, (b) a small processor that selects + dedups them, and (c) the
publication path of PHM-AREQ1 that carries the result to the surfaces.

### The publication path (PHM-AREQ1) — _implemented, 2026-11-25_

One fold, two hosts, one wire shape, and display layers that only render:

| Piece                         | Where                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 |
| ----------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| The one computation           | `SessionPreventedHalts` (`crates/ah-analytics/src/prevented_halts.rs`), deferring to `PreventedHaltsDerivation` for selection + dedup; `publish_after` (one event) and `publish_history` (a session's stored events) are its publishers                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               |
| The wire shape                | `SessionEvent::PreventedHalts(SessionPreventedHaltsEvent { count, leaves, timestamp })` (`crates/ah-rest-api-contract/src/types.rs`), `leaves` the non-zero `(leaf, count)` pairs in leaf-table order and `count` their sum (M7 D3, § "Publication of the leaves"), appended last in the SSZ union, never stored and never carrying an SSE id                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| Host: the Agent Harbor daemon | `build_session_event_sse` (`crates/ah-rest-server/src/handlers/sessions.rs`) on `GET /api/v1/sessions/{id}/events`, which both the WebUI and the TUI's REST task manager already consume, by both of its paths. The **legacy stream** (a store that keeps no topics, or a topic that cannot serve the follower) folds the session's stored history into one publication, then folds each live event and publishes a fresh level whenever it changes. On the **topic stream** (HHP-M4; since M7 D3) the session's topic owns the fold: `TopicPreventedHalts` (`crates/ah-rest-server/src/active_session.rs`) folds every event the topic publishes, from zero when the topic holds the session from its first event, and otherwise from the seed the store folds from the session's events it holds when it publishes the next event to a topic entered mid-session, such as after an eviction or a restart (`seed_topic_prevented_halts`, `crates/ah-rest-server/src/models.rs`). A follower (`FollowHalts`, `crates/ah-rest-server/src/handlers/topic_event_stream.rs`), whether fresh, resuming with a cursor (`Last-Event-ID`, `from`, `after`) or filtering with `?kinds=`, takes the level the topic hands out with its subscription, under the lock of the ring snapshot, publishes it once caught up, before the live tail, then the level carried by each live event that changes it; it reads no history for the level, so a reconnect is still served from the ring. While the topic does not know the level (a direct session's topic entered mid-session, or a topic entered before the session's next event), a follower from the session's first event folds what it passes itself, and one resuming after a cursor publishes the topic's level once the topic knows it |
| Host: the live recorder       | `RecorderEventSinks` (`crates/ah-tui/src/record.rs`) folds every event it records and publishes to the viewer it hosts, including the notification-listener events it does not send the daemon (a proxy hold, its reason) and the overload-resume records, which it shows to the viewer only (`listener_event_route`; until 2026-12-18 these reached neither, so the live count missed every absorbed hold and resumed overload); the publication is derived state, so it goes to the live view and not into the durable timeline                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| Host: the replay viewer       | `recording_prevented_halts` (`crates/ah-tui/src/replay.rs`), applied by `configure_replay_viewer`: `ah replay` has neither a daemon nor a recorder behind it, so the replaying process hosts the session and folds the recording's own events                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| TUI (display only)            | `session_event_from_contract` (`crates/ah-core/src/rest_task_manager.rs`) and `convert_api_session_event` (`crates/ah-core/src/local_task_manager.rs`) forward it 1:1 as `ah_domain_types::SessionEvent::PreventedHalts`; `AgentSessionViewModel::handle_session_event` adopts it for the Agent Activity footer and `SwitchableSession::feed_session_event` forwards it to the native session viewer's status bar. `ah-tui` holds no counting rule and inspects no event kinds for the number                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| Never durable                 | The publication is refused at the ingest boundary: `is_derived_publication` + the refusals in `ingest_durably` / `ingest_durably_gated` (`crates/ah-rest-server/src/gateway_event_ingest.rs`) and in `ingest_event_frame` (`crates/ah-rest-server/src/executor.rs`), so a frame arriving from an executor or gateway is never appended to `EventAppendStore` and never advances the cumulative ack. It also cannot be recounted: the derivation matches only the source kinds (`PreventedHaltsDerivation::episode_of` the five that need no history, `sight` also the overload-resume episode) and never a publication                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| WebUI (display only)          | `readPreventedHaltsPublication` (`webui/shared/src/viewmodel/task-health-chips-vm.ts`) reads the published count; the Task Details page holds the last one it was given and feeds it to `deriveTaskHealthChips`, which keeps only the display clamping and formatting. The former client-side `countPreventedHaltEvents` is **deleted**, not kept as a fallback                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       |

Recorded sessions take the same path on both surfaces: a session served by the hub gets the
daemon's fold over the recording's reconstructed events when the stream opens, the TUI's
catch-up / hydration path (`crates/ah-tui/src/view_model/hydration.rs`) feeds the same
conversion and the same view models as a live session, and a recording opened directly with
`ah replay` is folded by the replaying process itself.

### The leaves (PHM-AREQ2) — _classification implemented, 2026-12-04_

`PreventedHaltsDerivation::episode_of` puts every counted episode in exactly one leaf, read
from the one table in code, `ah_analytics::prevented_halts::leaf` (`LEAVES`, `GROUPS`,
`STUCK_COMMANDS_NOTE`), which a test checks against the table in
[Leaf counters and their names](#leaf-counters-and-their-names). The store's `PreventedHalt`
counter is keyed `leaf=<key>` and `ah.prevented_halts.count` carries the key as
`ah.prevented_halts.leaf`. The dedup is unchanged: its namespace is still the Counted-Events
row, so a safety prompt and a diagnosed stall share the anti-halting key space.

#### Recording gaps (M7 D2) — _closed for the proxy hold and the Manager continuation, 2026-12-04_

The two causes a counted event did not record are now recorded at their source. Both counted
events shipped in fleet pins, so their SSZ layouts are frozen
([`Session-Events.md`](Session-Events.md) § Wire compatibility of the SSZ union, rule 2): each
cause travels as a **refinement**, a variant appended to the union that the producer writes right
after the event it refines (rule 3). A peer that predates a refinement drops it and still sees
the event. The derivation matches a refinement to its episode by the episode's dedup key, in
either order, and moves the episode into the refinement's leaf; a refinement is never an episode
of its own, so the total is unchanged.

- **Absorbed hold → `proxy.rate_limit` or `proxy.overload`.**
  `ProxyRateLimitAbsorbedReason { upstream_request_id, reason, timestamp }` (`reason` is
  `ProxyHoldReason::RateLimit` or `Overload`) follows the `ProxyRateLimitAbsorbed` of the same
  `upstream_request_id`. The proxy decides the reason from the held answer that opened the
  episode: a `529` or `503`, a body naming an overload (Anthropic `overloaded_error`, "Server is
  temporarily limiting requests") and Codex `server_is_overloaded` (both the `503` and a
  `response.failed` in a stream, on the request-rewriting and the MITM paths) are
  `Overload`; any other `429` is `RateLimit`. It travels proxy → recorder in a
  `RateLimitAbsorbedReason` notification frame sent just before the episode's frame, only to a
  recorder that declared it reads it (`AH_NOTIFICATION_HOLD_REASON`, like
  `AH_NOTIFICATION_USAGE_TIMING`), because a recorder of an older build ends its connection on a
  frame it cannot decode. A capture launched inside the recorded command (the MITM wrapper
  `ah` starts) inherits the recorder's declaration; a request-rewriting `llm-api-proxy proxy`
  started outside it sends the reason only when its own environment names the endpoint in
  `AH_NOTIFICATION_HOLD_REASON`, and otherwise its holds count as `proxy.rate_limit`. The
  recorder writes the pair to the AHR file and the session stream.
- **Manager continuation → `manager.answer` or `manager.continue`.**
  `SessionResumedKind { kind, timestamp }` (`kind` is an `AwaitingInputKind`: `QuestionPending`
  when the delivery answered a question the session was blocked on, `TurnEnded` when it followed
  a turn end) follows the `SessionResumed { deliverer = Manager }` of the same `timestamp`.
  `ManagerDelivery::carry_out` decides it from the decision point that also picks the answer or
  continue path (`Session::set_awaiting`), every park of `Session` (`await_input`,
  `await_question`, `await_login`, `await_approval`) records `QuestionPending`, and the
  recorder's native-TUI question pipe records `QuestionPending` when it confirms the Manager's
  answer. Only Manager resumes carry it; other deliverers' resumes are no prevented halt.

**Events recorded without the cause** — every recording made before these refinements, a
recorder or proxy of an older build, a hold whose reason was not sent to the recorder, and a
Manager delivery whose wait was marked without a kind (`Session::set_awaiting_input`, or a
dormant session resumed by `deliver_to_session` with the Manager as deliverer) — still decode
and still count, under the leaf the event proves: an absorbed hold as `proxy.rate_limit`, a
Manager continuation as `manager.continue` (an `Unknown` kind decides nothing either).

The `ah.prevented_halts.count` OpenTelemetry counter is monotonic, so `PreventedHaltsExporter`
exports an episode a refinement may still move only once its leaf is final: at its refinement,
at the next other event (producers write the refinement right after the event), or when the
recorder's telemetry finishes. A refinement read after its episode was exported (an event
slipped between the two) cannot move the exported point; the store counter
(`AnalyticsStore::move_counter`), which can take a count back, still moves it.

**The rotation reason — _closed, 2026-12-18 (Session-Analytics M8)._** No new field was
needed: the counted `ProxyCredentialRotated` already records `trigger_status`, which decides
the reason exactly as the proxy's own `AccountLineageReason` does (`RateLimit` only for a `429`,
`AuthFailure` for a `401`/`403`). `PreventedHaltsDerivation::episode_of` reads it and counts the
rotation as `proxy.rotation_limit` or `proxy.rotation_auth`
(§ "Leaf counters and their names", rule "A rotation's leaf is decided by the status…").

Per source:

- **Credential rotation** — _implemented._ The proxy records each successful silent rotation
  as `SessionEvent::ProxyCredentialRotated` (`RequestWaitTiming::add_rotation` and
  `PreventedHaltEvidence::to_session_events`, `crates/llm-api-proxy/src/proxy.rs`), with its
  `trigger_status`, which picks its leaf (PHM-AREQ3).
- **Rate-limit absorbed** — _plumbing._ The proxy holds a 429/529 and retries transparently,
  tracking attempts/cumulative wait, but only logs it. Work: record a typed event per absorbed
  episode.
- **Dispatcher restart** — _plumbing._ Observable today as a `phase_change` whose reason names
  the restart; needs a recorded event with a `campaign_id` and `restart_seq`.
- **Anti-halting** — _new instrumentation._ The subsystem emits _detections_ (`StallDetected`,
  `TimeoutExtended`, …) with only `pid` + timestamp. The metric needs an **incident identity**
  (`intervention_id` + `session_id`) opened at stall-detection and a **resume-confirmed** event
  closing it; the metric counts the resume-confirmed event, not the detection.
- **Resumed after an overload** — _implemented, 2026-12-08 (Halt-Discovery H7)._ The recorder
  writes the `OverloadResume` episode's `wake` and `closed` events for its own purposes;
  `PreventedHaltsDerivation::sight` counts a closed `llm_traffic_succeeded` episode with a
  prompted wake in the `proxy.overload_resume` leaf (OpenTelemetry
  `ah.recovery.source = proxy_overload_resume`), and folds the resumed turn's absorbed overload
  into it.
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
- [`LLM-API-Proxy-MITM.status.md`](../docs/archive/milestone-status/LLM-API-Proxy-MITM.md) and
  [`Credentials-Management.md`](Credentials-Management.md) — the proxy/credential events
  (rotation, rate-limit absorb).
- [`Long-Horizon-Task-Execution.md`](Long-Horizon-Task-Execution.md) — the dispatcher restart.
- [`Manager-Agent.md`](Manager-Agent.md) and [`Session-Lifecycle.md`](Session-Lifecycle.md) —
  the Manager reply and the `SessionResumed` event (deliverer = Manager) the metric reads.
- [`Session-Analytics.md`](Session-Analytics.md) — the rollup store and Analytics screen that
  aggregate prevented-halts counts across sessions, projects, and globally.
- [`ah-agent-record.md`](ah-agent-record.md), [`Agent-Activity-TUI-PRD.md`](Agent-Activity-TUI-PRD.md),
  [`WebUI-PRD.md`](WebUI-PRD.md) — where the per-session count is displayed.
