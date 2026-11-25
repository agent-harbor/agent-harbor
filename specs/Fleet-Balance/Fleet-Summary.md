---
status: Draft
last_updated: 2026-11-25
---

<!-- cspell:words AREQ AREQs sparkline sparklines fleetpulse Δsteal Δpsi Recalc fleetdialogconcepts -->

# Fleet Summary

> **Status:** ◐ The WebUI fleet pulse and its dialog are implemented
> (`webui/app/src/components/fleet-pulse/`, 2026-11-24); the tray popup's
> presentation of this document is ☐ planned. Serves
> [FBAL-AREQ11](Fleet-Balance.md#fbal-areq11-the-fleet-summary-is-specified-once-and-governs-the-tray-popup-and-the-webui),
> [FBAL-AREQ1](Fleet-Balance.md#fbal-areq1-the-balance-of-inference-compute-and-backlog-is-measured-and-shown)
> and [FBAL-AREQ2](Fleet-Balance.md#fbal-areq2-the-tray-icon-opens-a-fleet-popup);
> ☐ amended (proposed 2026-11-24; operator answers of 2026-11-25 recorded in
> [Operator-Capacity.md](Operator-Capacity.md); dialog under redesign) for
> [FBAL-AREQ12](Fleet-Balance.md#fbal-areq12-operator-capacity-is-the-fourth-capacity):
> four capacities and the [balance square](#the-balance-square). The WebUI
> dialog implements them (2026-11-24): the square
> (`webui/shared/src/components/charts/BalanceSquare.tsx`), the four factor
> rows and the operator's drill-down; the tray popup's 96 px square is ☐
> planned. No server computes the balance or the operator supply yet (G2, G3,
> G7, G8), so production shows their designed unavailable states.
> ☐ **Under redesign (2026-11-25):** the dialog's and the tray popup's
> visualization ([§ What the summary is for](#what-the-summary-is-for) is
> the brief), and the strip's CPU tile, now a time series
> ([§ The top row](#the-top-row)).
> Part of the [Fleet Balance](Fleet-Balance.md) suite. The WebUI presentation
> is implemented against the data the server serves today; every read below
> marked **gap** shows its designed unavailable state until the server adds it.

## Design status for implementers

_As of 2026-11-25. Kept current: every operator decision about the fleet
summary updates this table the same day, with a line in the log below it._
Two presentations are built from this document: the WebUI fleet pulse
(implemented) and the tray popup ([Fleet-Popup.md](Fleet-Popup.md), being
implemented in the Slint Background Process, STL-M12 to STL-M14). **Settled**
means safe to build now: the content, numbers and rules hold whatever the
visual design becomes. **Moving** means do not build yet: the operator is
still deciding, or has superseded it. "Proposed" in the spec column means the
owning spec still awaits the operator's approval, but no open design question
touches the part named here.

| Area                                                                                                                                                                                   | Status                                                                                                                                               | Where                                                                                                                                                                                                                     | What the tray popup does today                                                                                                                                  |
| -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Purpose: the six questions, who opens the popup and when, the constraints                                                                                                              | **Settled** (2026-11-25)                                                                                                                             | [§ What the summary is for](#what-the-summary-is-for)                                                                                                                                                                     | Judge every section against the six questions; answer questions 1 and 2 at the top.                                                                             |
| Window, opening and closing, anchoring, platform behaviour, footprint, the daemon asleep                                                                                               | **Settled** (approved 2026-11-18)                                                                                                                    | [Fleet-Popup.md → Opening and closing](Fleet-Popup.md#opening-and-closing), [Window](Fleet-Popup.md#window), [When the daemon is asleep](Fleet-Popup.md#when-the-daemon-is-asleep), [Footprint](Fleet-Popup.md#footprint) | Build as written: 360 px, borderless, up to 560 px tall.                                                                                                        |
| Data sources A1 to A5 and gaps G1 to G8: endpoints, request parameters and response shapes, including G4's `…/executors/cpu/history`                                                   | **Settled**                                                                                                                                          | [§ Data sources and gaps](#data-sources-and-gaps), [Fleet-Popup.md → Data feed](Fleet-Popup.md#data-feed)                                                                                                                 | Read every source at its specified path in every build, so a server that adds a read is presented without a client change.                                      |
| Unavailable states: `404`/`405`/`501`, `401`/`403` or a body without the shape is that read's gap; no invented number, estimate or zero; the state names what is missing               | **Settled**                                                                                                                                          | [§ Data sources and gaps](#data-sources-and-gaps) (last paragraph), [Design principles](#design-principles) 4                                                                                                             | Build now: today's servers serve A1 to A5 only, so most sections show these states.                                                                             |
| Vital signs: working and waiting sessions, burn rate and target, the burn grade (the tray classifier's thresholds), breadth and `degraded`                                             | **Settled**                                                                                                                                          | [§ Vital signs](#vital-signs)                                                                                                                                                                                             | Build the header line in words, as the tooltip gives it, with the waiting count.                                                                                |
| Operator response latency: the median answer time over 24 h, the longest wait until G6 is served                                                                                       | **Settled** (Operator-Capacity.md proposed)                                                                                                          | [§ Operator response latency](#operator-response-latency), [Operator-Capacity.md → S1](Operator-Capacity.md#s1-response-latency)                                                                                          | Build: "answer 4m", else "longest wait 12m"; never derive answer times from items that disappear.                                                               |
| Operator capacity: the signals, presence, the verdict and privacy                                                                                                                      | **Settled** (Operator-Capacity.md proposed)                                                                                                          | [Operator-Capacity.md](Operator-Capacity.md)                                                                                                                                                                              | Read G6 to G8 as specified; attention data only from the operator's own daemon.                                                                                 |
| The balance's content: four supplies in sustainable sessions, the binding state, throughput, deficit, other pools, perishable surplus                                                  | **Settled** (Balance-Model.md proposed)                                                                                                              | [§ Balance](#balance), [Balance-Model.md](Balance-Model.md)                                                                                                                                                               | Read G2 and show its unavailable state; present the numbers as text only (see the visual row).                                                                  |
| The balance's headline wording ("Limited by backlog: 6 of 14 sessions")                                                                                                                | **Moving**: the concepts word the limit in the operator's terms ("Limited by your answers")                                                          | [§ Balance](#balance), [§ The dialog](#the-dialog)                                                                                                                                                                        | Use the current headline function's wording; expect it to change with the visual concept.                                                                       |
| Losses per factor and their names                                                                                                                                                      | **Settled**                                                                                                                                          | [§ Losses](#losses)                                                                                                                                                                                                       | Nothing in the popup: losses are drill-down content in the app.                                                                                                 |
| Remedies: the server's one-line `summary`, `href`, `runs_inline`, the ranking, two in the tray                                                                                         | **Settled** (Remedies.md proposed)                                                                                                                   | [§ Remedies](#remedies), [Fleet-Popup.md → Remedies](Fleet-Popup.md#remedies)                                                                                                                                             | Build the list of two lines with one action each; where they sit may move.                                                                                      |
| Fleet rows' content: machines online and their verdicts, accounts usable or at a limit or needing sign-in, work running, ready, waiting                                                | **Settled**                                                                                                                                          | [§ Fleet rows](#fleet-rows)                                                                                                                                                                                               | Build as text rows.                                                                                                                                             |
| CPU semantics: per-executor load = util + pressure; overload by PSI, load per core or steal; the 75 % ideal                                                                            | **Settled**                                                                                                                                          | [§ Fleet CPU profile](#fleet-cpu-profile) (Per executor, Overloaded)                                                                                                                                                      | Use these definitions for any CPU number the popup prints.                                                                                                      |
| CPU over time: the average, highest and lowest load of the online executors per sample against the ideal; the executors as a green count when all are online, else a red offline count | **Settled** (2026-11-25)                                                                                                                             | [§ Fleet CPU over time](#fleet-cpu-over-time)                                                                                                                                                                             | If the popup draws CPU, draw this series with this encoding (not the profile); whether it draws CPU at all follows the visual concept.                          |
| The per-machine CPU profile (one point per executor, sorted)                                                                                                                           | **Moving**: out of the strip since 2026-11-25; kept only in the WebUI dialog's compute view                                                          | [§ Fleet CPU profile](#fleet-cpu-profile) (Drawing)                                                                                                                                                                       | Do not build the 120 × 16 px profile in the Machines row; print "N/M executors" and the overloaded count.                                                       |
| Drill-downs: each factor opens the app on its drill-down (`agent-harbor://fleet/<factor>`)                                                                                             | **Settled**                                                                                                                                          | [§ Drill-downs](#drill-downs), [Fleet-Popup.md → Balance](Fleet-Popup.md#balance)                                                                                                                                         | Build the deep links; the drill-down plots stay in the app.                                                                                                     |
| Updates in real time: stepwise redraw at the data's cadence, no animation for its own sake, pause while hidden, the `ui.motion` setting                                                | **Settled**                                                                                                                                          | [§ Updates in real time](#updates-in-real-time)                                                                                                                                                                           | Redraw per frame; honour `ui.motion` (System follows the OS's reduced-motion preference).                                                                       |
| Accessibility: never colour alone, never dollars, names that carry the values                                                                                                          | **Settled**                                                                                                                                          | [§ Accessibility](#accessibility), [Design principles](#design-principles) 5                                                                                                                                              | Build as written.                                                                                                                                               |
| Metrics for Prometheus and Grafana                                                                                                                                                     | **Settled** (Fleet-Observability.md planned)                                                                                                         | [Fleet-Observability.md §5.2](../Fleet-Observability.md#52-fleet-balance-and-operator-capacity-metrics)                                                                                                                   | Nothing in the popup.                                                                                                                                           |
| **The popup's and the dialog's visual concept**: layout, sections and their order, how the limit, the slack and the day are drawn                                                      | **Moving**: concepts A (verdict first), B (the pipe) and C (the day) await the operator's pick; the recommendation is A with C's "what changed" line | [§ The dialog](#the-dialog), [§ Tray presentation](#tray-presentation)                                                                                                                                                    | Build the window and the settled content as a plain stack in the approved order (header, balance as text, fleet rows, remedies, footer); no custom graphic yet. |
| The balance square and the four factor rows beside it                                                                                                                                  | **Moving: superseded** by the redesign (2026-11-25)                                                                                                  | [§ The balance square](#the-balance-square)                                                                                                                                                                               | Do not build.                                                                                                                                                   |
| The three factor bars of the approved popup (2026-11-18)                                                                                                                               | **Moving: superseded** (by the square, now by the redesign)                                                                                          | [Fleet-Popup.md → Balance](Fleet-Popup.md#balance)                                                                                                                                                                        | Do not build.                                                                                                                                                   |
| The header's 24 px burn sparkline                                                                                                                                                      | **Moving**: none of the concepts keeps it in the header                                                                                              | [Fleet-Popup.md → Header](Fleet-Popup.md#header)                                                                                                                                                                          | Skip it until the concept is chosen.                                                                                                                            |
| The WebUI strip's tiles (sessions, tok/s, cpu) and + New                                                                                                                               | **Settled**, WebUI only                                                                                                                              | [§ The top row](#the-top-row)                                                                                                                                                                                             | Not part of the popup.                                                                                                                                          |

**Log.**

- 2026-11-25: the table created. The operator released the popup's and the
  dialog's visualization requirements; the CPU indicator became a time
  series of the average, highest and lowest load.

## Summary

The **fleet summary** is what Agent Harbor tells the operator about the fleet
at a glance and one click deeper: whether the agents are working and at what
rate against the target, what limits the fleet (the balance of inference,
compute, backlog and operator capacity), what goes to waste, what to do about
it, and, for each of the four factors, how it behaved over time. This document defines that
content once, and the data feed behind it. Two presentations follow it:

- the **tray popup** of the Background Process
  ([Fleet-Popup.md](Fleet-Popup.md), approved 2026-11-18, amended to present
  this document), and
- the **WebUI fleet pulse**: a strip of time series in the left sidebar's top
  row with the **+ New** button at its right, and the **fleet dialog** it
  opens ([§ WebUI presentation](#webui-presentation)).

A presentation chooses how much of the content it shows and how; it never
defines a number of its own, and two presentations of one snapshot never
disagree.

The operator, 2026-11-24 (quoted verbatim, typos included):

<!-- cspell:disable -->
<!-- markdownlint-disable MD028 -- consecutive verbatim operator quotes -->

> I think we can split the "New Conversation" button into an area that
> displays something close to the information that the agent harbor tray icon
> is supposed to display (number of active sessions, are we below or above the
> desired token burn rate, what's the actual burn rate, etc). One difference is
> that we have a bit more room here, so we can draw the information as
> time-series (similar to a plot). Clicking on this control can open a dialog
> present similar information to what we present in the agent harbor popup
> dialog (the balance between inference capacity, compute capacity and backlog
> with the remedies). When I click one of the factors (e.g. the compute
> capacity), I can see some kind of plot showing the CPU utilization on the
> executors over time, etc, the CPU induced inference losses, etc. When I click
> the inference factor, I can see the idle times where we had CPU capacity, but
> no accounts to use, etc. BTW, what I'm describing here shuold be specified
> once in the spec and it should govern both the tray icon popup and this
> popup. The "New Concersation" button can site on the right side of this plot
> and it can be relabelled to New, + New or just a large plus.

> Please note that the current design can be considered extremely provisional
> and I would welcome any design improvement that you can deliver after
> potentially rethinking the whole functionality.

<!-- markdownlint-enable MD028 -->
<!-- cspell:enable -->

The operator's feedback on the first strip, 2026-11-24 (verbatim):

<!-- cspell:disable -->

> The 3rd indicator is not needed (the one showing the backlog as the
> bottleneck). In the first indicator, I think we should plot two lines - the
> number of working sessions and the number of sessions waiting for user
> input. We can also print some kind of stat indicating how quickly the user
> responds to number of sessions requiring user input. In the tokens per
> second plot, we can also plot the target line for scale. The third
> indicator can be the CPU usage on the executor fleet. There could be an
> ideal CPU usage and overloaded (detected through a suitable indicator).
> Each computer on th fleet get a bar and the bars are sorted by CPU usage
> (if there a many computers, each computer may get a one or more pixels
> width or even multiple computers can be averaged within a single pixel
> width). The shape of the bar informs the user about the health of their
> fleet's CPU usage. An ideal bar looks like a rectangle. An unhealthy one may
> look like an incomplete rectangle or as a shape that goes beyond the ideal
> height (the excess can be color coded with a gradient)

<!-- cspell:enable -->

And on the CPU indicator (verbatim):

<!-- cspell:disable -->

> Previously, there was a label N/M executors in the top bar. Now, this label
> can be placed above the executor box in the indicator. Offline machines can
> contribute emptry pixel columns in the image proportionally to their number

<!-- cspell:enable -->

## What the summary is for

<!-- cspell:disable -->

The operator, 2026-11-25 (verbatim): "I'm still not particularly happy about
the design of the popup itself. You can drop the specific requirements I had
for how to visualize it and then try to rethink what it tries to achieve and
the build a design that faciliates this by thinking from first principles."

<!-- cspell:enable -->

This section is design-independent: it states what the dialog and the tray
popup are for, and every presentation is judged against it. How they show it
is [under redesign](#the-dialog).

**The questions the operator brings**, in the order they are asked at a
glance. Each is grounded in the suite's goals
([Fleet-Balance.md → Summary](Fleet-Balance.md#summary): throughput runs at
the rate of the scarcest of four capacities, surplus in the others is wasted,
some of it for good):

1. **Is the fleet working?** Are sessions running and burning tokens at the
   rate the operator wants, and are the machines up? (the
   [vital signs](#vital-signs); FBAL-AREQ11's "are we below or above the
   desired token burn rate").
2. **Is anything waiting on me?** How many sessions wait for the operator's
   input and for how long. The operator is one of the four capacities
   ([FBAL-AREQ12](Fleet-Balance.md#fbal-areq12-operator-capacity-is-the-fourth-capacity)),
   and the only one the operator can act on in seconds by answering.
3. **What limits throughput right now?** Which of inference, compute,
   backlog and operator binds, and how much the fleet would run if it did
   not ([FBAL-AREQ1](Fleet-Balance.md#fbal-areq1-the-balance-of-inference-compute-and-backlog-is-measured-and-shown)).
4. **What is going to waste?** The slack in the other three, and above all
   the perishable part: quota that resets unused, rented machines that idle
   ([Balance-Model.md → Perishable surplus](Balance-Model.md#perishable-surplus)).
5. **What should I do about it?** The one or two remedies that act on the
   limit, ready to run ([Remedies.md](Remedies.md); FBAL-AREQ3 to AREQ5,
   AREQ13).
6. **Is it getting better or worse?** The last hour and the last day of the
   same answers, so a limit that just appeared reads differently from one
   that has held all day.

Deeper questions (how one factor behaved over a week, which executor runs
hot, which account is at its cap) belong to the drill-downs and the pages
that own them; the summary answers the six and links there.

**Who opens it and when.**

- **From the WebUI strip**, at the desk, mid-work: the operator saw a tile
  move (a sessions line climbing in the waiting colour, a burn below its
  target, the CPU above its ideal) and clicked that tile. They arrive with a
  suspicion about one factor and want it confirmed or dismissed, then the
  remedy, then back to work: seconds, not minutes.
- **From the tray**, outside the app: the icon looked wrong (stalled, idle,
  below target) or it is a routine check between other work. No suspicion
  yet: they want the verdict first, in a 360 px window, and the app opened
  on the right page only if something needs them.
- **Not** for monitoring over hours: Grafana holds that
  ([FBAL-AREQ14](Fleet-Balance.md#fbal-areq14-the-capacity-metrics-are-ready-for-prometheus-and-grafana)).

**Constraints.**

- **A glance surface.** About 500 × 600 px in the WebUI dialog, 360 px wide
  and at most 560 px tall in the tray. The six answers fit without
  scrolling; anything longer is a drill-down.
- **Live.** The numbers change while it is open (the activity stream every
  2 s, the rest every 60 s); nothing jumps, flickers or animates for its own
  sake ([§ Updates in real time](#updates-in-real-time)).
- **Honest about what is missing.** Until the server serves G1 to G8, most
  of questions 3 to 6 have no source. Each presentation has a designed state
  for every gap that still answers what the available reads can (sessions,
  burn, waiting, executors online, account windows) and names what is
  missing, never a placeholder number.
- **One definition.** The tray and the WebUI answer the same six questions
  from the same reads ([FBAL-AREQ11](Fleet-Balance.md#fbal-areq11-the-fleet-summary-is-specified-once-and-governs-the-tray-popup-and-the-webui)).

## Design principles

1. **Glance, then drill.** Three levels, each answering the next question: the
   glance (are the agents working, at what rate, against what target?), the
   summary (what limits the fleet, what is wasted, what to do), the drill-down
   (how one factor behaved, and what it cost). Each level is one click from
   the previous one and links out to the page that owns the detail.
2. **One unit for the balance.** The balance, its history and the losses are
   in sustainable sessions and session-hours
   ([Balance-Model.md → The common unit](Balance-Model.md#the-common-unit)), so
   the four factors and their losses compare on one axis.
3. **Losses are the balance's slack, measured.** "CPU-induced inference loss"
   and "idle compute with no account to use" are the same quantity seen from
   two sides: the sessions the other resources could have run while one
   resource bound. They are defined once ([§ Losses](#losses)) and drawn for
   every factor.
4. **No invented numbers.** Every number and series maps to a named source
   ([§ Data sources and gaps](#data-sources-and-gaps)). A presentation that
   lacks a source shows the designed unavailable state naming what is
   missing, never an estimate or a zero.
5. **Never colour alone, never dollars.** State is carried by words and
   glyphs as well as colour; no API-price dollar figure appears
   ([WUI-AREQ1](../WebUI-PRD.md#wui-areq1-no-dollar-costs-in-the-ui)); offer
   prices stay on the remedy's own page
   ([Remedies.md → Prices](Remedies.md#prices)).

## Content

### Vital signs

| Sign                          | Definition                                                                                                                                                                                  | Source                                                                                |
| ----------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------- |
| **Working sessions**          | Running agents that are not idling: the tray badge's number                                                                                                                                 | activity frame `activeAgents`                                                         |
| **Waiting for input**         | Sessions waiting for the operator: the distinct sessions with an inbox item (a blocked question, an ended turn, a permission gate, a login, an approval, async feedback, a budget approval) | the inbox (A4), recorded per sample while open; the activity history's `waiting` (G1) |
| **Operator response latency** | How quickly the operator answers: the [median answer time](#operator-response-latency) over the last 24 h; until it is recorded, the **longest wait now**                                   | G6; the longest wait from A4's `enteredAt`                                            |
| **Burn rate**                 | Aggregate LLM tokens per second, averaged over 30 s                                                                                                                                         | activity frame `tokensPerSec`                                                         |
| **Target**                    | The desired burn rate; `≤ 0` means none is set                                                                                                                                              | activity frame `targetTokensPerSec`                                                   |
| **Burn grade**                | The tray's activity state ([Agent-Harbor-GUI.md → Activity states](../Agent-Harbor-GUI.md#activity-states)): idle (fresh, settling, calm), stalled, low, below, near, above target          | derived from the three numbers above                                                  |
| **Waiting on you** (balance)  | Work that waits on the operator's decision, specs and plans included                                                                                                                        | the balance's `waiting_on_operator` (G2)                                              |
| **Fleet CPU**                 | The [fleet CPU profile](#fleet-cpu-profile): each executor's CPU demand against the ideal                                                                                                   | G4                                                                                    |
| **Breadth**                   | Machines the numbers cover, and whether the feed fell back to this machine (`degraded`)                                                                                                     | activity frame `scope`, `executors`, `degraded`                                       |

**The burn grade is the one answer to "below or above the target".** Every
presentation grades with the tray's classifier and thresholds (25 %, 75 %,
125 % of the target; stalled under 1 tok/s; idle graded by time since the
count fell to 0). It names the position in words and a glyph, so colour is
never alone:

| Grade                     | Word                       | Glyph | WebUI tone (status-tone.ts) |
| ------------------------- | -------------------------- | ----- | --------------------------- |
| `idleFresh`               | idle: no active sessions   | ○     | error                       |
| `idleSettling`            | idle                       | ○     | warning                     |
| `idleCalm`                | idle                       | ○     | neutral                     |
| `stalled`                 | stalled: active, no tokens | !     | error                       |
| `low`, `belowTarget`      | below target: _p_ % of _t_ | ▼     | warning, waiting            |
| `nearTarget` (target set) | on target: _p_ % of _t_    | ●     | success                     |
| `nearTarget` (no target)  | no target set              | none  | success                     |
| `aboveTarget`             | above target: _p_ % of _t_ | ▲     | active                      |

Working and waiting sessions are two lines on **one scale** in every
presentation (working in the brand colour, waiting dashed in the waiting
colour), so the reader sees both how much runs and how much is held up on
them. A session can briefly count in both while its last activity is under a
minute old; the difference is not hidden.

#### Operator response latency

The signal the operator capacity calls operator response latency (the same
name, one definition):
[Operator-Capacity.md → S1](Operator-Capacity.md#s1-response-latency) measures
it this way and adds the **present latency** (the same wait counted only
while the operator was present), which its verdict reads.

For each **request**, an inbox item from the moment it enters (`enteredAt`)
until it leaves: its **answer time** is the time between, when it leaves
because the operator acted on it (answered the question, sent the next
turn, granted or refused the gate, approved, signed in). An item that leaves
because its session was stopped, cancelled or finished on its own is not
answered and is not counted. The **operator response latency** is the median answer
time of the requests answered in the last 24 h, with their count and the
90th percentile; the glance prints the median after a reply-arrow icon ("4m"). With no answered
request in the window it prints nothing.

The server does not yet record when or why an item leaves the inbox (gap
**G6**). Until it does, the glance prints the **longest wait now** after an hourglass icon ("12m"):
now minus the oldest `enteredAt` among the inbox's items (A4), which the
reader can act on and which needs no history. A client never derives answer
times from items it saw disappear: it cannot tell an answer from a
cancellation.

**History.** The glance draws the last hour. Its series are the activity
frames, one sample per 15 s bucket (the bucket's last frame). Until the server
keeps the activity history (gap **G1**), a presentation records the frames it
receives while open: the series then starts when the presentation opened and
says so ("since 10:02"), and a stretch with no frames is a gap in the line,
never a bridged segment.

### Fleet CPU over time

The operator, 2026-11-25 (verbatim):

<!-- cspell:disable -->

> I have a new idea to try for the CPU usage indicator. Let's make it a
> time-series like the other indicators. We'll draw 3 lines: average CPU
> load across hosts, highest CPU load across the online executors and lowest
> CPU load across the online executors. We can potentially draw the average
> as a numeric value in one of the corners of the indicator if there is
> enough room and it looks good (the other corner still carries the M/N
> count or it can carry a red count for the offline executors; it can also
> shorten N/N to just a green N for the happy case I guess).

<!-- cspell:enable -->

The glance's CPU is a **time series** of three loads per sample, over the
online executors (`webui/shared/src/lib/fleet-summary/cpu-series.ts`):

```text
load      = an executor's CPU demand (util + pressure, § Fleet CPU profile)
average   = mean load of the online executors (each machine weighs the same)
highest   = max load;  lowest = min load
counts    = online, all, overloaded (the profile's overload rule)
```

A load is a share of the machine's cores, so an executor whose tasks queue
for a CPU reads above 100 %. **Sampling**: one sample per CPU read (every
60 s while the page is visible), and before the page opened the server's
history (G4's `…/cpu/history`, one sample a minute); a stretch over three
minutes without a sample, or a sample with no executor online, is a gap in
the lines, never a bridge.

**Drawing** (`CpuLoadChart`): the strip's lines style. The average is the
1.5 px line with a dot on its latest sample; the highest and the lowest are
**thin light lines** (1 px, the brand colour at 45 %); the ideal
(`fleet.pulse.cpu-target`, 75 %) is the thin solid reference line at two
thirds of the height, and the scale's top is 1.5 ideals (112.5 %), higher
loads capped there. Every line is drawn in the brand colour below the ideal
and, above it, in a vertical gradient from the warning colour at the ideal
to the error colour at the top, so an overloaded machine shows as the
highest line turning red, the whole fleet overloaded as the average doing
so.

**Lines rather than a band.** Both were drawn at the strip's 10 px in every
CPU scenario (the temporary `experiments-fleetdialogconcepts--cpu-tile-variants`
story). Three lines are what the operator described and keep the strip's
one style; a band between the highest and the lowest floods the slot when
the spread is wide (500 machines from 5 % to 147 %: the band covers the
whole height and the ideal line disappears under it), while the two thin
lines leave the ideal and the average readable at any spread.

**The executors' corner.** All online: their number in the success colour
("6"). Some offline: a **red count of the offline ones** after a dashed
circle (offline is dotted everywhere in the summary): "◌1", "◌46". Chosen
over "M/N" because "454/500" beside the average overflows the tile at the
288 and 266 px sidebars (67 px of text in 63 and 56 px), and because the
red count says the one thing to act on and is absent when there is
nothing. The words are in the tile's name and tooltip ("5 of 6 executors
online, 1 offline").

### Fleet CPU profile

_Since 2026-11-25 the profile is not in the strip (the CPU tile is the time
series above); it stays the dialog's per-machine view of the compute
drill-down while the dialog is under redesign._

The operator's design went through three steps on 2026-11-24: one vertical
bar per executor sorted by CPU use (above), then horizontal rows, and then,
to be consistent with the strip's other two plots (verbatim):

<!-- cspell:disable -->

> I've chagned my mind again regarding the CPU indiactor. I think we need to
> make it visually consistent with the other two plots, so let's draw it as a
> horizontal line that would have been just the top of the previous bars, but
> uninterrupted somehow. The ideal shape is then a straight line. We can
> experiment with the sort order to potentially put the loaded executors near
> the center and less loaded on both sides. A signle executor get a straign
> line, but it may be below or above target.

<!-- cspell:enable -->

After comparing the line with the most loaded executors in the centre and
with them at the left, the operator chose (2026-11-24, verbatim):

<!-- cspell:disable -->

> I think we can keep the lines indicators, but let's not use the cental
> hump model for the CPU load but rather the previous model where the most
> loaded ones to the left

<!-- cspell:enable -->

The profile is a **line**: the executors along x, each one's CPU demand over
the ideal as y, so its overall shape tells the health of the fleet at a
glance.

**Per executor**, from its latest CPU sample (G4):

```text
util      = busy share of its cores over the sample            (0..1)
            1 − (idle + iowait + steal) / total, from per-mode CPU time
pressure  = the demand its cores could not serve               (0..1)
            Linux: PSI `cpu some` avg60 of the sessions' cgroup (else the host)
            no PSI (macOS, Windows): max(0, load1 / cores − 1), capped at 1
            and at least `steal`, the share a VM's host took from it
demand    = util + pressure
length    = demand / target          target = fleet.pulse.cpu-target (0.75)
```

**Overloaded**, the suitable indicator beyond CPU %: CPU % saturates at 100 %
and says nothing about the work queued behind it, so overload is measured as
waiting for a CPU. On Linux that is **PSI `cpu some`** over **0.25** (the
share of time at least one runnable task of the sessions waited for a CPU),
the same threshold as the host-room `full` verdict
([Fleet-Capacity.md → Signal 1](../Fleet-Capacity.md#signal-1-host-room)), so
the profile and placement agree. Without PSI it is the 1-minute **load above
1.5 × cores** (on macOS the load average counts runnable tasks only; Linux's
also counts tasks blocked on I/O, which is why PSI is preferred there). On a
VM, **steal over 0.10** is overload too: the host is taking the cores.
**Under-used** is `util` below half the target.

**Drawing** (one algorithm for every presentation):

- **The line.** One point per executor at `y = length` on a scale whose
  top is 1.5 ideals, so the **ideal** sits at two thirds of the height, drawn
  as a thin solid horizontal reference line, the tok/s target's style. The
  line runs uninterrupted through the points (straight segments, no steps),
  flat from the online share's left edge to the first point and from the
  last point to its right edge, over a faint area of the brand colour. A
  healthy fleet is a **straight line on the ideal**; machines under the
  target dip below it; **one executor is a flat line** at its load, above or
  below the ideal. The part of the area above the ideal is the **excess**,
  shaded with a vertical gradient from the warning colour at the ideal to the
  error colour at the top. Higher points are capped at the top.
- **The order along x: descending.** The online executors are sorted by
  `length` (ties by name) from the left: the most loaded at the left edge,
  the line falling (never rising) to the right, so the overloaded machines
  and their shaded excess are always at the left and the idle ones at the
  right, followed by the offline share. A healthy fleet is a straight line.
- **Width** in a box `W` px wide: with at most `W` executors in all, each
  executor (online or offline) gets an equal slot `W / n`, a point at the
  centre of each online one. Beyond that each pixel column `j` of the online
  share stands for the executors `floor(j·n/w)` to `floor((j+1)·n/w) − 1` of
  the descending order, at their **arithmetic mean** (each machine weighs the same: the
  profile is of machines, not of cores); a column that holds an overloaded
  machine carries a 1.75 px error dot on the line, so averaging never hides
  an overload.
- **Offline executors** (no heartbeat within the liveness window) take
  **the right end**, after the least loaded online machine, their share of
  the width **proportional to their number** (`round(W × offline / all)` px
  when there are more executors than pixels, at least 1 px when any machine
  is offline and leaving at least 1 px when any is online). The line breaks
  over them, as a sparkline breaks over a gap, and a **dotted baseline**
  marks them, so "offline" never reads as "idle at 0 %" (which is a line at
  the bottom). All offline: no line, the box a dotted baseline.
- **Label**: above the box, **"N/M"** executors (available / all, the
  executor summary's numbers; "N/M executors", `formatExecutorCount`'s words,
  where the cell has room), the label the old top bar carried. Without CPU
  samples (G4) the label stays and the box shows the ideal over the online
  share and the dotted offline end.
- **Readout** (the dialog's profile): hover or the left and right arrows
  mark a point and show its machines, their CPU and waiting shares and
  whether they are overloaded; a hidden table lists every executor.
- **The fleet number** printed beside the profile is the core-weighted mean
  `util` of the online executors (busy cores over cores), with the counts of
  overloaded and under-used machines.

### Balance

The [balance model](Balance-Model.md)'s snapshot of the pool `any`, as
[Fleet-Popup.md → Balance](Fleet-Popup.md#balance) defines it and every
presentation draws it:

- **Headline**: "Limited by backlog: 6 of 14 sessions", "Balanced: 9
  sessions", "Balance unknown: 3 accounts not checked"
  ([Balance-Model.md → Snapshot additions](Balance-Model.md#snapshot-additions-statusproposed)).
- _Amended 2026-11-24:_ **the balance square** and **four factor rows**. The
  [square](#the-balance-square) is the glance graphic of the four
  capacities (inference, compute, backlog, operator); beside it one row per
  factor gives its name and value in sustainable sessions, the binding one
  marked "limiting". **Each factor row, and each corner of the square, is a
  control that opens its drill-down.** (Before 2026-11-24: one bar per
  factor on one scale with a rule at the throughput.)
- **Other pools** in deficit, worst first, up to two.
- **Perishable surplus**: the first qualifying entry (quota resetting within
  24 h, rented compute idle over an hour), in the warning colour with a ⚠ glyph.

#### The balance square

> **Under redesign (2026-11-25).** The operator released the earlier
> visualization requirements of the dialog and the tray popup ("You can drop
> the specific requirements I had for how to visualize it"), the balance
> square and the factor rows included. Candidate concepts are in the
> temporary `experiments-fleetdialogconcepts--*` stories; until the operator
> chooses one, the implemented dialog described here stays as it is, and the
> [purpose](#what-the-summary-is-for) is the brief every concept answers.

_Implemented in the WebUI dialog (152 px) on 2026-11-24; under redesign
(2026-11-25); the tray's 96 px one planned._ The operator asked:

<!-- cspell:disable -->

> The 4 capacities can be drawn as a diagram that ideally looks like a
> square, but a deficit in one area or excess in another make the square
> uneven (does this make sense?).

<!-- cspell:enable -->

**It does**, because the four capacities are in one unit
([Balance-Model.md → The common unit](Balance-Model.md#the-common-unit)): four
equal supplies are a balanced fleet, and four equal lengths drawn from one
centre are a square. The geometry that makes the shape mean exactly that:

```text
corner of f   (±x_f, ±x_f) from the centre, in f's quadrant
x_f         = h × min(s_f / T, 2.5)          s_f: f's supply, T = min of the four
h           = W / 5                          W: the side of the square box
dashed      = the square at x = h            the throughput T
box edge    = x = 2.5 h                      2.5 T; beyond it, a chevron

balanced     I 9, C 9, B 9, O 9    → T 9: all four corners on the dashed square
example      I 22, C 14, B 6, O 16 → T 6: backlog 1.0 h (on the dashed square,
             limiting), compute 2.33 h, operator and inference 2.5 h + chevron
```

- **Axes.** The four factors sit on the four diagonals of a square box of
  side `W`, centred: **operator** top left, **inference** top right,
  **compute** bottom right, **backlog** bottom left. The right half is the
  capacity the operator buys (quota, machines); the left half is the capacity
  people and planning make (attention, ready work). The top row pairs the two
  that think (the operator and the model), the bottom row the two that do
  (the work and the machines that run it).
- **Corners.** Factor `f`'s corner is at `(±x_f, ±x_f)` from the centre, in
  its quadrant, with `x_f = h × min(s_f / T, 2.5)` and `h = W / 5`. The polygon
  joins the corners in the order operator, inference, compute, backlog.
- **The throughput square** is drawn dashed at `x = h`: what the fleet
  actually delivers. Every corner lies on it or outside it, because `T` is
  the smallest supply. The box's edge is `2.5 T`; a supply beyond it is drawn
  on the edge with an outward chevron and its value printed.
- **Balanced** (every supply within the tolerance of `T`): the polygon is,
  within the tolerance, the dashed square itself, an even square.
- **Uneven.** A deficit in one capacity and an excess in the others are the
  same fact seen from two sides: the binding corner stays on the dashed
  square and the others reach out by their slack (a corner at `x = 1.5 h`
  has half again the sessions the fleet runs). One binding factor makes a
  kite pinned at one corner; two binding factors pin a side; three pin three
  corners and the fourth reaches out. A shape that leans right says bought
  capacity outruns attention and ready work; one that leans left says buy.
- **How to read it.** Read the **corners against the dashed square**, not
  the area: the area grows with the square of the slack and depends on which
  factors are adjacent, so it exaggerates. The corner on the dashed square
  is the limit (it carries the accent colour and a dot, and the headline
  names it); the distance of every other corner beyond the dashed square is
  that factor's slack. The printed values beside the square carry the exact
  numbers.
- **Special cases.** `T = 0`: the binding corners sit at the centre and every
  factor with a supply at the box edge, under the headline "Nothing can run:
  limited by …". An `unknown` factor's corner is hollow, drawn on the dashed
  square with "?", and the two sides that reach it are dashed. An operator
  supply reported `capped` ([Balance-Model.md → Operator supply](Balance-Model.md#operator-supply-o))
  is on the edge with its chevron.
- **Why the scale is throughput.** Scaling by the mean of the four would
  pull a deficit inward and push an excess outward from a "balanced" square,
  but that square would move whenever any factor changed and would stand for
  no number. Scaling by the burn-rate target answers a different question,
  which the burn grade already answers. The throughput is the number the
  operator gets, so it is the square to compare against.
- **Why a square and not bars**, which the approved popup chose over a radar
  chart because lengths on a common axis compare at a glance
  ([Fleet-Popup.md → Balance](Fleet-Popup.md#balance)): every corner is still
  a length from one centre on one scale, measured against one reference, so
  that property holds; what a radar chart loses (area, comparing axes that
  are not adjacent) is what the dashed square and the printed values put
  back. The square adds what four bars do not show at a glance: whether the
  fleet is even.
- **Initials.** Each factor's initial (O, I, C, B) sits outside the box at
  its corner, in the secondary text colour at 9 px, so the square reads
  without the rows beside it; the rows and the accessible name carry the
  full names.
- **A glance graphic.** No axes, ticks, grid lines or history in it. Its
  sizes: 96 px in the tray popup, 152 px in the WebUI dialog. It is not in the
  sidebar strip (the operator removed the balance cell, 2026-11-24).

### Fleet rows

| Row          | Content                                                                              | Source (today → when served)                                                                            |
| ------------ | ------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------- |
| **Machines** | Executors by host-room verdict, offline ones hollow; names when six or fewer         | activity frame `executors[].online` (online/offline) → snapshot `fleet.machines` (verdicts, gap **G2**) |
| **Accounts** | Usable now, at a limit (with the soonest time one is back), needing sign-in, unknown | `GET /api/v1/account-limits` `accounts[].availability` → snapshot `fleet.accounts`                      |
| **Work**     | Running, ready, waiting on you                                                       | `activeAgents` and the inbox → snapshot `fleet.work` (ready: gap **G2**)                                |

Today's Accounts row reads the account limits store directly:
`availability.state = now` is usable, `at` is at a limit until
`available_at_ms`, `unknown` with reason `signed_out` or `invalid` needs a
sign-in, and any other `unknown` is unknown. "In rotation" (the selection
policy's view) replaces "usable" once the snapshot is served.

### Remedies

The highest-ranked offered [remedies](Remedies.md#ranking), each one line with
one action: the tray popup shows two, the WebUI dialog three (the
`fleet.balance.remedies.offer-count` default). The line is the remedy's
**`summary`**, rendered by the server ("Review 2 plans waiting on you"), so
every presentation says the same words; the action is the remedy's **`href`**
(its page) unless `runs_inline` (no money, no decision) lets it run from the
summary. A remedy without a summary is not listed. With no offered remedy the
section says so (the popup omits it, per Fleet-Popup.md).

### Drill-downs

Each factor opens a drill-down over a **time range**: 1 h, 24 h (the default)
or 7 d, chosen once above the plots it scopes. Every drill-down starts with
the factor's **supply and throughput** over the range, with the hours the
factor bound shaded; then the factor's loss ([§ Losses](#losses)); then the
factor's own measures.

#### Compute

| Plot                          | What it shows                                                                                                                                        | Source                                                         |
| ----------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------- |
| Compute supply and throughput | `C` and `T` per sample; shaded where `state` includes compute                                                                                        | balance history (gap **G3**)                                   |
| Executor CPU utilization      | Per executor, `busy_cores / cores` per sample (small multiples, one shared 0–100 % scale), with the dashed `1 − min_headroom` line (70 % by default) | balance history `?detail=executors` (gap **G4**)               |
| CPU-induced inference loss    | [Loss](#losses) of compute: sessions inference and backlog could have run while executors had no room; total session-hours over the range            | balance history (gap **G3**)                                   |
| Sessions per machine          | Active sessions per machine, last hour                                                                                                               | activity frames `executors[]` (available, recorded while open) |

#### Inference

| Plot                              | What it shows                                                                                                                                                                         | Source                                                      |
| --------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------- |
| Inference supply and throughput   | `I` and `T` per sample; shaded where `state` includes inference                                                                                                                       | balance history (gap **G3**)                                |
| Compute idle for want of accounts | [Loss](#losses) of inference: sessions compute had room for, with ready work, while no account could serve; total session-hours. Shaded: the spans with **no usable account** (below) | balance history (gap **G3**); the shading is available      |
| Account windows                   | Per account (up to 8, nearest their cap first), the account-wide limit window nearest its cap, in % used over the range, with the spans it was `limited`                              | `GET /api/v1/account-limits/{id}/history` (available, AL18) |

**No usable account** spans are the intersection of every drawn account's
limited spans. A window is limited from a reading with `status = limited`
until the next reading that is not, or its `reset_at_ms`, whichever is first.
They are computed from the stored history and need no new source; their total
hours is the plot's headline figure.

#### Backlog

| Plot                           | What it shows                                                                                                   | Source                                                                      |
| ------------------------------ | --------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------- |
| Backlog supply and throughput  | `B` and `T`; shaded where `state` includes backlog                                                              | balance history (gap **G3**)                                                |
| Ready and running work         | `ready_work` and `running_work` per sample                                                                      | balance history samples `ready`, `running` (gap **G3**, fields added below) |
| Capacity starved of ready work | [Loss](#losses) of backlog: sessions quota and executors could have run with nothing ready; total session-hours | balance history (gap **G3**)                                                |
| Waiting on you                 | `waiting_on_operator` per sample; the inbox count now                                                           | balance history (gap **G3**); inbox (available)                             |

#### Operator

_Proposed 2026-11-24 ([Operator-Capacity.md](Operator-Capacity.md));
implemented in the WebUI dialog: the plots below in this order, each showing
its unavailable panel while its source is a gap (Attention always, until the
local daemon's attention store exists). "Waiting for input" draws the last
hour recorded while the page is open (A4) until the activity history (G1)
carries `waiting`._

| Plot                           | What it shows                                                                                                                                                   | Source                                                |
| ------------------------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------- |
| Operator supply and throughput | `O` and `T` per sample; shaded where `state` includes operator, the hours the operator was away hatched                                                         | balance history (gap **G3**, field `operator`)        |
| Response latency               | Median and 90th percentile of the [operator response latency](#operator-response-latency) per hour, present latency dashed, with the target as a reference line | G6 history (gap **G7**)                               |
| Waiting for input              | Sessions waiting on the operator per sample, and the oldest wait                                                                                                | activity history `waiting` (G1); balance history (G3) |
| Capacity waiting on you        | [Loss](#losses) of the operator: sessions the other three could have run while the operator bound; total session-hours, present and away                        | balance history (gap **G3**)                          |
| Who answered                   | Operator items answered by the operator, the manager and automatic answers, per day                                                                             | gap **G7**                                            |
| Attention                      | Active minutes per hour by surface (small multiples), input volume, and the reading estimate with its method; shown only to the operator, from their own daemon | the local daemon's attention store (gap **G8**)       |

### Losses

For a factor `f` and each balance history sample where `state` names `f`
(alone or with another):

```text
loss_f = max(0, min(supply of the other factors) − supply_f)     [sessions]
```

and 0 in the other samples. Summed over samples times the sample step, it is
session-hours. This is the [deficit](Balance-Model.md#deficits) integrated
over time, so:

- **compute** — the **CPU-induced inference loss**: quota and ready work that
  went unused because the executors had no room (Fleet-Economics.md's unmet
  demand of a compute-bound pool is the same number);
- **inference** — **compute idle for want of usable accounts**: room on the
  executors, with ready work, that no account could serve;
- **backlog** — **capacity starved of ready work**: the `backlog_starved`
  waste of [Balance-Model.md → Balance history](Balance-Model.md#balance-history),
  in sessions instead of hours;
- **operator** (_amended 2026-11-24_) — **capacity waiting on you**: quota,
  executors and ready work that went unused because sessions waited on the
  operator; the `operator_bound` waste in sessions, split into present and
  away hours.

## Data sources and gaps

The summary's reads, all on the local daemon or the WebUI's server, with the
WebUI session cookie or the GUI token
([Fleet-Popup.md → Data feed](Fleet-Popup.md#data-feed)):

| #   | Read                                                                                                                  | Carries                                                                                                                                                                                                       | Status                                                                                                                                                                                                                                        |
| --- | --------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| A1  | `GET /api/v1/metrics/tokens?scope=fleet` (SSE, a frame every 2 s)                                                     | `activeAgents`, `tokensPerSec`, `targetTokensPerSec`, `idleSinceMs`, `scope`, `degraded`, `executors[]` (`deviceName`, `activeAgents`, `tokensPerSec`, `online`)                                              | **Available** (`crates/ah-rest-server/src/tray_metrics.rs`). `rateHistory` is on local frames only; a fleet frame has none. `501` without tray metrics.                                                                                       |
| A2  | `GET /api/v1/account-limits`                                                                                          | Per account: `availability`, `windows[]` (`window_kind`, `used_percent`, `status`, `reset_at_ms`)                                                                                                             | **Available** (AL5)                                                                                                                                                                                                                           |
| A3  | `GET /api/v1/account-limits/{account_id}/history?window_kind=&since_ms=&limit=`                                       | Readings of one window: `observed_at_ms`, `used_percent`, `status`, `reset_at_ms`; every reading 48 h, hourly to 30 d, daily to 180 d                                                                         | **Available** (AL18)                                                                                                                                                                                                                          |
| A5  | `GET /api/v1/executors/summary`                                                                                       | `total`, `available`, `byOs`, `servers[]`                                                                                                                                                                     | **Available.** One read shared with the navbar's "N/M executors" badge (`webui/app/src/services/executor-summary.ts`, 30 s)                                                                                                                   |
| A4  | `GET /api/v1/inbox`                                                                                                   | Items waiting on the operator, each with `session.id`, `kind` and `enteredAt`                                                                                                                                 | **Available** (the WebUI's InboxContext keeps it live)                                                                                                                                                                                        |
| G1  | `GET /api/v1/metrics/tokens/history?from=&to=&step=&scope=`                                                           | `samples[]`: `at`, `activeAgents`, `tokensPerSec`, `targetTokensPerSec`                                                                                                                                       | **Gap.** The feed keeps 30 s in memory and stores nothing.                                                                                                                                                                                    |
| G2  | `GET /api/v1/fleet/balance` and the `balance` SSE event                                                               | The snapshot ([Balance-Model.md → Interfaces](Balance-Model.md#interfaces)), plus the factor verdicts the machines row reads                                                                                  | **Gap** (FBAL-M1/M3). Needs the Fleet-Capacity signals, none of which is implemented.                                                                                                                                                         |
| G3  | `GET /api/v1/fleet/balance/history?from=&to=&step=&pool=`                                                             | Samples and waste events; the sample fields this document adds below                                                                                                                                          | **Gap**                                                                                                                                                                                                                                       |
| G4  | `GET /api/v1/fleet/executors/cpu` and `…/cpu/history`; history `GET /api/v1/fleet/balance/history?…&detail=executors` | Per executor: `cores`, `cpu_util`, `load1`, `psi_cpu_some`, `steal`, `online`; `…/cpu/history` the fleet's mean, min and max load per minute; the balance history adds `busy_cores` and `sessions` per sample | **Gap.** The heartbeat carries `load` and `free_slots` only; the `ResourceUsage` CPU counters ([Executor-Enrollment.md §6.7](../Executor-Enrollment.md#67-scheduling-hook)) are specified and not sent. No CPU measure exists anywhere today. |
| G5  | `GET /api/v1/fleet/remedies?status=offered`                                                                           | Ranked offered remedies with `summary`, `runs_inline` and `href`                                                                                                                                              | **Gap** (Remedies.md). The three fields are added here.                                                                                                                                                                                       |
| G6  | `GET /api/v1/inbox/response-times?window=24h`                                                                         | `window_seconds`, `count`, `median_seconds`, `p90_seconds` of answered requests                                                                                                                               | **Gap.** The inbox serves the items waiting now; nothing records when or why an item left.                                                                                                                                                    |
| G7  | `GET /api/v1/inbox/response-times/history?from=&to=&step=`                                                            | Per step: `count`, `median_seconds`, `p90_seconds`, `present_median_seconds`, and `by_responder` (`operator`, `manager`, `auto_answer`)                                                                       | **Gap** (proposed 2026-11-24, [Operator-Capacity.md](Operator-Capacity.md)). Needs G6's exit records and their responder.                                                                                                                     |
| G8  | `GET /api/v1/operator/attention?from=&to=&step=` (local daemon only)                                                  | Per step and surface: `active_seconds`, `input_characters` by mode, `input_events` by action, `read_words_estimated` by method                                                                                | **Gap** (proposed 2026-11-24). The front-ends report nothing yet. Served to the operator's own GUI token or session only ([Operator-Capacity.md → Privacy](Operator-Capacity.md#privacy-and-consent)).                                        |

What the backend must add, by gap:

- **G1 — activity history.** The tray feed's aggregator records one sample per
  15 s (`activeAgents`, `tokensPerSec`, `targetTokensPerSec`, and `waiting`,
  the inbox's distinct waiting sessions at that moment) for the last
  24 h in memory and serves it at the path above, with the scope rules of the
  stream (a daemon re-serves its upstream's fleet history and falls back to
  its own). Response: `{"samples": [{"at": "<RFC 3339>", "activeAgents": 12,
"tokensPerSec": 3412, "targetTokensPerSec": 3900}, …]}`. Until then the
  glance starts when the presentation opened.
- **G2 — the balance snapshot.** As specified in Balance-Model.md; it depends
  on the three Fleet-Capacity signals
  ([Fleet-Capacity.md](../Fleet-Capacity.md), not implemented).
- **G3 — balance history**, with each sample carrying `at`, `compute`,
  `inference`, `backlog`, `throughput`, `state`, and the three fields this
  document adds: `running` (running work), `ready` (ready work) and
  `waiting_on_operator` (the sum of the snapshot's counts); _amended
  2026-11-24_, also `operator` (the operator supply) and `operator_verdict`. Response:
  `{"from", "to", "step_seconds", "pool", "samples": […], "waste": [{"kind",
"at", "session_hours" | "hours", "subject"}]}`.
- **G4 — executor CPU.** The executor's heartbeat (every 10 s) carries the
  `ResourceUsage` block of Executor-Enrollment.md §6.7 with these fields,
  cumulative where marked, so the server derives rates over any interval:

  | Field                      | Type                          | Meaning                                                                 |
  | -------------------------- | ----------------------------- | ----------------------------------------------------------------------- |
  | `cores`                    | integer                       | Logical CPUs available to sessions (the cgroup's quota when one is set) |
  | `cpu_time`                 | object, cumulative seconds    | `user`, `nice`, `system`, `idle`, `iowait`, `irq`, `softirq`, `steal`   |
  | `load1`, `load5`, `load15` | number                        | Load averages, where the OS has them                                    |
  | `psi_cpu_some_total_us`    | integer, cumulative, nullable | PSI `cpu some` total of the sessions' cgroup, else the host; Linux only |
  | `psi_cpu_some_avg60`       | number, nullable              | The kernel's own 60 s average of the same                               |

  The server computes per executor, over the last heartbeat interval,
  `cpu_util = 1 − Δ(idle + iowait + steal) / Δ(all)`,
  `steal = Δsteal / Δ(all)` and `psi_cpu_some = Δpsi_total / Δt` (else
  `psi_cpu_some_avg60`), and serves the latest at
  `GET /api/v1/fleet/executors/cpu` as `{"at", "executors": [{"executor",
"cores", "cpu_util", "load1" | null, "psi_cpu_some" | null, "steal" | null,
"online"}]}` (an executor with no heartbeat within the liveness window is
  `online: false` with its last values). It keeps `busy_cores =
cpu_util × cores` and `sessions` at the balance sample interval with the
  balance history's retention and serves them under `detail=executors` as
  `"executors": [{"executor", "ownership", "cores", "samples": [{"at",
"busy_cores" | null, "sessions"}]}]` (`null` while offline). Visibility
  follows `ah executor list`. _Added 2026-11-25:_ the fleet's CPU over time
  for the strip's CPU tile, from the same per-executor values:
  `GET /api/v1/fleet/executors/cpu/history?from=&to=&step=60s` →
  `{"steps": [{"at", "online", "total", "mean" | null, "min" | null, "max"
| null, "overloaded"}]}`, the loads being each step's
  [CPU demand](#fleet-cpu-over-time) across the online executors (`null`
  with none online), kept for 24 h. Until it is served the tile starts when
  the page opened.

- **G6 — response times.** The inbox records each item's exit with its time
  and its cause (`answered`, or `withdrawn` when the session stopped,
  finished or was cancelled) and serves, for the caller's items, the
  statistic over the window: `{"window_seconds": 86400, "count": 37,
"median_seconds": 250, "p90_seconds": 1320}` (`null` medians with no
  answered request). The daemon aggregates connected servers by merging their
  answer times, not by averaging medians.
- **G7 — response-time history** (proposed 2026-11-24). G6's exit records
  gain `responder` (`operator`, `manager`, `auto_answer`) and the present
  seconds of the wait; the history groups them per step. The current
  statistic of G6 stays the glance's source. Response:
  `{"from", "to", "step_seconds", "steps": [{"at", "count",
"median_seconds", "p90_seconds", "present_median_seconds", "by_responder":
{"operator", "manager", "auto_answer"}}]}` (the latencies `null` in a step
  with no answered request); the target comes from the snapshot's `operator`
  block. The WebUI reads it at this path today and shows its unavailable
  panel while a server answers `404`.
- **G8 — attention signals** (proposed 2026-11-24). Front-ends report
  per-minute aggregates to the local daemon, which serves them here (the
  response shape is the one [the fixtures](fixtures/README.md) carry) and on
  its metrics surfaces; the hub never serves another person's
  ([Operator-Capacity.md → Privacy](Operator-Capacity.md#privacy-and-consent)).
- **G5 — remedy lines.** The remedy record gains `summary` (one line in the
  operator's words, no price), `runs_inline` (the action needs no money and
  no decision, [Fleet-Popup.md → Remedies](Fleet-Popup.md#remedies)) and
  `href` (the WebUI path of the remedy's page). The WebUI remedy page itself
  is not specified yet; until it is, `href` points at the page that owns the
  action (the account limits page, the inbox item).
- **Executor presence** (`available`, `degraded`, `lost`) is tracked by the
  server (`executor_presence.rs`) and not exposed; the machines row shows
  `online` from the activity frame until the snapshot's verdicts are served.

**Fixtures.** Every read above, in its response shape, for the simulated
fleet's scenarios (calm, busy, overloaded, operator away, and a server of
today with its gaps) at fixed points in time, is in
[`fixtures/`](fixtures/README.md), generated from the simulation the WebUI's
stories run and checked against it by a test.

A presentation detects a gap by its read answering `404`, `405` or `501`, or
a body without the shape above; `401`/`403` is shown the same way for that
read. It reads the specified path in every build, so a server that adds a
read is presented without a client change.

## Tray presentation

> **Under redesign (2026-11-25).** The operator released the earlier
> visualization requirements of the dialog and the tray popup ("You can drop
> the specific requirements I had for how to visualize it"), the balance
> square and the factor rows included. Candidate concepts are in the
> temporary `experiments-fleetdialogconcepts--*` stories; until the operator
> chooses one, the presentation described here stays as specified, and the
> [purpose](#what-the-summary-is-for) is the brief every concept answers.

The tray popup ([Fleet-Popup.md](Fleet-Popup.md)) presents this content in a
360 px window and stays a glance surface (no time axes, no drill-down in the
window):

- **Header**: the vital signs in words, as the tooltip gives them with its
  `degraded` suffix, plus the waiting count and the operator response latency ("12 active
  · 3 waiting · answer 4m", then "3.4k tok/s · 88% on 5 machines"); under it a
  24 px sparkline of the last hour's burn with the target as a thin solid line
  at two thirds of its height, from the frames the Background Process receives
  while the popup is open (G1 extends it to the hour before). The working and
  waiting lines stay in the WebUI, where there is room for two series.
- **Balance**: the headline, the [balance square](#the-balance-square) at
  96 px and the four factor rows beside it (_amended 2026-11-24_; before, the
  three factor bars). Each row is a control:
  it opens the app on the WebUI fleet dialog's drill-down for that factor
  (`agent-harbor://fleet/<factor>`), because the drill-down's plots need more
  room than the window.
- **Fleet rows**: Machines ("N/M executors" and `▲n` overloaded; no CPU
  profile in this row since 2026-11-25, see the status table above; the
  profile is drawn only in the WebUI dialog's compute view), Accounts, Work.
- **Remedies** (two) and the footer.

## WebUI presentation

### The top row

The left sidebar's top row
([left-sidebar.md → Header block](../Design-System/WebUI/left-sidebar.md#21-header-block))
becomes `[sessions] [tok/s] [cpu] [+ New]`, the fleet pulse strip's three
tiles and + New, evenly spaced:

```text
┌───────────────────────────────────────────┐
│┌────────┐ ┌────────┐ ┌────────┐ ┌───────┐ │
││12  ↩4m │ │▼3.4k /s│ │5/6    ▲│ │ + New │ │  34 px
││▁▂▃▅▅▆▅▆│ │∿∿∿∿∿∿∿∿│ │··⁀⁀‾⁀··│ │       │ │
│└────────┘ └────────┘ └────────┘ └───────┘ │
│ [ Filter branches… Type ? for help      ] │
└───────────────────────────────────────────┘
```

The operator, 2026-11-24 (verbatim):

<!-- cspell:disable -->

> I think the sessions/tokens/cpu indicators should be equal in width. [...]
> In the sessiosns indicator, we don't need to display the ?N number of
> waiting sessions since this is already displayed in the footer with the
> inbox bell.
>
> Are the different indicator types already developed? Where can I see
> them? I still don't see the margin between them as big as I requested

<!-- cspell:enable -->

- **The strip** is a row of three **tiles** (a `group` named with every glance
  value), each its own button (`aria-haspopup="dialog"`) and its own rounded
  box like + New: 8 px radius, `--surface-inset`, no border, 3 px of padding
  at its sides, `--surface-hover` on hover. The tiles are 4 px apart, the
  same distance as the last tile's gap to + New: one spacing token, `pulse`
  (`--spacing-pulse`, the operator, 2026-11-24: "a little bit of padding
  around the indicators (the same amount of distance they have to the + New
  button)"), so the row reads [sessions] [tok/s] [cpu] [+ New] evenly
  spaced. A tile opens the fleet dialog on its factor's drill-down:
  **sessions** on the operator, **tok/s** on inference, **cpu** on compute;
  a click in a gap between the tiles opens the overview (a pointer
  convenience: the tiles are the keyboard's way in, and every drill-down
  has its way back to the overview). The tiles, left to
  right, each a value line over a 10 px graphic, the three graphics alike:
  **lines** (1.5 px, straight segments; the session counts as steps), a
  thin solid reference line where there is one, and whatever rises above
  the CPU's ideal drawn from the warning to the error colour. The
  operator chose this style over filled, stacked, faded and stepped
  alternatives (2026-11-24: "I think we can keep the lines indicators"):
  - **sessions**: the working sessions and, at the right, the operator
    response latency (a reply arrow and the median, else an hourglass and the
    longest wait) from a row width of 250 px; below, the two lines of the
    last hour on one scale (working solid, waiting dashed in the waiting
    colour). The waiting count itself is not printed: the inbox bell in the
    status bar carries it, and the dashed line shows its course;
  - **tok/s**: the burn rate with its grade glyph and "/s"; below, the last hour's
    line and the **target as a thin solid line**, the scale reaching
    1.5 × the target so the target sits at two thirds of the height and a
    rate above or below it reads against a fixed mark;
  - **cpu** (_since 2026-11-25_): the average CPU load of the online
    executors ("62%") at the left and the executors' status at the right (a
    green count when all are online, else the red offline count after a
    dashed circle); below, the last hour's
    [average, highest and lowest load](#fleet-cpu-over-time) against the
    ideal (before: the per-machine CPU profile, which moved to the dialog).
    The balance is not in the strip (the operator, 2026-11-24: "The 3rd
    indicator is not needed"); it stays in the dialog. "On you" is gone too:
    the inbox bell carries the waiting count.
- **Widths: equal thirds, nothing truncates.** The shown tiles are equal
  shares of the strip (`flex: 1 1 0`) at every width: thirds from a row
  width of 250 px, halves below it. At the default 288 px sidebar and at
  every width down to the 220 px minimum, every value is shown whole; no text
  is cut off or shortened with an ellipsis. The rules that make it so:
  - The row is the CSS container (`@container/pulse`, the sidebar's width
    less its 16 px of insets). The cpu tile shows from a row width of
    250 px, so the 220 px sidebar keeps sessions and tok/s as halves.
  - Each value has a compact form that fits a third at the narrowest row
    that shows it (a 250 px row, less + New and the three 4 px gaps, leaves
    each tile 58 px, 52 px of text inside its 3 px side padding):
    durations as "4m", "19m", "1h12"; the rate as "3.3k" with "/s"; the
    CPU load as "62%" or "118%"; the executors as "6" or "◌46". "tok/s" in
    full appears from a row width of 420 px.
  - The graphics (the sparklines, the CPU load chart) fill their tile without
    adding to its width.
  - Where a state needs a shorter wording at a narrow width, it has one ("Fleet
    activity unavailable" becomes "Unavailable" below a row width of 250 px).
  - The + New button is 34 px tall with 10 px of horizontal padding, 4 px
    (`pulse`) from the last tile.
  - The `components-fleetpulse--strip-fits` story renders every strip state
    at the default and the minimum width; its play function fails when any
    text overflows its box (`scrollWidth > clientWidth`), a tile runs past
    the strip, the shown tiles differ in width by more than 1 px, or the
    gaps between the tiles and before + New differ by more than 1 px.
- **The row keeps 34 px**: the sidebars' shared header band
  (`--spacing-sidebar-header`, 42 px, exactly the right sidebar's tab bar)
  less the band's 8 px top inset, so both sidebars' filter boxes align
  (LSB-45, LSB-52; the operator, 2026-11-24). The tiles and + New fill it
  (`TOP_ROW_HEIGHT`, derived from that token): the tiles are the row's full
  height, not padded inside it (the operator, 2026-11-25: "Full height
  (Recommended)"). The header block still ends
  on the right sidebar's line (LSB-52). The extra room the operator mentions is
  horizontal: the strip spends the width the old full-width button wasted.
- **The strip's accessible name** (the group's) carries every glance value in words, the
  waiting count included ("Fleet: 12 working sessions; 3 waiting for your input; you answer in 4m (median of
  37 in 24 h); burning 3.4k tokens per second, on target: 88% of 3.9k; the
  target is the thin line; fleet CPU 62% on 6 machines, 2 overloaded. Open
  the fleet overview"); each tile's name gives its own values and where it
  leads ("12 working sessions, 3 waiting for your input, … Show the
  operator details"); each graphic is an `img` with its own name; the
  native tooltip repeats the header line.
- **States**: _loading_ (skeleton tiles, no motion under reduced motion);
  _live_; _disconnected_ (the last frames stay drawn, the name says the feed
  is reconnecting); _activity unavailable_ (one tile across the strip: a dashed pulse glyph and "Fleet
  activity unavailable"; still opens the dialog, which shows what the server
  does serve); _CPU unavailable_ ("CPU –" and the ideal line alone, the
  executors' corner still from the executor summary A5); _all offline_
  ("CPU –", no line, the red count of every executor);
  _no answer times yet_ (the hourglass and the longest wait instead of the
  reply arrow and the median).
- **+ New** keeps LSB-2's rest and LSB-3's selected states, 34 px tall, the
  `+` glyph in the brand colour and the word **New**; its accessible name and
  tooltip are "New Conversation". **Why "+ New":** of the three labels the
  operator offered, a bare plus is the most compact but is ambiguous next to a
  plot (zoom? add a series?) and is the only one that needs its tooltip to be
  understood; "New" alone reads as a heading. "+ New" is the convention of the
  tools the sidebar is modelled on (Linear, GitHub, Notion), is understood
  without hovering, and at about 58 px leaves the strip about 198 px of a
  288 px sidebar (about 130 px at the 220 px minimum, the two tiles that
  matter most).
- Without fleet services (a page that does not wire them), the row holds
  **+ New** alone at full width.

### Updates in real time

The operator, 2026-11-24 (verbatim):

<!-- cspell:disable -->

> You need to also consider the fact the these plots will be updated in
> real-time. You can actually design the stand-ins to drive the UI already
> with some plausible data
>
> The performance needs to be good (no excessive CPU usage)

<!-- cspell:enable -->

The strip is redrawn **stepwise, at the data's own cadence**, and nothing in
it animates:

- **Cadence.** The activity stream (A1) delivers a frame every 2 s; each
  frame updates the latest 15 s bucket and moves the window's end to the
  frame's time, and the strip's three paths are recomputed once per frame
  (0.5 Hz) by Solid's fine-grained updates: only the paths' `d` and the
  changed text nodes are written, no element is recreated. The CPU samples
  (G4), the executor counts (A5), the answer times (G6) and the balance are
  re-read every 60 s. No `requestAnimationFrame` loop or timer runs for the
  drawing.
- **Scrolling.** The window is the last hour, so at the default width a
  2 s frame moves the plot by about 0.04 px and a new 15 s bucket adds a
  point 0.26 px to the right: the line drifts left continuously with no
  jump and no animation. Continuous scrolling (a CSS transform on the path
  group between frames) was not adopted: at under a pixel per frame it
  would show nothing while costing a compositor update every frame, and the
  operator values low CPU over animation.
- **Scale.** A plot's y-scale has hysteresis: it grows at once when the
  data outgrows it, and shrinks only when the data has fallen below 70 % of
  its range (the floor rises when the data leaves the bottom 30 %), so a
  live plot's scale changes rarely and never flickers between frames. It
  changes in one step, without easing.
- **CPU samples.** The CPU tile gains one sample per CPU read (every 60 s);
  its lines move one step at each read and nothing animates between reads.
  The dialog's CPU profile re-sorts only at a read, and its points do not
  animate between orders.
- **Reduced motion.** Nothing animates in the strip in any case; with
  motion off (Design-System.md § Motion) the loading skeleton's pulse stops too.
- **Hidden pages.** While the page is hidden (`document.visibilityState`)
  frames are still recorded but nothing is redrawn and nothing is re-read;
  the strip is redrawn once when the page shows again.
- **Budget.** With the strip live and the dialog closed, the page's
  main-thread time stays under **2 % of one core** on a laptop-class CPU at
  real-time speed. `webui/app/scripts/measure-fleet-pulse-cpu.mjs` measures
  it with the Chrome DevTools Protocol's Performance metrics (TaskDuration,
  ScriptDuration, LayoutDuration, `RecalcStyleDuration`) over 60 s, against a
  production Storybook build, comparing the sidebar with the strip live
  (`components-fleetpulse--perf-live`) and still
  (`components-fleetpulse--perf-still`), and fails above the budget.
  Measured 2026-11-24 over 60 s on the development machine (a laptop-class
  x86-64 CPU under other load), with the simulated busy fleet at 1×: the
  still sidebar 0.50 ms/s of main-thread tasks (0.05 % of a core), the live
  one 2.66 ms/s (script 1.39, layout 0.10, style 0.13 ms/s): **0.27 % of a
  core**, the strip adding 0.22 %. These numbers come from the Storybook
  development server, which adds its own module and HMR work, so they
  overstate a production page; the production Storybook build could not be
  made on that machine because it records the stories' session fixtures,
  which needs a native build the machine's disk did not allow. Re-measured
  2026-11-25 with the CPU tile as a time series (the same method, server
  and fleet): the still sidebar 1.06 ms/s (0.11 %), the live one 5.32 ms/s
  (script 2.32, layout 0.14, style 0.36 ms/s): **0.53 % of a core**, the
  strip adding 0.43 %, within the budget.
- **Stand-in.** Storybook drives the strip with a simulated fleet
  (`webui/app/src/stand-ins/fleet-sim.ts`) through the same service
  interface the SSE feeds, so the ViewModel's real update path runs:
  sessions arrive as a Poisson process, work, ask for input with a constant
  hazard and finish; the operator answers after a log-normal time (or not,
  while away); the burn follows the working sessions with noise and bursts;
  each machine's CPU follows its sessions with slow noise, past saturation
  as CPU pressure; a machine drops offline now and then and comes back. It
  is seeded, so captures repeat, and runs at 1× or 10× in four scenarios
  (calm, busy, overloaded, operator away):
  `components-fleetpulse--sidebar-simulated`.

### The dialog

> **Under redesign (2026-11-25).** The operator released the earlier
> visualization requirements of the dialog and the tray popup ("You can drop
> the specific requirements I had for how to visualize it"), the balance
> square and the factor rows included. Candidate concepts are in the
> temporary `experiments-fleetdialogconcepts--*` stories; until the operator
> chooses one, the implemented dialog described here stays as it is, and the
> [purpose](#what-the-summary-is-for) is the brief every concept answers.

**The concepts** (`webui/app/src/components/fleet-pulse/FleetDialogConcepts.stories.tsx`,
on the simulated fleet's live balance in four scenarios and on a server of
today; ☐ awaiting the operator's choice):

- **A · Verdict first.** One sentence answers what limits the fleet ("Limited
  by your answers: 9 sessions can run; 14 could without this limit"), with
  the waiting sessions and the top two remedies as its buttons; then the four
  capacities in the operator's words (You, Accounts, Machines, Ready work) as
  bars on one scale with the throughput rule and each one's day as a
  sparkline; what goes to waste; the day as four lanes marking when each
  capacity limited the fleet. It answers the six questions top to bottom,
  in the order they are asked, and every row degrades to what is served
  today (the waiting sessions, the usable accounts, the machines up).
- **B · The pipe.** The fleet as the path work takes: ready work → you →
  accounts → machines → running, each stage as tall as the sessions it can
  sustain and the flow through all of them as wide as the narrowest; the
  slack of the other stages hatched, the perishable part marked ⚠. The
  constraint is a shape before it is a word; the remedies, the waste and a
  one-line account of the day follow.
- **C · The day.** The last 24 h first: what could run, what ran and what
  waited on the operator, four lanes of which capacity limited it when, and
  the limit's last changes ("10:35 limited by your answers"); then the four
  capacities now, the remedies and the waste. It answers "better or worse"
  and "since when" best.

**Recommendation: A**, borrowing C's "what changed" line. It is the only
one that answers the questions in the order they are asked, and the
verdict and its button are what the strip's tile click and the tray glance
come for. It reads in a 360 px tray as well as the 520 px dialog, because
its rows only stack. It also says the most on today's server, where it
still answers questions 1 and 2 and shows each capacity's served proxy. B
is the most memorable but says almost nothing until the balance is served,
and its labels crowd at tray width. C makes the operator read a chart before
they get the verdict.

The shared `Modal` frame (POP-19 to POP-24), `md` (672 px), titled **Fleet**,
its subtitle the tray header line ("12 active on 5 machines · 3.4k tok/s · 88%
of target", with the `degraded` suffix when the feed fell back). Escape, the
backdrop and × close it; focus returns to the strip.

**Overview**, top to bottom, sections with POP-22's 11 px uppercase labels:

1. **Vital signs**: three tiles (sessions: working and waiting with their two
   lines and the operator response latency in words; burn rate with the grade's glyph and
   words; fleet CPU with the profile and its counts), then the plot of the
   last hour's burn with the target line.
2. **Balance**: the headline, the [balance square](#the-balance-square) at
   152 px with the four factor rows beside it (each a button with a `›` that
   opens its drill-down; _amended 2026-11-24_, before the three factor
   bars), the throughput note, other pools, perishable surplus. With the
   balance unavailable: the gap's sentence, the square as its dashed outline
   only, and the four factors as rows without values, **still clickable**,
   because their drill-downs show the sources that exist (account windows,
   sessions per machine, the inbox's waits).
3. **Remedies**: up to three lines, each a button to its `href`.
4. **Fleet**: Machines, Accounts (Open › the account limits page), Work.

**A factor's drill-down** replaces the body in place (the title becomes "Fleet
· Compute"): **‹ Overview** at the left and the **1h / 24h / 7d** range
switch (a radio group) at the right, one line on what the factor measures
with its current supply, then the factor's plots
([§ Drill-downs](#drill-downs)). Compute starts with **Fleet CPU now**, the
profile 96 px tall with a readout per row on hover or the arrow keys (the
machines it stands for, their CPU and waiting shares, overloaded or not) and
a hidden table of every executor. A plot whose read is a gap shows the
**unavailable panel**: a dashed frame of the plot's height, "_Plot_: not
reported yet", and the gap's one-line need. A failed read says "could not be
read" with the reason; a loading read shows a skeleton line.

### ViewModel and services

`webui/app/src/components/fleet-pulse/`: `fleet-pulse-services.ts` (the reads
above as an interface), `live-services.ts` (A1–A4 over the REST API, G1–G5 at
their specified paths, reporting a gap as `unavailable`), and the stand-in
`webui/app/src/stand-ins/fleet-pulse.ts` (synthetic scenarios for Storybook
and tests: on target, above, below, today's server, unavailable, loading; CPU
healthy, under-used, overloaded, 500 machines, 3 machines, unavailable), `fleet-pulse-vm.ts`, `FleetPulseStrip.tsx`,
`FleetDialog.tsx`. The derivations (burn grade, losses, account spans,
activity buffer, CPU demand and profile rows, the square's geometry) are pure functions in `webui/shared/src/lib/fleet-summary/`,
and the charts in `webui/shared/src/components/charts/`. The sidebar's
services carry `fleet`; the home, conversation and task pages all wire it.

## Charts

One lightweight SVG approach for every plot of the summary (no chart
library), in `webui/shared/src/components/charts/`:

- **Sparkline**: a word-sized series that stretches to its box; a 1.5 px line
  (step line for counts), an optional faint area, a thin solid reference line, a
  dot on the latest sample; an `img` with a text alternative. Never the only
  carrier of its number: the value is printed beside it.
- **TimeSeriesChart**: one value axis (never two), one or two series of one
  unit (the second dashed, so identity is not colour alone, with a legend),
  optional shaded spans with their meaning in the legend, an optional dashed
  reference, three round value ticks and the span's start, middle and end
  times. A crosshair snaps to the nearest sample and one readout lists every
  series (values first); the plot is focusable and the arrow keys, Home and
  End move the crosshair, Escape hides it. A visually hidden table carries up
  to 24 evenly picked samples.
- **CpuLoadChart**: the [fleet CPU over time](#fleet-cpu-over-time) in the
  strip's CPU tile: the average a 1.5 px line with a latest-sample dot, the
  highest and lowest 1 px lines at 45 %, the ideal a thin `--text-secondary`
  line, everything above the ideal in a `--status-warning` to
  `--status-error` gradient (clipped at the ideal); an `img` named with the
  three loads now.
- **CpuProfile**: the [fleet CPU profile](#fleet-cpu-profile) as a line at
  any size (16 px in a dialog tile, 96 px in the compute drill-down; not in
  the strip since 2026-11-25), measured to whole pixels so its columns map to machines
  exactly; the line in `--brand-primary` (1.5 px) over a faint area of it,
  the ideal a thin `--text-secondary` reference line, the excess area's
  gradient from `--status-warning` to `--status-error`, the offline end a
  dotted `--text-secondary` baseline; an `img` with the fleet's numbers as
  its name, and in the dialog a readout per point and a hidden table.
- **BalanceSquare**: the [balance square](#the-balance-square) at 96 and
  152 px, the polygon in `--brand-primary` over a faint fill of it, the dashed
  throughput square in `--text-secondary`, the binding corners a larger
  `--brand-primary` dot, the other corners a small `--text-secondary` dot,
  the initials outside the corners; each corner a focusable control in the
  dialog; an `img` whose name is the four values and the binding factor.
- **Anti-aliasing.** The operator, 2026-11-24: "It's quite important for
  both the lines and this filled areas to be properly anti-aliased in order
  to look their best". Every line and area is an SVG path drawn with the
  browser's anti-aliasing; no chart sets `shape-rendering="crispEdges"`
  (CpuLoadChart sets `geometricPrecision` explicitly, the others use the
  default `auto`, which anti-aliases too). Strokes are
  `vector-effect="non-scaling-stroke"` with round joins and caps, so a plot
  stretched to its tile (`preserveAspectRatio="none"`) keeps its 1.5 px line,
  and the latest-sample dot is a zero-length round-capped line so it stays
  round. Series are straight segments between samples (step lines for
  counts). CpuProfile measures its box in CSS pixels and centres each
  machine column on a half pixel. ☐ Not built: monotone curves between
  samples, half-pixel alignment of the horizontal reference lines, and
  sizing to the device pixel ratio (fleet-pulse agent).
- **Small multiples** for many entities (executors, accounts): one row each,
  name, a sparkline on a shared scale, the latest value. No categorical
  palette is needed, and a ninth entity is one more row.
- **Colours are tokens only**: series in `--brand-primary` and
  `--text-secondary`, grid `--border-subtle`, reference `--text-muted`,
  shaded spans `--status-waiting` tint, text in text tokens. Dark and light
  (and any further theme) follow the tokens.

## Accessibility

- The strip's name and every sparkline's name carry their values; the dialog's
  plots have hidden tables; the factor rows expose "Backlog: 6 sessions,
  limiting" as the popup's do, and the balance square's name reads "Balance
  square: inference 22, compute 14, backlog 6, operator 16 sustainable
  sessions; limited by backlog; the others reach 3.7, 2.3 and 2.7 times the
  throughput".
- State is never colour alone: the burn glyph and words, the binding factor in
  the headline and the bar's weight, ⚠ on perishable surplus, dashed frames on
  unavailable data.
- Keyboard: Tab reaches the strip and + New in visual order; Enter opens the
  dialog; in the dialog Tab moves through the factors, remedies, rows, the
  range switch and the plots; Escape closes.
- Motion: only skeleton pulses, none with motion off (Design-System.md § Motion).

## Testing Strategy

- **Derivations** (unit): the burn grade against the tray's classifier for a
  table of frames (a parity test imports `electron-app/src/main/tray-activity.ts`);
  the losses per factor, including two binding factors; account limited spans
  and their intersection; the activity buffer's bucketing, pruning and gaps;
  the chart geometry (gaps break lines, step lines, nearest sample, ticks).
- **ViewModel** (unit, stand-in services): frames feed the series and the
  burn view; each scenario's headline and balance word; a gap read is
  `unavailable`; a failed re-read keeps the last good balance; opening reads
  the drill-down, a range change re-reads it.
- **Live services** (unit, scripted fetch): `404`/`501` map to the gap; a
  served body is accepted; the SSE parser reads frames split across chunks;
  `501` on the stream is `unavailable` and not retried.
- **CPU profile** (unit): demand at the target is the ideal; PSI,
  load-per-core and steal pressure and their overload thresholds; the
  descending order; one executor a single point across the box;
  slots for few machines; pixel columns averaging several machines and
  keeping an overloaded one's dot; the offline share at the right end, in
  proportion and at least a pixel; all offline and none offline.
- **Balance square** (unit): corner coordinates for each state (balanced,
  one, two and three binding factors), the 2.5 T clip and its chevron, `T = 0`,
  an `unknown` factor, a `capped` operator supply; a balanced snapshot draws
  the dashed square within the tolerance.
- **CPU over time** (unit): the three loads and the counts of a sample,
  none online, merging the history with the reads (one sample per time,
  the window pruned), gaps over three minutes.
- **Waiting and operator response latency** (unit): distinct waiting sessions and the
  longest wait from inbox items; the median from G6, else the longest wait.
- **Views** (component tests): the strip in each state, the tiles the row
  width allows, the dialog's sections, a factor's drill-down and back, the
  unavailable panels naming their gap.
- **Stories**: `components-fleetpulse--*`: each strip state (on, above and
  below target, loading, today's server, no stream, narrow, wide, the longest
  wait instead of the median), the CPU tile (healthy with one offline,
  under-used, overloaded, 500 machines with a tenth offline, 3 machines none
  offline, all offline, unavailable), the dialog in each scenario and each
  drill-down (compute also on 500 and on a healthy fleet; the operator's), the
  balance square (`square-balanced`, `-operator-bound`, `-two-binding`,
  `-unknown-operator`, `-zero`, `-over-edge`, and `square-sizes` at 96 and
  152 px with the unavailable outline), and `strip-fits`, in the `dark` and
  `light` themes and one further theme of the registry, for the visual review
  ([left-sidebar.md § 9](../Design-System/WebUI/left-sidebar.md#9-review-groups-and-captures)).
- **Tray**: Fleet-Popup.md's testing strategy, plus a factor bar opening the
  app on that drill-down.
