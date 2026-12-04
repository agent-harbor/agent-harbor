---
status: Approved
last_updated: 2026-11-26
---

<!-- cspell:ignore spendind -- the operator's verbatim quote keeps its typo -->

# Away Hours

> **Status:** ✓ Approved by the operator 2026-11-26, "Yes, approve both" (with
> [FBAL-AREQ16](Fleet-Balance.md#fbal-areq16-throughput-grows-until-the-operator-binds-and-the-reasonable-remedies-are-exhausted)).
> Proposed 2026-11-25. Nothing here is implemented. Serves
> [FBAL-AREQ15](Fleet-Balance.md#fbal-areq15-capacity-unused-while-the-operator-is-away-is-remedied-by-a-policy-the-manager-sets-up).
> Part of the [Fleet Balance](Fleet-Balance.md) suite. Record, lifecycle,
> autonomy and spend rules: [Remedies.md](Remedies.md). Presence and the
> operator verdict: [Operator-Capacity.md](Operator-Capacity.md). The guide
> the manager follows:
> [`ah-lib/guides/Away-Hours-Work.md`](../../ah-lib/guides/Away-Hours-Work.md).

## Summary

While the operator sleeps, travels or works on something else, sessions that
need them wait, and the compute and inference they would have used sit idle.
Work that needs no operator can run in those hours: fixing issues already
filed, and hunting for more. This document specifies three things:

1. **The evidence**, `away-capacity-unused`: how much compute and inference
   went unused during the operator's away windows over the last week. It is a
   measurement only. It does not ask whether any policy exists, so any policy
   that puts the capacity to use, whether the manager built it or it ships
   with Agent Harbor, makes the evidence disappear. While it holds, the
   unused compute and inference are what the fleet summary lists as going
   to waste ([§ Going to waste](#going-to-waste), _amended 2026-11-26_).
2. **The remedy**, `operator.away_work`: offered while the evidence holds. Its
   action is to ask the fleet manager to set up away-hours work for this
   fleet. It sends the manager a request carrying the evidence and a pointer
   to the guide.
3. **The away condition**, `fleet.away_spare`: an alert raised while the
   operator is away and capacity is spare. Policies react to it, and it ends
   when the operator returns. It is the main building block the manager uses.
   Scheduled tasks and its own behavior file are the others.

The remedy never prescribes the solution. The manager reads the fleet, the
projects and the history, asks the operator what it cannot infer, and builds
whatever works. The remedy then measures only whether the capacity is still
unused.

The operator, 2026-11-25 (verbatim, typos included):

<!-- cspell:disable -->
<!-- markdownlint-disable MD028 -- consecutive verbatim operator quotes -->

> One of the possible remedies could be "set up activities while you are
> away". This is applicable if any of the other factors have been
> underutilized during the hours the operator is not active. The simplest
> activity that can be ramped up during such hours are fixing already filed
> issues and hunting for more issues

> You can send a sub-agent to figure out how this functionality fits into the
> larger design of agent harbor. Agent harbor can react to alerts (it can
> start agentic sessions based on them) and it can execute scheduled tasks.
> This looks more like an alert to me (the operator is detected inactive and
> we have space capacity). The remedy is proposed when no such policies
> exists. Perhaps the remedy should be proposed when there is evidence of
> inefficiency and the manager agent should be given a guide how to set up
> this sort of policies in agent harbor while taking into account the
> specifics of the user fleet/projects/history/etc. The idea here is that the
> manager may come up with some kind of custom solution potentially and as
> long as this works, the remedy won't be suggested again (because it
> measures only the evidence of underutilization). Does this make sense?

<!-- markdownlint-enable MD028 -->
<!-- cspell:enable -->

## Away windows

The operator is **away** while the
[operator verdict](Operator-Capacity.md#the-verdict) is `away`: no front-end
reported an active second, and no operator item was answered, within
`operator_signals.presence-idle` (default `5m`), or the time is within the
operator's quiet hours ([Operator-Capacity.md → Presence](Operator-Capacity.md#presence)).
Short absences are not away hours. An **away window** is a maximal stretch of
`away` verdicts that lasts at least `fleet.balance.away.min-window` (default
`2h`), and a stretch inside quiet hours counts whatever its length. A window
starts at the last presence plus `presence-idle` and ends at the next
presence.

- **Who computes it.** The hub, which computes the verdict. Its presence is
  the one the verdict already uses: responses to operator items, quiet hours,
  and, where the operator's daemon shares them, its attention signals. It
  takes nothing new from the operator's machine
  ([Operator-Capacity.md → Privacy](Operator-Capacity.md#privacy-and-consent)).
  With responses alone, an operator who reads without answering looks away,
  so quiet hours are the most reliable statement of the hours they do not
  work, and the guide asks the manager to propose them.
- **Several people.** When several people answer a workspace's items, the
  fleet is away only while all of them are away.
- **Unknown.** While the verdict is `unknown`, no time is away time.

## The evidence: `away-capacity-unused`

### Per sample

At every balance sample (`fleet.balance.sample-interval`, default 5 minutes)
that falls in an away window, the hub computes, for the fleet total
([Balance-Model.md → Snapshot additions](Balance-Model.md#snapshot-additions),
`total`):

```text
S       = spare compute: Σ spare_sessions over the online executors, from
          their measured busy cores and memory (Balance-Model.md → Compute
          supply); the history sample's `spare_compute`
W       = running_work: sessions working, not waiting on the operator
C       = compute supply, sustainable sessions (W + S)
I_away  = inference supply that the operator's own hours do not need (below)

P       = peak_sessions: the most sessions the fleet ran at once over the
          span (the highest `running` of any sample, present or away:
          sessions on executors, working or waiting)
C'      = min(C, P)                     compute the fleet has shown it uses
I'      = min(I_away, P)                inference likewise

U_C     = min(S, max(0, P − W))         compute unused
U_I     = max(0, I' − W)                inference unused
U       = min(U_C, U_I)                 sessions that could have run on both
```

- **Capped at the observed peak** (_amended 2026-11-25_, the operator:
  "Cap + per night"). A supply the fleet has never used at once is not reported
  as unused: `C` and `I_away` count at most `P`, the fleet's observed peak
  concurrency over the span, and the spare at most what `P` leaves beside
  the sessions working. A fleet sized for 40 sessions that has
  never run more than 20 reports what 20 would have added, not 40.
- **Compute is measured CPU** (_amended 2026-11-26_, the operator: "we
  measure CPU usage on executors, not session slots. I thought this is
  already well explained in the economic model"). `U_C` is the spare the
  executors' measured CPU (and memory) leaves, as the balance's compute
  supply defines it; this document defines no compute measure of its own. A
  session waiting on the operator uses almost no CPU, so its executor's idle
  cores are already in `S`; it is not subtracted again. Compute and
  inference both count against `W`.
- `U_I` is quota no working session burned, so it counts against `W`. A
  waiting session burns nothing.
- `U` is the work the fleet could have added without other changes. It is
  the remedy's headline. `U_C` and `U_I` are reported apart, because the
  operator's rule is that any of the other factors being underutilized
  qualifies: compute idle while inference is spent can still run
  compute-only work such as long test matrices, fuzzing and mutation
  testing.
- Backlog is not a factor of the evidence. Ready work that waited through the
  night is reported beside it (`ready_waited`), because away-hours work may
  create the ready work it needs (hunting).
- A sample is excluded, and counted as `unknown` time, when `C` or `I_away`
  is unknown ([Balance-Model.md → Binding resource and state](Balance-Model.md#binding-resource-and-state)).
  Executors that are offline contribute nothing to `C`, so a laptop that
  sleeps at night is not unused capacity.

### Inference the operator's hours do not need

The balance's `I` spreads each window's remaining quota over the horizon. At
night that would count tomorrow's quota as spare, and away-hours work that
drains a weekly window leaves the operator short the next afternoon. When
quota cannot be replaced, that only moves the spending around. So, while
inference acquisition is **capped**
([Inference-Remedies.md → Acquisition open or capped](Inference-Remedies.md#acquisition-open-or-capped)),
the evidence and the away condition use `I_away`, which reserves for the
operator's forecast present hours what those hours have used before:

```text
for each account a in rotation, each limit window w of a:
  remaining_w = 1 − used_w
  reserve_w   = 0                                            if w resets before the window ends
              = burn_present_w × Σ p_present(h) for h from now to w's reset   otherwise
  sessions_w  = max(0, remaining_w − reserve_w) / (burn_per_session_w × min(H, resets_in_w))
I_away_a = min(max_concurrent_per_account, min over w of sessions_w)
I_away   = Σ over accounts of I_away_a
```

- `burn_present_w` is the median fraction of window `w` the account used per
  present hour over `fleet.balance.footprint-window`; without observations it
  is `burn_per_session_w` times the median sessions per present hour.
- `p_present(h)` is the presence forecast
  ([Operator-Capacity.md → Presence](Operator-Capacity.md#presence)). The
  window ends at the end of quiet hours when they apply, and otherwise at the
  first hour whose `p_present` reaches `0.5`.
- Quota that resets before the operator returns is reserved for nobody. It is
  the perishable surplus of
  [Balance-Model.md → Perishable surplus](Balance-Model.md#perishable-surplus),
  reported as `perishable_session_hours`.

_Amended 2026-11-25 (✓ approved by the operator 2026-11-26, "Yes, approve both",
[FBAL-AREQ16](Fleet-Balance.md#fbal-areq16-throughput-grows-until-the-operator-binds-and-the-reasonable-remedies-are-exhausted)):_
the operator: "You may be right that spending subscriptions during the
offline hours of the operators may just move the spendind around, but when
looked through the lens of the ultimate objective, the operators can just
obtain more subscriptions (unless they have set a hard budget/limit on that
in their workspace policy I guess)". So the reserve applies only while
acquisition is capped. While it is **open**, `reserve_w = 0` for every
window and `I_away = I`: quota the away hours leave unused counts in full,
and if away work would leave the operator short the next day, the answer is
more inference, not idle nights. The remedy then carries that alternative
([§ The remedy](#the-remedy-operatoraway_work)): its `detail` gains
`inference_shortfall`, the session-hours the operator's forecast present
hours would lack in the coming week if the away work used `unused_inference`,
and when it is above zero the request to the manager says so and asks it to
weigh recommending more subscriptions
([Inference-Remedies.md → Buying capacity](Inference-Remedies.md#57-buying-capacity))
beside rationing the quota held. `away_evidence` also carries
`inference_acquisition` (`open` or `capped`) and, while capped, the reason.

### Over the span

The evidence sums the samples over the **span** `fleet.balance.away.span`
(default `7d`, the operator's activity span of
[Fleet-Summary.md → The dialog](Fleet-Summary.md#the-dialog)):

| Quantity                   | Definition                                                                  |
| -------------------------- | --------------------------------------------------------------------------- |
| `away_hours`               | Hours in away windows                                                       |
| `away_nights`              | Away windows (runs of away hours) in the span: the remedy's "a night"       |
| `peak_sessions`            | `P`, the fleet's observed peak concurrency over the span                    |
| `capacity_compute`         | Σ `C'` × Δt over away samples, in session-hours                             |
| `capacity_inference`       | Σ `I'` × Δt                                                                 |
| `capacity_combined`        | Σ `min(C', I')` × Δt                                                        |
| `unused_compute`           | Σ `U_C` × Δt                                                                |
| `unused_inference`         | Σ `U_I` × Δt                                                                |
| `unused_combined`          | Σ `U` × Δt                                                                  |
| `share_<r>`                | `unused_<r> / capacity_<r>` for `r` in compute, inference, combined         |
| `worked`                   | Session-hours run during away windows, by origin (below)                    |
| `ready_waited`             | Ready-work item-hours that waited during away windows (milestones, issues)  |
| `perishable_session_hours` | Quota session-hours that reset unused during away windows (`quota_expired`) |

`worked` is split by the origin of the session's task: `trigger_binding`,
`scheduled_task`, `manager`, `remedy` (a dreaming session a remedy
started; _amended 2026-11-26_: no remedy starts a hunting campaign, which
counts under the trigger that started it) and `operator` (work the operator started before
leaving). It is how the operator sees which policy uses the capacity.

### Raised and cleared

The hub evaluates the evidence once an hour. The condition
`away-capacity-unused`, keyed `balance:away-capacity-unused`, **holds** when
all of these are true:

1. **Presence is known**: the span has at least
   `fleet.balance.operator.min-observed-hours` (default 10) present hours, and
   at least `fleet.balance.away.min-away-hours` (default `14`, per 7 days,
   scaled to the span) away hours.
2. **Enough is unused**: for compute or for inference, `unused_<r>` is at
   least `fleet.balance.away.min-unused` (default `10` session-hours per 7
   days, scaled to the span) and `share_<r>` is at least
   `fleet.balance.away.raise-share` (default `0.5`).

It **clears** when, for both compute and inference, `share_<r>` is below
`fleet.balance.away.clear-share` (default `0.3`) or `unused_<r>` is below half
of `min-unused`. The gap between the two shares keeps it from flapping. The
defaults are guesses to calibrate, like those of
[Operator-Capacity.md → Configuration](Operator-Capacity.md#configuration).

**Policies are not consulted.** Nothing in the condition asks whether a
trigger binding, a scheduled task, a behavior file or anything else exists.
A policy that works raises `W` and `R` in the away windows, the shares fall,
and the condition clears. A policy that exists and does not work leaves it
standing. That is the operator's rule: "as long as this works, the remedy
won't be suggested again".

## The remedy: `operator.away_work`

| Field         | Value                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| ------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `kind`        | `operator`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| `action`      | `operator.away_work`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| `pool`        | `any` (the evidence is fleet-wide; per-pool compute is in the detail)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| `condition`   | `balance:away-capacity-unused`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| Generated     | While the condition holds, one open remedy at a time                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| Autonomy      | Highest `execute`, default `prepare` (_amended 2026-12-01, ☐ proposed_): at `prepare` Agent Harbor prepares the request and a person sends it. With `fleet.balance.remedies.operator.away_work.autonomy = "execute"`, the fleet manager sends it itself when the remedy is offered                                                                                                                                                                                                                                                                                                                                                                                                            |
| Options       | One. `effect_sessions` is the mean `U` over the span's away hours; `time_to_effect` is the time to the next forecast away window; no `price`. `detail` is the evidence (below)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| `summary`     | "Use the hours you're away by asking the manager to plan for them (about 60 session-hours a night)" (_amended 2026-11-25_, "per night": `unused_combined / away_nights`, "about" and rounded, whole under 10, else to the nearest 5; amended 2026-11-25 to the parenthesis, like the other remedies' "(about 6 more sessions)", so the line fits one line). The figure is the work the away hours could add on both resources. _Amended 2026-11-26:_ when the combined figure is under `min-unused`, the line has no figure ("Use the hours you're away by asking the manager to plan for them"); what each resource lost is on its [Going to waste](#going-to-waste) line, not repeated here |
| `runs_inline` | `true`: it costs no money, and the decisions come later, in the conversation                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                  |
| `href`        | Before acceptance `/` (the new-conversation page); once accepted `/c/<conversation id>`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       |

The outcome phrase, "Use the hours you're away", is this action's own: it is
an `operator` remedy, but what it buys is the away hours, not a less needed
operator ([Remedies.md → The summary line](Remedies.md#the-summary-line)).

**`detail`** carries the span's numbers as `away_evidence`:

```json
{
  "span": { "from": "2026-11-18T12:00:00Z", "to": "2026-11-25T12:00:00Z" },
  "away_hours": 71.5,
  "away_nights": 7,
  "peak_sessions": 22,
  "capacity": { "compute": 402.0, "inference": 188.0, "combined": 176.0 },
  "unused": { "compute": 331.0, "inference": 121.0, "combined": 41.0 },
  "share": { "compute": 0.82, "inference": 0.64, "combined": 0.23 },
  "worked": {
    "trigger_binding": 0,
    "scheduled_task": 0,
    "manager": 3.5,
    "remedy": 0,
    "operator": 60.0
  },
  "ready_waited": { "milestones": 88.0, "issues": 140.0 },
  "perishable_session_hours": 12.0,
  "pools": [
    { "pool": "any", "label": "Any", "unused_compute": 290.0 },
    { "pool": "macos-arm64", "label": "macOS", "unused_compute": 41.0 }
  ],
  "windows": [
    {
      "from": "2026-11-24T22:10:00Z",
      "to": "2026-11-25T07:40:00Z",
      "quiet_hours": true,
      "unused_combined": 6.5
    }
  ]
}
```

### Going to waste

_Amended 2026-11-26._ The operator (verbatim): "well, what truly was wasted
was the CPU capacity for example. The things that triggered the suggestion
of the remedy in the first place."

So the capacity the away hours leave unused is **waste**, named by the
resource that went unused, not by the remedy. While the evidence holds, each
resource whose unused share raises it (its `unused_<r>` at least `min-unused`
and its `share_<r>` at least `raise-share`, the rule of
[§ Raised and cleared](#raised-and-cleared)) is one entry of the fleet
summary's **Going to waste** list
([Fleet-Summary.md → The dialog](Fleet-Summary.md#the-dialog)), per night
and capped by the observed peak, rounded like the remedy's figure:

| Resource  | Line                                                                        | Figure                           |
| --------- | --------------------------------------------------------------------------- | -------------------------------- |
| Compute   | "Machine capacity unused while you're away, about 45 session-hours a night" | `unused_compute / away_nights`   |
| Inference | "Inference quota unused while you're away, about 15 session-hours a night"  | `unused_inference / away_nights` |

- **What each line says.** The remedy says what to do ("plan for them");
  a waste line says what was lost, for one resource. Compute is the
  executors' measured spare CPU ([§ Per sample](#per-sample)); inference is
  quota no working session burned. The remedy's figure, when it has one,
  is the work the hours could add on both at once, so it is never one of
  these numbers restated.
- **Where it comes from.** The balance snapshot carries the entries as
  `away_waste` (`away_nights`, and `compute` and `inference` per night,
  `null` for a resource that does not raise the evidence), present only
  while the evidence holds
  ([Balance-Model.md → Snapshot additions](Balance-Model.md#snapshot-additions)).
  A presentation computes nothing of its own: it rounds and words them.
- **Order.** The away entries come after the
  [perishable surplus](Balance-Model.md#perishable-surplus): quota resetting
  unused, then rented machines idling, then machine capacity, then
  inference quota. Perishable quota is lost within the day and can still
  be saved, and an idle rented machine costs money now; the away entries
  are a weekly measure whose remedy is already listed above them. The tray
  popup shows the list's first line, so it shows an away entry only when
  nothing is perishable.
- **When it goes.** The entries leave the list when the evidence clears, so
  a policy that uses the away hours empties it with no other change, the
  same way it stops the remedy.
- **Not the per-account quota line.** The perishable quota line
  ("team-pool-b's quota resets in 20h, …") looks ahead: what one account
  will lose at its next reset. The inference line looks back over the
  away nights of the span. Both can show at once.

### The action: a request to the fleet manager

Accepting the remedy (`POST /api/v1/fleet/remedies/{id}/accept`, the
remedy's line in any presentation, or `ah fleet remedy accept`) makes the
server open a **Manager conversation** for the fleet manager through the
conversation store, as the remedy's principal:

- `origin: "event"`, `originEvent: { "kind": "remedy", "title": <the summary>, "url": null, "at": <acceptance time> }`,
  so the home page shows it as a conversation started by an event
  ([API.md → Manager Conversations](../REST-Service/API.md#manager-conversations));
- a first turn of author `system`, rendered by the server, which states the
  evidence in sentences and the request:

  ```text
  While you were away over the last 7 days (71.5 h), the fleet left 41
  session-hours unused that it could have run, and 331 session-hours of
  compute; 12 session-hours of quota reset unused. Ready work waited:
  140 issue-hours.

  Fleet manager: set up away-hours work for this fleet. Follow
  .ah/ah-lib/guides/Away-Hours-Work.md. Ask the operator here what you
  cannot infer, propose the policy before anything starts, and report here
  when it is active. Evidence: remedy rem_01J…, `ah fleet away --span 7d`.
  ```

  While acquisition is open and `inference_shortfall` is above zero, the
  turn adds: "Using this quota at night would leave your own hours about
  _n_ session-hours short next week. Weigh recommending another
  subscription against holding quota back." (_amended 2026-11-25_)

- a link from the remedy to the conversation: the remedy's `evidence` gains
  the conversation id, and `href` becomes `/c/<id>`.

The new conversation wakes the fleet manager as an operator message does
([Manager-Agent.md → Triggers](../Manager-Agent.md#triggers)). What it builds
is its own judgement under the guide, which is the point: the guide lists the
building blocks and the questions, and invites solutions it does not name.

### Lifecycle

| Remedy status       | When                                                                                                                                                                                                                                                    |
| ------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `offered`           | The condition holds and the remedy ranks in the top offers                                                                                                                                                                                              |
| `accepted`          | The request is sent (the conversation exists)                                                                                                                                                                                                           |
| `in_progress`       | The manager works in the conversation                                                                                                                                                                                                                   |
| `waiting_on_person` | The conversation has an unanswered question to the operator, or a policy waits for the operator's approval to activate                                                                                                                                  |
| `done`              | The manager settles the conversation (`ah agent conversation settle`) with a policy active                                                                                                                                                              |
| `verified`          | In the span after `done` (`fleet.balance.remedies.operator.away_work.verify-window`, default `7d`, one span), presence is known and the away hours are at least `min-away-hours`, and for both compute and inference `share_<r>` is below `clear-share` |
| `unverified`        | It still holds when that window ends: the policy runs but does not use the capacity. The remedy is generated again, with the last policy named in its request                                                                                           |
| `inconclusive`      | The verify window ends with the condition's prerequisites unmet, or cleared only because `unused_<r>` fell below half of `min-unused`; the remedy can be offered again after the next span                                                              |
| `expired`           | The condition clears before acceptance: something already uses the capacity, or the operator's hours changed                                                                                                                                            |
| `dismissed`         | The operator dismisses it, or settles the conversation declining any away work                                                                                                                                                                          |

Verification asks for a fall in the share, not for the condition to clear:
fewer away hours shrink `unused_<r>`, and lapsed presence data ends the
condition, with no policy doing anything. Neither is evidence that the policy
uses the capacity.
☐ Not implemented: [FBAL-M7](../../milestones/2026-11-18-Fleet-Balance-Feed.milestones.org).

Dismissal snoozes the action for `fleet.balance.remedies.operator.away_work.snooze`
(default `7d`, one span, instead of the 24 hours of
[Remedies.md → Delivery](Remedies.md#delivery)), because the evidence is a
weekly measure. "Don't suggest this again" records the standing rule, and the
manager records the operator's reasons in its behavior file. Nothing else
stops the remedy: it is not suppressed because a policy exists, only because
the capacity is used.

**Ranking.** Free with a decision
([Remedies.md → Ranking](Remedies.md#ranking)). It needs a few minutes of the
operator's time in the conversation, so while the operator binds it ranks
after the remedies that need none. `perishable_session_hours` above zero ranks
it as perishable. While it is open the fleet is not
[near the practical limit](Remedies.md#near-the-practical-limit)
(_amended 2026-11-25_): at `remedies-left` it is listed first under "What's
left before the practical limit", because it asks for no more of the
operator than the few minutes of the conversation.

**Delivery.** A free remedy: the WebUI inbox only, unless routed elsewhere,
and never a notification that wakes the operator while they are away.

## The away condition: `fleet.away_spare`

The operator's reading, "This looks more like an alert to me (the operator is
detected inactive and we have space capacity)", is this condition. It is live
where the evidence is retrospective: it holds now, while the operator is away
and capacity is spare, and it is what a policy reacts to.

### Detection

The hub's balance evaluator raises it at a sample when all hold:

1. The operator verdict has been `away` for at least
   `fleet.balance.away.settle` (default `30m`), or the time is in quiet hours.
2. The window is expected to last: quiet hours continue for at least
   `fleet.balance.away.min-remaining` (default `1h`), or `p_present` stays
   below `0.3` for that long.
3. The spare now, `S` and `max(0, I_away − W)` without the peak cap, has
   been at least `fleet.balance.away.min-spare-sessions` (default `1`) on
   both (or on `S` alone, for compute-only policies, see
   `spare.compute_sessions`) for `fleet.balance.window` (default 30
   minutes). The peak cap belongs to the evidence, which reports what went
   unused; the condition asks what can run now, so a new fleet with no
   history, or away work growing past an earlier peak, still meets it
   (☐ Proposed 2026-11-30).

It clears with a reason:

| `clear_reason`      | When                                                                                                                                                               |
| ------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `operator_returned` | The verdict has not been `away` for `fleet.balance.away.return-confirm` (default `10m`) outside quiet hours. A response inside quiet hours does not end the window |
| `capacity_gone`     | The spare now is 0 for `fleet.balance.window`, with no away work running (executors went offline, quota ran out)                                                   |
| `disabled`          | `fleet.balance.away.enabled` turned false                                                                                                                          |

Away work that takes all the spare capacity does not clear the condition: using
the capacity is what it is for, so it holds, and a level-triggered binding's
campaign keeps running until the operator returns, the capacity is gone or the
policy is disabled (☐ Proposed 2026-11-30).

### Rate limits

- **One window, one identity.** Each away window gets an `away_window_id`
  (`away_<ulid>`). The condition is level-triggered and keyed
  `fleet:away-spare`, so its notification is updated in place and retracted
  on clear ([Notification-Routing.md → Level-triggered notifications](../Notification-Routing.md#level-triggered-condition-mirrored-notifications)).
- **Updates** are published at most once per `fleet.balance.away.update-interval`
  (default `30m`), and only when the spare sessions changed by at least one
  or the perishable quota changed.
- **Restarts.** After a clear for `capacity_gone`, the
  condition may start again in the same window no sooner than
  `fleet.balance.away.restart-after` (default `1h`) and at most
  `fleet.balance.away.max-starts-per-window` (default `3`) times.
- **Durable state.** The hub stores the condition's state (the open window's
  id and start, its starts and last clear, and whether its morning report was
  started) before it publishes the event that changes it. After a restart it
  resumes an open window under the same id, publishes no new `started` for it,
  and keeps its counts (☐ Proposed 2026-11-30).
- **Never a page.** It reaches no person's routes. It wakes the fleet
  manager and feeds trigger bindings only.

### Payload

`fleet.away_spare` (schema `fleet-away-spare.v1`):

```json
{
  "condition": "fleet.away_spare",
  "state": "started",
  "away_window_id": "away_01JDA…",
  "at": "2026-11-24T22:50:00Z",
  "since": "2026-11-24T22:15:00Z",
  "quiet_hours": true,
  "expected_return": "2026-11-25T07:30:00Z",
  "return_basis": "quiet_hours",
  "spare": {
    "sessions": 6,
    "compute_sessions": 14,
    "inference_sessions": 6,
    "pools": [
      { "pool": "any", "label": "Any", "compute_sessions": 12 },
      { "pool": "macos-arm64", "label": "macOS", "compute_sessions": 2 }
    ],
    "accounts": [
      {
        "account": "acc_01H…",
        "spare_sessions": 4,
        "window": "rolling_5h",
        "resets_at": "2026-11-25T01:00:00Z",
        "perishable": true
      }
    ]
  },
  "perishable_session_hours": 9.5,
  "ready_work": {
    "milestones": 3,
    "issues": { "urgent": 0, "high": 2, "normal": 9 },
    "provisional_awaiting_test": 4
  },
  "away_work": { "sessions": 0, "by_origin": {} },
  "clear_reason": null
}
```

`state` is `started`, `updated` or `cleared`. `return_basis` is
`quiet_hours`, `forecast` or `unknown` (then `expected_return` is `null`).
`away_work` counts the sessions running in the window by origin, as `worked`
does.

### Delivery

- **The fleet manager** is woken on `started` and `cleared`, immediately, and
  receives `updated` batched with its routine events
  ([Manager-Agent.md → Triggers](../Manager-Agent.md#triggers)). A manager
  whose behavior file holds an away-hours policy acts on it.
- **Trigger bindings** receive it as an internal event: source
  `internal-event`, event `fleet.away_spare`
  ([Trigger-Bindings.md → Fleet conditions](../Trigger-Bindings.md#fleet-conditions-as-internal-events)).
  A level-triggered binding keeps one campaign running while it holds; a
  per-event binding starts one run per `started`.
- **Readers**: `GET /api/v1/fleet/away` returns the current state in the same
  shape (`state` is `active` or `inactive`), so a scheduled task can check it
  when it fires, and an `away` event on the fleet event stream carries each
  change.

### Stopping when the operator returns

**Away work** is every run started because the condition held: a trigger
binding's campaign or run on `fleet.away_spare`, a scheduled task or a
`schedule`-source binding that checked the away state, and the work the fleet
manager's behavior file started for the window. A schedule that runs whatever
the presence ([§ Scheduled tasks and the away condition](#scheduled-tasks-and-the-away-condition))
is not away work. Each away-work run records the window it started in, and
checks before it starts each further item (a session, an issue, a campaign
step) that the window is still open (`GET /api/v1/fleet/away` returns
`active` with the same `away_window_id`, or no `cleared` for it has arrived on the
event stream). On `cleared`, whatever the `clear_reason`, away work starts no
further item; running sessions then stop as follows (☐ Proposed 2026-12-02).

On `cleared` with `operator_returned` or `disabled`:

- away work stops starting work (above); each running
  session finishes the item it is on and stops at its next checkpoint, within
  `fleet.balance.away.drain` (default `30m`), after which it is paused with its
  state kept. The binding's `on-clear` (`drain`, the default; `pause` at once;
  or `continue` for work the operator wants to finish whatever the hour)
  chooses;
- every other away-work run (a per-event binding's run, a scheduled task)
  does the same, with the `on-clear` of its binding, or `drain` for a
  scheduled task;
- the fleet manager does the same for the work its behavior file started;
- nothing the away work produced waits on the operator ahead of the work they
  left: its review items enter the inbox at their own priority, after the
  items that were waiting before the window
  ([Inbox-Prioritization.md](../Inbox-Prioritization.md)).

### The morning report

When a window that ran away work ends with `operator_returned`, the fleet
manager starts one conversation (`origin: "event"`,
`originEvent.kind: "away-report"`, title "While you were away: 3 issues
fixed, 5 found"): the session-hours used and by which policy, the issues
fixed and the branches waiting for review, the issues filed (confirmed and
provisional), the quota spent and what is left, anything that stopped early
and why, and what waits on the operator, ranked. One per window, none when
no away work ran, settled once read. The guide says what a useful report
contains; the operator can redirect it to a channel or a digest.

## Scheduled tasks and the away condition

[Scheduled Tasks](../Scheduled-Tasks.md) fire at times; the away condition
fires on presence and capacity. They combine:

- An operator with regular hours gets the same result from a schedule (for
  example `0 23 * * 1-5` in their timezone, `Forbid` concurrency,
  misfire `skip`), and a schedule is easier to read and predict. The task's
  first step checks `GET /api/v1/fleet/away` and ends at once when the state
  is `inactive`, so an evening the operator works late costs one short run.
  A run that went on is away work, and stops as
  [§ Stopping when the operator returns](#stopping-when-the-operator-returns)
  says.
- A schedule is the right tool for work that must happen at a time whatever
  the presence: a nightly full test matrix, a weekly dreaming session
  ([Operator-Remedies.md → Dream](Operator-Remedies.md#3-dream)).
- A trigger binding with a `schedule` source and a filter on the away state
  is the same thing declared in one place
  ([Trigger-Bindings.md → Source adapters](../Trigger-Bindings.md#source-adapters)).

Whatever the mechanism, the evidence sees only whether capacity was used.

## Metrics

Rendered by the hub (a daemon without a server, for its machine), following
[Fleet-Observability.md §5.2](../Fleet-Observability.md#52-fleet-balance-and-operator-capacity-metrics):

| Metric                                       | Type      | Unit          | Labels                                                                          | HELP                                                                                         |
| -------------------------------------------- | --------- | ------------- | ------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------- |
| `ah_operator_away_seconds_total`             | counter   | seconds       | —                                                                               | Seconds in away windows.                                                                     |
| `ah_fleet_away_capacity_session_hours_total` | counter   | session-hours | `resource` (`compute`, `inference`, `combined`)                                 | Sustainable session-hours the resource offered during away windows (`I_away` for inference). |
| `ah_fleet_away_unused_session_hours_total`   | counter   | session-hours | `resource`                                                                      | Of those, session-hours no session used.                                                     |
| `ah_fleet_away_worked_session_hours_total`   | counter   | session-hours | `origin` (`trigger_binding`, `scheduled_task`, `manager`, `remedy`, `operator`) | Session-hours run during away windows, by the origin of the session's task.                  |
| `ah_fleet_away_unused_share`                 | gauge     | ratio         | `resource`                                                                      | Unused share over `fleet.balance.away.span`, as evaluated for `away-capacity-unused`.        |
| `ah_fleet_away_capacity_unused`              | gauge 0/1 | —             | —                                                                               | 1 while the `away-capacity-unused` evidence holds.                                           |
| `ah_fleet_away_spare`                        | gauge 0/1 | —             | —                                                                               | 1 while the `fleet.away_spare` condition holds.                                              |
| `ah_fleet_away_spare_sessions`               | gauge     | sessions      | `resource` (`compute`, `inference`, `combined`)                                 | Spare sustainable sessions now, while the operator is away; absent while present.            |

## REST and CLI

| Method | Path                                  | Purpose                                                                                      |
| ------ | ------------------------------------- | -------------------------------------------------------------------------------------------- |
| GET    | `/api/v1/fleet/away`                  | The away condition now (`fleet-away-spare.v1` with `state` `active` or `inactive`)           |
| GET    | `/api/v1/fleet/away/evidence?span=7d` | The evidence over a span, the `away_evidence` shape, with `holds` and the thresholds applied |

Visibility follows [Fleet-Capacity.md → Surfaces](../Fleet-Capacity.md#surfaces).
The CLI is `ah fleet away` ([CLI/fleet.md](../CLI/fleet.md#ah-fleet-away)).

## Configuration

```toml
[fleet.balance.away]
enabled = true
min-window = "2h"            # shortest absence that is an away window
span = "7d"                  # the evidence's span
min-away-hours = 14          # per 7 days, scaled to the span
min-unused = 10              # session-hours per 7 days, scaled to the span
raise-share = 0.5
clear-share = 0.3
settle = "30m"               # away this long before the condition starts
min-remaining = "1h"
min-spare-sessions = 1
return-confirm = "10m"
update-interval = "30m"
restart-after = "1h"
max-starts-per-window = 3
drain = "30m"

[fleet.balance.remedies.operator.away_work]
autonomy = "prepare"         # | "recommend" | "execute"
snooze = "7d"
verify-window = "7d"
```

`enabled = false` stops the condition and the evidence; a workspace cannot
turn it on for a user who turned it off, as with the other balance keys.

## Testing Strategy

- **Evidence.** A fixture balance history over 7 days with quiet hours from
  23:00 to 07:00 and idle executors at night holds the condition with the
  documented numbers. Adding a trigger binding that runs work in those hours
  clears it within the span, with no other change. Adding a binding that runs
  nothing leaves it holding.
- **Peak cap and per night** (`webui/shared/src/__tests__/away-capacity.test.ts`).
  A fleet whose peak is 6 sessions counts a 12-session compute and a
  20-session inference as 6 each, and beside 3 working sessions counts at
  most 3 of a spare of 9; seven nights of 9 away hours with 11 sessions
  unused an hour read "about 85 session-hours a night" over the span's 8
  away windows. Compute unused is the sample's measured `spare_compute`: at
  02:00 a 12-session compute running 5 sessions, 2 of them waiting on the
  operator, has 9 sessions of spare CPU and counts 9, not 7
  (_amended 2026-11-26_).
- **Going to waste** (_amended 2026-11-26_;
  `away-capacity.test.ts`, `fleet-pulse-view.test.tsx`). With both
  resources mostly unused, `away_waste` carries both per night; with the
  machines full at night only inference is named and the remedy's line has
  no figure; while the evidence does not hold, nothing. The `capped`
  scenario's Capacity and waste row ends with "Machine capacity unused
  while you're away, …" and "Inference quota unused while you're away, …",
  after any perishable entry, and never says "Nothing is going to waste".
- **Inference reserve.** A weekly window with 60 % remaining and a measured
  daytime burn that needs 50 % before its reset yields `I_away` from the 10 %
  left; a 5-hour window resetting at 03:00 counts in full. Both hold only
  with acquisition capped; with it open, the weekly window counts its full
  60 %, and a forecast shortfall appears as `inference_shortfall` and in the
  request to the manager.
- **Boundaries.** Table-driven over shares and session-hours at the raise
  and clear thresholds, `unknown` samples, fewer than the minimum present
  hours, absences shorter than `min-window`, and several answering people.
- **Remedy.** Accepting creates one conversation with `origin: "event"`,
  `originEvent.kind: "remedy"`, the rendered evidence and the guide's path;
  `href` becomes the conversation's page; settling it marks the remedy
  `done`; both shares falling below `clear-share` within the window, with
  presence known and the away hours at least `min-away-hours`, marks it
  `verified`; a span with half the away hours and the same unused share,
  and a span with presence unknown, mark it `inconclusive`, not `verified`; a
  condition that clears before acceptance expires the remedy.
- **Away condition.** With a test clock: started after `settle`, one update
  per interval at most, cleared with `operator_returned` after
  `return-confirm`, not cleared by a response inside quiet hours, restarted
  no more than `max-starts-per-window` times; no person's route receives it.
- **Stopping.** A level-triggered binding's sessions finish their item and
  pause within `drain` after `operator_returned`; with `on-clear = "continue"`
  they run on. A scheduled task that passed its first-step check at window
  start and a per-event binding's run start no further item after
  `cleared`, and a schedule that runs whatever the presence is not stopped.
- **Report.** A window with away work produces exactly one `away-report`
  conversation; a window without produces none.
