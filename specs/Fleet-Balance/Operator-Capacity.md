---
status: Draft
last_updated: 2026-11-25
---

# Operator Capacity

> **Status:** ☐ Proposed 2026-11-24. Operator decisions 2026-11-25: the
> configuration defaults stay ("Keep the guesses"); the gaze reading estimate
> is approved (Eye-Tracking.md, "Approve the amendment"). Nothing here is
> implemented. Serves
> [FBAL-AREQ12](Fleet-Balance.md#fbal-areq12-operator-capacity-is-the-fourth-capacity)
> and [FBAL-AREQ14](Fleet-Balance.md#fbal-areq14-the-capacity-metrics-are-ready-for-prometheus-and-grafana).
> Part of the [Fleet Balance](Fleet-Balance.md) suite. How the measures enter
> the balance: [Balance-Model.md → Operator supply](Balance-Model.md#operator-supply-o).
> The metrics: [Fleet-Observability.md §5.2](../Fleet-Observability.md#52-fleet-balance-and-operator-capacity-metrics).

## Summary

**Operator capacity** is how many agent sessions the operator can keep
supplied with the answers, approvals, reviews and decisions those sessions
need. It is the fourth capacity of the [balance](Balance-Model.md), beside
inference, compute and backlog. When it is the scarce one, sessions spend
their time waiting on the operator, and adding quota, executors or ready work
only lengthens the queue in the inbox.

Its primary signal is the operator's **reaction time**: how long a session
waits from the moment it needs the operator to the operator's response, and
how many sessions are waiting. Its secondary signals, the **attention
signals**, measure what the operator spends: the time they spend in each
Agent Harbor surface, how much they put into the system, and an estimate of
how much they read, estimated better where eye-tracking hardware is
available ([Eye-Tracking.md](../Eye-Tracking.md)). The attention signals are
the operator's own data: collected only on their own machine by default, and
shared beyond it only by their own choice ([§ Privacy](#privacy-and-consent)).

The operator, 2026-11-24 (in full in
[FBAL-AREQ12](Fleet-Balance.md#fbal-areq12-operator-capacity-is-the-fourth-capacity)):

<!-- cspell:disable -->

> operator capacity is measured by the reaction time of the operator. If tasks
> spend too much time waiting for input this is an indication that the
> operator is overwhelmed.

<!-- cspell:enable -->

## What it is and what it is not

- It is a **supply in sustainable sessions**, like the other three
  ([Balance-Model.md → The common unit](Balance-Model.md#the-common-unit)): the
  sessions the operator could keep running from now until the horizon `H`
  without the waiting queue growing beyond the target response time.
- It is **not a judgement of the operator**. It describes a workload against
  a person's available time, as compute describes sessions against a host's
  cores. Its remedies change the workload (fewer questions reach the
  operator) and never ask the operator to work faster or longer
  ([Operator-Remedies.md](Operator-Remedies.md)).
- It is **not a work-time tracker**. No surface shows anyone but the operator
  when or how long they worked (their own numbers come from their own daemon,
  [Fleet-Summary.md → The operator's numbers](Fleet-Summary.md#the-operators-numbers));
  the balance reads two derived numbers (below), and the raw signals stay on
  the operator's machine unless they share them.

## The signals

| #   | Signal                      | Measures                                                                                             | Source                                                                          | Default collection                                    |
| --- | --------------------------- | ---------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------- | ----------------------------------------------------- |
| S1  | **Response latency**        | Time from a session needing the operator to the operator's response                                  | Session activity state and the inbox (server side)                              | On (server)                                           |
| S2  | **Waiting on the operator** | Sessions and work items waiting now, the oldest wait, and session-seconds spent waiting              | The same; the balance's `waiting_on_operator`                                   | On (server)                                           |
| S3  | **Handling time**           | Time from the operator opening an item to their response                                             | Front-ends report when an item is opened; the server pairs it with the response | On (local daemon)                                     |
| S4  | **Time in surfaces**        | Active seconds per Agent Harbor surface                                                              | Front-ends (WebUI, desktop app, tray popup, TUI, IDE extension, voice channel)  | On (local daemon)                                     |
| S5  | **Input volume**            | Characters typed, dictated and pasted, words spoken, and input events (answers, approvals, comments) | Front-ends                                                                      | On (local daemon)                                     |
| S6  | **Estimated reading**       | Words of shown content the operator plausibly read                                                   | Front-ends: viewport and dwell; gaze records where eye tracking is enabled      | Off; viewport method opt-in, gaze method opt-in again |

### S1: Response latency

An **operator item** is anything that waits on the operator's decision: a
session whose [activity state](../Session-Activity-States.md#states) is
`waiting_on_operator` (an open question, permission prompt, menu or login
request, or a finished turn with no self-resuming work), a spec or plan
awaiting approval, an approval request
([Interactive-Login-Requests.md](../Interactive-Login-Requests.md#approval-requests-and-session-capabilities-apr-areq1apr-areq5)),
and a provisional issue awaiting a decision. These are the kinds the inbox
and the balance already count as
[waiting on the operator](Balance-Model.md#backlog-supply-b); as a metric
label they are `question`, `turn_end`, `permission`, `login`, `approval`,
`feedback`, `budget`, `spec_review`, `plan_review`, `initiative` and
`issue_decision`.

The wall-clock latency is exactly the fleet summary's
[operator response latency](Fleet-Summary.md#operator-response-latency) (one
definition, served by its read G6): an inbox item's `enteredAt` to its exit
with the cause `answered`. This document adds the item kinds outside the
inbox (specs, plans, initiatives, issues), the responder, and the present
latency.

- **Start**: the item's `state_since` when it entered `waiting_on_operator`,
  or the creation time of the request or review.
- **End**: the operator's response: an answer, approval, rejection, message
  to the session, dismissal, or an explicit "later" (snooze, which ends the
  measurement with `kind=snoozed` and starts a new one when the snooze ends).
- **Not counted as the operator's**: items answered by the fleet manager or by
  an automatic answer
  ([Agent-Question-Automation.md → The answering timeline](../Agent-Question-Automation.md#the-answering-timeline)),
  items that resolve themselves (the session resumed on its own, the request
  expired). Each is recorded with its `responder`, so the share the manager
  absorbs is visible.
- **Present time.** Two latencies are kept. **Wall-clock latency** is end
  minus start. **Present latency** counts only the time the operator was
  [present](#presence), so a question asked at 02:00 and answered at 09:05,
  five minutes after the operator sat down, has a present latency of five
  minutes. The verdict reads present latency, so sleep and days off do not
  read as being overwhelmed; the [losses](Fleet-Summary.md#losses) read
  wall-clock time, because the session waited either way.
- The **target** is `fleet.balance.operator.target-response` (default
  `15m`, a guess to be calibrated): the present latency at which a session's
  wait no longer pays for itself, because its prompt cache has gone cold
  ([Inbox-Prioritization.md → Cache Warmth](../Inbox-Prioritization.md#cache-warmth)).
  The same measure drives the Manager's self-adjusting autonomy
  ([FM-AREQ30](../Manager-Agent.md#fm-areq30-self-adjusting-manager-autonomy-driven-by-operator-response-time-and-concurrent-session-count)),
  which reads the latencies defined here and does not keep its own.

This is the "input wait" of
[Session-Analytics.md → Agent wait time](../Session-Analytics.md#agent-wait-time),
seen from the operator's side: that metric sums a session's input waits, this
one measures each wait and attributes it to the person who ended it.

### S2: Waiting on the operator

The number of sessions and items waiting now, by kind; the age of the oldest
in present time; and, as a counter, the session-seconds spent waiting, which
is the integral of the waiting sessions over time. The balance snapshot's
`waiting_on_operator` counts are this signal's current value.

### S3: Handling time

A front-end reports `opened` when an operator item is shown in its own view
(the inbox item, the session's question, the review), with the item's id.
The handling time is the operator's **active** time (below) between the first
`opened` and the response, so an item left open in a background tab while
the operator worked elsewhere is not counted as handled. An item answered
from a surface that reports nothing (a chat message through a
[messaging adapter](../Agent-Messaging-and-Presence-Adapters.md), an email
reply) gets the median handling time of its channel, or the prior `60s`.

Handling time is what one answer costs the operator; latency is how long the
session waited. A long latency with a short handling time means the operator
was busy elsewhere; a long handling time means the questions are hard.

### S4: Time in surfaces

Each front-end counts **active seconds** per surface. A second is active when
the surface's window is focused and visible, and the operator gave input
(key, pointer, scroll, touch, speech) within the last
`operator_signals.idle-after` (default `60s`), or a gaze record of the
surface's content was produced in that second. The surfaces are a closed set:

| `surface`  | What it covers                                                                      |
| ---------- | ----------------------------------------------------------------------------------- |
| `inbox`    | The inbox and its next-item navigation                                              |
| `session`  | A session's conversation, terminal and timeline                                     |
| `review`   | Task details review: diffs, the review sidebar, requirements and specs tabs         |
| `spec`     | Reading or editing a spec or plan outside a review                                  |
| `manager`  | Conversations with a manager                                                        |
| `fleet`    | The fleet pulse, the fleet dialog, the tray popup, the capacity and economics pages |
| `launcher` | The launcher and new-task entry                                                     |
| `settings` | Settings, accounts, account limits                                                  |
| `voice`    | A voice channel conversation (counted as spoken or listened time)                   |
| `other`    | Any other Agent Harbor view                                                         |

The front-end is the `front_end` label: `webui`, `desktop`, `tray`, `tui`,
`ide`, `voice`. Time in a surface attributed to one session (its
conversation, its review, its question) is also counted against that session,
which is how [`attention_per_session`](Balance-Model.md#operator-supply-o) is
measured.

### S5: Input volume

Counts, never content: characters entered into Agent Harbor inputs by `mode`
(`typed`, `dictated`, `pasted`, because pasting a log is not the same effort
as writing a paragraph), words spoken to a voice channel, and input events by
`action` (`answer`, `approve`, `reject`, `message`, `review_comment`,
`interrupt`, `dismiss`, `remedy_accept`, `other`). The text itself is the
session's, governed by the session's own retention; this signal never copies
it.

### S6: Estimated reading

An estimate of the words the operator read, by method:

- **`viewport`** (any front-end, opt-in): for each block of text (a message,
  a diff hunk, a spec section) that was in the viewport of an active surface,
  `min(words(block), visible_seconds × reading_cap / 60)`, summed. The cap
  `operator_signals.reading.cap-wpm` (default `300`) is a fixed ceiling, so a
  page scrolled past quickly does not count as read; it is not a measurement
  of the operator's reading speed.
- **`gaze`** (where eye tracking is enabled, opt-in again): for each
  [gaze record](../Eye-Tracking.md#the-gaze-record) whose object is text,
  `min(words(object), dwell_ms / 1000 × reading_cap / 60) × quality`, summed.
  It uses the record's `quality`, so a webcam's estimate counts less than a
  dedicated tracker's. This is a second consumer of gaze records, an amendment
  (approved by the operator, 2026-11-25) to [Eye-Tracking.md](../Eye-Tracking.md#reading-estimate-statusapproved):
  the records are reduced to word counts inside the front-end, and no
  reference, label or timing leaves it.

The estimate is coarse by design: it answers "is the operator reading a
little or a lot of what the fleet produces?", and it is what the remedies
watch fall when policies replace questions. It never enters the balance's
numbers (below), only the drill-down and the metrics.

## Presence

The operator is **present** while any of their front-ends reported an active
second within `operator_signals.presence-idle` (default `5m`), or they
responded to an operator item from any channel within it. Without attention
signals, presence is inferred from responses alone. Presence history, by hour
of the week over `fleet.balance.footprint-window`, gives the probability that
the operator is present in each hour of the coming horizon. Quiet hours set in
[Notification-Routing.md](../Notification-Routing.md) count as absent.
Absences of two hours or more are **away windows**, in which unused compute
and inference are measured and away-hours work runs
([Away-Hours.md](Away-Hours.md#away-windows), proposed 2026-11-25).

## The verdict

Like the per-resource signals of [Fleet-Capacity.md](../Fleet-Capacity.md),
the operator signals produce one verdict, evaluated every sample interval:

| Verdict       | Holds when                                                                                                                                                                                                                         |
| ------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `unknown`     | No operator item has been answered in `fleet.balance.footprint-window` and no attention signal is reported (a new installation)                                                                                                    |
| `away`        | The operator is not present                                                                                                                                                                                                        |
| `overwhelmed` | Present, and either the median present latency of the last 2 h (at least 3 responses) exceeds the target, or the oldest waiting item's present age exceeds twice the target and the waiting count grew over `fleet.balance.window` |
| `room`        | Present, the median present latency is at most half the target, and no item's present age exceeds the target                                                                                                                       |
| `ok`          | Otherwise                                                                                                                                                                                                                          |

The verdict caps the operator supply when `overwhelmed`
([Balance-Model.md → Operator supply](Balance-Model.md#operator-supply-o)), and
selects the headline wording while `away` ("Limited by you, away until
09:00"). An operator deficit is raised as a condition only while the verdict
is `ok` or `overwhelmed`: the history records the hours the operator bound
while away, and no notification wakes them about it.

## Privacy and consent

The attention signals (S3 to S6) describe a person. They follow these rules,
which no workspace or org setting can widen:

1. **Local by default.** Front-ends report attention signals only to the
   local daemon of the operator's own machine, over its loopback API, as
   per-minute aggregates by surface. The daemon keeps them for
   `operator_signals.retention` (default 90 days) and exposes them on its own
   metrics surfaces ([Fleet-Observability.md §5.1](../Fleet-Observability.md#51-where-metrics-are-read)),
   which are loopback-only unless the operator configures otherwise.
2. **The balance gets two numbers.** For the operator supply, the daemon
   sends its hub two derived values per sample: the operator's attention per
   session-hour and attention available per hour, rounded to the minute. Not
   the surfaces, inputs or reading, and not when the operator was present. An
   operator who turns this off (`operator_signals.share-derived = false`)
   leaves the hub to compute the supply from S1 and S2 and the priors.
3. **Sharing more is the operator's own choice.**
   `operator_signals.share = "hub"` sends the per-surface aggregates to the
   hub, where only the operator themselves can read them. It is a user-scope
   setting: a workspace, org or repository configuration cannot set it, and a
   hub admin cannot read another person's attention signals. Exporting them
   over OTLP happens only from the operator's own daemon's exporter.
4. **Reading estimates are opt-in.** `operator_signals.reading.viewport` and
   `operator_signals.reading.gaze` are off by default. The gaze method also
   needs eye tracking enabled under its own consent
   ([Eye-Tracking.md → Privacy and Consent](../Eye-Tracking.md#privacy-and-consent)),
   and stops with it.
5. **Never content, never coordinates.** No attention signal carries text the
   operator typed or read, a session id in a metric label, a screen
   coordinate, or a gaze record.
6. **Visible and stoppable.** The settings page lists what is collected,
   where it is kept and whether it is shared, with one control that stops
   S3 to S6 at once. Stopping deletes nothing; a second control deletes the
   daemon's store.
7. **Response latency is workspace data.** S1 and S2 are derived from session
   states and inbox items the server already keeps for the workspace. In a
   team they are aggregated over the people who answer; a per-person latency
   is shown to that person only.

## Configuration

```toml
[fleet.balance.operator]
target-response = "15m"            # present latency the verdict compares against (guess)
attention-per-present-hour = "40m" # prior for attention available while present
attention-per-session-hour = "3m"  # prior for operator attention one session needs
min-observed-hours = 10            # present hours before measured values replace the priors

[operator_signals]                 # user scope only
collect = true                     # S3 to S6 on the local daemon
share-derived = true               # the two derived numbers reach the hub
share = "local"                    # "local" | "hub"
idle-after = "60s"
presence-idle = "5m"
retention = "90d"

[operator_signals.reading]
viewport = false
gaze = false
cap-wpm = 300
```

The operator kept these guesses as the defaults (2026-11-25: "Keep the
guesses (Recommended)"); `min-observed-hours` replaces them with measured
values.

## Testing Strategy

- **Latency.** A scripted session asks a question at a test clock time, the
  operator answers 7 minutes later, with 4 minutes of absence between: one
  wall-clock observation of 420 s and one present observation of 180 s.
  An item answered by the manager records `responder=manager` and no
  operator latency.
- **Verdict.** Table-driven over synthetic latencies, ages and presence,
  covering every boundary and the 3-response minimum.
- **Handling and surfaces.** A front-end test harness reports opened, active
  and idle seconds; a background tab adds no handling time.
- **Privacy.** With default settings the hub receives exactly the two
  derived numbers; with `share-derived = false`, none; a workspace-scope
  `operator_signals.share` is rejected by the configuration loader; no
  exported metric carries a session id or text.
- **Reading.** A fixture page scrolled through at a known speed yields the
  capped estimate; with gaze records of known quality the estimate scales
  by it; with eye tracking stopped, the gaze method reports nothing.
